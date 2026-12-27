package info.brage.dadboard

import android.app.admin.DeviceAdminReceiver
import android.app.admin.DevicePolicyManager
import android.app.admin.SystemUpdatePolicy
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.provider.Settings

class AdminReceiver : DeviceAdminReceiver() {
    companion object {
        fun component(ctx: Context) = ComponentName(ctx, AdminReceiver::class.java)

        fun applyDeviceOwnerPolicies(ctx: Context) {
            val dpm = ctx.getSystemService(Context.DEVICE_POLICY_SERVICE) as DevicePolicyManager
            val admin = component(ctx)
            if (!dpm.isDeviceOwnerApp(ctx.packageName)) return
            dpm.setLockTaskPackages(admin, arrayOf(ctx.packageName, "com.android.settings"))
            dpm.setSystemUpdatePolicy(admin, SystemUpdatePolicy.createPostponeInstallPolicy())
            dpm.setTimeZone(admin, "Europe/Oslo")
            dpm.setAutoTimeEnabled(admin, true)
            try {
                dpm.setGlobalSetting(admin, Settings.Global.STAY_ON_WHILE_PLUGGED_IN, "3")
            } catch (_: Throwable) {}
            try {
                dpm.setPermissionGrantState(
                    admin,
                    ctx.packageName,
                    android.Manifest.permission.RECORD_AUDIO,
                    DevicePolicyManager.PERMISSION_GRANT_STATE_GRANTED
                )
            } catch (_: Throwable) {}
        }
    }

    override fun onEnabled(context: Context, intent: Intent) {
        applyDeviceOwnerPolicies(context)
    }
}
