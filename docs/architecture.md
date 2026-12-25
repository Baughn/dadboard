# Dadboard — System & Reliability Architecture

This design is the 4-worker consensus (Helium + Neon + 2× Carbon) built around the #1 v1 constraint: **fixing a bricked tablet from Dublin costs a 12-hour trip.**

---

## 1. High-Level Topology

```text
                    Father's Apartment (192.168.10.0/24)
 ┌───────────────────────────────────────────┐      ┌──────────────────────────┐
 │ Lenovo Idea Tab 11" (Android 16, DO)      │      │ Altibox Modell A (.87)   │
 │ ┌───────────────────┐ ┌─────────────────┐ │      │ - ADB TCP :5555 (primary)│
 │ │ Main Process      │ │ :ops Process    │ │      │ - Remote v2 :6466 (bkup) │
 │ │ - WebView Host    │ │ - OkHttp HTTPS  │ │      │ - Shelly Plug S (opt.)   │
 │ │ - A/B/Factory UI  │ │   + Persistent  │ │      └────────────▲─────────────┘
 │ │ - Watchdog        │ │   WebSocket     │ │                   │
 │ │ - 10s Corner Menu │ │ - ECDSA Verifier│ │      ┌────────────┴─────────────┐
 │ └───────────────────┘ │ - PixelCopy     │ │      │ Optional Wired LAN Anchor│
 │                       │ - TCP Pipe*     │─┼──────▶ (Pi + OverlayFS on .1)   │
 │ [Free VpnService]:    └────────┬────────┘ │ LAN  │ - WG + Tailscale OOB SSH │
 │  Tailscale APK (OOB)           │          │      │ - Local ADB TV Daemon    │
 └────────────────────────────────┼──────────┘      └────────────┬─────────────┘
                                  │ Outbound HTTPS / WS          │
                    ┌─────────────▼──────────────────────────────▼─────────┐
                    │ Cloudflare Tunnel -> Caddy (*.brage.info) on tsugumi │
                    └─────────────────────────┬────────────────────────────┘
                                              │
                    ┌─────────────────────────▼────────────────────────────┐
                    │ Dadboard Rust Server (tsugumi, Dublin)               │
                    │ - Signed UI Bundle Publisher (SHA256withECDSA P-256) │
                    │ - Board State API (SQLite: Situations, Notes, Mail)  │
                    │ - Svein & Sister Web Curation UI (Authelia)          │
                    │ - ADB TV Controller (via Anchor or tablet TCP pipe*) │
                    │ - Dead-Man Watchdog -> Discord Webhook               │
                    └──────────────────────────────────────────────────────┘

 * Tablet-only fallback: if local shops lack a Pi, :ops multiplexes a ~40-LOC
   dumb TCP forwarder bound to TRANSPORT_WIFI so tsugumi speaks ADB directly
   to 192.168.10.87:5555 with zero TV protocol code on Android.
```

**Core Principle — Independent Failure Domains:**
Even if a wired LAN Anchor is added, the tablet must **never** depend on the Anchor to render its UI. The tablet caches its own A/B/Factory web bundles and last-known-good JSON on local flash and maintains its own outbound connection to `tsugumi`.

---

## 2. Frozen Native Android Shell (`android/`, ~250–280 LOC Kotlin)

Rather than building a custom JS/WASM VM (which bloats the frozen layer into the largest bug surface), **`Android System WebView` (v140 multi-process Chromium)** serves as the sandboxed VM. The native APK is a single release-signed **Android Device Owner** app (`testOnly=false`; `.jks` signing key backed up to Dublin), frozen by End of Day 3.

### Process Split (1 XML Attribute, Not 2 APKs)
- **Main process:** Single fullscreen `LockTask` `Activity` hosting `WebView`, heartbeat watchdog, and the hidden 10s corner-hold recovery dialog.
- **`:ops` process (`android:process=":ops"`):** Separate Linux process and heap running the `OkHttp` HTTPS + persistent WebSocket client, bundle downloader/verifier, telemetry reporter, `PixelCopy`/screenshot trigger, and optional 40-LOC LAN TCP forwarder.
  - Even if a bad WebView bundle triggers a GPU hang, OOM, or main-process ANR, `:ops` remains alive to receive `rollback_to` or `force_factory`.

### Bundle Storage, Signing & Origin Isolation
- **Three slots on internal flash:**
  - `factory/` — Immutable fallback baked into APK assets. **Forbidden** from reading dynamic JSON, `localStorage`, or IndexedDB. Shows big Norwegian clock/date, calm *"Tavlen starter på nytt — alt er i orden"*, and family phone numbers.
  - `slot_a/` and `slot_b/` — Hot-swappable static HTML/CSS/JS bundles (zero external CDN dependencies).
