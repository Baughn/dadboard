package info.brage.dadboard.core

import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.util.Random

class WatchdogAndCachePropertyTest {

    @Test
    fun trialPromotesOnlyAfterReadyHeartbeatsAnd120sCleanUptime(@TempDir tmp: File) {
        val stateFile = File(tmp, "state.json")
        val wd = WatchdogStateMachine(stateFile)
        assertEquals(WatchdogMode.FACTORY, wd.mode)

        var now = 1_000L
        val startActions = wd.startTrial(Slot.SLOT_A, "v1", 1L, now)
        assertTrue(startActions.any { it is WatchdogAction.LoadSlot && it.version == "v1" })
        assertEquals(WatchdogMode.TRIAL, wd.mode)

        now += 3_000L
        assertTrue(wd.onReady("v1", now).isEmpty())

        // Send heartbeats every 10s up to 110s -> still TRIAL
        for (i in 1..11) {
            now += 10_000L
            val acts = wd.onHeartbeat(now)
            assertTrue(acts.isEmpty(), "Should not promote before 120s uptime (step $i)")
            assertEquals(WatchdogMode.TRIAL, wd.mode)
        }

        // At 123s total uptime (>= 120s, >= 45s clean, >= 3 heartbeats) -> PROMOTED!
        now += 10_000L
        val promo = wd.onHeartbeat(now)
        assertTrue(promo.any { it is WatchdogAction.NotifyPromoted && it.version == "v1" })
        assertEquals(WatchdogMode.PROMOTED, wd.mode)
        assertEquals("v1", wd.knownGood?.version)

        // Reloading from persisted state.json restores knownGood in PROMOTED mode
        val wdReloaded = WatchdogStateMachine(stateFile)
        assertEquals(WatchdogMode.PROMOTED, wdReloaded.mode)
        assertEquals("v1", wdReloaded.knownGood?.version)
    }

    @Test
    fun trialSingleStrikeRollsBackAndBlacklistsWhilePromotedNeverBlacklists(@TempDir tmp: File) {
        val stateFile = File(tmp, "state.json")
        val wd = WatchdogStateMachine(stateFile)
        var now = 10_000L

        // Promote v1
        wd.startTrial(Slot.SLOT_A, "v1", 1L, now)
        now += 2_000L
        wd.onReady("v1", now)
        repeat(13) {
            now += 10_000L
            wd.onHeartbeat(now)
        }
        assertEquals(WatchdogMode.PROMOTED, wd.mode)
        assertEquals("v1", wd.knownGood?.version)

        // Start v2 TRIAL -> 1 JS error -> immediate rollback to v1 + blacklist v2
        val badSlot = wd.nextInactiveSlot()
        assertEquals(Slot.SLOT_B, badSlot)
        wd.startTrial(badSlot, "v2", 2L, now)
        val failActions = wd.onJsFatalError("ReferenceError", now + 1000)
        assertTrue(failActions.any { it is WatchdogAction.NotifyTrialBlacklisted && it.version == "v2" })
        assertTrue(failActions.any { it is WatchdogAction.LoadSlot && it.version == "v1" })
        assertEquals(WatchdogMode.PROMOTED, wd.mode)
        assertTrue(wd.blacklistedVersions.contains("v2"))
        assertFalse(wd.canAcceptBundle("v2", 3L))

        // PROMOTED transient crashes: 1..4 -> recreate WebView, NEVER blacklist v1!
        for (i in 1..4) {
            now += 5_000L
            val acts = wd.onRenderProcessGone(now)
            assertTrue(acts.any { it is WatchdogAction.RecreateWebView && it.version == "v1" })
            assertEquals(WatchdogMode.PROMOTED, wd.mode)
            assertFalse(wd.blacklistedVersions.contains("v1"))
        }

        // 5th crash within 2 minutes -> 10-min FACTORY cooldown, STILL NEVER blacklist v1!
        now += 5_000L
        val cdActs = wd.onRenderProcessGone(now)
        assertTrue(cdActs.any { it is WatchdogAction.LoadSlot && it.slot == Slot.FACTORY })
        assertEquals(WatchdogMode.FACTORY, wd.mode)
        assertFalse(wd.blacklistedVersions.contains("v1"))

        // After 10 minutes -> automatically retries knownGood v1
        now += WatchdogStateMachine.PROMOTED_COOLDOWN_MS
        val retryActs = wd.onTick(now)
        assertTrue(retryActs.any { it is WatchdogAction.LoadSlot && it.version == "v1" })
        assertEquals(WatchdogMode.PROMOTED, wd.mode)
        assertEquals("v1", wd.active.version)
    }

