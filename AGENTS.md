# AGENTS.md — Dadboard

## What This Project Is

**Dadboard** is a permanently wall-mounted Android tablet dashboard and family coordination system for Svein's 84-year-old father, who lives alone in Norway. Svein lives in Dublin (a 12-hour trip away) and his sister lives in Oslo.

Core goals:
1. **Surface ongoing situations & commitments** so he knows *whether something is already taken care of* (e.g., *"Oslo-tur 28. des — ✓ Billett er allerede kjøpt av [Søster]"*) and never loses track of upcoming events or important emails.
2. **Peace of mind & remote curation** for Svein and his sister via a web UI on Svein's Dublin server (`tsugumi`, behind Caddy + Authelia).
3. **Predictable 90s-style TV control** over his **Altibox Modell A** Android TV box (`192.168.10.87`), eliminating Altibox's messy stateful menus.
4. **Fool-proof remote update & self-recovery (top v1 requirement):** Svein leaves for Oslo/Dublin within ~6 days of project start. A coding error, bad deploy, power outage, or network drop must **never** brick or strand the wall tablet.

## Current Project Status (2026-12-22)

- **Design & architecture:** Completed and converged via a 4-worker multi-model review (Helium, Neon, 2× Carbon).
- **Hardware & LAN research:** Completed and verified empirically against the real Lenovo tablet, Altibox TV box, father's LAN, and `~/nixos` (`tsugumi`).
- **Software implementation:** Not started yet (docs first by user request).
- **Pending morning check (2026-12-23):** Verify Altibox ADB port `5555` and HDMI-CEC behavior after overnight standby/sleep.

## Repository Layout

```text
dadboard/
├── AGENTS.md                        # This file — project overview, invariants, pointers
├── .gitignore                       # Ignores .local/, *.pem, *.key, *.jks, etc.
├── docs/
│   ├── architecture.md              # Converged system, tablet shell, networking & Rust server design
│   ├── ux-design.md                 # Elder UX, Fixed-Anchor 2-State Board, TV UX, degraded states
│   ├── environment-and-research.md  # Verified LAN, Altibox TV, Lenovo tablet & tsugumi facts
│   ├── six-day-plan.md              # Hard Day-3 freeze, Days 4–6 soak/chaos drills, Day 7+ backlog
│   └── testing-strategy.md          # Automated unit, property/fuzz, cross-language & chaos test plan
├── tools/
│   └── altibox_probe.py             # Android TV Remote v2 (`6466`/`6467`) test/probe helper
└── .local/                          # GITIGNORED secrets & device credentials (back up to Dublin!)
    └── altibox/
        ├── adb-home/.android/adbkey # Dedicated Dadboard ADB RSA keypair for 192.168.10.87:5555
        └── dadboard-tv-{cert,key}.pem # Paired Android TV Remote v2 mTLS cert/key (secondary)
```

Planned implementation directories (once coding starts):
- `android/` — Minimal (~250–280 LOC) release-signed Kotlin **Android Device Owner** shell.
- `server/` — **Rust** backend (`axum`/`tokio`, built with `crane` matching `~/nixos` conventions) serving the family curation UI, signed UI bundle distribution, telemetry/screenshots, and Altibox TV control.
- `web/` — Static HTML/CSS/JS wall-tablet UI bundled and signed for the tablet's A/B slots.

Related external repo (read-only reference on this laptop):
- `~/nixos` — Svein's NixOS config for **`tsugumi`** (Dublin server: Caddy `*.brage.info`, Authelia, `cloudflare-dyndns`, WireGuard hub). Note: deploying `tsugumi` does not run directly from this macOS laptop (`kaho`).

## Non-Negotiable Architectural Invariants

Do **not** violate these without explicit discussion with the user:

1. **Keep the frozen Android shell tiny (~250–280 LOC, single release-signed APK):**
   - No custom JS/WASM VM, no Go/`gomobile`/NDK `.so` libraries (Android 16 16KB page-size + SELinux `AF_NETLINK` + missing `/etc/resolv.conf` traps), no two-APK supervisor split, and no TV protobuf parsing in Kotlin.
   - Run the updater / WebSocket / watchdog / `PixelCopy` service in **`android:process=":ops"`** so a WebView/GPU hang cannot kill remote recovery.
