//! `mmmux` middleware orchestration contract (`Run`, `Task`, `Dispatch`,
//! `Decision Gate`, `SessionStream`) normalizing `herdr`/`hc`, `rex`, `tmux`,
//! and future direct-model streams behind one unified protocol surface.

use serde::{Deserialize, Serialize};

/// Supported terminal/agent execution backends behind the `mmmux` middleware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendAdapterKind {
    #[serde(rename = "hc", alias = "herdr")]
    Herdr,
    Rex,
    Tmux,
    MmNative,
    DirectModelFuture,
}

impl BackendAdapterKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Herdr => "hc",
            Self::Rex => "rex",
            Self::Tmux => "tmux",
            Self::MmNative => "mm_native",
            Self::DirectModelFuture => "direct_model_future",
        }
    }

    pub const fn native_strengths(self) -> &'static str {
        match self {
            Self::Herdr => "structured pane IPC, <hc from=...> peer routing, and native Herdr tabs",
            Self::Rex => "persistent session tree and fast local PTY multiplexing",
            Self::Tmux => "ubiquitous Unix headless panes and attach/capture compatibility",
            Self::MmNative => {
                "built-in mmmuxd PTY and background exec host with zero external dependencies"
            }
            Self::DirectModelFuture => "direct BYOK or subscription-credit streaming without TUI",
        }
    }

    pub const fn mmmux_gap_fillers(self) -> &'static str {
        "encrypted cross-network Relay/P2P, structured Decision Gate cards, Auto-Continue, and zero-plaintext audit"
    }
}

/// Unified run/task lifecycle states including terminal completion semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunLifecycleState {
    Active,
    Blocked,
    Settled,
    Ended,
    Destroyed,
}

impl RunLifecycleState {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Settled | Self::Ended | Self::Destroyed)
    }

    pub const fn requires_human_or_gate(self) -> bool {
        matches!(self, Self::Blocked)
    }
}

/// Interactive Decision Gate prompt classes surfaced in `/supervisor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionGateKind {
    OptionSelect,
    FolderTrust,
    CommandApproval,
    AutoContinue,
}

/// Structured event types emitted on `SessionStream` (ANSI-stripped).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStreamEventKind {
    Command,
    Diff,
    DecisionGate,
    Status,
    FinalExcerpt,
}

/// Pre-dispatch Worker contract enforcing `worker_done`, structured `ask`,
/// and token-efficient `final_excerpt` handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerDispatchContract {
    pub run_id: String,
    pub task_id: String,
    pub dispatch_id: String,
    pub turn_id: String,
    pub backend: BackendAdapterKind,
    pub require_worker_done: bool,
    pub structured_ask_enabled: bool,
    pub prefer_final_excerpt: bool,
}

impl WorkerDispatchContract {
    pub fn validate(&self) -> Result<(), String> {
        if self.run_id.trim().is_empty()
            || self.task_id.trim().is_empty()
            || self.dispatch_id.trim().is_empty()
            || self.turn_id.trim().is_empty()
        {
            return Err(
                "dispatch contract requires non-empty run/task/dispatch/turn ids".to_owned(),
            );
        }
        if !self.require_worker_done {
            return Err("worker_done reporting must remain enabled".to_owned());
        }
        if !self.structured_ask_enabled {
            return Err("structured_ask_enabled must remain true".to_owned());
        }
        Ok(())
    }
}

/// Strict Loop terminal outcome: never report exhausted or failed work as accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopTerminalOutcome {
    Accepted,
    Blocked,
    Exhausted,
}

/// Version-bound verification receipt pinning an `accepted` verdict to an exact
/// `artifact_head_sha` and bounded retry count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactVerificationReceipt {
    pub artifact_head_sha: String,
    pub verifier_id: String,
    pub outcome: LoopTerminalOutcome,
    pub attempt: u8,
    pub max_attempts: u8,
}

impl ArtifactVerificationReceipt {
    pub fn validate(&self) -> Result<(), String> {
        let sha = self.artifact_head_sha.trim();
        if !(7..=40).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("artifact_head_sha must be a 7..=40 char hex git SHA".to_owned());
        }
        if self.verifier_id.trim().is_empty() {
            return Err("verification receipt requires verifier_id".to_owned());
        }
        if self.attempt == 0 || self.attempt > self.max_attempts {
            return Err("verification attempt must be within 1..=max_attempts".to_owned());
        }
        Ok(())
    }

    pub const fn is_accepted(&self) -> bool {
        matches!(self.outcome, LoopTerminalOutcome::Accepted)
    }
}

