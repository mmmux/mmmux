//! Unified `SessionKernel` lifecycle trait, canonical cross-kernel session IDs,
//! sanitized process environment injection, OSC 7501 status parsing, and the
//! initial dual kernels (`HerdrCoreKernel` and `MmNativeKernel`).

use crate::channel_adapter::{HcCliAdapter, HcTerminalInfo, discover_hc_binary};
use crate::event_ledger::{SessionNodeRecord, SqliteEventLedger, generate_uuid_v7};
use crate::pty_attach_host::{PtyOpenSpec, PtyReadOutcome, PtyTerminalBackend, PtyTerminalHandle};
use crate::secret_redactor::{redact_and_truncate_summary, strip_ansi_sequences};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, broadcast};

/// Coordination env vars injected on top of `env_clear()` for cross-kernel ancestry.
pub const ENV_SESSION_ID: &str = "MMMUX_SESSION_ID";
pub const ENV_PARENT_SESSION_ID: &str = "MMMUX_PARENT_SESSION_ID";
pub const ENV_SOCKET: &str = "MMMUX_SOCKET";

/// Supported session kernel identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelKind {
    #[serde(rename = "hc", alias = "herdr_core", alias = "herdr")]
    HerdrCore,
    Rex,
    Tmux,
    MmNative,
}

impl KernelKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HerdrCore => "hc",
            Self::Rex => "rex",
            Self::Tmux => "tmux",
            Self::MmNative => "mm_native",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hc" | "herdr" | "herdr_core" => Some(Self::HerdrCore),
            "rex" => Some(Self::Rex),
            "tmux" => Some(Self::Tmux),
            "mm_native" | "mm-native" | "native" => Some(Self::MmNative),
            _ => None,
        }
    }
}

impl fmt::Display for KernelKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cross-machine enrollment topology classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentMode {
    DirectEnrolled,
    BridgedViaHc,
}

impl EnrollmentMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectEnrolled => "direct_enrolled",
            Self::BridgedViaHc => "bridged_via_hc",
        }
    }
}

/// Status signal confidence (`native` kernel/OSC 7501 vs `heuristic` screen/debounce).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelStatusConfidence {
    Native,
    Heuristic,
}

impl KernelStatusConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Heuristic => "heuristic",
        }
    }
}

/// Namespaced cross-kernel session ID: `<kernel>:<native_id>`.
///
/// Examples: `hc:t2m2`, `hc:macmini/t143`, `rex:blk_01`, `tmux:%14`, `mm_native:pty_...`.
/// Bare `hc` addresses (`t2m2` or `macmini/t143`) parse automatically as `hc:<addr>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CanonicalSessionId(pub String);

impl CanonicalSessionId {
    pub fn new(kernel: KernelKind, native_id: &str) -> Result<Self, KernelError> {
        let native = native_id.trim();
        if native.is_empty() {
            return Err(KernelError::InvalidId(
                "native session id must not be empty".to_owned(),
            ));
        }
        Ok(Self(format!("{}:{native}", kernel.as_str())))
    }

