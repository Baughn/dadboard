use std::collections::VecDeque;
use std::sync::Mutex;

use chrono::Utc;
use serde::Serialize;

const MAX_DIAG_ENTRIES: usize = 60;

#[derive(Debug, Clone, Serialize)]
pub struct DiagEntry {
    pub ts: i64,
    pub category: String,
    pub message: String,
}

/// In-memory ring buffer of recent tablet/tunnel/TV events exposed on `/api/family/diagnostics`
/// so Svein can debug Altibox/WebSocket/OTA issues straight from `https://dad.brage.info/` in Dublin.
#[derive(Default)]
pub struct DiagLog {
    entries: Mutex<VecDeque<DiagEntry>>,
}

impl DiagLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, category: impl Into<String>, message: impl Into<String>) {
        let mut q = self.entries.lock().unwrap();
        if q.len() >= MAX_DIAG_ENTRIES {
            q.pop_front();
        }
        q.push_back(DiagEntry {
            ts: Utc::now().timestamp(),
            category: category.into(),
            message: message.into(),
        });
    }

    pub fn recent(&self) -> Vec<DiagEntry> {
        let q = self.entries.lock().unwrap();
        q.iter().rev().cloned().collect()
    }
}
