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

internal fun canaryUrl(choice: CaptivePortalCanary?): String? = when (choice) {
    CaptivePortalCanary.APPLE -> "http://captive.apple.com/hotspot-detect.html"
    CaptivePortalCanary.MICROSOFT -> "http://www.msftconnecttest.com/connecttest.txt"
    CaptivePortalCanary.FIREFOX -> "http://detectportal.firefox.com/success.txt"
    null -> null
    CaptivePortalCanary.GOOGLE -> "http://connectivitycheck.gstatic.com/generate_204"
}

// Never follow a redirect or send a portal URL back over the network.
internal fun loginUrl(base: String, code: Int, location: String?, body: String = ""): String? {
    if (code == 200) {
        val expected = when (base) {
            canaryUrl(CaptivePortalCanary.FIREFOX) -> body.trim() == "success"
            canaryUrl(CaptivePortalCanary.MICROSOFT) -> body.trim() == "Microsoft Connect Test"
            canaryUrl(CaptivePortalCanary.APPLE) -> body.contains("<title>Success</title>", ignoreCase = true) &&
                body.contains("<body>Success</body>", ignoreCase = true)
            else -> false
        }
        return if (expected) null else base
    }
    if (code !in 300..399 || location.isNullOrBlank() || location.length > 8192) return null
    return runCatching {
        URI(base).resolve(location).takeIf {
            it.scheme?.lowercase() in setOf("http", "https") && it.host != null && it.userInfo == null
        }?.toASCIIString()
    }.getOrNull()
}

internal class PortalDetector(
    private val post: (() -> Unit) -> Unit,
    report: (String) -> Boolean,
    notifyApp: (String) -> Unit
) : CaptivePortalHost {
    private val worker = ThreadPoolExecutor(1, 1, 10, TimeUnit.SECONDS,
        ArrayBlockingQueue<Runnable>(1)).apply { allowCoreThreadTimeOut(true) }
    private var active: Future<*>? = null
    private var network: Network? = null
    private var target: String? = null
    private val delivery = PortalDelivery(report, notifyApp)

    override fun configureCanary(canary: CaptivePortalCanary?) = post {
        target = canaryUrl(canary)
        schedule()
    }

    override fun onCaptivePortalDetected(captivePortalUrl: String) = post {
        delivery.acknowledge(captivePortalUrl)
    }

    fun select(next: Network?) {
        if (network == next) return
        network = next
        schedule()
    }

    private fun schedule() {
        active?.cancel(true)
        worker.purge()
        val ticket = delivery.advance()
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
                    val body = if (code == 200 && !destination.endsWith("/generate_204")) {
                        request.inputStream.use { it.readNBytes(1024).decodeToString() }
                    } else ""
                    loginUrl(destination, code, request.getHeaderField("Location"), body)
                } finally {
                    request.disconnect()
                }
            } catch (_: Exception) { null }
            if (result != null) post {
                delivery.offer(ticket, result)
            }
        }
    }

    fun close() {
        delivery.advance()
        active?.cancel(true)
        worker.shutdownNow()
    }
}


// Confined to the service control handler. A late acknowledgement must not
// publish a URL from a previous network, even when both portals use the same URL.
internal class PortalDelivery(
    private val report: (String) -> Boolean,
    private val publish: (String) -> Unit
) {
    private var revision = 0L
    private var pending: Pair<Long, String>? = null
    private var deferred: String? = null

    fun advance(): Long {
        deferred = null
        return ++revision
    }

    fun offer(ticket: Long, url: String) {
        if (ticket != revision) return
        if (pending != null) deferred = url
        else if (report(url)) pending = ticket to url
    }

    fun acknowledge(url: String) {
        val event = pending ?: return
        if (event.second != url) return
        pending = null
        if (event.first == revision) publish(url)
        deferred?.let {
            deferred = null
            offer(revision, it)
        }
    }
}