    /// Parse `<kernel>:<native_id>` or a bare `hc` address (e.g. `t2m2`, `macmini/t143`).
    pub fn parse(raw: &str) -> Result<Self, KernelError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(KernelError::InvalidId(
                "session id must not be empty".to_owned(),
            ));
        }
        if let Some((prefix, rest)) = trimmed.split_once(':') {
            let kernel = KernelKind::parse(prefix).ok_or_else(|| {
                KernelError::InvalidId(format!("unknown kernel prefix '{prefix}' in '{trimmed}'"))
            })?;
            return Self::new(kernel, rest);
        }
        // Bare address compatibility for herdr-core panes (`t2m2`, `macmini/t143`).
        if trimmed.contains('/') {
            let (machine, pane) = trimmed
                .split_once('/')
                .ok_or_else(|| KernelError::InvalidId(trimmed.to_owned()))?;
            if machine.trim().is_empty() || pane.trim().is_empty() {
                return Err(KernelError::InvalidId(format!(
                    "malformed bare hc remote address '{trimmed}'"
                )));
            }
        }
        Self::new(KernelKind::HerdrCore, trimmed)
    }

    pub fn kernel(&self) -> Option<KernelKind> {
        let (prefix, _) = self.0.split_once(':')?;
        KernelKind::parse(prefix)
    }

    pub fn native_id(&self) -> &str {
        self.0
            .split_once(':')
            .map(|(_, rest)| rest)
            .unwrap_or(&self.0)
    }

    pub fn enrollment_mode(&self) -> (EnrollmentMode, Option<String>) {
        if self.kernel() == Some(KernelKind::HerdrCore)
            && let Some((machine, pane)) = self.native_id().split_once('/')
            && !machine.trim().is_empty()
            && !pane.trim().is_empty()
        {
            return (
                EnrollmentMode::BridgedViaHc,
                Some(machine.trim().to_owned()),
            );
        }
        (EnrollmentMode::DirectEnrolled, None)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CanonicalSessionId {
    type Err = KernelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for CanonicalSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 7-bit kernel capability descriptor (zero external crates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KernelCapabilities(pub u32);

impl KernelCapabilities {
    pub const NATIVE_SOCKET_API: Self = Self(1 << 0);
    pub const NATIVE_EVENT_STREAM: Self = Self(1 << 1);
    pub const NATIVE_OSC7501: Self = Self(1 << 2);
    pub const NATIVE_HIERARCHY: Self = Self(1 << 3);
    pub const NATIVE_LAYOUT_TREE: Self = Self(1 << 4);
    pub const NATIVE_PTY_STREAM: Self = Self(1 << 5);
    pub const PERSIST_ACROSS_EXIT: Self = Self(1 << 6);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    pub const fn bits(self) -> u32 {
        self.0
    }
}

impl std::ops::BitOr for KernelCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelHealth {
    pub kernel: KernelKind,
    pub available: bool,
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelSessionSnapshot {
    pub session_id: CanonicalSessionId,
    pub kernel: KernelKind,
    pub native_id: String,
    pub enrollment_mode: EnrollmentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<CanonicalSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub lifecycle_state: String,
    pub exec_status: String,
    pub status_confidence: KernelStatusConfidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_summary: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSessionRequest {
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<CanonicalSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
}

const fn default_cols() -> u16 {
    80
}

const fn default_rows() -> u16 {
    24
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitSessionRequest {
    pub direction: SplitDirection,
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
}

/// Real-time lifecycle/status events emitted by a [`SessionKernel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum KernelEvent {
    SessionUpserted {
        session: KernelSessionSnapshot,
    },
    SessionStatusChanged {
        session_id: CanonicalSessionId,
        prev_status: String,
        status: String,
        status_confidence: KernelStatusConfidence,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compact_summary: Option<String>,
        at_ms: u64,
    },
    SessionEnded {
        session_id: CanonicalSessionId,
        at_ms: u64,
    },
    EdgeUpserted {
        from_node_id: String,
        to_node_id: String,
        edge_kind: String,
        at_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelError {
    InvalidId(String),
    NotFound(String),
    Unavailable(String),
    Unsupported(String),
    Io(String),
    Internal(String),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(m) => write!(f, "invalid session id: {m}"),
            Self::NotFound(m) => write!(f, "session not found: {m}"),
            Self::Unavailable(m) => write!(f, "kernel unavailable: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported kernel operation: {m}"),
            Self::Io(m) => write!(f, "kernel io error: {m}"),
            Self::Internal(m) => write!(f, "kernel internal error: {m}"),
        }
    }
}

impl std::error::Error for KernelError {}

/// Boxed async result helper keeping [`SessionKernel`] object-safe without `async-trait`.
pub type KernelFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stream handle bridging a kernel session onto [`crate::pty_attach_host::PtyAttachHostManager`].
pub trait PtyStreamHandle: PtyTerminalHandle + Send + Sync {}
impl<T: PtyTerminalHandle + Send + Sync> PtyStreamHandle for T {}

/// Full-lifecycle async session kernel abstraction (`hc`, `rex`, `tmux`, `mm_native`).
pub trait SessionKernel: Send + Sync {
    fn kind(&self) -> KernelKind;
    fn capabilities(&self) -> KernelCapabilities;

    fn health_check(&self) -> KernelFuture<'_, Result<KernelHealth, KernelError>>;
    fn list_sessions(&self) -> KernelFuture<'_, Result<Vec<KernelSessionSnapshot>, KernelError>>;

    fn spawn(
        &self,
        req: SpawnSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>>;

    fn split(
        &self,
        parent: &CanonicalSessionId,
        req: SplitSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>>;

    fn kill(
        &self,
        id: &CanonicalSessionId,
        force: bool,
    ) -> KernelFuture<'_, Result<(), KernelError>>;

    fn send_text<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        text: &'a str,
        submit: bool,
    ) -> KernelFuture<'a, Result<(), KernelError>>;

    fn send_input<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        bytes: &'a [u8],
    ) -> KernelFuture<'a, Result<(), KernelError>>;

    fn interrupt(&self, id: &CanonicalSessionId) -> KernelFuture<'_, Result<(), KernelError>>;

    fn resize(
        &self,
        id: &CanonicalSessionId,
        cols: u16,
        rows: u16,
    ) -> KernelFuture<'_, Result<(), KernelError>>;

    fn read_tail(
        &self,
        id: &CanonicalSessionId,
        lines: usize,
    ) -> KernelFuture<'_, Result<String, KernelError>>;

    fn attach_pty(
        &self,
        id: &CanonicalSessionId,
    ) -> KernelFuture<'_, Result<Box<dyn PtyStreamHandle>, KernelError>>;

    fn subscribe_events(
        &self,
    ) -> KernelFuture<'_, Result<broadcast::Receiver<KernelEvent>, KernelError>>;
}

/// Build the sanitized process environment allowlist on top of `env_clear()`.
pub fn build_sanitized_session_env(
    session_id: &CanonicalSessionId,
    parent_session_id: Option<&CanonicalSessionId>,
    socket_path: &Path,
    isolated_tmp_dir: &Path,
    extra_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TERM"] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    env.entry("PATH".to_owned())
        .or_insert_with(|| "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_owned());
    env.entry("TERM".to_owned())
        .or_insert_with(|| "xterm-256color".to_owned());

    let tmp_str = isolated_tmp_dir.to_string_lossy().into_owned();
    env.insert("TMPDIR".to_owned(), tmp_str.clone());
    env.insert("TMP".to_owned(), tmp_str.clone());
    env.insert("TEMP".to_owned(), tmp_str);

    for (k, v) in extra_env {
        if !k.starts_with("MMMUX_") && !k.is_empty() && !k.contains('=') && !k.contains('\0') {
            env.insert(k.clone(), v.clone());
        }
    }

    // Coordination variables always win and match the spawned node identity.
    env.insert(ENV_SESSION_ID.to_owned(), session_id.to_string());
    if let Some(parent) = parent_session_id {
        env.insert(ENV_PARENT_SESSION_ID.to_owned(), parent.to_string());
    } else {
        env.remove(ENV_PARENT_SESSION_ID);
    }
    env.insert(
        ENV_SOCKET.to_owned(),
        socket_path.to_string_lossy().into_owned(),
    );
    env
}

/// Apply `env_clear()` + the sanitized coordination allowlist to a [`Command`].
pub fn apply_sanitized_session_env(
    cmd: &mut Command,
    session_id: &CanonicalSessionId,
    parent_session_id: Option<&CanonicalSessionId>,
    socket_path: &Path,
    isolated_tmp_dir: &Path,
    extra_env: &BTreeMap<String, String>,
) {
    let vars = build_sanitized_session_env(
        session_id,
        parent_session_id,
        socket_path,
        isolated_tmp_dir,
        extra_env,
    );
    cmd.env_clear();
    for (k, v) in vars {
        cmd.env(k, v);
    }
}

/// Parsed semantic status emitted via OSC 7501 (`\x1b]7501;<payload>\x07` or `ST`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Osc7501Event {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Parse all OSC 7501 status frames embedded in raw PTY bytes/text.
///
/// Accepts JSON (`{"state":"blocked","msg":"..."}`), semicolon/comma `key=value`
/// pairs (`state=done;msg=ok`), or bare status words (`working`, `blocked`, `done`, `idle`, `failed`).
pub fn parse_osc7501_events(raw: &str) -> Vec<Osc7501Event> {
    let mut events = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        if &bytes[i..i + 7] == b"\x1b]7501;" {
            let start = i + 7;
            let mut end = start;
            let mut next_i = bytes.len();
            while end < bytes.len() {
                if bytes[end] == 0x07 {
                    next_i = end + 1;
                    break;
                }
                if bytes[end] == 0x1b && end + 1 < bytes.len() && bytes[end + 1] == b'\\' {
                    next_i = end + 2;
                    break;
                }
                end += 1;
            }
            if next_i <= bytes.len() && end < bytes.len() {
                let payload = String::from_utf8_lossy(&bytes[start..end]);
                if let Some(ev) = decode_osc7501_payload(&payload) {
                    events.push(ev);
                }
                i = next_i;
                continue;
            }
            break;
        }
        i += 1;
    }
    events
}

fn normalize_osc_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "working" | "running" | "active" => Some("working"),
        "blocked" | "needs_input" | "waiting_approval" => Some("blocked"),
        "done" | "completed" | "settled" => Some("done"),
        "idle" | "ready" => Some("idle"),
        "failed" | "error" => Some("failed"),
        _ => None,
    }
}

fn decode_osc7501_payload(payload: &str) -> Option<Osc7501Event> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        let status_raw = val
            .get("state")
            .or_else(|| val.get("status"))
            .and_then(Value::as_str)?;
        let status = normalize_osc_status(status_raw)?.to_owned();
        let summary = val
            .get("msg")
            .or_else(|| val.get("summary"))
            .or_else(|| val.get("title"))
            .and_then(Value::as_str)
            .map(|s| redact_and_truncate_summary(s).0)
            .filter(|s| !s.is_empty());
        return Some(Osc7501Event { status, summary });
    }
    if trimmed.contains('=') {
        let mut status: Option<String> = None;
        let mut summary: Option<String> = None;
        for part in trimmed.split([';', ',']) {
            if let Some((k, v)) = part.split_once('=') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "state" | "status" => {
                        status = normalize_osc_status(v).map(str::to_owned);
                    }
                    "msg" | "summary" | "title" => {
                        let red = redact_and_truncate_summary(v.trim()).0;
                        if !red.is_empty() {
                            summary = Some(red);
                        }
                    }
                    _ => {}
                }
            }
        }
        return status.map(|st| Osc7501Event {
            status: st,
            summary,
        });
    }
    normalize_osc_status(trimmed).map(|s| Osc7501Event {
        status: s.to_owned(),
        summary: None,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn snapshot_to_node_record(device_id: &str, snap: &KernelSessionSnapshot) -> SessionNodeRecord {
    SessionNodeRecord {
        session_id: snap.session_id.to_string(),
        device_id: device_id.to_owned(),
        kernel: snap.kernel.as_str().to_owned(),
        native_id: snap.native_id.clone(),
        enrollment_mode: snap.enrollment_mode.as_str().to_owned(),
        workspace_path_hash: None,
        workspace_label: snap
            .cwd
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|s| s.to_str())
            .map(str::to_owned),
        agent_kind: snap.agent_kind.clone(),
        title: snap.title.clone(),
        lifecycle_state: snap.lifecycle_state.clone(),
        exec_status: snap.exec_status.clone(),
        status_confidence: snap.status_confidence.as_str().to_owned(),
        decision_gate_kind: if snap.exec_status == "blocked" {
            Some("option_select".to_owned())
        } else {
            None
        },
        compact_summary: snap.compact_summary.clone(),
        created_at_ms: snap.updated_at_ms,
        updated_at_ms: snap.updated_at_ms,
        ended_at_ms: if snap.lifecycle_state == "ended" || snap.lifecycle_state == "destroyed" {
            Some(snap.updated_at_ms)
        } else {
            None
        },
    }
}

fn record_snapshot_in_ledger(
    ledger: &Option<Arc<Mutex<SqliteEventLedger>>>,
    device_id: &str,
    snap: &KernelSessionSnapshot,
) {
    if let Some(ledger_arc) = ledger
        && let Ok(mut g) = ledger_arc.lock()
    {
        let node = snapshot_to_node_record(device_id, snap);
        let parent = snap
            .parent_session_id
            .as_ref()
            .map(CanonicalSessionId::as_str);
        let _ = g.record_spawned_session(&node, parent, snap.updated_at_ms);
    }
}

fn map_hc_terminal_snapshot(info: &HcTerminalInfo, updated_at_ms: u64) -> KernelSessionSnapshot {
    let session_id = CanonicalSessionId::new(KernelKind::HerdrCore, &info.address)
        .unwrap_or_else(|_| CanonicalSessionId(format!("hc:{}", info.address)));
    let (enrollment_mode, remote_machine) = session_id.enrollment_mode();
    let parent_session_id = info
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|p| CanonicalSessionId::parse(p).ok());
    let exec_status = match info.status.as_deref().map(str::trim) {
        Some("working") | Some("running") => "working",
        Some("blocked") | Some("needs_input") | Some("waiting_approval") => "blocked",
        Some("failed") | Some("error") => "failed",
        Some("done") => "done",
        Some("idle") => "idle",
        _ => "idle",
    }
    .to_owned();
    let lifecycle_state = match exec_status.as_str() {
        "blocked" => "blocked",
        "failed" => "ended",
        _ => "active",
    }
    .to_owned();
    let raw_summary = info
        .status_msg
        .as_deref()
        .or(info.status_title.as_deref())
        .or(info.where_label.as_deref());
    let compact_summary = raw_summary
        .map(|s| redact_and_truncate_summary(s).0)
        .filter(|s| !s.is_empty());

    KernelSessionSnapshot {
        session_id,
        kernel: KernelKind::HerdrCore,
        native_id: info.address.clone(),
        enrollment_mode,
        remote_machine,
        parent_session_id,
        agent_kind: info.agent.clone(),
        title: info.name.clone().or_else(|| info.status_title.clone()),
        cwd: info.cwd.clone(),
        lifecycle_state,
        exec_status,
        status_confidence: if info.status.is_some() {
            KernelStatusConfidence::Native
        } else {
            KernelStatusConfidence::Heuristic
        },
        compact_summary,
        updated_at_ms,
    }
}