2. **Isolate bundle storage & avoid mixed-content traps:**
   - Serve A/B/`factory/` slots via `WebViewAssetLoader` on **per-version HTTP virtual origins** (`http://v<N>.appassets.dadboard.internal`, `setHttpAllowed(true)`, Service Workers disabled). Never share one origin across slots, and forbid `factory/` from reading any dynamic JSON or WebView storage.
   - Sign bundles with **`SHA256withECDSA` (P-256)** + per-file SHA-256 + `fsync` + atomic rename + monotonic `manifest_seq`.
3. **Separate `TRIAL` vs. `PROMOTED` (`known_good`) watchdog states:**
   - Newly downloaded `TRIAL` bundle: 1 fatal JS error or 20s missed heartbeat → instant rollback + blacklist.
   - `PROMOTED` (`known_good`): **never permanently blacklist** on transient `onRenderProcessGone()` OOMs (recreate WebView silently; cool down in `factory/` for 10 min on 5 crashes/2 min, then retry).
   - Commit `last_good_data.json` only **after** JS renders cleanly (`ackDataRender(hash)`), with independent UI Error Boundaries per grid zone.
4. **Transport: pure-Kotlin `OkHttp` HTTPS + Persistent WebSocket inside `:ops` (zero `VpnService`):**
   - Leaves Android's single OS `VpnService` slot **free** for official **Tailscale Android APK** (`tag:dadboard`, key-expiry disabled, `Block without VPN = OFF`) as an independent out-of-band recovery path.
5. **Altibox TV control uses ADB (`5555`) primary + `androidtvremote2` (`6466`) secondary, with ZERO static-IP assumption:**
   - Altibox *Mine Sider* is inaccessible, so assume DHCP IPs may change after router reboots. `:ops` resolves the Altibox box dynamically via `NsdManager` mDNS (`_googlecast._tcp.` UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d` / `_androidtvremote2._tcp.` `"TV i stuen"`) with last-known-IP caching (`192.168.10.87` seed) and forwards TCP bytes over the `:ops` WebSocket to `tsugumi`'s loopback ADB bridge.
   - `adb shell input keyevent KEYCODE_TV` is the empirically proven stateless escape from any app/menu back to Live TV (`no.altibox.stb`); `androidtvremote2` swallows `KEYCODE_TV`.
   - Keep Altibox `STREAM_MUSIC` default volume at **`6/15`** (it controls connected Bluetooth headphones, while the physical remote's volume buttons control the TV directly).
   - Always back up both the dedicated ADB keypair and the `6467` PEM cert to Dublin.
6. **Elder UX & Safety:**
   - Fixed-Anchor 2-State Board (warm paper `#FAF8F4` / `#1A1A1A`, fixed 2×2 grid, ≥64–80dp targets, 90s idle return, dim-to-2% at night, zero front-camera motion wake) — **no** 3-size hyperbolic reflow.
   - **Never** display an unfiltered email inbox on his wall (phishing risk); strict sender allowlist + family curation queue only. Cut iPhone SMS from Week 1.
   - **Never** cycle a Shelly smart plug on the tablet charger (03:00 screen wake/chime); rely on Lenovo's verified hardware charge cap (`longtime_charging_protect_enable=1`, 40–60%).
   - Include hidden 10s continuous top-right corner hold → 20s auto-dismiss modal (Tier 1: *"Start tavlen på nytt"*, Tier 2 4-digit PIN: *"Endre Wi-Fi"*). Pause `PixelCopy` screenshots on the PIN/Wi-Fi screen.
7. **Respect the 6-day freeze rule:**
   - Hardware, LAN, tablet Device Owner shell, and TV control must be frozen by **End of Day 3** so **Days 4–6** are a genuine 48–72h hands-off soak + chaos test before Svein leaves.

## Local Tooling Quick Reference

- `adb`: Available via Nix (`nix shell nixpkgs#android-tools --command adb ...`).
- Dedicated Altibox ADB connection (isolated from laptop `~/.android/adbkey`):
  ```sh
  HOME=/Users/svein/dev/dadboard/.local/altibox/adb-home adb -P 5038 connect 192.168.10.87:5555
  ```
- Secondary Altibox probe (`6466`/`6467`):
  ```sh
  nix shell nixpkgs#uv --command uv run --with androidtvremote2 python tools/altibox_probe.py status
  ```

# Revision control

Use `jj commit` autonomously, after any meaningful change unit.
