package info.brage.dadboard

import android.app.ActivityOptions
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import android.util.Base64
import android.util.Log
import info.brage.dadboard.core.BundleVerifier
import info.brage.dadboard.core.CornerHoldController
import info.brage.dadboard.core.TargetResolver
import info.brage.dadboard.core.WatchdogStateMachine
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Isolated `:ops` process service (android:process=":ops").
 * Keeps outbound OkHttp HTTPS + persistent WebSocket, signed bundle updates,
 * remote recovery, and the zero-static-IP Altibox TCP byte-forwarder alive
 * even if the WebView/GPU process hangs.
 */
class OpsService : Service() {
    private val io = Executors.newCachedThreadPool()
    private val scheduler = Executors.newSingleThreadScheduledExecutor()
    private val wsConnected = AtomicBoolean(false)
    private val reconnectScheduled = AtomicBoolean(false)
    private val client = OkHttpClient.Builder()
        .pingInterval(25, TimeUnit.SECONDS)
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .build()

    private lateinit var appConfig: AppConfig
    private lateinit var tcpForwarder: LanTcpForwarder
    private lateinit var targetResolver: TargetResolver

    @Volatile private var ws: WebSocket? = null
    @Volatile private var lastVersion: String = "factory"
    @Volatile private var lastSlot: String = "FACTORY"
    @Volatile private var lastMode: String = "FACTORY"
    @Volatile private var lastBlacklisted: List<String> = emptyList()
    @Volatile private var maintenanceReturnFuture: ScheduledFuture<*>? = null

