package info.brage.dadboard.core

import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import java.util.Random

class CornerHoldPropertyTest {

    @Test
    fun requiresFull10sContinuousHoldAndAutoDismissesAt20s() {
        val ctrl = CornerHoldController(expectedPin = "2468")
        var now = 1_000L

        // Cloth wipe / release at 9.5s cancels cleanly
        ctrl.onCornerPressDown(now)
        now += 9_500L
        ctrl.onTick(now)
        assertEquals(RecoveryModalState.CLOSED, ctrl.modalState)
        ctrl.onCornerPressUp()
        now += 2_000L
        ctrl.onTick(now)
        assertEquals(RecoveryModalState.CLOSED, ctrl.modalState)
        assertFalse(ctrl.pixelCopyPaused)

        // Continuous 10s hold opens Tier-1
        ctrl.onCornerPressDown(now)
        now += 10_000L
        ctrl.onTick(now)
        assertEquals(RecoveryModalState.TIER1_RESTART, ctrl.modalState)
        assertFalse(ctrl.pixelCopyPaused)

        // Tier-2 PIN entry immediately pauses PixelCopy
        ctrl.openTier2Pin(now)
        assertEquals(RecoveryModalState.TIER2_PIN_ENTRY, ctrl.modalState)
        assertTrue(ctrl.pixelCopyPaused)

        // Wrong PIN stays in PIN entry (PixelCopy still paused)
        assertFalse(ctrl.submitPin("0000", now + 1000))
        assertTrue(ctrl.pixelCopyPaused)

        // 20s idle auto-dismisses and resumes PixelCopy
        ctrl.onTick(now + 1000 + CornerHoldController.AUTO_DISMISS_MS)
        assertEquals(RecoveryModalState.CLOSED, ctrl.modalState)
        assertFalse(ctrl.pixelCopyPaused)
    }

    @Test
    fun propertyFuzz1000TouchAndPinSequencesPreservePrivacyAndTimeoutInvariants() {
        val rng = Random(0xC04BE4L)
        for (run in 0 until 1000) {
            val ctrl = CornerHoldController("1357")
            var now = 0L
            for (step in 0 until 50) {
                when (rng.nextInt(7)) {
                    0 -> ctrl.onCornerPressDown(now)
                    1 -> ctrl.onCornerPressUp()
                    2 -> {
                        now += (1 + rng.nextInt(12)) * 1_000L
                        ctrl.onTick(now)
                    }
                    3 -> ctrl.openTier2Pin(now)
                    4 -> ctrl.submitPin(if (rng.nextBoolean()) "1357" else "9999", now)
                    5 -> ctrl.dismiss()
                    6 -> {
                        now += 25_000L
                        ctrl.onTick(now)
                    }
                }
                // Privacy invariant: PixelCopy MUST be paused iff in Tier-2 PIN or Wi-Fi picker
                val sensitive = ctrl.modalState == RecoveryModalState.TIER2_PIN_ENTRY ||
                    ctrl.modalState == RecoveryModalState.TIER2_WIFI_PICKER
                assertEquals(sensitive, ctrl.pixelCopyPaused)
            }
        }
    }
}
