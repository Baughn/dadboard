use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;

pub const NORMAL_SILENCE_SECS: i64 = 300; // 5 min
pub const POST_DEPLOY_SILENCE_SECS: i64 = 120; // 2 min
pub const POST_DEPLOY_WINDOW_SECS: i64 = 600; // 10 min after deploy
pub const IMAP_FAILURE_ALERT_SECS: i64 = 7200; // 2 hours

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertEvent {
    TabletOffline { silent_secs: i64, post_deploy: bool },
    TabletRecovered { offline_secs: i64 },
    TrialBlacklisted { version: String, reason: String },
    ImapFailing { failing_secs: i64, last_error: String },
    ImapRecovered,
}

impl AlertEvent {
    pub fn format_message(&self) -> String {
        match self {
            AlertEvent::TabletOffline { silent_secs, post_deploy } => {
                if *post_deploy {
                    format!(
                        "⚠️ **Dadboard (POST-DEPLOY)**: Tablet silent for {silent_secs}s right after deploy!"
                    )
                } else {
                    format!(
                        "⚠️ **Dadboard**: Tablet missed heartbeats for {silent_secs}s (>5 min)."
                    )
                }
            }
            AlertEvent::TabletRecovered { offline_secs } => {
                format!("✅ **Dadboard**: Tablet back online after {offline_secs}s outage.")
            }
            AlertEvent::TrialBlacklisted { version, reason } => {
                format!(
                    "🚨 **Dadboard**: Rolled back and blacklisted trial bundle `{version}` ({reason})."
                )
            }
            AlertEvent::ImapFailing { failing_secs, last_error } => {
                format!(
                    "⚠️ **Dadboard**: Gmail IMAP poller failing for {}m ({last_error}). Check App Password.",
                    failing_secs / 60
                )
            }
            AlertEvent::ImapRecovered => "✅ **Dadboard**: Gmail IMAP poller recovered.".to_string(),
        }
    }
}

/// Pure, clock-injected dead-man alert state machine.
/// Deduplicates repeated offline ticks so Discord is never spammed every 10 seconds,
/// and sends a single recovery message once heartbeats resume.
#[derive(Debug, Clone, Default)]
pub struct AlertEngine {
    last_heartbeat_epoch: Option<i64>,
    last_deploy_epoch: Option<i64>,
    offline_alert_sent_at: Option<i64>,
    imap_first_error_at: Option<i64>,
    imap_alert_sent: bool,
}

impl AlertEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_deploy(&mut self, now_epoch: i64) {
        self.last_deploy_epoch = Some(now_epoch);
    }

    pub fn on_heartbeat(&mut self, now_epoch: i64) -> Option<AlertEvent> {
        let prev_hb = self.last_heartbeat_epoch;
        self.last_heartbeat_epoch = Some(now_epoch);

        if self.offline_alert_sent_at.take().is_some() {
            let offline_secs = prev_hb.map(|p| (now_epoch - p).max(0)).unwrap_or(0);
            return Some(AlertEvent::TabletRecovered { offline_secs });
        }
        None
    }

    pub fn on_trial_blacklisted(&mut self, version: String, reason: String) -> AlertEvent {
        AlertEvent::TrialBlacklisted { version, reason }
    }

    pub fn on_imap_ok(&mut self) -> Option<AlertEvent> {
        self.imap_first_error_at = None;
        if self.imap_alert_sent {
            self.imap_alert_sent = false;
            return Some(AlertEvent::ImapRecovered);
        }
        None
    }

    pub fn on_imap_error(&mut self, now_epoch: i64, err: String) -> Option<AlertEvent> {
        let first = *self.imap_first_error_at.get_or_insert(now_epoch);
        let failing_secs = (now_epoch - first).max(0);
        if failing_secs >= IMAP_FAILURE_ALERT_SECS && !self.imap_alert_sent {
            self.imap_alert_sent = true;
            return Some(AlertEvent::ImapFailing {
                failing_secs,
                last_error: err,
            });
        }
        None
    }

    pub fn tick(&mut self, now_epoch: i64) -> Option<AlertEvent> {
        let last_hb = self.last_heartbeat_epoch?;
        let silent_secs = now_epoch - last_hb;
        if silent_secs <= 0 {
            return None;
        }
        let post_deploy = self
            .last_deploy_epoch
            .map(|d| now_epoch >= d && (now_epoch - d) <= POST_DEPLOY_WINDOW_SECS)
            .unwrap_or(false);
        let threshold = if post_deploy {
            POST_DEPLOY_SILENCE_SECS
        } else {
            NORMAL_SILENCE_SECS
        };

        if silent_secs >= threshold && self.offline_alert_sent_at.is_none() {
            self.offline_alert_sent_at = Some(now_epoch);
            return Some(AlertEvent::TabletOffline {
                silent_secs,
                post_deploy,
            });
        }
        None
    }

    pub fn is_offline_alert_active(&self) -> bool {
        self.offline_alert_sent_at.is_some()
    }
}

