# AGENTS.md — Dadboard

## What This Project Is

**Dadboard** is a permanently wall-mounted Android tablet dashboard and family coordination system for Svein's 84-year-old father, who lives alone in Norway. Svein lives in Dublin (a 12-hour trip away) and his sister lives in Oslo.

Core goals:
1. **Surface ongoing situations & commitments** so he knows *whether something is already taken care of* (e.g., *"Oslo-tur 28. des — ✓ Flybillett er bestilt"*) and never loses track of upcoming events or important emails.
2. **Peace of mind & remote curation** for Svein and his sister via a web UI on Svein's Dublin server (`tsugumi`, behind Caddy + Authelia), assisted by the private **Fixer** AI agent for read-only email triage and tablet chat.
3. **Predictable 90s-style TV control** over his **Altibox Modell A** Android TV box, eliminating Altibox's messy stateful menus.
4. **Fool-proof remote update & self-recovery:** A coding error, bad deploy, power outage, or network drop must **never** brick or strand the wall tablet.

## Current Project Status (2026-12-28)

- **Live in production:** Rust server (`dadboard-server`), signed web bundles (`v7`), frozen Device Owner supervisor (`info.brage.dadboard.supervisor`), OTA-updatable Android dashboard (`info.brage.dadboard`, `versionCode 6` / `1.1.3`), read-only Gmail IMAP poller + Fixer triage queue, and single-stream tablet chat (`💬 Spør hjelperen`) are all built and live on `tsugumi` (`dad.brage.info`) and the wall-mounted Lenovo `TB336FU` tablet.
- **Remote OTA verified end-to-end:** Both signed web-bundle OTA (`v1`–`v7` via `WatchdogStateMachine`) and silent Device Owner APK OTA (`versionCode 4`+ via `SupervisorService`) have been verified live on the tablet.
- **Active follow-ups:** Voice input (Android `SpeechRecognizer` cut off prematurely in initial field test; evaluating Gemini Live / push-to-talk audio), monitoring Altibox LAN tunnel reliability (`target_unreachable:altibox:5555` seen intermittently), and small `tv.rs` / `WatchdogStateMachine` polish items.

## Repository Layout

```text
dadboard/
├── AGENTS.md                        # This file — project overview, invariants, tooling
├── flake.nix / flake.lock           # Nix devShells (`default` w/ Android SDK, `lite` without)
├── push.sh                          # Local helper to push `main` via jj
├── docs/
│   ├── architecture.md              # System topology, Supervisor + App split, watchdog, Rust server
│   ├── ux-design.md                 # Elder UX, Fixed-Anchor 2-State Board, chat, TV UX, degraded states
│   ├── environment-and-research.md  # Verified LAN, Altibox TV, Lenovo TB336FU & tsugumi facts
│   ├── tsugumi-deploy.md            # Server env vars, Caddy/Cloudflare routing, bundle & APK OTA
│   ├── testing-strategy.md          # Automated Rust/Node/Kotlin test suites & real-device drills
│   └── six-day-plan.md              # Original build/freeze/soak plan & post-ship status
├── android/
│   ├── supervisor/                  # Frozen Device Owner APK (`info.brage.dadboard.supervisor`, ~390 LOC, 0 external deps)
│   ├── app/                         # OTA-updatable dashboard APK (`info.brage.dadboard`, ~1,280 LOC, `SHELL_VERSION = 2`)
│   └── core/                        # Pure-Kotlin state machines + JVM property/cross-lang tests (~750 LOC)
├── server/                          # Rust backend (`axum`/`tokio`/SQLite, packaged via `mkCranePackage`)
│   ├── default.nix                  # Nix crane package definition (used by `Baughn/machine-config`)
│   ├── src/                         # `http.rs`, `db.rs`, `bundle.rs`, `tunnel.rs`, `tv.rs`, `imap.rs`, `alerts.rs`, `diag.rs`, `family_ui.html`
│   └── tests/cross_lang_vector.rs   # Generates/verifies Rust -> Kotlin signed bundle fixture
├── web/
│   ├── app/                         # Hot-swappable signed wall-tablet UI (`index.html`, `style.css`, `board.js`, `app.js`)
│   ├── factory/                     # Immutable safe-mode fallback baked into `:app` APK assets
│   └── test/board.test.mjs          # Node.js unit, property, DOM error-boundary & invariant tests
├── shared/test-vectors/signed-bundle/ # Cross-language ECDSA P-256 test vector shared by Rust & Kotlin
└── tools/
    ├── test-all.sh                  # Runs Rust, Node web UI, and Android `:core` JVM test suites
    ├── build-apk.sh                 # Secret-free Gradle release build + post-build `assets/config.json` injection & signing
    └── altibox_probe.py             # Secondary Android TV Remote v2 (`6466`/`6467`) probe helper
```

