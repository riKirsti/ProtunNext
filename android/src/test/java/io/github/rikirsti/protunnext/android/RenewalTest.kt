package io.github.rikirsti.protunnext.android

import io.github.rikirsti.protunnext.generated.CertificateRefreshResult as Renewal
import io.github.rikirsti.protunnext.generated.ErrorEvent
import org.junit.Assert.*
import org.junit.Test

class RenewalTest {
    @Test fun activeAccountAloneReceivesCommands() {
        for (owner in listOf(null, "b")) {
            assertEquals(Delivery.BACKGROUND, delivery(owner, "a", false, true))
            assertEquals(Delivery.BACKGROUND, delivery(owner, "a", false, false))
        }
        assertEquals(Delivery.SELECTOR, delivery("a", "a", false, true))
        assertEquals(Delivery.INVALIDATE, delivery("a", "a", false, false))
        assertEquals(Delivery.DEFER, delivery("a", "a", true, false))
    }

    @Test fun manualAndWorkerResultsDriveOneQueue() {
        for (worker in listOf(false, true)) {
            for (selector in listOf(false, true)) {
                for (at in listOf(0uL, 100uL, ULong.MAX_VALUE)) {
                    val expected = Plan(Action.REPLACE, at)
                    assertEquals(expected, plan(Renewal.Success(1u, 2u, at), worker, selector))
                    assertEquals(expected, plan(Renewal.NotDue(at), worker, selector))
                    val error = ErrorEvent.CertificateRefreshFatalError
                    assertEquals(expected, plan(Renewal.Failed(error, true, at), worker, selector))
                    assertEquals(Plan(Action.NONE), plan(Renewal.Failed(error, false, null), worker, selector))
                }
                val decision = if (selector) Action.NONE else Action.LOGIN
                assertEquals(Plan(decision), plan(Renewal.SessionNeeded, worker, selector))
                for (result in listOf(Renewal.Cancelled, Renewal.SkippedConnectionActive))
                    assertEquals(Plan(Action.NONE), plan(result, worker, selector))
                assertEquals(Plan(if (worker) Action.NONE else Action.CANCEL), plan(Renewal.Disabled, worker, selector))
            }
        }
    }

    @Test fun restartPreservesRetriesAndDisconnectReplacesThem() {
        assertEquals(Plan(Action.KEEP, 42u), resumePlan(42u, false))
        assertEquals(Plan(Action.REPLACE, 42u), resumePlan(42u, true))
        assertEquals(Plan(Action.CANCEL), resumePlan(null, true))
        assertEquals(Plan(Action.CANCEL), resumePlan(null, false))
    }

    @Test fun delayIsMonotoneAndNeverWraps() {
        val times = listOf(0uL, 1uL, 2uL, 100uL, Long.MAX_VALUE.toULong(), ULong.MAX_VALUE)
        for (now in listOf(0L, 1001L, Long.MAX_VALUE)) {
            val delays = times.map { delayMillis(it, now) }
            assertEquals(delays.sorted(), delays)
            assertTrue(delays.all { it >= 0 })
        }
        assertEquals(999L, delayMillis(2u, 1001))
    }
}