/// Resolve the default `herdr-core` socket path inside a given home directory.
pub fn discover_herdr_core_socket_from_home(home: &Path) -> Option<PathBuf> {
    let candidate = home
        .join(".local")
        .join("state")
        .join("herdr-core")
        .join("default")
        .join("default.sock");
    candidate.exists().then_some(candidate)
}

/// Auto-discover `herdr-core` socket from `HC_SOCKET` or `~/.local/state/herdr-core/default/default.sock`.
pub fn discover_herdr_core_socket() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("HC_SOCKET").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        discover_herdr_core_socket_from_home(Path::new(&home))
    }
}

/// Herdr Core (`hc`) kernel adapter: prefers direct Unix socket RPC (verified
/// OpenRPC singular `terminal.*` schema with legacy `terminals.*` fallback) and
/// smoothly falls back to the `hc` CLI binary when the socket is unreachable.
pub struct HerdrCoreKernel {
    device_id: String,
    socket_path: Option<PathBuf>,
    cli_binary: Option<String>,
    ledger: Option<Arc<Mutex<SqliteEventLedger>>>,
    events_tx: broadcast::Sender<KernelEvent>,
}

impl HerdrCoreKernel {
    pub fn new(
        device_id: impl Into<String>,
        socket_path: Option<PathBuf>,
        cli_binary: Option<String>,
        ledger: Option<Arc<Mutex<SqliteEventLedger>>>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let resolved_socket = socket_path.or_else(discover_herdr_core_socket);
        let resolved_cli = cli_binary.or_else(discover_hc_binary);
        Self {
            device_id: device_id.into(),
            socket_path: resolved_socket,
            cli_binary: resolved_cli,
            ledger,
            events_tx,
        }
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    async fn socket_rpc_try_methods(
        &self,
        primary: (&str, Value),
        legacy: Option<(&str, Value)>,
    ) -> Result<Value, KernelError> {
        match self.socket_rpc(primary.0, primary.1).await {
            Ok(v) => Ok(v),
            Err(primary_err) => {
                if let Some((legacy_method, legacy_params)) = legacy {
                    self.socket_rpc(legacy_method, legacy_params)
                        .await
                        .or(Err(primary_err))
                } else {
                    Err(primary_err)
                }
            }
        }
    }

    #[cfg(unix)]
    async fn socket_rpc(&self, method: &str, params: Value) -> Result<Value, KernelError> {
        let sock = self
            .socket_path
            .as_ref()
            .ok_or_else(|| KernelError::Unavailable("no hc socket configured".to_owned()))?;
        if !sock.exists() {
            return Err(KernelError::Unavailable(format!(
                "hc socket not found: {}",
                sock.display()
            )));
        }
        let call = tokio::time::timeout(Duration::from_secs(2), async {
            let stream = tokio::net::UnixStream::connect(sock)
                .await
                .map_err(|e| KernelError::Unavailable(format!("connect hc socket: {e}")))?;
            let (read_half, mut write_half) = tokio::io::split(stream);
            let req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            });
            let mut line = serde_json::to_vec(&req)
                .map_err(|e| KernelError::Internal(format!("encode hc rpc: {e}")))?;
            line.push(b'\n');
            write_half
                .write_all(&line)
                .await
                .map_err(|e| KernelError::Io(format!("write hc socket: {e}")))?;
            write_half
                .flush()
                .await
                .map_err(|e| KernelError::Io(format!("flush hc socket: {e}")))?;

            let mut reader = BufReader::new(read_half);
            let mut resp_line = String::new();
            let n = reader
                .read_line(&mut resp_line)
                .await
                .map_err(|e| KernelError::Io(format!("read hc socket: {e}")))?;
            if n == 0 {
                return Err(KernelError::Unavailable("hc socket closed".to_owned()));
            }
            let val: Value = serde_json::from_str(resp_line.trim())
                .map_err(|e| KernelError::Internal(format!("parse hc response: {e}")))?;
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("hc socket error");
                return Err(KernelError::Internal(msg.to_owned()));
            }
            Ok(val.get("result").cloned().unwrap_or(Value::Null))
        })
        .await;
        match call {
            Ok(res) => res,
            Err(_) => Err(KernelError::Unavailable(
                "hc socket RPC timed out".to_owned(),
            )),
        }
    }

    #[cfg(not(unix))]
    async fn socket_rpc(&self, _method: &str, _params: Value) -> Result<Value, KernelError> {
        Err(KernelError::Unavailable(
            "hc unix socket unsupported on this platform".to_owned(),
        ))
    }

    fn cli_adapter(&self) -> Result<HcCliAdapter, KernelError> {
        let bin = self
            .cli_binary
            .as_ref()
            .ok_or_else(|| KernelError::Unavailable("hc CLI binary not found".to_owned()))?;
        Ok(HcCliAdapter {
            binary: bin.clone(),
        })
    }

    fn parse_hc_list_value(&self, val: &Value) -> Vec<KernelSessionSnapshot> {
        let ts = now_ms();
        let terminals_val = val
            .get("terminals")
            .and_then(Value::as_array)
            .or_else(|| val.as_array());
        let Some(arr) = terminals_val else {
            return Vec::new();
        };
        arr.iter()
            .filter_map(|item| serde_json::from_value::<HcTerminalInfo>(item.clone()).ok())
            .map(|info| map_hc_terminal_snapshot(&info, ts))
            .collect()
    }
}