    private val uiReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.getStringExtra("event")) {
                "heartbeat", "telemetry_state" -> {
                    lastVersion = intent.getStringExtra("version") ?: lastVersion
                    lastSlot = intent.getStringExtra("slot") ?: lastSlot
                    lastMode = intent.getStringExtra("mode") ?: lastMode
                    lastBlacklisted = intent.getStringArrayListExtra("blacklisted") ?: lastBlacklisted
                    sendHeartbeatOverWs()
                }
                "request_sync" -> io.execute { syncBoardNow() }
                "trial_blacklisted" -> {
                    val obj = JSONObject()
                        .put("type", "trial_blacklisted")
                        .put("version", intent.getStringExtra("version") ?: "")
                        .put("reason", intent.getStringExtra("reason") ?: "")
                    ws?.send(obj.toString())
                }
                "tap_activity" -> ws?.send(JSONObject().put("type", "tap_activity").toString())
                "screenshot_ready" -> io.execute {
                    val path = intent.getStringExtra("file") ?: return@execute
                    try {
                        val bytes = File(path).readBytes()
                        val b64 = Base64.encodeToString(bytes, Base64.NO_WRAP)
                        val obj = JSONObject()
                            .put("type", "screenshot_result")
                            .put("jpeg_b64", b64)
                        ws?.send(obj.toString())
                    } catch (_: Throwable) {}
                }
                "screenshot_paused" -> {
                    val obj = JSONObject()
                        .put("type", "screenshot_result")
                        .put("paused_for_privacy", true)
                    ws?.send(obj.toString())
                }
                "ack_item" -> io.execute {
                    val kind = intent.getStringExtra("kind") ?: return@execute
                    val id = intent.getLongExtra("id", -1L)
                    postEmpty("/api/tablet/ack/$kind/$id")
                    syncBoardNow()
                }
                "tv_tune" -> io.execute {
                    val ch = intent.getIntExtra("channel", 1)
                    val body = postEmpty("/api/tablet/tv/tune/$ch")
                    if (body != null) sendToUi("tv_status", "json", body)
                }
                "tv_escape" -> io.execute {
                    val body = postEmpty("/api/tablet/tv/escape")
                    if (body != null) sendToUi("tv_status", "json", body)
                }
                "send_chat" -> io.execute {
                    val text = intent.getStringExtra("text") ?: return@execute
                    val ok = postJson("/api/tablet/chat", JSONObject().put("text", text).toString())
                    sendToUi("chat_result", "ok", ok)
                    if (ok) syncBoardNow()
                }
                "tv_mute" -> io.execute {
                    val muted = intent.getBooleanExtra("muted", false)
                    postJson("/api/tablet/tv/mute", JSONObject().put("muted", muted).toString())
                }
                "maintenance_exit_start" -> {
                    val durationMs = intent.getLongExtra(
                        "duration_ms",
                        CornerHoldController.MAINTENANCE_EXIT_DURATION_MS
                    ).coerceIn(30_000L, 60 * 60_000L)
                    startMaintenanceExitTimer(durationMs)
                }
                "maintenance_exit_end" -> cancelMaintenanceExitTimer()
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        appConfig = AppConfig.load(this)
        tcpForwarder = LanTcpForwarder(this)
        val discovery = AltiboxDiscovery(this)
        targetResolver = TargetResolver(initialAltiboxIp = "192.168.10.87") {
            discovery.discoverIps()
        }

        startForegroundNotification()
        registerReceiver(uiReceiver, IntentFilter(MainActivity.ACTION_UI_TO_OPS), Context.RECEIVER_NOT_EXPORTED)
        connectWs()
        io.execute {
            syncBoardNow()
            checkAndStageBundle()
        }
        // Safety-net watchdog: guarantees reconnect after any clean close/network drop,
        // plus periodic HTTPS poll fallback for board sync & signed OTA bundles.
        scheduler.scheduleAtFixedRate({
            if (!wsConnected.get()) {
                connectWs()
            }
        }, 60, 60, TimeUnit.SECONDS)
        scheduler.scheduleAtFixedRate({
            io.execute {
                syncBoardNow()
                checkAndStageBundle()
            }
        }, 5, 5, TimeUnit.MINUTES)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onTimeout(startId: Int, fgsType: Int) {
        stopSelf(startId)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        unregisterReceiver(uiReceiver)
        scheduler.shutdownNow()
        tcpForwarder.closeAll()
        ws?.close(1000, "shutdown")
        io.shutdownNow()
        super.onDestroy()
    }

    private fun buildDashboardPendingIntent(): PendingIntent {
        val intent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT)
        }
        return PendingIntent.getActivity(
            this,
            10,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
    }

    private fun startForegroundNotification() {
        val channelId = "dadboard_ops"
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(channelId, "Dadboard Ops", NotificationManager.IMPORTANCE_LOW))
        val notif = Notification.Builder(this, channelId)
            .setContentTitle("Dadboard")
            .setContentText("Tilkoblet familieoppdatering")
            .setSmallIcon(android.R.drawable.ic_menu_info_details)
            .setContentIntent(buildDashboardPendingIntent())
            .build()
        startForeground(1, notif)
    }

    private fun updateOpsNotification(title: String, text: String) {
        try {
            val nm = getSystemService(NotificationManager::class.java)
            val notif = Notification.Builder(this, "dadboard_ops")
                .setContentTitle(title)
                .setContentText(text)
                .setSmallIcon(android.R.drawable.ic_menu_info_details)
                .setOngoing(true)
                .setContentIntent(buildDashboardPendingIntent())
                .build()
            nm.notify(1, notif)
        } catch (_: Throwable) {}
    }

    private fun startMaintenanceExitTimer(durationMs: Long) {
        maintenanceReturnFuture?.cancel(false)
        val mins = (durationMs / 60_000L).coerceAtLeast(1L)
        reportOpsLog("kiosk", "maintenance exit started (${mins}m auto-return)")
        updateOpsNotification(
            "Dadboard — tavle-modus pauset",
            "Trykk her for å gå tilbake til tavlen (auto-retur om $mins min)"
        )
        maintenanceReturnFuture = scheduler.schedule({
            reportOpsLog("kiosk", "maintenance exit timeout -> returning to Dadboard")
            updateOpsNotification(
                "Dadboard — tilbake til tavlen",
                "10 minutter har gått — trykk her hvis tavlen ikke åpnet automatisk"
            )
            returnToDashboard()
        }, durationMs, TimeUnit.MILLISECONDS)
    }

    private fun cancelMaintenanceExitTimer() {
        val hadTimer = maintenanceReturnFuture != null
        maintenanceReturnFuture?.cancel(false)
        maintenanceReturnFuture = null
        if (hadTimer) {
            reportOpsLog("kiosk", "returned to Dadboard; maintenance timer cleared")
        }
        updateOpsNotification("Dadboard", "Tilkoblet familieoppdatering")
    }

    private fun returnToDashboard() {
        try {
            val pi = buildDashboardPendingIntent()
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                val opts = ActivityOptions.makeBasic()
                    .setPendingIntentBackgroundActivityStartMode(
                        ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED
                    )
                pi.send(this, 0, null, null, null, null, opts.toBundle())
            } else {
                pi.send()
            }
        } catch (t: Throwable) {
            Log.w("DadboardOps", "PendingIntent return failed: ${t.message}")
            try {
                startActivity(Intent(this, MainActivity::class.java).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT)
                })
            } catch (_: Throwable) {}
        }
    }

    private fun authedReq(path: String): Request.Builder =
        Request.Builder()
            .url(appConfig.serverBaseUrl.trimEnd('/') + path)
            .header("Authorization", "Bearer ${appConfig.tabletToken}")

    private fun scheduleReconnect() {
        if (reconnectScheduled.compareAndSet(false, true)) {
            scheduler.schedule({
                reconnectScheduled.set(false)
                if (!wsConnected.get()) {
                    connectWs()
                }
            }, 5, TimeUnit.SECONDS)
        }
    }

    private fun connectWs() {
        ws?.cancel()
        val wsUrl = appConfig.serverBaseUrl.trimEnd('/')
            .replaceFirst("https://", "wss://")
            .replaceFirst("http://", "ws://") + "/api/tablet/ws"
        val req = Request.Builder()
            .url(wsUrl)
            .header("Authorization", "Bearer ${appConfig.tabletToken}")
            .build()

        ws = client.newWebSocket(req, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                wsConnected.set(true)
                reconnectScheduled.set(false)
                sendToUi("online_state", "online", true)
                sendHeartbeatOverWs()
                io.execute {
                    syncBoardNow()
                    checkAndStageBundle()
                }
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                try {
                    val obj = JSONObject(text)
                    when (obj.optString("type")) {
                        "sync_now" -> io.execute { syncBoardNow() }
                        "bundle_available" -> io.execute { checkAndStageBundle() }
                        "force_factory" -> sendToUi("force_factory")
                        "rollback_to" -> sendToUi("rollback_known_good")
                        "request_screenshot" -> sendToUi("request_screenshot")
                        "tcp_open" -> handleTcpOpen(
                            webSocket,
                            obj.getLong("stream_id"),
                            obj.getString("target"),
                            obj.getInt("port")
                        )
                        "tcp_data" -> {
                            val id = obj.getLong("stream_id")
                            val raw = Base64.decode(obj.getString("data_b64"), Base64.DEFAULT)
                            io.execute { tcpForwarder.write(id, raw) }
                        }
                        "tcp_close" -> tcpForwarder.close(obj.getLong("stream_id"))
                    }
                } catch (_: Throwable) {}
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                wsConnected.set(false)
                tcpForwarder.closeAll()
                webSocket.close(1000, null)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                wsConnected.set(false)
                tcpForwarder.closeAll()
                sendToUi("online_state", "online", false)
                scheduleReconnect()
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                wsConnected.set(false)
                tcpForwarder.closeAll()
                sendToUi("online_state", "online", false)
                scheduleReconnect()
            }
        })
    }

    private fun handleTcpOpen(webSocket: WebSocket, streamId: Long, target: String, port: Int) {
        io.execute {
            val opened = targetResolver.connect(target) { ip ->
                val ok = tcpForwarder.tryOpenStream(
                    streamId = streamId,
                    host = ip,
                    port = port,
                    onChunk = { chunk ->
                        val msg = JSONObject()
                            .put("type", "tcp_data")
                            .put("stream_id", streamId)
                            .put("data_b64", Base64.encodeToString(chunk, Base64.NO_WRAP))
                        webSocket.send(msg.toString())
                    },
                    onClose = { err ->
                        val msg = JSONObject()
                            .put("type", "tcp_close")
                            .put("stream_id", streamId)
                        if (err != null) msg.put("error", err)
                        webSocket.send(msg.toString())
                    }
                )
                if (ok) Unit else null
            }

            if (opened != null) {
                val msg = JSONObject()
                    .put("type", "tcp_opened")
                    .put("stream_id", streamId)
                    .put("resolved_ip", opened.first)
                webSocket.send(msg.toString())
            } else {
                val msg = JSONObject()
                    .put("type", "tcp_close")
                    .put("stream_id", streamId)
                    .put("error", "target_unreachable:$target:$port")
                webSocket.send(msg.toString())
            }
        }
    }

    private fun sendHeartbeatOverWs() {
        val bm = getSystemService(BatteryManager::class.java)
        val pct = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
        val obj = JSONObject()
            .put("type", "heartbeat")
            .put("active_version", lastVersion)
            .put("active_slot", lastSlot)
            .put("mode", lastMode)
            .put("battery_pct", pct)
            .put("blacklisted_versions", JSONArray(lastBlacklisted))
        ws?.send(obj.toString())
    }

    private fun syncBoardNow() {
        try {
            client.newCall(authedReq("/api/tablet/board").get().build()).execute().use { resp ->
                if (!resp.isSuccessful) {
                    sendToUi("online_state", "online", false)
                    return
                }
                val raw = resp.body?.string() ?: return
                val hash = JSONObject(raw).optString("content_hash", "")
                sendToUi("online_state", "online", true)
                val intent = Intent(MainActivity.ACTION_OPS_TO_UI).apply {
                    setPackage(packageName)
                    putExtra("cmd", "board_json")
                    putExtra("json", raw)
                    putExtra("hash", hash)
                }
                sendBroadcast(intent)
            }
        } catch (_: Throwable) {
            sendToUi("online_state", "online", false)
        }
    }

    private fun reportOpsLog(category: String, message: String) {
        Log.w("DadboardOps", "[$category] $message")
        try {
            val obj = JSONObject()
                .put("type", "ops_log")
                .put("category", category)
                .put("message", message.take(400))
            ws?.send(obj.toString())
        } catch (_: Throwable) {}
    }

    private fun checkAndStageBundle() {
        if (appConfig.bundlePubkeySpkiB64.isBlank()) {
            reportOpsLog("bundle", "skipped: bundle_pubkey_spki_b64 is blank in assets/config.json")
            return
        }
        try {
            val wd = WatchdogStateMachine(File(filesDir, "state.json"), readOnly = true)
            val manifestResp = client.newCall(authedReq("/api/tablet/manifest").get().build()).execute().use { resp ->
                if (!resp.isSuccessful) {
                    reportOpsLog("bundle", "manifest fetch failed: HTTP ${resp.code}")
                    return
                }
                JSONObject(resp.body?.string() ?: return)
            }
            val version = manifestResp.getString("version")
            val seq = manifestResp.getLong("manifest_seq")
            if (version == lastVersion) return
            if (!wd.canAcceptBundle(version, seq)) {
                if (version != wd.active.version) {
                    reportOpsLog(
                        "bundle",
                        "skipped $version (seq=$seq): highestSeenSeq=${wd.highestSeenSeq} active=${wd.active.version} blacklisted=${wd.blacklistedVersions}"
                    )
                }
                return
            }

            val zipUrl = manifestResp.getString("zip_url")
            val zipBytes = client.newCall(authedReq(zipUrl).get().build()).execute().use { resp ->
                if (!resp.isSuccessful) {
                    reportOpsLog("bundle", "zip fetch $zipUrl failed: HTTP ${resp.code}")
                    return
                }
                resp.body?.bytes() ?: return
            }

            val pubKey = BundleVerifier.loadSpkiPublicKey(appConfig.bundlePubkeySpkiB64)
            val verified = BundleVerifier.verify(
                manifestJson = manifestResp.getString("manifest_json"),
                manifestSigBase64 = manifestResp.getString("manifest_sig_b64"),
                zipBytes = zipBytes,
                publicKey = pubKey,
                currentSeq = wd.highestSeenSeq,
                shellVersion = BuildConfig.SHELL_VERSION
            )
            val targetSlot = wd.nextInactiveSlot()
            val slotDir = File(filesDir, if (targetSlot.name == "SLOT_A") "slot_a" else "slot_b")
            BundleVerifier.installAtomically(verified, slotDir)
            reportOpsLog("bundle", "staged ${verified.manifest.version} (seq=${verified.manifest.manifestSeq}) into ${targetSlot.name}")

            val intent = Intent(MainActivity.ACTION_OPS_TO_UI).apply {
                setPackage(packageName)
                putExtra("cmd", "start_trial")
                putExtra("slot", targetSlot.name)
                putExtra("version", verified.manifest.version)
                putExtra("seq", verified.manifest.manifestSeq)
            }
            sendBroadcast(intent)
        } catch (t: Throwable) {
            Log.e("DadboardOps", "checkAndStageBundle failed", t)
            reportOpsLog("bundle", "checkAndStageBundle error: ${t.javaClass.simpleName}: ${t.message}")
        }
    }

    private fun postEmpty(path: String): String? = try {
        client.newCall(authedReq(path).post(ByteArray(0).toRequestBody(null)).build()).execute().use { resp ->
            if (resp.isSuccessful) resp.body?.string() else null
        }
    } catch (_: Throwable) { null }

    private fun postJson(path: String, jsonBody: String): Boolean = try {
        val body = jsonBody.toRequestBody("application/json; charset=utf-8".toMediaType())
        client.newCall(authedReq(path).post(body).build()).execute().use { resp ->
            resp.isSuccessful
        }
    } catch (_: Throwable) { false }

    private fun sendToUi(cmd: String, key: String? = null, value: Any? = null) {
        val intent = Intent(MainActivity.ACTION_OPS_TO_UI).apply {
            setPackage(packageName)
            putExtra("cmd", cmd)
            when (value) {
                is Boolean -> if (key != null) putExtra(key, value)
                is String -> if (key != null) putExtra(key, value)
            }
        }
        sendBroadcast(intent)
    }
}
