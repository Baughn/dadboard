# Dadboard — Testing & Verification Strategy

**Core Principle:** The highest-stakes failure mode is stranding the wall-mounted tablet (a 12-hour trip from Dublin to fix). Automated rigor—including **stateful property/fuzz tests** and a **cross-language Rust→Kotlin cryptographic vector**—concentrates on the watchdog/bundle/cache state machines, server security & protocol invariants, and wall-tablet UI invariants, while **never touching the live Altibox TV** during automated test runs.

Run all three automated suites together with:
```sh
./tools/test-all.sh
```

---

## 1. Android `:core` JVM Unit, Cross-Language & Fuzz Tests (`gradle -p android :core:test`)

Pure Kotlin state machines (`android/core/`, zero Android framework dependencies) run in seconds on the JVM:

1. **Cross-Language Rust → Kotlin Bundle Verifier (`BundleVerifierCrossLangTest`):**
   - Validates the real signed bundle fixture exported by `server/tests/cross_lang_vector.rs` (`shared/test-vectors/signed-bundle/`: `manifest.json`, `bundle.zip`, `manifest.sig.b64`, `public_key_spki.b64`).
   - Guarantees zero DER vs. IEEE-P1363 ECDSA mismatch, zero canonicalization drift, and safe zip extraction.
   - Asserts rejection of tampered bytes, bad signatures, missing/unlisted files, `manifest_seq <= current_seq` replay/downgrade, `min_shell_version > SHELL_VERSION`, and zip path traversal (`../`).
2. **Watchdog & Two-Phase Cache Property/Fuzz Tests (`WatchdogAndCachePropertyTest`):**
   - Unit tests for exact `TRIAL` promotion gates (`ready()` ≤15s, ≥45s error-free, ≥3 heartbeats, ≥120s clean uptime), 1-strike `TRIAL` rollback + blacklisting, never-blacklisted `PROMOTED` (`known_good`), corrupt `state.json` → clean `factory/` boot, **interrupted-trial reboot retry (up to 3 attempts before blacklisting)**, and two-phase `DataCache` commit on matching `ackDataRender(hash)`.
   - **2,000-sequence randomized fuzz test** (`propertyFuzz2000RandomEventSequencesPreserveAllSafetyInvariants`) asserting all invariants after every step.
3. **10-Second Corner-Hold & Privacy Modal Property Tests (`CornerHoldPropertyTest`):**
   - Verifies continuous 10s hold requirement (early release cancels) and 20s idle auto-dismiss.
   - **1,000-sequence randomized fuzz test** asserting `pixelCopyPaused` is always `true` during Tier-2 PIN entry and Wi-Fi settings, and returns to `false` on dismiss.
4. **Dynamic Altibox Target Resolution (`TargetResolverTest`):**
   - Verifies automatic recovery when Altibox's DHCP IP changes via mDNS re-discovery, and graceful `null` handling when unreachable.

---

## 2. Rust Server (`cargo test --manifest-path server/Cargo.toml`)

37 automated tests (36 unit/async/`proptest` tests + 1 cross-language vector test) covering:

1. **Bundle Signer & Publisher (`bundle.rs`, `tests/cross_lang_vector.rs`):**
   - Deterministic zip generation, per-file SHA-256, P-256 ECDSA sign/verify round-trip, SPKI/PKCS8 PEM round-trip, replay/downgrade/shell-version/path-traversal/extra-file rejections, and `proptest` fuzzing arbitrary file trees & mutations.
2. **SQLite Board State & Domain Rules (`db.rs`):**
   - Situation auto-expiry, unapproved email filtering, `approved_at DESC` ordering + legacy DB migration, strict lookalike-domain rejection, `dismissed_emails` deduplication, and `proptest` fuzzing arbitrary state transitions.
3. **HTTP / Tablet / Family / APK / Chat API (`http.rs`):**
   - Bearer auth enforcement on `/api/tablet/*` (including `/apk/latest` and `/apk/{N}`), situation create/ack round-trip, signed bundle download, single-stream tablet chat round-trip + `tablet-chat` trigger generation, IMAP search validation, and XSS check confirming `family_ui.html` has no unescaped `JSON.stringify` in inline handlers.