/// First-class Wake Router delivery channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeChannelKind {
    Webhook,
    ExtensionDom,
    DesktopNotify,
    McpNotify,
}

/// Injection / notification policy for a Wake target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeDeliveryMode {
    SemiAutoDraft,
    AutoSendWhenIdle,
    NotifyOnly,
}

/// Terminal delivery outcome for a single Wake dispatch attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeDeliveryStatus {
    Delivered,
    SkippedBusy,
    Deduped,
    Failed,
}

/// Completion / Blocked / Exhausted notification event routed across channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeEvent {
    pub event_id: String,
    pub run_id: String,
    pub task_id: String,
    pub dispatch_id: String,
    pub pane_id: String,
    pub device_id: String,
    pub outcome: LoopTerminalOutcome,
    #[serde(default)]
    pub artifact_head_sha: Option<String>,
    pub compact_summary: String,
    #[serde(default)]
    pub decision_gate: Option<DecisionGateKind>,
    pub created_at_ms: u64,
}

impl WakeEvent {
    pub const MAX_COMPACT_SUMMARY_CHARS: usize = 512;

    pub fn validate(&self) -> Result<(), String> {
        for (name, val) in [
            ("event_id", &self.event_id),
            ("run_id", &self.run_id),
            ("task_id", &self.task_id),
            ("dispatch_id", &self.dispatch_id),
            ("pane_id", &self.pane_id),
            ("device_id", &self.device_id),
        ] {
            if val.trim() != val.as_str() {
                return Err(format!("{name} must not have leading/trailing whitespace"));
            }
            if val.is_empty() || val.len() > 128 {
                return Err(format!("{name} must be 1..=128 chars"));
            }
        }
        if let Some(ref sha) = self.artifact_head_sha {
            let t = sha.trim();
            if !(7..=40).contains(&t.len()) || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("artifact_head_sha must be a 7..=40 char hex git SHA".to_owned());
            }
        }
        let summary = self.compact_summary.trim();
        if summary.is_empty() || summary.chars().count() > Self::MAX_COMPACT_SUMMARY_CHARS {
            return Err("compact_summary must be 1..=512 chars".to_owned());
        }
        if summary.contains('\x1b') {
            return Err("compact_summary must be ANSI-free".to_owned());
        }
        Ok(())
    }

    pub fn format_compact_receipt(&self) -> String {
        let outcome = match self.outcome {
            LoopTerminalOutcome::Accepted => "accepted",
            LoopTerminalOutcome::Blocked => "blocked",
            LoopTerminalOutcome::Exhausted => "exhausted",
        };
        let sha_part = self
            .artifact_head_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" sha={}", &s[..s.len().min(12)]))
            .unwrap_or_default();
        let gate_part = self
            .decision_gate
            .map(|g| format!(" gate={g:?}").to_ascii_lowercase())
            .unwrap_or_default();
        let clean_summary: String = self
            .compact_summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "[mmmux wake] event={} run={} task={} pane={} outcome={outcome}{sha_part}{gate_part} | {clean_summary}",
            self.event_id, self.run_id, self.task_id, self.pane_id
        )
    }
}

/// Configured Wake destination (browser tab, desktop tray, or HTTPS webhook).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeTargetConfig {
    pub target_id: String,
    pub label: String,
    pub channel: WakeChannelKind,
    pub mode: WakeDeliveryMode,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    pub enabled: bool,
}

impl WakeTargetConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.target_id.trim().is_empty() || self.target_id.len() > 128 {
            return Err("target_id must be 1..=128 chars".to_owned());
        }
        if self.label.trim().is_empty() || self.label.len() > 128 {
            return Err("label must be 1..=128 chars".to_owned());
        }
        if self.channel == WakeChannelKind::Webhook {
            let url = self
                .endpoint_url
                .as_deref()
                .map(str::trim)
                .unwrap_or_default();
            if !url.starts_with("https://") {
                return Err("webhook target requires https:// endpoint_url".to_owned());
            }
        }
        Ok(())
    }
}

/// Recorded receipt for one Wake delivery attempt (`action_id` is unique).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeDeliveryReceipt {
    pub event_id: String,
    pub action_id: String,
    pub target_id: String,
    pub channel: WakeChannelKind,
    pub status: WakeDeliveryStatus,
    #[serde(default)]
    pub detail: Option<String>,
    pub delivered_at_ms: u64,
}

