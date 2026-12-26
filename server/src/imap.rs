use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, NaiveDate, Utc};
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::db::{Database, NewMessage};

const IMAP_IO_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_FETCH_MESSAGES: usize = 25;
const POLL_BODY_FETCH_BYTES: usize = 131_072; // 128 KiB per new email
const SEARCH_BODY_FETCH_BYTES: usize = 262_144; // 256 KiB per searched email
const MAX_LITERAL_READ_BYTES: usize = 300_000;
const STORED_BODY_MAX_CHARS: usize = 4_000;
const SNIPPET_MAX_CHARS: usize = 200;
const MAX_MIME_DEPTH: usize = 8;

const HEADER_FIELDS_FETCH: &str =
    "BODY.PEEK[HEADER.FIELDS (MESSAGE-ID FROM SUBJECT DATE CONTENT-TYPE CONTENT-TRANSFER-ENCODING AUTHENTICATION-RESULTS)]";

#[derive(Debug, Clone)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub mailbox: String,
}

impl ImapConfig {
    /// Reads optional IMAP config from environment variables (`DADBOARD_IMAP_USER` + `DADBOARD_IMAP_PASS`).
    /// Defaults to Gmail (`imap.gmail.com:993`, `INBOX`). Returns `None` if not configured.
    pub fn from_env() -> Option<Self> {
        let user = std::env::var("DADBOARD_IMAP_USER").ok()?.trim().to_string();
        let password = std::env::var("DADBOARD_IMAP_PASS").ok()?.trim().to_string();
        if user.is_empty() || password.is_empty() {
            return None;
        }
        let host = std::env::var("DADBOARD_IMAP_HOST")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "imap.gmail.com".to_string());
        let port = std::env::var("DADBOARD_IMAP_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(993);
        let mailbox = std::env::var("DADBOARD_IMAP_MAILBOX")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "INBOX".to_string());
        Some(Self {
            host,
            port,
            user,
            password,
            mailbox,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ParsedEmail {
    pub uid: String,
    pub message_id: String,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub snippet: String,
    pub body: String,
    pub received_at: i64,
    /// Topmost `Authentication-Results` header (added by the receiving MTA), if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_results: Option<String>,
    /// True if the message had multiple `From:` headers or a malformed/ambiguous `From:` header.
    pub from_ambiguous: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PollSummary {
    pub fetched: usize,
    pub inserted: usize,
    pub auto_approved: usize,
    pub queued: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ImapSearchRequest {
    /// Free-text search: uses Gmail `X-GM-RAW` when available (supports booking refs, `from:`, etc.),
    /// falling back to standard IMAP `TEXT`.
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// Inclusive lower bound (`YYYY-MM-DD`).
    #[serde(default)]
    pub since: Option<String>,
    /// Exclusive upper bound (`YYYY-MM-DD`).
    #[serde(default)]
    pub before: Option<String>,
    /// Fetch specific UIDs directly (skips `UID SEARCH`).
    #[serde(default)]
    pub uids: Option<Vec<u64>>,
    /// Mailbox to examine. Defaults to `"all"` (resolves Gmail `\All` / All Mail, falling back to `cfg.mailbox`).
    /// Pass `"INBOX"` (or any mailbox name) to target a specific folder.
    #[serde(default)]
    pub mailbox: Option<String>,
    /// Max emails returned (default 10, max 25, newest first).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Max decoded body characters per email (default 8000, max 32000).
    #[serde(default)]
    pub max_body_chars: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImapSearchResponse {
    pub mailbox: String,
    pub total_matches: usize,
    pub emails: Vec<ParsedEmail>,
}

/// Polls Gmail (or any TLS IMAP4rev1 server) in strictly READ-ONLY mode (`EXAMINE` + `BODY.PEEK`)
/// so Dad's unread flags and inbox state are never altered.
///
/// Uses a two-phase fetch: headers for the latest 25 messages first, then bodies ONLY for emails
/// whose `external_id` has not already been seen (stored or dismissed).
pub async fn poll_imap_once(cfg: &ImapConfig, db: &Database) -> Result<PollSummary> {
    let (fetched_count, new_emails) =
        tokio::time::timeout(Duration::from_secs(60), fetch_new_recent_emails(cfg, db))
            .await
            .context("IMAP poll timed out")??;

    let mut summary = PollSummary {
        fetched: fetched_count,
        ..Default::default()
    };

    let expected_authserv = expected_authserv_id(&cfg.host);
    for mail in new_emails {
        let sender_in_allowlist = !mail.from_ambiguous && db.is_sender_allowed(&mail.from_email)?;
        let authenticated = sender_in_allowlist
            && is_sender_authenticated(
                mail.auth_results.as_deref(),
                &mail.from_email,
                expected_authserv,
            );
        if sender_in_allowlist && !authenticated {
            tracing::warn!(
                from = %mail.from_email,
                "Allowlisted sender failed Authentication-Results check; queuing for manual approval"
            );
        }
        let allowed = authenticated;
        let sender_display = if mail.from_name.is_empty() {
            mail.from_email.clone()
        } else {
            format!("{} <{}>", mail.from_name, mail.from_email)
        };
        let clean_subject = if mail.subject.is_empty() {
            "(Uten emne)".to_string()
        } else {
            mail.subject.clone()
        };
        let summary_line = if mail.snippet.is_empty() {
            clean_subject.clone()
        } else {
            format!("{clean_subject} — {}", mail.snippet)
        };

        let inserted = db.ingest_email_if_new(&NewMessage {
            kind: "email".to_string(),
            sender: sender_display,
            subject: clean_subject,
            summary: summary_line,
            body: mail.body,
            received_at: mail.received_at,
            approved: allowed,
            external_id: Some(mail.message_id),
        })?;
        if let Some(msg) = inserted {
            summary.inserted += 1;
            if msg.approved {
                summary.auto_approved += 1;
            } else {
                summary.queued += 1;
            }
        }
    }

    Ok(summary)
}

/// Searches older or archived emails in strictly READ-ONLY mode (`EXAMINE` + `UID SEARCH` + `BODY.PEEK`).
/// Does not insert into SQLite or touch Dad's unread flags.
pub async fn search_imap_emails(
    cfg: &ImapConfig,
    req: &ImapSearchRequest,
) -> Result<ImapSearchResponse> {
    tokio::time::timeout(Duration::from_secs(60), search_imap_emails_inner(cfg, req))
        .await
        .context("IMAP search timed out")?
}

async fn connect_and_login(cfg: &ImapConfig) -> Result<BufReader<TlsStream<TcpStream>>> {
    let mut root_store = tokio_rustls::rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls_cfg = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("configure rustls TLS versions")?
    .with_root_certificates(root_store)
    .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls_cfg));

    let tcp = tokio::time::timeout(
        IMAP_IO_TIMEOUT,
        TcpStream::connect((cfg.host.as_str(), cfg.port)),
    )
    .await
    .context("IMAP TCP connect timeout")?
    .with_context(|| format!("connect to {}:{}", cfg.host, cfg.port))?;

    let server_name = ServerName::try_from(cfg.host.clone())
        .map_err(|_| anyhow::anyhow!("invalid IMAP TLS hostname: {}", cfg.host))?;
    let tls = tokio::time::timeout(IMAP_IO_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .context("IMAP TLS handshake timeout")?
        .context("IMAP TLS handshake failed")?;

    let mut reader = BufReader::new(tls);
    let greeting = read_line_timeout(&mut reader).await?;
    if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
        bail!("unexpected IMAP greeting: {}", greeting.trim());
    }

    send_cmd(
        &mut reader,
        "A1",
        &format!(
            "LOGIN {} {}",
            imap_quote(&cfg.user),
            imap_quote(&cfg.password)
        ),
    )
    .await?;

    Ok(reader)
}

async fn examine_mailbox(
    reader: &mut BufReader<TlsStream<TcpStream>>,
    tag: &str,
    mailbox: &str,
) -> Result<usize> {
    let examine_lines = send_cmd(reader, tag, &format!("EXAMINE {}", imap_quote(mailbox))).await?;
    let exists = examine_lines
        .iter()
        .find_map(|l| {
            let mut parts = l.split_whitespace();
            if parts.next() == Some("*") {
                let n = parts.next()?.parse::<usize>().ok()?;
                if parts.next()?.eq_ignore_ascii_case("EXISTS") {
                    return Some(n);
                }
            }
            None
        })
        .unwrap_or(0);
    Ok(exists)
}

async fn resolve_search_mailbox(
    reader: &mut BufReader<TlsStream<TcpStream>>,
    cfg: &ImapConfig,
    requested: Option<&str>,
) -> String {
    let req = requested.map(str::trim).filter(|s| !s.is_empty());
    match req {
        None | Some("all") | Some("ALL") => {
            if let Ok(lines) = send_cmd(reader, "L1", "LIST \"\" \"*\"").await {
                if let Some(all_mail) = parse_all_mail_from_list(&lines) {
                    return all_mail;
                }
            }
            cfg.mailbox.clone()
        }
        Some(custom) => sanitize_imap_inline(custom),
    }
}

async fn fetch_new_recent_emails(
    cfg: &ImapConfig,
    db: &Database,
) -> Result<(usize, Vec<ParsedEmail>)> {
    let mut reader = connect_and_login(cfg).await?;
    let exists = examine_mailbox(&mut reader, "A2", &cfg.mailbox).await?;
    tracing::info!(mailbox = %cfg.mailbox, exists, "IMAP EXAMINE succeeded");

    if exists == 0 {
        let _ = send_cmd(&mut reader, "A9", "LOGOUT").await;
        return Ok((0, Vec::new()));
    }

    let start_seq = exists.saturating_sub(MAX_FETCH_MESSAGES - 1).max(1);
    // Phase 1: Single range FETCH of headers only for the newest 25 messages.
    let hdr_cmd = format!("H1 FETCH {start_seq}:{exists} (UID {HEADER_FIELDS_FETCH})\r\n");
    let header_items = run_fetch_cmd(&mut reader, "H1", &hdr_cmd).await?;
    let fetched_count = header_items.len();

    // Filter to messages not yet seen in `messages` or `dismissed_emails`.
    let mut unseen: Vec<(String, String)> = Vec::new(); // (uid, raw_headers)
    for item in header_items {
        let Some(hdr_bytes) = item.header_bytes else { continue };
        let header_str = String::from_utf8_lossy(&hdr_bytes).to_string();
        let uid = item.uid.unwrap_or_else(|| format!("seq-{}", item.seq));
        let ext_id = extract_external_id(&uid, &header_str);
        if db.has_seen_email(&ext_id)? {
            continue;
        }
        unseen.push((uid, header_str));
    }

    // Phase 2: Fetch full text (up to 128 KiB) ONLY for unseen messages.
    let mut results = Vec::with_capacity(unseen.len());
    for (idx, (uid, header_str)) in unseen.into_iter().enumerate() {
        let body_raw = if uid.chars().all(|c| c.is_ascii_digit()) {
            let tag = format!("B{idx}");
            let cmd = format!(
                "{tag} UID FETCH {uid} (UID BODY.PEEK[TEXT]<0.{POLL_BODY_FETCH_BYTES}>)\r\n"
            );
            match run_fetch_cmd(&mut reader, &tag, &cmd).await {
                Ok(mut items) => items
                    .pop()
                    .and_then(|it| it.body_bytes)
                    .unwrap_or_default(),
                Err(err) => {
                    tracing::warn!(uid = %uid, error = %err, "IMAP body fetch failed");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        if let Some(parsed) = parse_header_and_body_bytes(
            &uid,
            &header_str,
            &body_raw,
            STORED_BODY_MAX_CHARS,
        ) {
            results.push(parsed);
        }
    }

    let _ = send_cmd(&mut reader, "A9", "LOGOUT").await;
    Ok((fetched_count, results))
}

async fn search_imap_emails_inner(
    cfg: &ImapConfig,
    req: &ImapSearchRequest,
) -> Result<ImapSearchResponse> {
    let limit = req.limit.unwrap_or(10).clamp(1, MAX_FETCH_MESSAGES);
    let max_body_chars = req.max_body_chars.unwrap_or(8_000).clamp(200, 32_000);

    let mut reader = connect_and_login(cfg).await?;
    let mailbox = resolve_search_mailbox(&mut reader, cfg, req.mailbox.as_deref()).await;

    let exists = match examine_mailbox(&mut reader, "A2", &mailbox).await {
        Ok(n) => n,
        Err(_) if mailbox != cfg.mailbox => {
            // Fallback to configured mailbox if resolved All Mail failed EXAMINE
            let fallback = cfg.mailbox.clone();
            let n = examine_mailbox(&mut reader, "A2B", &fallback).await?;
            return search_examined_mailbox(&mut reader, &fallback, n, req, limit, max_body_chars)
                .await;
        }
        Err(err) => {
            let _ = send_cmd(&mut reader, "A9", "LOGOUT").await;
            return Err(err);
        }
    };

    search_examined_mailbox(&mut reader, &mailbox, exists, req, limit, max_body_chars).await
}

async fn search_examined_mailbox(
    reader: &mut BufReader<TlsStream<TcpStream>>,
    mailbox: &str,
    exists: usize,
    req: &ImapSearchRequest,
    limit: usize,
    max_body_chars: usize,
) -> Result<ImapSearchResponse> {
    if exists == 0 {
        let _ = send_cmd(reader, "A9", "LOGOUT").await;
        return Ok(ImapSearchResponse {
            mailbox: mailbox.to_string(),
            total_matches: 0,
            emails: Vec::new(),
        });
    }

    let matched_uids: Vec<u64> = if let Some(explicit) = req.uids.as_ref().filter(|v| !v.is_empty())
    {
        explicit.clone()
    } else {
        let use_gm_raw = req
            .query
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let criteria_primary = build_search_tokens(req, use_gm_raw)?;
        let search_lines = match send_search_cmd(reader, "S1", &criteria_primary).await {
            Ok(lines) => lines,
            Err(err) if use_gm_raw => {
                // Server may not support Gmail X-GM-RAW; fall back to standard IMAP TEXT.
                tracing::debug!(error = %err, "X-GM-RAW search failed; falling back to TEXT");
                let criteria_fallback = build_search_tokens(req, false)?;
                send_search_cmd(reader, "S2", &criteria_fallback).await?
            }
            Err(err) => {
                let _ = send_cmd(reader, "A9", "LOGOUT").await;
                return Err(err);
            }
        };
        parse_search_uids(&search_lines)
    };

    let total_matches = matched_uids.len();
    // Take newest `limit` UIDs (highest UIDs first).
    let mut selected: Vec<u64> = matched_uids;
    selected.sort_unstable();
    selected.dedup();
    let target_uids: Vec<u64> = selected.into_iter().rev().take(limit).collect();

    let mut emails = Vec::with_capacity(target_uids.len());
    for (idx, uid) in target_uids.into_iter().enumerate() {
        let tag = format!("U{idx}");
        let cmd = format!(
            "{tag} UID FETCH {uid} (UID {HEADER_FIELDS_FETCH} BODY.PEEK[TEXT]<0.{SEARCH_BODY_FETCH_BYTES}>)\r\n"
        );
        let items = run_fetch_cmd(reader, &tag, &cmd).await?;
        for item in items {
            let Some(hdr_bytes) = item.header_bytes else { continue };
            let header_str = String::from_utf8_lossy(&hdr_bytes);
            let body_bytes = item.body_bytes.unwrap_or_default();
            let uid_str = item.uid.unwrap_or_else(|| uid.to_string());
            if let Some(parsed) =
                parse_header_and_body_bytes(&uid_str, &header_str, &body_bytes, max_body_chars)
            {
                emails.push(parsed);
            }
        }
    }

    let _ = send_cmd(reader, "A9", "LOGOUT").await;
    Ok(ImapSearchResponse {
        mailbox: mailbox.to_string(),
        total_matches,
        emails,
    })
}

#[derive(Debug, Default)]
struct FetchedItem {
    seq: String,
    uid: Option<String>,
    header_bytes: Option<Vec<u8>>,
    body_bytes: Option<Vec<u8>>,
}

async fn run_fetch_cmd<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    reader: &mut BufReader<S>,
    tag: &str,
    cmd: &str,
) -> Result<Vec<FetchedItem>> {
    reader.get_mut().write_all(cmd.as_bytes()).await?;
    reader.get_mut().flush().await?;

    let ok_prefix = format!("{tag} OK");
    let tag_prefix = format!("{tag} ");
    let mut items: Vec<FetchedItem> = Vec::new();
    let mut current: Option<FetchedItem> = None;

    loop {
        let line = read_line_timeout(reader).await?;
        if line.starts_with(&tag_prefix) {
            if let Some(it) = current.take() {
                items.push(it);
            }
            if !line.starts_with(&ok_prefix) {
                bail!("IMAP FETCH {tag} failed: {}", line.trim());
            }
            break;
        }

        if let Some(seq) = parse_fetch_start_seq(&line) {
            if let Some(prev) = current.take() {
                items.push(prev);
            }
            current = Some(FetchedItem {
                seq,
                ..Default::default()
            });
        }

        if let Some(ref mut item) = current {
            if let Some(u) = extract_uid(&line) {
                item.uid = Some(u);
            }
            if let Some(lit_len) = parse_literal_len(&line) {
                let read_len = lit_len.min(MAX_LITERAL_READ_BYTES);
                let mut buf = vec![0u8; read_len];
                tokio::time::timeout(IMAP_IO_TIMEOUT, reader.read_exact(&mut buf)).await??;
                if lit_len > read_len {
                    let mut remaining = lit_len - read_len;
                    let mut sink = [0u8; 8192];
                    while remaining > 0 {
                        let chunk = remaining.min(sink.len());
                        tokio::time::timeout(
                            IMAP_IO_TIMEOUT,
                            reader.read_exact(&mut sink[..chunk]),
                        )
                        .await??;
                        remaining -= chunk;
                    }
                }

                let upper = line.to_ascii_uppercase();
                let is_header = upper.contains("BODY[HEADER");
                let is_text = upper.contains("BODY[TEXT");
                if is_header || (!is_text && item.header_bytes.is_none()) {
                    item.header_bytes = Some(buf);
                } else {
                    item.body_bytes = Some(buf);
                }
            }
        }
    }

    Ok(items)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchArg {
    Atom(String),
    Text(String),
}

fn build_search_tokens(req: &ImapSearchRequest, use_gm_raw: bool) -> Result<Vec<SearchArg>> {
    let mut args = Vec::new();
    if let Some(q) = req.query.as_deref().map(sanitize_imap_inline) {
        if !q.is_empty() {
            args.push(SearchArg::Atom(if use_gm_raw {
                "X-GM-RAW".into()
            } else {
                "TEXT".into()
            }));
            args.push(SearchArg::Text(q));
        }
    }
    if let Some(f) = req.from.as_deref().map(sanitize_imap_inline) {
        if !f.is_empty() {
            args.push(SearchArg::Atom("FROM".into()));
            args.push(SearchArg::Text(f));
        }
    }
    if let Some(s) = req.subject.as_deref().map(sanitize_imap_inline) {
        if !s.is_empty() {
            args.push(SearchArg::Atom("SUBJECT".into()));
            args.push(SearchArg::Text(s));
        }
    }
    if let Some(t) = req.text.as_deref().map(sanitize_imap_inline) {
        if !t.is_empty() {
            args.push(SearchArg::Atom("TEXT".into()));
            args.push(SearchArg::Text(t));
        }
    }
    if let Some(since) = req.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(SearchArg::Atom("SINCE".into()));
        args.push(SearchArg::Atom(format_imap_date(since)?));
    }
    if let Some(before) = req.before.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(SearchArg::Atom("BEFORE".into()));
        args.push(SearchArg::Atom(format_imap_date(before)?));
    }
    if args.is_empty() {
        args.push(SearchArg::Atom("ALL".into()));
    }
    Ok(args)
}

async fn send_search_cmd<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    reader: &mut BufReader<S>,
    tag: &str,
    args: &[SearchArg],
) -> Result<Vec<String>> {
    let has_non_ascii = args.iter().any(|a| match a {
        SearchArg::Text(s) => !s.is_ascii(),
        SearchArg::Atom(_) => false,
    });

    let mut wire = format!("{tag} UID SEARCH");
    if has_non_ascii {
        wire.push_str(" CHARSET UTF-8");
    }

    for arg in args {
        match arg {
            SearchArg::Atom(a) => {
                wire.push(' ');
                wire.push_str(a);
            }
            SearchArg::Text(s) if s.is_ascii() => {
                wire.push(' ');
                wire.push_str(&imap_quote(s));
            }
            SearchArg::Text(s) => {
                let bytes = s.as_bytes();
                wire.push_str(&format!(" {{{}}}\r\n", bytes.len()));
                reader.get_mut().write_all(wire.as_bytes()).await?;
                reader.get_mut().flush().await?;
                wire.clear();

                // Wait for IMAP continuation (`+ ...`)
                let cont = read_line_timeout(reader).await?;
                if !cont.starts_with('+') {
                    bail!("IMAP search literal rejected: {}", cont.trim());
                }
                reader.get_mut().write_all(bytes).await?;
            }
        }
    }

    wire.push_str("\r\n");
    reader.get_mut().write_all(wire.as_bytes()).await?;
    reader.get_mut().flush().await?;

    let mut lines = Vec::new();
    let ok_prefix = format!("{tag} OK");
    let tag_prefix = format!("{tag} ");
    loop {
        let line = read_line_timeout(reader).await?;
        if line.starts_with(&tag_prefix) {
            if !line.starts_with(&ok_prefix) {
                bail!("IMAP command {tag} failed: {}", line.trim());
            }
            break;
        }
        lines.push(line);
    }
    Ok(lines)
}

async fn read_line_timeout<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<String> {
    let mut line = String::new();
    let n = tokio::time::timeout(IMAP_IO_TIMEOUT, reader.read_line(&mut line))
        .await
        .context("IMAP read timeout")??;
    if n == 0 {
        bail!("unexpected IMAP EOF");
    }
    Ok(line)
}

async fn send_cmd<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    reader: &mut BufReader<S>,
    tag: &str,
    body: &str,
) -> Result<Vec<String>> {
    let wire = format!("{tag} {body}\r\n");
    reader.get_mut().write_all(wire.as_bytes()).await?;
    reader.get_mut().flush().await?;
    let mut lines = Vec::new();
    let ok_prefix = format!("{tag} OK");
    let tag_prefix = format!("{tag} ");
    loop {
        let line = read_line_timeout(reader).await?;
        if line.starts_with(&tag_prefix) {
            if !line.starts_with(&ok_prefix) {
                bail!("IMAP command {tag} failed: {}", line.trim());
            }
            break;
        }
        lines.push(line);
    }
    Ok(lines)
}

fn sanitize_imap_inline(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

fn imap_quote(s: &str) -> String {
    let clean = sanitize_imap_inline(s);
    let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Converts `YYYY-MM-DD` to RFC 3501 IMAP date format `DD-Mon-YYYY`.
pub fn format_imap_date(iso: &str) -> Result<String> {
    let date = NaiveDate::parse_from_str(iso.trim(), "%Y-%m-%d")
        .with_context(|| format!("invalid date '{iso}', expected YYYY-MM-DD"))?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_idx = (date.format("%m").to_string().parse::<usize>().unwrap_or(1)).saturating_sub(1);
    let day = date.format("%d");
    let year = date.format("%Y");
    Ok(format!("{day}-{}-{year}", MONTHS[month_idx.min(11)]))
}

/// Parses `* SEARCH 101 205 309` lines into a sorted list of UIDs.
pub fn parse_search_uids(lines: &[String]) -> Vec<u64> {
    let mut uids = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if let Ok(u) = tok.parse::<u64>() {
                    uids.push(u);
                }
            }
        }
    }
    uids
}

/// Parses Gmail/RFC 6154 `LIST "" "*"` lines to find the mailbox flagged `\All` (e.g. `[Gmail]/All e-post`).
pub fn parse_all_mail_from_list(lines: &[String]) -> Option<String> {
    for line in lines {
        let trimmed = line.trim();
        if !trimmed.starts_with("* LIST (") {
            continue;
        }
        let Some(close_paren) = trimmed.find(')') else { continue };
        let flags = &trimmed[8..close_paren];
        let has_all = flags
            .split_whitespace()
            .any(|f| f.eq_ignore_ascii_case("\\All"));
        if !has_all {
            continue;
        }
        let after_flags = trimmed[close_paren + 1..].trim();
        // Format: <delimiter> <mailbox-name>  e.g. `"/" "[Gmail]/All e-post"` or `NIL INBOX`
        let rest = if let Some(after_delim) = after_flags.strip_prefix('"') {
            let Some(end_delim) = after_delim.find('"') else { continue };
            after_delim[end_delim + 1..].trim()
        } else if let Some((_, rhs)) = after_flags.split_once(char::is_whitespace) {
            rhs.trim()
        } else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
            let unquoted = rest[1..rest.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\");
            return Some(unquoted);
        }
        return Some(rest.to_string());
    }
    None
}

fn parse_fetch_start_seq(line: &str) -> Option<String> {
    let rest = line.strip_prefix("* ")?;
    let mut parts = rest.split_whitespace();
    let seq = parts.next()?;
    if !seq.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let verb = parts.next()?;
    if verb.eq_ignore_ascii_case("FETCH") {
        Some(seq.to_string())
    } else {
        None
    }
}

fn parse_literal_len(line: &str) -> Option<usize> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    if !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    trimmed[open + 1..trimmed.len() - 1].parse::<usize>().ok()
}

fn extract_uid(line: &str) -> Option<String> {
    let idx = line.find("UID ")?;
    let rest = &line[idx + 4..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { Some(digits) }
}

fn unfold_headers(raw_headers: &str) -> Vec<(String, String)> {
    let mut unfolded = Vec::<String>::new();
    for line in raw_headers.lines() {
        let clean = line.trim_end_matches('\r');
        if clean.starts_with(' ') || clean.starts_with('\t') {
            if let Some(last) = unfolded.last_mut() {
                last.push(' ');
                last.push_str(clean.trim());
            }
        } else if !clean.is_empty() {
            unfolded.push(clean.to_string());
        }
    }
    unfolded
        .into_iter()
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect()
}

fn extract_external_id(uid: &str, raw_headers: &str) -> String {
    for (k, v) in unfold_headers(raw_headers) {
        if k == "message-id" && !v.is_empty() {
            return v;
        }
    }
    format!("imap-uid:{uid}")
}

pub fn parse_header_and_body(uid: &str, raw_headers: &str, raw_body: &str) -> Option<ParsedEmail> {
    parse_header_and_body_bytes(uid, raw_headers, raw_body.as_bytes(), STORED_BODY_MAX_CHARS)
}

pub fn parse_header_and_body_bytes(
    uid: &str,
    raw_headers: &str,
    raw_body: &[u8],
    max_body_chars: usize,
) -> Option<ParsedEmail> {
    let headers = unfold_headers(raw_headers);

    let mut message_id = String::new();
    let mut from_raw = String::new();
    let mut from_count: usize = 0;
    let mut subject_raw = String::new();
    let mut date_raw = String::new();
    let mut content_type = String::new();
    let mut transfer_encoding = String::new();
    let mut auth_results: Option<String> = None;

    for (k, val) in headers {
        match k.as_str() {
            "message-id" if message_id.is_empty() => message_id = val,
            "from" => {
                from_count += 1;
                if from_count == 1 {
                    from_raw = val;
                }
            }
            "subject" if subject_raw.is_empty() => subject_raw = val,
            "date" if date_raw.is_empty() => date_raw = val,
            "content-type" if content_type.is_empty() => content_type = val,
            "content-transfer-encoding" if transfer_encoding.is_empty() => transfer_encoding = val,
            // RFC 8601: keep ONLY the topmost Authentication-Results header (added by our
            // receiving MX); lower ones may have been forged by the sender.
            "authentication-results" if auth_results.is_none() => auth_results = Some(val),
            _ => {}
        }
    }

    // Parse RFC 5322 From structure BEFORE RFC 2047 decoding so encoded display names cannot
    // smuggle `<...>` or `,` into address parsing.
    let (from_name, from_email, from_parse_ambiguous) = parse_from_header_strict(&from_raw);
    if from_email.is_empty() {
        return None;
    }
    let from_ambiguous = from_count != 1 || from_parse_ambiguous;
    let subject = decode_rfc2047(&subject_raw).trim().to_string();
    let received_at = DateTime::parse_from_rfc2822(date_raw.trim())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|_| Utc::now().timestamp());
    let ext_id = if message_id.is_empty() {
        format!("imap-uid:{uid}")
    } else {
        message_id
    };

    let clean_body = extract_decoded_body(
        &content_type,
        &transfer_encoding,
        raw_body,
        max_body_chars,
    );
    let snippet = build_clean_snippet(&clean_body, SNIPPET_MAX_CHARS);

    Some(ParsedEmail {
        uid: uid.to_string(),
        message_id: ext_id,
        from_name,
        from_email,
        subject,
        snippet,
        body: clean_body,
        received_at,
        auth_results,
        from_ambiguous,
    })
}

/// Decodes RFC 2047 MIME encoded words (`=?charset?Q?...?=` and `=?charset?B?...?=`),
/// handling UTF-8, ISO-8859-1, and Windows-1252, and avoiding premature `?=` matches on `?Q?=...`.
pub fn decode_rfc2047(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // Per RFC 2047, whitespace solely between adjacent encoded words is ignored.
        if !before.trim().is_empty() || out.is_empty() {
            out.push_str(before);
        }
        let after_start = &rest[start + 2..];
        let Some(q1) = after_start.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let charset = &after_start[..q1];
        let after_q1 = &after_start[q1 + 1..];
        let Some(q2) = after_q1.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let enc = &after_q1[..q2];
        let payload_and_rest = &after_q1[q2 + 1..];
        // Search for `?=` strictly AFTER the 2nd `?` so `?Q?=F0...` doesn't terminate early!
        let Some(end) = payload_and_rest.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let payload = &payload_and_rest[..end];
        let decoded_bytes = match enc.to_ascii_uppercase().as_str() {
            "B" => decode_base64_loose(payload),
            "Q" => Some(decode_q_encoding(payload)),
            _ => None,
        };
        if let Some(bytes) = decoded_bytes {
            out.push_str(&decode_charset(&bytes, charset));
        } else {
            let consumed = 2 + q1 + 1 + q2 + 1 + end + 2;
            out.push_str(&rest[start..start + consumed]);
        }
        rest = &payload_and_rest[end + 2..];
    }
    out.push_str(rest);
    out
}

