package info.brage.dadboard

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.app.admin.DevicePolicyManager
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.text.InputType
import android.util.Base64
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.TextView
import androidx.webkit.WebViewAssetLoader
import info.brage.dadboard.core.CornerHoldController
import info.brage.dadboard.core.DataCache
import info.brage.dadboard.core.RecoveryModalState
import info.brage.dadboard.core.Slot
import info.brage.dadboard.core.WatchdogAction
import info.brage.dadboard.core.WatchdogStateMachine
import java.io.ByteArrayOutputStream
import java.io.File

class MainActivity : Activity() {
    companion object {
        const val ACTION_OPS_TO_UI = "info.brage.dadboard.OPS_TO_UI"
        const val ACTION_UI_TO_OPS = "info.brage.dadboard.UI_TO_OPS"
    }

    private val handler = Handler(Looper.getMainLooper())
    private lateinit var rootLayout: FrameLayout
    private var webView: WebView? = null
    private lateinit var appConfig: AppConfig
    private lateinit var watchdog: WatchdogStateMachine
    private lateinit var dataCache: DataCache
    private lateinit var cornerHold: CornerHoldController
    private var activeDialog: AlertDialog? = null
    private var holdHintView: TextView? = null
    private var exitingToMaintenance = false
    private var speechRecognizer: SpeechRecognizer? = null
    private var voiceListening = false

