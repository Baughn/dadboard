# Dadboard — Build, Freeze & Soak-Test Plan (Historical + Status)

> **Post-Ship Status (2026-12-28):** The core system shipped and went live ahead of the Oslo trip (2026-12-28). Two notable architectural evolutions happened during implementation:
> 1. **Frozen Device Owner Supervisor split (`info.brage.dadboard.supervisor` + `info.brage.dadboard`):** Instead of a single frozen APK, Device Owner was transferred to a ~390-LOC zero-dependency supervisor that never updates itself and silently installs approved dashboard APK updates over the air (verified live on `versionCode 4`).
> 2. **No Pi LAN Anchor required:** Tablet-only `:ops` WS-to-TCP forwarding with `NsdManager` mDNS discovery replaced the optional Raspberry Pi anchor and static DHCP reservations.
> 3. **Early delivery of Day 7+ features:** Read-only Gmail IMAP ingestion + strict authenticated allowlist + Fixer AI triage queue + single-stream tablet chat (`💬 Spør hjelperen`) shipped before departure.

---

## Days 1–3 — Build & Provisioning (Completed 2026-12-23 – 2026-12-27)

### Day 1 — Morning Checks, Hardware & Server Plumbing
- [x] **Morning overnight test (2026-12-23):** Verified Altibox ADB port `5555` (and `6466`) and HDMI-CEC persisted cleanly across overnight standby.
- [~] **Local shop run (Pi LAN Anchor + Shelly Plug S):** Skipped — tablet-only `:ops` mDNS + WS-to-TCP ADB bridge eliminated the need for a Pi; an existing Anslut Wi-Fi smart plug was found on LAN as an optional TV power-brick fallback.
- [~] **Altibox *Mine Sider* static DHCP:** Portal inaccessible; solved in software via `NsdManager` mDNS discovery (`AltiboxDiscovery` + `TargetResolver`) with zero static-IP assumptions.
- [x] **Back up secrets to Dublin (`tsugumi` / `agenix`):** Dedicated Altibox ADB RSA keypair, release signing keys, P-256 ECDSA bundle key, Cloudflare `TUNNEL_TOKEN`, and Gmail IMAP App Password configured.
- [x] **Dublin server (`tsugumi`) connectivity:** Cloudflare Tunnel + Caddy (`dad.brage.info`) + Authelia + `dadboard-server` live via `Baughn/machine-config`.

### Day 2 — Android Shell, Supervisor & End-to-End Pipeline
- [x] Built **two-APK Android architecture** (`android/supervisor` + `android/app` + `android/core`) with secret-free Gradle builds (`assets/config.json` injected at sign time):
  - `:ops` isolated process (`foregroundServiceType="specialUse"`) with `OkHttp` HTTPS + persistent WebSocket
  - `SHA256withECDSA` A/B/`factory/` bundle manager on per-version HTTP virtual origins (`http://v<N>.appassets.dadboard.internal`)
  - `TRIAL` vs. never-blacklisted `PROMOTED` watchdog (including 3-attempt interrupted-trial retry) + two-phase `ackDataRender` JSON cache
  - On-demand `PixelCopy` JPEG screenshot (paused on Tier-2 PIN screen) + `ops_log` diagnostics
  - 10s continuous top-right corner hold (20s auto-dismiss; Tier 1 restart, Tier 2 PIN `Endre Wi-Fi`)
  - `TRANSPORT_WIFI`-bound TCP forwarder + `NsdManager` mDNS discovery
- [x] Verified Device Owner handover, OTA install, broken-APK recovery, and reboot survival on an Android 16 emulator before touching the real tablet.
- [x] **Provisioned Lenovo `TB336FU`:** Removed Google account without factory reset (preserving WebView 140), set Screen Lock = `None`, confirmed Lenovo 40–60% hardware charge cap, transferred Device Owner to `info.brage.dadboard.supervisor`, exempted from `com.zui.pp`, and installed Tailscale in the free `VpnService` slot.

### Day 3 — Ship v1+ Board & Live Verification
- [x] Shipped Fixed-Anchor 2×2 Overview + Focus sheets (`v1` → `v7` live & promoted):
  - Ambient Norwegian clock/date + bundle version / sync pill
  - Real **Ongoing Situations** card (*Oslo-tur mandag 28. desember — ✓ Flybillett er bestilt*) + auto-expiry + `✓ Fint, har sett det`
  - Today & This Week schedule + Curated Messages (`approved_at DESC`) + 5-channel stateless TV panel (`NRK1`, `NRK2`, `TV 2`, `TVNorge`, `NRK3` + `Tilbake til vanlig TV`)
  - Single-stream tablet chat (`💬 Spør hjelperen`, verified live with Dad adding his airport bus to *I dag & Uken*)
- [x] Verified live remote web bundle OTA (`v7` promoted) and live silent APK OTA (`versionCode 4` installed by supervisor; `versionCode 6` published).
- [ ] Tape/cover the unused `SOURCE/INPUT` button on Dad's physical TV remote (if still needed after Oslo trip).

---

## Soak & Chaos Drills (Ongoing / Post-Oslo Verification)

- [ ] **Post-Oslo startup check:** Confirm `versionCode 6` auto-installs via `SupervisorService` and `v7` stays promoted once the tablet powers on in Oslo.
- [ ] **15-Minute Breaker Pull:** Unplug router and tablet wall power for 15 min → restore → verify <3 min hands-free recovery (no PIN prompt, no stuck DNS, no blank WebView).
- [ ] **Bad Deploy & Poison JSON Drills:** Verify live `TRIAL` rollback/blacklist/Discord alert and malformed JSON preservation over cellular/remote connection.
- [ ] **10-Hour Overnight Cold-TV Wake & Dark-Room Check:** Verify 23:00–06:30 night dim (~2%, zero 03:00 wake/chimes) and morning NRK1 tap after overnight standby.
- [ ] **Sister Remote Handoff & Voice-Only Phone Rehearsal:** Confirm sister's Authelia login, card edits, `PixelCopy` mirror, and voice-guided TV escape.

---

## Active Backlog & Future Work

### Shipped Early (Originally Day 7+)
- [x] Automated read-only Gmail IMAP ingestion (`EXAMINE`), strict authenticated sender allowlist, `dismissed_emails` tombstones, read-only localhost IMAP search, and Fixer AI + Family triage queue.
- [x] Single-stream tablet conversation mode (`💬 Spør hjelperen`) backed by Fixer (`tablet-chat` trigger) with autonomous calendar-entry creation and volume-only TV auto-mute.

### Remaining / Next Up
- [ ] **Reliable Norwegian voice input:** Replace/augment Android `SpeechRecognizer` (which cut off immediately in the 2026-12-27 field test) — evaluating Gemini Live (`gemini-live-1`) or push-to-talk audio transcription after Oslo arrival.
- [ ] **Altibox LAN tunnel diagnostics & resilience:** Investigate intermittent `target_unreachable:altibox:5555` seen during 2026-12-27 field testing.
- [ ] **Small code polish items:**
  - `server/src/tv.rs`: keep `tv_voice_mute` DB row and attempt restore if `--set 0` fails/times out (clear only on successful restore).
  - `android/core/.../WatchdogStateMachine.kt`: pass `readOnly = true` when `OpsService` reads `state.json` so interrupted-trial counting only runs on `MainActivity` startup.
- [ ] Clean up initial test cards once Svein confirms.
- [ ] Optional future nice-to-haves: iPhone SMS forwarding exploration, cloud-API readouts for LK Systems floor heating (`.77`) and Siemens Climatix POS3 ventilation (`.172`), Norwegian weather integration.
