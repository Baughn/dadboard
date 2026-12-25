package info.brage.dadboard

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap

/**
 * Compact dumb TCP byte-forwarder in `:ops` bound explicitly to TRANSPORT_WIFI
 * so LAN ADB access to the Altibox TV box survives even when Wi-Fi is marked
 * !NET_CAPABILITY_VALIDATED, with zero ADB/TV protocol logic on Android.
 */
class LanTcpForwarder(private val context: Context) {
    private data class ActiveStream(val socket: Socket, val out: OutputStream)
    private val streams = ConcurrentHashMap<Long, ActiveStream>()

    @Suppress("DEPRECATION")
    private fun findWifiNetwork(): Network? {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        return cm.allNetworks.firstOrNull { net ->
            cm.getNetworkCapabilities(net)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
    }

    fun tryOpenStream(
        streamId: Long,
        host: String,
        port: Int,
        connectTimeoutMs: Int = 2000,
        onChunk: (ByteArray) -> Unit,
        onClose: (error: String?) -> Unit
    ): Boolean {
        val socket = try {
            val wifi = findWifiNetwork()
            val s = wifi?.socketFactory?.createSocket() ?: Socket()
            s.connect(InetSocketAddress(host, port), connectTimeoutMs)
            s.tcpNoDelay = true
            s
        } catch (_: Throwable) {
            return false
        }

        val entry = ActiveStream(socket, socket.getOutputStream())
        streams[streamId] = entry

        val reader = Thread {
            val buf = ByteArray(8192)
            var closeErr: String? = null
            try {
                val input = socket.getInputStream()
                while (!socket.isClosed) {
                    val n = input.read(buf)
                    if (n <= 0) break
                    onChunk(buf.copyOf(n))
                }
            } catch (t: Throwable) {
                if (!socket.isClosed) closeErr = t.message
            } finally {
                streams.remove(streamId)
                try { socket.close() } catch (_: Throwable) {}
                onClose(closeErr)
            }
        }
        reader.isDaemon = true
        reader.start()
        return true
    }

    fun write(streamId: Long, data: ByteArray) {
        val entry = streams[streamId] ?: return
        try {
            synchronized(entry.out) {
                entry.out.write(data)
                entry.out.flush()
            }
        } catch (_: Throwable) {
            close(streamId)
        }
    }

    fun close(streamId: Long) {
        val entry = streams.remove(streamId) ?: return
        try { entry.socket.close() } catch (_: Throwable) {}
    }

    fun closeAll() {
        val ids = streams.keys.toList()
        for (id in ids) close(id)
    }
}
