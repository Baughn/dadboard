# Dadboard — System & Reliability Architecture

Built around the #1 operational constraint: **fixing a bricked tablet from Dublin costs a 12-hour trip.** Every layer separates blast radii so bad web UI deploys, server bugs, power outages, or DHCP changes recover automatically without physical access.

---

## 1. High-Level Topology

```text
                    Father's Apartment (192.168.10.0/24)
 ┌─────────────────────────────────────────────┐      ┌──────────────────────────┐
 │ Lenovo Idea Tab 11" (TB336FU, Android 16)   │      │ Altibox Modell A         │
 │                                             │      │ (dynamic IP via mDNS)    │
 │ ┌─────────────────────────────────────────┐ │      │ - ADB TCP :5555 (primary)│
 │ │ info.brage.dadboard.supervisor (FROZEN) │ │      │ - Remote v2 :6466 (bkup) │
 │ │ - Android Device Owner                  │ │      └────────────▲─────────────┘
 │ │ - SupervisorService (DeviceAdminService)│ │                   │
 │ │   + ApkSyncJobService (15m backup)      │ │                   │ Wi-Fi LAN
 │ │ - Silent OTA installer for :app ONLY    │ │                   │ (TRANSPORT_WIFI)
 │ └─────────────────────────────────────────┘ │                   │
 │ ┌───────────────────┐ ┌───────────────────┐ │                   │
 │ │ info.brage.dadboard (:app)              │ │                   │
 │ │ Main Process      │ │ :ops Process      │─┼───────────────────┘
 │ │ - WebView Host    │ │ (specialUse FGS)  │ │
 │ │ - A/B/Factory UI  │ │ - OkHttp HTTPS+WS │ │
 │ │ - Watchdog (core) │ │ - ECDSA Verifier  │ │
 │ │ - SpeechRecognizer│ │ - PixelCopy/Logs  │ │
 │ │ - 10s Corner Menu │ │ - NsdManager mDNS │ │
 │ └───────────────────┘ │ - TCP Forwarder   │ │
 │                       └────────┬──────────┘ │
 │ [Free VpnService]:             │            │
 │  Tailscale Android APK (OOB)   │            │
 └────────────────────────────────┼────────────┘
                                  │ Outbound HTTPS / Persistent WS
                    ┌─────────────▼──────────────────────────────┐
                    │ Cloudflare Tunnel -> Caddy on tsugumi      │
                    │ (dad.brage.info; Authelia for Family UI;   │
                    │  Bearer token for /api/tablet/*)           │
                    └─────────────────────┬──────────────────────┘
                                          │ 127.0.0.1:8787
                    ┌─────────────────────▼──────────────────────┐
                    │ Dadboard Rust Server (tsugumi, Dublin)     │
                    │ - Signed Web Bundle Publisher (ECDSA P-256)│
                    │ - Signed APK OTA Distributor (/apk/latest) │
                    │ - SQLite Board, Chat & Telemetry Store     │
                    │ - Read-Only Gmail IMAP Poller & Search     │
                    │ - Family Curation UI (family_ui.html)      │
                    │ - Loopback ADB Tunnel (:15555) + TV Ctrl   │
                    │ - Dead-Man Watchdog -> Discord Webhook     │
                    └─────────────────────┬──────────────────────┘
                                          │ localhost API + trigger spool
                    ┌─────────────────────▼──────────────────────┐
                    │ Fixer AI Agent (tsugumi, separate user)    │
                    │ - Triage `new-emails`, reply `tablet-chat` │
                    └────────────────────────────────────────────┘
```

**Core Principle — Independent Failure Domains:**
- The tablet caches its own A/B/`factory/` web bundles and `last_good_data.json` on local flash and maintains its own outbound connection to `tsugumi`. No local Raspberry Pi LAN anchor is deployed or required.
- The Device Owner **Supervisor** never updates itself and has zero external dependencies, so even a broken dashboard APK update can be repaired remotely by publishing a fixed `versionCode` for `info.brage.dadboard`.

---

## 2. Two-APK Android Architecture (`android/`)

