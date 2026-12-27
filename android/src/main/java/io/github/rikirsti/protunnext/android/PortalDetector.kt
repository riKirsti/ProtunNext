package io.github.rikirsti.protunnext.android

import android.net.Network
import io.github.rikirsti.protunnext.generated.CaptivePortalCanary
import io.github.rikirsti.protunnext.generated.CaptivePortalHost
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.Future

internal fun canaryUrl(choice: CaptivePortalCanary?): String = when (choice) {
    CaptivePortalCanary.APPLE -> "http://captive.apple.com/hotspot-detect.html"
    CaptivePortalCanary.MICROSOFT -> "http://www.msftconnecttest.com/connecttest.txt"
    CaptivePortalCanary.FIREFOX -> "http://detectportal.firefox.com/success.txt"
    CaptivePortalCanary.GOOGLE, null -> "http://connectivitycheck.gstatic.com/generate_204"
}

// Never follow a redirect or send a portal URL back over the network.
internal fun loginUrl(base: String, code: Int, location: String?): String? {
    if (code == 200) return base
    if (code !in 300..399 || location.isNullOrBlank() || location.length > 8192) return null
    return runCatching {
        URI(base).resolve(location).takeIf {
            it.scheme?.lowercase() in setOf("http", "https") && it.host != null && it.userInfo == null
        }?.toASCIIString()
    }.getOrNull()
}

internal class PortalDetector(
    private val post: (() -> Unit) -> Unit,
    private val report: (String) -> Boolean,
    private val notifyApp: (String) -> Unit
) : CaptivePortalHost {
    private val worker = ThreadPoolExecutor(1, 1, 10, TimeUnit.SECONDS,
        ArrayBlockingQueue<Runnable>(1)).apply { allowCoreThreadTimeOut(true) }
    private var active: Future<*>? = null
    private var network: Network? = null
    private var target: String? = null
    private var revision = 0L
    private var pending: Pair<Long, String>? = null
    private var deferred: String? = null

    override fun configureCanary(canary: CaptivePortalCanary?) = post {
        target = canaryUrl(canary)
        schedule()
    }

    override fun onCaptivePortalDetected(captivePortalUrl: String) = post {
        val event = pending
        pending = null
        if (event == (revision to captivePortalUrl)) notifyApp(captivePortalUrl)
        deferred?.let { deferred = null; deliver(it) }
    }

    private fun deliver(url: String) {
        if (pending != null) deferred = url
        else if (report(url)) pending = revision to url
    }

    fun select(next: Network?) {
        if (network == next) return
        network = next
        schedule()
    }

    private fun schedule() {
        active?.cancel(true)
        deferred = null
        worker.purge()
        val ticket = ++revision
        val uplink = network ?: return
        val destination = target ?: return
        active = worker.submit {
            val result = try {
                val request = uplink.openConnection(URL(destination)) as HttpURLConnection
                try {
                    request.instanceFollowRedirects = false
                    request.useCaches = false
                    request.connectTimeout = 3000
                    request.readTimeout = 3000
                    val code = request.responseCode
                    if (code == 200 && !destination.endsWith("/generate_204")) null
                    else loginUrl(destination, code, request.getHeaderField("Location"))
                } finally {
                    request.disconnect()
                }
            } catch (_: Exception) { null }
            if (result != null) post {
                if (ticket == revision) deliver(result)
            }
        }
    }

    fun close() {
        ++revision
        active?.cancel(true)
        worker.shutdownNow()
    }
}
