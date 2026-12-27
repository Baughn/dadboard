package info.brage.dadboard.supervisor

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.util.Log

class SupervisorInstallReceiver : BroadcastReceiver() {
    companion object {
        private const val TAG = "DadboardSupervisor"
    }

    override fun onReceive(context: Context, intent: Intent) {
        val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
        val message = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: ""
        val pkg = intent.getStringExtra(PackageInstaller.EXTRA_PACKAGE_NAME) ?: ""
        if (status == PackageInstaller.STATUS_SUCCESS) {
            Log.i(TAG, "Silent install succeeded for $pkg; re-applying policies and launching dashboard")
            SupervisorAdminReceiver.applyPolicies(context)
            SupervisorAdminReceiver.launchDashboard(context)
        } else {
            Log.e(TAG, "Silent install failed (status=$status, pkg=$pkg): $message")
        }
    }
}
