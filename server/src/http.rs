use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, broadcast};

use crate::alerts::{AlertEngine, AlertSink};
use crate::db::{
    AllowedSender, Birthday, ChatMessage, Database, DigestState, FamilyContact, NewBirthday,
    NewEvent, NewMessage, NewSituation, ScheduleEvent,
};
use crate::diag::{DiagEntry, DiagLog};
use crate::digest::{DigestConfig, DigestSendReport, send_weekly_digest_now};
use crate::imap::{
    ImapConfig, ImapSearchRequest, ImapSearchResponse, poll_imap_once, search_imap_emails,
};
use crate::sms::looks_like_otp;
use crate::tunnel::TunnelHub;
use crate::tv::TvController;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToTabletMsg {
    SyncNow,
    BundleAvailable { manifest_seq: u64, version: String },
    RollbackTo { version: String },
    ForceFactory,
    RequestScreenshot,
    TcpOpen { stream_id: u64, target: String, port: u16 },
    TcpData { stream_id: u64, data_b64: String },
    TcpClose { stream_id: u64 },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TabletToServerMsg {
    Heartbeat {
        active_version: Option<String>,
        active_slot: Option<String>,
        mode: Option<String>,
        battery_pct: Option<i32>,
        battery_temp_c: Option<f32>,
        blacklisted_versions: Option<Vec<String>>,
    },
    TrialBlacklisted {
        version: String,
        reason: String,
    },
    TapActivity,
    ScreenshotResult {
        jpeg_b64: Option<String>,
        paused_for_privacy: Option<bool>,
    },
    TcpOpened {
        stream_id: u64,
        resolved_ip: Option<String>,
    },
    TcpData {
        stream_id: u64,
        data_b64: String,
    },
    TcpClose {
        stream_id: u64,
        error: Option<String>,
    },
    OpsLog {
        category: String,
        message: String,
    },
}

pub struct AppState {
    pub db: Arc<Database>,
    pub tv: Arc<TvController>,
    pub tunnel: Arc<TunnelHub>,
    pub diag: Arc<DiagLog>,
    pub imap: Option<ImapConfig>,
    pub digest: Option<DigestConfig>,
    pub trigger_dir: Option<PathBuf>,
    pub apk_dir: PathBuf,
    pub alerts: Arc<Mutex<AlertEngine>>,
    pub alert_sink: Arc<dyn AlertSink>,
    pub tablet_token: String,
    pub sms_token: Option<String>,
    pub family_contacts: Vec<FamilyContact>,
    pub ws_tx: broadcast::Sender<ServerToTabletMsg>,
}

static TRIGGER_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn write_agent_trigger(dir: &StdPath, source: &str, note: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let payload = serde_json::json!({
        "source": source,
        "note": note,
    })
    .to_string();
    let ts = Utc::now().timestamp_millis();
    let seq = TRIGGER_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{source}-{ts}-{seq}.json.tmp"));
    let final_path = dir.join(format!("{source}-{ts}-{seq}.json"));
    std::fs::write(&tmp, payload)?;
    std::fs::rename(&tmp, &final_path)?;
    Ok(())
}

impl AppState {
    pub fn notify_tablet(&self, msg: ServerToTabletMsg) {
        let _ = self.ws_tx.send(msg);
    }

    pub fn emit_trigger(&self, source: &str, note: &str) {
        if let Some(dir) = &self.trigger_dir {
            if let Err(err) = write_agent_trigger(dir, source, note) {
                tracing::warn!(error = %err, %source, "Failed writing agent trigger");
            }
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        // Family curation UI (behind Caddy + Authelia in prod)
        .route("/", get(family_ui_html))
        .route("/api/family/overview", get(family_overview))
        .route("/api/family/situations", post(family_create_situation))
        .route("/api/family/situations/{id}", delete(family_delete_situation))
        .route("/api/family/events", post(family_create_event))
        .route("/api/family/events/{id}", delete(family_delete_event))
        .route("/api/family/birthdays", get(family_list_birthdays).post(family_create_birthday))
        .route("/api/family/birthdays/{id}", delete(family_delete_birthday))
        .route("/api/family/messages", post(family_create_message))
        .route("/api/family/messages/{id}", delete(family_delete_message))
        .route("/api/family/messages/{id}/approve", post(family_approve_message))
        .route("/api/family/messages/{id}/summary", post(family_update_message_summary))
        .route("/api/family/chat", get(family_list_chat))
        .route("/api/family/chat/reply", post(family_reply_chat))
        .route("/api/family/chat/{id}", delete(family_delete_chat))
        .route("/api/family/allowed-senders", post(family_add_allowed_sender))
        .route("/api/family/allowed-senders/{id}", delete(family_delete_allowed_sender))
        .route("/api/family/imap/poll", post(family_poll_imap_now))
        .route("/api/family/imap/search", post(family_search_imap))
        .route("/api/family/digest/send", post(family_send_digest_now))
        .route("/api/family/screenshot", get(family_get_screenshot))
        .route("/api/family/tablet/command", post(family_tablet_command))
        .route("/api/family/tv/tune/{channel}", post(family_tv_tune))
        .route("/api/family/tv/escape", post(family_tv_escape))
        .route("/api/family/tv/status", get(family_tv_status))
        .route("/api/family/tv/reset", post(family_tv_reset))
        .route("/api/family/tv/reboot", post(family_tv_reboot))
        .route("/api/family/diagnostics", get(family_diagnostics))
        // Tablet :ops API (per-device Bearer token)
        .route("/api/tablet/ws", get(tablet_ws_upgrade))
        .route("/api/tablet/board", get(tablet_board))
        .route("/api/tablet/manifest", get(tablet_manifest))
        .route("/api/tablet/bundles/{seq}", get(tablet_bundle_zip))
        .route("/api/tablet/apk/latest", get(tablet_apk_latest))
        .route("/api/tablet/apk/{version_code}", get(tablet_apk_download))
        .route("/api/tablet/ack/{kind}/{id}", post(tablet_ack))
        .route("/api/tablet/chat", post(tablet_send_chat))
        .route("/api/tablet/tv/tune/{channel}", post(tablet_tv_tune))
        .route("/api/tablet/tv/escape", post(tablet_tv_escape))
        .route("/api/tablet/tv/mute", post(tablet_tv_mute))
        .route("/api/tablet/tv/status", get(tablet_tv_status))
        // iPhone Shortcuts SMS ingestion (dedicated Bearer token, capped at 16 KiB)
        .route(
            "/api/ingest/sms",
            post(ingest_sms).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .with_state(state)
}

fn check_tablet_auth(headers: &HeaderMap, expected: &str) -> Result<(), StatusCode> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = auth.strip_prefix("Bearer ").unwrap_or("");
    if !expected.is_empty() && constant_time_eq(token.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn family_user(headers: &HeaderMap) -> String {
    headers
        .get("Remote-User")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Familie")
        .to_string()
}

async fn tablet_ws_upgrade(
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> Result<Response, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    Ok(ws.on_upgrade(move |socket| handle_tablet_ws(socket, state)))
}

async fn handle_tablet_ws(socket: WebSocket, state: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.ws_tx.subscribe();
    state.tunnel.set_tablet_connected(true);
    state.diag.push("ws", "Tablet :ops WebSocket connected");

    // Automatically notify tablet of latest signed bundle right on connect so
    // `deploy --mode switch tsugumi` hot-updates the wall UI with zero manual push!
    if let Ok(Some(latest)) = state.db.latest_bundle() {
        let _ = state.ws_tx.send(ServerToTabletMsg::BundleAvailable {
            manifest_seq: latest.manifest_seq,
            version: latest.version,
        });
    }

    // If a previous server instance restarted mid-dictation while the tunnel was offline,
    // restore the persisted TV volume as soon as the tablet WebSocket reconnects.
    {
        let tv_rec = state.tv.clone();
        let diag_rec = state.diag.clone();
        tokio::spawn(async move {
            if let Ok(Some(vol)) = tv_rec.recover_pending_voice_mute().await {
                diag_rec.push("tv", format!("ws-connect recovered voice mute -> volume {vol}"));
            }
        });
    }

    let send_task = tokio::spawn(async move {
        while let Ok(cmd) = rx.recv().await {
            if let Ok(json) = serde_json::to_string(&cmd) {
                if sender.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if let Message::Text(text) = msg {
            if let Ok(parsed) = serde_json::from_str::<TabletToServerMsg>(&text) {
                let now = Utc::now().timestamp();
                match parsed {
                    TabletToServerMsg::Heartbeat {
                        active_version,
                        active_slot,
                        mode,
                        battery_pct,
                        battery_temp_c,
                        blacklisted_versions,
                    } => {
                        let _ = state.db.record_telemetry(
                            now,
                            active_version.as_deref(),
                            active_slot.as_deref(),
                            mode.as_deref(),
                            battery_pct,
                            battery_temp_c,
                            blacklisted_versions.as_deref(),
                        );
                        let recovered = {
                            let mut eng = state.alerts.lock().await;
                            eng.on_heartbeat(now)
                        };
                        if let Some(ev) = recovered {
                            let _ = state.alert_sink.send(&ev).await;
                        }
                    }
                    TabletToServerMsg::TrialBlacklisted { version, reason } => {
                        state.diag.push("ota", format!("Trial bundle {version} rolled back & blacklisted: {reason}"));
                        let ev = {
                            let mut eng = state.alerts.lock().await;
                            eng.on_trial_blacklisted(version, reason)
                        };
                        let _ = state.alert_sink.send(&ev).await;
                    }
                    TabletToServerMsg::TapActivity => {
                        let _ = state.db.record_tap_activity(now);
                    }
                    TabletToServerMsg::ScreenshotResult {
                        jpeg_b64,
                        paused_for_privacy,
                    } => {
                        if paused_for_privacy == Some(true) {
                            tracing::info!("Tablet paused PixelCopy for privacy (PIN/Wi-Fi screen)");
                        } else if let Some(b64) = jpeg_b64 {
                            if let Ok(bytes) = B64.decode(b64.trim()) {
                                let _ = state.db.save_screenshot(now, &bytes);
                            }
                        }
                    }
                    TabletToServerMsg::TcpOpened { stream_id, resolved_ip } => {
                        state.diag.push(
                            "tunnel",
                            format!(
                                "stream #{stream_id} opened -> {}",
                                resolved_ip.as_deref().unwrap_or("unknown")
                            ),
                        );
                        state.tunnel.on_tablet_opened(stream_id, resolved_ip).await;
                    }
                    TabletToServerMsg::TcpData { stream_id, data_b64 } => {
                        state.tunnel.on_tablet_data(stream_id, &data_b64).await;
                    }
                    TabletToServerMsg::TcpClose { stream_id, error } => {
                        if let Some(err) = &error {
                            state.diag.push("tunnel", format!("stream #{stream_id} closed with error: {err}"));
                        }
                        state.tunnel.on_tablet_close(stream_id, error).await;
                    }
                    TabletToServerMsg::OpsLog { category, message } => {
                        let cat: String = category.chars().take(32).collect();
                        let msg: String = message.chars().take(400).collect();
                        state.diag.push(
                            if cat.is_empty() { "ops" } else { cat.as_str() },
                            msg,
                        );
                    }
                }
            }
        }
    }

    send_task.abort();
    state.tunnel.close_all_streams().await;
    state.diag.push("ws", "Tablet :ops WebSocket disconnected");
}

async fn tablet_board(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::db::BoardSnapshot>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let now = Utc::now().timestamp();
    let snap = state
        .db
        .board_snapshot(now, state.family_contacts.clone())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(snap))
}

#[derive(Serialize)]
struct ManifestResponse {
    manifest_seq: u64,
    version: String,
    min_shell_version: u32,
    manifest_json: String,
    manifest_sig_b64: String,
    zip_sha256: String,
    zip_url: String,
}

async fn tablet_manifest(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Json<ManifestResponse>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let bundle = state
        .db
        .latest_bundle()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(ManifestResponse {
        manifest_seq: bundle.manifest_seq,
        version: bundle.version,
        min_shell_version: bundle.min_shell_version,
        manifest_json: bundle.manifest_json,
        manifest_sig_b64: bundle.manifest_sig_b64,
        zip_sha256: bundle.zip_sha256,
        zip_url: format!("/api/tablet/bundles/{}", bundle.manifest_seq),
    }))
}

async fn tablet_bundle_zip(
    headers: HeaderMap,
    Path(seq): Path<u64>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let bundle = state
        .db
        .get_bundle_by_seq(seq)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok((
        [(header::CONTENT_TYPE, "application/zip")],
        bundle.zip_bytes,
    )
        .into_response())
}

#[derive(Serialize)]
struct LatestApkResp {
    version_code: u64,
}

async fn tablet_apk_latest(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Json<LatestApkResp>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let entries = std::fs::read_dir(&state.apk_dir).map_err(|_| StatusCode::NOT_FOUND)?;
    let mut best: Option<u64> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(stem) = name_str.strip_suffix(".apk") else {
            continue;
        };
        let Ok(code) = stem.parse::<u64>() else {
            continue;
        };
        if code == 0 || name_str != format!("{code}.apk") {
            continue;
        }
        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            best = Some(best.map_or(code, |prev| prev.max(code)));
        }
    }
    let version_code = best.ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(LatestApkResp { version_code }))
}

async fn tablet_apk_download(
    headers: HeaderMap,
    Path(version_code): Path<u64>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    if version_code == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    let apk_path = state.apk_dir.join(format!("{version_code}.apk"));
    let bytes = std::fs::read(&apk_path).map_err(|_| StatusCode::NOT_FOUND)?;
    Ok((
        [(header::CONTENT_TYPE, "application/vnd.android.package-archive")],
        bytes,
    )
        .into_response())
}

async fn tablet_ack(
    headers: HeaderMap,
    Path((kind, id)): Path<(String, i64)>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let now = Utc::now().timestamp();
    let updated = state
        .db
        .ack_item(&kind, id, now)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if updated {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::OK)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn tablet_tv_tune(
    headers: HeaderMap,
    Path(channel): Path<u16>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::tv::TvStatus>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let _ = state.db.record_tap_activity(Utc::now().timestamp());
    let t0 = std::time::Instant::now();
    match state.tv.tune_channel(channel).await {
        Ok(status) => {
            state.diag.push(
                "tv",
                format!("tablet tune ch {channel} -> {:?} ({}ms)", status, t0.elapsed().as_millis()),
            );
            Ok(Json(status))
        }
        Err(e) if e.to_string().contains("tv_busy") => {
            state.diag.push("tv", format!("tablet tune ch {channel} -> busy/debounced"));
            Err(StatusCode::TOO_MANY_REQUESTS)
        }
        Err(e) => {
            state.diag.push(
                "tv",
                format!("tablet tune ch {channel} FAILED ({}ms): {e}", t0.elapsed().as_millis()),
            );
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

async fn tablet_tv_escape(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::tv::TvStatus>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    let _ = state.db.record_tap_activity(Utc::now().timestamp());
    let t0 = std::time::Instant::now();
    match state.tv.back_to_live_tv().await {
        Ok(status) => {
            state.diag.push(
                "tv",
                format!("tablet escape -> {:?} ({}ms)", status, t0.elapsed().as_millis()),
            );
            Ok(Json(status))
        }
        Err(e) if e.to_string().contains("tv_busy") => Err(StatusCode::TOO_MANY_REQUESTS),
        Err(e) => {
            state.diag.push(
                "tv",
                format!("tablet escape FAILED ({}ms): {e}", t0.elapsed().as_millis()),
            );
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

async fn tablet_tv_status(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::tv::TvStatus>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    Ok(Json(state.tv.status().await))
}

#[derive(Deserialize)]
struct TabletChatReq {
    text: String,
}

async fn tablet_send_chat(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<TabletChatReq>,
) -> Result<Json<ChatMessage>, (StatusCode, String)> {
    check_tablet_auth(&headers, &state.tablet_token)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let trimmed = req.text.trim();
    if trimmed.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty chat message".to_string()));
    }
    if trimmed.chars().count() > 2000 {
        return Err((StatusCode::BAD_REQUEST, "chat message too long".to_string()));
    }
    let now = Utc::now().timestamp();
    let _ = state.db.record_tap_activity(now);
    let msg = state
        .db
        .create_chat_message("dad", trimmed, now)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state.notify_tablet(ServerToTabletMsg::SyncNow);
    state.diag.push(
        "chat",
        format!("tablet chat #{} received ({} chars)", msg.id, trimmed.chars().count()),
    );
    let note = format!(
        "New tablet chat message #{} from Dad. Inspect GET /api/family/chat and reply via POST /api/family/chat/reply.",
        msg.id
    );
    state.emit_trigger("tablet-chat", &note);
    Ok(Json(msg))
}

#[derive(Deserialize)]
struct TvMuteReq {
    muted: bool,
}

#[derive(Serialize)]
struct TvMuteResp {
    muted: bool,
}

async fn tablet_tv_mute(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<TvMuteReq>,
) -> Result<Json<TvMuteResp>, StatusCode> {
    check_tablet_auth(&headers, &state.tablet_token)?;
    match state.tv.set_voice_mute(req.muted).await {
        Ok(muted) => {
            state.diag.push("tv", format!("voice mute -> {muted}"));
            Ok(Json(TvMuteResp { muted }))
        }
        Err(e) => {
            state.diag.push("tv", format!("voice mute({}) failed: {e}", req.muted));
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

#[derive(Deserialize)]
struct SmsIngestReq {
    #[serde(default)]
    sender: Option<String>,
    #[serde(alias = "message", alias = "body")]
    text: String,
    #[serde(default)]
    received_at: Option<i64>,
}

#[derive(Serialize)]
struct SmsIngestResp {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
}

async fn ingest_sms(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SmsIngestReq>,
) -> Result<Json<SmsIngestResp>, (StatusCode, String)> {
    let expected = state.sms_token.as_deref().unwrap_or("");
    check_tablet_auth(&headers, expected).map_err(|s| (s, "unauthorized".to_string()))?;

    let text = req.text.trim();
    if text.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty sms text".to_string()));
    }
    if text.chars().count() > 4000 {
        return Err((StatusCode::BAD_REQUEST, "sms text too long".to_string()));
    }

    let sender_trimmed = req.sender.as_deref().unwrap_or("").trim();
    let sender: String = if sender_trimmed.is_empty() {
        "Ukjent avsender".to_string()
    } else {
        sender_trimmed.chars().take(200).collect()
    };

    if looks_like_otp(&sender, text) {
        state.diag.push("sms", "ignored OTP/auth SMS");
        return Ok(Json(SmsIngestResp {
            status: "ignored_otp",
            id: None,
        }));
    }

    let now = Utc::now().timestamp();
    let received_at = req
        .received_at
        .filter(|&ts| (ts - now).abs() <= 86_400)
        .unwrap_or(now);

    match state
        .db
        .ingest_sms_if_new(&sender, text, received_at)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        None => {
            state.diag.push("sms", "ignored duplicate SMS");
            Ok(Json(SmsIngestResp {
                status: "duplicate",
                id: None,
            }))
        }
        Some(msg) => {
            state.diag.push(
                "sms",
                format!("queued SMS #{} ({} chars)", msg.id, text.chars().count()),
            );
            let note = format!(
                "New SMS #{} arrived and was queued for AI triage (approved = false). Inspect /api/family/overview.",
                msg.id
            );
            state.emit_trigger("new-sms", &note);
            Ok(Json(SmsIngestResp {
                status: "queued",
                id: Some(msg.id),
            }))
        }
    }
}

#[derive(Serialize)]
struct FamilyChatResp {
    messages: Vec<ChatMessage>,
    awaiting_reply: bool,
}

async fn family_list_chat(State(state): State<Arc<AppState>>) -> Result<Json<FamilyChatResp>, StatusCode> {
    let messages = state
        .db
        .list_chat_messages(50)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let awaiting_reply = messages.first().is_some_and(|m| m.sender == "dad");
    Ok(Json(FamilyChatResp {
        messages,
        awaiting_reply,
    }))
}

#[derive(Deserialize)]
struct ChatReplyReq {
    body: String,
}

async fn family_reply_chat(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChatReplyReq>,
) -> Result<Json<ChatMessage>, (StatusCode, String)> {
    let now = Utc::now().timestamp();
    let msg = state
        .db
        .create_chat_message("assistant", &req.body, now)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state.notify_tablet(ServerToTabletMsg::SyncNow);
    state
        .diag
        .push("chat", format!("assistant reply #{} sent", msg.id));
    Ok(Json(msg))
}

async fn family_delete_chat(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let deleted = state
        .db
        .delete_chat_message(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if deleted {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

// --- Family Curation API ---

#[derive(Serialize)]
struct FamilyOverview {
    board: crate::db::BoardSnapshot,
    all_situations: Vec<crate::db::Situation>,
    all_events: Vec<ScheduleEvent>,
    all_birthdays: Vec<Birthday>,
    all_messages: Vec<crate::db::BoardMessage>,
    allowed_senders: Vec<AllowedSender>,
    imap_configured: bool,
    sms_configured: bool,
    digest_configured: bool,
    digest_schedule: Option<String>,
    digest_state: DigestState,
    telemetry: crate::db::TabletTelemetry,
    tv_status: crate::tv::TvStatus,
}

async fn family_overview(State(state): State<Arc<AppState>>) -> Result<Json<FamilyOverview>, StatusCode> {
    let now = Utc::now().timestamp();
    let board = state
        .db
        .board_snapshot(now, state.family_contacts.clone())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let all_situations = state
        .db
        .list_all_situations()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let all_events = state
        .db
        .list_all_events()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let all_birthdays = state
        .db
        .list_all_birthdays()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let all_messages = state
        .db
        .list_all_messages()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let allowed_senders = state
        .db
        .list_allowed_senders()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let telemetry = state
        .db
        .get_telemetry()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let digest_state = state
        .db
        .get_digest_state()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tv_status = state.tv.status().await;

    Ok(Json(FamilyOverview {
        board,
        all_situations,
        all_events,
        all_birthdays,
        all_messages,
        allowed_senders,
        imap_configured: state.imap.is_some(),
        sms_configured: state.sms_token.is_some(),
        digest_configured: state.digest.is_some(),
        digest_schedule: state.digest.as_ref().map(|d| d.schedule_label()),
        digest_state,
        telemetry,
        tv_status,
    }))
}

#[derive(Deserialize)]
struct CreateSituationReq {
    title: String,
    status_badge: String,
    reassurance: String,
    expires_at: i64,
    #[serde(default)]
    priority: i64,
}

async fn family_create_situation(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSituationReq>,
) -> Result<Json<crate::db::Situation>, (StatusCode, String)> {
    let now = Utc::now().timestamp();
    let created = state
        .db
        .create_situation(
            &NewSituation {
                title: req.title,
                status_badge: req.status_badge,
                reassurance: req.reassurance,
                expires_at: req.expires_at,
                created_by: family_user(&headers),
                priority: req.priority,
            },
            now,
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state.notify_tablet(ServerToTabletMsg::SyncNow);
    Ok(Json(created))
}

async fn family_delete_situation(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let deleted = state
        .db
        .delete_situation(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if deleted {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize)]
struct CreateEventReq {
    title: String,
    starts_at: i64,
    ends_at: Option<i64>,
    notes: String,
}

async fn family_create_event(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateEventReq>,
) -> Result<Json<crate::db::ScheduleEvent>, (StatusCode, String)> {
    let now = Utc::now().timestamp();
    let ev = state
        .db
        .create_event(
            &NewEvent {
                title: req.title,
                starts_at: req.starts_at,
                ends_at: req.ends_at,
                notes: req.notes,
                created_by: family_user(&headers),
            },
            now,
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state.notify_tablet(ServerToTabletMsg::SyncNow);
    Ok(Json(ev))
}

async fn family_delete_event(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let deleted = state
        .db
        .delete_event(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if deleted {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize)]
struct CreateBirthdayReq {
    name: String,
    month: u32,
    day: u32,
    #[serde(default)]
    birth_year: Option<i32>,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    is_self: bool,
}

async fn family_list_birthdays(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Birthday>>, StatusCode> {
    let list = state
        .db
        .list_all_birthdays()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(list))
}

async fn family_create_birthday(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateBirthdayReq>,
) -> Result<Json<Birthday>, (StatusCode, String)> {
    let now = Utc::now().timestamp();
    let bday = state
        .db
        .create_birthday(
            &NewBirthday {
                name: req.name,
                month: req.month,
                day: req.day,
                birth_year: req.birth_year,
                notes: req.notes,
                is_self: req.is_self,
                created_by: family_user(&headers),
            },
            now,
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state.notify_tablet(ServerToTabletMsg::SyncNow);
    Ok(Json(bday))
}

async fn family_delete_birthday(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let deleted = state
        .db
        .delete_birthday(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if deleted {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn family_send_digest_now(
    State(state): State<Arc<AppState>>,
) -> Result<Json<DigestSendReport>, (StatusCode, String)> {
    let Some(cfg) = &state.digest else {
        return Err((
            StatusCode::BAD_REQUEST,
            "Weekly email digest is not configured (set DADBOARD_DIGEST_TO and SMTP/IMAP credentials)"
                .to_string(),
        ));
    };
    let online = state.tunnel.is_tablet_connected();
    if online {
        state.notify_tablet(ServerToTabletMsg::RequestScreenshot);
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
    let now = Utc::now().timestamp();
    let report = send_weekly_digest_now(
        cfg,
        &state.db,
        &state.family_contacts,
        online,
        now,
        None,
    )
    .await
    .map_err(|e| {
        state.diag.push("digest", format!("manual send FAILED: {e}"));
        (StatusCode::BAD_GATEWAY, format!("Digest send failed: {e}"))
    })?;
    state.diag.push(
        "digest",
        format!(
            "manual send ok: recipients={}, screenshot={}",
            report.recipient_count, report.screenshot_attached
        ),
    );
    Ok(Json(report))
}

async fn family_create_message(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NewMessage>,
) -> Result<Json<crate::db::BoardMessage>, (StatusCode, String)> {
    let msg = state
        .db
        .create_message(&req)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    if msg.approved {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
    }
    Ok(Json(msg))
}

#[derive(Deserialize)]
struct ApproveReq {
    approved: bool,
}

async fn family_approve_message(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApproveReq>,
) -> Result<StatusCode, StatusCode> {
    let ok = state
        .db
        .set_message_approved(id, req.approved)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if ok {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::OK)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize)]
struct SummaryReq {
    summary: String,
}

async fn family_update_message_summary(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SummaryReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let ok = state
        .db
        .update_message_summary(id, &req.summary)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    if ok {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "not found".into()))
    }
}

async fn family_delete_message(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let ok = state
        .db
        .delete_message(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if ok {
        state.notify_tablet(ServerToTabletMsg::SyncNow);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize)]
struct AllowedSenderReq {
    pattern: String,
    #[serde(default)]
    label: String,
}

async fn family_add_allowed_sender(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AllowedSenderReq>,
) -> Result<Json<AllowedSender>, (StatusCode, String)> {
    let now = Utc::now().timestamp();
    let row = state
        .db
        .add_allowed_sender(&req.pattern, &req.label, &family_user(&headers), now)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(row))
}

async fn family_delete_allowed_sender(
    Path(id): Path<i64>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, StatusCode> {
    let ok = state
        .db
        .delete_allowed_sender(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if ok { Ok(StatusCode::NO_CONTENT) } else { Err(StatusCode::NOT_FOUND) }
}

async fn family_poll_imap_now(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let Some(cfg) = state.imap.as_ref() else {
        return Err((StatusCode::BAD_REQUEST, "IMAP er ikke konfigurert i dadboard.env ennå".into()));
    };
    match poll_imap_once(cfg, &state.db).await {
        Ok(sum) => {
            state.diag.push(
                "imap",
                format!(
                    "manual poll ok: fetched={}, new={} (auto_approved={}, queued={})",
                    sum.fetched, sum.inserted, sum.auto_approved, sum.queued
                ),
            );
            if sum.auto_approved > 0 {
                state.notify_tablet(ServerToTabletMsg::SyncNow);
            }
            let recovered = {
                let mut eng = state.alerts.lock().await;
                eng.on_imap_ok()
            };
            if let Some(ev) = recovered {
                let _ = state.alert_sink.send(&ev).await;
            }
            Ok(Json(serde_json::json!({
                "fetched": sum.fetched,
                "inserted": sum.inserted,
                "auto_approved": sum.auto_approved,
                "queued": sum.queued,
            })))
        }
        Err(err) => {
            state.diag.push("imap", format!("manual poll FAILED: {err}"));
            Err((StatusCode::BAD_GATEWAY, err.to_string()))
        }
    }
}

async fn family_search_imap(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImapSearchRequest>,
) -> Result<Json<ImapSearchResponse>, (StatusCode, String)> {
    let Some(cfg) = state.imap.as_ref() else {
        return Err((
            StatusCode::BAD_REQUEST,
            "IMAP er ikke konfigurert i dadboard.env ennå".into(),
        ));
    };
    match search_imap_emails(cfg, &req).await {
        Ok(resp) => {
            state.diag.push(
                "imap",
                format!(
                    "search ok: mailbox={}, total_matches={}, returned={}",
                    resp.mailbox,
                    resp.total_matches,
                    resp.emails.len()
                ),
            );
            Ok(Json(resp))
        }
        Err(err) => {
            state.diag.push("imap", format!("search FAILED: {err}"));
            Err((StatusCode::BAD_GATEWAY, err.to_string()))
        }
    }
}

async fn family_get_screenshot(State(state): State<Arc<AppState>>) -> Result<Response, StatusCode> {
    let Some((_, bytes)) = state
        .db
        .get_screenshot()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    Ok(([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response())
}

async fn family_tablet_command(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<ServerToTabletMsg>,
) -> StatusCode {
    state.notify_tablet(cmd);
    StatusCode::ACCEPTED
}

async fn family_tv_tune(
    Path(channel): Path<u16>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::tv::TvStatus>, StatusCode> {
    let t0 = std::time::Instant::now();
    match state.tv.tune_channel(channel).await {
        Ok(st) => {
            state.diag.push("tv", format!("family tune ch {channel} -> {:?} ({}ms)", st, t0.elapsed().as_millis()));
            Ok(Json(st))
        }
        Err(e) if e.to_string().contains("tv_busy") => Err(StatusCode::TOO_MANY_REQUESTS),
        Err(e) => {
            state.diag.push("tv", format!("family tune ch {channel} FAILED ({}ms): {e}", t0.elapsed().as_millis()));
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

async fn family_tv_escape(
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::tv::TvStatus>, StatusCode> {
    let t0 = std::time::Instant::now();
    match state.tv.back_to_live_tv().await {
        Ok(st) => {
            state.diag.push("tv", format!("family escape -> {:?} ({}ms)", st, t0.elapsed().as_millis()));
            Ok(Json(st))
        }
        Err(e) if e.to_string().contains("tv_busy") => Err(StatusCode::TOO_MANY_REQUESTS),
        Err(e) => {
            state.diag.push("tv", format!("family escape FAILED ({}ms): {e}", t0.elapsed().as_millis()));
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

async fn family_tv_status(State(state): State<Arc<AppState>>) -> Json<crate::tv::TvStatus> {
    let t0 = std::time::Instant::now();
    let st = state.tv.status().await;
    state.diag.push("tv", format!("status -> {:?} ({}ms)", st, t0.elapsed().as_millis()));
    Json(st)
}

async fn family_tv_reset(State(state): State<Arc<AppState>>) -> StatusCode {
    state.diag.push("tv", "Manual ADB tunnel reset requested");
    let _ = state.tv.reset_connection().await;
    StatusCode::OK
}

async fn family_tv_reboot(State(state): State<Arc<AppState>>) -> Result<StatusCode, StatusCode> {
    state.diag.push("tv", "Remote Altibox `adb reboot` requested");
    state.tv.reboot().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize)]
struct DiagnosticsResponse {
    tablet_ws_connected: bool,
    last_resolved_altibox_ip: Option<String>,
    latest_bundle_version: Option<String>,
    latest_bundle_seq: Option<u64>,
    entries: Vec<DiagEntry>,
}

async fn family_diagnostics(State(state): State<Arc<AppState>>) -> Json<DiagnosticsResponse> {
    let latest = state.db.latest_bundle().ok().flatten();
    Json(DiagnosticsResponse {
        tablet_ws_connected: state.tunnel.is_tablet_connected(),
        last_resolved_altibox_ip: state.tunnel.last_resolved_ip().await,
        latest_bundle_version: latest.as_ref().map(|b| b.version.clone()),
        latest_bundle_seq: latest.as_ref().map(|b| b.manifest_seq),
        entries: state.diag.recent(),
    })
}

async fn family_ui_html() -> impl IntoResponse {
    (
        [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
        Html(include_str!("family_ui.html")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{AlertEvent, AlertSink};
    use crate::bundle::{generate_signing_key, pack_and_sign_bundle};
    use crate::db::StoredBundle;
    use crate::tv::DisabledAdbTransport;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use std::collections::BTreeMap;
    use tower::ServiceExt;

    struct RecordingSink(Mutex<Vec<AlertEvent>>);

    #[async_trait]
    impl AlertSink for RecordingSink {
        async fn send(&self, event: &AlertEvent) -> anyhow::Result<()> {
            self.0.lock().await.push(event.clone());
            Ok(())
        }
    }

    fn test_app() -> (Router, Arc<AppState>, Arc<RecordingSink>) {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let (ws_tx, _) = broadcast::channel(32);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let state = Arc::new(AppState {
            db,
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: None,
            apk_dir: PathBuf::from("/nonexistent-dadboard-apk-test-dir"),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink.clone(),
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: Some("super-secret-sms-token".into()),
            family_contacts: vec![],
            ws_tx,
        });
        (build_router(state.clone()), state, sink)
    }

    #[tokio::test]
    async fn tablet_endpoints_require_valid_bearer_token() {
        let (app, _, _) = test_app();

        // Missing auth -> 401
        let resp = app
            .clone()
            .oneshot(Request::get("/api/tablet/board").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Wrong token -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/board")
                    .header(header::AUTHORIZATION, "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Valid token -> 200
        let resp = app
            .oneshot(
                Request::get("/api/tablet/board")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn family_creates_situation_and_tablet_receives_and_acks_it() {
        let (app, _, _) = test_app();
        let future = Utc::now().timestamp() + 86_400;

        let create_body = serde_json::json!({
            "title": "Oslo-tur 28. des",
            "status_badge": "✓ Billett er allerede kjøpt",
            "reassurance": "Kjøpt av Søster. Alt er ordnet.",
            "expires_at": future
        });
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/family/situations")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("Remote-User", "Svein")
                    .body(Body::from(create_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Tablet fetches board
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/board")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let snap: crate::db::BoardSnapshot = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(snap.situations.len(), 1);
        let sit_id = snap.situations[0].id;
        assert_eq!(snap.situations[0].acked_at, None);

        // Dad taps "Fint, har sett det"
        let ack_resp = app
            .oneshot(
                Request::post(format!("/api/tablet/ack/situation/{sit_id}"))
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ack_resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn tablet_downloads_latest_signed_bundle() {
        let (app, state, _) = test_app();
        let sk = generate_signing_key();
        let files = BTreeMap::from([("index.html".into(), b"<h1>Hei</h1>".to_vec())]);
        let signed = pack_and_sign_bundle(&files, "v1", 1, 1, 1766500000, &sk).unwrap();
        state
            .db
            .store_bundle(&StoredBundle {
                manifest_seq: 1,
                version: "v1".into(),
                min_shell_version: 1,
                manifest_json: signed.manifest_json.clone(),
                manifest_sig_b64: signed.manifest_sig_b64.clone(),
                zip_sha256: signed.zip_sha256.clone(),
                zip_bytes: signed.zip_bytes.clone(),
                created_at: 1766500000,
            })
            .unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/manifest")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let zip_resp = app
            .oneshot(
                Request::get("/api/tablet/bundles/1")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(zip_resp.status(), StatusCode::OK);
        let zip_bytes = axum::body::to_bytes(zip_resp.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(zip_bytes.as_ref(), signed.zip_bytes.as_slice());
    }

    #[tokio::test]
    async fn imap_search_returns_bad_request_when_imap_not_configured() {
        let (app, _, _) = test_app();
        let resp = app
            .oneshot(
                Request::post("/api/family/imap/search")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"query":"ZQQOXM"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn family_ui_avoids_unescaped_json_in_inline_handlers() {
        let (app, _, _) = test_app();
        let resp = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(
            !html.contains("JSON.stringify(m.summary)"),
            "family UI must not interpolate unescaped JSON into onclick attributes"
        );
        assert!(
            !html.contains("JSON.stringify(rawEmail)"),
            "family UI must not interpolate unescaped rawEmail into onclick attributes"
        );
        assert!(html.contains("escapeHtml(m.summary)"));
        assert!(html.contains("escapeHtml(m.sender)"));
        assert!(html.contains("escapeHtml(m.kind)"));
        assert!(html.contains("escapeHtml(c.body)"));
    }

    #[tokio::test]
    async fn tablet_chat_roundtrip_writes_trigger_and_updates_board_snapshot() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "dadboard-chat-trigger-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let (ws_tx, _) = broadcast::channel(16);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let state = Arc::new(AppState {
            db,
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: Some(tmp_dir.clone()),
            apk_dir: PathBuf::from("/nonexistent-dadboard-apk-test-dir"),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink,
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: Some("super-secret-sms-token".into()),
            family_contacts: vec![],
            ws_tx,
        });
        let app = build_router(state);

        // Unauthorized tablet chat -> 401
        let unauth = app
            .clone()
            .oneshot(
                Request::post("/api/tablet/chat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"text":"Hei"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Valid tablet chat -> 200 + writes tablet-chat trigger without leaking body text
        let send_resp = app
            .clone()
            .oneshot(
                Request::post("/api/tablet/chat")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"text":"Legg inn tannlege torsdag kl. 14"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(send_resp.status(), StatusCode::OK);

        let entries: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
        let trig_json = std::fs::read_to_string(entries[0].path()).unwrap();
        assert!(trig_json.contains(r#""source":"tablet-chat""#));
        assert!(
            !trig_json.contains("tannlege"),
            "trigger spool note must not contain private chat text"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);

        // GET /api/family/chat shows awaiting_reply = true
        let list_resp = app
            .clone()
            .oneshot(Request::get("/api/family/chat").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_bytes = axum::body::to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap();
        let list_val: serde_json::Value = serde_json::from_slice(&list_bytes).unwrap();
        assert_eq!(list_val["awaiting_reply"], true);
        assert_eq!(list_val["messages"][0]["sender"], "dad");

        // Assistant replies via POST /api/family/chat/reply
        let reply_resp = app
            .clone()
            .oneshot(
                Request::post("/api/family/chat/reply")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"body":"Det er ordnet! Tannlege torsdag kl. 14 er lagt i kalenderen."}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply_resp.status(), StatusCode::OK);

        // Board snapshot includes newest-first chat_messages
        let board_resp = app
            .oneshot(
                Request::get("/api/tablet/board")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(board_resp.status(), StatusCode::OK);
        let board_bytes = axum::body::to_bytes(board_resp.into_body(), 1024 * 1024).await.unwrap();
        let snap: crate::db::BoardSnapshot = serde_json::from_slice(&board_bytes).unwrap();
        assert_eq!(snap.chat_messages.len(), 2);
        assert_eq!(snap.chat_messages[0].sender, "assistant");
        assert_eq!(snap.chat_messages[1].sender, "dad");
    }

    #[tokio::test]
    async fn tablet_apk_endpoints_require_auth_and_serve_highest_version_code() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "dadboard-apk-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let (ws_tx, _) = broadcast::channel(16);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let state = Arc::new(AppState {
            db,
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: None,
            apk_dir: tmp_dir.clone(),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink,
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: Some("super-secret-sms-token".into()),
            family_contacts: vec![],
            ws_tx,
        });
        let app = build_router(state);

        // Unauthorized -> 401
        let unauth = app
            .clone()
            .oneshot(Request::get("/api/tablet/apk/latest").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Empty directory -> 404
        let empty = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/apk/latest")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::NOT_FOUND);

        // Populate 3.apk, 5.apk, and non-matching files
        std::fs::write(tmp_dir.join("3.apk"), b"apk-v3").unwrap();
        std::fs::write(tmp_dir.join("5.apk"), b"apk-v5-bytes").unwrap();
        std::fs::write(tmp_dir.join("99.apk.tmp"), b"ignore").unwrap();
        std::fs::write(tmp_dir.join("latest.apk"), b"ignore").unwrap();
        std::fs::write(tmp_dir.join("0.apk"), b"ignore").unwrap();

        let latest = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/apk/latest")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(latest.status(), StatusCode::OK);
        let latest_bytes = axum::body::to_bytes(latest.into_body(), 1024 * 1024).await.unwrap();
        let latest_json: serde_json::Value = serde_json::from_slice(&latest_bytes).unwrap();
        assert_eq!(latest_json["version_code"], 5);

        // Download 5.apk
        let dl = app
            .clone()
            .oneshot(
                Request::get("/api/tablet/apk/5")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dl.status(), StatusCode::OK);
        assert_eq!(
            dl.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/vnd.android.package-archive")
        );
        let dl_bytes = axum::body::to_bytes(dl.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(dl_bytes.as_ref(), b"apk-v5-bytes");

        // Missing version -> 404
        let missing = app
            .oneshot(
                Request::get("/api/tablet/apk/99")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn sms_ingest_enforces_token_filters_otps_dedups_and_emits_trigger() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "dadboard-sms-trigger-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let (ws_tx, _) = broadcast::channel(16);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let state = Arc::new(AppState {
            db: db.clone(),
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: Some(tmp_dir.clone()),
            apk_dir: PathBuf::from("/nonexistent-dadboard-apk-test-dir"),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink,
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: Some("super-secret-sms-token".into()),
            family_contacts: vec![],
            ws_tx,
        });
        let app = build_router(state.clone());

        // 1. Tablet token must NOT work on SMS ingest endpoint (separate secret!)
        let wrong_tok = app
            .clone()
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer super-secret-tablet-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"sender":"Posten","text":"Pakke klar"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong_tok.status(), StatusCode::UNAUTHORIZED);

        // 2. OTP / BankID SMS returns 200 ignored_otp, writes nothing to DB, and emits no trigger
        let otp_resp = app
            .clone()
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer super-secret-sms-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"sender":"BankID","text":"Din engangskode er 482910. Ikke del koden."}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(otp_resp.status(), StatusCode::OK);
        let otp_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(otp_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(otp_json["status"], "ignored_otp");
        assert!(db.list_all_messages().unwrap().is_empty());
        assert!(!tmp_dir.exists(), "OTP must not emit a trigger");

        // 3. Normal SMS is queued unapproved + emits new-sms trigger without private text leak
        let ok_resp = app
            .clone()
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer super-secret-sms-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"sender":"Posten","text":"Pakken din er klar på Coop Extra. Hentekode: 4829."}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(ok_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ok_json["status"], "queued");
        let msg_id = ok_json["id"].as_i64().unwrap();

        let all_msgs = db.list_all_messages().unwrap();
        assert_eq!(all_msgs.len(), 1);
        assert_eq!(all_msgs[0].id, msg_id);
        assert_eq!(all_msgs[0].kind, "sms");
        assert!(!all_msgs[0].approved);

        // Unapproved SMS never leaks onto board snapshot
        let snap = db.board_snapshot(Utc::now().timestamp(), vec![]).unwrap();
        assert!(snap.messages.is_empty());

        let entries: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
        let trig_json = std::fs::read_to_string(entries[0].path()).unwrap();
        assert!(trig_json.contains(r#""source":"new-sms""#));
        assert!(
            !trig_json.contains("Coop Extra") && !trig_json.contains("4829"),
            "trigger spool note must not contain private SMS text"
        );

        // 4. Immediate duplicate is ignored without adding a second row or trigger
        let dup_resp = app
            .clone()
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer super-secret-sms-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"sender":"Posten","text":"Pakken din er klar på Coop Extra. Hentekode: 4829."}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dup_resp.status(), StatusCode::OK);
        let dup_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(dup_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(dup_json["status"], "duplicate");
        assert_eq!(db.list_all_messages().unwrap().len(), 1);

        // 5. Explicit JSON `"sender": null` falls back to "Ukjent avsender" instead of 422
        let null_sender = app
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer super-secret-sms-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"sender":null,"text":"Bussen er fem minutter forsinket."}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(null_sender.status(), StatusCode::OK);
        let msgs = db.list_all_messages().unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().any(|m| m.sender == "Ukjent avsender"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn sms_ingest_fails_closed_when_token_unconfigured() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let (ws_tx, _) = broadcast::channel(16);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let state = Arc::new(AppState {
            db,
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: None,
            apk_dir: PathBuf::from("/nonexistent-dadboard-apk-test-dir"),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink,
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: None,
            family_contacts: vec![],
            ws_tx,
        });
        let app = build_router(state);

        let resp = app
            .oneshot(
                Request::post("/api/ingest/sms")
                    .header(header::AUTHORIZATION, "Bearer ")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"sender":"Test","text":"Hei"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn family_birthday_crud_and_overview_integration() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let tv = Arc::new(TvController::new(Arc::new(DisabledAdbTransport)));
        let (ws_tx, _) = broadcast::channel(16);
        let tunnel = TunnelHub::new(ws_tx.clone());
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let state = Arc::new(AppState {
            db,
            tv,
            tunnel,
            diag: Arc::new(DiagLog::new()),
            imap: None,
            digest: None,
            trigger_dir: None,
            apk_dir: PathBuf::from("/nonexistent-dadboard-apk-test-dir"),
            alerts: Arc::new(Mutex::new(AlertEngine::new())),
            alert_sink: sink,
            tablet_token: "super-secret-tablet-token".into(),
            sms_token: None,
            family_contacts: vec![],
            ws_tx,
        });
        let app = build_router(state);

        // Create a valid birthday
        let create_resp = app
            .clone()
            .oneshot(
                Request::post("/api/family/birthdays")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("Remote-User", "Familie")
                    .body(Body::from(
                        r#"{"name":"Ola Nordmann","month":3,"day":15,"birth_year":1980,"notes":"Venn","is_self":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: Birthday = serde_json::from_slice(
            &axum::body::to_bytes(create_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(created.name, "Ola Nordmann");
        assert_eq!(created.month, 3);
        assert_eq!(created.day, 15);
        assert_eq!(created.birth_year, Some(1980));
        assert!(created.is_self);

        // Invalid date returns 400
        let bad_resp = app
            .clone()
            .oneshot(
                Request::post("/api/family/birthdays")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"name":"Feil","month":2,"day":30}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // List endpoint + overview both return it
        let list_resp = app
            .clone()
            .oneshot(Request::get("/api/family/birthdays").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list: Vec<Birthday> = serde_json::from_slice(
            &axum::body::to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(list.len(), 1);

        let ov_resp = app
            .clone()
            .oneshot(Request::get("/api/family/overview").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ov_resp.status(), StatusCode::OK);
        let ov: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(ov_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ov["all_birthdays"].as_array().unwrap().len(), 1);

        // Delete works and second delete returns 404
        let del_resp = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/family/birthdays/{}", created.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

        let del_again = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/family/birthdays/{}", created.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_again.status(), StatusCode::NOT_FOUND);

        // Digest endpoint fails closed when unconfigured
        let digest_resp = app
            .oneshot(Request::post("/api/family/digest/send").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(digest_resp.status(), StatusCode::BAD_REQUEST);
    }
}
