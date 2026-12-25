# Dadboard — Environment, Hardware & Empirical Research

All facts below were empirically verified on 2026-12-22 in father's apartment in Norway.

---

## 1. Father's Local Network (`192.168.10.0/24`)

- **IPv4 Subnet:** `192.168.10.0/24`, search domain `.lan`
- **IPv6 Prefix:** `2a01:799:1396:8b01::/64` (native dual-stack Altibox fiber!)
- **Gateway & DNS:** `192.168.10.1` (`34d50955e830.lan`) and `2a01:799:1396:8b01::1`
- **Important Altibox Router Note (Updated 2026-12-25):** Altibox disables the local web UI on `.1` and manages DHCP reservations exclusively via the *Mine Sider* portal, which is currently inaccessible (login emails failing to arrive). **Design assumption: NO static LAN IPs.** All components must handle DHCP IP changes automatically:
  - Tablet ↔ `tsugumi` uses outbound HTTPS/WS + Tailscale (completely LAN-IP independent).
  - Tablet `:ops` locates the Altibox box dynamically via Android `NsdManager` mDNS discovery (`_googlecast._tcp.` matching Cast UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d` or `_androidtvremote2._tcp.` matching `TV i stuen`), caching the last working IP (`192.168.10.87` initial seed) and re-discovering automatically on connect failure.

### Discovered Hosts (9 Active on 2026-12-22)

| IP | MAC | Vendor / Hostname | Device |
|---|---|---|---|
| `192.168.10.1` | `34:d5:09:55:e8:31` | Genexis B.V. (`34d50955e830.lan`) | Altibox fiber *hjemmesentral* (gateway) |
| `192.168.10.77` | `f0:22:1d:b0:22:a9` | LK Systems (`lksystemsgw-3d2cc1d75d54cc7e.lan`) | **LK Systems floor heating gateway** (`_LKSystemsfloorheatinggw._tcp:7675`; local TCP ports refused, cloud-managed ICS.2 — future nice-to-have) |
| `192.168.10.78` | `22:f4:56:aa:33:f5` | Randomized (`iphone.lan` / `SPhone-2.local`) | iPhone |
| `192.168.10.87` | `5c:22:da:9e:b0:bf` | Technicolor / Vantiva (`Android.local` / `TV i stuen`) | **Altibox Modell A Android TV box** (wired Ethernet) |
| `192.168.10.99` | `a2:87:86:bd:f8:79` | Randomized (`kaho.local`) | Svein's MacBook |
| `192.168.10.132` | `30:48:7d:f4:be:f1` | Tuya / Anslut | **Anslut Wi-Fi smart plug** (Tuya v3.4, TCP `6668` open, `productKey: keyjup78v54myhan`, planned for Altibox `.87` power brick only — set power-on relay state to `ON`!) |
| `192.168.10.141` | `ae:b9:45:6b:f4:cd` | Randomized | Mobile/laptop client |
| `192.168.10.172` | `00:05:19:22:69:ca` | Siemens Building Technologies (`pos3.lan`) | **Siemens Climatix POS3 HVAC / ventilation controller** (e.g. Flexit Nordic; local TCP ports refused, cloud-managed — future nice-to-have) |
| `192.168.10.173` | `5e:38:b4:ea:3f:5d` | Randomized (`mac.lan`) | Another Mac |
| `192.168.10.191` | `80:ea:0b:1a:77:3e` | Zyxel (`wx5600-09444.lan`) | Zyxel WX5600 Wi-Fi 6 mesh AP / extender |

No standalone smart TV (LG/Samsung/Sony), AirPlay/Sonos, HomeKit, or Matter/Hue bridges are present on the LAN.

---

## 2. Altibox Modell A TV Box (`192.168.10.87`) — Live Probe Results

- **Hardware:** Technicolor / Vantiva **`UIW4054AIB`** (JADE platform, Broadcom `BCM72180`, wired Ethernet)
- **Software:** Android TV (`Altibox TV`, `sw_version: 7.1.1035172387`), 3SS (*3 Screen Solutions*) operator launcher
- **Identifiers:** Ethernet MAC `5c:22:da:9e:b0:bf`, BT MAC `5C:22:DA:9E:B0:C1`, Cast UUID `2ff83ce8-5c7d-bd30-90d9-1cd7f9bfbf6d`
- **Relevant Installed Packages:**
  - `no.altibox.stb` (`tv.threess.threeready.ui.generic.activity.MainActivity`) — Altibox launcher **and** Live TV app
  - `no.nrk.tv` (`no.nrk.tv.androidtv.MainActivityTv`) — NRK TV
  - `no.tv2.sumo` — TV 2 Play
  - `no.altibox.radio` — Altibox Radio
  - `com.google.android.youtube.tv` — YouTube

### Why ADB (`5555`) Is Primary and `androidtvremote2` (`6466`) Is Secondary

| Capability | ADB (`192.168.10.87:5555`) | `androidtvremote2` (`6466`/`6467`) |
|---|---|---|
| Live TV channel digits (`KEYCODE_1`, `KEYCODE_2`) | Works | Works |
| **Escape from app/launcher to Live TV (`KEYCODE_TV`)** | **Works!** Fires `GLOBAL_BUTTON` to `no.altibox.stb/.../GlobalKeyReceiver` | **Fails!** Swallows `KEYCODE_TV` (even `START_LONG`/`END_LONG`); `launch no.altibox.stb` returns error |
| Real foreground app inspection | **Works!** (`dumpsys activity activities` distinguishes `no.nrk.tv` vs `no.altibox.stb`) | **Broken** (stuck on `com.google.android.tv.remote.service`) |
| Direct app launch (`no.nrk.tv`, `no.tv2.sumo`) | Works (`monkey` / `am start`) | Untested / limited |
| Remote clean reboot (`adb reboot`) | Works | No |
| **Persists across full reboot?** | **Verified YES** (port `5555` back up in 54s, auto-auth with zero prompt) | Verified YES (mTLS cert) |
| **Survives overnight standby?** | **Verified YES (2026-12-23)** (dedicated Dadboard key auto-auth'd with zero prompt after overnight standby + full day of use) | Verified YES (mTLS cert) |

### Key Empirical Findings on Altibox Behavior

1. **Physical "TV" Button Reverse-Engineering:**
   - Via `getevent -lt /dev/input/event6` (`altibox remote`), pressing the physical **TV** button emits Linux `KEY_INFO` (`MSC_SCAN 000c01bd`, `scanCode=358`).
   - `/vendor/usr/keylayout/altibox_remote.kl` translates `scanCode=358` → Android `KEYCODE_TV`, which `PhoneWindowManager` dispatches as `android.intent.action.GLOBAL_BUTTON` to `no.altibox.stb/tv.threess.threeready.ui.generic.receiver.GlobalKeyReceiver`.
   - `adb shell input keyevent KEYCODE_TV` triggers that exact `GLOBAL_BUTTON` broadcast.
   - **Proven end-to-end stateless escape:** Verified both from `no.nrk.tv` (2026-12-22) and from `com.google.android.youtube.tv` (2026-12-23): `input keyevent KEYCODE_TV && sleep 2 && input keyevent KEYCODE_1` exited cleanly to `no.altibox.stb` Live TV Channel 1 (NRK1). Default `STREAM_MUSIC` volume set to `6/15`.
2. **GlobalKeyManager Table (from `dumpsys window policy`):**
   - `no.altibox.stb/.../GlobalKeyReceiver`: `KEYCODE_TV`, `KEYCODE_SETTINGS`, `KEYCODE_BUTTON_6`, `KEYCODE_BUTTON_7`, `KEYCODE_BUTTON_8`.
   - `com.technicolor.globalkey/.Receiver`: `KEYCODE_STB_POWER`, `KEYCODE_BUTTON_3`, `KEYCODE_PAIRING`.
3. **Bluetooth / Internal Volume Behavior (Updated 2026-12-23):**
   - Altibox Android TV `STREAM_MUSIC` volume (`0..15`) controls **connected Bluetooth audio devices** (such as BT headphones), and the physical remote's volume buttons control the TV directly (no effect on BT headphones).
   - **Rule:** Keep Altibox `STREAM_MUSIC` default volume at **`6/15`** (never blast to `15/15`).
4. **HDMI-CEC:**
   - Was disabled by default (`hdmi_control_enabled=0`), which contributed to Dad turning off the TV without the Altibox box (or vice versa).
   - Enabled on 2026-12-22 23:46 via ADB:
     - `hdmi_control_enabled=1`
     - `hdmi_control_auto_wakeup_enabled=1`
     - `hdmi_control_auto_device_off_enabled=1`
   - **Verified working on 2026-12-23:** CEC power sync works cleanly in normal use; `hdmi_control_enabled=1` persisted across overnight standby. Observed `STREAM_MUSIC` controls connected Bluetooth headphones (`6/15` is the comfortable default).
5. **Credentials (GITIGNORED in `.local/altibox/` — MUST back up to Dublin):**
   - Dedicated Dadboard ADB RSA keypair: `.local/altibox/adb-home/.android/adbkey{,.pub}`
   - Paired `androidtvremote2` mTLS cert/key: `.local/altibox/dadboard-tv-{cert,key}.pem`

---

## 3. Wall Tablet — Lenovo Idea Tab 11" (`TB336FU`)

Inspected via USB ADB (`serial: HA2Q3FMD`) on 2026-12-22:

- **Model / Hardware:** Lenovo `TB336FU` (`TB336FU_EEA`), MediaTek `mt8755` / `mt6835`, `arm64-v8a`
- **Display:** **IPS LCD** (no OLED burn-in risk), `1600 × 2560 px` @ `320 dpi` → **`1280 × 800 dp` in landscape**
- **OS:** **Android 16 (API 36)**, security patch `2026-06-05`
  - *Note:* Android 15/16 enforces **16KB ELF page-size alignment** for native `.so` libraries — reinforcing a pure-Kotlin APK with zero Go/NDK `.so` binaries.
- **WebView:** `com.google.android.webview` **`140.0.7339.207`** (`targetSdkVersion: 36`) — modern and up to date.
- **Hardware Charge Limit:** Verified active (`longtime_charging_protect_enable=1`), user configured **40–60%** range. Observed `status: 4` (`NOT_CHARGING`) at `level: 66%`, `33.4°C` while USB-connected. Eliminates spicy-pillow battery swelling without external charger cycling.
- **Device Owner Readiness:**
  - Currently `no owners`, single user (`UserInfo{0}`), 1 Google account (`sveina@gmail.com`).
  - **Provisioning shortcut:** Removing the Google account (no factory reset needed!) satisfies `dpm set-device-owner` while **preserving WebView 140**.
- **Lenovo ZUI Specifics to Tame:**
  - `com.zui.pp` (ZUI power/background manager) → exempt Dadboard + Tailscale from background killing.
  - `com.zui.freeform.sidebar` → Device Owner `LockTask` mode locks out floating sidebar gestures.
  - `wifi_sleep_policy=2` (`WIFI_SLEEP_POLICY_NEVER` — already ideal).
  - `stay_on_while_plugged_in=0` → handle via `FLAG_KEEP_SCREEN_ON` + night dimming (`23:00–06:30`).
  - Verify live whether the tablet **auto-boots when wall power is restored** after full battery drain (or ensure Dad/sister know the physical power button fallback).

---

## 4. Dublin Server (`tsugumi` in `~/nixos`)

Inspected from `/Users/svein/nixos`:

- **Host:** `tsugumi` (NixOS `x86_64-linux`, ZFS storage, WireGuard hub `10.171.0.1/24:51820`).
- **Reverse Proxy & TLS:** Caddy with `caddy-dns/cloudflare` DNS-01 wildcard/per-host P-256 ECDSA certificates on **`*.brage.info`** (protocols `h1 h3`).
- **Authentication:** Authelia (`auth.brage.info`, `import password` snippet in `caddy.nix`) — ready to gate Svein and his sister's web curation UI.
- **Dynamic IP Reality:** Residential Dublin ISP has **no static IPv4**; `tsugumi` updates Cloudflare AAAA records (`brage.info`, `v6.brage.info`) every 5 minutes via `me.cloudflareDyndns`.
  - Adding a **Cloudflare Tunnel** (`cloudflared` on `tsugumi`) for the Dadboard hostname provides dual-stack IPv4+IPv6 reachability immune to Dublin IP changes and CG-NAT.
- **Alerting:** Direct Discord webhook HTTP POST from the Dadboard Rust server (webhook URL supplied via `agenix`; `me.discordNotify` on `tsugumi` is unused/being removed).
- **Build Conventions:** Rust services in `~/nixos` are Cargo crates packaged via `crane` (`pkgs.mkCranePackage`). Note: NixOS deploys to `tsugumi` do not build/deploy directly from `kaho` (aarch64-darwin laptop).