    @Test
    fun corruptStateJsonBootsCleanlyIntoFactory(@TempDir tmp: File) {
        val stateFile = File(tmp, "state.json")
        stateFile.writeText("{truncated garbage")
        val wd = WatchdogStateMachine(stateFile)
        assertEquals(WatchdogMode.FACTORY, wd.mode)
        assertEquals(Slot.FACTORY, wd.active.slot)
    }

    @Test
    fun interruptedTrialRetriesAfterRebootAndBlacklistsAfterThreeInterruptedTries(@TempDir tmp: File) {
        val stateFile = File(tmp, "state.json")
        var now = 1_000L

        // Promote v4 (seq 4)
        val wd0 = WatchdogStateMachine(stateFile)
        wd0.startTrial(Slot.SLOT_A, "v4", 4L, now)
        now += 2_000L
        wd0.onReady("v4", now)
        repeat(13) {
            now += 10_000L
            wd0.onHeartbeat(now)
        }
        assertEquals(WatchdogMode.PROMOTED, wd0.mode)
        assertEquals(4L, wd0.highestSeenSeq)

        // Start v6 (seq 6) trial, then simulate reboot before 2-minute promotion (attempt 1)
        val acts1 = wd0.startTrial(wd0.nextInactiveSlot(), "v6", 6L, now)
        assertTrue(acts1.isNotEmpty())
        assertEquals(4L, wd0.highestSeenSeq, "highestSeenSeq must not advance before promotion or failure")

        // After reboot #1: back on v4, v6 is STILL acceptable and NOT blacklisted
        val wd1 = WatchdogStateMachine(stateFile)
        assertEquals("v4", wd1.active.version)
        assertEquals(4L, wd1.highestSeenSeq)
        assertFalse(wd1.blacklistedVersions.contains("v6"))
        assertTrue(wd1.canAcceptBundle("v6", 6L))

        // Attempt 2 interrupted by reboot
        assertTrue(wd1.startTrial(wd1.nextInactiveSlot(), "v6", 6L, now).isNotEmpty())
        val wd2 = WatchdogStateMachine(stateFile)
        assertTrue(wd2.canAcceptBundle("v6", 6L))

        // Attempt 3 interrupted by reboot -> on next boot, v6 is blacklisted and highestSeenSeq advances to 6
        assertTrue(wd2.startTrial(wd2.nextInactiveSlot(), "v6", 6L, now).isNotEmpty())
        val wd3 = WatchdogStateMachine(stateFile)
        assertEquals("v4", wd3.active.version)
        assertTrue(wd3.blacklistedVersions.contains("v6"))
        assertEquals(6L, wd3.highestSeenSeq)
        assertFalse(wd3.canAcceptBundle("v6", 6L))
    }

    @Test
    fun twoPhaseDataCacheOnlyCommitsOnMatchingAck(@TempDir tmp: File) {
        val cacheFile = File(tmp, "last_good_data.json")
        val cache = DataCache(cacheFile)

        cache.stage("""{"ok":1}""", "hash1")
        assertNull(cache.readLastGood(), "Must not write to disk before ackDataRender")
        assertFalse(cache.ackDataRender("wrong_hash"))
        assertNull(cache.readLastGood())
        assertTrue(cache.ackDataRender("hash1"))
        assertEquals("""{"ok":1}""", cache.readLastGood())

        // Subsequent poison JSON that fails to render never overwrites hash1
        cache.stage("""{"poison":true}""", "hash2")
        assertEquals("""{"ok":1}""", cache.readLastGood())
    }

