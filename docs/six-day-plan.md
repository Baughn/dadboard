# Dadboard — 6-Day Ship, Freeze & Soak-Test Plan

**Hard Rule:** Freeze all hardware, LAN, Device Owner APK, and Altibox TV plumbing by **End of Day 3**. **Days 4–6** are strictly a **48–72 hour hands-off soak and chaos-drill window** while Svein is still physically in the apartment.

---

## Must-Freeze (Days 1–3)

### Day 1 — Morning Checks, Hardware & Server Plumbing
- [ ] **Morning overnight test (first thing):** Verify Altibox ADB port `5555` (and `6466`) stayed reachable after overnight sleep, and verify how **HDMI-CEC** behaved when turning the TV/box off and on.
- [ ] **Local shop run (if available at Kjell & Company / Elkjøp):**
  - Raspberry Pi 4/5 + USB SSD (or Max Endurance SD) for wired LAN Anchor (plugged into Genexis `.1`).
  - 1× **Shelly Plug S** for Altibox Modell A power brick (`.87`) only.
- [ ] **Altibox *Mine Sider* portal:** Pin static DHCP reservations for `.87` (Altibox box), Lenovo tablet (MAC randomization OFF), and LAN Anchor / Shelly plug.
- [ ] **Back up secrets to Dublin (`tsugumi` / `agenix`):**
  - Dedicated Altibox ADB RSA keypair (`.local/altibox/adb-home/.android/adbkey{,.pub}`)
  - Paired `androidtvremote2` mTLS cert/key (`.local/altibox/dadboard-tv-{cert,key}.pem`)
  - Release Android signing keystore (`.jks`) and P-256 ECDSA bundle signing key
- [ ] **Dublin server (`tsugumi`) connectivity:** Stand up Cloudflare Tunnel + Caddy route (`dad.brage.info`) + initial Rust server skeleton (`server/`) + Authelia family gate.
- [ ] **Wall placement & vision check with Dad:** Prop tablet at planned mounting height (check **bifocal angle** + window glare), verify readability at 2.5m and 0.5m, confirm his exact 4–6 favorite TV channels.

### Day 2 — Frozen Android Shell & End-to-End Pipeline
- [ ] Build single release-signed Kotlin Device Owner APK (`android/`, ~250–280 LOC, `testOnly=false`):
  - `:ops` separate-process `OkHttp` HTTPS + WebSocket client
  - `SHA256withECDSA` A/B/`factory/` bundle manager on per-version HTTP virtual origins (`http://v<N>.appassets.dadboard.internal`)
  - `TRIAL` vs. never-blacklisted `PROMOTED` watchdog + two-phase `ackDataRender` JSON cache
  - On-demand `PixelCopy` JPEG screenshot (paused on Tier-2 PIN screen)
  - 10s continuous top-right corner hold (20s auto-dismiss; Tier 1 restart, Tier 2 PIN `Endre Wi-Fi`)
  - ~40-LOC `TRANSPORT_WIFI`-bound TCP forwarder fallback (if no LAN Anchor)
- [ ] **Day-2-noon escape hatch:** If custom APK hits unexpected Android 16/ZUI snags past noon on Day 2, fall back to Fully Kiosk Device Owner + Anchor cache for Day 6 departure and upgrade later.
- [ ] **Provision Lenovo `TB336FU`:**
  - Remove Google account (`sveina@gmail.com`) without factory reset (keeps WebView 140)
  - Screen Lock = `None`; confirm hardware charge cap (`40–60%`, `longtime_charging_protect_enable=1`)
  - Run `dpm set-device-owner`, freeze OS/WebView updates, exempt Dadboard + Tailscale from `com.zui.pp`
  - Install official **Tailscale Android APK** (`Always-on VPN`, `Block without VPN = OFF`, ACL tag `tag:dadboard` with key expiry disabled) in the free OS `VpnService` slot.

### Day 3 — Ship v1 Board & Freeze
- [ ] Ship clean v1 **Fixed-Anchor 2×2 Overview** (`web/`):
  - Ambient Norwegian clock/date + calm sync status
  - Real **Ongoing Situations** card (*Oslo-tur 28. des — ✓ Billett er allerede kjøpt*) + expiry + `✓ Fint, har sett det`
  - Today & This Week schedule + Family Notes
  - 4–6-channel stateless TV panel (`NRK1`, `NRK2`, `TV 2`, … + `Tilbake til vanlig TV`)
- [ ] If using a Pi LAN Anchor: enable **`raspi-config` Overlay File System (read-only rootfs)** once verified.
- [ ] Tape/cover the unused `SOURCE/INPUT` button on Dad's physical TV remote.
- [ ] **Zero-coaching usability test with Dad:** Ask him (without pointing) to check whether he needs to buy an Oslo ticket, switch from a buried app/menu back to NRK1, and acknowledge a note from his sister. Watch for dry-finger touch misses or accidental taps.
- [ ] **FREEZE** tablet APK, LAN Anchor, and TV plumbing at End of Day 3.

---

## Mandatory Hands-Off Soak & Chaos Drills (Days 4–6)

Zero architecture or APK changes during Days 4–6—only remote web/data pushes tested from outside the apartment LAN (e.g., over cellular 4G/5G):

1. **15-Minute Breaker Pull:** Unplug Genexis router `.1`, LAN Anchor (if present), and tablet wall power for 15 min → restore → verify 100% hands-free recovery within 3 minutes (no PIN prompt, no stuck DNS, no blank WebView).
2. **Bad Deploy & Poison JSON Drills:**
   - Push a deliberately broken `TRIAL` JS bundle (thrown error + infinite loop) → verify automatic rollback to `known_good`, version blacklisting, and Discord alert.
   - Push malformed JSON → verify `last_good_data.json` is preserved and error boundaries isolate faults.
   - Stop `tsugumi` server / pull Wi-Fi for 15 min → verify Dad sees cached board + calm *"Venter på nett"* (zero panic/red banners) and auto-recovers when restored.
3. **10-Hour Overnight Cold-TV Wake & Dark-Room Check:**
   - Verify 23:00–06:30 night dim (~2%, zero 03:00 wake/chimes).
   - At 08:00 after overnight standby, Dad taps **NRK1** unassisted.
4. **Sister Remote Handoff & Day-6 Voice-Only Dress Rehearsal:**
   - Sister logs into Authelia family UI from Oslo, edits the Oslo flight card, and checks the `PixelCopy` glass mirror.
   - Svein steps outside, calls Dad on the phone, pushes an update remotely, and talks him through reading it + tapping `Tilbake til vanlig TV` purely by voice. Anything needing hand-holding gets simplified before flying.

---

## Safely Deferred to Day 7+ (Iterated Remotely from Dublin)

Because these live purely in the `tsugumi` Rust server or hot-swappable signed `web/` bundles, they do **not** require physical access:

- Focus-sheet polish and multi-page refinements
- Automated email ingestion (IMAP App Password + strict sender allowlist + Svein/Sister web triage queue + 2h dead-man alert)
- iPhone SMS forwarding/mirroring exploration
- Optional cloud-API readouts for LK Systems floor heating (`.77`) and Siemens Climatix POS3 ventilation (`.172`)
- Additional TV apps / channel favorites / Norwegian weather integration
