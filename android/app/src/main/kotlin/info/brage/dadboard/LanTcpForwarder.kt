package info.brage.dadboard

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import java.io.Closeable
import java.net.Socket

/**
 * ~40-LOC dumb TCP byte-forwarder helper for tablet-only TV control fallback (if no Pi LAN Anchor).
 * Explicitly binds sockets to TRANSPORT_WIFI so LAN access to 192.168.10.87:5555 survives even
 * when Android marks Wi-Fi as !NET_CAPABILITY_VALIDATED during WAN outages.
 */
class LanTcpForwarder(private val context: Context) {
    private fun findWifiNetwork(): Network? {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        return cm.allNetworks.firstOrNull { net ->
            cm.getNetworkCapabilities(net)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
    }

    fun openLanSocket(host: String, port: Int, onChunk: (ByteArray) -> Unit, onClose: () -> Unit): Closeable {
        val wifi = findWifiNetwork() ?: error("No active TRANSPORT_WIFI network")
        val socket: Socket = wifi.socketFactory.createSocket(host, port)
        val reader = Thread {
            val buf = ByteArray(4096)
            try {
                val input = socket.getInputStream()
                while (!socket.isClosed) {
                    val n = input.read(buf)
                    if (n <= 0) break
                    onChunk(buf.copyOf(n))
                }
            } catch (_: Throwable) {
            } finally {
                try { socket.close() } catch (_: Throwable) {}
                onClose()
            }
        }
        reader.isDaemon = true
        reader.start()
        return Closeable {
            try { socket.close() } catch (_: Throwable) {}
        }
    }
}
