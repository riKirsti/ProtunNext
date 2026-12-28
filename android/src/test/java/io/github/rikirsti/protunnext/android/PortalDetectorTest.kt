package io.github.rikirsti.protunnext.android

import io.github.rikirsti.protunnext.generated.CaptivePortalCanary
import org.junit.Assert.*
import org.junit.Test

class PortalDetectorTest {
    @Test fun rejectsResultsFromPriorNetworks() {
        val sent = mutableListOf<String>()
        val delivered = mutableListOf<String>()
        val queue = PortalDelivery({ sent.add(it) }, { delivered.add(it) })
        val old = queue.advance()
        queue.offer(old, "same")
        val next = queue.advance()
        queue.offer(old, "obsolete")
        queue.offer(next, "same")
        assertEquals(listOf("same"), sent)
        queue.acknowledge("same")
        assertTrue(delivered.isEmpty())
        assertEquals(listOf("same", "same"), sent)
        queue.acknowledge("same")
        queue.acknowledge("same")
        assertEquals(listOf("same"), delivered)
    }

    @Test fun selectsCanaryAndChecksRedirects() {
        assertEquals(4, CaptivePortalCanary.values().map { canaryUrl(it) }.toSet().size)
        assertNull(canaryUrl(null))
        val base = "http://example.com/probe"
        val firefox = checkNotNull(canaryUrl(CaptivePortalCanary.FIREFOX))
        val apple = checkNotNull(canaryUrl(CaptivePortalCanary.APPLE))
        val microsoft = checkNotNull(canaryUrl(CaptivePortalCanary.MICROSOFT))
        assertNull(loginUrl(firefox, 200, null, "success\n"))
        assertNull(loginUrl(apple, 200, null, "<TITLE>Success</TITLE><BODY>Success</BODY>"))
        assertNull(loginUrl(microsoft, 200, null, "Microsoft Connect Test"))
        assertEquals(apple, loginUrl(apple, 200, null, "<html>login</html>"))
        assertNull(loginUrl(base, 204, null))
        assertNull(loginUrl(base, 302, "javascript:alert(1)"))
        assertNull(loginUrl(base, 302, "https://user@example.org/"))
        assertEquals("http://example.com/login", loginUrl(base, 302, "/login"))
        assertEquals("https://example.org/", loginUrl(base, 307, "https://example.org/"))
    }

    @Test fun discardsDeferredResultsAfterMultipleNetworkChanges() {
        val sent = mutableListOf<String>()
        val delivered = mutableListOf<String>()
        val queue = PortalDelivery({ sent.add(it) }, { delivered.add(it) })
        queue.offer(queue.advance(), "initial")
        val intermediate = queue.advance()
        queue.offer(intermediate, "stale")
        val current = queue.advance()
        queue.offer(intermediate, "late")
        queue.acknowledge("unexpected")
        queue.acknowledge("initial")
        assertEquals(listOf("initial"), sent)
        queue.offer(current, "current")
        queue.acknowledge("initial")
        queue.acknowledge("current")
        assertEquals(listOf("initial", "current"), sent)
        assertEquals(listOf("current"), delivered)
    }
}
