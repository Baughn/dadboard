use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use tokio::sync::{Mutex, broadcast};
use tracing_subscriber::EnvFilter;

use dadboard_server::alerts::{AlertEngine, AlertSink, DiscordWebhookSink};
use dadboard_server::bundle::{
    generate_signing_key, pack_directory, signing_key_from_pem, signing_key_to_pem,
    verifying_key_to_spki_b64,
};
use dadboard_server::db::{Database, FamilyContact, StoredBundle};
use dadboard_server::diag::DiagLog;
use dadboard_server::digest::{DigestConfig, due_week_key, send_weekly_digest_now};
use dadboard_server::http::{AppState, ServerToTabletMsg, build_router, write_agent_trigger};
use dadboard_server::imap::{ImapConfig, poll_imap_once};
use dadboard_server::tunnel::TunnelHub;
use dadboard_server::tv::{AdbTransport, CliAdbTransport, DisabledAdbTransport, TvController};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("dadboard_server=info".parse()?))
        .init();

    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("gen-key") => cmd_gen_key(&args[2..]),
        Some("pack-bundle") => cmd_pack_bundle(&args[2..]),
        Some("sync-bundle") => cmd_sync_bundle(&args[2..]),
        Some("serve") | None => cmd_serve().await,
        Some(other) => bail!(
            "unknown subcommand {other:?}; expected: serve | gen-key | pack-bundle | sync-bundle"
        ),
    }
}

fn cmd_gen_key(args: &[String]) -> Result<()> {
    let out_path = args.first().context("usage: gen-key <out_private.pem>")?;
    let sk = generate_signing_key();
    let pem = signing_key_to_pem(&sk)?;
    let spki_b64 = verifying_key_to_spki_b64(sk.verifying_key())?;
    std::fs::write(out_path, pem).with_context(|| format!("write {out_path}"))?;
    println!("Private key written to {out_path}");
    println!("Android SPKI public key (base64): {spki_b64}");
    Ok(())
}

fn cmd_pack_bundle(args: &[String]) -> Result<()> {
    if args.len() < 5 {
        bail!("usage: pack-bundle <web_dir> <key.pem> <db.sqlite> <version> <seq> [min_shell_version]");
    }
    let web_dir = PathBuf::from(&args[0]);
    let key_path = PathBuf::from(&args[1]);
    let db_path = PathBuf::from(&args[2]);
    let version = args[3].clone();
    let seq: u64 = args[4].parse().context("parse manifest_seq")?;
    let min_shell: u32 = args.get(5).map(|s| s.parse()).transpose()?.unwrap_or(1);

    let pem = std::fs::read_to_string(&key_path)?;
    let sk = signing_key_from_pem(&pem)?;
    let now = Utc::now().timestamp();
    let signed = pack_directory(&web_dir, &version, seq, min_shell, now, &sk)?;

    let db = Database::open(&db_path)?;
    db.store_bundle(&StoredBundle {
        manifest_seq: seq,
        version: version.clone(),
        min_shell_version: min_shell,
        manifest_json: signed.manifest_json,
        manifest_sig_b64: signed.manifest_sig_b64,
        zip_sha256: signed.zip_sha256.clone(),
        zip_bytes: signed.zip_bytes,
        created_at: now,
    })?;
    println!(
        "Stored signed bundle {version} (seq={seq}, zip_sha256={}) in {}",
        signed.zip_sha256,
        db_path.display()
    );
    Ok(())
}

/// Automatically packs & signs `v<N+1>` (seq = N+1) if `<web_dir>` content hash changed
/// relative to the latest bundle stored in SQLite. Used by NixOS preStart for zero-SSH OTA!
fn cmd_sync_bundle(args: &[String]) -> Result<()> {
    if args.len() < 3 {
        bail!("usage: sync-bundle <web_dir> <key.pem> <db.sqlite> [min_shell_version]");
    }
    let web_dir = PathBuf::from(&args[0]);
    let key_path = PathBuf::from(&args[1]);
    let db_path = PathBuf::from(&args[2]);
    let min_shell: u32 = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(1);

    let pem = std::fs::read_to_string(&key_path)?;
    let sk = signing_key_from_pem(&pem)?;
    let db = Database::open(&db_path)?;
    let latest = db.latest_bundle()?;
    let next_seq = latest.as_ref().map(|b| b.manifest_seq + 1).unwrap_or(1);
    let next_ver = format!("v{next_seq}");
    let now = Utc::now().timestamp();

    let candidate = pack_directory(&web_dir, &next_ver, next_seq, min_shell, now, &sk)?;
    if let Some(prev) = latest {
        if prev.zip_sha256 == candidate.zip_sha256 {
            println!(
                "Bundle unchanged ({} seq={}, zip_sha256={})",
                prev.version, prev.manifest_seq, prev.zip_sha256
            );
            return Ok(());
        }
    }

    db.store_bundle(&StoredBundle {
        manifest_seq: next_seq,
        version: next_ver.clone(),
        min_shell_version: min_shell,
        manifest_json: candidate.manifest_json,
        manifest_sig_b64: candidate.manifest_sig_b64,
        zip_sha256: candidate.zip_sha256.clone(),
        zip_bytes: candidate.zip_bytes,
        created_at: now,
    })?;
    println!(
        "Published updated signed bundle {next_ver} (seq={next_seq}, zip_sha256={})",
        candidate.zip_sha256
    );
    Ok(())
}

