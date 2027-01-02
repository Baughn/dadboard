use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{Datelike, NaiveDate, Timelike, Weekday};
use rustls_pki_types::ServerName;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::db::{
    Birthday, BoardMessage, BoardSnapshot, Database, DigestState, TabletTelemetry, oslo_datetime,
    oslo_offset_secs, upcoming_birthday_occurrence,
};

const SMTP_IO_TIMEOUT: Duration = Duration::from_secs(20);
const SMTP_DATA_TERM_TIMEOUT: Duration = Duration::from_secs(300); // RFC 5321 §4.5.3.2.6: up to 5 min
const FRESH_SCREENSHOT_MAX_AGE_SECS: i64 = 600;
const DIGEST_RECENT_WINDOW_SECS: i64 = 7 * 86_400;
pub const MAX_WEEKLY_ATTEMPTS: i64 = 3;
pub const RETRY_BACKOFF_SECS: i64 = 1800; // 30 minutes between retries

#[derive(Debug, Clone)]
pub struct DigestConfig {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_user: String,
    pub smtp_pass: String,
    pub from_addr: String,
    pub recipients: Vec<String>,
    pub weekday: Weekday,
    pub hour: u32,
    pub minute: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DigestSendReport {
    pub sent_at: i64,
    pub recipient_count: usize,
    pub screenshot_attached: bool,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SmtpOutcome {
    Accepted,
    /// The full DATA block + `\r\n.\r\n` was flushed, then the final reply timed out or dropped.
    /// Treat as sent to avoid duplicate emails, and surface a warning in logs/state.
    UncertainAfterData(String),
}

impl DigestConfig {
    /// Reads optional weekly email digest config from environment variables:
    /// - `DADBOARD_DIGEST_TO`: comma-separated strict recipient allowlist (required; fails closed if empty)
    /// - `DADBOARD_DIGEST_SCHEDULE`: optional `"<Mon..Sun> <HH:MM>"` in Europe/Oslo time (default `"Sun 08:00"`)
    /// - `DADBOARD_SMTP_HOST` / `DADBOARD_SMTP_PORT` (defaults: `smtp.gmail.com` / `465`)
    /// - `DADBOARD_SMTP_USER` / `DADBOARD_SMTP_PASS` (defaults to `DADBOARD_IMAP_USER` / `DADBOARD_IMAP_PASS`)
    /// - `DADBOARD_SMTP_FROM` (defaults to `DADBOARD_SMTP_USER`)
    pub fn from_env() -> Option<Self> {
        let raw_to = std::env::var("DADBOARD_DIGEST_TO").ok()?;
        let recipients = parse_recipient_allowlist(&raw_to);
        if recipients.is_empty() {
            return None;
        }
        let smtp_user = std::env::var("DADBOARD_SMTP_USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("DADBOARD_IMAP_USER")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?
            .trim()
            .to_string();
        let smtp_pass = std::env::var("DADBOARD_SMTP_PASS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("DADBOARD_IMAP_PASS")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?
            .trim()
            .to_string();
        let from_addr = std::env::var("DADBOARD_SMTP_FROM")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| smtp_user.clone())
            .trim()
            .to_string();
        if !is_valid_email_addr(&from_addr) {
            tracing::warn!("DADBOARD_SMTP_FROM / SMTP user is not a valid email address; digest disabled");
            return None;
        }
        let smtp_host = std::env::var("DADBOARD_SMTP_HOST")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "smtp.gmail.com".to_string())
            .trim()
            .to_string();
        let smtp_port = std::env::var("DADBOARD_SMTP_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(465);

        let schedule_raw = std::env::var("DADBOARD_DIGEST_SCHEDULE")
            .unwrap_or_else(|_| "Sun 08:00".to_string());
        let (weekday, hour, minute) = match parse_schedule(&schedule_raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!(%err, raw = %schedule_raw, "Invalid DADBOARD_DIGEST_SCHEDULE; falling back to Sun 08:00");
                (Weekday::Sun, 8, 0)
            }
        };

        Some(Self {
            smtp_host,
            smtp_port,
            smtp_user,
            smtp_pass,
            from_addr,
            recipients,
            weekday,
            hour,
            minute,
        })
    }

    pub fn schedule_label(&self) -> String {
        let day_no = match self.weekday {
            Weekday::Mon => "Mandag",
            Weekday::Tue => "Tirsdag",
            Weekday::Wed => "Onsdag",
            Weekday::Thu => "Torsdag",
            Weekday::Fri => "Fredag",
            Weekday::Sat => "Lørdag",
            Weekday::Sun => "Søndag",
        };
        format!("{day_no} kl. {:02}:{:02}", self.hour, self.minute)
    }
}

pub fn is_valid_email_addr(addr: &str) -> bool {
    let s = addr.trim();
    if s.is_empty() || s.len() > 254 {
        return false;
    }
    if s.bytes()
        .any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b'<' | b'>' | b',' | b';' | b'"' | b'\\'))
    {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

pub fn parse_recipient_allowlist(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', ';']) {
        let trimmed = part.trim();
        if is_valid_email_addr(trimmed) && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn parse_schedule(raw: &str) -> Result<(Weekday, u32, u32)> {
    let mut parts = raw.split_whitespace();
    let day_str = parts.next().context("missing weekday")?;
    let time_str = parts.next().context("missing HH:MM time")?;
    if parts.next().is_some() {
        bail!("unexpected extra tokens in schedule");
    }
    let weekday = match day_str.to_ascii_lowercase().as_str() {
        "mon" | "monday" | "man" | "mandag" => Weekday::Mon,
        "tue" | "tuesday" | "tir" | "tirsdag" => Weekday::Tue,
        "wed" | "wednesday" | "ons" | "onsdag" => Weekday::Wed,
        "thu" | "thursday" | "tor" | "torsdag" => Weekday::Thu,
        "fri" | "friday" | "fre" | "fredag" => Weekday::Fri,
        "sat" | "saturday" | "lør" | "lørdag" | "lor" | "lordag" => Weekday::Sat,
        "sun" | "sunday" | "søn" | "søndag" | "son" | "sondag" => Weekday::Sun,
        other => bail!("unknown weekday: {other}"),
    };
    let (h_str, m_str) = time_str.split_once(':').context("expected HH:MM")?;
    let hour: u32 = h_str.parse().context("invalid hour")?;
    let minute: u32 = m_str.parse().context("invalid minute")?;
    if hour > 23 || minute > 59 {
        bail!("time out of range: {hour:02}:{minute:02}");
    }
    Ok((weekday, hour, minute))
}

/// Returns `Some(iso_week_key)` (e.g. `"2027-W01"`) when `now_utc` is on or past the configured
/// Europe/Oslo weekday+time, that ISO week has not been sent yet, and the per-week retry cap
/// (`MAX_WEEKLY_ATTEMPTS = 3`, spaced at least `RETRY_BACKOFF_SECS = 30 min` apart) allows an attempt.
pub fn due_week_key(cfg: &DigestConfig, now_utc: i64, state: &DigestState) -> Option<String> {
    let oslo_dt = oslo_datetime(now_utc)?;
    if oslo_dt.weekday() != cfg.weekday {
        return None;
    }
    if (oslo_dt.hour(), oslo_dt.minute()) < (cfg.hour, cfg.minute) {
        return None;
    }
    let iw = oslo_dt.date().iso_week();
    let key = format!("{:04}-W{:02}", iw.year(), iw.week());
    if state.last_sent_week.as_deref() == Some(key.as_str()) {
        return None;
    }
    if state.last_attempt_week.as_deref() == Some(key.as_str()) {
        if state.attempt_count >= MAX_WEEKLY_ATTEMPTS {
            return None;
        }
        if let Some(last_at) = state.last_attempt_at {
            if now_utc.saturating_sub(last_at) < RETRY_BACKOFF_SECS {
                return None;
            }
        }
    }
    Some(key)
}

fn format_oslo_datetime(ts: i64) -> String {
    match oslo_datetime(ts) {
        Some(dt) => {
            let mon = month_short_no(dt.month());
            format!(
                "{}. {} {} kl. {:02}:{:02}",
                dt.day(),
                mon,
                dt.year(),
                dt.hour(),
                dt.minute()
            )
        }
        None => "—".to_string(),
    }
}

fn format_oslo_date(ts: i64) -> String {
    match oslo_datetime(ts) {
        Some(dt) => format!("{}. {} {}", dt.day(), month_short_no(dt.month()), dt.year()),
        None => "—".to_string(),
    }
}

fn month_short_no(m: u32) -> &'static str {
    match m {
        1 => "jan",
        2 => "feb",
        3 => "mar",
        4 => "apr",
        5 => "mai",
        6 => "jun",
        7 => "jul",
        8 => "aug",
        9 => "sep",
        10 => "okt",
        11 => "nov",
        12 => "des",
        _ => "?",
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn encode_rfc2047_b(s: &str) -> String {
    format!("=?UTF-8?B?{}?=", B64.encode(s.as_bytes()))
}

fn wrap_base64_76(bytes: &[u8]) -> String {
    let b64 = B64.encode(bytes);
    let mut out = String::with_capacity(b64.len() + b64.len() / 38 + 2);
    for chunk in b64.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

fn format_rfc2822_date(now_utc: i64) -> String {
    let offset = oslo_offset_secs(now_utc);
    let tz_label = if offset == 7200 { "+0200" } else { "+0100" };
    match oslo_datetime(now_utc) {
        Some(dt) => {
            let dow = match dt.weekday() {
                Weekday::Mon => "Mon",
                Weekday::Tue => "Tue",
                Weekday::Wed => "Wed",
                Weekday::Thu => "Thu",
                Weekday::Fri => "Fri",
                Weekday::Sat => "Sat",
                Weekday::Sun => "Sun",
            };
            let mon = match dt.month() {
                1 => "Jan",
                2 => "Feb",
                3 => "Mar",
                4 => "Apr",
                5 => "May",
                6 => "Jun",
                7 => "Jul",
                8 => "Aug",
                9 => "Sep",
                10 => "Oct",
                11 => "Nov",
                12 => "Dec",
                _ => "Jan",
            };
            format!(
                "{dow}, {:02} {mon} {:04} {:02}:{:02}:{:02} {tz_label}",
                dt.day(),
                dt.year(),
                dt.hour(),
                dt.minute(),
                dt.second()
            )
        }
        None => "Thu, 01 Jan 1970 00:00:00 +0000".to_string(),
    }
}

pub struct BuiltDigest {
    pub subject: String,
    pub raw_rfc5322: Vec<u8>,
    pub screenshot_attached: bool,
}

pub fn build_digest_email(
    from_addr: &str,
    recipients: &[String],
    now_utc: i64,
    board: &BoardSnapshot,
    digest_messages: &[BoardMessage],
    all_birthdays: &[Birthday],
    telemetry: &TabletTelemetry,
    tablet_online: bool,
    screenshot: Option<(i64, Vec<u8>)>,
) -> BuiltDigest {
    let date_label = format_oslo_date(now_utc);
    let subject = format!("Dadboard — Ukentlig oversikt ({date_label})");

    // Include the latest stored screenshot whenever available, always labeled with its capture date/time.
    let attached_screenshot: Option<(i64, Vec<u8>)> =
        screenshot.filter(|(_, bytes)| !bytes.is_empty());
    let screenshot_attached = attached_screenshot.is_some();
    let screenshot_caption: Option<String> = attached_screenshot.as_ref().map(|(ts, _)| {
        let captured = format_oslo_datetime(*ts);
        if tablet_online && now_utc.saturating_sub(*ts) <= FRESH_SCREENSHOT_MAX_AGE_SECS {
            format!("Skjermbilde fra tavlen (oppdatert {captured})")
        } else {
            format!(
                "Siste skjermbilde fra tavlen — sist oppdatert {captured} (nyere endringer vises på skjermen når tavlen er på nett)"
            )
        }
    });

    let status_text = if tablet_online {
        format!(
            "Tavlen er tilkoblet (versjon {}, batteri {}%, sist kontakt {}).",
            telemetry.active_version.as_deref().unwrap_or("—"),
            telemetry
                .battery_pct
                .map(|p| p.to_string())
                .unwrap_or_else(|| "—".to_string()),
            telemetry
                .last_heartbeat_at
                .map(format_oslo_datetime)
                .unwrap_or_else(|| "—".to_string())
        )
    } else {
        format!(
            "Tavlen er frakoblet akkurat nå (sist kontakt {}, batteri {}%).",
            telemetry
                .last_heartbeat_at
                .map(format_oslo_datetime)
                .unwrap_or_else(|| "ukjent".to_string()),
            telemetry
                .battery_pct
                .map(|p| p.to_string())
                .unwrap_or_else(|| "—".to_string())
        )
    };

    // Upcoming birthdays within next 60 days for family planning visibility
    let upcoming_60d: Vec<(NaiveDate, i32, &Birthday)> = match oslo_datetime(now_utc) {
        Some(dt) => {
            let today = dt.date();
            let mut list: Vec<(NaiveDate, i32, &Birthday)> = all_birthdays
                .iter()
                .filter_map(|b| {
                    upcoming_birthday_occurrence(b.month, b.day, today, 60)
                        .map(|(occ, yr)| (occ, yr, b))
                })
                .collect();
            list.sort_by(|a, b| (a.0, &a.2.name).cmp(&(b.0, &b.2.name)));
            list
        }
        None => Vec::new(),
    };

    // --- Plain text body ---
    let mut text = String::new();
    text.push_str(&format!("Dadboard — Ukentlig oversikt ({date_label})\n"));
    text.push_str("==============================================\n\n");
    text.push_str(&format!("STATUS:\n{status_text}\n"));
    if let Some(cap) = &screenshot_caption {
        text.push_str(&format!("SKJERMBILDE: {cap}\n"));
    }
    text.push('\n');

    text.push_str(&format!("PÅGÅENDE & VIKTIG ({}):\n", board.situations.len()));
    if board.situations.is_empty() {
        text.push_str("- Ingen aktive saker akkurat nå.\n");
    } else {
        for (idx, s) in board.situations.iter().enumerate() {
            let slot = if idx == 0 { "Forside" } else { "Åpne" };
            let ack = if s.acked_at.is_some() { "sett" } else { "ny" };
            text.push_str(&format!(
                "- [{slot}, {ack}] {} ({})\n  {}\n  Utløper: {}\n",
                s.title,
                s.status_badge,
                s.reassurance,
                format_oslo_datetime(s.expires_at)
            ));
        }
    }
    text.push('\n');

    text.push_str(&format!("I DAG & UKEN ({}):\n", board.events.len()));
    if board.events.is_empty() {
        text.push_str("- Ingen avtaler eller bursdager de neste 14 dagene.\n");
    } else {
        for ev in &board.events {
            let when = if ev.all_day {
                format_oslo_date(ev.starts_at)
            } else {
                format_oslo_datetime(ev.starts_at)
            };
            let note = if ev.notes.is_empty() {
                String::new()
            } else {
                format!(" — {}", ev.notes)
            };
            text.push_str(&format!("- {when}: {}{note}\n", ev.title));
        }
    }
    text.push('\n');

    let unseen_msg_count = digest_messages.iter().filter(|m| m.acked_at.is_none()).count();
    let msg_heading_suffix = if digest_messages.is_empty() {
        "0".to_string()
    } else if unseen_msg_count > 0 {
        format!("{} — {} ikke sett", digest_messages.len(), unseen_msg_count)
    } else {
        format!("{} — alle sett", digest_messages.len())
    };
    text.push_str(&format!("MELDINGER PÅ TAVLEN ({msg_heading_suffix}):\n"));
    if digest_messages.is_empty() {
        text.push_str("- Ingen nye eller uleste meldinger den siste uken.\n");
    } else {
        for m in digest_messages {
            let on_home = board.messages.iter().take(2).any(|bm| bm.id == m.id);
            let slot = if on_home { "Forside" } else { "Åpne" };
            let status = match m.acked_at {
                Some(ts) => format!("✓ sett {}", format_oslo_date(ts)),
                None => "IKKE SETT ENNÅ".to_string(),
            };
            let when = format_oslo_date(m.approved_at.unwrap_or(m.received_at));
            text.push_str(&format!(
                "- [{slot}, {status}, {when}] {}: {}\n",
                m.sender, m.summary
            ));
        }
    }
    text.push('\n');

    if !upcoming_60d.is_empty() {
        text.push_str("KOMMENDE BURSDAGER (NESTE 60 DAGER):\n");
        for (occ, yr, b) in &upcoming_60d {
            let age = b
                .birth_year
                .filter(|by| *yr > *by)
                .map(|by| format!(" (fyller {} år)", yr - by))
                .unwrap_or_default();
            let self_tag = if b.is_self { " [Pappas dag]" } else { "" };
            text.push_str(&format!(
                "- {:02}.{:02}: {}{age}{self_tag}\n",
                occ.day(),
                occ.month(),
                b.name
            ));
        }
        text.push('\n');
    }

    // --- HTML body ---
    let mut html = String::new();
    html.push_str(
        "<!doctype html><html lang=\"no\"><body style=\"margin:0;padding:20px;background:#FAF8F4;color:#1A1A1A;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;\">",
    );
    html.push_str("<div style=\"max-width:680px;margin:0 auto;background:#FFFFFF;border:1px solid #E2DDD2;border-radius:14px;padding:22px;\">");
    html.push_str(&format!(
        "<h1 style=\"margin:0 0 8px;font-size:22px;\">Dadboard — Ukentlig oversikt ({})</h1>",
        escape_html(&date_label)
    ));
    html.push_str(&format!(
        "<p style=\"margin:0 0 16px;padding:10px 14px;border-radius:10px;background:{};color:{};font-size:14px;\">{}</p>",
        if tablet_online { "#E3F3EA" } else { "#FBF0E4" },
        if tablet_online { "#1D6B42" } else { "#8C4A18" },
        escape_html(&status_text)
    ));
    if let Some(cap) = &screenshot_caption {
        html.push_str(&format!(
            "<div style=\"margin:0 0 18px;\">\
             <div style=\"font-size:13px;font-weight:600;color:#4A463F;margin-bottom:6px;\">{}</div>\
             <img src=\"cid:dadboard-screen@dadboard\" alt=\"Dadboard skjermbilde\" style=\"width:100%;border-radius:10px;border:1px solid #D8D1C4;display:block;\" />\
             </div>",
            escape_html(cap)
        ));
    }

    // Situations HTML
    html.push_str(&format!(
        "<h2 style=\"margin:16px 0 8px;font-size:17px;border-bottom:2px solid #1D6B42;padding-bottom:4px;\">Pågående &amp; Viktig ({})</h2>",
        board.situations.len()
    ));
    if board.situations.is_empty() {
        html.push_str("<p style=\"color:#5B5852;font-size:14px;\">Ingen aktive saker akkurat nå.</p>");
    } else {
        for (idx, s) in board.situations.iter().enumerate() {
            let slot = if idx == 0 { "Forside" } else { "Åpne" };
            let ack = if s.acked_at.is_some() { "✓ Sett" } else { "Ny" };
            html.push_str(&format!(
                "<div style=\"background:#FAF8F4;border:1px solid #C8DFD0;border-radius:10px;padding:10px 12px;margin-bottom:8px;\">\
                 <div style=\"font-weight:700;font-size:15px;\">{} <span style=\"font-weight:600;color:#1D6B42;\">({})</span></div>\
                 <div style=\"font-size:14px;color:#4A463F;margin-top:4px;\">{}</div>\
                 <div style=\"font-size:12px;color:#6E6A63;margin-top:4px;\">{} · {} · Utløper {}</div>\
                 </div>",
                escape_html(&s.title),
                escape_html(&s.status_badge),
                escape_html(&s.reassurance),
                slot,
                ack,
                escape_html(&format_oslo_datetime(s.expires_at))
            ));
        }
    }

    // Events HTML
    html.push_str(&format!(
        "<h2 style=\"margin:16px 0 8px;font-size:17px;border-bottom:2px solid #22559C;padding-bottom:4px;\">I dag &amp; Uken ({})</h2>",
        board.events.len()
    ));
    if board.events.is_empty() {
        html.push_str("<p style=\"color:#5B5852;font-size:14px;\">Ingen avtaler eller bursdager de neste 14 dagene.</p>");
    } else {
        for ev in &board.events {
            let is_bday = ev.kind.as_deref() == Some("birthday");
            let when = if ev.all_day {
                format_oslo_date(ev.starts_at)
            } else {
                format_oslo_datetime(ev.starts_at)
            };
            let style = if is_bday {
                "background:#FFF8E7;border:1.5px solid #D99B26;border-left:6px solid #C85A32;border-radius:10px;padding:9px 12px;margin-bottom:8px;"
            } else {
                "background:#FAF8F4;border:1px solid #D8D1C4;border-radius:10px;padding:9px 12px;margin-bottom:8px;"
            };
            html.push_str(&format!(
                "<div style=\"{style}\"><div style=\"font-weight:700;font-size:15px;\">{}</div>\
                 <div style=\"font-size:13px;color:#4A463F;margin-top:2px;\">{}{}</div></div>",
                escape_html(&ev.title),
                escape_html(&when),
                if ev.notes.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", escape_html(&ev.notes))
                }
            ));
        }
    }

    // Messages HTML (all approved messages from last 7 days + all unacknowledged regardless of age)
    html.push_str(&format!(
        "<h2 style=\"margin:16px 0 8px;font-size:17px;border-bottom:2px solid #8C4A18;padding-bottom:4px;\">Meldinger på tavlen ({})</h2>",
        escape_html(&msg_heading_suffix)
    ));
    if digest_messages.is_empty() {
        html.push_str("<p style=\"color:#5B5852;font-size:14px;\">Ingen nye eller uleste meldinger den siste uken.</p>");
    } else {
        for m in digest_messages {
            let on_home = board.messages.iter().take(2).any(|bm| bm.id == m.id);
            let slot = if on_home { "Forside" } else { "Åpne" };
            let when = format_oslo_date(m.approved_at.unwrap_or(m.received_at));
            let (badge_html, card_border) = match m.acked_at {
                Some(ts) => (
                    format!(
                        "<span style=\"display:inline-block;padding:2px 8px;border-radius:999px;background:#E3F3EA;color:#1D6B42;font-size:12px;font-weight:600;\">✓ Sett {}</span>",
                        escape_html(&format_oslo_date(ts))
                    ),
                    "1px solid #D8D1C4",
                ),
                None => (
                    "<span style=\"display:inline-block;padding:2px 8px;border-radius:999px;background:#FBF0E4;color:#8C4A18;font-size:12px;font-weight:700;\">Ikke sett ennå</span>"
                        .to_string(),
                    "1.5px solid #E3BE94",
                ),
            };
            html.push_str(&format!(
                "<div style=\"background:#FAF8F4;border:{card_border};border-radius:10px;padding:9px 12px;margin-bottom:8px;\">\
                 <div style=\"font-weight:700;font-size:14px;\">{} <span style=\"font-weight:500;color:#6E6A63;\">({slot} · {})</span> {badge_html}</div>\
                 <div style=\"font-size:14px;color:#4A463F;margin-top:3px;\">{}</div></div>",
                escape_html(&m.sender),
                escape_html(&when),
                escape_html(&m.summary)
            ));
        }
    }

    if !upcoming_60d.is_empty() {
        html.push_str("<h2 style=\"margin:16px 0 8px;font-size:17px;border-bottom:2px solid #C85A32;padding-bottom:4px;\">🎂 Kommende bursdager (neste 60 dager)</h2><ul style=\"margin:6px 0 0;padding-left:20px;font-size:14px;\">");
        for (occ, yr, b) in &upcoming_60d {
            let age = b
                .birth_year
                .filter(|by| *yr > *by)
                .map(|by| format!(" (fyller {} år)", yr - by))
                .unwrap_or_default();
            let self_tag = if b.is_self { " — <em>Pappas dag</em>" } else { "" };
            html.push_str(&format!(
                "<li style=\"margin-bottom:4px;\"><strong>{:02}.{:02}</strong> — {}{}{}</li>",
                occ.day(),
                occ.month(),
                escape_html(&b.name),
                escape_html(&age),
                self_tag
            ));
        }
        html.push_str("</ul>");
    }

    html.push_str("</div></body></html>");

    // --- Assemble RFC 5322 + MIME message ---
    let mixed_boundary = format!("dadboard-mixed-{now_utc}");
    let alt_boundary = format!("dadboard-alt-{now_utc}");
    let mut raw = String::new();
    raw.push_str(&format!("From: Dadboard <{from_addr}>\r\n"));
    raw.push_str(&format!("To: {}\r\n", recipients.join(", ")));
    raw.push_str(&format!("Subject: {}\r\n", encode_rfc2047_b(&subject)));
    raw.push_str(&format!("Date: {}\r\n", format_rfc2822_date(now_utc)));
    raw.push_str(&format!("Message-ID: <dadboard-digest-{now_utc}@dadboard.local>\r\n"));
    raw.push_str("MIME-Version: 1.0\r\n");
    raw.push_str(&format!(
        "Content-Type: multipart/related; boundary=\"{mixed_boundary}\"\r\n\r\n"
    ));

    // Part 1: multipart/alternative (plain + html)
    raw.push_str(&format!("--{mixed_boundary}\r\n"));
    raw.push_str(&format!(
        "Content-Type: multipart/alternative; boundary=\"{alt_boundary}\"\r\n\r\n"
    ));

    raw.push_str(&format!("--{alt_boundary}\r\n"));
    raw.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
    raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    raw.push_str(&wrap_base64_76(text.as_bytes()));

    raw.push_str(&format!("--{alt_boundary}\r\n"));
    raw.push_str("Content-Type: text/html; charset=\"utf-8\"\r\n");
    raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    raw.push_str(&wrap_base64_76(html.as_bytes()));

    raw.push_str(&format!("--{alt_boundary}--\r\n"));

    // Part 2 (optional): latest PixelCopy JPEG inline attachment (with timestamp caption)
    if let Some((_, jpeg)) = attached_screenshot {
        raw.push_str(&format!("--{mixed_boundary}\r\n"));
        raw.push_str("Content-Type: image/jpeg; name=\"dadboard-skjermbilde.jpg\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n");
        raw.push_str("Content-Disposition: inline; filename=\"dadboard-skjermbilde.jpg\"\r\n");
        raw.push_str("Content-ID: <dadboard-screen@dadboard>\r\n\r\n");
        raw.push_str(&wrap_base64_76(&jpeg));
    }

    raw.push_str(&format!("--{mixed_boundary}--\r\n"));

    BuiltDigest {
        subject,
        raw_rfc5322: raw.into_bytes(),
        screenshot_attached,
    }
}

pub async fn send_weekly_digest_now(
    cfg: &DigestConfig,
    db: &Database,
    family_contacts: &[crate::db::FamilyContact],
    tablet_online: bool,
    now_utc: i64,
    week_key_to_mark: Option<&str>,
) -> Result<DigestSendReport> {
    let board = db.board_snapshot(now_utc, family_contacts.to_vec())?;
    let digest_messages = db.list_digest_messages(now_utc - DIGEST_RECENT_WINDOW_SECS)?;
    let all_birthdays = db.list_all_birthdays()?;
    let telemetry = db.get_telemetry()?;
    let screenshot = db.get_screenshot()?;

    // Record scheduled attempt BEFORE sending, and abort if persistence fails so we can never retry-storm.
    if let Some(wk) = week_key_to_mark {
        db.record_digest_attempt(now_utc, wk)
            .context("persist weekly digest attempt before SMTP send")?;
    }

    let built = build_digest_email(
        &cfg.from_addr,
        &cfg.recipients,
        now_utc,
        &board,
        &digest_messages,
        &all_birthdays,
        &telemetry,
        tablet_online,
        screenshot,
    );

    match send_via_smtps(cfg, &built.raw_rfc5322).await {
        Ok(SmtpOutcome::Accepted) => {
            db.record_digest_sent(now_utc, week_key_to_mark, None)
                .context("persist weekly digest sent state")?;
            Ok(DigestSendReport {
                sent_at: now_utc,
                recipient_count: cfg.recipients.len(),
                screenshot_attached: built.screenshot_attached,
                subject: built.subject,
                warning: None,
            })
        }
        Ok(SmtpOutcome::UncertainAfterData(detail)) => {
            let warn = format!(
                "No final SMTP reply after sending email body ({detail}); counted as sent to avoid duplicates"
            );
            tracing::warn!(%warn, "Weekly digest post-DATA reply lost/timed out");
            db.record_digest_sent(now_utc, week_key_to_mark, Some(&warn))
                .context("persist uncertain weekly digest sent state")?;
            Ok(DigestSendReport {
                sent_at: now_utc,
                recipient_count: cfg.recipients.len(),
                screenshot_attached: built.screenshot_attached,
                subject: built.subject,
                warning: Some(warn),
            })
        }
        Err(err) => {
            let _ = db.record_digest_error(&err.to_string());
            Err(err)
        }
    }
}

async fn send_via_smtps(cfg: &DigestConfig, raw_rfc5322: &[u8]) -> Result<SmtpOutcome> {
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
        SMTP_IO_TIMEOUT,
        TcpStream::connect((cfg.smtp_host.as_str(), cfg.smtp_port)),
    )
    .await
    .context("SMTP TCP connect timeout")?
    .with_context(|| format!("connect to {}:{}", cfg.smtp_host, cfg.smtp_port))?;

    let server_name = ServerName::try_from(cfg.smtp_host.clone())
        .map_err(|_| anyhow::anyhow!("invalid SMTP TLS hostname: {}", cfg.smtp_host))?;
    let tls = tokio::time::timeout(SMTP_IO_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .context("SMTP TLS handshake timeout")?
        .context("SMTP TLS handshake failed")?;

    smtp_session_with_timeouts(
        tls,
        &cfg.smtp_user,
        &cfg.smtp_pass,
        &cfg.from_addr,
        &cfg.recipients,
        raw_rfc5322,
        SMTP_IO_TIMEOUT,
        SMTP_DATA_TERM_TIMEOUT,
    )
    .await
}

async fn smtp_session_with_timeouts<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    user: &str,
    pass: &str,
    from_addr: &str,
    recipients: &[String],
    raw_rfc5322: &[u8],
    io_timeout: Duration,
    data_term_timeout: Duration,
) -> Result<SmtpOutcome> {
    if recipients.is_empty() {
        bail!("no recipients configured");
    }
    if !is_valid_email_addr(from_addr) {
        bail!("invalid MAIL FROM address");
    }
    for r in recipients {
        if !is_valid_email_addr(r) {
            bail!("invalid RCPT TO address: {r}");
        }
    }

    let mut reader = BufReader::new(stream);
    let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
    if code != 220 {
        bail!("unexpected SMTP greeting ({code}): {text}");
    }

    send_smtp_cmd(&mut reader, "EHLO dadboard.local", io_timeout).await?;
    let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
    if code != 250 {
        bail!("EHLO rejected ({code}): {text}");
    }

    let mut auth_buf = Vec::with_capacity(user.len() + pass.len() + 2);
    auth_buf.push(0);
    auth_buf.extend_from_slice(user.as_bytes());
    auth_buf.push(0);
    auth_buf.extend_from_slice(pass.as_bytes());
    let auth_b64 = B64.encode(&auth_buf);
    send_smtp_cmd(&mut reader, &format!("AUTH PLAIN {auth_b64}"), io_timeout).await?;
    let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
    if code != 235 {
        bail!("SMTP AUTH PLAIN failed ({code}): {text}");
    }

    send_smtp_cmd(&mut reader, &format!("MAIL FROM:<{from_addr}>"), io_timeout).await?;
    let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
    if code != 250 {
        bail!("MAIL FROM rejected ({code}): {text}");
    }

    for rcpt in recipients {
        send_smtp_cmd(&mut reader, &format!("RCPT TO:<{rcpt}>"), io_timeout).await?;
        let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
        if code != 250 && code != 251 {
            bail!("RCPT TO <{rcpt}> rejected ({code}): {text}");
        }
    }

    send_smtp_cmd(&mut reader, "DATA", io_timeout).await?;
    let (code, text) = read_smtp_reply(&mut reader, io_timeout).await?;
    if code != 354 {
        bail!("DATA rejected ({code}): {text}");
    }

    // RFC 5321 §4.5.2 dot-stuffing + end-of-data marker
    let stuffed = dot_stuff_crlf(raw_rfc5322);
    tokio::time::timeout(io_timeout, reader.get_mut().write_all(&stuffed))
        .await
        .context("SMTP DATA write timeout")?
        .context("SMTP DATA write failed")?;
    tokio::time::timeout(io_timeout, reader.get_mut().write_all(b"\r\n.\r\n"))
        .await
        .context("SMTP DATA end timeout")?
        .context("SMTP DATA end failed")?;
    tokio::time::timeout(io_timeout, reader.get_mut().flush())
        .await
        .context("SMTP DATA flush timeout")?
        .context("SMTP DATA flush failed")?;

    // Wait up to 5 min for final acceptance; if reply times out or drops AFTER full DATA was sent,
    // treat as sent-with-warning rather than retrying and risking duplicate emails.
    match read_smtp_reply(&mut reader, data_term_timeout).await {
        Ok((250, _)) => {
            let _ = send_smtp_cmd(&mut reader, "QUIT", io_timeout).await;
            let _ = read_smtp_reply(&mut reader, io_timeout).await;
            Ok(SmtpOutcome::Accepted)
        }
        Ok((code, text)) => {
            bail!("SMTP message rejected ({code}): {text}");
        }
        Err(err) => Ok(SmtpOutcome::UncertainAfterData(err.to_string())),
    }
}

async fn send_smtp_cmd<S: AsyncRead + AsyncWrite + Unpin>(
    reader: &mut BufReader<S>,
    cmd: &str,
    io_timeout: Duration,
) -> Result<()> {
    let line = format!("{cmd}\r\n");
    tokio::time::timeout(io_timeout, reader.get_mut().write_all(line.as_bytes()))
        .await
        .context("SMTP write timeout")?
        .context("SMTP write failed")?;
    tokio::time::timeout(io_timeout, reader.get_mut().flush())
        .await
        .context("SMTP flush timeout")?
        .context("SMTP flush failed")?;
    Ok(())
}

async fn read_smtp_reply<S: AsyncRead + AsyncWrite + Unpin>(
    reader: &mut BufReader<S>,
    io_timeout: Duration,
) -> Result<(u16, String)> {
    let mut lines = Vec::new();
    let mut code_out = None;
    for _ in 0..64 {
        let mut line = String::new();
        let n = tokio::time::timeout(io_timeout, reader.read_line(&mut line))
            .await
            .context("SMTP read timeout")?
            .context("SMTP read failed")?;
        if n == 0 {
            bail!("SMTP server closed connection unexpectedly");
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 3 {
            bail!("malformed SMTP reply: {trimmed:?}");
        }
        let code: u16 = trimmed[..3]
            .parse()
            .with_context(|| format!("non-numeric SMTP reply code: {trimmed:?}"))?;
        code_out = Some(code);
        lines.push(trimmed.to_string());
        if trimmed.as_bytes().get(3) != Some(&b'-') {
            break;
        }
    }
    Ok((code_out.unwrap_or(0), lines.join(" | ")))
}

fn dot_stuff_crlf(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + 32);
    let mut at_line_start = true;
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        if b == b'\r' {
            out.push(b'\r');
            if i + 1 < input.len() && input[i + 1] == b'\n' {
                out.push(b'\n');
                i += 2;
            } else {
                out.push(b'\n');
                i += 1;
            }
            at_line_start = true;
            continue;
        }
        if b == b'\n' {
            out.push(b'\r');
            out.push(b'\n');
            at_line_start = true;
            i += 1;
            continue;
        }
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = false;
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewBirthday, NewEvent, NewMessage, NewSituation};
    use tokio::net::TcpListener;

    #[test]
    fn parses_allowlist_and_rejects_header_injection() {
        let list = parse_recipient_allowlist(
            "familie@example.com, bad\r\nBcc:evil@example.com, <angle@example.com>, venn@example.org, FAMILIE@EXAMPLE.COM",
        );
        assert_eq!(list, vec!["familie@example.com", "venn@example.org"]);
        assert!(!is_valid_email_addr("no-domain@localhost"));
        assert!(!is_valid_email_addr("a b@example.com"));
        assert!(is_valid_email_addr("first.last@online.no"));
    }

    #[test]
    fn schedule_parsing_and_weekly_due_window() {
        assert_eq!(parse_schedule("Sun 18:00").unwrap(), (Weekday::Sun, 18, 0));
        assert_eq!(parse_schedule("Mandag 08:30").unwrap(), (Weekday::Mon, 8, 30));
        assert!(parse_schedule("Invalid 12:00").is_err());
        assert!(parse_schedule("Sun 25:00").is_err());

        let cfg = DigestConfig {
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            smtp_user: "sender@example.com".into(),
            smtp_pass: "secret".into(),
            from_addr: "sender@example.com".into(),
            recipients: vec!["familie@example.com".into()],
            weekday: Weekday::Sun,
            hour: 18,
            minute: 0,
        };
        // 2027-01-03 is a Sunday (CET = UTC+1)
        let sun_1759 = NaiveDate::from_ymd_opt(2027, 1, 3)
            .unwrap()
            .and_hms_opt(16, 59, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let sun_1800 = NaiveDate::from_ymd_opt(2027, 1, 3)
            .unwrap()
            .and_hms_opt(17, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let mon_1900 = NaiveDate::from_ymd_opt(2027, 1, 4)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();

        let empty = DigestState::default();
        assert_eq!(due_week_key(&cfg, sun_1759, &empty), None);
        let wk = due_week_key(&cfg, sun_1800, &empty).expect("due at Sunday 18:00 CET");
        assert_eq!(wk, "2026-W53");
        // Already sent this week -> None
        let sent = DigestState {
            last_sent_week: Some(wk.clone()),
            ..Default::default()
        };
        assert_eq!(due_week_key(&cfg, sun_1800 + 600, &sent), None);
        // Wrong weekday -> None
        assert_eq!(due_week_key(&cfg, mon_1900, &empty), None);

        // Retry cap & 30-minute backoff persisted in SQLite prevent per-minute retry storms
        let db = Database::open_in_memory().unwrap();
        // Attempt 1 recorded at 18:00
        assert_eq!(db.record_digest_attempt(sun_1800, &wk).unwrap(), 1);
        let st1 = db.get_digest_state().unwrap();
        // 1 min and 29m59s later -> blocked by 30-min backoff
        assert_eq!(due_week_key(&cfg, sun_1800 + 60, &st1), None);
        assert_eq!(due_week_key(&cfg, sun_1800 + RETRY_BACKOFF_SECS - 1, &st1), None);
        // 30 min later -> attempt 2 allowed
        assert_eq!(due_week_key(&cfg, sun_1800 + RETRY_BACKOFF_SECS, &st1), Some(wk.clone()));
        assert_eq!(db.record_digest_attempt(sun_1800 + RETRY_BACKOFF_SECS, &wk).unwrap(), 2);
        let st2 = db.get_digest_state().unwrap();
        assert_eq!(due_week_key(&cfg, sun_1800 + RETRY_BACKOFF_SECS + 60, &st2), None);
        assert_eq!(due_week_key(&cfg, sun_1800 + 2 * RETRY_BACKOFF_SECS, &st2), Some(wk.clone()));
        // Attempt 3 recorded -> capped at MAX_WEEKLY_ATTEMPTS (3) for rest of the week!
        assert_eq!(db.record_digest_attempt(sun_1800 + 2 * RETRY_BACKOFF_SECS, &wk).unwrap(), 3);
        let st3 = db.get_digest_state().unwrap();
        assert_eq!(due_week_key(&cfg, sun_1800 + 4 * RETRY_BACKOFF_SECS, &st3), None);

        // Next Sunday (new ISO week) resets cleanly and allows attempt 1 again
        let next_sun_1800 = sun_1800 + 7 * 86_400;
        let next_wk = due_week_key(&cfg, next_sun_1800, &st3).expect("new week should be due");
        assert_eq!(next_wk, "2027-W01");
        assert_eq!(db.record_digest_attempt(next_sun_1800, &next_wk).unwrap(), 1);
    }

    #[test]
    fn builds_digest_with_timestamped_screenshot_online_and_offline() {
        let db = Database::open_in_memory().unwrap();
        let now = NaiveDate::from_ymd_opt(2027, 1, 3)
            .unwrap()
            .and_hms_opt(17, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();

        db.create_situation(
            &NewSituation {
                title: "Tur til Oslo".into(),
                status_badge: "✓ Ordnet".into(),
                reassurance: "Alt er klart.".into(),
                expires_at: now + 86_400,
                created_by: "Familie".into(),
                priority: 0,
            },
            now,
        )
        .unwrap();
        db.create_event(
            &NewEvent {
                title: "Legetime".into(),
                starts_at: now + 7200,
                ends_at: None,
                notes: "Helsesenteret".into(),
                created_by: "Familie".into(),
            },
            now,
        )
        .unwrap();
        db.create_birthday(
            &NewBirthday {
                name: "Kari".into(),
                month: 1,
                day: 25,
                birth_year: Some(1980),
                notes: "".into(),
                is_self: false,
                created_by: "Familie".into(),
            },
            now,
        )
        .unwrap();
        // 1) Recent (<7d) acked message -> INCLUDED
        let recent_acked = db
            .create_message_at(
                &NewMessage {
                    kind: "family_note".into(),
                    sender: "Ola".into(),
                    subject: "Hei".into(),
                    summary: "Ringer i kveld".into(),
                    body: "Ringer i kveld".into(),
                    received_at: now - 2 * 86_400,
                    approved: true,
                    external_id: None,
                },
                now - 2 * 86_400,
            )
            .unwrap();
        db.ack_item("message", recent_acked.id, now - 86_400).unwrap();

        // 2) Old (>30d) un-acked approved message -> INCLUDED (so family sees Dad missed it)
        db.create_message_at(
            &NewMessage {
                kind: "email".into(),
                sender: "Gammel Ulest".into(),
                subject: "Viktig".into(),
                summary: "Ulest gammel melding".into(),
                body: "Ulest gammel melding".into(),
                received_at: now - 40 * 86_400,
                approved: true,
                external_id: None,
            },
            now - 40 * 86_400,
        )
        .unwrap();

        // 3) Old (>30d) acked message -> EXCLUDED
        let old_acked = db
            .create_message_at(
                &NewMessage {
                    kind: "family_note".into(),
                    sender: "Gammel Sett".into(),
                    subject: "Gammel".into(),
                    summary: "Skal ikke vises".into(),
                    body: "Skal ikke vises".into(),
                    received_at: now - 40 * 86_400,
                    approved: true,
                    external_id: None,
                },
                now - 40 * 86_400,
            )
            .unwrap();
        db.ack_item("message", old_acked.id, now - 39 * 86_400).unwrap();

        // 4) Unapproved recent message -> EXCLUDED
        db.create_message_at(
            &NewMessage {
                kind: "email".into(),
                sender: "Spam".into(),
                subject: "Tilbud".into(),
                summary: "Skal aldri vises".into(),
                body: "Skal aldri vises".into(),
                received_at: now - 3600,
                approved: false,
                external_id: None,
            },
            now - 3600,
        )
        .unwrap();

        let snap = db.board_snapshot(now, vec![]).unwrap();
        let digest_msgs = db.list_digest_messages(now - DIGEST_RECENT_WINDOW_SECS).unwrap();
        assert_eq!(digest_msgs.len(), 2);
        assert_eq!(digest_msgs[0].sender, "Ola");
        assert_eq!(digest_msgs[1].sender, "Gammel Ulest");

        let bdays = db.list_all_birthdays().unwrap();
        let tel = db.get_telemetry().unwrap();
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];

        // Online + fresh screenshot -> attaches JPEG with timestamp caption
        let online_mail = build_digest_email(
            "sender@example.com",
            &["familie@example.com".into()],
            now,
            &snap,
            &digest_msgs,
            &bdays,
            &tel,
            true,
            Some((now - 10, fake_jpeg.clone())),
        );
        assert!(online_mail.screenshot_attached);
        let raw_str = String::from_utf8(online_mail.raw_rfc5322).unwrap();
        assert!(raw_str.contains("Content-Type: image/jpeg; name=\"dadboard-skjermbilde.jpg\""));
        assert!(raw_str.contains("Content-ID: <dadboard-screen@dadboard>"));

        // Offline with stored screenshot -> attaches latest JPEG with clear "sist oppdatert" date caption
        let old_ts = NaiveDate::from_ymd_opt(2026, 12, 30)
            .unwrap()
            .and_hms_opt(11, 48, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let offline_mail = build_digest_email(
            "sender@example.com",
            &["familie@example.com".into()],
            now,
            &snap,
            &digest_msgs,
            &bdays,
            &tel,
            false,
            Some((old_ts, fake_jpeg)),
        );
        assert!(offline_mail.screenshot_attached);
        let offline_str = String::from_utf8(offline_mail.raw_rfc5322).unwrap();
        assert!(offline_str.contains("image/jpeg"));
        // Decode base64 parts and verify exact capture date + message filtering + unseen badge
        let expected_date_phrase = "sist oppdatert 30. des 2026 kl. 12:48";
        let decoded_chunks: String = offline_str
            .split("\r\n\r\n")
            .filter_map(|part| {
                let compact: String = part.lines().take_while(|l| !l.starts_with("--")).collect();
                B64.decode(compact.as_bytes())
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
            })
            .collect();
        assert!(
            decoded_chunks.contains(expected_date_phrase),
            "expected caption containing {expected_date_phrase:?}"
        );
        assert!(decoded_chunks.contains("Ulest gammel melding"));
        assert!(decoded_chunks.contains("Ringer i kveld"));
        assert!(decoded_chunks.contains("Ikke sett ennå"));
        assert!(!decoded_chunks.contains("Skal ikke vises"));
        assert!(!decoded_chunks.contains("Skal aldri vises"));

        // No stored screenshot -> omits image part cleanly
        let no_shot = build_digest_email(
            "sender@example.com",
            &["familie@example.com".into()],
            now,
            &snap,
            &digest_msgs,
            &bdays,
            &tel,
            false,
            None,
        );
        assert!(!no_shot.screenshot_attached);
    }

    #[tokio::test]
    async fn smtp_session_authenticates_dot_stuffs_and_delivers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(sock);
            reader
                .get_mut()
                .write_all(b"220 mock.smtp ESMTP ready\r\n")
                .await
                .unwrap();

            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("EHLO "));
            reader
                .get_mut()
                .write_all(b"250-mock.smtp\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                line.trim(),
                format!("AUTH PLAIN {}", B64.encode(b"\0user@example.com\0app-pass"))
            );
            reader
                .get_mut()
                .write_all(b"235 2.7.0 Accepted\r\n")
                .await
                .unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "MAIL FROM:<user@example.com>");
            reader.get_mut().write_all(b"250 OK\r\n").await.unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "RCPT TO:<familie@example.com>");
            reader.get_mut().write_all(b"250 OK\r\n").await.unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "DATA");
            reader
                .get_mut()
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await
                .unwrap();

            let mut data = String::new();
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line == ".\r\n" {
                    break;
                }
                data.push_str(&line);
            }
            // Leading dot line must have been dot-stuffed
            assert!(data.contains("..leading-dot-line\r\n"));
            reader
                .get_mut()
                .write_all(b"250 2.0.0 Queued\r\n")
                .await
                .unwrap();

            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "QUIT");
            reader.get_mut().write_all(b"221 Bye\r\n").await.unwrap();
        });

        let client = TcpStream::connect(addr).await.unwrap();
        let outcome = smtp_session_with_timeouts(
            client,
            "user@example.com",
            "app-pass",
            "user@example.com",
            &["familie@example.com".to_string()],
            b"Subject: Test\r\n\r\nHello\r\n.leading-dot-line\r\nDone",
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SmtpOutcome::Accepted);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn post_data_timeout_and_eof_count_as_uncertain_sent_while_explicit_reject_fails() {
        async fn run_mock(final_action: &'static str) -> Result<SmtpOutcome> {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (sock, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(sock);
                reader.get_mut().write_all(b"220 mock ESMTP\r\n").await.unwrap();
                let mut line = String::new();
                for reply in [
                    "250 OK\r\n",
                    "235 Accepted\r\n",
                    "250 OK\r\n",
                    "250 OK\r\n",
                    "354 Go ahead\r\n",
                ] {
                    line.clear();
                    reader.read_line(&mut line).await.unwrap();
                    reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
                }
                loop {
                    line.clear();
                    reader.read_line(&mut line).await.unwrap();
                    if line == ".\r\n" {
                        break;
                    }
                }
                match final_action {
                    "stall" => tokio::time::sleep(Duration::from_millis(250)).await,
                    "drop" => drop(reader),
                    "reject" => {
                        reader
                            .get_mut()
                            .write_all(b"421 4.7.0 Try again later\r\n")
                            .await
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
            });

            let client = TcpStream::connect(addr).await.unwrap();
            let res = smtp_session_with_timeouts(
                client,
                "user@example.com",
                "app-pass",
                "user@example.com",
                &["familie@example.com".to_string()],
                b"Subject: Test\r\n\r\nBody",
                Duration::from_secs(2),
                Duration::from_millis(80),
            )
            .await;
            let _ = server.await;
            res
        }

        // Timeout after full DATA block -> UncertainAfterData (marks sent, prevents duplicate storm)
        let stalled = run_mock("stall").await.unwrap();
        assert!(matches!(stalled, SmtpOutcome::UncertainAfterData(_)));

        // Dropped connection after full DATA block -> UncertainAfterData
        let dropped = run_mock("drop").await.unwrap();
        assert!(matches!(dropped, SmtpOutcome::UncertainAfterData(_)));

        // Explicit 421 rejection after DATA -> real Err (eligible for bounded 30-min retry)
        let rejected = run_mock("reject").await;
        assert!(rejected.is_err());
    }
}
