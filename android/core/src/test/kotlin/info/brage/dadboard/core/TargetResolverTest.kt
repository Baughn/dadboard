package info.brage.dadboard.core

import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test

class TargetResolverTest {

    @Test
    fun recoversAutomaticallyWhenAltiboxDhcpIpChanges() {
        var liveIp = "192.168.10.87"
        var mdnsCalls = 0
        val resolver = TargetResolver(initialAltiboxIp = "192.168.10.87") {
            mdnsCalls += 1
            listOf(liveIp)
        }

        // 1. Initial connect hits fast cached path with zero mDNS overhead
        val first = resolver.connect("altibox") { ip -> if (ip == liveIp) "sock1" else null }
        assertEquals("192.168.10.87" to "sock1", first)
        assertEquals(0, mdnsCalls)

        // 2. Router reboots and DHCP moves Altibox to .144 -> fast path fails, mDNS finds .144 and updates cache
        liveIp = "192.168.10.144"
        val second = resolver.connect("altibox") { ip -> if (ip == liveIp) "sock2" else null }
        assertEquals("192.168.10.144" to "sock2", second)
        assertEquals(1, mdnsCalls)
        assertEquals("192.168.10.144", resolver.lastKnownAltiboxIp)

        // 3. Subsequent connect hits newly cached .144 directly (zero mDNS calls)
        val third = resolver.connect("altibox") { ip -> if (ip == liveIp) "sock3" else null }
        assertEquals("192.168.10.144" to "sock3", third)
        assertEquals(1, mdnsCalls)
    }

    @Test
    fun returnsNullCleanlyWhenAltiboxIsUnreachable() {
        val resolver = TargetResolver(initialAltiboxIp = "192.168.10.87") {
            listOf("192.168.10.90")
        }
        assertNull(resolver.connect("altibox") { null })
        // Retains previous cached IP on complete outage
        assertEquals("192.168.10.87", resolver.lastKnownAltiboxIp)
    }
}