    private val opsReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.getStringExtra("cmd")) {
                "start_trial" -> {
                    val slot = Slot.valueOf(intent.getStringExtra("slot") ?: return)
                    val ver = intent.getStringExtra("version") ?: return
                    val seq = intent.getLongExtra("seq", 0L)
                    applyActions(watchdog.startTrial(slot, ver, seq, SystemClock.elapsedRealtime()))
                }
                "force_factory" -> applyActions(watchdog.forceFactory(SystemClock.elapsedRealtime()))
                "rollback_known_good" -> applyActions(watchdog.rollbackToKnownGood())
                "board_json" -> {
                    val raw = intent.getStringExtra("json") ?: return
                    val hash = intent.getStringExtra("hash") ?: ""
                    dataCache.stage(raw, hash)
                    pushBoardJsonToWebView(raw)
                }
                "online_state" -> {
                    val online = intent.getBooleanExtra("online", true)
                    webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.setOnline($online);", null)
                }
                "tv_status" -> {
                    val json = intent.getStringExtra("json") ?: return
                    webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.setTvStatus($json);", null)
                }
                "chat_result" -> {
                    val ok = intent.getBooleanExtra("ok", false)
                    webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onChatSendResult($ok);", null)
                }
                "request_screenshot" -> capturePixelCopy()
            }
        }
    }

    private val tickRunnable = object : Runnable {
        override fun run() {
            val now = SystemClock.elapsedRealtime()
            applyActions(watchdog.onTick(now))
            val prevModal = cornerHold.modalState
            cornerHold.onTick(now)
            updateHoldHint(now)
            if (prevModal != cornerHold.modalState) syncModalUi()
            handler.postDelayed(this, 1000L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        appConfig = AppConfig.load(this)
        cornerHold = CornerHoldController(appConfig.tier2Pin)
        AdminReceiver.applyDeviceOwnerPolicies(this)
        handleDeviceOwnerIntent(intent)
        try { startLockTask() } catch (_: Throwable) {}

        watchdog = WatchdogStateMachine(File(filesDir, "state.json"))
        dataCache = DataCache(File(filesDir, "last_good_data.json"))

        rootLayout = FrameLayout(this)
        setContentView(rootLayout)
        hideSystemBars()
        addCornerHoldHotspot()

        registerReceiver(opsReceiver, IntentFilter(ACTION_OPS_TO_UI), Context.RECEIVER_NOT_EXPORTED)
        startForegroundService(Intent(this, OpsService::class.java))

        loadActiveSlot()
        handler.postDelayed(tickRunnable, 1000L)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleDeviceOwnerIntent(intent)
    }

    /**
     * One-shot Device Owner handover to the frozen `info.brage.dadboard.supervisor` installer app:
     * - Preferred (zero-gap): `adb shell am start -n info.brage.dadboard/.MainActivity --es do_action transfer_ownership`
     * - Fallback (PIN-guarded): `adb shell am start -n info.brage.dadboard/.MainActivity --es do_action clear_device_owner --es confirm_pin <PIN>`
     */
    private fun handleDeviceOwnerIntent(intent: Intent?) {
        val action = intent?.getStringExtra("do_action") ?: return
        val dpm = getSystemService(Context.DEVICE_POLICY_SERVICE) as DevicePolicyManager
        if (!dpm.isDeviceOwnerApp(packageName)) {
            Log.i("DadboardDO", "Ignoring do_action=$action: $packageName is not Device Owner")
            return
        }
        when (action) {
            "transfer_ownership" -> {
                val target = ComponentName(
                    "info.brage.dadboard.supervisor",
                    "info.brage.dadboard.supervisor.SupervisorAdminReceiver"
                )
                try {
                    dpm.transferOwnership(AdminReceiver.component(this), target, null)
                    Log.i("DadboardDO", "transferOwnership succeeded -> $target")
                } catch (t: Throwable) {
                    Log.e("DadboardDO", "transferOwnership failed: ${t.message}", t)
                }
            }
            "clear_device_owner" -> {
                val pin = intent.getStringExtra("confirm_pin") ?: ""
                if (pin.isNotEmpty() && pin == appConfig.tier2Pin) {
                    try {
                        @Suppress("DEPRECATION")
                        dpm.clearDeviceOwnerApp(packageName)
                        Log.i("DadboardDO", "clearDeviceOwnerApp succeeded for $packageName")
                    } catch (t: Throwable) {
                        Log.e("DadboardDO", "clearDeviceOwnerApp failed: ${t.message}", t)
                    }
                } else {
                    Log.w("DadboardDO", "clear_device_owner rejected: invalid confirm_pin")
                }
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) hideSystemBars()
    }

    private fun hideSystemBars() {
        window.setDecorFitsSystemWindows(false)
        window.insetsController?.let { ic ->
            ic.hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
            ic.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
    }

    override fun onResume() {
        super.onResume()
        if (!exitingToMaintenance) {
            if (cornerHold.modalState == RecoveryModalState.TIER2_WIFI_PICKER) {
                cornerHold.onReturnedToForeground()
                sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                    putExtra("event", "maintenance_exit_end")
                })
            }
            try { startLockTask() } catch (_: Throwable) {}
            hideSystemBars()
        }
    }

    override fun onPause() {
        stopVoiceRecognition()
        super.onPause()
    }

    override fun onDestroy() {
        stopVoiceRecognition()
        try { speechRecognizer?.destroy() } catch (_: Throwable) {}
        speechRecognizer = null
        handler.removeCallbacks(tickRunnable)
        unregisterReceiver(opsReceiver)
        super.onDestroy()
    }

    private fun notifyTvMute(muted: Boolean) {
        sendToOps(Intent(ACTION_UI_TO_OPS).apply {
            putExtra("event", "tv_mute")
            putExtra("muted", muted)
        })
    }

    private fun startVoiceRecognition() {
        if (!SpeechRecognizer.isRecognitionAvailable(this)) {
            webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceError('unavailable');", null)
            return
        }
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 101)
            webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceError('permission');", null)
            return
        }
        stopVoiceRecognition()
        try {
            val sr = speechRecognizer ?: SpeechRecognizer.createSpeechRecognizer(this).also { speechRecognizer = it }
            sr.setRecognitionListener(object : RecognitionListener {
                override fun onReadyForSpeech(params: Bundle?) {}
                override fun onBeginningOfSpeech() {}
                override fun onRmsChanged(rmsdB: Float) {}
                override fun onBufferReceived(buffer: ByteArray?) {}
                override fun onEndOfSpeech() {}
                override fun onEvent(eventType: Int, params: Bundle?) {}
                override fun onPartialResults(partialResults: Bundle?) {
                    val text = partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                    if (!text.isNullOrBlank()) {
                        val quoted = org.json.JSONObject.quote(text)
                        webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoicePartial($quoted);", null)
                    }
                }
                override fun onResults(results: Bundle?) {
                    finishVoiceState()
                    val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull() ?: ""
                    val quoted = org.json.JSONObject.quote(text)
                    webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceResult($quoted);", null)
                }
                override fun onError(error: Int) {
                    finishVoiceState()
                    webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceError($error);", null)
                }
            })
            val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
                putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                putExtra(RecognizerIntent.EXTRA_LANGUAGE, "nb-NO")
                putExtra(RecognizerIntent.EXTRA_LANGUAGE_PREFERENCE, "nb-NO")
                putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
                putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
            }
            voiceListening = true
            notifyTvMute(true)
            handler.postDelayed({
                if (voiceListening) {
                    try {
                        sr.startListening(intent)
                    } catch (_: Throwable) {
                        finishVoiceState()
                        webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceError('exception');", null)
                    }
                }
            }, 350L)
        } catch (_: Throwable) {
            finishVoiceState()
            webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.onVoiceError('exception');", null)
        }
    }

    private fun finishVoiceState() {
        if (voiceListening) {
            voiceListening = false
            notifyTvMute(false)
        }
    }

    private fun stopVoiceRecognition() {
        finishVoiceState()
        try {
            speechRecognizer?.stopListening()
            speechRecognizer?.cancel()
        } catch (_: Throwable) {}
    }

    private fun addCornerHoldHotspot() {
        val density = resources.displayMetrics.density
        val hotspot = View(this).apply {
            setOnTouchListener { _, ev ->
                when (ev.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        val now = SystemClock.elapsedRealtime()
                        cornerHold.onCornerPressDown(now)
                        updateHoldHint(now)
                    }
                    MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                        cornerHold.onCornerPressUp()
                        updateHoldHint(SystemClock.elapsedRealtime())
                    }
                }
                true
            }
        }
        val sizePx = (72 * density).toInt()
        rootLayout.addView(hotspot, FrameLayout.LayoutParams(sizePx, sizePx, Gravity.TOP or Gravity.END))

        val hint = TextView(this).apply {
            visibility = View.GONE
            setTextColor(Color.WHITE)
            textSize = 15f
            val padH = (12 * density).toInt()
            val padV = (6 * density).toInt()
            setPadding(padH, padV, padH, padV)
            background = GradientDrawable().apply {
                setColor(0xCC1A1A1A.toInt())
                cornerRadius = 10f * density
            }
        }
        val hintParams = FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.WRAP_CONTENT,
            FrameLayout.LayoutParams.WRAP_CONTENT,
            Gravity.TOP or Gravity.END
        ).apply {
            topMargin = (14 * density).toInt()
            marginEnd = (16 * density).toInt()
        }
        rootLayout.addView(hint, hintParams)
        holdHintView = hint
    }

    private fun updateHoldHint(nowMs: Long) {
        val hint = holdHintView ?: return
        val remSec = cornerHold.remainingHoldSeconds(nowMs)
        if (remSec != null) {
            hint.text = "Tavle-hjelp… ${remSec}s"
            hint.visibility = View.VISIBLE
        } else {
            hint.visibility = View.GONE
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun createFreshWebView(slot: Slot, version: String): WebView {
        webView?.let { old ->
            rootLayout.removeView(old)
            old.destroy()
        }
        // Per-version HTTP virtual origin prevents localStorage/SW rollback poisoning & mixed-content blocks.
        val originHost = if (slot == Slot.FACTORY) {
            "factory.appassets.dadboard.internal"
        } else {
            "${version.replace(Regex("[^a-zA-Z0-9-]"), "")}.appassets.dadboard.internal"
        }
        val loaderBuilder = WebViewAssetLoader.Builder()
            .setDomain(originHost)
            .setHttpAllowed(true)

        if (slot == Slot.FACTORY) {
            loaderBuilder.addPathHandler("/", WebViewAssetLoader.AssetsPathHandler(this))
        } else {
            val slotDir = File(filesDir, if (slot == Slot.SLOT_A) "slot_a" else "slot_b")
            loaderBuilder.addPathHandler("/", WebViewAssetLoader.InternalStoragePathHandler(this, slotDir))
        }
        val assetLoader = loaderBuilder.build()

        val wv = WebView(this).apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = (slot != Slot.FACTORY) // factory/ forbidden from storage
            settings.databaseEnabled = false
            settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
            settings.mediaPlaybackRequiresUserGesture = false
            settings.cacheMode = WebSettings.LOAD_NO_CACHE
            addJavascriptInterface(JsBridge(), "Dadboard")
            webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                    return assetLoader.shouldInterceptRequest(request.url)
                }
                override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                    handler.post { applyActions(watchdog.onRenderProcessGone(SystemClock.elapsedRealtime())) }
                    return true
                }
            }
        }
        rootLayout.addView(wv, 0, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        webView = wv
        val url = if (slot == Slot.FACTORY) "http://$originHost/factory/index.html" else "http://$originHost/index.html"
        wv.loadUrl(url)
        return wv
    }

    private fun loadActiveSlot() {
        val active = watchdog.active
        createFreshWebView(active.slot, active.version)
        if (active.slot != Slot.FACTORY) {
            dataCache.readLastGood()?.let { cached ->
                handler.postDelayed({ pushBoardJsonToWebView(cached) }, 800L)
            }
        }
        notifyOps("telemetry_state")
    }

    private fun pushBoardJsonToWebView(rawJson: String) {
        if (watchdog.active.slot == Slot.FACTORY) return
        val escaped = org.json.JSONObject.quote(rawJson)
        webView?.evaluateJavascript("window.DadboardApp && window.DadboardApp.receiveBoardJson($escaped);", null)
    }

    private fun applyActions(actions: List<WatchdogAction>) {
        for (a in actions) {
            when (a) {
                is WatchdogAction.LoadSlot -> loadActiveSlot()
                is WatchdogAction.RecreateWebView -> loadActiveSlot()
                is WatchdogAction.NotifyTrialBlacklisted -> {
                    sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                        putExtra("event", "trial_blacklisted")
                        putExtra("version", a.version)
                        putExtra("reason", a.reason)
                    })
                }
                is WatchdogAction.NotifyPromoted -> notifyOps("telemetry_state")
            }
        }
    }

    private fun notifyOps(event: String) {
        sendToOps(Intent(ACTION_UI_TO_OPS).apply {
            putExtra("event", event)
            putExtra("version", watchdog.active.version)
            putExtra("slot", watchdog.active.slot.name)
            putExtra("mode", watchdog.mode.name)
            putStringArrayListExtra("blacklisted", ArrayList(watchdog.blacklistedVersions))
        })
    }

    private fun sendToOps(intent: Intent) {
        intent.setPackage(packageName)
        sendBroadcast(intent)
    }

    private fun capturePixelCopy() {
        if (cornerHold.pixelCopyPaused) {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                putExtra("event", "screenshot_paused")
            })
            return
        }
        val view = window.decorView
        val w = view.width.coerceAtLeast(1)
        val h = view.height.coerceAtLeast(1)
        val targetW = if (w > 1280) w / 2 else w
        val targetH = if (h > 1280) h / 2 else h
        val bmp = Bitmap.createBitmap(targetW, targetH, Bitmap.Config.ARGB_8888)
        PixelCopy.request(window, bmp, { result ->
            if (result == PixelCopy.SUCCESS) {
                try {
                    val outFile = File(filesDir, "latest_screenshot.jpg")
                    java.io.FileOutputStream(outFile).use { fos ->
                        bmp.compress(Bitmap.CompressFormat.JPEG, 72, fos)
                        fos.flush()
                    }
                    sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                        putExtra("event", "screenshot_ready")
                        putExtra("file", outFile.absolutePath)
                    })
                } catch (_: Throwable) {}
            }
            bmp.recycle()
        }, handler)
    }

    private fun syncModalUi() {
        activeDialog?.dismiss()
        activeDialog = null
        updateHoldHint(SystemClock.elapsedRealtime())
        when (cornerHold.modalState) {
            RecoveryModalState.CLOSED -> return
            RecoveryModalState.TIER1_RESTART -> {
                activeDialog = AlertDialog.Builder(this)
                    .setTitle("Tavle-hjelp")
                    .setMessage("Vil du starte tavlen på nytt, eller åpne Wi-Fi / Android?")
                    .setPositiveButton("Start tavlen på nytt") { _, _ ->
                        cornerHold.dismiss()
                        applyActions(watchdog.rollbackToKnownGood())
                    }
                    .setNeutralButton("Wi-Fi / Avslutt (PIN)") { _, _ ->
                        cornerHold.openTier2Pin(SystemClock.elapsedRealtime())
                        syncModalUi()
                    }
                    .setNegativeButton("Lukk") { _, _ -> cornerHold.dismiss() }
                    .setOnCancelListener { cornerHold.dismiss() }
                    .show()
            }
            RecoveryModalState.TIER2_PIN_ENTRY -> {
                val input = EditText(this).apply {
                    inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD
                    hint = "4-sifret kode"
                }
                val msg = if (cornerHold.lastPinError) {
                    "Feil kode — prøv igjen."
                } else {
                    "Skriv inn kode for Wi-Fi-innstillinger eller midlertidig utgang til Android."
                }
                activeDialog = AlertDialog.Builder(this)
                    .setTitle("Skriv inn 4-sifret kode")
                    .setMessage(msg)
                    .setView(input)
                    .setPositiveButton("OK") { _, _ ->
                        cornerHold.submitPin(input.text.toString(), SystemClock.elapsedRealtime())
                        syncModalUi()
                    }
                    .setNegativeButton("Avbryt") { _, _ -> cornerHold.dismiss() }
                    .setOnCancelListener { cornerHold.dismiss() }
                    .show()
            }
            RecoveryModalState.TIER2_ADMIN_MENU -> {
                activeDialog = AlertDialog.Builder(this)
                    .setTitle("Midlertidig ut av tavle-modus")
                    .setMessage(
                        "Advarsel: Tavle-modus pauses i 10 minutter så du kan endre Wi-Fi eller bruke Android.\n\n" +
                        "Tavlen låser seg automatisk igjen når du går tilbake til Dadboard, etter 10 minutter, eller ved omstart."
                    )
                    .setPositiveButton("Åpne Wi-Fi") { _, _ ->
                        beginMaintenanceExit(openLauncher = false)
                    }
                    .setNeutralButton("Forlat til Android (10 min)") { _, _ ->
                        beginMaintenanceExit(openLauncher = true)
                    }
                    .setNegativeButton("Avbryt") { _, _ -> cornerHold.dismiss() }
                    .setOnCancelListener { cornerHold.dismiss() }
                    .show()
            }
            RecoveryModalState.TIER2_WIFI_PICKER -> Unit
        }
    }

    private fun beginMaintenanceExit(openLauncher: Boolean) {
        cornerHold.enterMaintenanceExit()
        exitingToMaintenance = true
        handler.postDelayed({
            exitingToMaintenance = false
            if (hasWindowFocus() && cornerHold.modalState == RecoveryModalState.TIER2_WIFI_PICKER) {
                cornerHold.onReturnedToForeground()
                sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                    putExtra("event", "maintenance_exit_end")
                })
                try { startLockTask() } catch (_: Throwable) {}
                hideSystemBars()
            }
        }, 1500L)

        sendToOps(Intent(ACTION_UI_TO_OPS).apply {
            putExtra("event", "maintenance_exit_start")
            putExtra("duration_ms", CornerHoldController.MAINTENANCE_EXIT_DURATION_MS)
        })

        // Exit LockTask BEFORE launching Wi-Fi / Android launcher so Android 16
        // never silently blocks SystemUI Wi-Fi panels or the stock launcher.
        try { stopLockTask() } catch (_: Throwable) {}

        val launched = if (openLauncher) {
            launchOtherHomeLauncher() || launchSettingsFallback(Settings.ACTION_SETTINGS)
        } else {
            launchSettingsFallback(Settings.ACTION_WIFI_SETTINGS) ||
                launchSettingsFallback(Settings.ACTION_SETTINGS)
        }
        if (!launched) {
            exitingToMaintenance = false
            cornerHold.onReturnedToForeground()
            sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                putExtra("event", "maintenance_exit_end")
            })
            try { startLockTask() } catch (_: Throwable) {}
        }
    }

    @Suppress("DEPRECATION")
    private fun launchOtherHomeLauncher(): Boolean {
        return try {
            val homeQuery = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
            val resolved = packageManager.queryIntentActivities(homeQuery, PackageManager.MATCH_DEFAULT_ONLY)
            val other = resolved.firstOrNull { it.activityInfo?.packageName != packageName } ?: return false
            val launch = Intent(Intent.ACTION_MAIN).apply {
                addCategory(Intent.CATEGORY_HOME)
                component = ComponentName(other.activityInfo.packageName, other.activityInfo.name)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(launch)
            true
        } catch (t: Throwable) {
            Log.w("DadboardKiosk", "launchOtherHomeLauncher failed: ${t.message}")
            false
        }
    }

    private fun launchSettingsFallback(action: String): Boolean {
        return try {
            startActivity(Intent(action).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            true
        } catch (t: Throwable) {
            Log.w("DadboardKiosk", "launchSettings($action) failed: ${t.message}")
            false
        }
    }

    inner class JsBridge {
        @JavascriptInterface fun ready(version: String) {
            handler.post {
                applyActions(watchdog.onReady(version, SystemClock.elapsedRealtime()))
                if (watchdog.active.slot != Slot.FACTORY) {
                    dataCache.readStagedOrLastGood()?.let { pushBoardJsonToWebView(it) }
                    notifyOps("request_sync")
                }
            }
        }
        @JavascriptInterface fun heartbeat() {
            handler.post {
                applyActions(watchdog.onHeartbeat(SystemClock.elapsedRealtime()))
                notifyOps("heartbeat")
            }
        }
        @JavascriptInterface fun ackDataRender(hash: String) {
            handler.post { dataCache.ackDataRender(hash) }
        }
        @JavascriptInterface fun ackItem(kind: String, id: Long) {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                putExtra("event", "ack_item")
                putExtra("kind", kind)
                putExtra("id", id)
            })
        }
        @JavascriptInterface fun tvTune(channel: Int) {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                putExtra("event", "tv_tune")
                putExtra("channel", channel)
            })
        }
        @JavascriptInterface fun tvEscape() {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply { putExtra("event", "tv_escape") })
        }
        @JavascriptInterface fun onUserTap() {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply { putExtra("event", "tap_activity") })
        }
        @JavascriptInterface fun sendChat(text: String) {
            sendToOps(Intent(ACTION_UI_TO_OPS).apply {
                putExtra("event", "send_chat")
                putExtra("text", text)
            })
        }
        @JavascriptInterface fun isVoiceAvailable(): Boolean {
            return SpeechRecognizer.isRecognitionAvailable(this@MainActivity)
        }
        @JavascriptInterface fun startVoice() {
            handler.post { startVoiceRecognition() }
        }
        @JavascriptInterface fun stopVoice() {
            handler.post { stopVoiceRecognition() }
        }
        @JavascriptInterface fun setNightDim(dim: Boolean) {
            handler.post {
                val lp = window.attributes
                lp.screenBrightness = if (dim) 0.02f else -1f
                window.attributes = lp
            }
        }
    }
}
