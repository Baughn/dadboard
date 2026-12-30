use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::db::Database;

/// Altibox Modell A `STREAM_MUSIC` volume controls connected Bluetooth audio devices
/// (and does not respond to the physical TV remote's IR volume buttons).
/// Keep a comfortable default of 6/15 rather than blasting connected BT headphones.
pub const ALTIBOX_DEFAULT_VOLUME: u8 = 6;
pub const TV_COOLDOWN: Duration = Duration::from_millis(2500);
pub const ADB_CMD_TIMEOUT: Duration = Duration::from_secs(10);
pub const VOICE_MUTE_AUTO_UNMUTE: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TvStatus {
    LiveTv,
    App { package: String, label: String },
    Standby,
    Unreachable { detail: String },
}

#[async_trait]
pub trait AdbTransport: Send + Sync {
    async fn shell(&self, cmd: &str) -> Result<String>;
    async fn reboot(&self) -> Result<()>;
    async fn reset_connection(&self) -> Result<()> {
        Ok(())
    }
}

/// Real local `adb` CLI transport (used on a wired LAN Anchor or loopback WS tunnel).
pub struct CliAdbTransport {
    pub adb_bin: String,
    pub target: String,
    pub adb_home: Option<String>,
    /// When using the tablet WebSocket loopback tunnel, fail fast if the tablet is disconnected
    /// instead of stalling on multi-attempt `adb` timeouts.
    pub required_tunnel: Option<Arc<crate::tunnel::TunnelHub>>,
}

#[async_trait]
impl AdbTransport for CliAdbTransport {
    async fn shell(&self, cmd: &str) -> Result<String> {
        if let Some(tunnel) = &self.required_tunnel {
            if !tunnel.is_tablet_connected() {
                bail!("tablet tunnel offline");
            }
        }
        let out = self.run_adb_shell(cmd).await;
        if let Err(err) = &out {
            let msg = err.to_string();
            // Auto-reconnect once if adb lost track of the loopback tunnel or dynamic target
            if msg.contains("not found")
                || msg.contains("offline")
                || msg.contains("closed")
                || msg.contains("timed out")
            {
                let _ = self.reset_connection().await;
                return self.run_adb_shell(cmd).await;
            }
        }
        out
    }

    async fn reboot(&self) -> Result<()> {
        if let Some(tunnel) = &self.required_tunnel {
            if !tunnel.is_tablet_connected() {
                bail!("tablet tunnel offline");
            }
        }
        let mut command = tokio::process::Command::new(&self.adb_bin);
        if let Some(home) = &self.adb_home {
            command.env("HOME", home);
        }
        command.args(["-s", &self.target, "reboot"]);
        let output = tokio::time::timeout(ADB_CMD_TIMEOUT, command.output())
            .await
            .context("adb reboot timed out")?
            .context("spawn adb reboot")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("adb reboot failed: {}", stderr.trim());
        }
        Ok(())
    }

    async fn reset_connection(&self) -> Result<()> {
        if let Some(tunnel) = &self.required_tunnel {
            if !tunnel.is_tablet_connected() {
                bail!("tablet tunnel offline");
            }
        }
        let mut disc = tokio::process::Command::new(&self.adb_bin);
        if let Some(home) = &self.adb_home {
            disc.env("HOME", home);
        }
        let _ = tokio::time::timeout(ADB_CMD_TIMEOUT, disc.args(["disconnect", &self.target]).output()).await;

        let mut conn = tokio::process::Command::new(&self.adb_bin);
        if let Some(home) = &self.adb_home {
            conn.env("HOME", home);
        }
        let _ = tokio::time::timeout(ADB_CMD_TIMEOUT, conn.args(["connect", &self.target]).output()).await;
        Ok(())
    }
}