### 2.1 Truly-Frozen Device Owner Supervisor (`android/supervisor`, ~390 LOC)
- **Package:** `info.brage.dadboard.supervisor` (zero external dependencies — pure Android framework + Kotlin stdlib; signed with an offline keystore kept off `tsugumi`).
- **Device Owner policies (`SupervisorAdminReceiver`):**
  - Whitelists `info.brage.dadboard`, `com.android.settings`, and itself for `LockTask`.
  - Postpones OS updates (`SystemUpdatePolicy.createPostponeInstallPolicy()`).
  - Locks timezone to `Europe/Oslo` with auto-time enabled, sets `STAY_ON_WHILE_PLUGGED_IN=3`, and pre-grants `RECORD_AUDIO` to `info.brage.dadboard`.
  - Supports Device Owner handover (`<support-transfer-ownership />` + `onTransferOwnershipComplete`).
- **Silent OTA Updater (`SupervisorService` + `ApkSyncJobService` + `ApkSync`):**
  - Runs primarily from `SupervisorService` (`DeviceAdminService`, kept bound by the OS from boot and across crashes, immune to Android's standby-bucket job throttling for headless apps), checking 30s after start and every 15 minutes (`900s`), with `ApkSyncJobService` (15m persisted `JobScheduler`) as a secondary trigger.
  - Polls `GET /api/tablet/apk/latest` with Bearer auth; if `version_code > installed`, downloads `GET /api/tablet/apk/{N}` and installs silently via `PackageInstaller` with `setAppPackageName("info.brage.dadboard")`. **It never updates itself.**
  - On install completion (`SupervisorInstallReceiver`) and package replacement (`MY_PACKAGE_REPLACED` in `BootReceiver`), `info.brage.dadboard` restarts cleanly.

### 2.2 OTA-Updatable Dashboard App (`android/app` + `android/core`)
- **`android/core` (~750 LOC pure Kotlin, zero Android deps):** Houses `WatchdogStateMachine`, `BundleVerifier`, `DataCache`, `CornerHoldController`, and `TargetResolver`, verified by fast JVM + randomized property/fuzz tests.
- **`android/app` (~1,280 LOC Kotlin, `SHELL_VERSION = 2`):**
  - **Main process (`MainActivity`):** Fullscreen landscape `LockTask` activity (`adjustResize`) hosting `Android System WebView` (v140 multi-process Chromium), watchdog wiring, `SpeechRecognizer` (`nb-NO` dictation), night dimming (`23:00–06:30`), `PixelCopy` capture, and the hidden 10s corner-hold recovery dialog.
  - **`:ops` process (`OpsService`, `android:process=":ops"`):** Separate Linux process and heap running as `foregroundServiceType="specialUse"` (Android 15+ blocks `dataSync` from `BOOT_COMPLETED` and caps it at 6h). Handles `OkHttp` HTTPS + persistent WebSocket (25s ping, automatic reconnect on clean/error close + periodic fallback sync), signed bundle download/verification, `ops_log` diagnostic reporting, `PixelCopy` upload, `NsdManager` mDNS Altibox discovery, and the `TRANSPORT_WIFI`-bound TCP forwarder.
  - **Secret-free Gradle builds:** Neither `:app` nor `:supervisor` reads secrets during Gradle compilation. Runtime configuration (`assets/config.json`) is injected post-build right before `zipalign` and `apksigner` (see `tools/build-apk.sh` and `dadboard-ship`).

### 2.3 Bundle Storage, Signing & Origin Isolation
- **Three slots on internal flash:**
  - `factory/` — Immutable fallback synced from `web/factory/` into APK assets. **Forbidden** from reading dynamic JSON, `localStorage`, IndexedDB, or network. Renders big Norwegian clock/date, calm *"Tavlen starter på nytt — alt er i orden"*, and family phone numbers.
  - `slot_a/` and `slot_b/` — Hot-swappable static HTML/CSS/JS bundles (zero external CDN dependencies).
- **Cryptographic verification (`BundleVerifier`):** Every manifest is signed with **`SHA256withECDSA` (NIST P-256)** (Android stdlib, zero external crypto deps) with per-file SHA-256 hashes, `min_shell_version <= SHELL_VERSION`, zip path-traversal checks, `fsync` per extracted file + post-write verification, and monotonic `manifest_seq`.
- **Per-version HTTP virtual origins:**
  - Served via `WebViewAssetLoader` with **`setHttpAllowed(true)`** on a unique virtual subdomain per version:
    - `http://v<N>.appassets.dadboard.internal/`
    - `http://factory.appassets.dadboard.internal/`
  - Service Workers hard-disabled; `android:usesCleartextTraffic="true"`. Prevents a bad bundle's storage from poisoning `known_good` or `factory/` across rollbacks and avoids mixed-content blocks.

### 2.4 Watchdog (`TRIAL` vs. `PROMOTED`) & JS Bridge
`@JavascriptInterface` surface (`window.Dadboard`):
- Lifecycle & data: `ready(version)`, `heartbeat()`, `ackDataRender(hash)`, `onUserTap()`, `setNightDim(dim)`
- Board interactions: `ackItem(kind, id)`, `tvTune(channel)`, `tvEscape()`
- Conversation & voice: `sendChat(text)`, `isVoiceAvailable()`, `startVoice()`, `stopVoice()`

Watchdog state machine rules (`WatchdogStateMachine`):
- **Staging & `TRIAL` State (new deploy):**
  - Promotion requires `ready()` within **15s**, zero fatal `window.onerror` / `unhandledrejection` / `onRenderProcessGone()` for **45s**, **≥3 consecutive heartbeats** (10s interval), and **120s** clean uptime.
  - **1-strike rollback:** Any fatal error, renderer crash, `ready()` timeout, or **>20s missed heartbeat** during `TRIAL` immediately reverts to `known_good` (or `factory/`) and **permanently blacklists `bad_version`** (and notifies `tsugumi` → Discord alert).
  - **Interrupted-trial retry:** `highest_seen_seq` is **not** incremented on `startTrial()` — only on promotion or failure. If power/reboot interrupts a 2-minute trial, `pending_trial` retries up to **3 times** (`MAX_INTERRUPTED_TRIAL_ATTEMPTS = 3`) before blacklisting.
- **`PROMOTED` (`known_good`) State:**
  - **NEVER permanently blacklist `known_good`.** Transient `onRenderProcessGone()` OOMs silently recreate the WebView. Only **5 crashes in 2 minutes** triggers a **10-minute `factory/` cooldown**, after which `known_good` is automatically retried.
- **Two-phase JSON data cache (`DataCache`):**
  - `:ops` delivers fresh board JSON to JS, but **only commits `last_good_data.json` on disk after JS validates & renders cleanly and calls `Dadboard.ackDataRender(hash)`**.
  - Each of the 4 UI quadrants + chat runs inside its own UI Error Boundary.
- **Clock-skew guard:** If `Date.now() < BUILD_EPOCH`, relative countdowns (*"Om 6 dager"*) are suppressed in favor of literal Norwegian calendar dates (`28. desember`).

### 2.5 Escape Hatches & Visual Verification
- **Hidden 10s continuous top-right corner hold** (`CornerHoldController`, 20s auto-dismiss):
  - **Tier 1 (Dad, phone-guided):** *"Start tavlen på nytt"* (reloads `known_good` / `factory/`) and *"Lukk"*.
  - **Tier 2 (4-digit PIN, Svein/Sister on speakerphone):** *"Endre Wi-Fi"* — opens Android's Wi-Fi picker so a router/SSID swap never bricks the locked-down tablet.
- **On-demand `PixelCopy` JPEG screenshot:** Triggered by `:ops` over WebSocket for deploy verification and live phone coaching. **Automatically paused** (`paused_for_privacy: true`) whenever the Tier-2 PIN or Wi-Fi picker is active.

---

## 3. Networking, Tunnel & Out-of-Band Recovery

- **Pure-Kotlin `OkHttp` HTTPS + Persistent WebSocket in `:ops` (zero `VpnService`, zero Go/NDK):**
  - Native Android DNS re-resolution on every reconnect; immune to Dublin dynamic IPv4 and CG-NAT via **Cloudflare Tunnel** (`cloudflared` on `tsugumi`) + device bearer token.
  - Leaves Android's single `VpnService` slot **free** for the official **Tailscale Android APK** (`Always-on VPN`, `Block without VPN = OFF`, key expiry disabled) as an orthogonal OOB path.
- **Tablet-Only Altibox TV Tunnel (Zero Static IP Required):**
  - `:ops` discovers the Altibox box dynamically via `AltiboxDiscovery` (`NsdManager` mDNS matching `_googlecast._tcp.` Cast UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d` or `_androidtvremote2._tcp.` `"TV i stuen"`, seeded with `192.168.10.87`) via `TargetResolver`.
  - `LanTcpForwarder` explicitly binds LAN sockets to `TRANSPORT_WIFI` (`wifiNetwork.socketFactory`) and multiplexes raw TCP streams over the `:ops` WebSocket to `tsugumi`'s `TunnelHub` loopback listener (`127.0.0.1:15555`).
  - `tsugumi` runs standard `adb` against `127.0.0.1:15555` using the backed-up Dadboard RSA key — keeping **0 LOC of TV/ADB protocol logic** on Android.

---

## 4. Rust Server (`server/` on `tsugumi`)

Packaged via `server/default.nix` (`pkgs.mkCranePackage`) and configured in `Baughn/machine-config` (`machines/tsugumi/dadboard.nix`), behind Caddy (`dad.brage.info`) + Cloudflare Tunnel + Authelia (`import password` for family routes).

### Key Modules
- **`http.rs` & `family_ui.html`:** `axum` router serving:
  - **Tablet endpoints (`/api/tablet/*`, Bearer auth):** `/ws` (persistent WS), `/board`, `/manifest`, `/bundles/{seq}`, `/apk/latest`, `/apk/{version_code}`, `/ack/{kind}/{id}`, `/chat`, `/tv/tune/{channel}`, `/tv/escape`, `/tv/mute`, `/tv/status`.
  - **Family & Fixer endpoints (`/`, `/api/family/*`, Authelia externally, localhost-open on `127.0.0.1:8787`):** `/overview`, `/situations`, `/events`, `/messages` (`approve`, `summary`, `DELETE`), `/chat` (`GET`, `reply`, `DELETE`), `/allowed-senders`, `/imap/poll`, `/imap/search` (blocked externally with HTTP 403 at Caddy), `/screenshot`, `/tablet/command`, `/tv/{tune,escape,status,reset,reboot}`, `/diagnostics`.
  - `family_ui.html` includes `X-Content-Type-Options: nosniff` and safe DOM/state lookups (no unescaped inline `JSON.stringify` handlers).
- **`db.rs` (SQLite WAL):** Stores `situations`, `events`, `messages` (ordered by `COALESCE(approved_at, received_at) DESC`), `dismissed_emails` (tombstones preventing IMAP re-ingest), `chat_messages`, `tv_voice_mute`, `allowed_senders`, `tv_channels`, `tablet_telemetry`, and `bundles`.
- **`bundle.rs` & CLI (`main.rs`):** Subcommands `serve`, `gen-key`, `pack-bundle`, and `sync-bundle` (automatically packs & signs `v<N+1>` only when `web/app/`'s deterministic zip SHA-256 changes).
- **`imap.rs`:** Read-only Gmail poller (`EXAMINE` every 3 min, never marks read/modifies mailbox) + localhost read-only search (`POST /api/family/imap/search`). Performs RFC 2047 header decoding, multipart MIME/QP/base64/HTML stripping, two-phase header/body fetching, and strict allowlist auto-approval (pre-RFC-2047 RFC 5322 `From:` parsing + topmost `Authentication-Results` check requiring `dmarc=pass` or aligned `dkim=pass`). Writes a `new-emails` trigger file (without email body text) to `DADBOARD_AGENT_TRIGGER_DIR` when unapproved mail arrives.
- **`tv.rs`:** Serialized Altibox ADB controller with 2.5s panic-mash cooldown, 10s command timeout, auto-disconnect/reconnect on stale loopback tunnel, `KEYCODE_TV` stateless escape, `STREAM_MUSIC = 6/15` guard, and volume-only voice auto-mute (`--stream 3 --get`/`--set 0` with SQLite `tv_voice_mute` crash/restart/WS-reconnect recovery and 45s safety auto-unmute).
- **`alerts.rs` & `diag.rs`:** Dead-man Discord webhook alerts (>5 min missed heartbeat, >2 min during 10-min post-deploy window, `TRIAL` bundle blacklist, >2h IMAP failure, with deduplication & recovery notifications) and an in-memory diagnostic ring buffer (`ops_log`, WS, tunnel, TV, IMAP events) exposed at `GET /api/family/diagnostics`.
- **Agent Triggers (`DADBOARD_AGENT_TRIGGER_DIR`):** Writes lightweight JSON trigger files (`new-emails`, `tablet-chat` — never containing raw untrusted email/chat text) that wake the **Fixer** agent running under its own isolated `fixer` Linux user.
