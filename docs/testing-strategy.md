# Dadboard — Testing & Verification Strategy

**Core Principle:** The highest-stakes failure mode is bricking the frozen Android Device Owner shell (a 12-hour trip from Dublin to fix). Testing therefore concentrates automated rigor—including **stateful property/fuzz tests**—on the frozen shell's state machines, cross-language bundle verification, server state/protocol invariants, and the `1280×800` wall-tablet UI, while **never touching the live Altibox TV** during automated test runs.

---

## 1. Frozen Android Shell (`android/`) — Highest Priority

Keep the ~250–280 LOC shell cleanly split between **pure Kotlin state machines** (zero Android framework dependencies, sub-second JVM tests via `./gradlew test`) and **thin Android glue** (verified via ADB on the real Lenovo `TB336FU` before the End-of-Day-3 freeze).

### Pure JVM Unit & Property/Fuzz Tests (`./gradlew test`)
1. **Cross-Language Rust → Kotlin Bundle Verifier Test:**
   - The Rust `server/` test suite exports a real signed bundle fixture (manifest JSON + zip + `SHA256withECDSA` P-256 signature) that the Kotlin JVM verifier test validates directly.
   - Guarantees zero DER vs. IEEE-P1363 ECDSA mismatch, zero canonicalization drift, and safe zip extraction.
   - **Negative cases:** tampered file byte, wrong/corrupt signature, missing or unlisted extra file, `manifest_seq <= current_seq` replay/downgrade, `min_shell_version > SHELL_VERSION`, zip path traversal (`../`).
2. **Stateful Property / Randomized Sequence Tests (`TRIAL` vs. `PROMOTED` Watchdog + Slot Manager + Two-Phase JSON Cache):**
   - Feed thousands of arbitrary event sequences (with a fake monotonic clock and in-memory/temp filesystem):
     - `Download(seq, valid/corrupt)`, `Ready(v)`, `Heartbeat`, `JsError`, `RenderProcessGone`, `ClockAdvance(dt)`, `ClockJumpBackwards`, `SyncData(hash, valid/corrupt)`, `AckDataRender(hash)`, `ForceFactory`, `RollbackTo(v)`, `ProcessCrashAndRestart`, `TruncateStateJson`.
   - **Invariants asserted after *every* single step:**
     - `known_good` is **never** added to `blacklisted_versions` (even across repeated `onRenderProcessGone` bursts and 10-min `factory/` cooldowns).
     - A `TRIAL` bundle is **never** promoted without satisfying `ready()` ≤15s, zero fatal errors for 45s, 3 consecutive heartbeats, and 120s clean uptime.
     - Any single fatal error, renderer crash, or >20s heartbeat gap in `TRIAL` immediately reverts to `known_good` (or `factory/`) and blacklists `bad_version`.
     - No unverified or downgraded (`manifest_seq <= current`) bundle is ever activated.
     - `last_good_data.json` is **never** overwritten unless `ackDataRender(matchingHash)` succeeds.
     - Corrupt or missing `state.json` always boots cleanly into `factory/` (never crashes or leaves an undefined active slot).
     - After any finite burst of transient `PROMOTED` crashes followed by calm operation, the shell eventually recovers from the 10-min `factory/` cooldown back to `known_good`.
3. **10-Second Corner-Hold & Privacy Modal Property Tests:**
   - Arbitrary press/release/pause/timeout/PIN sequences verify:
     - Any release before 10s cancels (no cloth-wipe or tremor misfires).
     - Continuous hold ≥10s opens Tier-1; 20s idle auto-dismisses cleanly.
     - `pixelCopyPaused` is **always** `true` whenever Tier-2 PIN entry or the Android Wi-Fi picker is active, and returns to `false` once dismissed.
4. **TCP Byte-Forwarder Framing Tests (Tablet-Only TV Fallback):**
   - Randomized frame chunking, concurrent close/EOF, and reconnect teardown against a local loopback echo/mock server.

### Real-Device ADB Smoke Tests (Lenovo `TB336FU`, Day 2–3 Before Freeze)
1. **Per-Version HTTP Origin Isolation:** Load `v1` and `v2` (`http://v<N>.appassets.dadboard.internal`), poison `localStorage` in `v2`, roll back to `v1` and `factory/` → confirm zero state leakage and Service Workers disabled.
2. **`:ops` Separate-Process Survival:** Confirm two PIDs (`main` + `:ops`). Trigger an intentional infinite JS loop / crash in `main` → verify `:ops` remains connected over WebSocket, executes `rollback_to` / `force_factory`, and recovers `main`.
3. **`PixelCopy` Privacy Gate:** Confirm Overview returns a valid JPEG; open Tier-2 PIN screen and confirm screenshot requests are refused/paused.
4. **Device Owner & ZUI Survival:** Reboot lands directly in Dadboard (`LockTask`, zero lockscreen, zero `com.zui.freeform.sidebar`), Wi-Fi reconnects automatically, and overnight `com.zui.pp` leaves `:ops` and Tailscale alive.

---

