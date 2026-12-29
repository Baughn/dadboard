package info.brage.dadboard.core

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.StandardCopyOption

enum class Slot { SLOT_A, SLOT_B, FACTORY }
enum class WatchdogMode { FACTORY, TRIAL, PROMOTED }

data class SlotRef(
    val slot: Slot,
    val version: String,
    val manifestSeq: Long
)

sealed class WatchdogAction {
    data class LoadSlot(val slot: Slot, val version: String, val reason: String) : WatchdogAction()
    data class RecreateWebView(val slot: Slot, val version: String) : WatchdogAction()
    data class NotifyTrialBlacklisted(val version: String, val reason: String) : WatchdogAction()
    data class NotifyPromoted(val version: String, val manifestSeq: Long) : WatchdogAction()
}

/**
 * Pure, clock-injected A/B/Factory Watchdog State Machine.
 *
 * Non-negotiable invariants:
 * - TRIAL: 1 fatal JS error, 1 render crash, ready() > 15s, or > 20s missed heartbeat
 *   -> immediate rollback to knownGood (or FACTORY) + PERMANENT blacklist of badVersion.
 * - TRIAL promotion requires: ready() <= 15s, >= 45s zero fatal errors,
 *   >= 3 consecutive heartbeats, and >= 120s clean uptime.
 * - PROMOTED (knownGood): NEVER permanently blacklisted! Transient onRenderProcessGone()
 *   recreates WebView silently; 5 crashes in 2 minutes enters 10-minute FACTORY cooldown,
 *   then automatically retries knownGood.
 */
