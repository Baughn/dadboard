use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Situation {
    pub id: i64,
    pub title: String,
    pub status_badge: String,
    pub reassurance: String,
    pub expires_at: i64,
    pub created_by: String,
    pub created_at: i64,
    pub acked_at: Option<i64>,
    #[serde(default)]
    pub priority: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewSituation {
    pub title: String,
    pub status_badge: String,
    pub reassurance: String,
    pub expires_at: i64,
    pub created_by: String,
    #[serde(default)]
    pub priority: i64,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleEvent {
    pub id: i64,
    pub title: String,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub notes: String,
    pub created_by: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub all_day: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewEvent {
    pub title: String,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub notes: String,
    pub created_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Birthday {
    pub id: i64,
    pub name: String,
    pub month: u32,
    pub day: u32,
    pub birth_year: Option<i32>,
    pub notes: String,
    #[serde(default)]
    pub is_self: bool,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewBirthday {
    pub name: String,
    pub month: u32,
    pub day: u32,
    #[serde(default)]
    pub birth_year: Option<i32>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub is_self: bool,
    pub created_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedSender {
    pub id: i64,
    pub pattern: String,
    pub label: String,
    pub added_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMessage {
    pub id: i64,
    pub kind: String, // "family_note" | "email" | "sms"
    pub sender: String,
    pub subject: String,
    pub summary: String,
    pub body: String,
    pub received_at: i64,
    pub approved: bool,
    #[serde(default)]
    pub approved_at: Option<i64>,
    pub acked_at: Option<i64>,
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewMessage {
    pub kind: String,
    pub sender: String,
    pub subject: String,
    pub summary: String,
    pub body: String,
    pub received_at: i64,
    pub approved: bool,
    #[serde(default)]
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvChannel {
    pub number: u16,
    pub name: String,
    pub logo_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub sender: String, // "dad" | "assistant"
    pub body: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardSnapshot {
    pub generated_at: i64,
    pub content_hash: String,
    pub night_dim_start_hour: u8,
    pub night_dim_end_hour: u8,
    pub night_dim_end_minute: u8,
    pub situations: Vec<Situation>,
    pub events: Vec<ScheduleEvent>,
    pub messages: Vec<BoardMessage>,
    pub tv_channels: Vec<TvChannel>,
    pub family_contacts: Vec<FamilyContact>,
    #[serde(default)]
    pub chat_messages: Vec<ChatMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FamilyContact {
    pub name: String,
    pub phone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabletTelemetry {
    pub last_heartbeat_at: Option<i64>,
    pub last_tap_at: Option<i64>,
    pub active_version: Option<String>,
    pub active_slot: Option<String>,
    pub mode: Option<String>,
    pub battery_pct: Option<i32>,
    pub battery_temp_c: Option<f32>,
    pub blacklisted_versions: Vec<String>,
    pub last_screenshot_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DigestState {
    pub last_sent_week: Option<String>,
    pub last_sent_at: Option<i64>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_attempt_week: Option<String>,
    #[serde(default)]
    pub last_attempt_at: Option<i64>,
    #[serde(default)]
    pub attempt_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBundle {
    pub manifest_seq: u64,
    pub version: String,
    pub min_shell_version: u32,
    pub manifest_json: String,
    pub manifest_sig_b64: String,
    pub zip_sha256: String,
    pub zip_bytes: Vec<u8>,
    pub created_at: i64,
}

pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("open sqlite database {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory sqlite")?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000i64)?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS situations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                status_badge TEXT NOT NULL,
                reassurance TEXT NOT NULL,
                expires_at INTEGER NOT NULL,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                acked_at INTEGER,
                priority INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                starts_at INTEGER NOT NULL,
                ends_at INTEGER,
                notes TEXT NOT NULL,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS birthdays (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                month INTEGER NOT NULL CHECK(month BETWEEN 1 AND 12),
                day INTEGER NOT NULL CHECK(day BETWEEN 1 AND 31),
                birth_year INTEGER,
                notes TEXT NOT NULL DEFAULT '',
                is_self INTEGER NOT NULL DEFAULT 0,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK(kind IN ('family_note', 'email', 'sms')),
                sender TEXT NOT NULL,
                subject TEXT NOT NULL,
                summary TEXT NOT NULL,
                body TEXT NOT NULL,
                received_at INTEGER NOT NULL,
                approved INTEGER NOT NULL DEFAULT 0,
                approved_at INTEGER,
                acked_at INTEGER,
                external_id TEXT UNIQUE
            );

            CREATE TABLE IF NOT EXISTS dismissed_emails (
                external_id TEXT PRIMARY KEY,
                dismissed_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                sender TEXT NOT NULL CHECK(sender IN ('dad', 'assistant')),
                body TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tv_voice_mute (
                id INTEGER PRIMARY KEY CHECK(id = 1),
                saved_volume INTEGER NOT NULL,
                muted_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS allowed_senders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pattern TEXT NOT NULL UNIQUE,
                label TEXT NOT NULL,
                added_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tv_channels (
                number INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                logo_key TEXT NOT NULL,
                sort_order INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tablet_telemetry (
                id INTEGER PRIMARY KEY CHECK(id = 1),
                last_heartbeat_at INTEGER,
                last_tap_at INTEGER,
                active_version TEXT,
                active_slot TEXT,
                mode TEXT,
                battery_pct INTEGER,
                battery_temp_c REAL,
                blacklisted_json TEXT NOT NULL DEFAULT '[]',
                last_screenshot_at INTEGER,
                last_screenshot_jpeg BLOB
            );

            CREATE TABLE IF NOT EXISTS bundles (
                manifest_seq INTEGER PRIMARY KEY,
                version TEXT NOT NULL,
                min_shell_version INTEGER NOT NULL,
                manifest_json TEXT NOT NULL,
                manifest_sig_b64 TEXT NOT NULL,
                zip_sha256 TEXT NOT NULL,
                zip_bytes BLOB NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS digest_state (
                id INTEGER PRIMARY KEY CHECK(id = 1),
                last_sent_week TEXT,
                last_sent_at INTEGER,
                last_error TEXT,
                last_attempt_week TEXT,
                last_attempt_at INTEGER,
                attempt_count INTEGER NOT NULL DEFAULT 0
            );

            INSERT OR IGNORE INTO tablet_telemetry (id) VALUES (1);
            INSERT OR IGNORE INTO digest_state (id) VALUES (1);
            "#,
        )?;

        // Safe schema migrations for existing DBs
        let msg_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(messages)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        if !msg_cols.iter().any(|col| col == "external_id") {
            conn.execute("ALTER TABLE messages ADD COLUMN external_id TEXT", [])?;
            conn.execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_external_id ON messages(external_id) WHERE external_id IS NOT NULL",
                [],
            )?;
        }
        if !msg_cols.iter().any(|col| col == "approved_at") {
            conn.execute("ALTER TABLE messages ADD COLUMN approved_at INTEGER", [])?;
        }
        let bday_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(birthdays)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        if !bday_cols.iter().any(|col| col == "is_self") {
            conn.execute(
                "ALTER TABLE birthdays ADD COLUMN is_self INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        let digest_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(digest_state)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        if !digest_cols.iter().any(|col| col == "last_attempt_week") {
            conn.execute("ALTER TABLE digest_state ADD COLUMN last_attempt_week TEXT", [])?;
        }
        if !digest_cols.iter().any(|col| col == "last_attempt_at") {
            conn.execute("ALTER TABLE digest_state ADD COLUMN last_attempt_at INTEGER", [])?;
        }
        if !digest_cols.iter().any(|col| col == "attempt_count") {
            conn.execute(
                "ALTER TABLE digest_state ADD COLUMN attempt_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        let messages_ddl: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'messages'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ddl) = messages_ddl {
            if !ddl.contains("'sms'") {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let prev_seq: Option<i64> = tx
                    .query_row(
                        "SELECT seq FROM sqlite_sequence WHERE name = 'messages'",
                        [],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap_or(None);
                tx.execute_batch(
                    r#"
                    CREATE TABLE messages_new (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        kind TEXT NOT NULL CHECK(kind IN ('family_note', 'email', 'sms')),
                        sender TEXT NOT NULL,
                        subject TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        body TEXT NOT NULL,
                        received_at INTEGER NOT NULL,
                        approved INTEGER NOT NULL DEFAULT 0,
                        approved_at INTEGER,
                        acked_at INTEGER,
                        external_id TEXT UNIQUE
                    );
                    INSERT INTO messages_new (id, kind, sender, subject, summary, body, received_at, approved, approved_at, acked_at, external_id)
                    SELECT id, kind, sender, subject, summary, body, received_at, approved, approved_at, acked_at, external_id FROM messages;
                    DROP TABLE messages;
                    ALTER TABLE messages_new RENAME TO messages;
                    "#,
                )?;
                if let Some(seq) = prev_seq {
                    let updated = tx.execute(
                        "UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = 'messages'",
                        params![seq],
                    )?;
                    if updated == 0 {
                        tx.execute(
                            "INSERT INTO sqlite_sequence (name, seq) VALUES ('messages', ?1)",
                            params![seq],
                        )?;
                    }
                }
                tx.commit()?;
            }
        }
        let sit_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(situations)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        if !sit_cols.iter().any(|col| col == "priority") {
            conn.execute(
                "ALTER TABLE situations ADD COLUMN priority INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // Seed default Norwegian TV channels if table is empty
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM tv_channels", [], |r| r.get(0))?;
        if count == 0 {
            let defaults = [
                (1u16, "NRK1", "nrk1", 1),
                (2, "NRK2", "nrk2", 2),
                (3, "TV 2", "tv2", 3),
                (4, "TVNorge", "tvnorge", 4),
                (5, "NRK3", "nrk3", 5),
            ];
            for (num, name, logo, ord) in defaults {
                conn.execute(
                    "INSERT INTO tv_channels (number, name, logo_key, sort_order) VALUES (?1, ?2, ?3, ?4)",
                    params![num, name, logo, ord],
                )?;
            }
        }

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn create_situation(&self, input: &NewSituation, now: i64) -> Result<Situation> {
        if input.title.trim().is_empty() || input.status_badge.trim().is_empty() {
            bail!("title and status_badge are required");
        }
        if input.expires_at <= now {
            bail!("expires_at must be in the future (mandatory auto-expiry)");
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO situations (title, status_badge, reassurance, expires_at, created_by, created_at, priority)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                input.title.trim(),
                input.status_badge.trim(),
                input.reassurance.trim(),
                input.expires_at,
                input.created_by.trim(),
                now,
                input.priority
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(Situation {
            id,
            title: input.title.trim().to_string(),
            status_badge: input.status_badge.trim().to_string(),
            reassurance: input.reassurance.trim().to_string(),
            expires_at: input.expires_at,
            created_by: input.created_by.trim().to_string(),
            created_at: now,
            acked_at: None,
            priority: input.priority,
        })
    }

    pub fn delete_situation(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM situations WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn list_all_situations(&self) -> Result<Vec<Situation>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, status_badge, reassurance, expires_at, created_by, created_at, acked_at, priority
             FROM situations ORDER BY priority DESC, created_at DESC, id DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Situation {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    status_badge: r.get(2)?,
                    reassurance: r.get(3)?,
                    expires_at: r.get(4)?,
                    created_by: r.get(5)?,
                    created_at: r.get(6)?,
                    acked_at: r.get(7)?,
                    priority: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_event(&self, input: &NewEvent, now: i64) -> Result<ScheduleEvent> {
        if input.title.trim().is_empty() {
            bail!("event title is required");
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO events (title, starts_at, ends_at, notes, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                input.title.trim(),
                input.starts_at,
                input.ends_at,
                input.notes.trim(),
                input.created_by.trim(),
                now
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(ScheduleEvent {
            id,
            title: input.title.trim().to_string(),
            starts_at: input.starts_at,
            ends_at: input.ends_at,
            notes: input.notes.trim().to_string(),
            created_by: input.created_by.trim().to_string(),
            created_at: now,
            kind: None,
            all_day: false,
        })
    }

    pub fn delete_event(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM events WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn list_all_events(&self) -> Result<Vec<ScheduleEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, title, starts_at, ends_at, notes, created_by, created_at
             FROM events ORDER BY starts_at ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ScheduleEvent {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    starts_at: r.get(2)?,
                    ends_at: r.get(3)?,
                    notes: r.get(4)?,
                    created_by: r.get(5)?,
                    created_at: r.get(6)?,
                    kind: None,
                    all_day: false,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_birthday(&self, input: &NewBirthday, now: i64) -> Result<Birthday> {
        let name = input.name.trim();
        if name.is_empty() {
            bail!("birthday name is required");
        }
        // Validate calendar month/day against a leap year so Feb 29 is allowed while Feb 30 / Apr 31 are rejected.
        if NaiveDate::from_ymd_opt(2024, input.month, input.day).is_none() {
            bail!("invalid birthday date: {:02}-{:02}", input.month, input.day);
        }
        if let Some(y) = input.birth_year {
            if !(1900..=2100).contains(&y) {
                bail!("birth_year must be between 1900 and 2100");
            }
        }
        let notes = input.notes.trim();
        let created_by = input.created_by.trim();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO birthdays (name, month, day, birth_year, notes, is_self, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                name,
                input.month,
                input.day,
                input.birth_year,
                notes,
                if input.is_self { 1i64 } else { 0i64 },
                created_by,
                now
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(Birthday {
            id,
            name: name.to_string(),
            month: input.month,
            day: input.day,
            birth_year: input.birth_year,
            notes: notes.to_string(),
            is_self: input.is_self,
            created_by: created_by.to_string(),
            created_at: now,
        })
    }

    pub fn delete_birthday(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM birthdays WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn list_all_birthdays(&self) -> Result<Vec<Birthday>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, month, day, birth_year, notes, is_self, created_by, created_at
             FROM birthdays ORDER BY month ASC, day ASC, name ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Birthday {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    month: r.get(2)?,
                    day: r.get(3)?,
                    birth_year: r.get(4)?,
                    notes: r.get(5)?,
                    is_self: r.get::<_, i64>(6)? != 0,
                    created_by: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_message(&self, input: &NewMessage) -> Result<BoardMessage> {
        self.create_message_at(input, Utc::now().timestamp())
    }

    pub fn create_message_at(&self, input: &NewMessage, now: i64) -> Result<BoardMessage> {
        if input.kind != "family_note" && input.kind != "email" && input.kind != "sms" {
            bail!("invalid message kind: {}", input.kind);
        }
        if input.summary.trim().is_empty() {
            bail!("message summary is required");
        }
        let ext = input
            .external_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let approved_at = if input.approved { Some(now) } else { None };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO messages (kind, sender, subject, summary, body, received_at, approved, approved_at, external_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                input.kind,
                input.sender.trim(),
                input.subject.trim(),
                input.summary.trim(),
                input.body.trim(),
                input.received_at,
                if input.approved { 1 } else { 0 },
                approved_at,
                ext,
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(BoardMessage {
            id,
            kind: input.kind.clone(),
            sender: input.sender.trim().to_string(),
            subject: input.subject.trim().to_string(),
            summary: input.summary.trim().to_string(),
            body: input.body.trim().to_string(),
            received_at: input.received_at,
            approved: input.approved,
            approved_at,
            acked_at: None,
            external_id: ext,
        })
    }

    /// Returns true if an email with this `external_id` is currently stored or was previously dismissed.
    pub fn has_seen_email(&self, external_id: &str) -> Result<bool> {
        let ext = external_id.trim();
        if ext.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().unwrap();
        let exists = conn
            .query_row(
                "SELECT 1 FROM messages WHERE external_id = ?1 \
                 UNION ALL \
                 SELECT 1 FROM dismissed_emails WHERE external_id = ?1 \
                 LIMIT 1",
                params![ext],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        Ok(exists)
    }

    /// Inserts an ingested email if its `external_id` has not already been seen (stored or dismissed).
    /// Returns `Ok(Some(msg))` when newly inserted, `Ok(None)` when deduplicated.
    pub fn ingest_email_if_new(&self, input: &NewMessage) -> Result<Option<BoardMessage>> {
        let Some(ext) = input.external_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return self.create_message(input).map(Some);
        };
        if self.has_seen_email(ext)? {
            return Ok(None);
        }
        self.create_message(input).map(Some)
    }

    /// Inserts an ingested SMS (`approved = false`) unless an identical `(sender, body)`
    /// SMS was already stored within ±120 seconds (protects against duplicate Shortcuts triggers).
    pub fn ingest_sms_if_new(
        &self,
        sender: &str,
        text: &str,
        received_at: i64,
    ) -> Result<Option<BoardMessage>> {
        let sender = sender.trim();
        let body = text.trim();
        if body.is_empty() {
            bail!("sms text cannot be empty");
        }
        let sender = if sender.is_empty() {
            "Ukjent avsender"
        } else {
            sender
        };
        let subject = format!("SMS fra {sender}");
        let summary = crate::sms::sms_summary(sender, body);

        let conn = self.conn.lock().unwrap();
        let dup = conn
            .query_row(
                "SELECT 1 FROM messages
                 WHERE kind = 'sms' AND sender = ?1 AND body = ?2 AND ABS(received_at - ?3) <= 120
                 LIMIT 1",
                params![sender, body, received_at],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if dup {
            return Ok(None);
        }
        conn.execute(
            "INSERT INTO messages (kind, sender, subject, summary, body, received_at, approved, approved_at, external_id)
             VALUES ('sms', ?1, ?2, ?3, ?4, ?5, 0, NULL, NULL)",
            params![sender, subject, summary, body, received_at],
        )?;
        let id = conn.last_insert_rowid();
        Ok(Some(BoardMessage {
            id,
            kind: "sms".to_string(),
            sender: sender.to_string(),
            subject,
            summary,
            body: body.to_string(),
            received_at,
            approved: false,
            approved_at: None,
            acked_at: None,
            external_id: None,
        }))
    }

    pub fn update_message_summary(&self, id: i64, summary: &str) -> Result<bool> {
        if summary.trim().is_empty() {
            bail!("summary cannot be empty");
        }
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE messages SET summary = ?1 WHERE id = ?2",
            params![summary.trim(), id],
        )?;
        Ok(rows > 0)
    }

    pub fn delete_message(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let ext: Option<String> = conn
            .query_row(
                "SELECT external_id FROM messages WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        if let Some(ext) = ext.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            conn.execute(
                "INSERT OR IGNORE INTO dismissed_emails (external_id, dismissed_at) VALUES (?1, ?2)",
                params![ext, Utc::now().timestamp()],
            )?;
        }
        let rows = conn.execute("DELETE FROM messages WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn set_message_approved(&self, id: i64, approved: bool) -> Result<bool> {
        self.set_message_approved_at(id, approved, Utc::now().timestamp())
    }

    pub fn set_message_approved_at(&self, id: i64, approved: bool, now: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let approved_at = if approved { Some(now) } else { None };
        let rows = conn.execute(
            "UPDATE messages SET approved = ?1, approved_at = ?2 WHERE id = ?3",
            params![if approved { 1 } else { 0 }, approved_at, id],
        )?;
        Ok(rows > 0)
    }

    pub fn add_allowed_sender(&self, pattern: &str, label: &str, added_by: &str, now: i64) -> Result<AllowedSender> {
        let normalized = normalize_sender_pattern(pattern)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO allowed_senders (pattern, label, added_by, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(pattern) DO UPDATE SET label = excluded.label",
            params![normalized, label.trim(), added_by.trim(), now],
        )?;
        let row = conn.query_row(
            "SELECT id, pattern, label, added_by, created_at FROM allowed_senders WHERE pattern = ?1",
            params![normalized],
            |r| {
                Ok(AllowedSender {
                    id: r.get(0)?,
                    pattern: r.get(1)?,
                    label: r.get(2)?,
                    added_by: r.get(3)?,
                    created_at: r.get(4)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn delete_allowed_sender(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM allowed_senders WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn list_allowed_senders(&self) -> Result<Vec<AllowedSender>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, pattern, label, added_by, created_at FROM allowed_senders ORDER BY pattern ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(AllowedSender {
                    id: r.get(0)?,
                    pattern: r.get(1)?,
                    label: r.get(2)?,
                    added_by: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn is_sender_allowed(&self, sender_email: &str) -> Result<bool> {
        let patterns = self.list_allowed_senders()?;
        Ok(patterns.iter().any(|p| sender_matches_pattern(sender_email, &p.pattern)))
    }

    pub fn list_all_messages(&self) -> Result<Vec<BoardMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, kind, sender, subject, summary, body, received_at, approved, approved_at, acked_at, external_id
             FROM messages ORDER BY received_at DESC, id DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(BoardMessage {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    sender: r.get(2)?,
                    subject: r.get(3)?,
                    summary: r.get(4)?,
                    body: r.get(5)?,
                    received_at: r.get(6)?,
                    approved: r.get::<_, i64>(7)? != 0,
                    approved_at: r.get(8)?,
                    acked_at: r.get(9)?,
                    external_id: r.get(10)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Returns all approved messages from `since_ts` onward PLUS any un-acknowledged
    /// approved messages regardless of age, ordered identically to the wall board.
    pub fn list_digest_messages(&self, since_ts: i64) -> Result<Vec<BoardMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, kind, sender, subject, summary, body, received_at, approved, approved_at, acked_at, external_id
             FROM messages
             WHERE approved = 1
               AND (acked_at IS NULL OR COALESCE(approved_at, received_at) >= ?1)
             ORDER BY COALESCE(approved_at, received_at) DESC, received_at DESC, id DESC",
        )?;
        let rows = stmt
            .query_map(params![since_ts], |r| {
                Ok(BoardMessage {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    sender: r.get(2)?,
                    subject: r.get(3)?,
                    summary: r.get(4)?,
                    body: r.get(5)?,
                    received_at: r.get(6)?,
                    approved: r.get::<_, i64>(7)? != 0,
                    approved_at: r.get(8)?,
                    acked_at: r.get(9)?,
                    external_id: r.get(10)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn create_chat_message(&self, sender: &str, body: &str, now: i64) -> Result<ChatMessage> {
        if sender != "dad" && sender != "assistant" {
            bail!("invalid chat sender: {sender}");
        }
        let trimmed = body.trim();
        if trimmed.is_empty() {
            bail!("chat message body cannot be empty");
        }
        if trimmed.chars().count() > 4000 {
            bail!("chat message too long (max 4000 chars)");
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO chat_messages (sender, body, created_at) VALUES (?1, ?2, ?3)",
            params![sender, trimmed, now],
        )?;
        let id = conn.last_insert_rowid();
        Ok(ChatMessage {
            id,
            sender: sender.to_string(),
            body: trimmed.to_string(),
            created_at: now,
        })
    }

    pub fn list_chat_messages(&self, limit: i64) -> Result<Vec<ChatMessage>> {
        let lim = limit.clamp(1, 200);
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, sender, body, created_at
             FROM chat_messages ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![lim], |r| {
                Ok(ChatMessage {
                    id: r.get(0)?,
                    sender: r.get(1)?,
                    body: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_chat_message(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute("DELETE FROM chat_messages WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn save_voice_mute_volume(&self, volume: u8, now: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO tv_voice_mute (id, saved_volume, muted_at) VALUES (1, ?1, ?2)",
            params![i64::from(volume), now],
        )?;
        Ok(())
    }

    pub fn load_voice_mute_volume(&self) -> Result<Option<u8>> {
        let conn = self.conn.lock().unwrap();
        let vol: Option<i64> = conn
            .query_row(
                "SELECT saved_volume FROM tv_voice_mute WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(vol.and_then(|v| u8::try_from(v).ok()))
    }

    pub fn clear_voice_mute_volume(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM tv_voice_mute WHERE id = 1", [])?;
        Ok(())
    }

    /// Records Dad tapping `✓ Fint, har sett det` on a situation or message.
    pub fn ack_item(&self, kind: &str, id: i64, now: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = match kind {
            "situation" => conn.execute(
                "UPDATE situations SET acked_at = COALESCE(acked_at, ?1) WHERE id = ?2",
                params![now, id],
            )?,
            "message" => conn.execute(
                "UPDATE messages SET acked_at = COALESCE(acked_at, ?1) WHERE id = ?2",
                params![now, id],
            )?,
            other => bail!("unknown ack kind: {other}"),
        };
        if rows > 0 {
            conn.execute(
                "UPDATE tablet_telemetry SET last_tap_at = ?1 WHERE id = 1",
                params![now],
            )?;
        }
        Ok(rows > 0)
    }

    /// Generates the sanitized snapshot shown on Dad's wall tablet:
    /// - Strictly omits expired situations (`expires_at <= now`).
    /// - Strictly omits unapproved messages/emails (`approved == 0`, phishing protection).
    /// - Computes deterministic `content_hash` for two-phase `ackDataRender(hash)`.
    pub fn board_snapshot(&self, now: i64, contacts: Vec<FamilyContact>) -> Result<BoardSnapshot> {
        let conn = self.conn.lock().unwrap();

        let mut sit_stmt = conn.prepare(
            "SELECT id, title, status_badge, reassurance, expires_at, created_by, created_at, acked_at, priority
             FROM situations WHERE expires_at > ?1 ORDER BY priority DESC, created_at DESC, id DESC",
        )?;
        let situations = sit_stmt
            .query_map(params![now], |r| {
                Ok(Situation {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    status_badge: r.get(2)?,
                    reassurance: r.get(3)?,
                    expires_at: r.get(4)?,
                    created_by: r.get(5)?,
                    created_at: r.get(6)?,
                    acked_at: r.get(7)?,
                    priority: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // Show events from start of today (-12h buffer) through next 14 days
        let ev_min = now - 43_200;
        let ev_max = now + 14 * 86_400;
        let mut ev_stmt = conn.prepare(
            "SELECT id, title, starts_at, ends_at, notes, created_by, created_at
             FROM events WHERE starts_at BETWEEN ?1 AND ?2 ORDER BY starts_at ASC, id ASC",
        )?;
        let mut events = ev_stmt
            .query_map(params![ev_min, ev_max], |r| {
                Ok(ScheduleEvent {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    starts_at: r.get(2)?,
                    ends_at: r.get(3)?,
                    notes: r.get(4)?,
                    created_by: r.get(5)?,
                    created_at: r.get(6)?,
                    kind: None,
                    all_day: false,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // Project recurring birthdays within 0..=14 Europe/Oslo calendar days
        // (visible from 14 days ahead through 23:59 on the birthday; hidden starting 00:00 the day after).
        if let Some(today_oslo) = oslo_date(now) {
            let mut bday_stmt = conn.prepare(
                "SELECT id, name, month, day, birth_year, notes, is_self, created_by, created_at
                 FROM birthdays ORDER BY month ASC, day ASC, name ASC, id ASC",
            )?;
            let bdays = bday_stmt
                .query_map([], |r| {
                    Ok(Birthday {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        month: r.get(2)?,
                        day: r.get(3)?,
                        birth_year: r.get(4)?,
                        notes: r.get(5)?,
                        is_self: r.get::<_, i64>(6)? != 0,
                        created_by: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;

            for b in bdays {
                let max_lead_days = if b.is_self { 0 } else { 14 };
                if let Some((occ_date, occ_year)) =
                    upcoming_birthday_occurrence(b.month, b.day, today_oslo, max_lead_days)
                {
                    let title = if b.is_self {
                        match b.birth_year {
                            Some(by) if occ_year > by => {
                                format!("🎉 Gratulerer med {}-årsdagen!", occ_year - by)
                            }
                            _ => "🎉 Gratulerer med dagen!".to_string(),
                        }
                    } else {
                        match b.birth_year {
                            Some(by) if occ_year > by => {
                                format!("🎂 {} fyller {} år", b.name, occ_year - by)
                            }
                            _ => format!("🎂 {} har bursdag", b.name),
                        }
                    };
                    let starts_at = occ_date
                        .and_hms_opt(12, 0, 0)
                        .expect("12:00:00 UTC")
                        .and_utc()
                        .timestamp();
                    events.push(ScheduleEvent {
                        id: -b.id,
                        title,
                        starts_at,
                        ends_at: None,
                        notes: b.notes,
                        created_by: b.created_by,
                        created_at: b.created_at,
                        kind: Some("birthday".to_string()),
                        all_day: true,
                    });
                }
            }
        }

        events.sort_by(|a, b| {
            let da = oslo_date(a.starts_at);
            let db = oslo_date(b.starts_at);
            let a_not_bday = a.kind.as_deref() != Some("birthday");
            let b_not_bday = b.kind.as_deref() != Some("birthday");
            (da, a_not_bday, a.starts_at, &a.title, a.id)
                .cmp(&(db, b_not_bday, b.starts_at, &b.title, b.id))
        });

        let mut msg_stmt = conn.prepare(
            "SELECT id, kind, sender, subject, summary, body, received_at, approved, approved_at, acked_at, external_id
             FROM messages WHERE approved = 1
             ORDER BY COALESCE(approved_at, received_at) DESC, received_at DESC, id DESC LIMIT 20",
        )?;
        let messages = msg_stmt
            .query_map([], |r| {
                Ok(BoardMessage {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    sender: r.get(2)?,
                    subject: r.get(3)?,
                    summary: r.get(4)?,
                    body: r.get(5)?,
                    received_at: r.get(6)?,
                    approved: r.get::<_, i64>(7)? != 0,
                    approved_at: r.get(8)?,
                    acked_at: r.get(9)?,
                    external_id: r.get(10)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut ch_stmt = conn.prepare(
            "SELECT number, name, logo_key FROM tv_channels ORDER BY sort_order ASC, number ASC",
        )?;
        let tv_channels = ch_stmt
            .query_map([], |r| {
                Ok(TvChannel {
                    number: r.get::<_, u16>(0)?,
                    name: r.get(1)?,
                    logo_key: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut chat_stmt = conn.prepare(
            "SELECT id, sender, body, created_at
             FROM chat_messages ORDER BY id DESC LIMIT 30",
        )?;
        let chat_messages = chat_stmt
            .query_map([], |r| {
                Ok(ChatMessage {
                    id: r.get(0)?,
                    sender: r.get(1)?,
                    body: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut snap = BoardSnapshot {
            generated_at: now,
            content_hash: String::new(),
            night_dim_start_hour: 23,
            night_dim_end_hour: 6,
            night_dim_end_minute: 30,
            situations,
            events,
            messages,
            tv_channels,
            family_contacts: contacts,
            chat_messages,
        };
        let payload_for_hash = serde_json::to_vec(&(
            &snap.situations,
            &snap.events,
            &snap.messages,
            &snap.tv_channels,
            &snap.chat_messages,
        ))?;
        snap.content_hash = hex::encode(Sha256::digest(&payload_for_hash));
        Ok(snap)
    }

    pub fn record_telemetry(
        &self,
        now: i64,
        active_version: Option<&str>,
        active_slot: Option<&str>,
        mode: Option<&str>,
        battery_pct: Option<i32>,
        battery_temp_c: Option<f32>,
        blacklisted: Option<&[String]>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let bl_json = blacklisted
            .map(|b| serde_json::to_string(b))
            .transpose()?;
        conn.execute(
            "UPDATE tablet_telemetry SET
                last_heartbeat_at = ?1,
                active_version = COALESCE(?2, active_version),
                active_slot = COALESCE(?3, active_slot),
                mode = COALESCE(?4, mode),
                battery_pct = COALESCE(?5, battery_pct),
                battery_temp_c = COALESCE(?6, battery_temp_c),
                blacklisted_json = COALESCE(?7, blacklisted_json)
             WHERE id = 1",
            params![now, active_version, active_slot, mode, battery_pct, battery_temp_c, bl_json],
        )?;
        Ok(())
    }

    pub fn record_tap_activity(&self, now: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE tablet_telemetry SET last_tap_at = ?1 WHERE id = 1",
            params![now],
        )?;
        Ok(())
    }

    pub fn save_screenshot(&self, now: i64, jpeg_bytes: &[u8]) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE tablet_telemetry SET last_screenshot_at = ?1, last_screenshot_jpeg = ?2 WHERE id = 1",
            params![now, jpeg_bytes],
        )?;
        Ok(())
    }

    pub fn get_screenshot(&self) -> Result<Option<(i64, Vec<u8>)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT last_screenshot_at, last_screenshot_jpeg FROM tablet_telemetry WHERE id = 1",
                [],
                |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((Some(ts), Some(bytes))) => Some((ts, bytes)),
            _ => None,
        })
    }

    pub fn get_digest_state(&self) -> Result<DigestState> {
        let conn = self.conn.lock().unwrap();
        let st = conn.query_row(
            "SELECT last_sent_week, last_sent_at, last_error,
                    last_attempt_week, last_attempt_at, attempt_count
             FROM digest_state WHERE id = 1",
            [],
            |r| {
                Ok(DigestState {
                    last_sent_week: r.get(0)?,
                    last_sent_at: r.get(1)?,
                    last_error: r.get(2)?,
                    last_attempt_week: r.get(3)?,
                    last_attempt_at: r.get(4)?,
                    attempt_count: r.get(5)?,
                })
            },
        )?;
        Ok(st)
    }

    /// Persists a scheduled send attempt BEFORE touching SMTP, incrementing the per-week attempt counter.
    pub fn record_digest_attempt(&self, now: i64, week_key: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE digest_state SET
                attempt_count = CASE
                    WHEN last_attempt_week = ?1 THEN attempt_count + 1
                    ELSE 1
                END,
                last_attempt_week = ?1,
                last_attempt_at = ?2
             WHERE id = 1",
            params![week_key, now],
        )?;
        let count: i64 = conn.query_row(
            "SELECT attempt_count FROM digest_state WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    pub fn record_digest_sent(
        &self,
        now: i64,
        week_key: Option<&str>,
        warning: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE digest_state SET
                last_sent_week = COALESCE(?1, last_sent_week),
                last_sent_at = ?2,
                last_error = ?3
             WHERE id = 1",
            params![week_key, now, warning],
        )?;
        Ok(())
    }

    pub fn record_digest_error(&self, err: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE digest_state SET last_error = ?1 WHERE id = 1",
            params![err],
        )?;
        Ok(())
    }

    pub fn get_telemetry(&self) -> Result<TabletTelemetry> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row(
            "SELECT last_heartbeat_at, last_tap_at, active_version, active_slot, mode,
                    battery_pct, battery_temp_c, blacklisted_json, last_screenshot_at
             FROM tablet_telemetry WHERE id = 1",
            [],
            |r| {
                let bl_str: String = r.get(7)?;
                let blacklisted_versions: Vec<String> =
                    serde_json::from_str(&bl_str).unwrap_or_default();
                Ok(TabletTelemetry {
                    last_heartbeat_at: r.get(0)?,
                    last_tap_at: r.get(1)?,
                    active_version: r.get(2)?,
                    active_slot: r.get(3)?,
                    mode: r.get(4)?,
                    battery_pct: r.get(5)?,
                    battery_temp_c: r.get(6)?,
                    blacklisted_versions,
                    last_screenshot_at: r.get(8)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn store_bundle(&self, bundle: &StoredBundle) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO bundles (manifest_seq, version, min_shell_version, manifest_json, manifest_sig_b64, zip_sha256, zip_bytes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                bundle.manifest_seq as i64,
                bundle.version,
                bundle.min_shell_version,
                bundle.manifest_json,
                bundle.manifest_sig_b64,
                bundle.zip_sha256,
                bundle.zip_bytes,
                bundle.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn latest_bundle(&self) -> Result<Option<StoredBundle>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT manifest_seq, version, min_shell_version, manifest_json, manifest_sig_b64, zip_sha256, zip_bytes, created_at
                 FROM bundles ORDER BY manifest_seq DESC LIMIT 1",
                [],
                |r| {
                    Ok(StoredBundle {
                        manifest_seq: r.get::<_, i64>(0)? as u64,
                        version: r.get(1)?,
                        min_shell_version: r.get(2)?,
                        manifest_json: r.get(3)?,
                        manifest_sig_b64: r.get(4)?,
                        zip_sha256: r.get(5)?,
                        zip_bytes: r.get(6)?,
                        created_at: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_bundle_by_seq(&self, seq: u64) -> Result<Option<StoredBundle>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT manifest_seq, version, min_shell_version, manifest_json, manifest_sig_b64, zip_sha256, zip_bytes, created_at
                 FROM bundles WHERE manifest_seq = ?1",
                params![seq as i64],
                |r| {
                    Ok(StoredBundle {
                        manifest_seq: r.get::<_, i64>(0)? as u64,
                        version: r.get(1)?,
                        min_shell_version: r.get(2)?,
                        manifest_json: r.get(3)?,
                        manifest_sig_b64: r.get(4)?,
                        zip_sha256: r.get(5)?,
                        zip_bytes: r.get(6)?,
                        created_at: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }
}

/// Normalizes an allowlist pattern (`user@domain.tld` or `@domain.tld`).
pub fn normalize_sender_pattern(raw: &str) -> Result<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.contains(char::is_whitespace) {
        bail!("invalid sender pattern: {raw:?}");
    }
    if s.starts_with('@') {
        let dom = &s[1..];
        if dom.is_empty() || !dom.contains('.') || dom.contains('@') {
            bail!("invalid domain allowlist pattern: {raw:?}");
        }
        return Ok(s);
    }
    if let Some((local, dom)) = s.split_once('@') {
        if !local.is_empty() && dom.contains('.') && !dom.contains('@') {
            return Ok(s);
        }
    }
    bail!("pattern must be an email (name@domain.no) or domain (@domain.no): {raw:?}");
}

/// Strict anti-phishing sender allowlist matcher:
/// - Exact address: `svein@example.com` matches ONLY `svein@example.com`.
/// - Domain pattern: `@sas.no` matches `info@sas.no` and `info@fly.sas.no`,
///   and STRICTLY rejects lookalike domains like `info@evil-sas.no` or `sas.no@scam.com`.
pub fn sender_matches_pattern(sender_email: &str, pattern: &str) -> bool {
    let email = sender_email.trim().to_ascii_lowercase();
    let pat = pattern.trim().to_ascii_lowercase();
    let Some((_, domain)) = email.split_once('@') else {
        return false;
    };
    if domain.contains('@') || domain.is_empty() {
        return false;
    }
    if let Some(allowed_dom) = pat.strip_prefix('@') {
        domain == allowed_dom || domain.ends_with(&format!(".{allowed_dom}"))
    } else {
        email == pat
    }
}

fn last_sunday_utc(year: i32, month: u32) -> i64 {
    let last_day = NaiveDate::from_ymd_opt(year, month, 31).expect("March/October has 31 days");
    let offset = last_day.weekday().num_days_from_sunday() as i64;
    let sunday = last_day - chrono::Duration::days(offset);
    sunday
        .and_hms_opt(1, 0, 0)
        .expect("01:00:00 UTC")
        .and_utc()
        .timestamp()
}

/// Exact Europe/Oslo UTC offset (+3600 CET, +7200 CEST) using EU/Norway DST rules
/// (last Sunday of March 01:00 UTC -> last Sunday of October 01:00 UTC).
pub fn oslo_offset_secs(utc_ts: i64) -> i64 {
    let Some(dt) = chrono::DateTime::<Utc>::from_timestamp(utc_ts, 0) else {
        return 3600;
    };
    let year = dt.year();
    let dst_start = last_sunday_utc(year, 3);
    let dst_end = last_sunday_utc(year, 10);
    if utc_ts >= dst_start && utc_ts < dst_end {
        7200
    } else {
        3600
    }
}

pub fn oslo_datetime(utc_ts: i64) -> Option<NaiveDateTime> {
    let offset = oslo_offset_secs(utc_ts);
    chrono::DateTime::<Utc>::from_timestamp(utc_ts + offset, 0).map(|dt| dt.naive_utc())
}

pub fn oslo_date(utc_ts: i64) -> Option<NaiveDate> {
    oslo_datetime(utc_ts).map(|dt| dt.date())
}

/// Returns `(occurrence_date, occurrence_year)` if the birthday falls within
/// `0..=max_lead_days` calendar days of `today_oslo` (14 days upfront for family/friends,
/// 0 days for Dad's own birthday; always hidden starting 00:00 the day after).
/// Handles Dec->Jan rollover and Feb 29 in non-leap years.
pub fn upcoming_birthday_occurrence(
    month: u32,
    day: u32,
    today_oslo: NaiveDate,
    max_lead_days: i64,
) -> Option<(NaiveDate, i32)> {
    for year in [today_oslo.year(), today_oslo.year() + 1] {
        let occ = if month == 2 && day == 29 {
            NaiveDate::from_ymd_opt(year, 2, 29).or_else(|| NaiveDate::from_ymd_opt(year, 2, 28))
        } else {
            NaiveDate::from_ymd_opt(year, month, day)
        };
        if let Some(occ_date) = occ {
            let diff = (occ_date - today_oslo).num_days();
            if (0..=max_lead_days).contains(&diff) {
                return Some((occ_date, year));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn expires_situations_and_filters_unapproved_emails() {
        let db = Database::open_in_memory().unwrap();
        let now = 1_766_500_000;

        let s = db
            .create_situation(
                &NewSituation {
                    title: "Oslo-tur 28. des".into(),
                    status_badge: "✓ Billett er allerede kjøpt".into(),
                    reassurance: "Kjøpt av Søster. Alt er ordnet.".into(),
                    expires_at: now + 3600,
                    created_by: "Svein".into(),
                    priority: 0,
                },
                now,
            )
            .unwrap();

        // Unapproved phishing email must NEVER appear on board
        let phishing = db
            .create_message(&NewMessage {
                kind: "email".into(),
                sender: "fake-posten@scam.example".into(),
                subject: "Betal toll nå!".into(),
                summary: "Mistanke om svindel".into(),
                body: "Klikk her".into(),
                received_at: now,
                approved: false,
                external_id: None,
            })
            .unwrap();

        let note = db
            .create_message(&NewMessage {
                kind: "family_note".into(),
                sender: "Svein".into(),
                subject: "Ringer i kveld".into(),
                summary: "Ringer deg kl. 19 — Svein".into(),
                body: "".into(),
                received_at: now + 10,
                approved: true,
                external_id: None,
            })
            .unwrap();

        let snap = db.board_snapshot(now + 100, vec![]).unwrap();
        assert_eq!(snap.situations.len(), 1);
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].id, note.id);
        assert_ne!(snap.messages[0].id, phishing.id);

        // Dad taps "Fint, har sett det"
        assert!(db.ack_item("situation", s.id, now + 200).unwrap());
        let snap2 = db.board_snapshot(now + 200, vec![]).unwrap();
        assert_eq!(snap2.situations[0].acked_at, Some(now + 200));

        // After expiry, situation automatically disappears
        let snap_after = db.board_snapshot(now + 3601, vec![]).unwrap();
        assert!(snap_after.situations.is_empty());
    }

    #[test]
    fn situations_sort_by_priority_then_newest_first() {
        let db = Database::open_in_memory().unwrap();
        let now = 1_766_500_000;

        let routine_soon = db
            .create_situation(
                &NewSituation {
                    title: "Routine soon".into(),
                    status_badge: "✓ OK".into(),
                    reassurance: "Expires sooner".into(),
                    expires_at: now + 1000,
                    created_by: "Familie".into(),
                    priority: 0,
                },
                now,
            )
            .unwrap();

        let urgent_later = db
            .create_situation(
                &NewSituation {
                    title: "Urgent long".into(),
                    status_badge: "⚠ Viktig".into(),
                    reassurance: "Expires much later".into(),
                    expires_at: now + 100_000,
                    created_by: "Familie".into(),
                    priority: 1,
                },
                now + 10,
            )
            .unwrap();

        let routine_newer = db
            .create_situation(
                &NewSituation {
                    title: "Routine newer".into(),
                    status_badge: "✓ Nyere".into(),
                    reassurance: "Added after urgent".into(),
                    expires_at: now + 50_000,
                    created_by: "Familie".into(),
                    priority: 0,
                },
                now + 20,
            )
            .unwrap();

        let snap = db.board_snapshot(now + 30, vec![]).unwrap();
        let ids: Vec<i64> = snap.situations.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![urgent_later.id, routine_newer.id, routine_soon.id]);
        assert_eq!(snap.situations[0].priority, 1);
    }

    #[derive(Debug, Clone)]
    enum DbOp {
        AddSituation { ttl_secs: i64 },
        AddEmail { approved: bool },
        AckSituation(usize),
        AdvanceClock(i64),
    }

    fn db_op_strategy() -> impl Strategy<Value = DbOp> {
        prop_oneof![
            (60i64..7200).prop_map(|ttl_secs| DbOp::AddSituation { ttl_secs }),
            any::<bool>().prop_map(|approved| DbOp::AddEmail { approved }),
            (0usize..10).prop_map(DbOp::AckSituation),
            (1i64..4000).prop_map(DbOp::AdvanceClock),
        ]
    }

    proptest! {
        #[test]
        fn prop_board_never_leaks_expired_situations_or_unapproved_emails(
            ops in prop::collection::vec(db_op_strategy(), 1..50)
        ) {
            let db = Database::open_in_memory().unwrap();
            let mut now: i64 = 1_766_500_000;
            let mut created_sits = Vec::new();

            for op in ops {
                match op {
                    DbOp::AddSituation { ttl_secs } => {
                        let s = db.create_situation(&NewSituation {
                            title: "Sak".into(),
                            status_badge: "✓ Ordnet".into(),
                            reassurance: "Alt er ordnet".into(),
                            expires_at: now + ttl_secs,
                            created_by: "Svein".into(),
                            priority: 0,
                        }, now).unwrap();
                        created_sits.push(s.id);
                    }
                    DbOp::AddEmail { approved } => {
                        db.create_message(&NewMessage {
                            kind: "email".into(),
                            sender: "test@example.com".into(),
                            subject: "Emne".into(),
                            summary: "Sammendrag".into(),
                            body: "Innhold".into(),
                            received_at: now,
                            approved,
                            external_id: None,
                        }).unwrap();
                    }
                    DbOp::AckSituation(idx) => {
                        if !created_sits.is_empty() {
                            let id = created_sits[idx % created_sits.len()];
                            db.ack_item("situation", id, now).unwrap();
                        }
                    }
                    DbOp::AdvanceClock(dt) => {
                        now += dt;
                    }
                }

                let snap = db.board_snapshot(now, vec![]).unwrap();
                // Safety invariant 1: NO expired situation ever appears
                for s in &snap.situations {
                    prop_assert!(s.expires_at > now);
                }
                // Safety invariant 2: NO unapproved email ever appears
                for m in &snap.messages {
                    prop_assert!(m.approved);
                }
                // Safety invariant 3: content_hash is always 64-char hex SHA-256
                prop_assert_eq!(snap.content_hash.len(), 64);
            }
        }
    }

    #[test]
    fn allowlist_strictly_rejects_lookalike_phishing_domains_and_dedups_emails() {
        assert!(sender_matches_pattern("info@sas.no", "@sas.no"));
        assert!(sender_matches_pattern("INFO@mail.sas.no", "@sas.no"));
        assert!(!sender_matches_pattern("info@evil-sas.no", "@sas.no"));
        assert!(!sender_matches_pattern("sas.no@scam.example", "@sas.no"));
        assert!(sender_matches_pattern("SveinA@Gmail.com", "sveina@gmail.com"));
        assert!(!sender_matches_pattern("other@gmail.com", "sveina@gmail.com"));

        let db = Database::open_in_memory().unwrap();
        let msg = NewMessage {
            kind: "email".into(),
            sender: "info@sas.no".into(),
            subject: "Flybillett".into(),
            summary: "Flybillett til Oslo".into(),
            body: "Detaljer".into(),
            received_at: 1_798_000_000,
            approved: true,
            external_id: Some("<msg-123@sas.no>".into()),
        };
        let inserted = db.ingest_email_if_new(&msg).unwrap().unwrap();
        assert!(db.ingest_email_if_new(&msg).unwrap().is_none(), "duplicate Message-ID must be ignored");

        // Deleting a triaged/spam email records a tombstone so the next IMAP poll will NOT re-ingest it
        assert!(db.delete_message(inserted.id).unwrap());
        assert!(db.has_seen_email("<msg-123@sas.no>").unwrap());
        assert!(
            db.ingest_email_if_new(&msg).unwrap().is_none(),
            "dismissed Message-ID must never be re-ingested"
        );
    }

    #[test]
    fn board_orders_messages_by_approved_at_desc_and_migrates_legacy_db() {
        // 1. Verify safe migration from a pre-approved_at schema
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK(kind IN ('family_note', 'email')),
                sender TEXT NOT NULL,
                subject TEXT NOT NULL,
                summary TEXT NOT NULL,
                body TEXT NOT NULL,
                received_at INTEGER NOT NULL,
                approved INTEGER NOT NULL DEFAULT 0,
                acked_at INTEGER,
                external_id TEXT UNIQUE
            );
            INSERT INTO messages (kind, sender, subject, summary, body, received_at, approved)
            VALUES ('family_note', 'Svein', 'Fra Svein', 'Legacy note', 'Legacy note', 1798000000, 1);
            "#,
        )
        .unwrap();
        let db = Database::init(conn).unwrap();
        let snap0 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        assert_eq!(snap0.messages.len(), 1);
        assert_eq!(snap0.messages[0].approved_at, None);
        let legacy_id = snap0.messages[0].id;

        // 2. Older email (received 5 days before legacy note) approved later must sort ABOVE legacy note
        let old_email = db
            .create_message_at(
                &NewMessage {
                    kind: "email".into(),
                    sender: "Polar Kraft".into(),
                    subject: "Norgespris".into(),
                    summary: "Strømoppdatering".into(),
                    body: "Detaljer".into(),
                    received_at: 1_797_500_000,
                    approved: false,
                    external_id: Some("<pk-1@polarkraft.no>".into()),
                },
                1_798_050_000,
            )
            .unwrap();
        assert_eq!(old_email.approved_at, None);

        assert!(db
            .set_message_approved_at(old_email.id, true, 1_798_060_000)
            .unwrap());

        let snap1 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        let ids1: Vec<i64> = snap1.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids1, vec![old_email.id, legacy_id]);
        assert_eq!(snap1.messages[0].approved_at, Some(1_798_060_000));

        // 3. New family note created approved at an even later time sorts at index 0
        let new_note = db
            .create_message_at(
                &NewMessage {
                    kind: "family_note".into(),
                    sender: "Søster".into(),
                    subject: "Fra Søster".into(),
                    summary: "Kommer innom i morgen".into(),
                    body: "Kommer innom i morgen".into(),
                    received_at: 1_798_070_000,
                    approved: true,
                    external_id: None,
                },
                1_798_070_000,
            )
            .unwrap();
        let snap2 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        let ids2: Vec<i64> = snap2.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids2, vec![new_note.id, old_email.id, legacy_id]);

        // 4. Hiding clears approved_at; re-approving bumps it to the top
        assert!(db
            .set_message_approved_at(legacy_id, false, 1_798_075_000)
            .unwrap());
        let snap3 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        let ids3: Vec<i64> = snap3.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids3, vec![new_note.id, old_email.id]);

        assert!(db
            .set_message_approved_at(legacy_id, true, 1_798_080_000)
            .unwrap());
        let snap4 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        let ids4: Vec<i64> = snap4.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids4, vec![legacy_id, new_note.id, old_email.id]);

        // 5. Same-second batch auto-approval tie-breaks by received_at DESC
        let batch_older = db
            .create_message_at(
                &NewMessage {
                    kind: "email".into(),
                    sender: "SAS".into(),
                    subject: "A".into(),
                    summary: "Eldre i batch".into(),
                    body: "".into(),
                    received_at: 1_798_085_000,
                    approved: true,
                    external_id: Some("<batch-a@sas.no>".into()),
                },
                1_798_090_000,
            )
            .unwrap();
        let batch_newer = db
            .create_message_at(
                &NewMessage {
                    kind: "email".into(),
                    sender: "SAS".into(),
                    subject: "B".into(),
                    summary: "Nyere i batch".into(),
                    body: "".into(),
                    received_at: 1_798_086_000,
                    approved: true,
                    external_id: Some("<batch-b@sas.no>".into()),
                },
                1_798_090_000,
            )
            .unwrap();
        let snap5 = db.board_snapshot(1_798_100_000, vec![]).unwrap();
        let ids5: Vec<i64> = snap5.messages.iter().map(|m| m.id).collect();
        assert_eq!(
            ids5,
            vec![batch_newer.id, batch_older.id, legacy_id, new_note.id, old_email.id]
        );
    }

    #[test]
    fn migrates_legacy_messages_check_constraint_to_allow_sms_and_dedups_window() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK(kind IN ('family_note', 'email')),
                sender TEXT NOT NULL,
                subject TEXT NOT NULL,
                summary TEXT NOT NULL,
                body TEXT NOT NULL,
                received_at INTEGER NOT NULL,
                approved INTEGER NOT NULL DEFAULT 0,
                approved_at INTEGER,
                acked_at INTEGER,
                external_id TEXT UNIQUE
            );
            INSERT INTO messages (id, kind, sender, subject, summary, body, received_at, approved, approved_at)
            VALUES (10, 'family_note', 'Svein', 'Hei', 'Hei', 'Hei', 1798000000, 1, 1798000000);
            DELETE FROM messages WHERE id = 10;
            "#,
        )
        .unwrap();

        let db = Database::init(conn).unwrap();

        // SMS insert succeeds on migrated table and does NOT reuse deleted id 10
        let sms = db
            .ingest_sms_if_new("+4790012345", "Time kl 14 i morgen", 1_798_100_000)
            .unwrap()
            .expect("first sms should insert");
        assert!(sms.id > 10, "expected sqlite_sequence to be preserved (>10), got {}", sms.id);
        assert_eq!(sms.kind, "sms");
        assert!(!sms.approved);

        // Unapproved SMS never leaks onto board snapshot
        let snap = db.board_snapshot(1_798_100_010, vec![]).unwrap();
        assert!(snap.messages.is_empty());

        // Identical SMS within 120s is deduplicated
        assert!(
            db.ingest_sms_if_new("+4790012345", "Time kl 14 i morgen", 1_798_100_060)
                .unwrap()
                .is_none()
        );

        // Identical SMS later (>120s) is accepted as a new message
        let later = db
            .ingest_sms_if_new("+4790012345", "Time kl 14 i morgen", 1_798_100_300)
            .unwrap()
            .expect("later sms outside dedup window should insert");
        assert!(later.id > sms.id);
    }

    #[test]
    fn birthdays_appear_14_days_ahead_through_birthday_and_clear_day_after() {
        let db = Database::open_in_memory().unwrap();
        let oslo_ts = |y: i32, m: u32, d: u32, h: u32, min: u32, offset_h: i64| -> i64 {
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(h, min, 0)
                .unwrap()
                .and_utc()
                .timestamp()
                - offset_h * 3600
        };

        // Validation rejects empty names, bogus dates, and out-of-range birth years
        assert!(
            db.create_birthday(
                &NewBirthday {
                    name: "   ".into(),
                    month: 3,
                    day: 1,
                    birth_year: None,
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000
            )
            .is_err()
        );
        assert!(
            db.create_birthday(
                &NewBirthday {
                    name: "Ugyldig".into(),
                    month: 2,
                    day: 30,
                    birth_year: None,
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000
            )
            .is_err()
        );
        assert!(
            db.create_birthday(
                &NewBirthday {
                    name: "Ugyldig".into(),
                    month: 4,
                    day: 31,
                    birth_year: None,
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000
            )
            .is_err()
        );
        assert!(
            db.create_birthday(
                &NewBirthday {
                    name: "Ugyldig".into(),
                    month: 5,
                    day: 10,
                    birth_year: Some(1800),
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000
            )
            .is_err()
        );

        let b_plain = db
            .create_birthday(
                &NewBirthday {
                    name: "Kari".into(),
                    month: 2,
                    day: 26,
                    birth_year: None,
                    notes: "Søster".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000,
            )
            .unwrap();
        let b_age = db
            .create_birthday(
                &NewBirthday {
                    name: "Ola".into(),
                    month: 1,
                    day: 5,
                    birth_year: Some(1977),
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000,
            )
            .unwrap();
        let b_leap = db
            .create_birthday(
                &NewBirthday {
                    name: "Per".into(),
                    month: 2,
                    day: 29,
                    birth_year: Some(2000),
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000,
            )
            .unwrap();
        assert_eq!(db.list_all_birthdays().unwrap().len(), 3);

        // 15 days before Feb 26 (Feb 11 23:59 CET) -> NOT shown yet
        let snap_15 = db
            .board_snapshot(oslo_ts(2027, 2, 11, 23, 59, 1), vec![])
            .unwrap();
        assert!(snap_15.events.is_empty());

        // 14 days before Feb 26 (Feb 12 00:00 CET) -> Kari shown (Per is Feb 28 in non-leap 2027, 16 days out)
        let snap_14 = db
            .board_snapshot(oslo_ts(2027, 2, 12, 0, 0, 1), vec![])
            .unwrap();
        assert_eq!(snap_14.events.len(), 1);
        assert_eq!(snap_14.events[0].id, -b_plain.id);
        assert_eq!(snap_14.events[0].title, "🎂 Kari har bursdag");
        assert_eq!(snap_14.events[0].notes, "Søster");
        assert_eq!(snap_14.events[0].kind.as_deref(), Some("birthday"));
        assert!(snap_14.events[0].all_day);

        // Same-day regular event at 09:00 CET sorts AFTER Kari's birthday on Feb 26
        db.create_event(
            &NewEvent {
                title: "Legetime".into(),
                starts_at: oslo_ts(2027, 2, 26, 9, 0, 1),
                ends_at: None,
                notes: "".into(),
                created_by: "tester".into(),
            },
            1_798_000_000,
        )
        .unwrap();

        // Mid-day on the birthday (15:00 CET): birthday sorts before same-day regular event
        let snap_midday = db
            .board_snapshot(oslo_ts(2027, 2, 26, 15, 0, 1), vec![])
            .unwrap();
        assert_eq!(snap_midday.events[0].title, "🎂 Kari har bursdag");
        assert_eq!(snap_midday.events[1].title, "Legetime");
        // Leap-day Per is celebrated Feb 28 in non-leap 2027 (2 days away)
        assert_eq!(snap_midday.events[2].id, -b_leap.id);
        assert_eq!(snap_midday.events[2].title, "🎂 Per fyller 27 år");

        // Still visible at 23:59 CET on the birthday itself (even after morning events age out)
        let snap_day = db
            .board_snapshot(oslo_ts(2027, 2, 26, 23, 59, 1), vec![])
            .unwrap();
        assert_eq!(snap_day.events[0].title, "🎂 Kari har bursdag");
        assert_eq!(snap_day.events[1].id, -b_leap.id);

        // At 00:00 CET the day after (Feb 27), Kari's birthday clears immediately
        let snap_after = db
            .board_snapshot(oslo_ts(2027, 2, 27, 0, 0, 1), vec![])
            .unwrap();
        assert!(snap_after.events.iter().all(|e| e.id != -b_plain.id));
        assert!(snap_after.events.iter().any(|e| e.id == -b_leap.id));

        // Cross-year rollover: on Dec 25, 2026, Ola's Jan 5 birthday shows turning 50 in 2027!
        let snap_dec = db
            .board_snapshot(oslo_ts(2026, 12, 25, 12, 0, 1), vec![])
            .unwrap();
        assert_eq!(snap_dec.events.len(), 1);
        assert_eq!(snap_dec.events[0].id, -b_age.id);
        assert_eq!(snap_dec.events[0].title, "🎂 Ola fyller 50 år");

        // DST summer test (CEST = UTC+2): July 20 birthday still visible at 23:30 CEST (21:30 UTC),
        // cleared at 00:05 CEST July 21 (22:05 UTC July 20)
        let b_summer = db
            .create_birthday(
                &NewBirthday {
                    name: "Sommer".into(),
                    month: 7,
                    day: 20,
                    birth_year: None,
                    notes: "".into(),
                    is_self: false,
                    created_by: "tester".into(),
                },
                1_798_000_000,
            )
            .unwrap();
        let snap_cest_late = db
            .board_snapshot(oslo_ts(2027, 7, 20, 23, 30, 2), vec![])
            .unwrap();
        assert!(snap_cest_late.events.iter().any(|e| e.id == -b_summer.id));
        let snap_cest_after = db
            .board_snapshot(oslo_ts(2027, 7, 21, 0, 5, 2), vec![])
            .unwrap();
        assert!(snap_cest_after.events.iter().all(|e| e.id != -b_summer.id));

        assert!(db.delete_birthday(b_summer.id).unwrap());
        assert!(!db.delete_birthday(b_summer.id).unwrap());
    }

    #[test]
    fn self_birthday_shows_congrats_only_on_the_day_and_migrates_legacy_table() {
        let conn = Connection::open_in_memory().unwrap();
        // Legacy table without is_self column
        conn.execute_batch(
            r#"
            CREATE TABLE birthdays (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                month INTEGER NOT NULL CHECK(month BETWEEN 1 AND 12),
                day INTEGER NOT NULL CHECK(day BETWEEN 1 AND 31),
                birth_year INTEGER,
                notes TEXT NOT NULL DEFAULT '',
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            INSERT INTO birthdays (name, month, day, birth_year, notes, created_by, created_at)
            VALUES ('Venn', 6, 10, NULL, '', 'tester', 1798000000);
            "#,
        )
        .unwrap();
        let db = Database::init(conn).unwrap();
        let existing = db.list_all_birthdays().unwrap();
        assert_eq!(existing.len(), 1);
        assert!(!existing[0].is_self);

        let b_self = db
            .create_birthday(
                &NewBirthday {
                    name: "Pappa".into(),
                    month: 4,
                    day: 12,
                    birth_year: Some(1945),
                    notes: "Håper du får en kjempefin dag!".into(),
                    is_self: true,
                    created_by: "tester".into(),
                },
                1_798_000_000,
            )
            .unwrap();
        assert!(b_self.is_self);

        let oslo_ts = |y: i32, m: u32, d: u32, h: u32, min: u32, offset_h: i64| -> i64 {
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(h, min, 0)
                .unwrap()
                .and_utc()
                .timestamp()
                - offset_h * 3600
        };

        // Day before (April 11 23:59 CEST) -> hidden
        let before = db
            .board_snapshot(oslo_ts(2027, 4, 11, 23, 59, 2), vec![])
            .unwrap();
        assert!(before.events.iter().all(|e| e.id != -b_self.id));

        // On the day itself (April 12 00:00 and 23:59 CEST) -> warm congrats with age
        for (h, min) in [(0, 0), (23, 59)] {
            let on_day = db
                .board_snapshot(oslo_ts(2027, 4, 12, h, min, 2), vec![])
                .unwrap();
            let ev = on_day.events.iter().find(|e| e.id == -b_self.id).unwrap();
            assert_eq!(ev.title, "🎉 Gratulerer med 82-årsdagen!");
            assert_eq!(ev.notes, "Håper du får en kjempefin dag!");
            assert_eq!(ev.kind.as_deref(), Some("birthday"));
            assert!(ev.all_day);
        }

        // Day after (April 13 00:00 CEST) -> hidden again
        let after = db
            .board_snapshot(oslo_ts(2027, 4, 13, 0, 0, 2), vec![])
            .unwrap();
        assert!(after.events.iter().all(|e| e.id != -b_self.id));
    }
}