impl SessionKernel for HerdrCoreKernel {
    fn kind(&self) -> KernelKind {
        KernelKind::HerdrCore
    }

    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::NATIVE_SOCKET_API
            | KernelCapabilities::NATIVE_EVENT_STREAM
            | KernelCapabilities::NATIVE_OSC7501
            | KernelCapabilities::NATIVE_HIERARCHY
            | KernelCapabilities::NATIVE_LAYOUT_TREE
            | KernelCapabilities::NATIVE_PTY_STREAM
            | KernelCapabilities::PERSIST_ACROSS_EXIT
    }

    fn health_check(&self) -> KernelFuture<'_, Result<KernelHealth, KernelError>> {
        Box::pin(async move {
            if let Ok(val) = self
                .socket_rpc_try_methods(("machine.list", json!({})), Some(("health", json!({}))))
                .await
            {
                return Ok(KernelHealth {
                    kernel: KernelKind::HerdrCore,
                    available: true,
                    transport: "unix_socket".to_owned(),
                    version: val
                        .get("version")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    detail: None,
                });
            }
            if let Ok(cli) = self.cli_adapter()
                && tokio::task::spawn_blocking(move || cli.ls_json())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
            {
                return Ok(KernelHealth {
                    kernel: KernelKind::HerdrCore,
                    available: true,
                    transport: "cli_fallback".to_owned(),
                    version: None,
                    detail: Some("hc socket unavailable; using CLI fallback".to_owned()),
                });
            }
            Ok(KernelHealth {
                kernel: KernelKind::HerdrCore,
                available: false,
                transport: "none".to_owned(),
                version: None,
                detail: Some("neither hc socket nor hc CLI reachable".to_owned()),
            })
        })
    }

    fn list_sessions(&self) -> KernelFuture<'_, Result<Vec<KernelSessionSnapshot>, KernelError>> {
        Box::pin(async move {
            let list = match self
                .socket_rpc_try_methods(
                    ("terminal.list", json!({})),
                    Some(("terminals.list", json!({}))),
                )
                .await
            {
                Ok(val) => self.parse_hc_list_value(&val),
                Err(_) => {
                    let cli = self.cli_adapter()?;
                    let snap = tokio::task::spawn_blocking(move || cli.ls_json())
                        .await
                        .map_err(|e| KernelError::Internal(e.to_string()))?
                        .map_err(KernelError::Unavailable)?;
                    let ts = now_ms();
                    snap.terminals
                        .iter()
                        .map(|t| map_hc_terminal_snapshot(t, ts))
                        .collect()
                }
            };
            for snap in &list {
                record_snapshot_in_ledger(&self.ledger, &self.device_id, snap);
                let _ = self.events_tx.send(KernelEvent::SessionUpserted {
                    session: snap.clone(),
                });
            }
            Ok(list)
        })
    }

    fn spawn(
        &self,
        req: SpawnSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>> {
        Box::pin(async move {
            let cwd_str = req.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
            let parent_native = req
                .parent_session_id
                .as_ref()
                .map(|p| p.native_id().to_owned());
            let primary_params = json!({
                "argv": req.command,
                "cwd": cwd_str,
                "parent": parent_native,
                "name": req.title,
                "wait": false,
            });
            let legacy_params = json!({
                "command": req.command,
                "cwd": cwd_str,
                "parent": parent_native,
                "name": req.title,
                "agent": req.agent_kind,
                "cols": req.cols,
                "rows": req.rows,
            });
            let info: HcTerminalInfo = match self
                .socket_rpc_try_methods(
                    ("terminal.run", primary_params),
                    Some(("terminals.spawn", legacy_params)),
                )
                .await
            {
                Ok(res) => {
                    let term_val = res.get("terminal").unwrap_or(&res);
                    serde_json::from_value(term_val.clone()).map_err(|e| {
                        KernelError::Internal(format!("parse spawned hc terminal: {e}"))
                    })?
                }
                Err(_) => {
                    let cli = self.cli_adapter()?;
                    let command = req.command.clone();
                    let name = req.title.clone();
                    let cwd = req.cwd.clone();
                    let parent = parent_native.clone();
                    tokio::task::spawn_blocking(move || {
                        cli.run_bg_json(
                            &command,
                            name.as_deref(),
                            cwd.as_deref(),
                            parent.as_deref(),
                        )
                    })
                    .await
                    .map_err(|e| KernelError::Internal(e.to_string()))?
                    .map_err(KernelError::Io)?
                }
            };
            let mut snap = map_hc_terminal_snapshot(&info, now_ms());
            if snap.parent_session_id.is_none() {
                snap.parent_session_id = req.parent_session_id.clone();
            }
            record_snapshot_in_ledger(&self.ledger, &self.device_id, &snap);
            if let Some(ref parent) = snap.parent_session_id {
                let _ = self.events_tx.send(KernelEvent::EdgeUpserted {
                    from_node_id: parent.to_string(),
                    to_node_id: snap.session_id.to_string(),
                    edge_kind: "spawned_by".to_owned(),
                    at_ms: snap.updated_at_ms,
                });
            }
            let _ = self.events_tx.send(KernelEvent::SessionUpserted {
                session: snap.clone(),
            });
            Ok(snap)
        })
    }

    fn split(
        &self,
        parent: &CanonicalSessionId,
        req: SplitSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>> {
        let parent_clone = parent.clone();
        Box::pin(async move {
            let cwd_str = req.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
            let primary_params = json!({
                "argv": req.command,
                "cwd": cwd_str,
                "parent": parent_clone.native_id(),
                "name": req.title,
                "wait": false,
            });
            let legacy_params = json!({
                "parent": parent_clone.native_id(),
                "direction": req.direction,
                "command": req.command,
                "cwd": cwd_str,
                "name": req.title,
                "agent": req.agent_kind,
                "cols": req.cols,
                "rows": req.rows,
            });
            let info: HcTerminalInfo = match self
                .socket_rpc_try_methods(
                    ("terminal.run", primary_params),
                    Some(("terminals.split", legacy_params)),
                )
                .await
            {
                Ok(res) => {
                    let term_val = res.get("terminal").unwrap_or(&res);
                    serde_json::from_value(term_val.clone()).map_err(|e| {
                        KernelError::Internal(format!("parse split hc terminal: {e}"))
                    })?
                }
                Err(_) => {
                    let cli = self.cli_adapter()?;
                    let command = req.command.clone();
                    let name = req.title.clone();
                    let cwd = req.cwd.clone();
                    let p_native = parent_clone.native_id().to_owned();
                    tokio::task::spawn_blocking(move || {
                        cli.run_bg_json(&command, name.as_deref(), cwd.as_deref(), Some(&p_native))
                    })
                    .await
                    .map_err(|e| KernelError::Internal(e.to_string()))?
                    .map_err(KernelError::Io)?
                }
            };
            let mut snap = map_hc_terminal_snapshot(&info, now_ms());
            snap.parent_session_id = Some(parent_clone.clone());
            record_snapshot_in_ledger(&self.ledger, &self.device_id, &snap);
            let _ = self.events_tx.send(KernelEvent::EdgeUpserted {
                from_node_id: parent_clone.to_string(),
                to_node_id: snap.session_id.to_string(),
                edge_kind: "spawned_by".to_owned(),
                at_ms: snap.updated_at_ms,
            });
            let _ = self.events_tx.send(KernelEvent::SessionUpserted {
                session: snap.clone(),
            });
            Ok(snap)
        })
    }

    fn kill(
        &self,
        id: &CanonicalSessionId,
        force: bool,
    ) -> KernelFuture<'_, Result<(), KernelError>> {
        let target = id.native_id().to_owned();
        let id_clone = id.clone();
        Box::pin(async move {
            let sock_res = self
                .socket_rpc_try_methods(
                    ("terminal.kill", json!({ "terminal": target })),
                    Some((
                        "terminals.kill",
                        json!({ "terminal": target, "force": force }),
                    )),
                )
                .await;
            if sock_res.is_err() {
                let cli = self.cli_adapter()?;
                let t = target.clone();
                tokio::task::spawn_blocking(move || cli.kill(&t))
                    .await
                    .map_err(|e| KernelError::Internal(e.to_string()))?
                    .map_err(KernelError::Io)?;
            }
            let _ = self.events_tx.send(KernelEvent::SessionEnded {
                session_id: id_clone,
                at_ms: now_ms(),
            });
            Ok(())
        })
    }

    fn send_text<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        text: &'a str,
        submit: bool,
    ) -> KernelFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if self
                .socket_rpc_try_methods(
                    (
                        "terminal.send",
                        json!({ "terminal": id.native_id(), "text": text }),
                    ),
                    Some((
                        "terminals.send",
                        json!({ "terminal": id.native_id(), "text": text, "submit": submit }),
                    )),
                )
                .await
                .is_ok()
            {
                return Ok(());
            }
            let cli = self.cli_adapter()?;
            let target = id.native_id().to_owned();
            let body = text.to_owned();
            tokio::task::spawn_blocking(move || {
                use crate::channel_adapter::ChannelAdapter as _;
                cli.dispatch(&target, &body)
            })
            .await
            .map_err(|e| KernelError::Internal(e.to_string()))?
            .map_err(KernelError::Io)
        })
    }

    fn send_input<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        bytes: &'a [u8],
    ) -> KernelFuture<'a, Result<(), KernelError>> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let encoded = STANDARD.encode(bytes);
        let keys_text = String::from_utf8_lossy(bytes).into_owned();
        Box::pin(async move {
            self.socket_rpc_try_methods(
                (
                    "terminal.keys",
                    json!({ "terminal": id.native_id(), "keys": keys_text }),
                ),
                Some((
                    "terminals.input",
                    json!({ "terminal": id.native_id(), "data_b64": encoded }),
                )),
            )
            .await
            .map(|_| ())
        })
    }

    fn interrupt(&self, id: &CanonicalSessionId) -> KernelFuture<'_, Result<(), KernelError>> {
        let target = id.native_id().to_owned();
        Box::pin(async move {
            if self
                .socket_rpc_try_methods(
                    ("terminal.interrupt", json!({ "terminal": target })),
                    Some(("terminals.interrupt", json!({ "terminal": target }))),
                )
                .await
                .is_ok()
            {
                return Ok(());
            }
            let cli = self.cli_adapter()?;
            tokio::task::spawn_blocking(move || cli.interrupt(&target))
                .await
                .map_err(|e| KernelError::Internal(e.to_string()))?
                .map_err(KernelError::Io)
        })
    }

    fn resize(
        &self,
        id: &CanonicalSessionId,
        cols: u16,
        rows: u16,
    ) -> KernelFuture<'_, Result<(), KernelError>> {
        let target = id.native_id().to_owned();
        Box::pin(async move {
            self.socket_rpc(
                "terminals.resize",
                json!({ "terminal": target, "cols": cols, "rows": rows }),
            )
            .await
            .map(|_| ())
        })
    }

    fn read_tail(
        &self,
        id: &CanonicalSessionId,
        lines: usize,
    ) -> KernelFuture<'_, Result<String, KernelError>> {
        let target = id.native_id().to_owned();
        Box::pin(async move {
            if let Ok(val) = self
                .socket_rpc_try_methods(
                    (
                        "terminal.read",
                        json!({ "terminal": target, "lines": lines.clamp(1, 500) }),
                    ),
                    Some((
                        "terminals.read",
                        json!({ "terminal": target, "lines": lines.clamp(1, 500) }),
                    )),
                )
                .await
                && let Some(text) = val
                    .get("text")
                    .or_else(|| val.get("output"))
                    .and_then(Value::as_str)
            {
                return Ok(strip_ansi_sequences(text));
            }
            let cli = self.cli_adapter()?;
            tokio::task::spawn_blocking(move || {
                use crate::channel_adapter::ChannelAdapter as _;
                cli.read_tail(&target, lines)
            })
            .await
            .map_err(|e| KernelError::Internal(e.to_string()))?
            .map(|s| strip_ansi_sequences(&s))
            .map_err(KernelError::Io)
        })
    }

    fn attach_pty(
        &self,
        _id: &CanonicalSessionId,
    ) -> KernelFuture<'_, Result<Box<dyn PtyStreamHandle>, KernelError>> {
        Box::pin(async move {
            Err(KernelError::Unsupported(
                "herdr-core raw PTY attach requires socket stream bridge".to_owned(),
            ))
        })
    }

    fn subscribe_events(
        &self,
    ) -> KernelFuture<'_, Result<broadcast::Receiver<KernelEvent>, KernelError>> {
        let rx = self.events_tx.subscribe();
        Box::pin(async move { Ok(rx) })
    }
}