- **Cryptographic verification:** Every manifest and bundle is signed with **`SHA256withECDSA` (NIST P-256)** (zero external crypto dependencies in Android stdlib) with per-file SHA-256 hashes, `min_shell_version`, and a **monotonic `manifest_seq`** (prevents replay/downgrade).
- **Crash-safe writes:** `fsync` every extracted file, verify post-write SHA-256, `fsync` parent directory, then atomically `rename()` `state.json`. Corrupt `state.json` falls back cleanly to `factory/`.
- **Per-version HTTP virtual origins (critical catch):**
  - Serve each bundle via `WebViewAssetLoader` with **`setHttpAllowed(true)`** on a unique virtual subdomain per version:
    - `http://v14.appassets.dadboard.internal/`
    - `http://factory.appassets.dadboard.internal/`
  - Hard-disable Service Workers; enable `android:usesCleartextTraffic="true"` and `MIXED_CONTENT_ALWAYS_ALLOW`.
  - **Why:** (1) Prevents a bad release's corrupt `localStorage`/IndexedDB/ServiceWorker from persisting across rollback and crash-looping `known_good` or `factory/`; (2) avoids WebView blocking `https://` → `http://` LAN/Anchor fetches (Mixed Content / Private Network Access).

### Watchdog: `TRIAL` vs. `PROMOTED` (`known_good`)
Minimal `@JavascriptInterface` surface: `Dadboard.ready(version)`, `Dadboard.heartbeat()`, `Dadboard.ackDataRender(hash)`.

- **Staging & `TRIAL` State (new deploy):**
  - Promotion requires: `ready()` within **15s**, zero fatal `window.onerror` / `unhandledrejection` / `onRenderProcessGone()` for **45s**, and **3 consecutive heartbeats** (10s interval) + **120s** clean uptime.
  - **1-strike rollback:** Any fatal error, renderer crash, or **20s missed heartbeat** during `TRIAL` immediately reverts to `known_good` and **blacklists `bad_version`** so `:ops` never re-downloads it. Server auto-alerts Svein via a direct Discord webhook.
- **`PROMOTED` (`known_good`) State:**
  - **NEVER permanently blacklist `known_good`.** Long-running Chromium WebViews occasionally trigger transient `onRenderProcessGone()` OOM kills.
  - On transient crash: silently recreate WebView. Only on **5 crashes in 2 minutes**, cool down in `factory/` for **10 minutes**, then automatically retry `known_good`.
- **Two-phase JSON data cache:**
  - `:ops` delivers fresh board JSON to JS, but **only overwrites `last_good_data.json` on disk after JS renders cleanly and calls `Dadboard.ackDataRender(hash)`**.
  - Each of the 4 UI quadrants runs inside its own UI Error Boundary so malformed email/schedule data cannot crash Ongoing Situations or TV.
- **Clock-skew guard:** If `Date.now() < BUILD_EPOCH` (e.g., dead-battery RTC reset), suppress relative countdowns (*"Om 6 dager"*) and show literal Norwegian calendar dates (`28. desember`) until Android NTP syncs.

### Escape Hatches & Visual Verification
- **Hidden 10s continuous top-right corner hold** (continuous press avoids cloth-wiping/tremor triggers; modal **auto-dismisses after 20s**):
  - **Tier 1 (Dad, phone-guided):** *"Start tavlen på nytt"* (reloads `known_good` / `factory/`) and *"Lukk"*.
  - **Tier 2 (4-digit PIN, Svein/Sister on speakerphone):** *"Endre Wi-Fi"* — opens Android's Wi-Fi picker so an Altibox router/SSID swap months later never bricks the locked-down tablet.
- **On-demand `PixelCopy` JPEG screenshot:** Triggered by `:ops` over WebSocket for deploy verification and live phone coaching. **Automatically paused** whenever the Tier-2 Wi-Fi PIN/picker screen is active.

### Android Device Owner Provisioning Checklist (Lenovo `TB336FU`)
1. Remove Google account (`sveina@gmail.com`) — **no factory reset needed** (preserves WebView 140).
2. Set Screen Lock to **`None`** (ensures reboot after power outage lands directly in Dadboard, never Direct Boot / BFU).
3. Install release-signed APK and run `adb shell dpm set-device-owner <pkg>/.AdminReceiver`.
4. Freeze OS & Play Store / WebView auto-updates (`SystemUpdatePolicy`), enable `setLockTaskPackages`, lock timezone `Europe/Oslo` + `setAutoTimeEnabled(true)`.
5. Disable tablet Wi-Fi MAC randomization for father's SSID; exempt Dadboard and Tailscale from Lenovo `com.zui.pp` background killer + Android battery optimization.
6. Confirm Lenovo hardware charge limit (`longtime_charging_protect_enable=1`, 40–60%) remains enabled.

---

## 3. Networking & Out-of-Band Recovery (Dynamic Dublin IPv4)

