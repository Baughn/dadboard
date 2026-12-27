package info.brage.dadboard.supervisor

import android.app.admin.DeviceAdminService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Android itself keeps this service bound for the Device Owner: from boot, and again after a crash,
 * without the background limits that can hold back jobs.
 */
class SupervisorService : DeviceAdminService() {
    private companion object {
        const val FIRST_CHECK_SECONDS = 30L
        const val PERIOD_SECONDS = 900L
    }

    private val worker = Executors.newSingleThreadScheduledExecutor()

    override fun onCreate() {
        super.onCreate()
        worker.scheduleWithFixedDelay({ ApkSync(this).run() }, FIRST_CHECK_SECONDS, PERIOD_SECONDS, TimeUnit.SECONDS)
    }

    override fun onDestroy() {
        worker.shutdownNow()
        super.onDestroy()
    }
}