const MM_NATIVE_MAX_RING_BYTES: usize = 256 * 1024;

struct MmNativeSession {
    native_id: String,
    session_id: CanonicalSessionId,
    generation: AtomicU64,
    alive: AtomicBool,
    output_eof: AtomicBool,
    child_pgid: AtomicI32,
    parent_session_id: Option<CanonicalSessionId>,
    agent_kind: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
    exec_status: Mutex<String>,
    lifecycle_state: Mutex<String>,
    status_confidence: Mutex<KernelStatusConfidence>,
    compact_summary: Mutex<Option<String>>,
    updated_at_ms: AtomicU64,
    cols: Mutex<u16>,
    rows: Mutex<u16>,
    /// Ring buffer retaining ANSI-stripped history for `read_tail`.
    tail_buf: Mutex<VecDeque<u8>>,
    /// Live byte stream consumed by `PtyAttachHostManager` handles.
    stream_buf: Mutex<VecDeque<u8>>,
    output_notify: Arc<Notify>,
    isolated_tmp_dir: Option<PathBuf>,
    #[cfg(unix)]
    pty_master: Mutex<Option<std::os::fd::OwnedFd>>,
}

impl MmNativeSession {
    fn push_output(
        &self,
        bytes: &[u8],
        device_id: &str,
        ledger: &Option<Arc<Mutex<SqliteEventLedger>>>,
        events_tx: &broadcast::Sender<KernelEvent>,
    ) {
        if bytes.is_empty() {
            return;
        }
        let raw_text = String::from_utf8_lossy(bytes);
        let osc_events = parse_osc7501_events(&raw_text);
        let stripped = strip_ansi_sequences(&raw_text);

        {
            let mut stream = self.stream_buf.lock().unwrap_or_else(|e| e.into_inner());
            push_bounded(&mut stream, bytes, MM_NATIVE_MAX_RING_BYTES);
        }
        if !stripped.is_empty() {
            let mut tail = self.tail_buf.lock().unwrap_or_else(|e| e.into_inner());
            push_bounded(&mut tail, stripped.as_bytes(), MM_NATIVE_MAX_RING_BYTES);
        }

        let ts = now_ms();
        self.updated_at_ms.store(ts, Ordering::Release);

        for ev in osc_events {
            let prev = {
                let mut g = self.exec_status.lock().unwrap_or_else(|e| e.into_inner());
                let prev = g.clone();
                *g = ev.status.clone();
                prev
            };
            {
                let mut lc = self
                    .lifecycle_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *lc = match ev.status.as_str() {
                    "blocked" => "blocked".to_owned(),
                    "failed" => "ended".to_owned(),
                    _ => "active".to_owned(),
                };
            }
            if let Ok(mut c) = self.status_confidence.lock() {
                *c = KernelStatusConfidence::Native;
            }
            if ev.summary.is_some()
                && let Ok(mut s) = self.compact_summary.lock()
            {
                *s = ev.summary.clone();
            }
            let snap = self.snapshot();
            record_snapshot_in_ledger(ledger, device_id, &snap);
            if prev != ev.status {
                let _ = events_tx.send(KernelEvent::SessionStatusChanged {
                    session_id: self.session_id.clone(),
                    prev_status: prev,
                    status: ev.status,
                    status_confidence: KernelStatusConfidence::Native,
                    compact_summary: ev.summary,
                    at_ms: ts,
                });
            }
        }
        self.output_notify.notify_waiters();
    }

    fn mark_eof(&self, events_tx: &broadcast::Sender<KernelEvent>) {
        self.output_eof.store(true, Ordering::Release);
        self.alive.store(false, Ordering::Release);
        let ts = now_ms();
        self.updated_at_ms.store(ts, Ordering::Release);
        if let Ok(mut lc) = self.lifecycle_state.lock() {
            *lc = "ended".to_owned();
        }
        self.output_notify.notify_waiters();
        let _ = events_tx.send(KernelEvent::SessionEnded {
            session_id: self.session_id.clone(),
            at_ms: ts,
        });
    }

    fn snapshot(&self) -> KernelSessionSnapshot {
        KernelSessionSnapshot {
            session_id: self.session_id.clone(),
            kernel: KernelKind::MmNative,
            native_id: self.native_id.clone(),
            enrollment_mode: EnrollmentMode::DirectEnrolled,
            remote_machine: None,
            parent_session_id: self.parent_session_id.clone(),
            agent_kind: self.agent_kind.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            lifecycle_state: self
                .lifecycle_state
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "active".to_owned()),
            exec_status: self
                .exec_status
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "idle".to_owned()),
            status_confidence: self
                .status_confidence
                .lock()
                .map(|g| *g)
                .unwrap_or(KernelStatusConfidence::Heuristic),
            compact_summary: self.compact_summary.lock().ok().and_then(|g| g.clone()),
            updated_at_ms: self.updated_at_ms.load(Ordering::Acquire),
        }
    }

    fn write_raw(&self, bytes: &[u8]) -> Result<(), KernelError> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(KernelError::NotFound(format!(
                "session '{}' is not alive",
                self.session_id
            )));
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd as _;
            let guard = self.pty_master.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref fd) = *guard else {
                return Err(KernelError::Unavailable("pty master closed".to_owned()));
            };
            let mut off = 0usize;
            while off < bytes.len() {
                let rc = unsafe {
                    libc::write(
                        fd.as_raw_fd(),
                        bytes[off..].as_ptr().cast::<libc::c_void>(),
                        bytes.len() - off,
                    )
                };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(KernelError::Io(format!("pty write: {err}")));
                }
                off += rc as usize;
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = bytes;
            Err(KernelError::Unsupported(
                "mm_native PTY requires Unix".to_owned(),
            ))
        }
    }

    fn resize_pty(&self, cols: u16, rows: u16) -> Result<(), KernelError> {
        if let Ok(mut c) = self.cols.lock() {
            *c = cols.max(1);
        }
        if let Ok(mut r) = self.rows.lock() {
            *r = rows.max(1);
        }
        #[cfg(unix)]
        if let Ok(guard) = self.pty_master.lock()
            && let Some(ref fd) = *guard
        {
            use std::os::fd::AsRawFd as _;
            let ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let _ = unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        }
        Ok(())
    }

    fn read_tail_lines(&self, lines: usize) -> String {
        let raw = {
            let guard = self.tail_buf.lock().unwrap_or_else(|e| e.into_inner());
            let bytes: Vec<u8> = guard.iter().copied().collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let cap = lines.clamp(1, 500);
        let all: Vec<&str> = raw.lines().collect();
        if all.len() <= cap {
            raw
        } else {
            all[all.len() - cap..].join("\n")
        }
    }

    fn cleanup_tmp_dir(&self) {
        if let Some(ref dir) = self.isolated_tmp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for MmNativeSession {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let pgid = self.child_pgid.load(Ordering::Acquire);
            if pgid > 0 && self.alive.load(Ordering::Acquire) {
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                }
            }
        }
        self.cleanup_tmp_dir();
    }
}

