use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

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

/// Real local `adb` CLI transport (used on a wired LAN Anchor or manual dev test).
pub struct CliAdbTransport {
    pub adb_bin: String,
    pub target: String,
    pub adb_home: Option<String>,
}

#[async_trait]
impl AdbTransport for CliAdbTransport {
    async fn shell(&self, cmd: &str) -> Result<String> {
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
    muted: bool,
    generation: u64,
}

pub struct TvController {
    transport: Arc<dyn AdbTransport>,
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
            action_lock: Mutex::new(None),
            voice_mute: Arc::new(Mutex::new(VoiceMuteState::default())),
            cooldown: TV_COOLDOWN,
            escape_delay: Duration::from_millis(1200),
            wake_delay: Duration::from_millis(2200),
            mute_safety_timeout: VOICE_MUTE_AUTO_UNMUTE,
        }
    }

    #[cfg(test)]
    pub fn with_timings(
        transport: Arc<dyn AdbTransport>,
        cooldown: Duration,
        escape_delay: Duration,
    ) -> Self {
        Self {
            transport,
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

    /// Temporarily mutes/unmutes the TV during voice recognition on the tablet.
    /// - Idempotent: tracks whether Dadboard itself muted the TV so a stray unmute
    ///   never toggles an already-unmuted TV into silence.
    /// - Standby-safe: refuses to mute (and avoids waking) a sleeping TV box.
    /// - Safety net: automatically unmutes after `mute_safety_timeout` (45s) if the
    ///   tablet drops Wi-Fi or crashes mid-dictation.
    pub async fn set_voice_mute(&self, muted: bool) -> Result<bool> {
        let mut st = self.voice_mute.lock().await;
        if st.muted == muted {
            return Ok(st.muted);
        }

        if muted {
            if let Ok(power) = self
                .transport
                .shell("dumpsys power | grep mWakefulness=")
                .await
            {
                if power.contains("Asleep") || power.contains("Dozing") {
                    return Ok(false);
                }
            }
            self.transport
                .shell("input keyevent KEYCODE_VOLUME_MUTE")
                .await
                .context("send KEYCODE_VOLUME_MUTE (mute)")?;
            let _ = self
                .transport
                .shell("cmd media_session volume --stream 3 --set 0")
                .await;
            st.muted = true;
            st.generation = st.generation.wrapping_add(1);
            let my_gen = st.generation;
            let state_ref = self.voice_mute.clone();
            let transport_ref = self.transport.clone();
            let timeout = self.mute_safety_timeout;
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                let mut guard = state_ref.lock().await;
                if guard.muted && guard.generation == my_gen {
                    guard.muted = false;
                    guard.generation = guard.generation.wrapping_add(1);
                    let _ = transport_ref
                        .shell(&format!(
                            "cmd media_session volume --stream 3 --set {ALTIBOX_DEFAULT_VOLUME}"
                        ))
                        .await;
                    let _ = transport_ref
                        .shell("input keyevent KEYCODE_VOLUME_MUTE")
                        .await;
                }
            });
            Ok(true)
        } else {
            st.muted = false;
            st.generation = st.generation.wrapping_add(1);
            let _ = self
                .transport
                .shell(&format!(
                    "cmd media_session volume --stream 3 --set {ALTIBOX_DEFAULT_VOLUME}"
                ))
                .await;
            self.transport
                .shell("input keyevent KEYCODE_VOLUME_MUTE")
                .await
                .context("send KEYCODE_VOLUME_MUTE (unmute)")?;
            Ok(false)
        }
    }

    pub async fn status(&self) -> TvStatus {
        self.read_status_inner().await
    }

    pub async fn reboot(&self) -> Result<()> {
        self.transport.reboot().await
    }

    async fn read_status_inner(&self) -> TvStatus {
        let power = self
            .transport
            .shell("dumpsys power | grep mWakefulness=")
            .await;
        if let Ok(p) = &power {
            if p.contains("Asleep") || p.contains("Dozing") {
                return TvStatus::Standby;
            }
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
        fail: StdMutex<bool>,
    }

    impl MockAdb {
        fn new(resumed: &str) -> Self {
            Self {
                commands: StdMutex::new(Vec::new()),
                resumed: StdMutex::new(resumed.to_string()),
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
    async fn voice_mute_is_idempotent_and_restores_volume() {
        let mock = Arc::new(MockAdb::new(
            "topResumedActivity=ActivityRecord{1 u0 no.altibox.stb/.MainActivity t1}",
        ));
        let ctrl = TvController::with_timings(
            mock.clone(),
            Duration::from_millis(0),
            Duration::from_millis(0),
        );

        // Unmute when not muted -> no-op
        assert_eq!(ctrl.set_voice_mute(false).await.unwrap(), false);
        assert!(mock.commands.lock().unwrap().is_empty());

        // Mute once -> sends wakefulness check, KEYCODE_VOLUME_MUTE, and stream 3 set 0
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), true);
        let after_first = mock.commands.lock().unwrap().len();
        assert_eq!(after_first, 3);

        // Second mute is idempotent -> no duplicate toggle
        assert_eq!(ctrl.set_voice_mute(true).await.unwrap(), true);
        assert_eq!(mock.commands.lock().unwrap().len(), after_first);

        // Unmute -> restores stream 3 volume 6 and toggles mute back off
        assert_eq!(ctrl.set_voice_mute(false).await.unwrap(), false);
        let cmds = mock.commands.lock().unwrap().clone();
        assert_eq!(cmds.len(), 5);
        assert!(cmds[3].contains("--set 6"));
        assert_eq!(cmds[4], "input keyevent KEYCODE_VOLUME_MUTE");

        // Second unmute -> no-op
        assert_eq!(ctrl.set_voice_mute(false).await.unwrap(), false);
        assert_eq!(mock.commands.lock().unwrap().len(), 5);
    }
}