#[async_trait]
pub trait AlertSink: Send + Sync {
    async fn send(&self, event: &AlertEvent) -> Result<()>;
}

/// Direct Discord Webhook HTTP POST sink (replaces unused `discord-notify`).
pub struct DiscordWebhookSink {
    client: reqwest::Client,
    webhook_url: Option<String>,
}

#[derive(Serialize)]
struct DiscordPayload<'a> {
    content: &'a str,
}

impl DiscordWebhookSink {
    pub fn new(webhook_url: Option<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            webhook_url,
        }
    }
}

#[async_trait]
impl AlertSink for DiscordWebhookSink {
    async fn send(&self, event: &AlertEvent) -> Result<()> {
        let msg = event.format_message();
        let Some(url) = self.webhook_url.as_deref().filter(|u| !u.is_empty()) else {
            tracing::warn!(alert = %msg, "Discord webhook URL not configured; logging alert locally");
            return Ok(());
        };
        let resp = self
            .client
            .post(url)
            .json(&DiscordPayload { content: &msg })
            .send()
            .await?;
        resp.error_for_status()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn normal_and_post_deploy_thresholds_and_dedup() {
        let mut eng = AlertEngine::new();
        assert_eq!(eng.on_heartbeat(1000), None);
        assert_eq!(eng.tick(1299), None);
        assert_eq!(
            eng.tick(1300),
            Some(AlertEvent::TabletOffline {
                silent_secs: 300,
                post_deploy: false
            })
        );
        // Deduplicated on subsequent ticks
        assert_eq!(eng.tick(1400), None);
        assert_eq!(eng.tick(1500), None);
        // Recovery fires once
        assert_eq!(
            eng.on_heartbeat(1520),
            Some(AlertEvent::TabletRecovered { offline_secs: 520 })
        );
        assert_eq!(eng.on_heartbeat(1530), None);

        // Post-deploy uses tighter 120s threshold
        eng.on_deploy(1530);
        assert_eq!(eng.tick(1649), None);
        assert_eq!(
            eng.tick(1650),
            Some(AlertEvent::TabletOffline {
                silent_secs: 120,
                post_deploy: true
            })
        );
    }

    #[derive(Debug, Clone)]
    enum Step {
        Heartbeat(u16),
        Deploy(u16),
        Tick(u16),
    }

    fn step_strategy() -> impl Strategy<Value = Step> {
        prop_oneof![
            (1u16..400).prop_map(Step::Heartbeat),
            (0u16..200).prop_map(Step::Deploy),
            (1u16..400).prop_map(Step::Tick),
        ]
    }

    proptest! {
        #[test]
        fn prop_alert_engine_never_spams_and_alternates_offline_recovered(
            steps in prop::collection::vec(step_strategy(), 1..80)
        ) {
            let mut eng = AlertEngine::new();
            let mut now: i64 = 10_000;
            let mut expect_offline_active = false;

            for step in steps {
                match step {
                    Step::Heartbeat(dt) => {
                        now += dt as i64;
                        let ev = eng.on_heartbeat(now);
                        if expect_offline_active {
                            let is_recovered = matches!(ev, Some(AlertEvent::TabletRecovered { .. }));
                            prop_assert!(is_recovered, "expected TabletRecovered, got {:?}", ev);
                            expect_offline_active = false;
                        } else {
                            prop_assert!(ev.is_none());
                        }
                    }
                    Step::Deploy(dt) => {
                        now += dt as i64;
                        eng.on_deploy(now);
                    }
                    Step::Tick(dt) => {
                        now += dt as i64;
                        let ev = eng.tick(now);
                        if expect_offline_active {
                            // Never spam duplicate offline alerts
                            prop_assert!(ev.is_none());
                        } else if let Some(AlertEvent::TabletOffline { .. }) = ev {
                            expect_offline_active = true;
                        }
                    }
                }
                prop_assert_eq!(eng.is_offline_alert_active(), expect_offline_active);
            }
        }
    }
}