## 2. Rust Server (`server/`) — `cargo test` + `proptest`

1. **Bundle Signer & Publisher:**
   - Deterministic zip generation, per-file SHA-256, P-256 ECDSA sign/verify round-trip, strict monotonic `manifest_seq`.
   - Exports a signed bundle test vector consumed by the Kotlin JVM test suite.
   - **Property tests (`proptest`):** arbitrary file trees/contents always verify when unmodified and always fail verification when any single byte, filename, or `manifest_seq` is mutated.
2. **SQLite Board State & Domain Rules:**
   - Ongoing Situations auto-expire cleanly after their mandatory expiry timestamp; Dad's `✓ Fint, har sett det` acknowledgment persists and reflects in the family UI; WAL concurrent reads/writes never fail; invalid inputs return 4xx.
   - **Property tests (`proptest`):** arbitrary sequences of card creates, edits, expiries, acknowledgments, and clock advancements never produce orphaned rows, negative/corrupt state, or leaked expired items on Dad's board.
3. **Tablet WebSocket & HTTP API:**
   - Bearer token auth rejects missing/wrong tokens (401); accepts valid tablet token.
   - Live command dispatch (`sync`, `rollback_to`, `force_factory`, `screenshot`), telemetry/blacklist persistence, and clean session replacement on abrupt disconnect/reconnect.
4. **Dead-Man Alerting (Raw Discord Webhook behind an injectable HTTP endpoint/mock):**
   - Fires on >5 min missed heartbeat (>2 min post-deploy) and on `TRIAL` bundle blacklist.
   - **Property/state test:** arbitrary sequences of heartbeats, disconnects, reconnects, and clock ticks fire alerts when thresholds are crossed and deduplicate (never spam Discord every 10 seconds), resetting cleanly once heartbeats resume.
5. **Altibox TV Controller (Mock ADB Transport — Zero Live TV Calls):**
   - Tests stateless macros (`wake` → `KEYCODE_TV` → pause → channel digits), 2–3s button lock/debounce, `ResumedActivity` parser against real `dumpsys` captures from `.87`, volume-15 guard, and graceful unreachable-box handling.
   - **Property test:** arbitrary overlapping button taps (panic-mashing) never interleave partial key sequences or corrupt channel tuning.

---

## 3. Wall-Tablet Web UI (`web/`) — Headless Chromium at `1280×800`

Runs against exact `1280×800` logical viewport (matching the Lenovo `TB336FU`'s `1280×800 dp` landscape screen):

1. **Per-Quadrant Error Boundaries & Two-Phase `ackDataRender`:**
   - Corrupting one quadrant's payload renders the other 3 cleanly; unparseable top-level JSON never invokes `ackDataRender` and keeps the previous cached board visible.
2. **Clock-Skew Guard:**
   - Freezing `Date` before `BUILD_EPOCH` suppresses relative countdowns (*"Om 6 dager"*) and renders literal Norwegian dates (`28. desember`).
3. **Fixed-Anchor 2-State UX & Touch Hygiene:**
   - 2×2 Overview → 1-tap Focus sheet with `← Tilbake til oversikt` + fixed ≥80dp landmark rail → 90s idle auto-return (60s for TV).
   - 400ms double-tap debounce; bounding-box assertions verifying every interactive button is `≥64px` (`≥80px` for TV tiles and landmark rail) with zero overflow/scrollbars at `1280×800`.
4. **Zero-Panic Degraded States & `factory/`:**
   - Offline/stale data displays calm *"Sist oppdatert … · Venter på nett"* pill (zero red banners or blank screens); TV unreachable shows *"TV-boksen svarer ikke akkurat nå"*; night dim (`23:00–06:30`) activates cleanly; `factory/` renders clock + family numbers with zero network or storage calls.

---

## 4. Hardware, Usability & Days 4–6 Chaos Drills

Executed manually once plumbing is ready (see [six-day-plan.md](file:///Users/svein/dev/dadboard/docs/six-day-plan.md)):
- **Manual TV Smoke Check (only when TV is unused):** Verify dedicated ADB keypair auth (`192.168.10.87:5555`), overnight standby reachability, and full tablet → `tsugumi` → Altibox NRK1/NRK2/escape flow.
- **Day 3 Zero-Coaching Usability Check with Dad:** Bifocal mounting height & window glare check, dry-finger tap check, unassisted Oslo ticket check, TV escape, and `✓ Fint, har sett det`.
- **Days 4–6 Hands-Off Chaos Drills (strictly over cellular / outside LAN):**
  1. 15-minute apartment breaker pull (router + optional Anchor + tablet wall power) → <3 min hands-free recovery.
  2. Deliberate broken `TRIAL` bundle (JS throw + infinite loop) & poison JSON → auto-rollback, blacklist, Discord webhook alert.
  3. 15-minute `tsugumi` / Wi-Fi outage → cached board stays calm and auto-recovers.
  4. 10-hour overnight cold-TV wake + 23:00–06:30 dark-room check.
  5. Sister remote edit from Oslo + Day-6 voice-only phone dress rehearsal.
