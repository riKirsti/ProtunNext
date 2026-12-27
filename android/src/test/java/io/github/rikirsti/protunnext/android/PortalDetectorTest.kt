package io.github.rikirsti.protunnext.android

import io.github.rikirsti.protunnext.generated.CaptivePortalCanary
import org.junit.Assert.*
import org.junit.Test

class PortalDetectorTest {
    @Test fun selectsCanaryAndChecksRedirects() {
        assertEquals(4, CaptivePortalCanary.values().map { canaryUrl(it) }.toSet().size)
        assertEquals(canaryUrl(CaptivePortalCanary.GOOGLE), canaryUrl(null))
        val base = "http://example.com/probe"
        assertNull(loginUrl(base, 204, null))
        assertNull(loginUrl(base, 302, "javascript:alert(1)"))
        assertNull(loginUrl(base, 302, "https://user@example.org/"))
        assertEquals("http://example.com/login", loginUrl(base, 302, "/login"))
        assertEquals("https://example.org/", loginUrl(base, 307, "https://example.org/"))
    }
}