fn decode_q_encoding(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex_str, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'=' {
            // Soft line break: `=` followed by optional spaces/tabs then `\r\n` or `\n` (RFC 2045)
            let mut j = i + 1;
            while j < input.len() && (input[j] == b' ' || input[j] == b'\t') {
                j += 1;
            }
            if j < input.len() && input[j] == b'\n' {
                i = j + 1;
                continue;
            }
            if j + 1 < input.len() && input[j] == b'\r' && input[j + 1] == b'\n' {
                i = j + 2;
                continue;
            }
            if i + 2 < input.len() {
                if let Ok(hex_str) = std::str::from_utf8(&input[i + 1..i + 3]) {
                    if let Ok(v) = u8::from_str_radix(hex_str, 16) {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                }
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn decode_base64_loose(s: &str) -> Option<Vec<u8>> {
    let mut clean: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
        .collect();
    if clean.is_empty() {
        return Some(Vec::new());
    }
    // Truncated IMAP bodies may cut mid-base64 stream; trim trailing incomplete quartet cleanly.
    let no_pad = clean.trim_end_matches('=');
    let rem = no_pad.len() % 4;
    if rem == 1 {
        clean = no_pad[..no_pad.len() - 1].to_string();
    } else if rem == 2 {
        clean = format!("{no_pad}==");
    } else if rem == 3 {
        clean = format!("{no_pad}=");
    } else {
        clean = no_pad.to_string();
    }
    B64.decode(clean.as_bytes()).ok()
}

fn decode_charset(bytes: &[u8], charset: &str) -> String {
    let cs = charset.trim().trim_matches('"').to_ascii_lowercase();
    if cs.is_empty() || cs == "utf-8" || cs == "utf8" || cs == "us-ascii" || cs == "ascii" {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => {
                // If UTF-8 was truncated mid-codepoint at the end, lossy UTF-8 is fine;
                // if there are many invalid bytes (mislabelled Latin-1), fall back to Windows-1252.
                let lossy = String::from_utf8_lossy(bytes);
                let replacements = lossy.chars().filter(|&c| c == '\u{FFFD}').count();
                if replacements > 2 && replacements * 20 > bytes.len().min(400) {
                    decode_windows_1252(bytes)
                } else {
                    lossy.into_owned()
                }
            }
        }
    } else if cs.contains("8859-1")
        || cs.contains("8859-15")
        || cs.contains("latin")
        || cs.contains("1252")
    {
        decode_windows_1252(bytes)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const CP1252_80_9F: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x80..=0x9F).contains(&b) {
            out.push(CP1252_80_9F[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out
}

pub fn parse_from_header(from: &str) -> (String, String) {
    let (name, email, _) = parse_from_header_strict(from);
    (name, email)
}

/// Strictly parses a single-mailbox RFC 5322 `From:` header BEFORE RFC 2047 decoding:
/// - Strips RFC 5322 comments `(...)` outside quoted strings so `attacker@evil.com (<allow@good.no>)`
///   resolves to `attacker@evil.com`, never `<allow@good.no>`.
/// - Ignores `<` / `>` inside quoted display names (`"Fake <allow@good.no>" <attacker@evil.com>`).
/// - Rejects multi-mailbox headers (top-level `,`), multiple `<...>`, or invalid addr-specs.
/// - Decodes RFC 2047 ONLY on the display name and strips `<`/`>`/control chars from it.
///
/// Returns `(display_name, lowercase_email, is_ambiguous)`.
pub fn parse_from_header_strict(raw_from: &str) -> (String, String, bool) {
    let (clean, mut malformed) = strip_rfc5322_comments(raw_from);

    let mut lt_positions = Vec::new();
    let mut gt_positions = Vec::new();
    let mut has_unquoted_comma = false;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, c) in clean.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quotes = false;
            }
        } else {
            match c {
                '"' => in_quotes = true,
                '<' => lt_positions.push(idx),
                '>' => gt_positions.push(idx),
                ',' => has_unquoted_comma = true,
                _ => {}
            }
        }
    }

    if in_quotes || escaped || has_unquoted_comma {
        malformed = true;
    }

    match (lt_positions.as_slice(), gt_positions.as_slice()) {
        ([], []) => {
            let cand = clean.trim();
            if !malformed && is_valid_addr_spec(cand) {
                (String::new(), cand.to_ascii_lowercase(), false)
            } else {
                (String::new(), String::new(), true)
            }
        }
        ([lt], [gt]) if *lt < *gt => {
            let before = clean[..*lt].trim();
            let inside = clean[*lt + 1..*gt].trim();
            let after = clean[*gt + 1..].trim();
            if !after.is_empty() {
                malformed = true;
            }
            if !is_valid_addr_spec(inside) {
                return (String::new(), String::new(), true);
            }
            let unquoted_name = unquote_rfc5322(before);
            let decoded_name = decode_rfc2047(&unquoted_name);
            let clean_name = sanitize_display_name(&decoded_name);
            (clean_name, inside.to_ascii_lowercase(), malformed)
        }
        _ => (String::new(), String::new(), true),
    }
}

fn sanitize_display_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '<' || c == '>' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unquote_rfc5322(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for c in inner.chars() {
            if escaped {
                out.push(c);
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else {
                out.push(c);
            }
        }
        out
    } else {
        trimmed.to_string()
    }
}

fn strip_rfc5322_comments(input: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut in_quotes = false;
    let mut comment_depth: usize = 0;
    let mut escaped = false;
    let mut malformed = false;

    for c in input.chars() {
        if comment_depth > 0 {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '(' {
                comment_depth += 1;
            } else if c == ')' {
                comment_depth -= 1;
                if comment_depth == 0 {
                    out.push(' ');
                }
            }
        } else if in_quotes {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quotes = false;
            }
        } else {
            match c {
                '"' => {
                    in_quotes = true;
                    out.push(c);
                }
                '(' => {
                    comment_depth = 1;
                }
                ')' => {
                    malformed = true;
                }
                _ => out.push(c),
            }
        }
    }

    if in_quotes || comment_depth != 0 || escaped {
        malformed = true;
    }
    (out, malformed)
}

fn split_outside_quotes(input: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for c in input.chars() {
        if in_quotes {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quotes = false;
            }
        } else if c == '"' {
            in_quotes = true;
            cur.push(c);
        } else if c == delim {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    parts
}

fn split_whitespace_outside_quotes(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for c in input.chars() {
        if in_quotes {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quotes = false;
            }
        } else if c == '"' {
            in_quotes = true;
            cur.push(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_valid_addr_spec(s: &str) -> bool {
    if s.is_empty() || s.len() > 254 || !s.is_ascii() {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || domain.len() > 253
        || domain.contains('@')
    {
        return false;
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return false;
    }
    if !local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'/'
                    | b'=' | b'?' | b'^' | b'_' | b'`' | b'{' | b'|' | b'}' | b'~' | b'.'
            )
    }) {
        return false;
    }
    is_valid_domain(domain)
}

fn is_valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn domains_align(from_domain: &str, auth_domain: &str) -> bool {
    let auth = auth_domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if !is_valid_domain(&auth) {
        return false;
    }
    from_domain == auth || from_domain.ends_with(&format!(".{auth}"))
}

fn expected_authserv_id(imap_host: &str) -> Option<&'static str> {
    let h = imap_host.trim().to_ascii_lowercase();
    if h == "imap.gmail.com"
        || h == "imap.googlemail.com"
        || h.ends_with(".gmail.com")
        || h.ends_with(".googlemail.com")
    {
        Some("mx.google.com")
    } else {
        None
    }
}

/// Verifies that the receiving mail server's topmost `Authentication-Results` header
/// authenticates the `From:` address's domain (DMARC pass or aligned DKIM pass), so an
/// attacker cannot bypass the sender allowlist simply by forging the `From:` header.
pub fn is_sender_authenticated(
    auth_results: Option<&str>,
    from_email: &str,
    expected_authserv_id: Option<&str>,
) -> bool {
    let Some(raw) = auth_results else {
        return false;
    };
    let Some((_, from_dom_raw)) = from_email.trim().split_once('@') else {
        return false;
    };
    let from_domain = from_dom_raw.trim().to_ascii_lowercase();
    if !is_valid_domain(&from_domain) {
        return false;
    }

    let (stripped, malformed) = strip_rfc5322_comments(raw);
    if malformed {
        return false;
    }

    let clauses = split_outside_quotes(&stripped, ';');
    let Some(first_clause) = clauses.first() else {
        return false;
    };
    let authserv_id = first_clause
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches('"')
        .to_ascii_lowercase();
    if authserv_id.is_empty() {
        return false;
    }
    if let Some(expected) = expected_authserv_id {
        if !authserv_id.eq_ignore_ascii_case(expected) {
            return false;
        }
    }

    let mut dmarc_passed = false;
    let mut dkim_aligned_passed = false;

    for clause in clauses.iter().skip(1) {
        let tokens = split_whitespace_outside_quotes(clause);
        let Some(first_tok) = tokens.first() else {
            continue;
        };
        if first_tok.eq_ignore_ascii_case("none") {
            continue;
        }
        let Some((method_raw, result_raw)) = first_tok.split_once('=') else {
            continue;
        };
        let method = method_raw.trim().to_ascii_lowercase();
        let result = result_raw.trim().to_ascii_lowercase();

        let props: Vec<(String, String)> = tokens
            .iter()
            .skip(1)
            .filter_map(|t| {
                let (k, v) = t.split_once('=')?;
                Some((
                    k.trim().to_ascii_lowercase(),
                    unquote_rfc5322(v.trim()).to_ascii_lowercase(),
                ))
            })
            .collect();

        match method.as_str() {
            "dmarc" => match result.as_str() {
                "pass" => {
                    if let Some((_, hfrom)) = props.iter().find(|(k, _)| k == "header.from") {
                        let hfrom_dom = hfrom.trim_start_matches('@');
                        if domains_align(&from_domain, hfrom_dom) {
                            dmarc_passed = true;
                        }
                    }
                }
                "fail" | "permerror" | "temperror" => {
                    return false;
                }
                _ => {}
            },
            "dkim" => {
                if result == "pass" {
                    let signing_dom = props
                        .iter()
                        .find(|(k, _)| k == "header.d")
                        .map(|(_, v)| v.as_str())
                        .or_else(|| {
                            props
                                .iter()
                                .find(|(k, _)| k == "header.i")
                                .and_then(|(_, v)| v.rsplit_once('@').map(|(_, d)| d))
                        });
                    if let Some(sdom) = signing_dom {
                        if domains_align(&from_domain, sdom) {
                            dkim_aligned_passed = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    dmarc_passed || dkim_aligned_passed
}

struct ContentTypeInfo {
    media_type: String,
    boundary: Option<String>,
    charset: String,
}

fn parse_content_type(ct: &str) -> ContentTypeInfo {
    let mut parts = ct.split(';');
    let media_type = parts
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut boundary = None;
    let mut charset = String::new();
    for param in parts {
        let Some((k, v)) = param.split_once('=') else { continue };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
        match key.as_str() {
            "boundary" if !val.is_empty() => boundary = Some(val),
            "charset" if !val.is_empty() => charset = val,
            _ => {}
        }
    }
    ContentTypeInfo {
        media_type,
        boundary,
        charset,
    }
}

fn decode_part_body(raw: &[u8], transfer_encoding: &str, charset: &str) -> String {
    let enc = transfer_encoding.trim().to_ascii_lowercase();
    let decoded_bytes: Vec<u8> = match enc.as_str() {
        "base64" => {
            let s = String::from_utf8_lossy(raw);
            decode_base64_loose(&s).unwrap_or_else(|| raw.to_vec())
        }
        "quoted-printable" => decode_quoted_printable(raw),
        _ => raw.to_vec(),
    };
    decode_charset(&decoded_bytes, charset)
}

fn collect_mime_parts(
    content_type: &str,
    transfer_encoding: &str,
    content_disposition: &str,
    body: &[u8],
    depth: usize,
    plain_parts: &mut Vec<String>,
    html_parts: &mut Vec<String>,
) {
    if depth > MAX_MIME_DEPTH {
        return;
    }
    if content_disposition
        .to_ascii_lowercase()
        .contains("attachment")
    {
        return;
    }

    let ct = parse_content_type(content_type);
    if ct.media_type.starts_with("multipart/") {
        if let Some(boundary) = ct.boundary {
            let delim = format!("--{boundary}");
            let body_str = String::from_utf8_lossy(body);
            // Split on boundary markers; skip index 0 (MIME preamble before first boundary).
            let mut segments = body_str.split(&delim);
            let _preamble = segments.next();
            for seg in segments {
                if seg.starts_with("--") {
                    break; // closing boundary `--boundary--`
                }
                let seg = seg
                    .strip_prefix("\r\n")
                    .or_else(|| seg.strip_prefix('\n'))
                    .unwrap_or(seg);
                let (part_hdr_str, part_body_str) = split_headers_and_body(seg);
                let part_headers = unfold_headers(part_hdr_str);
                let mut part_ct = String::from("text/plain");
                let mut part_cte = String::new();
                let mut part_disp = String::new();
                for (k, v) in part_headers {
                    match k.as_str() {
                        "content-type" => part_ct = v,
                        "content-transfer-encoding" => part_cte = v,
                        "content-disposition" => part_disp = v,
                        _ => {}
                    }
                }
                collect_mime_parts(
                    &part_ct,
                    &part_cte,
                    &part_disp,
                    part_body_str.as_bytes(),
                    depth + 1,
                    plain_parts,
                    html_parts,
                );
            }
            return;
        }
    }

    if ct.media_type.is_empty() || ct.media_type == "text/plain" {
        let txt = decode_part_body(body, transfer_encoding, &ct.charset);
        // If no Content-Type header was supplied (e.g. legacy callers/tests) and it looks like HTML,
        // route through the HTML cleaner as well.
        if ct.media_type.is_empty() && looks_like_html(&txt) {
            html_parts.push(txt);
        } else {
            plain_parts.push(txt);
        }
    } else if ct.media_type == "text/html" {
        let txt = decode_part_body(body, transfer_encoding, &ct.charset);
        html_parts.push(txt);
    }
}

fn split_headers_and_body(seg: &str) -> (&str, &str) {
    if let Some(pos) = seg.find("\r\n\r\n") {
        (&seg[..pos], &seg[pos + 4..])
    } else if let Some(pos) = seg.find("\n\n") {
        (&seg[..pos], &seg[pos + 2..])
    } else {
        ("", seg)
    }
}

fn looks_like_html(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("<html")
        || lower.contains("<body")
        || lower.contains("<div")
        || lower.contains("<table")
        || lower.contains("<p>")
        || lower.contains("<style")
}

/// Decodes MIME structure, transfer encodings, charsets, and HTML into clean readable plain text.
pub fn extract_decoded_body(
    content_type: &str,
    transfer_encoding: &str,
    raw_body: &[u8],
    max_chars: usize,
) -> String {
    let mut plain_parts = Vec::new();
    let mut html_parts = Vec::new();
    collect_mime_parts(
        content_type,
        transfer_encoding,
        "",
        raw_body,
        0,
        &mut plain_parts,
        &mut html_parts,
    );

    let plain_clean = normalize_plain_text(&plain_parts.join("\n\n"));
    let html_clean = if html_parts.is_empty() {
        String::new()
    } else {
        html_to_plain_text(&html_parts.join("\n\n"))
    };

    // Prefer text/plain when it has meaningful non-URL content; fall back to HTML when
    // text/plain is empty or just a stub/link dump while HTML has rich content.
    let chosen = if !plain_clean.is_empty() {
        let plain_words = meaningful_text_len(&plain_clean);
        let html_words = meaningful_text_len(&html_clean);
        if !html_clean.is_empty() && plain_words < 60 && html_words > plain_words.saturating_mul(2)
        {
            html_clean
        } else {
            plain_clean
        }
    } else if !html_clean.is_empty() {
        html_clean
    } else {
        // Fallback for malformed emails where boundary was missing
        extract_plain_snippet(&String::from_utf8_lossy(raw_body), max_chars)
    };

    chosen.chars().take(max_chars).collect()
}

fn meaningful_text_len(s: &str) -> usize {
    s.split_whitespace()
        .filter(|tok| !tok.starts_with("http://") && !tok.starts_with("https://"))
        .map(|tok| tok.chars().filter(|c| c.is_alphanumeric()).count())
        .sum()
}

fn build_clean_snippet(clean_body: &str, max_chars: usize) -> String {
    // Strip long tracking URLs from the short 1-line summary snippet so it stays readable.
    let mut out = String::new();
    for tok in clean_body.split_whitespace() {
        if (tok.starts_with("http://") || tok.starts_with("https://")) && tok.len() > 45 {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.chars().take(max_chars).collect()
}

/// Converts HTML to readable plain text, completely stripping `<style>`, `<script>`, `<head>`,
/// HTML comments, and invisible zero-width preheader padding characters.
pub fn html_to_plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if lower_bytes[i..].starts_with(b"<!--") {
                if let Some(end) = lower[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                    continue;
                } else {
                    break; // unclosed comment at truncation boundary
                }
            }
            // Strip <style>, <script>, <head> blocks completely (safe on truncation!)
            if let Some(skip_to) = skip_ignored_block(&lower, i, "style")
                .or_else(|| skip_ignored_block(&lower, i, "script"))
                .or_else(|| skip_ignored_block(&lower, i, "head"))
            {
                i = skip_to;
                continue;
            }
            // Regular HTML tag: find closing '>'
            let Some(rel_end) = html[i..].find('>') else {
                break; // truncated inside a tag
            };
            let tag_inner = lower[i + 1..i + rel_end].trim();
            let tag_name = tag_inner
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if matches!(
                tag_name,
                "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "hr"
            ) {
                out.push('\n');
            } else if matches!(tag_name, "td" | "th") {
                out.push(' ');
            }
            i += rel_end + 1;
        } else {
            let next_lt = html[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            out.push_str(&decode_html_entities(&html[i..next_lt]));
            i = next_lt;
        }
    }

    normalize_plain_text(&out)
}

fn skip_ignored_block(lower: &str, pos: usize, tag: &str) -> Option<usize> {
    let rest = &lower[pos..];
    let prefix = format!("<{tag}");
    if !rest.starts_with(&prefix) {
        return None;
    }
    // Must be followed by whitespace, '>', or '/'
    let next_byte = rest.as_bytes().get(prefix.len()).copied();
    if !matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
        return None;
    }
    let close_tag = format!("</{tag}");
    if let Some(close_rel) = rest[prefix.len()..].find(&close_tag) {
        let close_start = pos + prefix.len() + close_rel;
        if let Some(gt_rel) = lower[close_start..].find('>') {
            return Some(close_start + gt_rel + 1);
        }
    }
    // Unclosed <style>/<script>/<head> (e.g. body truncated inside CSS): skip to EOF.
    Some(lower.len())
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            if semi <= 12 {
                let ent = &after[..semi];
                if let Some(decoded) = resolve_html_entity(ent) {
                    out.push(decoded);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn resolve_html_entity(ent: &str) -> Option<char> {
    match ent {
        "nbsp" => Some(' '),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "laquo" => Some('«'),
        "raquo" => Some('»'),
        "copy" => Some('©'),
        "oslash" => Some('ø'),
        "Oslash" => Some('Ø'),
        "aelig" => Some('æ'),
        "AElig" => Some('Æ'),
        "aring" => Some('å'),
        "Aring" => Some('Å'),
        "zwnj" | "zwj" | "shy" => Some('\u{200B}'), // stripped by normalize_plain_text
        _ => {
            if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = ent.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            }
        }
    }
}

fn is_invisible_padding(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{034F}' | '\u{00AD}' | '\u{2060}'
    )
}

fn normalize_plain_text(input: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in input.lines() {
        let cleaned: String = raw_line
            .chars()
            .filter(|&c| !is_invisible_padding(c))
            .map(|c| if c == '\u{00A0}' { ' ' } else { c })
            .collect();
        let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    lines.join("\n")
}

/// Legacy helper kept for backward compatibility and fallback: extracts a plain-text snippet.
pub fn extract_plain_snippet(raw: &str, max_chars: usize) -> String {
    let mut filtered = Vec::new();
    let mut in_mime_headers = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("--") && t.len() > 8 {
            in_mime_headers = true;
            continue;
        }
        if in_mime_headers {
            if t.is_empty() {
                in_mime_headers = false;
            }
            continue;
        }
        if t.starts_with("Content-Type:") || t.starts_with("Content-Transfer-Encoding:") {
            continue;
        }
        filtered.push(t);
    }
    let joined = filtered.join("\n");
    let text = html_to_plain_text(&joined);
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_norwegian_rfc2047_q_and_b_headers_including_leading_encoded_byte() {
        let q = "=?UTF-8?Q?Bekreftelse_p=C3=A5_Oslo-tur_28._desember?=";
        assert_eq!(decode_rfc2047(q), "Bekreftelse på Oslo-tur 28. desember");

        // Regression test: `?Q?=F0...` used to prematurely match `?=` right after `?Q`!
        let apple = "=?UTF-8?Q?=F0=9F=A5=B3_Gi_deg_selv_den_perfekte_gaven.?=";
        assert_eq!(decode_rfc2047(apple), "🥳 Gi deg selv den perfekte gaven.");

        let rikstv = "2 000 gratis filmer =?utf-8?Q?=E2=80=93_f=C3=B8rst_til_m=C3=B8lla!_=F0=9F=8E=89?=";
        assert_eq!(decode_rfc2047(rikstv), "2 000 gratis filmer – først til mølla! 🎉");

        // ISO-8859-1 Q-encoding
        let latin = "=?ISO-8859-1?Q?Faktura_for_str=F8m_og_b=E5t?=";
        assert_eq!(decode_rfc2047(latin), "Faktura for strøm og båt");

        let b = "=?UTF-8?B?U8O4c3RlciBTw7hyZW5zZW4=?= <soster@example.no>";
        let (name, email) = parse_from_header(b);
        assert_eq!(name, "Søster Sørensen");
        assert_eq!(email, "soster@example.no");
    }

    #[test]
    fn from_parser_blocks_crafted_headers_and_allows_legitimate_formats() {
        // Legitimate formats
        let (name, email, amb) = parse_from_header_strict("\"Nordmann, Ola\" <ola@example.no>");
        assert_eq!(name, "Nordmann, Ola");
        assert_eq!(email, "ola@example.no");
        assert!(!amb);

        let (name, email, amb) = parse_from_header_strict("\"SAS (Norway)\" <no-reply@sas.no>");
        assert_eq!(name, "SAS (Norway)");
        assert_eq!(email, "no-reply@sas.no");
        assert!(!amb);

        let (name, email, amb) = parse_from_header_strict("no-reply@sas.no");
        assert_eq!(name, "");
        assert_eq!(email, "no-reply@sas.no");
        assert!(!amb);

        // Attack 1: Fake address smuggled inside RFC 5322 comment
        let (_, email, amb) = parse_from_header_strict("attacker@evil.com (<sveina@gmail.com>)");
        assert_eq!(email, "attacker@evil.com");
        assert!(!amb);

        // Attack 2: Fake address inside quoted display name
        let (name, email, amb) =
            parse_from_header_strict("\"Fake <sveina@gmail.com>\" <attacker@evil.com>");
        assert_eq!(email, "attacker@evil.com");
        assert!(!name.contains('<') && !name.contains('>'));
        assert!(!amb);

        // Attack 3: RFC 2047 encoded `<sveina@gmail.com>` in display name
        let (name, email, amb) = parse_from_header_strict(
            "=?UTF-8?Q?=3Csveina=40gmail.com=3E?= <attacker@evil.com>",
        );
        assert_eq!(email, "attacker@evil.com");
        assert!(!name.contains('<') && !name.contains('>'));
        assert!(!amb);

        // Attack 4: RFC 2047 encoded `<sveina@gmail.com>` with no real angle-addr
        let (_, email, amb) = parse_from_header_strict("=?UTF-8?Q?foo_=3Csveina=40gmail.com=3E?=");
        assert!(email.is_empty());
        assert!(amb);

        // Attack 5: Quoted string with no real address
        let (_, email, amb) = parse_from_header_strict("\"Fake <sveina@gmail.com>\"");
        assert!(email.is_empty());
        assert!(amb);

        // Attack 6: Multi-mailbox / comma-separated / double angle-bracket From
        for crafted in [
            "sveina@gmail.com, attacker@evil.com",
            "<sveina@gmail.com>, <attacker@evil.com>",
            "<sveina@gmail.com> <attacker@evil.com>",
            "\"Unclosed <sveina@gmail.com>",
            "<sveina@gmail.com> extra@evil.com",
        ] {
            let (_, email, amb) = parse_from_header_strict(crafted);
            assert!(
                amb || email.is_empty(),
                "crafted From header must be rejected/ambiguous: {crafted}"
            );
        }
    }

    #[test]
    fn duplicate_from_and_forged_auth_results_never_authenticate() {
        // Duplicate From headers -> must mark from_ambiguous = true
        let dup_hdr = concat!(
            "Message-ID: <dup@evil.com>\r\n",
            "Authentication-Results: mx.google.com; dkim=pass header.i=@gmail.com; dmarc=pass header.from=gmail.com\r\n",
            "From: attacker@evil.com\r\n",
            "From: sveina@gmail.com\r\n",
            "Subject: Hi\r\n",
        );
        let parsed = parse_header_and_body("1", dup_hdr, "body").unwrap();
        assert_eq!(parsed.from_email, "attacker@evil.com");
        assert!(parsed.from_ambiguous);

        // Forged 2nd Authentication-Results below Gmail's real failing header -> must keep ONLY topmost
        let forged_auth_hdr = concat!(
            "Message-ID: <spoof@evil.com>\r\n",
            "Authentication-Results: mx.google.com;\r\n",
            "       dkim=pass header.i=@evil.com header.s=s1;\r\n",
            "       spf=pass (google.com: domain of b@evil.com) smtp.mailfrom=b@evil.com;\r\n",
            "       dmarc=fail (p=NONE sp=QUARANTINE dis=NONE) header.from=gmail.com\r\n",
            "Authentication-Results: mx.google.com; dkim=pass header.i=@gmail.com; dmarc=pass header.from=gmail.com\r\n",
            "From: sveina@gmail.com\r\n",
            "Subject: Urgent\r\n",
        );
        let parsed = parse_header_and_body("2", forged_auth_hdr, "body").unwrap();
        assert!(!is_sender_authenticated(
            parsed.auth_results.as_deref(),
            &parsed.from_email,
            Some("mx.google.com"),
        ));
    }

    #[test]
    fn authentication_results_verification_handles_dmarc_dkim_and_spoofing() {
        // Real Gmail DMARC + DKIM pass
        let gmail_ok = "mx.google.com; dkim=pass header.i=@gmail.com header.s=20230601; spf=pass (google.com: domain of sveina@gmail.com designates 209.85.220.41 as permitted sender) smtp.mailfrom=sveina@gmail.com; dmarc=pass (p=NONE sp=QUARANTINE dis=NONE) header.from=gmail.com";
        assert!(is_sender_authenticated(
            Some(gmail_ok),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        // Subdomain From with org-domain DMARC / DKIM alignment
        let sas_ok = "mx.google.com; dkim=pass header.i=@flysas.com; dmarc=pass (p=REJECT) header.from=flysas.com";
        assert!(is_sender_authenticated(
            Some(sas_ok),
            "no-reply@msg.flysas.com",
            Some("mx.google.com"),
        ));

        // Domain without DMARC record, aligned DKIM pass
        let dkim_only_ok = "mx.google.com; dkim=pass header.i=@brage.info header.s=default; spf=pass smtp.mailfrom=svein@brage.info";
        assert!(is_sender_authenticated(
            Some(dkim_only_ok),
            "svein@brage.info",
            Some("mx.google.com"),
        ));

        // Missing Authentication-Results -> reject
        assert!(!is_sender_authenticated(
            None,
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        // Unaligned DKIM (attacker signs with evil.com while spoofing From: gmail.com) -> reject
        let unaligned = "mx.google.com; dkim=pass header.i=@evil.com; spf=pass smtp.mailfrom=x@evil.com";
        assert!(!is_sender_authenticated(
            Some(unaligned),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        // Smuggled `; dmarc=pass header.from=gmail.com` inside SPF comment -> reject!
        let smuggled_comment = "mx.google.com; spf=pass (google.com: domain of \"a; dmarc=pass header.from=gmail.com\"@evil.com) smtp.mailfrom=a@evil.com; dmarc=fail header.from=gmail.com";
        assert!(!is_sender_authenticated(
            Some(smuggled_comment),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        let smuggled_no_dmarc = "mx.google.com; spf=pass (domain of x; dmarc=pass header.from=gmail.com) smtp.mailfrom=x@evil.com";
        assert!(!is_sender_authenticated(
            Some(smuggled_no_dmarc),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        // Wrong authserv-id on Gmail host -> reject
        let wrong_mx = "evil.example; dmarc=pass header.from=gmail.com";
        assert!(!is_sender_authenticated(
            Some(wrong_mx),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));

        // Explicit dmarc=fail overrides dkim=pass -> reject
        let dmarc_fail = "mx.google.com; dkim=pass header.i=@gmail.com; dmarc=fail header.from=gmail.com";
        assert!(!is_sender_authenticated(
            Some(dmarc_fail),
            "sveina@gmail.com",
            Some("mx.google.com"),
        ));
    }

    #[test]
    fn parses_headers_and_strips_html_style_and_zero_width_noise() {
        let hdr = "Message-ID: <abc123@sas.no>\r\nFrom: \"SAS Norge\" <no-reply@sas.no>\r\nSubject: =?UTF-8?Q?Billett_p=C3=A5_plass?=\r\nDate: Fri, 25 Dec 2026 12:00:00 +0100\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Transfer-Encoding: quoted-printable\r\n";
        let body = "<html><head><style>.bw-table { width: 640px; }</style></head><body><!-- hidden --><p>Hei! Din billett til <b>Oslo</b> er klar.&nbsp;&zwnj;&#8204; Avgang kl. 10:15.</p></body></html>";
        let parsed = parse_header_and_body("42", hdr, body).unwrap();
        assert_eq!(parsed.message_id, "<abc123@sas.no>");
        assert_eq!(parsed.from_email, "no-reply@sas.no");
        assert_eq!(parsed.subject, "Billett på plass");
        assert!(parsed.body.contains("Din billett til Oslo er klar."));
        assert!(parsed.body.contains("Avgang kl. 10:15."));
        assert!(!parsed.body.contains("bw-table"));
        assert!(!parsed.body.contains("hidden"));
        assert!(!parsed.body.contains('\u{200C}'));
    }

    #[test]
    fn decodes_multipart_base64_and_quoted_printable_flight_confirmation() {
        let hdr = concat!(
            "Message-ID: <zqqoxm@flysas.com>\r\n",
            "From: SAS <no-reply@flysas.com>\r\n",
            "Subject: [ZQQOXM] Bookingbekreftelse\r\n",
            "Date: Mon, 14 Dec 2026 09:00:00 +0100\r\n",
            "Content-Type: multipart/alternative; boundary=\"BOUND123\"\r\n",
        );
        let body = concat!(
            "This is a multi-part message in MIME format.\r\n",
            "--BOUND123\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "Hei Ketil,\r\nDin flyreise til Oslo (OSL) er bekreftet.\r\n",
            "Avgang: 28. desember kl. 14:20 med SK4415.\r\n",
            "Referanse: ZQQOXM — billett er betalt.\r\n",
            "--BOUND123\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><body><p>HTML copy</p></body></html>\r\n",
            "--BOUND123--\r\n",
        );
        let parsed = parse_header_and_body("99", hdr, body).unwrap();
        assert!(!parsed.body.contains("multi-part message"));
        assert!(parsed.body.contains("SK4415"));
        assert!(parsed.body.contains("ZQQOXM"));
    }

    #[test]
    fn decodes_single_part_base64_body() {
        let hdr = concat!(
            "Message-ID: <b64@example.no>\r\n",
            "From: Anne <anne@example.no>\r\n",
            "Subject: Hilsen\r\n",
            "Date: Sat, 26 Dec 2026 10:00:00 +0100\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: base64\r\n",
        );
        let raw = B64.encode("Hei pappa! Vi ses på søndag kl. 13.".as_bytes());
        let parsed = parse_header_and_body("7", hdr, &raw).unwrap();
        assert_eq!(parsed.body, "Hei pappa! Vi ses på søndag kl. 13.");
    }

    #[test]
    fn falls_back_to_html_when_plain_part_is_tracking_link_stub() {
        let hdr = concat!(
            "Message-ID: <stub@flysas.com>\r\n",
            "From: SAS <no-reply@msg.flysas.com>\r\n",
            "Subject: [ZQQOXM] Info\r\n",
            "Date: Fri, 25 Dec 2026 12:00:00 +0100\r\n",
            "Content-Type: multipart/alternative; boundary=\"B1\"\r\n",
        );
        let body = concat!(
            "--B1\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "https://click.msg.flysas.com/?qs=very-long-tracking-token-1234567890\r\n",
            "--B1\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><head><style>body{color:red}</style></head><body><p>Din flyvning SK4415 fra Troms&oslash; til Oslo g&aring;r 28. desember kl. 14:20.</p></body></html>\r\n",
            "--B1--\r\n",
        );
        let parsed = parse_header_and_body("8", hdr, body).unwrap();
        assert!(parsed.body.contains("Tromsø til Oslo går 28. desember kl. 14:20"));
        assert!(!parsed.body.contains("color:red"));
    }

    #[test]
    fn parses_gmail_all_mail_list_and_search_uids_and_dates() {
        let list_no = vec![
            "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n".to_string(),
            "* LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/All e-post\"\r\n".to_string(),
        ];
        assert_eq!(
            parse_all_mail_from_list(&list_no).as_deref(),
            Some("[Gmail]/All e-post")
        );

        let list_en = vec![
            "* LIST (\\HasNoChildren \\All) \"/\" \"[Gmail]/All Mail\"\r\n".to_string(),
        ];
        assert_eq!(
            parse_all_mail_from_list(&list_en).as_deref(),
            Some("[Gmail]/All Mail")
        );

        let search_lines = vec!["* SEARCH 12 45 999\r\n".to_string()];
        assert_eq!(parse_search_uids(&search_lines), vec![12, 45, 999]);

        assert_eq!(format_imap_date("2026-10-05").unwrap(), "05-Oct-2026");
        assert!(format_imap_date("not-a-date").is_err());
    }

    #[tokio::test]
    async fn run_fetch_cmd_handles_reordered_sections_and_trailing_uid() {
        let (client, mut server) = tokio::io::duplex(4096);
        let hdr = b"From: SAS <no-reply@flysas.com>\r\nSubject: Test\r\n";
        let body = b"Hello flight ZQQOXM";
        let server_task = tokio::spawn(async move {
            let mut req_buf = vec![0u8; 128];
            let _ = server.read(&mut req_buf).await.unwrap();
            // Send TEXT before HEADER and UID at the closing line (Gmail wire edge case)
            let wire = format!(
                "* 42 FETCH (BODY[TEXT]<0> {{{}}}\r\n{} BODY[HEADER.FIELDS (FROM SUBJECT)] {{{}}}\r\n{} UID 777)\r\nU0 OK Success\r\n",
                body.len(),
                std::str::from_utf8(body).unwrap(),
                hdr.len(),
                std::str::from_utf8(hdr).unwrap(),
            );
            server.write_all(wire.as_bytes()).await.unwrap();
        });

        let mut reader = BufReader::new(client);
        let items = run_fetch_cmd(&mut reader, "U0", "U0 UID FETCH 777 (UID)\r\n")
            .await
            .unwrap();
        server_task.await.unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].uid.as_deref(), Some("777"));
        assert_eq!(items[0].header_bytes.as_deref(), Some(hdr.as_slice()));
        assert_eq!(items[0].body_bytes.as_deref(), Some(body.as_slice()));
    }
}
