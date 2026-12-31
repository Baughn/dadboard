# Deploying Dadboard on `tsugumi` (`Baughn/machine-config`)

> **Repository ownership:** The NixOS service module, `agenix` secrets, Caddy/Authelia rules, Cloudflare Tunnel config, and `dadboard-ship` deployment pipeline live in **`Baughn/machine-config`** (`machines/tsugumi/dadboard.nix` and `machines/tsugumi/caddy.nix`). This repository provides `server/default.nix` (`pkgs.mkCranePackage`), `web/`, and `android/`.

---

## 1. Runtime Configuration (`dadboard-server`)

`dadboard-server` is configured via environment variables (supplied via `agenix` secret files + systemd unit config in `Baughn/machine-config`):

| Variable | Required | Default / Purpose |
|---|---|---|
| `DADBOARD_BIND` | No | `127.0.0.1:8787` — localhost HTTP/WS listener behind Caddy |
| `DADBOARD_DB` | No | `./dadboard.sqlite` (production: `/var/lib/dadboard/dadboard.sqlite`) |
| `DADBOARD_TABLET_TOKEN` | Yes | Shared Bearer token authenticating `/api/tablet/*` (tablet `:ops` + `:supervisor`) |
| `DADBOARD_SMS_TOKEN` | No | Dedicated Bearer token authenticating `POST /api/ingest/sms` (iPhone Shortcuts SMS forwarding; fails closed when unset) |
| `DADBOARD_DISCORD_WEBHOOK_URL` | No | Direct Discord webhook URL for dead-man heartbeat, trial-blacklist & IMAP alerts |
| `DADBOARD_ADB_TUNNEL_PORT` | No | Local loopback port (`15555`) bridged over the tablet `:ops` WebSocket to Altibox `:5555` |
| `DADBOARD_ADB_TARGET` | No | Explicit ADB target (falls back to `127.0.0.1:<DADBOARD_ADB_TUNNEL_PORT>`) |
| `DADBOARD_ADB_BIN` | No | `adb` — path to Android `adb` binary |
| `DADBOARD_ADB_HOME` | No | Directory containing `.android/adbkey{,.pub}` (dedicated Altibox RSA keypair) |
| `DADBOARD_FAMILY_CONTACTS` | No | Semicolon-separated `Name=Phone;...` rendered in board/factory fallback |
| `DADBOARD_AGENT_TRIGGER_DIR` | No | Spool directory (e.g. `/var/lib/agent-triggers/dadboard`) for `new-emails` & `tablet-chat` wakeups |
| `DADBOARD_APK_DIR` | No | `/var/lib/dadboard/apk` — signed `info.brage.dadboard` APKs served to `SupervisorService` |
| `DADBOARD_IMAP_USER` / `DADBOARD_IMAP_PASS` | No | Read-only Gmail IMAP credentials (App Password); enables 3-min `EXAMINE` poller |
| `DADBOARD_IMAP_HOST` / `PORT` / `MAILBOX` | No | Defaults: `imap.gmail.com`, `993`, `INBOX` |

### Secrets & Key Management
- **On `tsugumi` (`agenix` in `Baughn/machine-config`):**
  - `dadboard.env` (tablet token, Discord webhook URL, Gmail IMAP App Password)
  - Dedicated Altibox ADB keypair (`adbkey` / `adbkey.pub`)
  - Cloudflare Tunnel `TUNNEL_TOKEN` (dashboard-managed `cloudflared` tunnel)
  - P-256 ECDSA web-bundle signing key (`.pem`)
  - Dashboard APK signing material (`dadboard-apk-*.age`: release keystore, password, `assets/config.json` values) used by `dadboard-ship` after approval
- **Strictly offline (NEVER stored on `tsugumi`):**
  - `supervisor-release.jks` + password (`info.brage.dadboard.supervisor` is frozen and never updates over the air)
  - Secondary `androidtvremote2` mTLS cert/key (`.local/altibox/dadboard-tv-{cert,key}.pem`)

---

## 2. Caddy & Cloudflare Tunnel Routing (`dad.brage.info`)

Cloudflare Tunnel (`cloudflared` via dashboard `TUNNEL_TOKEN`) forwards `dad.brage.info` to Caddy on `tsugumi`. Caddy enforces three routing rules:

```caddyfile
dad.brage.info {
  import headers

  # Tablet :ops and :supervisor authenticate with Bearer token
  handle /api/tablet/* {
    reverse_proxy 127.0.0.1:8787
  }

  # iPhone Shortcuts SMS ingestion authenticates with dedicated DADBOARD_SMS_TOKEN
  handle /api/ingest/sms {
    reverse_proxy 127.0.0.1:8787
  }

  handle /healthz {
    reverse_proxy 127.0.0.1:8787
  }

  # Read-only IMAP search is localhost-only (for Fixer), blocked externally
  handle /api/family/imap/search {
    respond 403
  }

  # Family curation UI & APIs gated by Authelia
  handle {
    import password
    reverse_proxy 127.0.0.1:8787
  }
}
```

> The private **Fixer** agent runs as its own isolated `fixer` Linux user on `tsugumi` and accesses `http://127.0.0.1:8787/api/family/*` directly over loopback without direct access to SQLite, IMAP credentials, or ADB keys.

---

## 3. CLI Subcommands & Web Bundle Publishing

`dadboard-server` provides four subcommands:

```sh
dadboard-server serve
dadboard-server gen-key <out_private.pem>
dadboard-server pack-bundle <web_dir> <key.pem> <db.sqlite> <version> <seq> [min_shell_version]
dadboard-server sync-bundle <web_dir> <key.pem> <db.sqlite> [min_shell_version]
```

- **`sync-bundle` (used in production):** Packs `web/app` deterministically and compares its `zip_sha256` against the latest bundle in SQLite. If changed, it automatically signs and stores `v<N+1>` (`seq = N+1`); if unchanged, it is a no-op.

---

## 4. End-to-End Deployment Pipelines

1. **Web UI changes (`web/app/`):**
   - Reviewed and approved via `dadboard-ship`. Once approved (✅), `dadboard-ship` pushes to `Baughn/dadboard` `main`, runs `sync-bundle` to sign the new version, and sends `sync_now` to the tablet over WebSocket.
   - `:ops` downloads, verifies `SHA256withECDSA`, installs atomically into the inactive A/B slot, and runs the 120s `TRIAL` → `PROMOTED` watchdog.
2. **Rust server changes (`server/`):**
   - Pushed to `Baughn/dadboard` `main` via `dadboard-ship`.
   - Goes live only after bumping the `dadboard` flake input in `Baughn/machine-config` (separately reviewed & approved) and restarting `dadboard.service`.
3. **Android dashboard APK updates (`android/app/`, `web/factory/`):**
   - `dadboard-ship` compile-checks the secret-free Gradle release build *before* requesting approval.
   - If `versionCode` in `android/app/build.gradle.kts` is incremented, a separate install approval is requested after push. Upon ✅, `dadboard-ship` injects `assets/config.json`, runs `zipalign` + `apksigner`, and publishes the signed APK into `DADBOARD_APK_DIR`.
   - `SupervisorService` (`info.brage.dadboard.supervisor`) detects the higher `version_code` at its next 15-minute poll and installs it silently. (There is no automatic APK rollback — bump `versionCode` sparingly.)
   - For local builds during USB provisioning, use `./tools/build-apk.sh [app|supervisor] https://dad.brage.info`.
