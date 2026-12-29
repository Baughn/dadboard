package info.brage.dadboard.core

enum class RecoveryModalState {
    CLOSED,
    TIER1_RESTART,
    TIER2_PIN_ENTRY,
    TIER2_ADMIN_MENU,
    TIER2_WIFI_PICKER
}

/**
 * Hidden 10-second continuous top-right corner hold state machine.
 * - Releasing before 10s cancels cleanly (zero cloth-wiping / tremor false triggers).
 * - Modal auto-dismisses after 20s idle (60s for the post-PIN admin menu).
 * - [pixelCopyPaused] is ALWAYS true whenever Tier-2 PIN entry, admin menu, or
 *   temporary maintenance exit (Wi-Fi / Android launcher) is active.
 */
class CornerHoldController(private val expectedPin: String) {
    companion object {
        const val HOLD_DURATION_MS = 10_000L
        const val HOLD_FEEDBACK_DELAY_MS = 2_000L
        const val AUTO_DISMISS_MS = 20_000L
        const val ADMIN_MENU_AUTO_DISMISS_MS = 60_000L
        const val MAINTENANCE_EXIT_DURATION_MS = 10 * 60_000L
    }

    var modalState: RecoveryModalState = RecoveryModalState.CLOSED
        private set

    var lastPinError: Boolean = false
        private set

    val pixelCopyPaused: Boolean
        get() = modalState == RecoveryModalState.TIER2_PIN_ENTRY ||
            modalState == RecoveryModalState.TIER2_ADMIN_MENU ||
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

    /**
     * Returns remaining countdown seconds (1..8) only after [HOLD_FEEDBACK_DELAY_MS]
     * of continuous hold, so accidental brushes never show any visual UI.
     */
    fun remainingHoldSeconds(nowMs: Long): Int? {
        val pressStart = pressStartedAtMs ?: return null
        if (modalState != RecoveryModalState.CLOSED) return null
        val elapsed = nowMs - pressStart
        if (elapsed < HOLD_FEEDBACK_DELAY_MS) return null
        val remainingMs = (HOLD_DURATION_MS - elapsed).coerceAtLeast(0L)
        return ((remainingMs + 999L) / 1000L).toInt().coerceAtLeast(1)
    }

    fun onTick(nowMs: Long) {
        val pressStart = pressStartedAtMs
        if (modalState == RecoveryModalState.CLOSED && pressStart != null) {
            if (nowMs - pressStart >= HOLD_DURATION_MS) {
                pressStartedAtMs = null
                lastPinError = false
                modalState = RecoveryModalState.TIER1_RESTART
                modalOpenedAtMs = nowMs
            }
            return
        }
        if (modalState == RecoveryModalState.TIER1_RESTART || modalState == RecoveryModalState.TIER2_PIN_ENTRY) {
            if (nowMs - modalOpenedAtMs >= AUTO_DISMISS_MS) {
                lastPinError = false
                modalState = RecoveryModalState.CLOSED
            }
            return
        }
        if (modalState == RecoveryModalState.TIER2_ADMIN_MENU) {
            if (nowMs - modalOpenedAtMs >= ADMIN_MENU_AUTO_DISMISS_MS) {
                lastPinError = false
                modalState = RecoveryModalState.CLOSED
            }
        }
    }

    fun openTier2Pin(nowMs: Long) {
        if (modalState == RecoveryModalState.TIER1_RESTART) {
            lastPinError = false
            modalState = RecoveryModalState.TIER2_PIN_ENTRY
            modalOpenedAtMs = nowMs
        }
    }

    fun submitPin(pin: String, nowMs: Long): Boolean {
        if (modalState != RecoveryModalState.TIER2_PIN_ENTRY) return false
        modalOpenedAtMs = nowMs
        return if (pin.trim() == expectedPin) {
            lastPinError = false
            modalState = RecoveryModalState.TIER2_ADMIN_MENU
            true
        } else {
            lastPinError = true
            false
        }
    }

    fun enterMaintenanceExit() {
        if (modalState == RecoveryModalState.TIER2_ADMIN_MENU) {
            lastPinError = false
            modalState = RecoveryModalState.TIER2_WIFI_PICKER
        }
    }

    fun onReturnedToForeground() {
        if (modalState == RecoveryModalState.TIER2_WIFI_PICKER) {
            pressStartedAtMs = null
            lastPinError = false
            modalState = RecoveryModalState.CLOSED
        }
    }

    fun dismiss() {
        pressStartedAtMs = null
        lastPinError = false
        modalState = RecoveryModalState.CLOSED
    }
}
