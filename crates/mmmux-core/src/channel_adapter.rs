//! Local Channel Adapter abstraction (`herdr`, `hc`, `rex`, `tmux`) and
//! Layer 1 high-frequency transition-only status monitor with turn fencing and
//! `tmux` quiescence debouncing.

use crate::secret_redactor::redact_and_truncate_summary;
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus, TaskStatusEvent,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

/// Minimum and maximum local polling interval (`5..=10s`).
pub const MIN_POLL_INTERVAL_MS: u64 = 5_000;
pub const MAX_POLL_INTERVAL_MS: u64 = 10_000;
/// Default `tmux` shell quiescence debounce before inferred `Done` (`15s`).
pub const DEFAULT_TMUX_QUIESCENCE_MS: u64 = 15_000;

/// Live sample returned by a [`ChannelAdapter::poll_status`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSample {
    pub task_id: String,
    pub parent_session: Option<String>,
    pub turn_id: Option<String>,
    pub dispatch_id: Option<String>,
    pub status: TaskExecutionStatus,
    pub confidence: StatusConfidence,
    /// Optional signals for `tmux` quiescence debouncing:
    pub foreground_is_shell: bool,
    pub prompt_visible: bool,
    pub last_activity_ms: u64,
    pub session_file_mtime_ms: Option<u64>,
    pub raw_summary: Option<String>,
}

/// Unified local backend Channel Adapter (`dispatch`, `poll_status`, `read_tail`).
pub trait ChannelAdapter: Send + Sync {
    fn kind(&self) -> TaskChannelKind;
    fn dispatch(&self, target: &str, text: &str) -> Result<(), String>;
    fn poll_status(&self, target: &str) -> Result<ChannelSample, String>;
    fn read_tail(&self, target: &str, lines: usize) -> Result<String, String>;
}

/// Native Herdr socket adapter (`herdr`).
pub struct HerdrSocketAdapter {
    pub binary: String,
}

impl Default for HerdrSocketAdapter {
    fn default() -> Self {
        Self {
            binary: "herdr".to_owned(),
        }
    }
}

impl ChannelAdapter for HerdrSocketAdapter {
    fn kind(&self) -> TaskChannelKind {
        TaskChannelKind::Herdr
    }

    fn dispatch(&self, target: &str, text: &str) -> Result<(), String> {
        run_cli_argv(&self.binary, &["pane", "send", target, text]).map(|_| ())
    }