Related external repository:
- **`Baughn/machine-config`** (`machines/tsugumi/dadboard.nix`, `machines/tsugumi/caddy.nix`): owns the NixOS service, `agenix` secrets, Caddy/Authelia routing, `cloudflared` tunnel, and `dadboard-ship` deployment pipeline for `tsugumi`. `Baughn/dadboard` no longer exports a NixOS module.

## Non-Negotiable Architectural Invariants

Do **not** violate these without explicit discussion with the user:

1. **Two-APK split: truly-frozen Device Owner Supervisor + OTA-updatable Dashboard App:**
   - **`android/supervisor` (`info.brage.dadboard.supervisor`, ~390 LOC, zero external dependencies):** Holds Android Device Owner (`SupervisorAdminReceiver`), enforces kiosk/timezone/update/permission policies (`LockTask` whitelist, `RECORD_AUDIO` auto-grant, postponed OS updates, `Europe/Oslo`), and silently polls `GET /api/tablet/apk/latest` every 15 min via `SupervisorService` (`DeviceAdminService`, with `ApkSyncJobService` backup) to install newer signed `info.brage.dadboard` APKs. **Hard-pinned to `info.brage.dadboard` — it never updates itself** (updating it requires a USB cable; its signing key stays offline).
   - **`android/app` (`info.brage.dadboard`, `SHELL_VERSION = 2`):** Hosts the `WebView`, watchdog, corner-hold modal, and `android:process=":ops"` (`OpsService`, `foregroundServiceType="specialUse"` so Android 15+ permits boot start and never enforces the 6h `dataSync` cap). Can be updated remotely by bumping `versionCode` in `android/app/build.gradle.kts`, with zero automatic rollback — change it rarely.
   - **Secret-free Gradle builds:** Runtime secrets (`server_base_url`, `tablet_token`, `bundle_pubkey_spki_b64`, `tier2_pin`) live in `assets/config.json`, injected *after* Gradle builds the unsigned APK and *before* `zipalign` + `apksigner`.
   - Still **zero** Go/`gomobile`/NDK `.so` libraries (Android 16 16KB ELF alignment + SELinux `AF_NETLINK` traps) and **zero** TV protobuf parsing in Kotlin.
2. **Isolate bundle storage & avoid mixed-content traps:**
   - Serve A/B/`factory/` slots via `WebViewAssetLoader` on **per-version HTTP virtual origins** (`http://v<N>.appassets.dadboard.internal`, `http://factory.appassets.dadboard.internal`, `setHttpAllowed(true)`, Service Workers disabled). Never share one origin across slots, and forbid `factory/` from reading dynamic JSON, storage, or network.
   - Sign bundles with **`SHA256withECDSA` (P-256)** + per-file SHA-256 + `fsync` + atomic rename + monotonic `manifest_seq` + `min_shell_version`.
3. **Separate `TRIAL` vs. `PROMOTED` (`known_good`) watchdog states (`WatchdogStateMachine`):**
   - Newly downloaded `TRIAL` bundle: 1 fatal JS error, renderer crash, `ready()` >15s, or >20s missed heartbeat → instant rollback + permanent blacklist. Promotion requires `ready()` ≤15s, ≥45s error-free, ≥3 consecutive heartbeats, and ≥120s clean uptime.
   - **Interrupted-trial resilience:** `highest_seen_seq` does **not** advance on `startTrial()` — only on promotion or failure. Reboots/power cuts during the 2-minute trial retry up to `MAX_INTERRUPTED_TRIAL_ATTEMPTS = 3` before blacklisting.
   - `PROMOTED` (`known_good`): **never permanently blacklist** on transient `onRenderProcessGone()` OOMs (recreate WebView silently; cool down in `factory/` for 10 min on 5 crashes in 2 min, then retry).
   - Commit `last_good_data.json` only **after** JS renders cleanly (`Dadboard.ackDataRender(hash)`), with independent UI Error Boundaries per grid zone.
4. **Transport: pure-Kotlin `OkHttp` HTTPS + Persistent WebSocket inside `:ops` (zero `VpnService`):**
   - Leaves Android's single OS `VpnService` slot **free** for official **Tailscale Android APK** (`Always-on VPN`, `Block without VPN = OFF`, key-expiry disabled) as an independent out-of-band recovery path.