4. **IMAP MIME Decoding & Anti-Spoofing Auth (`imap.rs`):**
   - Norwegian RFC 2047 Q/B header decoding, strict pre-RFC-2047 RFC 5322 `From:` parsing (blocks crafted/duplicate headers), topmost `Authentication-Results` DMARC/DKIM verification (blocks forged headers), multipart base64/QP/HTML stripping, tracking-link stub fallback, Gmail `[Gmail]/All Mail` search parsing, and arbitrary FETCH section ordering.
5. **Dead-Man Alerting (`alerts.rs`):**
   - 5-min normal vs. 2-min post-deploy silence thresholds, deduplication, recovery notifications, and `proptest` verifying alerts never spam and cleanly alternate offline/recovered.
6. **Altibox TV Controller & Loopback Tunnel (`tv.rs`, `tunnel.rs`):**
   - Mock ADB transport (zero live TV calls): `ResumedActivity` parsing against real `.87` captures, stateless `KEYCODE_TV` escape + `STREAM_MUSIC = 6/15` guard, panic-mash serialization & 2.5s debounce, unreachable-box handling, **voice auto-mute save/restore + SQLite restart recovery**, and bidirectional WS-to-TCP tunnel framing/teardown.

---

## 3. Wall-Tablet Web UI (`node --test web/test/board.test.mjs`)

Fast, zero-browser Node.js test suite (9 tests) covering `web/app/` and `web/factory/`:

1. **Clock-skew guard:** RTC `< BUILD_EPOCH` switches relative countdowns to literal Norwegian calendar dates.
2. **Night dim schedule:** Strictly activates between `23:00` and `06:30`.
3. **Two-phase JSON protection:** `validateBoardSnapshot` rejects malformed/partial payloads; simulated DOM test verifies per-quadrant error boundaries isolate failures and prevent `ackDataRender` on bad top-level JSON.
4. **TV status & chat calm Norwegian copy:** Maps every TV state and chat waiting transition (>2 min + clock skew) to calm Norwegian text.
5. **`factory/index.html` zero-storage / zero-network invariant:** Static verification that `factory/` performs no `fetch`, `localStorage`, `sessionStorage`, `indexedDB`, or external requests.
6. **Zero external CDN & elder touch-target CSS invariants:** Verifies zero external URLs and `≥64px` / `≥80px` target rules in `web/app/style.css`.
7. **Property test:** `formatEventWhen` never throws or emits `NaN`/`undefined` for arbitrary timestamps.

---

## 4. Android Emulator & Real-Device Verification

Because the frozen Supervisor (`info.brage.dadboard.supervisor`) and Android 16 platform policies cannot be verified on the JVM alone:

- **Android 16 Emulator Suite (verified before production handover):**
  - Full Device Owner handover from `:app` → `:supervisor`, silent OTA install of a newer `:app`, intentional broken/crashing `:app` update + remote repair via a higher `versionCode`, and reboot recovery.
  - Caught and fixed two real Android 15/16 faults before deployment: `OpsService` `dataSync` FGS rejection at boot (`→ specialUse`) and headless `JobScheduler` holdback after DO handover (`→ SupervisorService` `DeviceAdminService`).
- **Real-Device Lenovo `TB336FU` & Chaos Drills (see [six-day-plan.md](six-day-plan.md)):**
  - Verified live: per-version HTTP virtual origin isolation, `:ops` separate-process survival, `PixelCopy` privacy pause on Tier-2 PIN, Device Owner reboot into `LockTask`, live silent APK OTA (`versionCode 4`), live `v7` bundle promotion, live Altibox `KEYCODE_TV` escape + `STREAM_MUSIC` mute/restore, and end-to-end tablet chat with Fixer.
  - Ongoing/manual checks: 15-minute breaker pull, broken `TRIAL` rollback drill, 15-minute WAN outage recovery, and overnight dark-room + cold-TV check.