fn push_bounded(buf: &mut VecDeque<u8>, bytes: &[u8], cap: usize) {
    if bytes.len() >= cap {
        buf.clear();
        buf.extend(&bytes[bytes.len() - cap..]);
    } else {
        let overflow = (buf.len() + bytes.len()).saturating_sub(cap);
        if overflow > 0 {
            buf.drain(..overflow);
        }
        buf.extend(bytes);
    }
}

struct MmNativePtyHandle {
    session: Arc<MmNativeSession>,
}

impl PtyTerminalHandle for MmNativePtyHandle {
    fn terminal_generation(&self) -> u64 {
        self.session.generation.load(Ordering::Acquire)
    }

    fn read_output(
        &self,
        max_bytes: usize,
    ) -> Pin<Box<dyn Future<Output = Result<PtyReadOutcome, String>> + Send + '_>> {
        Box::pin(async move {
            loop {
                let notified = self.session.output_notify.notified();
                {
                    let mut buf = self
                        .session
                        .stream_buf
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if !buf.is_empty() {
                        let take = buf.len().min(max_bytes.max(1));
                        let chunk: Vec<u8> = buf.drain(..take).collect();
                        return Ok(PtyReadOutcome::Data(chunk));
                    }
                    if self.session.output_eof.load(Ordering::Acquire) {
                        return Ok(PtyReadOutcome::Eof);
                    }
                }
                notified.await;
            }
        })
    }

    fn write_input(&self, data: &[u8]) -> Result<(), String> {
        self.session.write_raw(data).map_err(|e| e.to_string())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.session
            .resize_pty(cols, rows)
            .map_err(|e| e.to_string())
    }

    fn close_input_eof(&self) -> Result<(), String> {
        Ok(())
    }

    fn detach(&self) {
        // Non-destructive detach: leave session alive inside mmmuxd.
    }
}

/// Built-in `mm-native` daemon PTY kernel with `env_clear()`, isolated `0700`
/// temp dirs, `process_group(0)` isolation, OSC 7501 status parsing, and
/// `PtyTerminalBackend` compatibility for [`crate::pty_attach_host::PtyAttachHostManager`].
pub struct MmNativeKernel {
    device_id: String,
    socket_path: Mutex<PathBuf>,
    tmp_root: Mutex<PathBuf>,
    sessions: Mutex<BTreeMap<String, Arc<MmNativeSession>>>,
    ledger: Mutex<Option<Arc<Mutex<SqliteEventLedger>>>>,
    events_tx: broadcast::Sender<KernelEvent>,
}

