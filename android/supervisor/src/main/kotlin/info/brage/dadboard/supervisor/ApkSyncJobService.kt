package info.brage.dadboard.supervisor

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.util.Log
import java.util.concurrent.Executors

/**
 * Second trigger for [ApkSync], every 15 min. Android may hold back the jobs of an app without
 * a UI (standby bucket NEVER), so [SupervisorService] is the one that has to work.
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
                ApkSync(this).run()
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
}
