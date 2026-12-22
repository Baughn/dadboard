package info.brage.dadboard.core

enum class RecoveryModalState {
    CLOSED,
    TIER1_RESTART,
    TIER2_PIN_ENTRY,
    TIER2_WIFI_PICKER
}

/**
 * Hidden 10-second continuous top-right corner hold state machine.
 * - Releasing before 10s cancels cleanly (zero cloth-wiping / tremor false triggers).
 * - Modal auto-dismisses after 20s idle.
 * - [pixelCopyPaused] is ALWAYS true whenever Tier-2 PIN entry or the Android Wi-Fi picker is active.
 */
class CornerHoldController(private val expectedPin: String) {
    companion object {
        const val HOLD_DURATION_MS = 10_000L
        const val AUTO_DISMISS_MS = 20_000L
    }

    var modalState: RecoveryModalState = RecoveryModalState.CLOSED
        private set

    val pixelCopyPaused: Boolean
        get() = modalState == RecoveryModalState.TIER2_PIN_ENTRY ||
            modalState == RecoveryModalState.TIER2_WIFI_PICKER

    private var pressStartedAtMs: Long? = null
    private var modalOpenedAtMs: Long = 0L

    fun onCornerPressDown(nowMs: Long) {
        if (modalState == RecoveryModalState.CLOSED && pressStartedAtMs == null) {
            pressStartedAtMs = nowMs
        }
    }

    fun onCornerPressUp() {
        pressStartedAtMs = null
    }

    fun onTick(nowMs: Long) {
        val pressStart = pressStartedAtMs
        if (modalState == RecoveryModalState.CLOSED && pressStart != null) {
            if (nowMs - pressStart >= HOLD_DURATION_MS) {
                pressStartedAtMs = null
                modalState = RecoveryModalState.TIER1_RESTART
                modalOpenedAtMs = nowMs
            }
            return
        }
        if (modalState == RecoveryModalState.TIER1_RESTART || modalState == RecoveryModalState.TIER2_PIN_ENTRY) {
            if (nowMs - modalOpenedAtMs >= AUTO_DISMISS_MS) {
                modalState = RecoveryModalState.CLOSED
            }
        }
    }

    fun openTier2Pin(nowMs: Long) {
        if (modalState == RecoveryModalState.TIER1_RESTART) {
            modalState = RecoveryModalState.TIER2_PIN_ENTRY
            modalOpenedAtMs = nowMs
        }
    }

    fun submitPin(pin: String, nowMs: Long): Boolean {
        if (modalState != RecoveryModalState.TIER2_PIN_ENTRY) return false
        modalOpenedAtMs = nowMs
        return if (pin == expectedPin) {
            modalState = RecoveryModalState.TIER2_WIFI_PICKER
            true
        } else {
            false
        }
    }

    fun dismiss() {
        pressStartedAtMs = null
        modalState = RecoveryModalState.CLOSED
    }
}
