package io.github.rikirsti.protunnext.android

import android.content.Context
import androidx.work.*
import io.github.rikirsti.protunnext.generated.*
import io.github.rikirsti.protunnext.generated.CertificateRefreshResult as Renewal
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
import java.util.concurrent.TimeUnit

data class RenewalOptions(
    val config: CertificateRefreshConfig,
    val enabled: (String) -> Boolean = { true },
    val scheduler: (() -> WorkManager)? = null,
)

internal enum class Delivery { BACKGROUND, SELECTOR, INVALIDATE, DEFER }

internal fun delivery(activeId: String?, id: String, scheduled: Boolean, selector: Boolean) = when {
    activeId != id -> Delivery.BACKGROUND
    selector -> Delivery.SELECTOR
    scheduled -> Delivery.DEFER
    else -> Delivery.INVALIDATE
}

internal enum class Action { KEEP, REPLACE, CANCEL, NONE, LOGIN }
internal data class Plan(val action: Action, val time: ULong? = null)

internal fun plan(result: Renewal, scheduled: Boolean, supplied: Boolean): Plan {
    val at = when (result) {
        Renewal.Cancelled, Renewal.SkippedConnectionActive -> return Plan(Action.NONE)
        Renewal.SessionNeeded -> return Plan(if (supplied) Action.NONE else Action.LOGIN)
        Renewal.Disabled -> null
        is Renewal.NotDue -> result.nextAttemptAt
        is Renewal.Success -> result.nextAttemptAt
        is Renewal.Failed -> result.nextAttemptAt ?: return Plan(Action.NONE)
    }
    return when {
        at != null -> Plan(Action.REPLACE, at)
        scheduled -> Plan(Action.NONE)
        else -> Plan(Action.CANCEL)
    }
}

internal fun delayMillis(epoch: ULong, now: Long): Long {
    val safe = epoch.coerceAtMost((Long.MAX_VALUE / 1000).toULong()).toLong()
    return (safe * 1000 - now.coerceAtLeast(0)).coerceAtLeast(0)
}

internal fun resumePlan(at: ULong?, ended: Boolean) = when {
    at == null -> Plan(Action.CANCEL)
    ended -> Plan(Action.REPLACE, at)
    else -> Plan(Action.KEEP, at)
}

class Renewals internal constructor(
    context: Context,
    private val cache: CacheStore,
    private val options: RenewalOptions,
) {
    private val jobs = options.scheduler ?: { WorkManager.getInstance(context) }
    internal val locks = Coordinator.fileBased(context.noBackupFilesDir.absolutePath)
    private val manager = CertificateManager(options.config, locks, object : RefreshPolicy {
        override fun shouldScheduleRefresh(userId: String) = options.enabled(userId)
    })
    private val requests = Channel<String>(Channel.BUFFERED)
    val selectorRequests = requests.receiveAsFlow()
    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
    private var active: Pair<String, Connection>? = null
    private val epochs = mutableMapOf<String, Long>()

    @Synchronized internal fun started(id: String, connection: Connection) {
        active = id to connection
    }
    @Synchronized internal fun stopped(connection: Connection) {
        val (id, live) = active ?: return
        if (live === connection) {
            active = null
            resume(id, true)
        }
    }

    @Synchronized private fun apply(id: String, epoch: Long, plan: Plan) {
        if (generation(id) != epoch) return
        val key = "pn-renew-" + cache.prefix(id)
        when (plan.action) {
            Action.LOGIN -> requests.trySend(id)
            Action.CANCEL -> jobs().cancelUniqueWork(key)
            Action.NONE -> Unit
            else -> {
                val request = OneTimeWorkRequestBuilder<RenewalWorker>()
                    .setInputData(workDataOf("account" to id))
                    .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                    .setInitialDelay(delayMillis(checkNotNull(plan.time), System.currentTimeMillis()), TimeUnit.MILLISECONDS)
                    .build()
                val mode = if (plan.action == Action.KEEP) ExistingWorkPolicy.KEEP else ExistingWorkPolicy.REPLACE
                jobs().enqueueUniqueWork(key, mode, request)
            }
        }
    }

    @Synchronized private fun generation(id: String) = epochs[id] ?: 0L

    fun resume(userId: String) = resume(userId, false)
    private fun resume(id: String, ended: Boolean) {
        val epoch = generation(id)
        scope.launch {
            val time = nextRefreshAt(id)
            apply(id, epoch, resumePlan(time, ended))
        }
    }

    suspend fun nextRefreshAt(userId: String): ULong? = withContext(Dispatchers.IO) {
        manager.nextRefreshAt(userId, cache.forUser(userId))
    }

    suspend fun forceRefresh(userId: String, invalidate: Boolean = false) =
        renew(userId, false, null, invalidate)
    suspend fun feedSelector(userId: String, selector: ForkSelectorInfo) =
        renew(userId, false, selector, false)
    internal suspend fun scheduled(id: String) = renew(id, true, null, false)

    private suspend fun renew(id: String, scheduled: Boolean, selector: ForkSelectorInfo?, invalidate: Boolean): Renewal =
        withContext(Dispatchers.IO) {
            val epoch = generation(id)
            synchronized(this@Renewals) {
                val owner = active
                val route = delivery(owner?.first, id, scheduled, selector != null)
                when (route) {
                    Delivery.SELECTOR -> checkNotNull(owner).second.provideApiForkSelector(checkNotNull(selector))
                    Delivery.INVALIDATE -> checkNotNull(owner).second.invalidateCertificate()
                    else -> Unit
                }
                if (route != Delivery.BACKGROUND) return@withContext Renewal.SkippedConnectionActive
            }
            val store = cache.forUser(id)
            val result = when {
                scheduled -> manager.runScheduled(id, store)
                selector != null -> manager.feedSelector(id, store, selector)
                else -> manager.forceRefresh(id, store, invalidate)
            }
            apply(id, epoch, plan(result, scheduled, selector != null))
            result
        }

    internal fun clear(id: String) {
        synchronized(this) {
            epochs[id] = generation(id) + 1
            apply(id, generation(id), Plan(Action.CANCEL))
        }
        manager.clearCache(id, cache.forUser(id))
    }

    suspend fun forget(userId: String) = withContext(Dispatchers.IO) { clear(userId) }
}

class RenewalWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result {
        val account = inputData.getString("account") ?: return Result.failure()
        val core = ProtunNextCore.instance ?: return Result.retry()
        core.renewals?.scheduled(account)
        return Result.success()
    }
}