impl WakeDeliveryReceipt {
    pub fn validate(&self) -> Result<(), String> {
        if self.event_id.trim().is_empty()
            || self.action_id.trim().is_empty()
            || self.target_id.trim().is_empty()
        {
            return Err("receipt requires event_id, action_id, and target_id".to_owned());
        }
        Ok(())
    }
}

/// Hard cap on redacted external AI summary strings (`<= 280` UTF-8 bytes).
pub const MAX_EXTERNAL_AI_SUMMARY_BYTES: usize = 280;
/// Default `task_wait` long-poll timeout (`35s`, inside 25–45s recommendation).
pub const DEFAULT_TASK_WAIT_TIMEOUT_MS: u64 = 35_000;
/// Maximum `task_wait` long-poll timeout (`45s`, safely below 60s client MCP HTTP ceilings).
pub const MAX_TASK_WAIT_TIMEOUT_MS: u64 = 45_000;
/// Durable incremental `cloud_cursor` event stream retention (`7 days`).
pub const TASK_EVENT_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Task execution status tracked by Layer 1 transition monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutionStatus {
    Working,
    Done,
    Blocked,
    Failed,
    Idle,
}

impl TaskExecutionStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Blocked | Self::Failed | Self::Idle)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Idle => "idle",
        }
    }
}

/// Confidence level of a detected state transition (`exact` native hook/API vs
/// `inferred` CLI quiescence heuristic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusConfidence {
    Exact,
    Inferred,
}

/// Concrete local Channel Adapter source emitting a `TaskStatusEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskChannelKind {
    Herdr,
    Hc,
    Rex,
    Tmux,
    Exec,
    MmNative,
    DirectModelFuture,
}

impl TaskChannelKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Herdr => "herdr",
            Self::Hc => "hc",
            Self::Rex => "rex",
            Self::Tmux => "tmux",
            Self::Exec => "exec",
            Self::MmNative => "mm_native",
            Self::DirectModelFuture => "direct_model_future",
        }
    }
}

/// Zero-plaintext privacy mode for upstream `TaskStatusEvent` payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskEventPayloadMode {
    MetadataOnly,
    EncryptedEnvelope,
    CompactSummaryRedacted,
}

/// Canonical task state transition event across Layer 1 (local SQLite ledger
/// with `local_seq`) and Layer 2/3 (cloud bus with tenant monotonic `cloud_cursor`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatusEvent {
    pub event_id: String,
    pub device_id: String,
    pub local_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_cursor: Option<u64>,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    pub channel: TaskChannelKind,
    pub target: String,
    pub prev_status: TaskExecutionStatus,
    pub status: TaskExecutionStatus,
    pub status_confidence: StatusConfidence,
    pub payload_mode: TaskEventPayloadMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_payload_b64: Option<String>,
    pub completed_at_ms: u64,
}

impl TaskStatusEvent {
    pub fn validate(&self) -> Result<(), String> {
        for (name, val) in [
            ("event_id", &self.event_id),
            ("device_id", &self.device_id),
            ("task_id", &self.task_id),
            ("target", &self.target),
        ] {
            if val.trim() != val.as_str() {
                return Err(format!("{name} must not have leading/trailing whitespace"));
            }
            if val.is_empty() || val.len() > 128 {
                return Err(format!("{name} must be 1..=128 chars"));
            }
        }
        if self.local_seq == 0 {
            return Err("local_seq must be >= 1".to_owned());
        }
        if self.prev_status == self.status {
            return Err(
                "TaskStatusEvent must represent a state transition (prev_status != status)"
                    .to_owned(),
            );
        }
        if let Some(ref s) = self.summary {
            if s.contains('\x1b') {
                return Err("summary must be ANSI-free".to_owned());
            }
            if s.len() > MAX_EXTERNAL_AI_SUMMARY_BYTES {
                return Err(format!(
                    "summary must be <= {MAX_EXTERNAL_AI_SUMMARY_BYTES} bytes"
                ));
            }
        }
        match self.payload_mode {
            TaskEventPayloadMode::MetadataOnly => {
                if self.summary.is_some() || self.encrypted_payload_b64.is_some() {
                    return Err(
                        "metadata_only payload must not carry summary or encrypted_payload_b64"
                            .to_owned(),
                    );
                }
            }
            TaskEventPayloadMode::EncryptedEnvelope => {
                if self
                    .encrypted_payload_b64
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .is_empty()
                {
                    return Err(
                        "encrypted_envelope requires non-empty encrypted_payload_b64".to_owned(),
                    );
                }
                if self.summary.is_some() {
                    return Err("encrypted_envelope must not carry plaintext summary".to_owned());
                }
            }
            TaskEventPayloadMode::CompactSummaryRedacted => {
                if self
                    .summary
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .is_empty()
                {
                    return Err("compact_summary_redacted requires non-empty summary".to_owned());
                }
            }
        }
        Ok(())
    }