    @Test
    fun propertyFuzz2000RandomEventSequencesPreserveAllSafetyInvariants(@TempDir tmp: File) {
        val rng = Random(0xDAD_B0A4DL)
        var nextSeq = 1L

        for (run in 0 until 2000) {
            val stateFile = File(tmp, "fuzz_$run.json")
            val cacheFile = File(tmp, "cache_$run.json")
            val wd = WatchdogStateMachine(stateFile)
            val cache = DataCache(cacheFile)
            var now = 100_000L
            var committedJson: String? = null
            var stagedJson: String? = null
            var stagedHash: String? = null

            for (step in 0 until 60) {
                when (rng.nextInt(11)) {
                    0 -> { // Start a new TRIAL bundle
                        val seq = if (rng.nextBoolean()) nextSeq++ else (nextSeq - 1).coerceAtLeast(1L)
                        val ver = "v$seq"
                        val slot = wd.nextInactiveSlot()
                        val acceptedBefore = wd.canAcceptBundle(ver, seq)
                        val acts = wd.startTrial(slot, ver, seq, now)
                        if (!acceptedBefore) {
                            assertTrue(acts.isEmpty(), "Rejected bundle must not produce actions")
                        }
                    }
                    1 -> wd.onReady(wd.active.version, now)
                    2 -> wd.onHeartbeat(now)
                    3 -> {
                        now += (1 + rng.nextInt(30)) * 1_000L
                        wd.onTick(now)
                    }
                    4 -> wd.onJsFatalError("fuzz_err", now)
                    5 -> wd.onRenderProcessGone(now)
                    6 -> {
                        now += 610_000L // jump past 10m cooldown
                        wd.onTick(now)
                    }
                    7 -> wd.forceFactory(now)
                    8 -> wd.rollbackToKnownGood()
                    9 -> { // Stage random JSON + optionally ack with matching or wrong hash
                        val j = """{"step":$step}"""
                        val h = "h_$run:$step"
                        cache.stage(j, h)
                        stagedJson = j
                        stagedHash = h
                        if (rng.nextBoolean()) {
                            assertTrue(cache.ackDataRender(h))
                            committedJson = j
                            stagedJson = null
                            stagedHash = null
                        } else {
                            assertFalse(cache.ackDataRender("wrong_$h"))
                        }
                    }
                    10 -> { // Corrupt state.json and ensure reload lands safely in FACTORY
                        if (rng.nextInt(10) == 0) {
                            stateFile.writeText("{corrupt")
                            wd.loadStateOrFactory()
                            assertEquals(WatchdogMode.FACTORY, wd.mode)
                            assertEquals(Slot.FACTORY, wd.active.slot)
                        }
                    }
                }

                // === NON-NEGOTIABLE INVARIANTS CHECKED AFTER EVERY SINGLE EVENT ===
                // 1. knownGood is NEVER blacklisted
                wd.knownGood?.let { kg ->
                    assertFalse(
                        wd.blacklistedVersions.contains(kg.version),
                        "INVARIANT VIOLATION: knownGood ${kg.version} was blacklisted!"
                    )
                }
                // 2. factory is NEVER blacklisted
                assertFalse(wd.blacklistedVersions.contains("factory"))
                // 3. Active mode and slot are always coherent
                if (wd.mode == WatchdogMode.FACTORY) {
                    assertEquals(Slot.FACTORY, wd.active.slot)
                } else {
                    assertNotEquals(Slot.FACTORY, wd.active.slot)
                }
                // 4. last_good_data.json on disk ALWAYS equals the last acked JSON (never unacked staged JSON)
                assertEquals(committedJson, cache.readLastGood())
                if (stagedJson != null && stagedJson != committedJson) {
                    assertNotEquals(stagedJson, cache.readLastGood())
                }
            }
            stateFile.delete()
            cacheFile.delete()
        }
    }

    @Test
    fun readOnlyLoadDoesNotBlacklistRunningThirdTrialOrMutateStateFile(@TempDir tmp: File) {
        val stateFile = File(tmp, "state.json")

        // Simulate 3rd attempt of a running trial persisted by MainActivity
        val writer = WatchdogStateMachine(stateFile)
        writer.startTrial(Slot.SLOT_A, "v8", 8L, 1_000L)
        WatchdogStateMachine(stateFile).startTrial(Slot.SLOT_A, "v8", 8L, 2_000L)
        WatchdogStateMachine(stateFile).startTrial(Slot.SLOT_A, "v8", 8L, 3_000L)
        val beforeText = stateFile.readText()

        // OpsService read-only inspection must NOT blacklist v8 or overwrite state.json
        val ro = WatchdogStateMachine(stateFile, readOnly = true)
        assertFalse(ro.blacklistedVersions.contains("v8"))
        assertEquals(0L, ro.highestSeenSeq)
        assertEquals(beforeText, stateFile.readText())

        // A real MainActivity restart (readOnly = false) DOES blacklist after 3 interrupted attempts
        val restarted = WatchdogStateMachine(stateFile, readOnly = false)
        assertTrue(restarted.blacklistedVersions.contains("v8"))
        assertEquals(8L, restarted.highestSeenSeq)
    }
}