async fn cmd_serve() -> Result<()> {
    let bind: SocketAddr = std::env::var("DADBOARD_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8787".to_string())
        .parse()
        .context("parse DADBOARD_BIND")?;
    let db_path = PathBuf::from(
        std::env::var("DADBOARD_DB").unwrap_or_else(|_| "./dadboard.sqlite".to_string()),
    );
    let tablet_token = std::env::var("DADBOARD_TABLET_TOKEN")
        .unwrap_or_else(|_| "dev-tablet-token".to_string());
    let sms_token = std::env::var("DADBOARD_SMS_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let discord_webhook = std::env::var("DADBOARD_DISCORD_WEBHOOK_URL").ok();

    let db = Arc::new(Database::open(&db_path)?);
    let (ws_tx, _) = broadcast::channel::<ServerToTabletMsg>(128);
    let tunnel = TunnelHub::new(ws_tx.clone());

    // Optional loopback ADB tunnel bridged over the tablet's WebSocket (zero static IP needed!)
    let tunnel_target = if let Ok(port_str) = std::env::var("DADBOARD_ADB_TUNNEL_PORT") {
        let port: u16 = port_str.parse().context("parse DADBOARD_ADB_TUNNEL_PORT")?;
        let addr = tunnel
            .spawn_loopback_bridge(port, "altibox".to_string(), 5555)
            .await?;
        tracing::info!(%addr, "Loopback Altibox ADB tunnel listening");
        Some(addr.to_string())
    } else {
        None
    };

    let explicit_adb_target = std::env::var("DADBOARD_ADB_TARGET")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let (adb_target, required_tunnel) = match explicit_adb_target {
        Some(target) => (Some(target), None),
        None => match tunnel_target {
            Some(target) => (Some(target), Some(tunnel.clone())),
            None => (None, None),
        },
    };

    let transport: Arc<dyn AdbTransport> = match adb_target {
        Some(target) => Arc::new(CliAdbTransport {
            adb_bin: std::env::var("DADBOARD_ADB_BIN").unwrap_or_else(|_| "adb".to_string()),
            target,
            adb_home: std::env::var("DADBOARD_ADB_HOME").ok(),
            required_tunnel,
        }),
        None => Arc::new(DisabledAdbTransport),
    };
    let tv = Arc::new(TvController::new(transport).with_db(db.clone()));
    let alerts = Arc::new(Mutex::new(AlertEngine::new()));
    let alert_sink: Arc<dyn AlertSink> = Arc::new(DiscordWebhookSink::new(discord_webhook));

    let family_contacts = parse_contacts(
        &std::env::var("DADBOARD_FAMILY_CONTACTS").unwrap_or_default(),
    );
    let imap_cfg = ImapConfig::from_env();
    let digest_cfg = DigestConfig::from_env();
    let trigger_dir = std::env::var("DADBOARD_AGENT_TRIGGER_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let apk_dir = std::env::var("DADBOARD_APK_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/dadboard/apk"));
    let diag = Arc::new(DiagLog::new());

    let state = Arc::new(AppState {
        db: db.clone(),
        tv: tv.clone(),
        tunnel,
        diag: diag.clone(),
        imap: imap_cfg.clone(),
        digest: digest_cfg.clone(),
        trigger_dir: trigger_dir.clone(),
        apk_dir,
        alerts: alerts.clone(),
        alert_sink: alert_sink.clone(),
        tablet_token,
        sms_token,
        family_contacts,
        ws_tx: ws_tx.clone(),
    });

    // Recover TV volume if a previous server instance restarted mid-dictation
    {
        let tv_boot = tv.clone();
        let diag_boot = diag.clone();
        tokio::spawn(async move {
            if let Ok(Some(vol)) = tv_boot.recover_pending_voice_mute().await {
                diag_boot.push("tv", format!("startup recovered voice mute -> volume {vol}"));
            }
        });
    }

    // Background read-only Gmail IMAP poller (every 3 min; 2h dead-man alert on failure)
    if let Some(cfg) = imap_cfg {
        tracing::info!(host = %cfg.host, user = %cfg.user, "Gmail IMAP poller enabled (read-only EXAMINE)");
        let db_imap = db.clone();
        let diag_imap = diag.clone();
        let alerts_imap = alerts.clone();
        let sink_imap = alert_sink.clone();
        let ws_imap = ws_tx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(180));
            loop {
                interval.tick().await;
                let now = Utc::now().timestamp();
                match poll_imap_once(&cfg, &db_imap).await {
                    Ok(sum) => {
                        if sum.inserted > 0 {
                            diag_imap.push(
                                "imap",
                                format!(
                                    "poll ok: fetched={}, new={} (auto_approved={}, queued={})",
                                    sum.fetched, sum.inserted, sum.auto_approved, sum.queued
                                ),
                            );
                            if let Some(dir) = &trigger_dir {
                                let note = format!(
                                    "{} new email(s) arrived ({} queued for AI triage, {} auto-approved). Inspect /api/family/overview.",
                                    sum.inserted, sum.queued, sum.auto_approved
                                );
                                if let Err(err) = write_agent_trigger(dir, "new-emails", &note) {
                                    tracing::warn!(error = %err, "Failed writing agent trigger");
                                }
                            }
                        }
                        if sum.auto_approved > 0 {
                            let _ = ws_imap.send(ServerToTabletMsg::SyncNow);
                        }
                        let recovered = {
                            let mut eng = alerts_imap.lock().await;
                            eng.on_imap_ok()
                        };
                        if let Some(ev) = recovered {
                            let _ = sink_imap.send(&ev).await;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "IMAP poll failed");
                        diag_imap.push("imap", format!("poll FAILED: {err}"));
                        let alert = {
                            let mut eng = alerts_imap.lock().await;
                            eng.on_imap_error(now, err.to_string())
                        };
                        if let Some(ev) = alert {
                            let _ = sink_imap.send(&ev).await;
                        }
                    }
                }
            }
        });
    }

    // Background weekly email digest scheduler (ticks every 60s; sends once per ISO week)
    if let Some(dcfg) = digest_cfg {
        tracing::info!(
            schedule = %dcfg.schedule_label(),
            recipients = dcfg.recipients.len(),
            host = %dcfg.smtp_host,
            "Weekly email digest enabled"
        );
        let state_digest = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let now = Utc::now().timestamp();
                let digest_state = match state_digest.db.get_digest_state() {
                    Ok(st) => st,
                    Err(err) => {
                        tracing::error!(error = %err, "Failed reading digest_state; skipping weekly digest tick");
                        continue;
                    }
                };
                let Some(week_key) = due_week_key(&dcfg, now, &digest_state) else {
                    continue;
                };
                let online = state_digest.tunnel.is_tablet_connected();
                if online {
                    state_digest.notify_tablet(ServerToTabletMsg::RequestScreenshot);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                let send_ts = Utc::now().timestamp();
                match send_weekly_digest_now(
                    &dcfg,
                    &state_digest.db,
                    &state_digest.family_contacts,
                    online,
                    send_ts,
                    Some(&week_key),
                )
                .await
                {
                    Ok(rep) => {
                        if let Some(warn) = &rep.warning {
                            tracing::warn!(%week_key, %warn, "Weekly digest sent with post-DATA warning");
                            state_digest
                                .diag
                                .push("digest", format!("weekly send UNCERTAIN ({week_key}): {warn}"));
                        } else {
                            tracing::info!(
                                %week_key,
                                recipients = rep.recipient_count,
                                screenshot = rep.screenshot_attached,
                                "Weekly digest email sent"
                            );
                            state_digest.diag.push(
                                "digest",
                                format!(
                                    "weekly send ok ({week_key}): recipients={}, screenshot={}",
                                    rep.recipient_count, rep.screenshot_attached
                                ),
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, %week_key, "Weekly digest send failed");
                        state_digest
                            .diag
                            .push("digest", format!("weekly send FAILED ({week_key}): {err}"));
                    }
                }
            }
        });
    }

    // Background dead-man heartbeat watchdog (ticks every 15s)
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            let now = Utc::now().timestamp();
            let ev = {
                let mut eng = alerts.lock().await;
                eng.tick(now)
            };
            if let Some(alert) = ev {
                if let Err(err) = alert_sink.send(&alert).await {
                    tracing::error!(error = %err, "Failed sending Discord webhook alert");
                }
            }
        }
    });

    let app = build_router(state);
    tracing::info!(%bind, db = %db_path.display(), "Dadboard server listening");
    let listener = tokio::net::TcpListener::bind(bind).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

fn parse_contacts(raw: &str) -> Vec<FamilyContact> {
    raw.split(';')
        .filter_map(|entry| {
            let (name, phone) = entry.split_once('=')?;
            Some(FamilyContact {
                name: name.trim().to_string(),
                phone: phone.trim().to_string(),
            })
        })
        .collect()
}
