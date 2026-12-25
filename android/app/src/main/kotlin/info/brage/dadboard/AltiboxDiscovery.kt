package info.brage.dadboard

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import java.net.Inet4Address
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Dynamically discovers the Altibox Modell A box IP on the apartment LAN using Android's
 * built-in NsdManager (mDNS) so Dadboard never depends on static DHCP reservations.
 * Matches the verified Cast UUID or friendly name ("TV i stuen").
 */
class AltiboxDiscovery(private val context: Context) {
    companion object {
        private const val ALTIBOX_CAST_UUID_CLEAN = "2ff83ce85c7dbd3090d91cd7f9bfbf6d"
        private const val ALTIBOX_FRIENDLY_NAME = "TV i stuen"
    }

    @Suppress("DEPRECATION")
    fun discoverIps(timeoutMs: Long = 3500L): List<String> {
        val nsd = context.getSystemService(Context.NSD_SERVICE) as? NsdManager ?: return emptyList()
        val found = CopyOnWriteArrayList<String>()
        val latch = CountDownLatch(1)
        val listeners = mutableListOf<NsdManager.DiscoveryListener>()

        fun startType(serviceType: String) {
            val listener = object : NsdManager.DiscoveryListener {
                override fun onStartDiscoveryFailed(type: String, errorCode: Int) {}
                override fun onStopDiscoveryFailed(type: String, errorCode: Int) {}
                override fun onDiscoveryStarted(type: String) {}
                override fun onDiscoveryStopped(type: String) {}
                override fun onServiceLost(serviceInfo: NsdServiceInfo) {}
                override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                    val name = serviceInfo.serviceName ?: ""
                    val looksLikeAltibox = name.contains(ALTIBOX_FRIENDLY_NAME, ignoreCase = true) ||
                        name.replace("-", "").contains(ALTIBOX_CAST_UUID_CLEAN, ignoreCase = true) ||
                        serviceType == "_googlecast._tcp."
                    if (!looksLikeAltibox) return

                    try {
                        nsd.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                            override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {}
                            override fun onServiceResolved(info: NsdServiceInfo) {
                                val attrs = info.attributes
                                val idVal = attrs["id"]?.toString(Charsets.UTF_8)?.replace("-", "") ?: ""
                                val fnVal = attrs["fn"]?.toString(Charsets.UTF_8) ?: ""
                                val matched = serviceType == "_androidtvremote2._tcp." &&
                                    info.serviceName.contains(ALTIBOX_FRIENDLY_NAME, ignoreCase = true) ||
                                    idVal.equals(ALTIBOX_CAST_UUID_CLEAN, ignoreCase = true) ||
                                    fnVal.contains(ALTIBOX_FRIENDLY_NAME, ignoreCase = true)
                                val host = info.host
                                if (matched && host is Inet4Address) {
                                    host.hostAddress?.let { ip ->
                                        found.add(ip)
                                        latch.countDown()
                                    }
                                }
                            }
                        })
                    } catch (_: Throwable) {}
                }
            }
            listeners.add(listener)
            try {
                nsd.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, listener)
            } catch (_: Throwable) {}
        }

        try {
            startType("_androidtvremote2._tcp.")
            startType("_googlecast._tcp.")
            latch.await(timeoutMs, TimeUnit.MILLISECONDS)
        } finally {
            for (l in listeners) {
                try { nsd.stopServiceDiscovery(l) } catch (_: Throwable) {}
            }
        }
        return found.distinct()
    }
}
