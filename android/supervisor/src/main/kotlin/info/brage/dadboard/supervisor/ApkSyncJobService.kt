package info.brage.dadboard.supervisor

import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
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
import java.util.concurrent.Executors

/**
 * Periodic (15 min, persisted across reboots) installer job.
 * Checks `GET /api/tablet/apk/latest`, downloads newer `info.brage.dadboard` APKs,
 * and installs them silently via Device Owner `PackageInstaller`.
 * Strictly locked to `info.brage.dadboard` — NEVER updates itself.
 */
class ApkSyncJobService : JobService() {
    companion object {
        const val JOB_ID = 1001
        private const val PERIOD_MS = 15L * 60L * 1000L
        private const val TAG = "DadboardSupervisor"

        fun schedule(ctx: Context) {
            val js = ctx.getSystemService(Context.JOB_SCHEDULER_SERVICE) as JobScheduler
            if (js.getPendingJob(JOB_ID) != null) return
            val info = JobInfo.Builder(JOB_ID, ComponentName(ctx, ApkSyncJobService::class.java))
                .setPeriodic(PERIOD_MS)
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                .setPersisted(true)
                .build()
            val res = js.schedule(info)
            Log.i(TAG, "Scheduled ApkSyncJobService (job=$JOB_ID, result=$res)")
        }
    }

    private val worker = Executors.newSingleThreadExecutor()

    override fun onStartJob(params: JobParameters): Boolean {
        worker.execute {
            try {
                runSync()
            } catch (t: Throwable) {
                Log.w(TAG, "APK sync check failed: ${t.message}")
            } finally {
                jobFinished(params, false)
            }
        }
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean = true

    override fun onDestroy() {
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun runSync() {
        SupervisorAdminReceiver.applyPolicies(this)
        val cfg = SupervisorConfig.load(this)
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
        val tmpApk = File(cacheDir, "dadboard-$latestVersion.apk")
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
        val info = packageManager.getPackageInfo(SupervisorAdminReceiver.DASHBOARD_PACKAGE, 0)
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
        val installer = packageManager.packageInstaller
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
                val callbackIntent = Intent(this, SupervisorInstallReceiver::class.java)
                val pi = PendingIntent.getBroadcast(
                    this,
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