class WatchdogStateMachine(
    private val stateFile: File? = null,
    private val readOnly: Boolean = false
) {
    companion object {
        const val TRIAL_READY_TIMEOUT_MS = 15_000L
        const val TRIAL_HEARTBEAT_TIMEOUT_MS = 20_000L
        const val TRIAL_MIN_ERROR_FREE_MS = 45_000L
        const val TRIAL_PROMOTE_UPTIME_MS = 120_000L
        const val TRIAL_REQUIRED_HEARTBEATS = 3

        const val PROMOTED_CRASH_WINDOW_MS = 120_000L
        const val PROMOTED_CRASH_THRESHOLD = 5
        const val PROMOTED_COOLDOWN_MS = 600_000L // 10 min
        const val MAX_INTERRUPTED_TRIAL_ATTEMPTS = 3
    }

    var mode: WatchdogMode = WatchdogMode.FACTORY
        private set
    var active: SlotRef = SlotRef(Slot.FACTORY, "factory", 0L)
        private set
    var knownGood: SlotRef? = null
        private set
    var highestSeenSeq: Long = 0L
        private set

    private var pendingTrialVersion: String? = null
    private var pendingTrialSeq: Long = 0L
    private var pendingTrialAttempts: Int = 0

    private val _blacklisted = LinkedHashSet<String>()
    val blacklistedVersions: Set<String> get() = _blacklisted.toSet()

    // Ephemeral runtime counters (monotonic millis)
    private var trialStartedAtMs: Long = 0L
    private var trialReadyAtMs: Long? = null
    private var trialLastHeartbeatAtMs: Long? = null
    private var trialHeartbeatCount: Int = 0

    private val promotedCrashTimestamps = ArrayDeque<Long>()
    private var cooldownUntilMs: Long? = null

    init {
        loadStateOrFactory()
    }

    fun nextInactiveSlot(): Slot = when (active.slot) {
        Slot.SLOT_A -> Slot.SLOT_B
        Slot.SLOT_B -> Slot.SLOT_A
        Slot.FACTORY -> if (knownGood?.slot == Slot.SLOT_A) Slot.SLOT_B else Slot.SLOT_A
    }

    fun canAcceptBundle(version: String, manifestSeq: Long): Boolean {
        if (mode == WatchdogMode.TRIAL && active.version == version && active.manifestSeq == manifestSeq) {
            return false
        }
        if (manifestSeq <= highestSeenSeq) return false
        if (_blacklisted.contains(version)) return false
        return true
    }

    fun startTrial(slot: Slot, version: String, manifestSeq: Long, nowMs: Long): List<WatchdogAction> {
        require(slot != Slot.FACTORY) { "Cannot start TRIAL in FACTORY slot" }
        if (!canAcceptBundle(version, manifestSeq)) {
            return emptyList()
        }
        mode = WatchdogMode.TRIAL
        active = SlotRef(slot, version, manifestSeq)
        // Do NOT advance highestSeenSeq until promotion or failure: a reboot/power cut
        // during the 2-minute trial must be allowed to retry up to MAX_INTERRUPTED_TRIAL_ATTEMPTS.
        if (pendingTrialVersion == version && pendingTrialSeq == manifestSeq) {
            pendingTrialAttempts += 1
        } else {
            pendingTrialVersion = version
            pendingTrialSeq = manifestSeq
            pendingTrialAttempts = 1
        }
        trialStartedAtMs = nowMs
        trialReadyAtMs = null
        trialLastHeartbeatAtMs = null
        trialHeartbeatCount = 0
        cooldownUntilMs = null
        persistState()
        return listOf(WatchdogAction.LoadSlot(slot, version, "start_trial"))
    }

    fun onReady(version: String, nowMs: Long): List<WatchdogAction> {
        if (mode == WatchdogMode.TRIAL && version == active.version) {
            if (nowMs - trialStartedAtMs > TRIAL_READY_TIMEOUT_MS) {
                return failTrial("ready_timeout", nowMs)
            }
            if (trialReadyAtMs == null) {
                trialReadyAtMs = nowMs
                trialLastHeartbeatAtMs = nowMs
            }
        }
        return emptyList()
    }

    fun onHeartbeat(nowMs: Long): List<WatchdogAction> {
        if (mode != WatchdogMode.TRIAL) return emptyList()
        if (trialReadyAtMs == null) {
            // Heartbeat without ready() does not satisfy promotion
            return emptyList()
        }
        val prev = trialLastHeartbeatAtMs ?: trialReadyAtMs!!
        if (nowMs - prev > TRIAL_HEARTBEAT_TIMEOUT_MS) {
            return failTrial("heartbeat_gap", nowMs)
        }
        trialLastHeartbeatAtMs = nowMs
        trialHeartbeatCount += 1
        return checkPromotion(nowMs)
    }

    fun onTick(nowMs: Long): List<WatchdogAction> {
        // 1. Check PROMOTED cooldown expiry -> retry knownGood automatically!
        val cd = cooldownUntilMs
        if (mode == WatchdogMode.FACTORY && cd != null && nowMs >= cd) {
            val kg = knownGood
            cooldownUntilMs = null
            if (kg != null) {
                mode = WatchdogMode.PROMOTED
                active = kg
                promotedCrashTimestamps.clear()
                persistState()
                return listOf(WatchdogAction.LoadSlot(kg.slot, kg.version, "cooldown_retry_known_good"))
            }
        }

        // 2. Check TRIAL deadlines and promotion
        if (mode == WatchdogMode.TRIAL) {
            val readyAt = trialReadyAtMs
            if (readyAt == null) {
                if (nowMs - trialStartedAtMs > TRIAL_READY_TIMEOUT_MS) {
                    return failTrial("ready_timeout", nowMs)
                }
                return emptyList()
            }
            val lastHb = trialLastHeartbeatAtMs ?: readyAt
            if (nowMs - lastHb > TRIAL_HEARTBEAT_TIMEOUT_MS) {
                return failTrial("heartbeat_timeout", nowMs)
            }
            return checkPromotion(nowMs)
        }

        return emptyList()
    }

    fun onJsFatalError(reason: String, nowMs: Long): List<WatchdogAction> {
        return when (mode) {
            WatchdogMode.TRIAL -> failTrial("js_error:$reason", nowMs)
            WatchdogMode.PROMOTED -> handlePromotedCrash(nowMs)
            WatchdogMode.FACTORY -> emptyList()
        }
    }

    fun onRenderProcessGone(nowMs: Long): List<WatchdogAction> {
        return when (mode) {
            WatchdogMode.TRIAL -> failTrial("render_process_gone", nowMs)
            WatchdogMode.PROMOTED -> handlePromotedCrash(nowMs)
            WatchdogMode.FACTORY -> listOf(WatchdogAction.RecreateWebView(Slot.FACTORY, "factory"))
        }
    }

    fun forceFactory(nowMs: Long): List<WatchdogAction> {
        mode = WatchdogMode.FACTORY
        active = SlotRef(Slot.FACTORY, "factory", 0L)
        cooldownUntilMs = null
        promotedCrashTimestamps.clear()
        persistState()
        return listOf(WatchdogAction.LoadSlot(Slot.FACTORY, "factory", "force_factory"))
    }

    fun rollbackToKnownGood(): List<WatchdogAction> {
        val kg = knownGood
        return if (kg != null) {
            mode = WatchdogMode.PROMOTED
            active = kg
            cooldownUntilMs = null
            promotedCrashTimestamps.clear()
            persistState()
            listOf(WatchdogAction.LoadSlot(kg.slot, kg.version, "manual_rollback"))
        } else {
            forceFactory(0L)
        }
    }

    private fun checkPromotion(nowMs: Long): List<WatchdogAction> {
        val readyAt = trialReadyAtMs ?: return emptyList()
        val uptime = nowMs - trialStartedAtMs
        val cleanSinceReady = nowMs - readyAt
        if (trialHeartbeatCount >= TRIAL_REQUIRED_HEARTBEATS &&
            cleanSinceReady >= TRIAL_MIN_ERROR_FREE_MS &&
            uptime >= TRIAL_PROMOTE_UPTIME_MS
        ) {
            knownGood = active
            highestSeenSeq = maxOf(highestSeenSeq, active.manifestSeq)
            pendingTrialVersion = null
            pendingTrialSeq = 0L
            pendingTrialAttempts = 0
            mode = WatchdogMode.PROMOTED
            promotedCrashTimestamps.clear()
            persistState()
            return listOf(WatchdogAction.NotifyPromoted(active.version, active.manifestSeq))
        }
        return emptyList()
    }

    private fun failTrial(reason: String, nowMs: Long): List<WatchdogAction> {
        val badVersion = active.version
        val badSeq = active.manifestSeq
        // Never blacklist knownGood even if somehow version collided
        if (knownGood?.version != badVersion && badVersion != "factory") {
            _blacklisted.add(badVersion)
        }
        highestSeenSeq = maxOf(highestSeenSeq, badSeq)
        pendingTrialVersion = null
        pendingTrialSeq = 0L
        pendingTrialAttempts = 0
        val kg = knownGood
        val actions = mutableListOf<WatchdogAction>(
            WatchdogAction.NotifyTrialBlacklisted(badVersion, reason)
        )
        if (kg != null) {
            mode = WatchdogMode.PROMOTED
            active = kg
            cooldownUntilMs = null
            promotedCrashTimestamps.clear()
            actions.add(WatchdogAction.LoadSlot(kg.slot, kg.version, "trial_rollback:$reason"))
        } else {
            mode = WatchdogMode.FACTORY
            active = SlotRef(Slot.FACTORY, "factory", 0L)
            cooldownUntilMs = null
            actions.add(WatchdogAction.LoadSlot(Slot.FACTORY, "factory", "trial_rollback_factory:$reason"))
        }
        persistState()
        return actions
    }

    private fun handlePromotedCrash(nowMs: Long): List<WatchdogAction> {
        // INVARIANT: NEVER blacklist knownGood!
        promotedCrashTimestamps.addLast(nowMs)
        while (promotedCrashTimestamps.isNotEmpty() &&
            nowMs - promotedCrashTimestamps.first() > PROMOTED_CRASH_WINDOW_MS
        ) {
            promotedCrashTimestamps.removeFirst()
        }
        return if (promotedCrashTimestamps.size >= PROMOTED_CRASH_THRESHOLD) {
            promotedCrashTimestamps.clear()
            mode = WatchdogMode.FACTORY
            active = SlotRef(Slot.FACTORY, "factory", 0L)
            cooldownUntilMs = nowMs + PROMOTED_COOLDOWN_MS
            persistState()
            listOf(WatchdogAction.LoadSlot(Slot.FACTORY, "factory", "promoted_cooldown_10m"))
        } else {
            listOf(WatchdogAction.RecreateWebView(active.slot, active.version))
        }
    }

    fun loadStateOrFactory() {
        val f = stateFile ?: return
        if (!f.exists()) return
        try {
            val obj = JSONObject(f.readText(StandardCharsets.UTF_8))
            highestSeenSeq = obj.optLong("highest_seen_seq", 0L)
            _blacklisted.clear()
            val bl = obj.optJSONArray("blacklisted") ?: JSONArray()
            for (i in 0 until bl.length()) {
                _blacklisted.add(bl.getString(i))
            }
            knownGood = obj.optJSONObject("known_good")?.let { kg ->
                val slot = Slot.valueOf(kg.getString("slot"))
                val version = kg.getString("version")
                val seq = kg.getLong("manifest_seq")
                if (slot == Slot.FACTORY) null else SlotRef(slot, version, seq)
            }
            // Enforce invariant even if file was manually tampered: knownGood is never blacklisted
            knownGood?.let { _blacklisted.remove(it.version) }

            pendingTrialVersion = null
            pendingTrialSeq = 0L
            pendingTrialAttempts = 0
            var needsPersist = false
            obj.optJSONObject("pending_trial")?.let { pt ->
                val pVer = pt.optString("version", "")
                val pSeq = pt.optLong("manifest_seq", 0L)
                val pAtt = pt.optInt("attempts", 0)
                if (pVer.isNotEmpty() && pSeq > 0L) {
                    if (!readOnly && pAtt >= MAX_INTERRUPTED_TRIAL_ATTEMPTS) {
                        if (knownGood?.version != pVer && pVer != "factory") {
                            _blacklisted.add(pVer)
                        }
                        highestSeenSeq = maxOf(highestSeenSeq, pSeq)
                        needsPersist = true
                    } else {
                        pendingTrialVersion = pVer
                        pendingTrialSeq = pSeq
                        pendingTrialAttempts = pAtt
                    }
                }
            }

            val kg = knownGood
            if (kg != null) {
                mode = WatchdogMode.PROMOTED
                active = kg
            } else {
                mode = WatchdogMode.FACTORY
                active = SlotRef(Slot.FACTORY, "factory", 0L)
            }
            if (needsPersist && !readOnly) {
                persistState()
            }
        } catch (_: Exception) {
            // Corrupt/truncated state.json -> boot cleanly into FACTORY
            mode = WatchdogMode.FACTORY
            active = SlotRef(Slot.FACTORY, "factory", 0L)
            knownGood = null
            pendingTrialVersion = null
            pendingTrialSeq = 0L
            pendingTrialAttempts = 0
            cooldownUntilMs = null
        }
    }

    private fun persistState() {
        val f = stateFile ?: return
        f.parentFile?.mkdirs()
        val obj = JSONObject()
        obj.put("highest_seen_seq", highestSeenSeq)
        val bl = JSONArray()
        for (v in _blacklisted) bl.put(v)
        obj.put("blacklisted", bl)
        knownGood?.let { kg ->
            obj.put(
                "known_good",
                JSONObject()
                    .put("slot", kg.slot.name)
                    .put("version", kg.version)
                    .put("manifest_seq", kg.manifestSeq)
            )
        }
        val ptVer = pendingTrialVersion
        if (ptVer != null && pendingTrialSeq > 0L) {
            obj.put(
                "pending_trial",
                JSONObject()
                    .put("version", ptVer)
                    .put("manifest_seq", pendingTrialSeq)
                    .put("attempts", pendingTrialAttempts)
            )
        }
        val tmp = File(f.parentFile, "${f.name}.tmp")
        FileOutputStream(tmp).use { fos ->
            fos.write(obj.toString().toByteArray(StandardCharsets.UTF_8))
            fos.flush()
            fos.fd.sync()
        }
        Files.move(tmp.toPath(), f.toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE)
    }
}
