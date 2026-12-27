package info.brage.dadboard.supervisor

import android.content.Context
import org.json.JSONObject

data class SupervisorConfig(
    val serverBaseUrl: String,
    val tabletToken: String,
) {
    companion object {
        private const val DEFAULT_SERVER_URL = "https://dad.brage.info"

        fun load(ctx: Context): SupervisorConfig = try {
            val raw = ctx.assets.open("config.json").bufferedReader().use { it.readText() }
            val obj = JSONObject(raw)
            SupervisorConfig(
                serverBaseUrl = obj.optString("server_base_url", DEFAULT_SERVER_URL)
                    .ifBlank { DEFAULT_SERVER_URL },
                tabletToken = obj.optString("tablet_token", ""),
            )
        } catch (_: Throwable) {
            SupervisorConfig(serverBaseUrl = DEFAULT_SERVER_URL, tabletToken = "")
        }
    }
}
