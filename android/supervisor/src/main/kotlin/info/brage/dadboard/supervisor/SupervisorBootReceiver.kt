package info.brage.dadboard.supervisor

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class SupervisorBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.action ?: return
        if (
            action == Intent.ACTION_BOOT_COMPLETED ||
            action == Intent.ACTION_LOCKED_BOOT_COMPLETED ||
            action == Intent.ACTION_MY_PACKAGE_REPLACED
        ) {
            SupervisorAdminReceiver.applyPolicies(context)
            ApkSyncJobService.schedule(context)
            SupervisorAdminReceiver.launchDashboard(context)
        }
    }
}
