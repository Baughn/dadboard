use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use rustls_pki_types::ServerName;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::db::{Database, NewMessage};

const IMAP_IO_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_FETCH_MESSAGES: usize = 25;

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

#[derive(Debug, Clone)]
pub struct ParsedEmail {
    pub uid: String,
    pub message_id: String,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub snippet: String,
    pub body: String,
    pub received_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PollSummary {
    pub fetched: usize,
    pub inserted: usize,
    pub auto_approved: usize,
    pub queued: usize,
}

/// Polls Gmail (or any TLS IMAP4rev1 server) in strictly READ-ONLY mode (`EXAMINE` + `BODY.PEEK`)
/// so Dad's unread flags and inbox state are never altered.
pub async fn poll_imap_once(cfg: &ImapConfig, db: &Database) -> Result<PollSummary> {
    let emails = tokio::time::timeout(Duration::from_secs(45), fetch_recent_emails(cfg))
        .await
        .context("IMAP poll timed out")??;

    let mut summary = PollSummary {
        fetched: emails.len(),
        ..Default::default()
    };

    for mail in emails {
        let allowed = db.is_sender_allowed(&mail.from_email)?;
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

async fn fetch_recent_emails(cfg: &ImapConfig) -> Result<Vec<ParsedEmail>> {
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
    // Greeting
    let greeting = read_line_timeout(&mut reader).await?;
    if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
        bail!("unexpected IMAP greeting: {}", greeting.trim());
    }

    // Login (quote escaped credentials)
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

    // Strictly READ-ONLY EXAMINE (never marks messages \Seen!)
    let examine_lines = send_cmd(&mut reader, "A2", &format!("EXAMINE {}", imap_quote(&cfg.mailbox))).await?;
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

    tracing::info!(mailbox = %cfg.mailbox, exists, "IMAP EXAMINE succeeded");
    if exists == 0 {
        let _ = send_cmd(&mut reader, "A9", "LOGOUT").await;
        return Ok(Vec::new());
    }

    let start_seq = exists.saturating_sub(MAX_FETCH_MESSAGES - 1).max(1);
    let mut results = Vec::new();

    for seq in start_seq..=exists {
        let tag = format!("F{seq}");
        let cmd = format!(
            "{tag} FETCH {seq} (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID FROM SUBJECT DATE)] BODY.PEEK[TEXT]<0.2048>)\r\n"
        );
        reader.get_mut().write_all(cmd.as_bytes()).await?;
        reader.get_mut().flush().await?;

        let mut uid = format!("seq-{seq}");
        let mut header_bytes: Option<Vec<u8>> = None;
        let mut body_bytes: Option<Vec<u8>> = None;
        loop {
            let line = read_line_timeout(&mut reader).await?;
            if let Some(u) = extract_uid(&line) {
                uid = u;
            }
            if let Some(lit_len) = parse_literal_len(&line) {
                let read_len = lit_len.min(64 * 1024);
                let mut buf = vec![0u8; read_len];
                tokio::time::timeout(IMAP_IO_TIMEOUT, reader.read_exact(&mut buf)).await??;
                if lit_len > read_len {
                    // Drain excess if server ignored partial size
                    let mut drain = vec![0u8; lit_len - read_len];
                    tokio::time::timeout(IMAP_IO_TIMEOUT, reader.read_exact(&mut drain)).await??;
                }
                let upper = line.to_ascii_uppercase();
                if upper.contains("HEADER") {
                    header_bytes = Some(buf);
                } else if upper.contains("TEXT") {
                    body_bytes = Some(buf);
                } else if header_bytes.is_none() {
                    header_bytes = Some(buf);
                } else if body_bytes.is_none() {
                    body_bytes = Some(buf);
                }
            }
            if line.starts_with(&format!("{tag} ")) {
                break;
            }
        }

        if let Some(hdr_buf) = header_bytes {
            let header_str = String::from_utf8_lossy(&hdr_buf);
            let body_raw = body_bytes
                .map(|b| String::from_utf8_lossy(&b).to_string())
                .unwrap_or_default();
            if let Some(parsed) = parse_header_and_body(&uid, &header_str, &body_raw) {
                results.push(parsed);
            }
        }
    }

    let _ = send_cmd(&mut reader, "A9", "LOGOUT").await;
    Ok(results)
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

async fn send_cmd<S: AsyncBufReadExt + AsyncWriteExt + Unpin>(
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

fn imap_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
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

pub fn parse_header_and_body(uid: &str, raw_headers: &str, raw_body: &str) -> Option<ParsedEmail> {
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

    let mut message_id = String::new();
    let mut from_raw = String::new();
    let mut subject_raw = String::new();
    let mut date_raw = String::new();

    for line in unfolded {
        let Some((k, v)) = line.split_once(':') else { continue };
        let val = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "message-id" => message_id = val.to_string(),
            "from" => from_raw = val.to_string(),
            "subject" => subject_raw = val.to_string(),
            "date" => date_raw = val.to_string(),
            _ => {}
        }
    }

    let (from_name, from_email) = parse_from_header(&decode_rfc2047(&from_raw));
    if from_email.is_empty() {
        return None;
    }
    let subject = decode_rfc2047(&subject_raw).trim().to_string();
    let received_at = DateTime::parse_from_rfc2822(date_raw.trim())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|_| Utc::now().timestamp());
    let ext_id = if message_id.is_empty() {
        format!("imap-uid:{uid}")
    } else {
        message_id
    };

    let clean_body = extract_plain_snippet(raw_body, 1200);
    let snippet = clean_body.chars().take(160).collect::<String>();

    Some(ParsedEmail {
        uid: uid.to_string(),
        message_id: ext_id,
        from_name,
        from_email,
        subject,
        snippet,
        body: clean_body,
        received_at,
    })
}

/// Decodes RFC 2047 MIME encoded words (`=?UTF-8?Q?...?=` and `=?UTF-8?B?...?=`),
/// crucial for Norwegian `æøå` in Gmail subjects & sender names.
pub fn decode_rfc2047(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // Per RFC 2047, whitespace solely between adjacent encoded words is ignored
        if !before.trim().is_empty() || out.is_empty() {
            out.push_str(before);
        }
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after_start[..end];
        let parts: Vec<&str> = token.splitn(3, '?').collect();
        if parts.len() == 3 {
            let enc = parts[1].to_ascii_uppercase();
            let payload = parts[2];
            let decoded_bytes = match enc.as_str() {
                "B" => B64.decode(payload).ok(),
                "Q" => Some(decode_q_encoding(payload)),
                _ => None,
            };
            if let Some(bytes) = decoded_bytes {
                out.push_str(&String::from_utf8_lossy(&bytes));
            } else {
                out.push_str(&rest[start..start + 2 + end + 2]);
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_start[end + 2..];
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

pub fn parse_from_header(from: &str) -> (String, String) {
    if let (Some(lt), Some(gt)) = (from.find('<'), from.rfind('>')) {
        if lt < gt {
            let name = from[..lt].trim().trim_matches('"').trim().to_string();
            let email = from[lt + 1..gt].trim().to_ascii_lowercase();
            return (name, email);
        }
    }
    let trimmed = from.trim().trim_matches('"').to_ascii_lowercase();
    if trimmed.contains('@') {
        (String::new(), trimmed)
    } else {
        (String::new(), String::new())
    }
}

/// Extracts a clean, readable plain-text snippet from raw IMAP BODY[TEXT] (handles HTML tags & MIME noise).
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
    let joined = filtered.join(" ");
    // Strip HTML tags crudely but safely
    let mut plain = String::with_capacity(joined.len());
    let mut in_tag = false;
    for ch in joined.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                plain.push(' ');
            }
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }
    // Collapse whitespace
    let collapsed: String = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_norwegian_rfc2047_q_and_b_headers() {
        let q = "=?UTF-8?Q?Bekreftelse_p=C3=A5_Oslo-tur_28._desember?=";
        assert_eq!(decode_rfc2047(q), "Bekreftelse på Oslo-tur 28. desember");

        let b = "=?UTF-8?B?U8O4c3RlciBTw7hyZW5zZW4=?= <soster@example.no>";
        let (name, email) = parse_from_header(&decode_rfc2047(b));
        assert_eq!(name, "Søster Sørensen");
        assert_eq!(email, "soster@example.no");
    }

    #[test]
    fn parses_headers_and_strips_html_noise() {
        let hdr = "Message-ID: <abc123@sas.no>\r\nFrom: \"SAS Norge\" <no-reply@sas.no>\r\nSubject: =?UTF-8?Q?Billett_p=C3=A5_plass?=\r\nDate: Fri, 25 Dec 2026 12:00:00 +0100\r\n";
        let body = "<html><body><p>Hei! Din billett til <b>Oslo</b> er klar.</p></body></html>";
        let parsed = parse_header_and_body("42", hdr, body).unwrap();
        assert_eq!(parsed.message_id, "<abc123@sas.no>");
        assert_eq!(parsed.from_email, "no-reply@sas.no");
        assert_eq!(parsed.subject, "Billett på plass");
        assert!(parsed.snippet.contains("Din billett til Oslo er klar."));
        assert!(!parsed.snippet.contains("<b>"));
    }
}