impl CliAdbTransport {
    async fn run_adb_shell(&self, cmd: &str) -> Result<String> {
        let mut command = tokio::process::Command::new(&self.adb_bin);
        if let Some(home) = &self.adb_home {
            command.env("HOME", home);
        }
        command.args(["-s", &self.target, "shell", cmd]);
        let output = tokio::time::timeout(ADB_CMD_TIMEOUT, command.output())
            .await
            .context("adb shell timed out")?
            .context("spawn adb shell")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("adb shell failed ({}): {}", output.status, stderr.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

/// Stub transport used when no TV bridge is configured yet (never touches live TV).
pub struct DisabledAdbTransport;

#[async_trait]
impl AdbTransport for DisabledAdbTransport {
    async fn shell(&self, _cmd: &str) -> Result<String> {
        bail!("TV bridge not connected")
    }

    async fn reboot(&self) -> Result<()> {
        bail!("TV bridge not connected")
    }
}

#[derive(Default)]
struct VoiceMuteState {
    saved_volume: Option<u8>,
    generation: u64,
}

pub struct TvController {
    transport: Arc<dyn AdbTransport>,
    db: Option<Arc<Database>>,
    action_lock: Mutex<Option<Instant>>,
    voice_mute: Arc<Mutex<VoiceMuteState>>,
    cooldown: Duration,
    escape_delay: Duration,
    wake_delay: Duration,
    mute_safety_timeout: Duration,
}

impl TvController {
    pub fn new(transport: Arc<dyn AdbTransport>) -> Self {
        Self {
            transport,
            db: None,
            action_lock: Mutex::new(None),
            voice_mute: Arc::new(Mutex::new(VoiceMuteState::default())),
            cooldown: TV_COOLDOWN,
            escape_delay: Duration::from_millis(1200),
            wake_delay: Duration::from_millis(2200),
            mute_safety_timeout: VOICE_MUTE_AUTO_UNMUTE,
        }
    }

    pub fn with_db(mut self, db: Arc<Database>) -> Self {
        self.db = Some(db);
        self
    }

    #[cfg(test)]
    pub fn with_timings(
        transport: Arc<dyn AdbTransport>,
        cooldown: Duration,
        escape_delay: Duration,
    ) -> Self {
        Self {
            transport,
            db: None,
            action_lock: Mutex::new(None),
            voice_mute: Arc::new(Mutex::new(VoiceMuteState::default())),
            cooldown,
            escape_delay,
            wake_delay: Duration::from_millis(0),
            mute_safety_timeout: Duration::from_secs(60),
        }
    }

    async fn ensure_awake(&self) {
        let was_asleep = match self.transport.shell("dumpsys power | grep mWakefulness=").await {
            Ok(p) => p.contains("Asleep") || p.contains("Dozing"),
            Err(_) => false,
        };
        let _ = self.transport.shell("input keyevent KEYCODE_WAKEUP").await;
        if was_asleep && !self.wake_delay.is_zero() {
            tokio::time::sleep(self.wake_delay).await;
        }
    }

    /// Stateless 90s-style channel tuning:
    /// wake if needed -> pin volume 6/15 -> `KEYCODE_TV` escape -> pause -> digits -> readback.
    /// Enforces a cooldown lock so panic-mashing never interleaves partial digit sequences.
    pub async fn tune_channel(&self, channel_number: u16) -> Result<TvStatus> {
        if channel_number == 0 || channel_number > 999 {
            bail!("invalid channel number: {channel_number}");
        }
        let mut last_action = self.action_lock.lock().await;
        if let Some(prev) = *last_action {
            if prev.elapsed() < self.cooldown {
                bail!("tv_busy");
            }
        }
        *last_action = Some(Instant::now());

        // Wake (with settle pause if waking from standby) & keep BT STREAM_MUSIC at safe 6/15
        self.ensure_awake().await;
        let _ = self
            .transport
            .shell(&format!(
                "cmd media_session volume --stream 3 --set {ALTIBOX_DEFAULT_VOLUME}"
            ))
            .await;

        // Stateless escape from any app/launcher/menu back to Altibox Live TV
        self.transport
            .shell("input keyevent KEYCODE_TV")
            .await
            .context("send KEYCODE_TV escape")?;

        if !self.escape_delay.is_zero() {
            tokio::time::sleep(self.escape_delay).await;
        }

        // Send each channel digit cleanly in sequence
        for ch in channel_number.to_string().chars() {
            let keycode = format!("KEYCODE_{ch}");
            self.transport
                .shell(&format!("input keyevent {keycode}"))
                .await
                .with_context(|| format!("send digit {keycode}"))?;
        }

        *last_action = Some(Instant::now());
        Ok(self.read_status_inner().await)
    }

    pub async fn back_to_live_tv(&self) -> Result<TvStatus> {
        let mut last_action = self.action_lock.lock().await;
        if let Some(prev) = *last_action {
            if prev.elapsed() < self.cooldown {
                bail!("tv_busy");
            }
        }
        *last_action = Some(Instant::now());

        self.ensure_awake().await;
        self.transport
            .shell("input keyevent KEYCODE_TV")
            .await
            .context("send KEYCODE_TV escape")?;

        *last_action = Some(Instant::now());
        Ok(self.read_status_inner().await)
    }

    pub async fn reset_connection(&self) -> Result<()> {
        self.transport.reset_connection().await
    }

    /// Temporarily mutes/unmutes the TV during voice recognition on the tablet
    /// using only `cmd media_session volume --stream 3` (no `KEYCODE_VOLUME_MUTE` toggle).
    /// - Reads and saves the current volume before setting 0, then restores that exact value.
    /// - Already-silent TVs (`volume == 0`) are left untouched.
    /// - Standby-safe: refuses to mute (and avoids waking) a sleeping TV box.
    /// - Restart-safe: persists the saved volume in SQLite so a server restart mid-dictation
    ///   restores the TV via `recover_pending_voice_mute()`.
    /// - Safety net: automatically restores volume after `mute_safety_timeout` (45s).
    pub async fn set_voice_mute(&self, muted: bool) -> Result<bool> {
        let mut st = self.voice_mute.lock().await;

        if muted {
            if st.saved_volume.is_some() {
                st.generation = st.generation.wrapping_add(1);
                self.spawn_safety_restore(st.generation);
                return Ok(true);
            }
            if let Ok(power) = self
                .transport
                .shell("dumpsys power | grep mWakefulness=")
                .await
            {
                if power.contains("Asleep") || power.contains("Dozing") {
                    return Ok(false);
                }
            }
            let vol_out = self
                .transport
                .shell("cmd media_session volume --stream 3 --get")
                .await
                .context("read current STREAM_MUSIC volume")?;
            let current = parse_media_session_volume(&vol_out);
            if current == Some(0) {
                return Ok(false);
            }
            let restore_vol = current.unwrap_or(ALTIBOX_DEFAULT_VOLUME);

            if let Some(db) = &self.db {
                let _ = db.save_voice_mute_volume(restore_vol, Utc::now().timestamp());
            }
            if let Err(err) = self
                .transport
                .shell("cmd media_session volume --stream 3 --set 0")
                .await
                .context("mute STREAM_MUSIC volume to 0")
            {
                // `--set 0` may have applied on the TV box before timing out/disconnecting.
                // Attempt immediate restore; keep the persisted DB row if restore fails so
                // reconnect/startup can still recover the saved volume.
                let _ = restore_volume_inner(
                    &*self.transport,
                    self.db.as_deref(),
                    &mut st,
                    restore_vol,
                )
                .await;
                return Err(err);
            }

            st.saved_volume = Some(restore_vol);
            st.generation = st.generation.wrapping_add(1);
            self.spawn_safety_restore(st.generation);
            Ok(true)
        } else {
            let saved = st.saved_volume.or_else(|| {
                self.db
                    .as_ref()
                    .and_then(|db| db.load_voice_mute_volume().ok().flatten())
            });
            let Some(vol) = saved else {
                return Ok(false);
            };
            restore_volume_inner(&*self.transport, self.db.as_deref(), &mut st, vol).await?;
            Ok(false)
        }
    }

    /// Restores TV volume if a previous server instance crashed or restarted mid-dictation.
    /// Returns `Ok(Some(vol))` if a persisted mute was restored.
    pub async fn recover_pending_voice_mute(&self) -> Result<Option<u8>> {
        let mut st = self.voice_mute.lock().await;
        if st.saved_volume.is_some() {
            // An active dictation in THIS process owns the mute state right now.
            return Ok(None);
        }
        let Some(vol) = self
            .db
            .as_ref()
            .and_then(|db| db.load_voice_mute_volume().ok().flatten())
        else {
            return Ok(None);
        };
        restore_volume_inner(&*self.transport, self.db.as_deref(), &mut st, vol).await?;
        Ok(Some(vol))
    }

    fn spawn_safety_restore(&self, my_gen: u64) {
        let state_ref = self.voice_mute.clone();
        let transport_ref = self.transport.clone();
        let db_ref = self.db.clone();
        let timeout = self.mute_safety_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            let mut guard = state_ref.lock().await;
            if guard.generation == my_gen {
                if let Some(vol) = guard.saved_volume {
                    let _ = restore_volume_inner(&*transport_ref, db_ref.as_deref(), &mut guard, vol)
                        .await;
                }
            }
        });
    }

    pub async fn status(&self) -> TvStatus {
        self.read_status_inner().await
    }

    pub async fn reboot(&self) -> Result<()> {
        self.transport.reboot().await
    }

    async fn read_status_inner(&self) -> TvStatus {
        let power = match self
            .transport
            .shell("dumpsys power | grep mWakefulness=")
            .await
        {
            Ok(p) => p,
            Err(err) => {
                return TvStatus::Unreachable {
                    detail: err.to_string(),
                };
            }
        };
        if power.contains("Asleep") || power.contains("Dozing") {
            return TvStatus::Standby;
        }
        match self
            .transport
            .shell("dumpsys activity activities | grep ResumedActivity")
            .await
        {
            Ok(out) => parse_resumed_activity(&out),
            Err(err) => TvStatus::Unreachable {
                detail: err.to_string(),
            },
        }
    }
}

/// Parses `cmd media_session volume --stream 3 --get` output (e.g. `volume is 8 in range [0..15]`).
pub fn parse_media_session_volume(output: &str) -> Option<u8> {
    let lower = output.to_ascii_lowercase();
    let idx = lower.find("volume is ")?;
    let rest = &lower[idx + "volume is ".len()..];
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u8>().ok()
}

async fn restore_volume_inner(
    transport: &dyn AdbTransport,
    db: Option<&Database>,
    st: &mut VoiceMuteState,
    vol: u8,
) -> Result<()> {
    transport
        .shell(&format!("cmd media_session volume --stream 3 --set {vol}"))
        .await
        .with_context(|| format!("restore STREAM_MUSIC volume to {vol}"))?;
    st.saved_volume = None;
    st.generation = st.generation.wrapping_add(1);
    if let Some(db) = db {
        let _ = db.clear_voice_mute_volume();
    }
    Ok(())
}

/// Parses real `dumpsys activity activities | grep ResumedActivity` output from Altibox Modell A.
pub fn parse_resumed_activity(dumpsys_output: &str) -> TvStatus {
    // Example real output from 192.168.10.87:
    //   topResumedActivity=ActivityRecord{abc123 u0 no.altibox.stb/tv.threess.threeready.ui.generic.activity.MainActivity t12}
    //   mResumedActivity: ActivityRecord{def456 u0 no.nrk.tv/.androidtv.MainActivityTv t19}
    for line in dumpsys_output.lines() {
        let Some(u0_idx) = line.find(" u0 ") else {
            continue;
        };
        let rest = &line[u0_idx + 4..];
        let pkg = rest
            .split('/')
            .next()
            .unwrap_or("")
            .trim();
        if pkg.is_empty() {
            continue;
        }
        return match pkg {
            "no.altibox.stb" => TvStatus::LiveTv,
            "no.nrk.tv" => TvStatus::App {
                package: pkg.to_string(),
                label: "NRK TV".to_string(),
            },
            "no.tv2.sumo" => TvStatus::App {
                package: pkg.to_string(),
                label: "TV 2 Play".to_string(),
            },
            "no.altibox.radio" => TvStatus::App {
                package: pkg.to_string(),
                label: "Altibox Radio".to_string(),
            },
            "com.google.android.youtube.tv" => TvStatus::App {
                package: pkg.to_string(),
                label: "YouTube".to_string(),
            },
            other => TvStatus::App {
                package: other.to_string(),
                label: other.to_string(),
            },
        };
    }
    TvStatus::Unreachable {
        detail: "no resumed activity found".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct MockAdb {
        commands: StdMutex<Vec<String>>,
        resumed: StdMutex<String>,
        volume: StdMutex<u8>,
        fail: StdMutex<bool>,
    }

    impl MockAdb {
        fn new(resumed: &str) -> Self {
            Self {
                commands: StdMutex::new(Vec::new()),
                resumed: StdMutex::new(resumed.to_string()),
                volume: StdMutex::new(6),
                fail: StdMutex::new(false),
            }
        }
    }

    #[async_trait]
    impl AdbTransport for MockAdb {
        async fn shell(&self, cmd: &str) -> Result<String> {
            if *self.fail.lock().unwrap() {
                bail!("connection refused");
            }
            self.commands.lock().unwrap().push(cmd.to_string());
            if cmd.contains("mWakefulness") {
                return Ok("  mWakefulness=Awake".to_string());
            }
            if cmd.contains("media_session volume") && cmd.contains("--get") {
                let vol = *self.volume.lock().unwrap();
                return Ok(format!("[V] will get volume\n[V] volume is {vol} in range [0..15]\n"));
            }
            if cmd.contains("ResumedActivity") {
                return Ok(self.resumed.lock().unwrap().clone());
            }
            Ok(String::new())
        }

        async fn reboot(&self) -> Result<()> {
            self.commands.lock().unwrap().push("REBOOT".to_string());
            Ok(())
        }
    }

    #[test]
    fn parses_real_altibox_resumed_activity_lines() {
        let live = "    topResumedActivity=ActivityRecord{7c2a1 u0 no.altibox.stb/tv.threess.threeready.ui.generic.activity.MainActivity t42}";
        assert_eq!(parse_resumed_activity(live), TvStatus::LiveTv);

        let nrk = "    mResumedActivity: ActivityRecord{9b1e2 u0 no.nrk.tv/no.nrk.tv.androidtv.MainActivityTv t51}";
        assert_eq!(
            parse_resumed_activity(nrk),
            TvStatus::App {
                package: "no.nrk.tv".to_string(),
                label: "NRK TV".to_string()
            }
        );

        let tv2 = "    topResumedActivity=ActivityRecord{111 u0 no.tv2.sumo/.MainActivity t9}";
        assert_eq!(
            parse_resumed_activity(tv2),
            TvStatus::App {
                package: "no.tv2.sumo".to_string(),
                label: "TV 2 Play".to_string()
            }
        );
    }

    #[tokio::test]
    async fn tune_channel_runs_stateless_escape_and_sets_default_volume_6() {
        let mock = Arc::new(MockAdb::new(
            "topResumedActivity=ActivityRecord{1 u0 no.altibox.stb/.MainActivity t1}",
        ));
        let ctrl = TvController::with_timings(
            mock.clone(),
            Duration::from_millis(50),
            Duration::from_millis(0),
        );

        let status = ctrl.tune_channel(12).await.unwrap();
        assert_eq!(status, TvStatus::LiveTv);

        let cmds = mock.commands.lock().unwrap().clone();
        assert!(cmds[0].contains("mWakefulness"));
        assert_eq!(cmds[1], "input keyevent KEYCODE_WAKEUP");
        assert!(cmds[2].contains("--set 6"));
        assert_eq!(cmds[3], "input keyevent KEYCODE_TV");
        assert_eq!(cmds[4], "input keyevent KEYCODE_1");
        assert_eq!(cmds[5], "input keyevent KEYCODE_2");
    }

    #[tokio::test]
    async fn panic_mashing_is_serialized_and_debounced_without_interleaving() {
        let mock = Arc::new(MockAdb::new(
            "topResumedActivity=ActivityRecord{1 u0 no.altibox.stb/.MainActivity t1}",
        ));
        let ctrl = Arc::new(TvController::with_timings(
            mock.clone(),
            Duration::from_secs(5),
            Duration::from_millis(20),
        ));

        let mut handles = Vec::new();
        for ch in [1u16, 2, 3, 12, 24] {
            let c = ctrl.clone();
            handles.push(tokio::spawn(async move { c.tune_channel(ch).await }));
        }
        let mut successes = 0;
        let mut busy = 0;
        for h in handles {
            match h.await.unwrap() {
                Ok(_) => successes += 1,
                Err(e) if e.to_string().contains("tv_busy") => busy += 1,
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        assert_eq!(successes, 1, "exactly one tap should execute during cooldown");
        assert_eq!(busy, 4, "overlapping panic taps should be cleanly rejected as busy");
    }

    #[tokio::test]
    async fn unreachable_box_reports_graceful_status() {
        let mock = Arc::new(MockAdb::new(""));
        *mock.fail.lock().unwrap() = true;
        let ctrl = TvController::with_timings(mock, Duration::from_millis(0), Duration::from_millis(0));
        assert!(matches!(ctrl.status().await, TvStatus::Unreachable { .. }));
    }

    #[tokio::test]
    async fn voice_mute_saves_and_restores_exact_volume_and_recovers_after_restart() {
        assert_eq!(parse_media_session_volume("[V] volume is 9 in range [0..15]"), Some(9));
        assert_eq!(parse_media_session_volume("volume is 0 in range [0..15]"), Some(0));
        assert_eq!(parse_media_session_volume("garbage"), None);

        let mock = Arc::new(MockAdb::new(
            "topResumedActivity=ActivityRecord{1 u0 no.altibox.stb/.MainActivity t1}",
        ));
        *mock.volume.lock().unwrap() = 9;
        let db = Arc::new(Database::open_in_memory().unwrap());
        let ctrl = TvController::with_timings(
            mock.clone(),
            Duration::from_millis(0),
            Duration::from_millis(0),
        )
        .with_db(db.clone());

        // Unmute when not muted -> no-op
        assert_eq!(ctrl.set_voice_mute(false).await.unwrap(), false);
        assert!(mock.commands.lock().unwrap().is_empty());

        // Mute once -> reads current volume (9), persists to SQLite, sets 0 (NO KEYCODE_VOLUME_MUTE!)
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), true);
        assert_eq!(db.load_voice_mute_volume().unwrap(), Some(9));
        let after_first = mock.commands.lock().unwrap().len();
        assert_eq!(after_first, 3);
        assert!(mock.commands.lock().unwrap().iter().all(|c| !c.contains("KEYCODE_VOLUME_MUTE")));
        assert!(mock.commands.lock().unwrap()[2].contains("--set 0"));

        // Second mute is idempotent -> no duplicate ADB command
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), true);
        assert_eq!(mock.commands.lock().unwrap().len(), after_first);

        // Unmute -> restores exact saved volume (9) and clears DB
        assert_eq!(ctrl.set_voice_mute(false).await.unwrap(), false);
        assert_eq!(db.load_voice_mute_volume().unwrap(), None);
        let cmds = mock.commands.lock().unwrap().clone();
        assert_eq!(cmds.len(), 4);
        assert!(cmds[3].contains("--set 9"));
        assert!(cmds.iter().all(|c| !c.contains("KEYCODE_VOLUME_MUTE")));

        // Already-silent TV (volume == 0) is left untouched
        *mock.volume.lock().unwrap() = 0;
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), false);
        assert_eq!(db.load_voice_mute_volume().unwrap(), None);

        // Simulate server restart mid-dictation: mute at volume 11, drop controller, recover on fresh controller
        *mock.volume.lock().unwrap() = 11;
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), true);
        assert_eq!(db.load_voice_mute_volume().unwrap(), Some(11));
        drop(ctrl);

        let fresh_ctrl = TvController::with_timings(
            mock.clone(),
            Duration::from_millis(0),
            Duration::from_millis(0),
        )
        .with_db(db.clone());
        assert_eq!(fresh_ctrl.recover_pending_voice_mute().await.unwrap(), Some(11));
        assert_eq!(db.load_voice_mute_volume().unwrap(), None);
        assert!(mock.commands.lock().unwrap().last().unwrap().contains("--set 11"));
    }

    struct FailOnCmdAdb {
        fail_substr: StdMutex<Option<String>>,
        commands: StdMutex<Vec<String>>,
    }

    #[async_trait]
    impl AdbTransport for FailOnCmdAdb {
        async fn shell(&self, cmd: &str) -> Result<String> {
            self.commands.lock().unwrap().push(cmd.to_string());
            if let Some(sub) = self.fail_substr.lock().unwrap().as_deref() {
                if cmd.contains(sub) {
                    bail!("injected timeout on {sub}");
                }
            }
            if cmd.contains("mWakefulness") {
                return Ok("mWakefulness=Awake".to_string());
            }
            if cmd.contains("--get") {
                return Ok("volume is 8 in range [0..15]".to_string());
            }
            Ok(String::new())
        }

        async fn reboot(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn status_short_circuits_when_power_probe_fails() {
        let adb = Arc::new(FailOnCmdAdb {
            fail_substr: StdMutex::new(Some("mWakefulness".to_string())),
            commands: StdMutex::new(Vec::new()),
        });
        let ctrl = TvController::with_timings(adb.clone(), Duration::from_millis(0), Duration::from_millis(0));
        assert!(matches!(ctrl.status().await, TvStatus::Unreachable { .. }));
        let cmds = adb.commands.lock().unwrap().clone();
        assert_eq!(cmds.len(), 1, "should not run ResumedActivity after power probe fails");
    }

    #[tokio::test]
    async fn failed_mute_set_attempts_restore_and_keeps_db_row_if_restore_fails() {
        let db = Arc::new(Database::open_in_memory().unwrap());

        // Case 1: `--set 0` fails AND restore `--set 8` also fails -> DB row stays persisted for recovery
        let adb = Arc::new(FailOnCmdAdb {
            fail_substr: StdMutex::new(Some("--set".to_string())),
            commands: StdMutex::new(Vec::new()),
        });
        let ctrl = TvController::with_timings(adb.clone(), Duration::from_millis(0), Duration::from_millis(0))
            .with_db(db.clone());
        assert!(ctrl.set_voice_mute(true).await.is_err());
        assert_eq!(db.load_voice_mute_volume().unwrap(), Some(8));
        let cmds = adb.commands.lock().unwrap().clone();
        assert!(cmds.iter().any(|c| c.contains("--set 0")));
        assert!(cmds.iter().any(|c| c.contains("--set 8")));

        // Case 2: `--set 0` fails, but restore `--set 8` succeeds -> DB row is cleared
        *adb.fail_substr.lock().unwrap() = Some("--set 0".to_string());
        adb.commands.lock().unwrap().clear();
        assert!(ctrl.set_voice_mute(true).await.is_err());
        assert_eq!(db.load_voice_mute_volume().unwrap(), None);
        assert!(adb.commands.lock().unwrap().iter().any(|c| c.contains("--set 8")));
    }
}