impl MmNativeKernel {
    pub fn new(
        device_id: impl Into<String>,
        socket_path: PathBuf,
        tmp_root: PathBuf,
        ledger: Option<Arc<Mutex<SqliteEventLedger>>>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            device_id: device_id.into(),
            socket_path: Mutex::new(socket_path),
            tmp_root: Mutex::new(tmp_root),
            sessions: Mutex::new(BTreeMap::new()),
            ledger: Mutex::new(ledger),
            events_tx,
        }
    }

    pub fn set_socket_path(&self, path: PathBuf) {
        if let Ok(mut g) = self.socket_path.lock() {
            *g = path;
        }
    }

    pub fn set_tmp_root(&self, root: PathBuf) {
        if let Ok(mut g) = self.tmp_root.lock() {
            *g = root;
        }
    }

    pub fn set_ledger(&self, ledger: Option<Arc<Mutex<SqliteEventLedger>>>) {
        if let Ok(mut g) = self.ledger.lock() {
            *g = ledger;
        }
    }

    fn current_socket_path(&self) -> PathBuf {
        self.socket_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn current_tmp_root(&self) -> PathBuf {
        self.tmp_root
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn current_ledger(&self) -> Option<Arc<Mutex<SqliteEventLedger>>> {
        self.ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn has_session(&self, id: &CanonicalSessionId) -> bool {
        self.lookup_session(id).is_ok()
    }

    pub fn get_snapshot(&self, id: &CanonicalSessionId) -> Option<KernelSessionSnapshot> {
        self.lookup_session(id).ok().map(|s| s.snapshot())
    }

    pub fn send_text_sync(
        &self,
        id: &CanonicalSessionId,
        text: &str,
        submit: bool,
    ) -> Result<(), KernelError> {
        let s = self.lookup_session(id)?;
        let mut payload = text.as_bytes().to_vec();
        if submit {
            payload.push(b'\r');
        }
        s.write_raw(&payload)
    }

    pub fn interrupt_sync(&self, id: &CanonicalSessionId) -> Result<(), KernelError> {
        self.lookup_session(id)?.write_raw(&[0x03])
    }

    pub fn kill_sync(&self, id: &CanonicalSessionId, force: bool) -> Result<(), KernelError> {
        let session = self.lookup_session(id)?;
        #[cfg(unix)]
        {
            let pgid = session.child_pgid.load(Ordering::Acquire);
            if pgid > 0 {
                let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
                unsafe {
                    libc::kill(-pgid, sig);
                }
            }
        }
        let _ = force;
        session.mark_eof(&self.events_tx);
        session.cleanup_tmp_dir();
        let snap = session.snapshot();
        record_snapshot_in_ledger(&self.current_ledger(), &self.device_id, &snap);
        Ok(())
    }

    /// Return the isolated `0700` temp directory created for a live session.
    pub fn session_tmp_dir(&self, id: &CanonicalSessionId) -> Option<PathBuf> {
        self.lookup_session(id)
            .ok()
            .and_then(|s| s.isolated_tmp_dir.clone())
    }

    fn lookup_session(&self, id: &CanonicalSessionId) -> Result<Arc<MmNativeSession>, KernelError> {
        let key = id.native_id();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
            .ok_or_else(|| KernelError::NotFound(format!("mm_native session '{key}' not found")))
    }

    fn create_isolated_tmp_dir(&self, native_id: &str) -> Result<PathBuf, KernelError> {
        let dir = self.current_tmp_root().join(native_id);
        std::fs::create_dir_all(&dir)
            .map_err(|e| KernelError::Io(format!("create session tmp dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| KernelError::Io(format!("chmod 0700 tmp dir: {e}")))?;
        }
        Ok(dir)
    }

    #[cfg(unix)]
    fn spawn_inner(&self, req: SpawnSessionRequest) -> Result<KernelSessionSnapshot, KernelError> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        if req.command.is_empty() {
            return Err(KernelError::InvalidId(
                "spawn command must not be empty".to_owned(),
            ));
        }

        let ts = now_ms();
        let native_id = format!("pty_{}", generate_uuid_v7(ts).replace('-', ""));
        let session_id = CanonicalSessionId::new(KernelKind::MmNative, &native_id)?;
        let isolated_tmp_dir = self.create_isolated_tmp_dir(&native_id)?;

        let mut master_raw: libc::c_int = -1;
        let mut slave_raw: libc::c_int = -1;
        if unsafe {
            libc::openpty(
                &mut master_raw,
                &mut slave_raw,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } != 0
        {
            let _ = std::fs::remove_dir_all(&isolated_tmp_dir);
            return Err(KernelError::Io(format!(
                "openpty: {}",
                std::io::Error::last_os_error()
            )));
        }
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        let ws = libc::winsize {
            ws_row: req.rows.max(1),
            ws_col: req.cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = unsafe { libc::ioctl(master_fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };

        let stdin_raw = unsafe { libc::dup(slave_fd.as_raw_fd()) };
        let stdout_raw = unsafe { libc::dup(slave_fd.as_raw_fd()) };
        let stderr_raw = unsafe { libc::dup(slave_fd.as_raw_fd()) };
        if stdin_raw < 0 || stdout_raw < 0 || stderr_raw < 0 {
            if stdin_raw >= 0 {
                unsafe { libc::close(stdin_raw) };
            }
            if stdout_raw >= 0 {
                unsafe { libc::close(stdout_raw) };
            }
            if stderr_raw >= 0 {
                unsafe { libc::close(stderr_raw) };
            }
            let _ = std::fs::remove_dir_all(&isolated_tmp_dir);
            return Err(KernelError::Io("dup pty slave fds failed".to_owned()));
        }
        let stdin_fd = unsafe { OwnedFd::from_raw_fd(stdin_raw) };
        let stdout_fd = unsafe { OwnedFd::from_raw_fd(stdout_raw) };
        let stderr_fd = unsafe { OwnedFd::from_raw_fd(stderr_raw) };
        let slave_for_ctty = slave_fd.as_raw_fd();

        let mut cmd = Command::new(&req.command[0]);
        if req.command.len() > 1 {
            cmd.args(&req.command[1..]);
        }
        if let Some(ref cwd) = req.cwd {
            cmd.current_dir(cwd);
        }
        let sock_path = self.current_socket_path();
        apply_sanitized_session_env(
            &mut cmd,
            &session_id,
            req.parent_session_id.as_ref(),
            &sock_path,
            &isolated_tmp_dir,
            &req.extra_env,
        );
        cmd.stdin(std::process::Stdio::from(stdin_fd));
        cmd.stdout(std::process::Stdio::from(stdout_fd));
        cmd.stderr(std::process::Stdio::from(stderr_fd));
        cmd.process_group(0);

        let master_for_close = master_fd.as_raw_fd();
        unsafe {
            cmd.pre_exec(move || {
                // Establish a fresh session / controlling terminal (child is already pgid leader).
                let _ = libc::setsid();
                #[cfg(target_env = "musl")]
                let _ = libc::ioctl(slave_for_ctty, libc::TIOCSCTTY as libc::c_int, 0);
                #[cfg(not(target_env = "musl"))]
                let _ = libc::ioctl(slave_for_ctty, libc::TIOCSCTTY as libc::c_ulong, 0);
                let _ = libc::close(master_for_close);
                Ok(())
            });
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&isolated_tmp_dir);
                return Err(KernelError::Io(format!("spawn mm_native child: {e}")));
            }
        };
        drop(slave_fd);
        let pgid = child.id() as i32;

        let session = Arc::new(MmNativeSession {
            native_id: native_id.clone(),
            session_id: session_id.clone(),
            generation: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            output_eof: AtomicBool::new(false),
            child_pgid: AtomicI32::new(pgid),
            parent_session_id: req.parent_session_id.clone(),
            agent_kind: req.agent_kind.clone(),
            title: req.title.clone(),
            cwd: req.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
            exec_status: Mutex::new("working".to_owned()),
            lifecycle_state: Mutex::new("active".to_owned()),
            status_confidence: Mutex::new(KernelStatusConfidence::Heuristic),
            compact_summary: Mutex::new(None),
            updated_at_ms: AtomicU64::new(ts),
            cols: Mutex::new(req.cols.max(1)),
            rows: Mutex::new(req.rows.max(1)),
            tail_buf: Mutex::new(VecDeque::new()),
            stream_buf: Mutex::new(VecDeque::new()),
            output_notify: Arc::new(Notify::new()),
            isolated_tmp_dir: Some(isolated_tmp_dir),
            pty_master: Mutex::new(None),
        });

        let read_raw = unsafe { libc::dup(master_fd.as_raw_fd()) };
        if let Ok(mut g) = session.pty_master.lock() {
            *g = Some(master_fd);
        }
        let ledger_snapshot = self.current_ledger();
        if read_raw >= 0 {
            let read_fd = unsafe { OwnedFd::from_raw_fd(read_raw) };
            let s_clone = Arc::clone(&session);
            let dev_clone = self.device_id.clone();
            let ledger_clone = ledger_snapshot.clone();
            let tx_clone = self.events_tx.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    let rc = unsafe {
                        libc::read(
                            read_fd.as_raw_fd(),
                            buf.as_mut_ptr().cast::<libc::c_void>(),
                            buf.len(),
                        )
                    };
                    if rc > 0 {
                        s_clone.push_output(
                            &buf[..rc as usize],
                            &dev_clone,
                            &ledger_clone,
                            &tx_clone,
                        );
                    } else if rc == 0 {
                        break;
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                }
                let _ = child.wait();
                s_clone.mark_eof(&tx_clone);
                let snap = s_clone.snapshot();
                record_snapshot_in_ledger(&ledger_clone, &dev_clone, &snap);
            });
        }

        let snap = session.snapshot();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(native_id, session);
        record_snapshot_in_ledger(&ledger_snapshot, &self.device_id, &snap);
        if let Some(ref parent) = req.parent_session_id {
            let _ = self.events_tx.send(KernelEvent::EdgeUpserted {
                from_node_id: parent.to_string(),
                to_node_id: snap.session_id.to_string(),
                edge_kind: "spawned_by".to_owned(),
                at_ms: ts,
            });
        }
        let _ = self.events_tx.send(KernelEvent::SessionUpserted {
            session: snap.clone(),
        });
        Ok(snap)
    }

    #[cfg(not(unix))]
    fn spawn_inner(&self, _req: SpawnSessionRequest) -> Result<KernelSessionSnapshot, KernelError> {
        Err(KernelError::Unsupported(
            "mm_native PTY spawn requires Unix".to_owned(),
        ))
    }
}

impl PtyTerminalBackend for MmNativeKernel {
    fn terminal_generation(&self, terminal_id: &str) -> Result<u64, String> {
        let id = CanonicalSessionId::parse(terminal_id).map_err(|e| e.to_string())?;
        let s = self.lookup_session(&id).map_err(|e| e.to_string())?;
        if !s.alive.load(Ordering::Acquire) {
            return Err(format!("mm_native session '{terminal_id}' is not alive"));
        }
        Ok(s.generation.load(Ordering::Acquire))
    }

    fn open_session(&self, spec: PtyOpenSpec) -> Result<Arc<dyn PtyTerminalHandle>, String> {
        let id = CanonicalSessionId::parse(&spec.terminal_id).map_err(|e| e.to_string())?;
        let s = self.lookup_session(&id).map_err(|e| e.to_string())?;
        if !s.alive.load(Ordering::Acquire) {
            return Err(format!(
                "mm_native session '{}' is not alive",
                spec.terminal_id
            ));
        }
        let handle = Arc::new(MmNativePtyHandle { session: s });
        let _ = handle.resize(spec.cols, spec.rows);
        Ok(handle)
    }
}

impl SessionKernel for MmNativeKernel {
    fn kind(&self) -> KernelKind {
        KernelKind::MmNative
    }

    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::NATIVE_SOCKET_API
            | KernelCapabilities::NATIVE_EVENT_STREAM
            | KernelCapabilities::NATIVE_OSC7501
            | KernelCapabilities::NATIVE_HIERARCHY
            | KernelCapabilities::NATIVE_PTY_STREAM
    }

    fn health_check(&self) -> KernelFuture<'_, Result<KernelHealth, KernelError>> {
        Box::pin(async move {
            Ok(KernelHealth {
                kernel: KernelKind::MmNative,
                available: cfg!(unix),
                transport: "in_process".to_owned(),
                version: Some(crate::brand::BRAND_VERSION.to_owned()),
                detail: Some("in-daemon mmmuxd PTY host".to_owned()),
            })
        })
    }

    fn list_sessions(&self) -> KernelFuture<'_, Result<Vec<KernelSessionSnapshot>, KernelError>> {
        let list = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| s.snapshot())
            .collect();
        Box::pin(async move { Ok(list) })
    }

    fn spawn(
        &self,
        req: SpawnSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>> {
        let res = self.spawn_inner(req);
        Box::pin(async move { res })
    }

    fn split(
        &self,
        parent: &CanonicalSessionId,
        req: SplitSessionRequest,
    ) -> KernelFuture<'_, Result<KernelSessionSnapshot, KernelError>> {
        let res = self.spawn_inner(SpawnSessionRequest {
            command: req.command,
            cwd: req.cwd,
            parent_session_id: Some(parent.clone()),
            title: req.title,
            agent_kind: req.agent_kind,
            cols: req.cols,
            rows: req.rows,
            extra_env: BTreeMap::new(),
        });
        Box::pin(async move { res })
    }

    fn kill(
        &self,
        id: &CanonicalSessionId,
        force: bool,
    ) -> KernelFuture<'_, Result<(), KernelError>> {
        let res = self.kill_sync(id, force);
        Box::pin(async move { res })
    }

    fn send_text<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        text: &'a str,
        submit: bool,
    ) -> KernelFuture<'a, Result<(), KernelError>> {
        let res = self.lookup_session(id).and_then(|s| {
            let mut payload = text.as_bytes().to_vec();
            if submit {
                payload.push(b'\r');
            }
            s.write_raw(&payload)
        });
        Box::pin(async move { res })
    }

    fn send_input<'a>(
        &'a self,
        id: &'a CanonicalSessionId,
        bytes: &'a [u8],
    ) -> KernelFuture<'a, Result<(), KernelError>> {
        let res = self.lookup_session(id).and_then(|s| s.write_raw(bytes));
        Box::pin(async move { res })
    }

    fn interrupt(&self, id: &CanonicalSessionId) -> KernelFuture<'_, Result<(), KernelError>> {
        let res = self.lookup_session(id).and_then(|s| s.write_raw(&[0x03]));
        Box::pin(async move { res })
    }

    fn resize(
        &self,
        id: &CanonicalSessionId,
        cols: u16,
        rows: u16,
    ) -> KernelFuture<'_, Result<(), KernelError>> {
        let res = self
            .lookup_session(id)
            .and_then(|s| s.resize_pty(cols, rows));
        Box::pin(async move { res })
    }

    fn read_tail(
        &self,
        id: &CanonicalSessionId,
        lines: usize,
    ) -> KernelFuture<'_, Result<String, KernelError>> {
        let res = self.lookup_session(id).map(|s| s.read_tail_lines(lines));
        Box::pin(async move { res })
    }

    fn attach_pty(
        &self,
        id: &CanonicalSessionId,
    ) -> KernelFuture<'_, Result<Box<dyn PtyStreamHandle>, KernelError>> {
        let res = self
            .lookup_session(id)
            .map(|session| Box::new(MmNativePtyHandle { session }) as Box<dyn PtyStreamHandle>);
        Box::pin(async move { res })
    }

    fn subscribe_events(
        &self,
    ) -> KernelFuture<'_, Result<broadcast::Receiver<KernelEvent>, KernelError>> {
        let rx = self.events_tx.subscribe();
        Box::pin(async move { Ok(rx) })
    }
}

