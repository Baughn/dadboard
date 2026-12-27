package info.brage.dadboard.supervisor

import android.Manifest
import android.app.admin.DeviceAdminReceiver
import android.app.admin.DevicePolicyManager
import android.app.admin.SystemUpdatePolicy
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.PersistableBundle
import android.provider.Settings
import android.util.Log

/**
 * Truly-frozen Android Device Owner receiver.
 * Holds device policies, delegates LockTask + RECORD_AUDIO to `info.brage.dadboard`,
 * and schedules periodic dashboard APK checks via JobScheduler. Never updates itself.
 */
class SupervisorAdminReceiver : DeviceAdminReceiver() {
    companion object {
        const val DASHBOARD_PACKAGE = "info.brage.dadboard"
        private const val DASHBOARD_ACTIVITY = "info.brage.dadboard.MainActivity"
        private const val TAG = "DadboardSupervisor"

        fun component(ctx: Context) = ComponentName(ctx, SupervisorAdminReceiver::class.java)

        fun applyPolicies(ctx: Context) {
            val dpm = ctx.getSystemService(Context.DEVICE_POLICY_SERVICE) as DevicePolicyManager
            val admin = component(ctx)
            if (!dpm.isDeviceOwnerApp(ctx.packageName)) return
            try {
                dpm.setLockTaskPackages(
                    admin,
                    arrayOf(DASHBOARD_PACKAGE, "com.android.settings", ctx.packageName)
                )
            } catch (t: Throwable) {
                Log.w(TAG, "setLockTaskPackages failed: ${t.message}")
            }
            try {
                dpm.setSystemUpdatePolicy(admin, SystemUpdatePolicy.createPostponeInstallPolicy())
            } catch (_: Throwable) {}
            try {
                dpm.setTimeZone(admin, "Europe/Oslo")
                dpm.setAutoTimeEnabled(admin, true)
            } catch (_: Throwable) {}
            try {
                dpm.setGlobalSetting(admin, Settings.Global.STAY_ON_WHILE_PLUGGED_IN, "3")
            } catch (_: Throwable) {}
            try {
                dpm.setPermissionGrantState(
                    admin,
                    DASHBOARD_PACKAGE,
                    Manifest.permission.RECORD_AUDIO,
                    DevicePolicyManager.PERMISSION_GRANT_STATE_GRANTED
                )
            } catch (_: Throwable) {}
        }

        fun launchDashboard(ctx: Context) {
            try {
                val intent = Intent().apply {
                    component = ComponentName(DASHBOARD_PACKAGE, DASHBOARD_ACTIVITY)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED)
                }
                ctx.startActivity(intent)
            } catch (t: Throwable) {
                Log.w(TAG, "launchDashboard failed: ${t.message}")
            }
        }
    }

    override fun onEnabled(context: Context, intent: Intent) {
        Log.i(TAG, "Supervisor Device Admin enabled")
        applyPolicies(context)
        ApkSyncJobService.schedule(context)
    }

    override fun onTransferOwnershipComplete(context: Context, bundle: PersistableBundle?) {
        Log.i(TAG, "Device Owner transfer complete; applying policies and scheduling APK sync")
        applyPolicies(context)
        ApkSyncJobService.schedule(context)
        launchDashboard(context)
    }
}