5. **Altibox TV control uses ADB (`5555`) over `:ops` WS-to-TCP tunnel, with ZERO static-IP assumption:**
   - Altibox *Mine Sider* is inaccessible, so DHCP IPs may change after router reboots. `:ops` resolves the Altibox box dynamically via `NsdManager` mDNS (`_googlecast._tcp.` UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d` / `_androidtvremote2._tcp.` `"TV i stuen"`, `192.168.10.87` initial seed), binds sockets to `TRANSPORT_WIFI`, and pipes TCP bytes over WebSocket to `tsugumi`'s loopback ADB bridge (`127.0.0.1:15555`).
   - `adb shell input keyevent KEYCODE_TV` is the empirically proven stateless escape from any app/menu back to Live TV (`no.altibox.stb`); `androidtvremote2` swallows `KEYCODE_TV`.
   - Keep Altibox `STREAM_MUSIC` default volume at **`6/15`** (controls connected Bluetooth headphones, while the physical TV remote controls TV speakers).
   - Voice dictation mute (`POST /api/tablet/tv/mute`) uses `cmd media_session volume --stream 3 --get` / `--set 0` and restores the exact saved volume (persisted in SQLite `tv_voice_mute` with startup, WS-reconnect, and 45s safety auto-unmute recovery; skips standby/already-0; never uses `KEYCODE_VOLUME_MUTE`).
6. **Elder UX & Safety (`1280×800 dp` landscape):**
   - Fixed-Anchor 2-State Board (warm paper `#FAF8F4` / `#1A1A1A`, fixed 2×2 grid + `💬 Spør hjelperen` chat focus view, ≥64–80dp targets, 400ms double-tap debounce, idle return 90s Overview / 60s TV / 5 min Chat, 23:00–06:30 night dim to ~2%, zero front-camera motion wake) — **no** 3-size hyperbolic reflow.
   - **Never** display an unfiltered email inbox on his wall (phishing & prompt-injection risk). Gmail is polled read-only (`EXAMINE`); auto-approval requires strict pre-RFC-2047 RFC 5322 `From:` parsing + topmost `Authentication-Results` verification (`dmarc=pass` or aligned `dkim=pass`) against `allowed_senders`; everything else goes through the Fixer / Family curation queue with `dismissed_emails` tombstones.
   - **Never** cycle a smart plug on the tablet charger; rely on Lenovo's verified hardware charge cap (`longtime_charging_protect_enable=1`, 40–60%).
   - Preserve the hidden 10s continuous top-right corner hold → 20s auto-dismiss modal (Tier 1: *"Start tavlen på nytt"*, Tier 2 4-digit PIN: *"Endre Wi-Fi"*) and keep `PixelCopy` screenshots paused while the PIN/Wi-Fi screen is open.

## Local Tooling & Testing Quick Reference

- **Run all automated test suites** (Rust `cargo test` + `proptest` + cross-lang vector, Node web UI tests, and Android `:core` JVM + 3,000-sequence fuzz tests):
  ```sh
  ./tools/test-all.sh
  ```
- **Run individual suites** (e.g., on `tsugumi` or inside `nix develop .#lite`):
  ```sh
  cargo test --locked --manifest-path server/Cargo.toml
  node --test web/test/board.test.mjs
  gradle -p android :core:test --no-daemon
  ```
- **Build & sign APKs locally** (requires `nix develop` with Android SDK and `.local/keys/`):
  ```sh
  ./tools/build-apk.sh app https://dad.brage.info
  ./tools/build-apk.sh supervisor https://dad.brage.info
  ```
- **Deploying changes:**
  - Web UI (`web/app/`) and server/Android commits are reviewed and pushed via `dadboard-ship` (automated approval flow). Changes in `web/app/` are automatically packed, signed (`sync-bundle`), and pushed to the tablet.
  - Changes in `server/` go live only after bumping the `dadboard` flake input in `Baughn/machine-config` and rebuilding `tsugumi`.
  - Changes in `android/app/` or `web/factory/` are compiled before approval and published for supervisor OTA only when `versionCode` in `android/app/build.gradle.kts` is incremented and separately approved.
- **Secondary Altibox probe (`6466`/`6467`):**
  ```sh
  nix shell nixpkgs#uv --command uv run --with androidtvremote2 python tools/altibox_probe.py status
  ```

## Revision Control

Use `jj commit` autonomously after any meaningful change unit (always pass `--no-pager` when invoking `jj` non-interactively).
