package info.brage.dadboard

import android.content.Context
import org.json.JSONObject

/**
 * Runtime configuration loaded from `assets/config.json`.
 * Keeps Gradle builds completely secret-free: secrets are injected into the
 * unsigned APK right before `zipalign` + `apksigner` after owner approval.
 */
data class AppConfig(
    val serverBaseUrl: String,
    val tabletToken: String,
    val bundlePubkeySpkiB64: String,
    val tier2Pin: String,
) {
    companion object {
        private const val DEFAULT_SERVER_URL = "https://dad.brage.info"
        private const val DEFAULT_PIN = "2468"

        fun load(ctx: Context): AppConfig = try {
            val raw = ctx.assets.open("config.json").bufferedReader().use { it.readText() }
            val obj = JSONObject(raw)
            AppConfig(
                serverBaseUrl = obj.optString("server_base_url", DEFAULT_SERVER_URL)
                    .ifBlank { DEFAULT_SERVER_URL },
                tabletToken = obj.optString("tablet_token", ""),
                bundlePubkeySpkiB64 = obj.optString("bundle_pubkey_spki_b64", ""),
                tier2Pin = obj.optString("tier2_pin", DEFAULT_PIN).ifBlank { DEFAULT_PIN },
            )
        } catch (_: Throwable) {
            AppConfig(
                serverBaseUrl = DEFAULT_SERVER_URL,
                tabletToken = "",
                bundlePubkeySpkiB64 = "",
                tier2Pin = DEFAULT_PIN,
            )
        }
    }
}
