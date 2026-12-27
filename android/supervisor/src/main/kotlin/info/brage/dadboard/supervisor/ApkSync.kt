package info.brage.dadboard.supervisor

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.util.Log
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL

/**
 * Checks `GET /api/tablet/apk/latest`, downloads a newer `info.brage.dadboard` APK and installs it
 * silently as Device Owner. Locked to `info.brage.dadboard`: it never updates itself.
 */
class ApkSync(private val ctx: Context) {
    companion object {
        private const val TAG = "DadboardSupervisor"
        private val LOCK = Any()
    }

    fun run() = synchronized(LOCK) {
        try {
            sync()
        } catch (t: Throwable) {
            Log.w(TAG, "APK sync check failed: $t")
        }
    }

    private fun sync() {
        SupervisorAdminReceiver.applyPolicies(ctx)
        val cfg = SupervisorConfig.load(ctx)
        if (cfg.tabletToken.isBlank()) {
            Log.w(TAG, "Skipping APK sync: empty tablet_token in assets/config.json")
            return
        }

        val base = cfg.serverBaseUrl.trimEnd('/')
        val latestVersion = fetchLatestVersionCode(base, cfg.tabletToken) ?: return
        val installedVersion = installedDashboardVersionCode()
        if (latestVersion <= installedVersion) {
            return
        }

        Log.i(TAG, "Newer dashboard APK available: latest=$latestVersion > installed=$installedVersion")
        val tmpApk = File(ctx.cacheDir, "dadboard-$latestVersion.apk")
        try {
            if (!downloadApk("$base/api/tablet/apk/$latestVersion", cfg.tabletToken, tmpApk)) {
                Log.w(TAG, "Failed downloading dashboard APK $latestVersion")
                return
            }
            installDashboardApk(tmpApk, latestVersion)
        } finally {
            tmpApk.delete()
        }
    }

    @Suppress("DEPRECATION")
    private fun installedDashboardVersionCode(): Long = try {
        val info = ctx.packageManager.getPackageInfo(SupervisorAdminReceiver.DASHBOARD_PACKAGE, 0)
        info.longVersionCode
    } catch (_: Throwable) {
        0L
    }

    private fun fetchLatestVersionCode(baseUrl: String, token: String): Long? {
        val conn = (URL("$baseUrl/api/tablet/apk/latest").openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = 15_000
            readTimeout = 15_000
            setRequestProperty("Authorization", "Bearer $token")
        }
        return try {
            if (conn.responseCode != HttpURLConnection.HTTP_OK) return null
            val body = conn.inputStream.bufferedReader().use { it.readText() }
            val code = JSONObject(body).optLong("version_code", 0L)
            if (code > 0L) code else null
        } finally {
            conn.disconnect()
        }
    }

    private fun downloadApk(url: String, token: String, dest: File): Boolean {
        val conn = (URL(url).openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = 15_000
            readTimeout = 60_000
            setRequestProperty("Authorization", "Bearer $token")
        }
        return try {
            if (conn.responseCode != HttpURLConnection.HTTP_OK) return false
            conn.inputStream.use { input ->
                FileOutputStream(dest).use { out ->
                    val buf = ByteArray(8192)
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        out.write(buf, 0, n)
                    }
                    out.flush()
                }
            }
            dest.length() > 0L
        } finally {
            conn.disconnect()
        }
    }

    private fun installDashboardApk(apkFile: File, versionCode: Long) {
        val installer = ctx.packageManager.packageInstaller
        val sessionParams = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            // Hard-pinned to dashboard package: supervisor NEVER updates itself or any other package.
            setAppPackageName(SupervisorAdminReceiver.DASHBOARD_PACKAGE)
            setSize(apkFile.length())
        }
        val sessionId = installer.createSession(sessionParams)
        var committed = false
        try {
            installer.openSession(sessionId).use { session ->
                session.openWrite("dadboard-$versionCode.apk", 0, apkFile.length()).use { out ->
                    FileInputStream(apkFile).use { input ->
                        val buf = ByteArray(8192)
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            out.write(buf, 0, n)
                        }
                    }
                    session.fsync(out)
                }
                val callbackIntent = Intent(ctx, SupervisorInstallReceiver::class.java)
                val pi = PendingIntent.getBroadcast(
                    ctx,
                    versionCode.toInt(),
                    callbackIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
                )
                session.commit(pi.intentSender)
                committed = true
            }
        } finally {
            if (!committed) {
                try { installer.abandonSession(sessionId) } catch (_: Throwable) {}
            }
        }
    }
}
