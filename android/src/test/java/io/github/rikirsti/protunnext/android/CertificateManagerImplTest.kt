/*
 * Copyright (c) 2026. Proton AG
 *
 * This file is part of ProtonVPN.
 *
 * ProtonVPN is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * ProtonVPN is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with ProtonVPN.  If not, see <https://www.gnu.org/licenses/>.
 */

package io.github.rikirsti.protunnext.android

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import io.github.rikirsti.protunnext.generated.*
import io.github.rikirsti.protunnext.generated.ApiEndpoint
import io.github.rikirsti.protunnext.generated.ErrorEvent
import io.github.rikirsti.protunnext.generated.LogLevel
import io.github.rikirsti.protunnext.generated.CertificateRefreshResult as ProtunResult

private const val USER = "user"
private const val NOW_MS = 1_000_000_000L
private const val NOW = NOW_MS / 1000

private class FakeProtun : ProtunCertificates {
    var result: ProtunResult = ProtunResult.Success(NOW.toULong() + 100u, NOW.toULong() + 200u, NOW.toULong() + 100u)
    var nextRefreshAt: ULong? = null
    val calls = mutableListOf<String>()

    override fun feedSelector(userId: String, selector: ForkSelectorInfo) = result.also { calls += "feed" }
    override fun forceRefresh(userId: String, invalidate: Boolean) = result.also { calls += "force" }
    override fun runScheduled(userId: String) = result.also { calls += "scheduled" }
    override fun nextRefreshAt(userId: String) = nextRefreshAt
    override fun clearCache(userId: String) { calls += "clear" }
}

private class FakeConnections(var activeUser: String? = null) : LocalAgentConnections {
    val provided = mutableListOf<ForkSelectorInfo>()
    var invalidated = 0

    override fun tryProvideApiForkSelector(userId: String, selector: ForkSelectorInfo) =
        (userId == activeUser).also { if (it) provided += selector }

    override fun tryForceRefreshCertificate(userId: String) = (userId == activeUser).also { if (it) invalidated++ }
}

/** What is queued per user: the delay in ms from [NOW_MS], absent when cancelled. */
private class FakeScheduler : CertificateRefreshScheduler {
    val queued = mutableMapOf<String, Long>()
    val running = mutableSetOf<String>()
    /** The users whose job was queued from their running job, to run after it. */
    val afterRunning = mutableSetOf<String>()
    override fun schedule(userId: String, at: ULong?, fromRunningJob: Boolean) {
        if (at == null) {
            if (!fromRunningJob) queued.remove(userId)
            return
        }
        queued[userId] = delayUntilMs(at, NOW_MS)
        if (fromRunningJob) afterRunning += userId else afterRunning -= userId
    }
    override fun scheduleIfNone(userId: String, at: ULong) {
        if (userId !in queued && userId !in running) queued[userId] = delayUntilMs(at, NOW_MS)
    }
}

private object NoLogger : ClientLogger {
    override fun log(level: LogLevel, message: String) {}
}

class CertificateManagerImplTest {

    private val protun = FakeProtun()
    private val connections = FakeConnections()
    private val queue = FakeScheduler()
    private val manager = CertificateManagerImpl(
        protunCertificates = protun,
        connections = connections,
        scheduler = queue,
        logger = NoLogger,
        // Runs background work right away.
        backgroundScope = CoroutineScope(Dispatchers.Unconfined),
    )
    private val selector = ForkSelectorInfo("selector", Cookies(emptyList()))

    @Test
    fun a_selector_goes_to_the_active_connection_of_the_user() = runBlocking {
        connections.activeUser = USER

        val result = manager.feedSelector(USER, selector)

        assertEquals(ProtunResult.SkippedConnectionActive, result)
        assertEquals(listOf(selector), connections.provided)
        assertTrue(protun.calls.isEmpty())
    }

    @Test
    fun without_a_connection_of_the_user_a_selector_refreshes_and_schedules_the_next_refresh() = runBlocking {
        connections.activeUser = "someone else"

        val result = manager.feedSelector(USER, selector)

        assertTrue(result is ProtunResult.Success)
        assertEquals(listOf("feed"), protun.calls)
        assertEquals(100_000L, queue.queued[USER])
    }

    @Test
    fun a_selector_the_API_rejects_asks_for_no_new_one_and_keeps_the_queued_job() = runBlocking {
        queue.queued[USER] = 1
        protun.result = ProtunResult.SessionNeeded

        manager.feedSelector(USER, selector)

        assertNull(manager.forkSelectorRequests.tryReceive().getOrNull())
        assertEquals("the stored session may still work", 1L, queue.queued[USER])
    }

    @Test
    fun a_forced_refresh_goes_to_the_active_connection_of_the_user() = runBlocking {
        connections.activeUser = USER

        assertEquals(ProtunResult.SkippedConnectionActive, manager.forceRefresh(USER))
        assertEquals(1, connections.invalidated)
        assertTrue(protun.calls.isEmpty())
    }

    @Test
    fun a_forced_refresh_without_a_session_asks_for_a_selector() = runBlocking {
        protun.result = ProtunResult.SessionNeeded

        assertEquals(ProtunResult.SessionNeeded, manager.forceRefresh(USER))
        assertEquals(ForkSelectorRequest(USER), manager.forkSelectorRequests.tryReceive().getOrNull())
        assertNull(queue.queued[USER])
    }