    fn poll_status(&self, target: &str) -> Result<ChannelSample, String> {
        let tail = self.read_tail(target, 20)?;
        let (status, confidence) = infer_status_from_output(&tail);
        Ok(ChannelSample {
            task_id: format!("task_{target}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            status,
            confidence,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: 0,
            session_file_mtime_ms: None,
            raw_summary: Some(tail),
        })
    }

    fn read_tail(&self, target: &str, lines: usize) -> Result<String, String> {
        let n = lines.clamp(1, 200).to_string();
        run_cli_argv(&self.binary, &["pane", "read", target, "--lines", &n])
    }
}

/// Discover an installed `hc` binary (`MMMUX_HC_BIN` -> `PATH` -> `~/.local/bin/hc` -> `/opt/homebrew/bin/hc`).
pub fn discover_hc_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("MMMUX_HC_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_file() {
            return Some(trimmed.to_owned());
        }
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let bin_name = if cfg!(windows) { "hc.exe" } else { "hc" };
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let candidate = std::path::PathBuf::from(home)
                .join(".local")
                .join("bin")
                .join(bin_name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        let homebrew = std::path::PathBuf::from("/opt/homebrew/bin").join(bin_name);
        if homebrew.is_file() {
            return Some(homebrew.to_string_lossy().into_owned());
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HcMachineInfo {
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub why: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct HcStatusObject {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    msg: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum HcStatusField {
    Text(String),
    Object(HcStatusObject),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct HcTerminalInfoRaw {
    address: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    status: Option<HcStatusField>,
    #[serde(default)]
    turn: Option<u64>,
    #[serde(default, rename = "where")]
    where_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HcTerminalInfo {
    pub address: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_msg: Option<String>,
    #[serde(default)]
    pub turn: Option<u64>,
    #[serde(default, rename = "where")]
    pub where_label: Option<String>,
}

impl<'de> Deserialize<'de> for HcTerminalInfo {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = HcTerminalInfoRaw::deserialize(deserializer)?;
        let (status, status_app, status_title, status_msg) = match raw.status {
            None => (None, None, None, None),
            Some(HcStatusField::Text(s)) => (Some(s), None, None, None),
            Some(HcStatusField::Object(obj)) => {
                let redacted_msg = obj
                    .msg
                    .as_deref()
                    .map(|m| redact_and_truncate_summary(m).0)
                    .filter(|m| !m.is_empty());
                (obj.state, obj.app, obj.title, redacted_msg)
            }
        };
        Ok(Self {
            address: raw.address,
            agent: raw.agent,
            name: raw.name,
            parent: raw.parent,
            cwd: raw.cwd,
            state: raw.state,
            status,
            status_app,
            status_title,
            status_msg,
            turn: raw.turn,
            where_label: raw.where_label,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum HcGetEnvelope {
    Wrapped { terminal: HcTerminalInfo },
    Direct(HcTerminalInfo),
}

pub fn parse_hc_get_json(raw: &str) -> Result<HcTerminalInfo, String> {
    match serde_json::from_str::<HcGetEnvelope>(raw) {
        Ok(HcGetEnvelope::Wrapped { terminal }) | Ok(HcGetEnvelope::Direct(terminal)) => {
            Ok(terminal)
        }
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HcLsSnapshot {
    #[serde(default)]
    pub machines: Vec<HcMachineInfo>,
    #[serde(default)]
    pub terminals: Vec<HcTerminalInfo>,
}

/// `hc` CLI / API adapter (`hc` >= `0.1.23`).
pub struct HcCliAdapter {
    pub binary: String,
}

impl Default for HcCliAdapter {
    fn default() -> Self {
        Self {
            binary: discover_hc_binary().unwrap_or_else(|| "hc".to_owned()),
        }
    }
}

impl HcCliAdapter {
    pub fn with_discovered() -> Result<Self, String> {
        let binary = discover_hc_binary()
            .ok_or_else(|| "hc binary not found (set MMMUX_HC_BIN or install hc)".to_owned())?;
        Ok(Self { binary })
    }

    pub fn ls_json(&self) -> Result<HcLsSnapshot, String> {
        let raw = run_cli_argv_with_env(&self.binary, &["ls", "--json"], &[])?;
        serde_json::from_str::<HcLsSnapshot>(&raw).map_err(|e| format!("parse hc ls --json: {e}"))
    }

    pub fn get_json(&self, target: &str) -> Result<HcTerminalInfo, String> {
        let raw = run_cli_argv_with_env(&self.binary, &["get", target, "--json"], &[])?;
        parse_hc_get_json(&raw).map_err(|e| format!("parse hc get {target} --json: {e}"))
    }

    pub fn interrupt(&self, target: &str) -> Result<(), String> {
        run_cli_argv_with_env(&self.binary, &["interrupt", target], &[]).map(|_| ())
    }

    pub fn map_status(raw: Option<&str>) -> (TaskExecutionStatus, StatusConfidence) {
        match raw.map(str::trim) {
            Some("working") | Some("running") => {
                (TaskExecutionStatus::Working, StatusConfidence::Exact)
            }
            Some("blocked") | Some("needs_input") | Some("waiting_approval") => {
                (TaskExecutionStatus::Blocked, StatusConfidence::Exact)
            }
            Some("failed") | Some("error") => {
                (TaskExecutionStatus::Failed, StatusConfidence::Exact)
            }
            Some("done") => (TaskExecutionStatus::Done, StatusConfidence::Exact),
            Some("idle") => (TaskExecutionStatus::Idle, StatusConfidence::Exact),
            _ => (TaskExecutionStatus::Working, StatusConfidence::Inferred),
        }
    }

    pub fn redacted_where(raw: Option<&str>) -> Option<String> {
        raw.map(|w| redact_and_truncate_summary(w).0)
    }
}

impl ChannelAdapter for HcCliAdapter {
    fn kind(&self) -> TaskChannelKind {
        TaskChannelKind::Hc
    }

    fn dispatch(&self, target: &str, text: &str) -> Result<(), String> {
        run_cli_argv_with_env(
            &self.binary,
            &["send", target, text],
            &[("HC_TERMINAL_ID", "mmmux")],
        )
        .map(|_| ())
    }

    fn poll_status(&self, target: &str) -> Result<ChannelSample, String> {
        if let Ok(info) = self.get_json(target) {
            let (status, confidence) = Self::map_status(info.status.as_deref());
            let raw_summary = info
                .where_label
                .as_deref()
                .map(|w| redact_and_truncate_summary(w).0)
                .or_else(|| info.status_msg.clone())
                .or_else(|| info.status.clone());
            return Ok(ChannelSample {
                task_id: format!("task_{}", info.address),
                parent_session: info.parent,
                turn_id: info.turn.map(|t| format!("turn_{t}")),
                dispatch_id: None,
                status,
                confidence,
                foreground_is_shell: matches!(
                    info.agent.as_deref(),
                    Some("zsh" | "bash" | "sh" | "fish" | "nu")
                ),
                prompt_visible: matches!(info.status.as_deref(), Some("idle" | "done")),
                last_activity_ms: 0,
                session_file_mtime_ms: None,
                raw_summary,
            });
        }
        let tail = self.read_tail(target, 20)?;
        let (status, confidence) = infer_status_from_output(&tail);
        Ok(ChannelSample {
            task_id: format!("task_{target}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            status,
            confidence,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: 0,
            session_file_mtime_ms: None,
            raw_summary: Some(redact_and_truncate_summary(&tail).0),
        })
    }

    fn read_tail(&self, target: &str, lines: usize) -> Result<String, String> {
        let raw = run_cli_argv_with_env(&self.binary, &["read", target], &[])?;
        let cap = lines.clamp(1, 200);
        let all: Vec<&str> = raw.lines().collect();
        if all.len() <= cap {
            Ok(raw)
        } else {
            Ok(all[all.len() - cap..].join("\n"))
        }
    }
}

/// `rex` multiplexer adapter (`rex`).
pub struct RexAdapter {
    pub binary: String,
}

impl Default for RexAdapter {
    fn default() -> Self {
        Self {
            binary: "rex".to_owned(),
        }
    }
}

impl ChannelAdapter for RexAdapter {
    fn kind(&self) -> TaskChannelKind {
        TaskChannelKind::Rex
    }

    fn dispatch(&self, target: &str, text: &str) -> Result<(), String> {
        run_cli_argv(&self.binary, &["send", target, text]).map(|_| ())
    }

    fn poll_status(&self, target: &str) -> Result<ChannelSample, String> {
        let tail = self.read_tail(target, 20)?;
        let (status, confidence) = infer_status_from_output(&tail);
        Ok(ChannelSample {
            task_id: format!("task_{target}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            status,
            confidence,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: 0,
            session_file_mtime_ms: None,
            raw_summary: Some(tail),
        })
    }

    fn read_tail(&self, target: &str, lines: usize) -> Result<String, String> {
        let n = lines.clamp(1, 200).to_string();
        run_cli_argv(&self.binary, &["capture", target, "--lines", &n])
    }
}

/// `tmux` adapter with foreground-command capture and shell-quiescence hints.
pub struct TmuxAdapter {
    pub binary: String,
}

impl Default for TmuxAdapter {
    fn default() -> Self {
        Self {
            binary: "tmux".to_owned(),
        }
    }
}

impl ChannelAdapter for TmuxAdapter {
    fn kind(&self) -> TaskChannelKind {
        TaskChannelKind::Tmux
    }

    fn dispatch(&self, target: &str, text: &str) -> Result<(), String> {
        run_cli_argv(&self.binary, &["send-keys", "-t", target, "-l", text])?;
        run_cli_argv(&self.binary, &["send-keys", "-t", target, "Enter"]).map(|_| ())
    }

    fn poll_status(&self, target: &str) -> Result<ChannelSample, String> {
        let fg = run_cli_argv(
            &self.binary,
            &[
                "display-message",
                "-p",
                "-t",
                target,
                "#{pane_current_command}",
            ],
        )
        .unwrap_or_default();
        let fg_trimmed = fg.trim();
        let is_shell = matches!(fg_trimmed, "zsh" | "bash" | "sh" | "fish" | "nu");
        let tail = self.read_tail(target, 20).unwrap_or_default();
        let prompt_visible = tail
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .is_some_and(|l| {
                let t = l.trim_end();
                t.ends_with('$') || t.ends_with('%') || t.ends_with('>') || t.ends_with('#')
            });
        Ok(ChannelSample {
            task_id: format!("task_{target}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            status: if is_shell && prompt_visible {
                TaskExecutionStatus::Done
            } else {
                TaskExecutionStatus::Working
            },
            confidence: StatusConfidence::Inferred,
            foreground_is_shell: is_shell,
            prompt_visible,
            last_activity_ms: 0,
            session_file_mtime_ms: None,
            raw_summary: Some(tail),
        })
    }

    fn read_tail(&self, target: &str, lines: usize) -> Result<String, String> {
        let start = format!("-{}", lines.clamp(1, 200));
        run_cli_argv(
            &self.binary,
            &["capture-pane", "-p", "-t", target, "-S", &start],
        )
    }
}

fn infer_status_from_output(output: &str) -> (TaskExecutionStatus, StatusConfidence) {
    let lower = output.to_ascii_lowercase();
    if lower.contains("\"agent_status\":\"blocked\"")
        || lower.contains("approval_required")
        || lower.contains("allow / deny")
    {
        return (TaskExecutionStatus::Blocked, StatusConfidence::Exact);
    }
    if lower.contains("\"agent_status\":\"failed\"")
        || lower.contains("worker_failed")
        || lower.contains("exited with code 1")
    {
        return (TaskExecutionStatus::Failed, StatusConfidence::Exact);
    }
    if lower.contains("\"agent_status\":\"done\"")
        || lower.contains("worker_done")
        || lower.contains("\"agent_status\":\"idle\"")
    {
        return (TaskExecutionStatus::Done, StatusConfidence::Exact);
    }
    (TaskExecutionStatus::Working, StatusConfidence::Inferred)
}

fn run_cli_argv(binary: &str, args: &[&str]) -> Result<String, String> {
    run_cli_argv_with_env(binary, args, &[])
}

fn run_cli_argv_with_env(
    binary: &str,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Result<String, String> {
    let mut cmd = Command::new(binary);
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "HC_SOCKET",
        "XDG_RUNTIME_DIR",
    ] {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.args(args);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawn {binary}: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|e| format!("collect {binary}: {e}"))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(format!(
                        "{binary} exited {}: {}",
                        output.status,
                        stderr.trim()
                    ));
                }
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{binary} timed out after 5s"));
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("wait {binary}: {e}"));
            }
        }
    }
}

#[derive(Debug, Clone)]
struct MonitoredTargetState {
    active_turn: Option<String>,
    last_status: TaskExecutionStatus,
    quiescent_since_ms: Option<u64>,
    completed_turns: BTreeSet<String>,
}

/// Stateful transition-only monitor enforcing:
/// - `poll_interval_ms` clamped to `5..=10s`
/// - zero events when status stays unchanged
/// - `turn_id` / `dispatch_id` fencing against duplicate stale-turn completion
/// - `tmux` quiescence debounce (`foreground_is_shell` + `prompt_visible` +
///   no recent `session_file_mtime_ms` updates for `tmux_quiescence_ms`)
/// - optional local `SecretRedactor` (`<= 280`B) vs strict `MetadataOnly`
pub struct TransitionMonitor {
    device_id: String,
    poll_interval_ms: u64,
    tmux_quiescence_ms: u64,
    payload_mode: TaskEventPayloadMode,
    next_local_seq: u64,
    targets: BTreeMap<String, MonitoredTargetState>,
}

impl TransitionMonitor {
    pub fn new(
        device_id: impl Into<String>,
        poll_interval_ms: u64,
        tmux_quiescence_ms: u64,
        payload_mode: TaskEventPayloadMode,
        initial_seq: u64,
    ) -> Self {
        Self {
            device_id: device_id.into(),
            poll_interval_ms: poll_interval_ms.clamp(MIN_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS),
            tmux_quiescence_ms: tmux_quiescence_ms.max(1_000),
            payload_mode,
            next_local_seq: initial_seq.max(1),
            targets: BTreeMap::new(),
        }
    }

    pub const fn poll_interval_ms(&self) -> u64 {
        self.poll_interval_ms
    }

    /// Evaluate one sample (from native event or 5–10s polling) and return a
    /// `TaskStatusEvent` **only** on a verified state transition.
    pub fn observe(
        &mut self,
        channel: TaskChannelKind,
        target: &str,
        sample: &ChannelSample,
        now_ms: u64,
        event_id: String,
    ) -> Option<TaskStatusEvent> {
        let key = format!("{}:{}", channel.as_str(), target);
        let turn_fence = sample
            .dispatch_id
            .as_deref()
            .or(sample.turn_id.as_deref())
            .map(str::to_owned);

        let entry = self
            .targets
            .entry(key)
            .or_insert_with(|| MonitoredTargetState {
                active_turn: None,
                last_status: TaskExecutionStatus::Idle,
                quiescent_since_ms: None,
                completed_turns: BTreeSet::new(),
            });

        // Reject any late/out-of-order sample (including Working) belonging to a completed turn.
        if let Some(ref fence) = turn_fence
            && entry.completed_turns.contains(fence)
        {
            return None;
        }

        // Switching to a fresh turn/dispatch resets target state & tmux quiescence timer.
        if let Some(ref fence) = turn_fence
            && entry.active_turn.as_ref() != Some(fence)
        {
            entry.active_turn = Some(fence.clone());
            entry.last_status = TaskExecutionStatus::Idle;
            entry.quiescent_since_ms = None;
        }

        let mut effective_status = sample.status;
        if channel == TaskChannelKind::Tmux
            && sample.confidence == StatusConfidence::Inferred
            && sample.status == TaskExecutionStatus::Done
        {
            let mtime_recent = sample
                .session_file_mtime_ms
                .is_some_and(|m| now_ms.saturating_sub(m) < self.tmux_quiescence_ms);
            let activity_recent = sample.last_activity_ms > 0
                && now_ms.saturating_sub(sample.last_activity_ms) < self.tmux_quiescence_ms;
            if !sample.foreground_is_shell
                || !sample.prompt_visible
                || mtime_recent
                || activity_recent
            {
                entry.quiescent_since_ms = None;
                effective_status = TaskExecutionStatus::Working;
            } else {
                let started = *entry.quiescent_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(started) < self.tmux_quiescence_ms {
                    effective_status = TaskExecutionStatus::Working;
                }
            }
        } else {
            entry.quiescent_since_ms = None;
        }

        if effective_status == entry.last_status {
            return None;
        }

        let prev_status = entry.last_status;
        entry.last_status = effective_status;

        if effective_status.is_terminal()
            && effective_status != TaskExecutionStatus::Idle
            && let Some(fence) = turn_fence
        {
            if entry.completed_turns.len() > 256
                && let Some(oldest) = entry.completed_turns.iter().next().cloned()
            {
                entry.completed_turns.remove(&oldest);
            }
            entry.completed_turns.insert(fence);
        }

        let local_seq = self.next_local_seq;
        self.next_local_seq += 1;

        let (payload_mode, summary, summary_sha256, encrypted_payload_b64) = match self.payload_mode
        {
            TaskEventPayloadMode::MetadataOnly => {
                (TaskEventPayloadMode::MetadataOnly, None, None, None)
            }
            TaskEventPayloadMode::CompactSummaryRedacted => {
                let raw = sample
                    .raw_summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(effective_status.as_str());
                let (redacted, sha) = redact_and_truncate_summary(raw);
                (
                    TaskEventPayloadMode::CompactSummaryRedacted,
                    Some(redacted),
                    Some(sha),
                    None,
                )
            }
            TaskEventPayloadMode::EncryptedEnvelope => {
                (TaskEventPayloadMode::MetadataOnly, None, None, None)
            }
        };

        Some(TaskStatusEvent {
            event_id,
            device_id: self.device_id.clone(),
            local_seq,
            cloud_cursor: None,
            task_id: sample.task_id.clone(),
            parent_session: sample.parent_session.clone(),
            turn_id: sample.turn_id.clone(),
            dispatch_id: sample.dispatch_id.clone(),
            channel,
            target: target.to_owned(),
            prev_status,
            status: effective_status,
            status_confidence: sample.confidence,
            payload_mode,
            summary,
            summary_sha256,
            encrypted_payload_b64,
            completed_at_ms: now_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hc_get_json_accepts_object_string_null_and_envelope() {
        let obj_payload = r#"{
            "address": "t2c9",
            "agent": "antigravity",
            "name": "worker-1",
            "cwd": "/private/tmp/work",
            "state": "idle",
            "status": {
                "app": "antigravity",
                "state": "done",
                "title": "Finish build",
                "msg": "Done with token sk-secret1234567890abcdefghijklmnop"
            },
            "turn": 7
        }"#;
        let info = parse_hc_get_json(obj_payload).expect("parse object status");
        assert_eq!(info.address, "t2c9");
        assert_eq!(info.status.as_deref(), Some("done"));
        assert_eq!(info.status_app.as_deref(), Some("antigravity"));
        assert_eq!(info.status_title.as_deref(), Some("Finish build"));
        let msg = info.status_msg.as_deref().unwrap_or("");
        assert!(!msg.contains("sk-secret1234567890"));
        assert!(msg.len() <= 280);

        let wrapped_payload = r#"{
            "terminal": {
                "address": "t1a2",
                "status": "working"
            }
        }"#;
        let wrapped = parse_hc_get_json(wrapped_payload).expect("parse wrapped terminal");
        assert_eq!(wrapped.address, "t1a2");
        assert_eq!(wrapped.status.as_deref(), Some("working"));
        assert_eq!(wrapped.status_app, None);

        let null_payload = r#"{"address": "t0", "status": null}"#;
        let null_info = parse_hc_get_json(null_payload).expect("parse null status");
        assert_eq!(null_info.address, "t0");
        assert_eq!(null_info.status, None);
    }
}