    pub fn to_wake_event(&self, run_id: &str) -> WakeEvent {
        let outcome = match self.status {
            TaskExecutionStatus::Blocked => LoopTerminalOutcome::Blocked,
            TaskExecutionStatus::Failed => LoopTerminalOutcome::Exhausted,
            _ => LoopTerminalOutcome::Accepted,
        };
        let decision_gate = if self.status == TaskExecutionStatus::Blocked {
            Some(DecisionGateKind::OptionSelect)
        } else {
            None
        };
        let compact_summary = self
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{}:{} {}->{} ({:?})",
                    self.channel.as_str(),
                    self.target,
                    self.prev_status.as_str(),
                    self.status.as_str(),
                    self.status_confidence
                )
            });
        WakeEvent {
            event_id: self.event_id.clone(),
            run_id: if run_id.trim().is_empty() {
                self.parent_session
                    .clone()
                    .unwrap_or_else(|| self.task_id.clone())
            } else {
                run_id.trim().to_owned()
            },
            task_id: self.task_id.clone(),
            dispatch_id: self
                .dispatch_id
                .clone()
                .unwrap_or_else(|| format!("disp_{}", self.local_seq)),
            pane_id: self.target.clone(),
            device_id: self.device_id.clone(),
            outcome,
            artifact_head_sha: None,
            compact_summary,
            decision_gate,
            created_at_ms: self.completed_at_ms,
        }
    }
}

/// Incremental pull response for `task_events(since_cursor, task_ids?, limit?)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEventsResponse {
    pub latest_cursor: u64,
    pub has_more: bool,
    pub events: Vec<TaskStatusEvent>,
}

/// Outcome returned by `task_wait(task_ids, timeout_ms<=60000)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskWaitOutcome {
    Terminal,
    StillRunning,
}

/// Structured non-error response returned by `task_wait`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWaitResponse {
    pub outcome: TaskWaitOutcome,
    pub cloud_cursor: u64,
    pub timed_out: bool,
    pub events: Vec<TaskStatusEvent>,
}

/// Maximum `TaskStatusEvent` entries accepted in one `/v2/ws` uplift batch.
pub const MAX_UPLIFT_EVENTS_PER_BATCH: usize = 50;

/// Workstation-to-relay `/v2/ws` batch uplift frame for unacked `local_task_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEventsUpliftV2 {
    pub batch_id: String,
    pub events: Vec<TaskStatusEvent>,
}

/// Relay-to-workstation `/v2/ws` acknowledgment frame after durable Hub ingest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEventsAckV2 {
    pub batch_id: String,
    pub acked_event_ids: Vec<String>,
    pub latest_cloud_cursor: u64,
}

/// Maximum workspaces, runtimes, and supervisor sessions per `DeviceInventoryUpliftV2` frame.
pub const MAX_INVENTORY_WORKSPACES: usize = 64;
pub const MAX_INVENTORY_RUNTIMES: usize = 32;
pub const MAX_INVENTORY_SESSIONS: usize = 128;
pub const MAX_INVENTORY_COMMUNICATION_EDGES: usize = 32;

/// Zero-secret workspace metadata reported by a connected workstation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInventoryItem {
    pub display_name: String,
    pub path_hash: String,
    pub mode: String,
    #[serde(rename = "gen")]
    pub generation: u64,
}

/// Local channel/agent runtime probe status reported by a connected workstation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInventoryItem {
    pub runtime_id: String,
    pub kind: String,
    pub installed: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub active_panes: u32,
}

/// Metadata for a directed message relationship between two sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCommunicationEdge {
    pub from_session_id: String,
    pub to_session_id: String,
    pub msg_count: u64,
    pub last_msg_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_len: Option<u64>,
}

/// Live terminal/agent session snapshot mapped to `/supervisor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorSessionSnapshot {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub backend: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub updated_at_unix: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub communicates_with: Vec<SessionCommunicationEdge>,
}

/// Workstation-to-relay `/v2/ws` zero-secret live inventory frame (`kind: "device_inventory_uplift_v2"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInventoryUpliftV2 {
    pub client_version: String,
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_rtt_ms: Option<u32>,
    #[serde(default)]
    pub full_access_enabled: bool,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceInventoryItem>,
    #[serde(default)]
    pub runtimes: Vec<RuntimeInventoryItem>,
    #[serde(default)]
    pub sessions: Vec<SupervisorSessionSnapshot>,
}