    @Test
    fun a_scheduled_refresh_that_is_not_due_is_queued_again_for_its_time() = runBlocking {
        protun.result = ProtunResult.NotDue(NOW.toULong() + 60u)

        manager.runScheduled(USER)

        assertEquals(60_000L, queue.queued[USER])
        assertTrue("queued after the running job, not in its place", USER in queue.afterRunning)
    }

    @Test
    fun refreshes_outside_of_the_job_replace_the_queued_job() = runBlocking {
        manager.feedSelector(USER, selector)

        assertEquals(100_000L, queue.queued[USER])
        assertTrue(queue.afterRunning.isEmpty())
    }

    @Test
    fun a_time_too_far_to_count_in_milliseconds_is_not_taken_for_now() {
        assertTrue(delayUntilMs(ULong.MAX_VALUE, NOW_MS) > 0)
    }

    @Test
    fun a_failed_scheduled_refresh_is_queued_for_the_retry_protun_gives() = runBlocking {
        val error = ErrorEvent.ApiError(ApiEndpoint.CERTIFICATE_REFRESH, null, null, "busy", false)
        protun.result = ProtunResult.Failed(error, true, NOW.toULong() - 5u)

        manager.runScheduled(USER)

        assertEquals("a time that has passed runs at once", 0L, queue.queued[USER])
    }

    @Test
    fun a_failed_selector_with_no_retry_keeps_the_queued_job() = runBlocking {
        queue.queued[USER] = 1
        val error = ErrorEvent.ApiError(ApiEndpoint.CERTIFICATE_REFRESH, null, null, "rejected", false)
        protun.result = ProtunResult.Failed(error, false, null)

        manager.feedSelector(USER, selector)

        assertEquals("the stored session and certificate may still work", 1L, queue.queued[USER])
    }

    @Test
    fun a_scheduled_refresh_without_a_session_asks_for_a_selector_and_queues_nothing() = runBlocking {
        protun.result = ProtunResult.SessionNeeded

        manager.runScheduled(USER)

        assertEquals(ForkSelectorRequest(USER), manager.forkSelectorRequests.tryReceive().getOrNull())
        assertNull(queue.queued[USER])
    }

    @Test
    fun a_refresh_a_connection_took_over_leaves_the_job_to_the_end_of_the_connection() = runBlocking {
        queue.queued[USER] = 1
        protun.result = ProtunResult.Cancelled

        manager.runScheduled(USER)

        assertEquals(1L, queue.queued[USER])
    }

    @Test
    fun the_end_of_a_connection_reschedules() {
        protun.nextRefreshAt = NOW.toULong() + 30u

        manager.connectionEnded(USER)

        assertEquals(30_000L, queue.queued[USER])
    }

    @Test
    fun the_end_of_a_connection_cancels_the_job_when_the_policy_says_no_e_g_after_a_logout() {
        queue.queued[USER] = 1
        protun.nextRefreshAt = null

        manager.connectionEnded(USER)

        assertNull(queue.queued[USER])
    }

    @Test
    fun rescheduling_as_at_app_start_queues_a_job_unless_one_runs() {
        queue.running += "running"
        protun.nextRefreshAt = NOW.toULong() + 30u

        manager.rescheduleRefreshes(USER)
        manager.rescheduleRefreshes("running")

        assertEquals(30_000L, queue.queued[USER])
        assertNull("a running job is kept", queue.queued["running"])
    }

    @Test
    fun rescheduling_when_the_policy_says_no_queues_nothing() {
        protun.nextRefreshAt = null

        manager.rescheduleRefreshes(USER)

        assertNull(queue.queued[USER])
    }

    @Test
    fun rescheduling_keeps_a_retry_that_waits() {
        queue.queued[USER] = 3_600_000L // A retry after a failure, e.g. Retry-After.
        protun.nextRefreshAt = NOW.toULong() - 10u // The refresh time passed: the failure was after it.

        manager.rescheduleRefreshes(USER)

        assertEquals(3_600_000L, queue.queued[USER])
    }

    @Test
    fun a_job_the_policy_stops_queues_nothing() = runBlocking {
        protun.result = ProtunResult.Disabled

        manager.runScheduled(USER)

        assertNull(queue.queued[USER])
    }

    @Test
    fun a_forgotten_user_has_no_job_and_their_cache_is_cleared_through_protun() = runBlocking {
        manager.feedSelector(USER, selector)

        manager.forget(USER)

        assertNull(queue.queued[USER])
        assertEquals("clear", protun.calls.last())
    }

    @Test
    fun results_are_logged_with_their_names_which_survive_obfuscation() {
        assertEquals("SessionNeeded", ProtunResult.SessionNeeded.toLogString())
        assertEquals("NotDue(nextAttemptAt=1970-01-01 00:00:05 UTC)", ProtunResult.NotDue(5u).toLogString())
        assertEquals(
            "Success(refreshAt=2026-11-13 23:43:54 UTC, expiresAt=2026-11-13 23:48:54 UTC, nextAttemptAt=null)",
            ProtunResult.Success(1794613434u, 1794613734u, null).toLogString(),
        )
    }
}