### Why Pure-Kotlin `OkHttp` (HTTPS + Persistent WebSocket) Beats VPN-in-App & Go `tsnet`
- On non-rooted Android, even the official WireGuard app runs userspace `wireguard-go` over `VpnService` (no kernel WireGuard).
- Standalone `com.wireguard.android` **never re-resolves DNS** after tunnel start (breaks after power-outage boot race—40s tablet vs. 150s Altibox ONT—and on Dublin residential IPv4 changes), and Android allows only **one** active `VpnService`.
- Embedding Go `tsnet` or `wireguard-go` via `gomobile` hits Android 11–16 SELinux `AF_NETLINK` `EACCES`, missing `/etc/resolv.conf`, ~75 MB Go heap, and Android 16 16KB ELF alignment risks—unacceptable in a 6-day build.
- **Pure-Kotlin `OkHttp` HTTPS + Persistent WebSocket in `:ops`** (~80 LOC, zero `VpnService`, zero Go/NDK):
  - Native Android DNS re-resolution on every reconnect; immune to Dublin dynamic IPv4 and CGNAT via **Cloudflare Tunnel** (`cloudflared` on `tsugumi`) + device bearer/CF Access Service Token.
  - **Leaves Android's single `VpnService` slot FREE** for the official **Tailscale Android APK** (`Always-on VPN`, `Block without VPN = OFF`, ACL tag `tag:dadboard` with key expiry disabled) as an orthogonal secondary OOB path to `:ops`'s local diagnostic HTTP port.

### Optional Wired LAN Insurance (Shop-Dependent Tomorrow)
If available locally (e.g., Kjell & Company / Elkjøp):
1. **Wired LAN Anchor** plugged via Ethernet into Genexis `.1` (DHCP pinned in Altibox *Mine Sider*):
   - **Raspberry Pi 4/5 + USB SSD (or Max Endurance SD)** with **`raspi-config` Overlay File System (read-only rootfs)** enabled on Day 3 so sudden apartment power cuts can never corrupt flash.
   - Runs **WireGuard + Tailscale simultaneously** (dual independent OOB SSH paths to `192.168.10.0/24`) + local **Altibox ADB TV daemon** (keeps TV control working even if WAN/Dublin drops).
2. **1× Shelly Plug S** on the **Altibox Modell A power brick (`.87`)** only — lets Svein hard-reboot a wedged TV box from Dublin without asking an 84-year-old to crawl behind the cabinet.
   - *(Never put a cycling Shelly plug on the tablet charger; USB power toggling wakes Android screens with a chime at 03:00.)*

### Tablet-Only TV Control (Dynamic LAN IP — Zero Pi & Zero Static DHCP Required)
`:ops` multiplexes a compact **dumb TCP byte-forwarder** over its persistent WebSocket, explicitly binding LAN sockets to `TRANSPORT_WIFI` (`wifiNetwork.socketFactory.createSocket(resolvedIp, 5555)` — survives `!NET_CAPABILITY_VALIDATED` Wi-Fi states). Because Altibox *Mine Sider* DHCP reservations are unavailable, `:ops` resolves the Altibox box dynamically via Android `NsdManager` mDNS discovery (`_googlecast._tcp.` Cast UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d` / `_androidtvremote2._tcp.` `"TV i stuen"`), caching the last working IP and re-discovering automatically if a DHCP lease changes. On `tsugumi`, the Rust server exposes a local loopback TCP bridge (`127.0.0.1:15555`) piped through that WebSocket so standard `adb` speaks directly to the Altibox box using the backed-up Dadboard RSA key—keeping **0 LOC of TV/ADB protocol logic** on Android.

---

## 4. Rust Server (`server/` on `tsugumi`)

Built as a standard Cargo crate compatible with `~/nixos`'s `pkgs.mkCranePackage` (`crane`), deployed behind Caddy (`dad.brage.info` / Cloudflare Tunnel) + Authelia (`import password` for family UI):

- **HTTP / WebSocket API (`axum` + `tokio`):**
  - Tablet `:ops` endpoint (authenticated by per-device bearer token / CF Access Service Token): persistent WebSocket for live commands (`sync`, `rollback_to`, `force_factory`, `screenshot`, optional TCP tunnel frames) + HTTP manifest/bundle/telemetry endpoints.
  - Family web UI (gated by Authelia): identical live preview of Dad's board + `PixelCopy` glass mirror + forms for Ongoing Situations (with mandatory expiry), Schedule, Family Notes, Email allowlist/curation queue, and remote TV rescue buttons.
- **Persistence (`sqlite`):** Single-file WAL SQLite DB storing cards, expiries, Dad's `ack` timestamps, last-tap activity, telemetry history, and bundle release metadata.
- **Bundle Signer:** CLI/endpoint that packs `web/` into a deterministic zip, computes per-file SHA-256, signs `manifest.json` with the P-256 ECDSA private key (`p256` crate, key stored via `agenix`), and increments `manifest_seq`.
- **Altibox TV Controller:** Connects to `192.168.10.87:5555` (via LAN Anchor or tablet TCP pipe) using the dedicated Dadboard ADB RSA key; executes verified stateless macros (`KEYCODE_TV` → channel digits, `ResumedActivity` readback, keep BT `STREAM_MUSIC` default at `6/15`, clean `adb reboot`), with `androidtvremote2` (`6466`) as optional fallback.
- **Dead-Man Alerting:** Fires a direct Discord webhook HTTP POST (configured via `agenix` secret URL) if the tablet misses heartbeats for >5 min (or >2 min post-deploy), reports a blacklisted trial bundle, or if the email poller (Day 7+) fails for >2 hours.