impl DeviceInventoryUpliftV2 {
    pub fn validate(&self) -> Result<(), String> {
        if self.client_version.trim().is_empty() || self.client_version.len() > 64 {
            return Err("client_version must be 1..=64 chars".to_owned());
        }
        if self.transport.trim().is_empty() || self.transport.len() > 64 {
            return Err("transport must be 1..=64 chars".to_owned());
        }
        if self.workspaces.len() > MAX_INVENTORY_WORKSPACES {
            return Err(format!("workspaces exceeds max {MAX_INVENTORY_WORKSPACES}"));
        }
        if self.runtimes.len() > MAX_INVENTORY_RUNTIMES {
            return Err(format!("runtimes exceeds max {MAX_INVENTORY_RUNTIMES}"));
        }
        if self.sessions.len() > MAX_INVENTORY_SESSIONS {
            return Err(format!("sessions exceeds max {MAX_INVENTORY_SESSIONS}"));
        }
        for s in &self.sessions {
            if s.pane_id.trim().is_empty() || s.pane_id.len() > 128 {
                return Err("session.pane_id must be 1..=128 chars".to_owned());
            }
            if s.communicates_with.len() > MAX_INVENTORY_COMMUNICATION_EDGES {
                return Err(format!(
                    "communicates_with exceeds max {MAX_INVENTORY_COMMUNICATION_EDGES}"
                ));
            }
            for edge in &s.communicates_with {
                if [&edge.from_session_id, &edge.to_session_id]
                    .into_iter()
                    .any(|id| {
                        id.trim().is_empty() || id.len() > 280 || id.chars().any(char::is_control)
                    })
                    || edge.msg_count == 0
                {
                    return Err("invalid session communication edge".to_owned());
                }
            }
            if let Some(ref sum) = s.summary {
                if sum.contains('\x1b') {
                    return Err("session.summary must be ANSI-free".to_owned());
                }
                if sum.len() > MAX_EXTERNAL_AI_SUMMARY_BYTES {
                    return Err(format!(
                        "session.summary exceeds {MAX_EXTERNAL_AI_SUMMARY_BYTES} bytes"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Maximum `LocalAuditEventV2` entries accepted in one `/v2/ws` `device_audit_uplift_v2` batch.
pub const MAX_AUDIT_UPLIFT_EVENTS_PER_BATCH: usize = 64;

/// Zero-plaintext local direct execution audit record uplifted from a workstation daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAuditEventV2 {
    pub event_id: String,
    pub created_at_unix: u64,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_action: Option<String>,
    pub route: String,
    pub caller: String,
    pub outcome: String,
    pub latency_ms: u64,
    pub path_hash: String,
    pub bytes_meta: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
}

/// Workstation-to-relay `/v2/ws` batch uplift frame for non-cloud direct executions (`kind: "device_audit_uplift_v2"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAuditUpliftV2 {
    pub events: Vec<LocalAuditEventV2>,
}

impl DeviceAuditUpliftV2 {
    pub fn validate(&self) -> Result<(), String> {
        if self.events.len() > MAX_AUDIT_UPLIFT_EVENTS_PER_BATCH {
            return Err(format!(
                "audit uplift events exceed max {MAX_AUDIT_UPLIFT_EVENTS_PER_BATCH}"
            ));
        }
        for ev in &self.events {
            if ev.event_id.trim().is_empty() || ev.event_id.len() > 128 {
                return Err("audit.event_id must be 1..=128 chars".to_owned());
            }
            if ev.tool_name.trim().is_empty() || ev.tool_name.len() > 64 {
                return Err("audit.tool_name must be 1..=64 chars".to_owned());
            }
            if !ev.path_hash.starts_with("sha256:") || ev.path_hash.len() > 80 {
                return Err("audit.path_hash must start with sha256:".to_owned());
            }
            if let Some(ref sub) = ev.sub_action
                && sub.len() > 64
            {
                return Err("audit.sub_action must be <= 64 chars".to_owned());
            }
            if let Some(ref detail) = ev.error_detail
                && detail.len() > MAX_EXTERNAL_AI_SUMMARY_BYTES
            {
                return Err(format!(
                    "audit.error_detail exceeds {MAX_EXTERNAL_AI_SUMMARY_BYTES} bytes"
                ));
            }
        }
        Ok(())
    }
}
