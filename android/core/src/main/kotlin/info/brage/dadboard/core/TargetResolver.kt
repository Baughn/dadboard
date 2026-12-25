package info.brage.dadboard.core

/**
 * Pure, testable LAN target resolver for zero-static-IP environments.
 *
 * Strategy for logical target `"altibox"`:
 * 1. Try cached last-known IP first (fast path; initially seeded with "192.168.10.87").
 * 2. If connect fails (e.g. DHCP lease changed after router reboot), run mDNS discovery
 *    and try any newly discovered IPs, caching the winner for future calls.
 */
class TargetResolver(
    initialAltiboxIp: String = "192.168.10.87",
    private val mdnsDiscover: () -> List<String>
) {
    @Volatile
    var lastKnownAltiboxIp: String = initialAltiboxIp
        private set

    fun <T> connect(target: String, tryConnect: (ip: String) -> T?): Pair<String, T>? {
        if (target != "altibox") {
            val conn = tryConnect(target) ?: return null
            return target to conn
        }

        // Fast path: try last known IP first
        val cached = lastKnownAltiboxIp
        if (cached.isNotBlank()) {
            tryConnect(cached)?.let { return cached to it }
        }

        // DHCP may have changed: trigger dynamic mDNS discovery
        val discovered = mdnsDiscover().distinct().filter { it.isNotBlank() && it != cached }
        for (ip in discovered) {
            val conn = tryConnect(ip)
            if (conn != null) {
                lastKnownAltiboxIp = ip
                return ip to conn
            }
        }
        return null
    }
}