/// Unified daemon registry owning the live `HerdrCoreKernel` and in-process `MmNativeKernel`.
pub struct SessionKernelRegistry {
    device_id: String,
    herdr: std::sync::RwLock<Arc<HerdrCoreKernel>>,
    mm_native: Arc<MmNativeKernel>,
    ledger: std::sync::RwLock<Option<Arc<Mutex<SqliteEventLedger>>>>,
}

impl SessionKernelRegistry {
    pub fn new(
        device_id: impl Into<String>,
        socket_path: PathBuf,
        tmp_root: PathBuf,
        hc_socket: Option<PathBuf>,
        hc_bin: Option<String>,
        ledger: Option<Arc<Mutex<SqliteEventLedger>>>,
    ) -> Self {
        let dev = device_id.into();
        let herdr = Arc::new(HerdrCoreKernel::new(
            dev.clone(),
            hc_socket,
            hc_bin,
            ledger.clone(),
        ));
        let mm_native = Arc::new(MmNativeKernel::new(
            dev.clone(),
            socket_path,
            tmp_root,
            ledger.clone(),
        ));
        Self {
            device_id: dev,
            herdr: std::sync::RwLock::new(herdr),
            mm_native,
            ledger: std::sync::RwLock::new(ledger),
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn herdr(&self) -> Arc<HerdrCoreKernel> {
        self.herdr.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn mm_native(&self) -> Arc<MmNativeKernel> {
        Arc::clone(&self.mm_native)
    }

    pub fn reconfigure_herdr(&self, hc_socket: Option<PathBuf>, hc_bin: Option<String>) {
        let ledger = self
            .ledger
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let next = Arc::new(HerdrCoreKernel::new(
            self.device_id.clone(),
            hc_socket,
            hc_bin,
            ledger,
        ));
        if let Ok(mut g) = self.herdr.write() {
            *g = next;
        }
    }

    pub fn set_ledger(&self, ledger: Option<Arc<Mutex<SqliteEventLedger>>>) {
        self.mm_native.set_ledger(ledger.clone());
        if let Ok(mut g) = self.ledger.write() {
            *g = ledger;
        }
        let h = self.herdr();
        self.reconfigure_herdr(h.socket_path().map(Path::to_path_buf), h.cli_binary.clone());
    }

    pub async fn list_all_sessions(&self) -> Vec<KernelSessionSnapshot> {
        let mut all = self.mm_native.list_sessions().await.unwrap_or_default();
        let herdr = self.herdr();
        if let Ok(mut hc_list) = herdr.list_sessions().await {
            all.append(&mut hc_list);
        }
        all.sort_by(|a, b| a.session_id.as_str().cmp(b.session_id.as_str()));
        all
    }

    pub async fn spawn(
        &self,
        kernel: Option<KernelKind>,
        req: SpawnSessionRequest,
    ) -> Result<KernelSessionSnapshot, KernelError> {
        let selected = match kernel {
            Some(k) => k,
            None => {
                let herdr = self.herdr();
                if herdr.health_check().await.is_ok_and(|h| h.available) {
                    KernelKind::HerdrCore
                } else {
                    KernelKind::MmNative
                }
            }
        };
        match selected {
            KernelKind::HerdrCore => self.herdr().spawn(req).await,
            KernelKind::MmNative => self.mm_native.spawn(req).await,
            other => Err(KernelError::Unsupported(format!(
                "kernel '{other}' is not enabled in M1d registry"
            ))),
        }
    }

    pub async fn get_session(&self, id: &CanonicalSessionId) -> Option<KernelSessionSnapshot> {
        match id.kernel() {
            Some(KernelKind::MmNative) => self.mm_native.get_snapshot(id),
            Some(KernelKind::HerdrCore) => self
                .herdr()
                .list_sessions()
                .await
                .ok()
                .and_then(|list| list.into_iter().find(|s| &s.session_id == id)),
            _ => None,
        }
    }

    pub async fn send_text(
        &self,
        id: &CanonicalSessionId,
        text: &str,
        submit: bool,
    ) -> Result<(), KernelError> {
        match id.kernel() {
            Some(KernelKind::MmNative) => self.mm_native.send_text(id, text, submit).await,
            Some(KernelKind::HerdrCore) => self.herdr().send_text(id, text, submit).await,
            _ => Err(KernelError::Unsupported(format!(
                "unsupported session kernel for '{id}'"
            ))),
        }
    }

    pub async fn interrupt(&self, id: &CanonicalSessionId) -> Result<(), KernelError> {
        match id.kernel() {
            Some(KernelKind::MmNative) => self.mm_native.interrupt(id).await,
            Some(KernelKind::HerdrCore) => self.herdr().interrupt(id).await,
            _ => Err(KernelError::Unsupported(format!(
                "unsupported session kernel for '{id}'"
            ))),
        }
    }

    pub async fn kill(&self, id: &CanonicalSessionId, force: bool) -> Result<(), KernelError> {
        match id.kernel() {
            Some(KernelKind::MmNative) => self.mm_native.kill(id, force).await,
            Some(KernelKind::HerdrCore) => self.herdr().kill(id, force).await,
            _ => Err(KernelError::Unsupported(format!(
                "unsupported session kernel for '{id}'"
            ))),
        }
    }

    pub async fn read_tail(
        &self,
        id: &CanonicalSessionId,
        lines: usize,
    ) -> Result<String, KernelError> {
        match id.kernel() {
            Some(KernelKind::MmNative) => self.mm_native.read_tail(id, lines).await,
            Some(KernelKind::HerdrCore) => self.herdr().read_tail(id, lines).await,
            _ => Err(KernelError::Unsupported(format!(
                "unsupported session kernel for '{id}'"
            ))),
        }
    }
}
