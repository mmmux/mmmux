//! Local Daemon JSON-RPC 2.0 IPC Bus (`~/.config/mmmux/mmmuxd.sock` + strict
//! no-`Origin` loopback TCP fallback).

use crate::brand::{BRAND_CONFIG_DIR_NAME, BRAND_DAEMON, BRAND_IPC_SOCKET_NAME};
use crate::direct_pool_port::{
    CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, OwnedInFlightDedupeGuard,
    ResidentDirectPoolPort, SharedDedupeKey, SharedDedupeLookup, SharedMutationDedupeRegistry,
    canonicalize_dispatch_safety, dispatch_request_digest_b64, dispatch_with_authority,
};
use crate::event_ledger::{
    SessionCommRecord, SessionEdgeKind, SessionEdgeRecord, SessionGraphSnapshot, SessionNodeKind,
    SessionNodeRecord, SqliteEventLedger, communication_edge, communication_payload,
    generate_uuid_v7, push_graph_event,
};
use crate::guard::{ApprovalDecision, LocalGuardPipeline};
use crate::p2p_mesh::P2pMeshState;
use crate::pty_attach_host::PtyAttachHostManager;
use crate::session_kernel::{
    CanonicalSessionId, ENV_SESSION_ID, KernelKind, KernelSessionSnapshot, SessionKernelRegistry,
    SpawnSessionRequest, snapshot_to_node_record,
};
#[cfg(unix)]
use crate::session_kernel::{KernelEvent, SessionKernel};
use mmmux_proto::authz::IngressAuthority;
use mmmux_proto::entitlement::EntitlementTicket;
use mmmux_proto::frames::{
    ConnectMode, ControlFrameV2, MAX_FRAME_BYTES, PROTOCOL_VERSION_V2, decode_frame, encode_frame,
};
use mmmux_proto::orchestration::{TaskStatusEvent, WakeEvent};
use mmmux_proto::pty_attach::PtyAttachFrameV2;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Maximum single newline-delimited JSON-RPC frame size (`1 MiB`).
pub const MAX_IPC_LINE_BYTES: usize = MAX_FRAME_BYTES;

pub const ERR_PARSE: i32 = -32700;
pub const ERR_INVALID_REQUEST: i32 = -32600;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_INTERNAL: i32 = -32603;
pub const ERR_ORIGIN_FORBIDDEN: i32 = -32003;
pub const ERR_KILL_SWITCH_ENGAGED: i32 = -32010;
pub const ERR_REVOCATION_INCOMPLETE: i32 = -32011;

/// Compute `~/.config/mmmux/mmmuxd.sock` from the user's home directory.
pub fn default_ipc_socket_path(home: &Path) -> PathBuf {
    home.join(".config")
        .join(BRAND_CONFIG_DIR_NAME)
        .join(BRAND_IPC_SOCKET_NAME)
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Authenticated peer context derived from the local IPC transport.
#[derive(Debug, Clone)]
pub struct IpcPeerContext {
    pub authority: IngressAuthority,
    pub caller_principal: String,
    pub tenant_id: String,
}

impl IpcPeerContext {
    pub fn local_unix(uid: u32) -> Self {
        Self {
            authority: IngressAuthority::LocalLoopbackOrIpc,
            caller_principal: format!("local_uid:{uid}"),
            tenant_id: "local".to_owned(),
        }
    }

    pub fn local_loopback() -> Self {
        Self {
            authority: IngressAuthority::LocalLoopbackOrIpc,
            caller_principal: "local_loopback".to_owned(),
            tenant_id: "local".to_owned(),
        }
    }

    pub fn local_in_process() -> Self {
        #[cfg(unix)]
        let caller_principal = format!("local_uid:{}", unsafe { libc::geteuid() });
        #[cfg(not(unix))]
        let caller_principal = "local_user".to_owned();
        Self {
            authority: IngressAuthority::LocalLoopbackOrIpc,
            caller_principal,
            tenant_id: "local".to_owned(),
        }
    }
}

/// JSON-RPC 2.0 request frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// JSON-RPC 2.0 response frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Fleet computer status entry surfaced by `computers.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerStatus {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub online: bool,
    pub route: DirectRoute,
    pub rtt_ms: Option<u32>,
    pub authorized_folders: Vec<String>,
}

/// Async callback invoked by `workspaces.revoke` so the host runtime can
/// drain both filesystem leases and active sandboxed child processes.
pub type WorkspaceRevocationHandler = Arc<
    dyn Fn(&Path) -> Pin<Box<dyn Future<Output = Result<Option<PathBuf>, String>> + Send>>
        + Send
        + Sync,
>;

/// Structured action request dispatched by `session.act` over `mmmuxd.sock` or loopback HTTP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActRequest {
    pub session_id: String,
    pub idempotency_key: String,
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

/// Receipt returned by `session.act`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActReceipt {
    pub session_id: String,
    pub idempotency_key: String,
    pub action: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub executed_at_ms: u64,
}

/// Async callback wired by the daemon runtime to forward `session.act` onto a live `SessionKernel`.
pub type SessionActionHandler = Arc<
    dyn Fn(
            SessionActRequest,
        ) -> Pin<Box<dyn Future<Output = Result<SessionActReceipt, String>> + Send>>
        + Send
        + Sync,
>;

/// Request payload forwarded from `mm mcp` (stdio) to the resident `mmmuxd` daemon
/// over the authenticated `0600` same-UID `mmmuxd.sock` IPC channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalMcpDispatchRequest {
    pub request: Value,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub caller_principal: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<String>,
    #[serde(default)]
    pub caller_parent_session: Option<String>,
}

/// Async callback wired by `HostV2Runtime` to serve `mcp.jsonrpc` over `mmmuxd.sock`.
pub type LocalMcpDispatchHandler = Arc<
    dyn Fn(LocalMcpDispatchRequest) -> Pin<Box<dyn Future<Output = Option<Value>> + Send>>
        + Send
        + Sync,
>;

/// Synchronous provider returning live mesh observability JSON from the resident daemon.
pub type MeshObservabilityProvider = Arc<dyn Fn() -> Value + Send + Sync>;

pub use crate::event_ledger::GraphPushEvent;

pub const SESSIONS_TELL_METHOD: &str = "mmmux.sessions.tell";
pub const MAX_TELL_WAIT_MS: u64 = 45_000;

#[derive(Deserialize, Serialize)]
pub struct SessionTellRequest {
    pub target: String,
    pub message: String,
    pub from_session_id: Option<String>,
    pub reply_to: Option<String>,
    pub wait_ms: Option<u64>,
}

impl SessionTellRequest {
    pub fn sender(&self) -> String {
        self.from_session_id
            .clone()
            .or_else(|| {
                std::env::var(ENV_SESSION_ID)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "cli".to_owned())
    }

    pub fn validate_fields(&self) -> Result<(), String> {
        fn valid_id(raw: &str) -> bool {
            !raw.trim().is_empty() && raw.len() <= 280 && !raw.chars().any(char::is_control)
        }
        if self.message.trim().is_empty() || self.message.contains('\0') {
            return Err("tell requires a non-empty message without NUL bytes".to_owned());
        }
        if !valid_id(&self.target)
            || self.target.trim_start().starts_with('-')
            || !valid_id(&self.sender())
            || self.reply_to.as_deref().is_some_and(|s| !valid_id(s))
        {
            return Err("tell requires valid target, sender, and reply identifiers".to_owned());
        }
        if self.wait_ms.is_some_and(|ms| ms > MAX_TELL_WAIT_MS) {
            return Err("wait_ms must be at most 45000".to_owned());
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<CanonicalSessionId, String> {
        self.validate_fields()?;
        let id = CanonicalSessionId::parse(&self.target)
            .map_err(|_| "invalid tell target".to_owned())?;
        if id.native_id().starts_with('-') {
            return Err("invalid tell target".to_owned());
        }
        Ok(id)
    }

    pub fn envelope(&self, sender: &str) -> String {
        fn escape_attribute(s: &str) -> String {
            s.replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        }
        let from = escape_attribute(sender);
        let reply = self.reply_to.as_deref().map_or_else(String::new, |id| {
            format!(" reply_to=\"{}\"", escape_attribute(id))
        });
        format!("<mmmux from=\"{from}\"{reply}>\n{}\n</mmmux>", self.message)
    }
}

/// Observe a state change after delivery. A pre-existing idle or blocked state
/// alone is insufficient, and HC's turn counter catches fast idle-to-idle runs.
pub struct TellTargetState {
    status: String,
    turn: Option<u64>,
    summary: Option<String>,
}

impl TellTargetState {
    pub async fn read(reg: &SessionKernelRegistry, id: &CanonicalSessionId) -> Option<Self> {
        if id.kernel() == Some(KernelKind::HerdrCore) {
            let info = reg.herdr().get_terminal_info(id.native_id()).await.ok()?;
            return Some(Self {
                status: info.status?,
                turn: info.turn,
                summary: info.status_msg,
            });
        }
        let snap = reg.get_session(id).await?;
        Some(Self {
            status: crate::session_kernel::converge_ended_exec_status(
                &snap.lifecycle_state,
                &snap.exec_status,
            ),
            turn: None,
            summary: snap.compact_summary,
        })
    }

    pub async fn wait(
        reg: &SessionKernelRegistry,
        id: &CanonicalSessionId,
        mut before: Option<Self>,
        ms: u64,
    ) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        let outcome = tokio::time::timeout_at(deadline, async {
            loop {
                if let Some(current) = Self::read(reg, id).await {
                    let converged = matches!(
                        current.status.as_str(),
                        "idle"
                            | "done"
                            | "blocked"
                            | "failed"
                            | "ended"
                            | "killed"
                            | "completed"
                            | "needs_input"
                            | "waiting_approval"
                            | "error"
                            | "settled"
                    );
                    if converged
                        && current.turn != Some(0)
                        && before.as_ref().is_some_and(|previous| {
                            previous.status != current.status || previous.turn != current.turn
                        })
                    {
                        return current;
                    }
                    before = Some(current);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        match outcome {
            Ok(state) => {
                let mut summary = state
                    .summary
                    .as_deref()
                    .map(|text| crate::secret_redactor::redact_and_truncate_summary(text).0)
                    .filter(|text| !text.trim().is_empty());
                if summary.is_none()
                    && let Ok(Ok(tail)) =
                        tokio::time::timeout_at(deadline, reg.read_tail(id, 120)).await
                {
                    summary = crate::secret_redactor::extract_meaningful_tail_snippet(&tail);
                }
                json!({"state": state.status, "timed_out": false, "summary": summary})
            }
            Err(_) => json!({"timed_out": true}),
        }
    }
}

/// Subscription filter accepted by `graph.subscribe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSubscribeFilter {
    #[serde(default)]
    pub kernels: Vec<String>,
    #[serde(default)]
    pub states: Vec<String>,
    #[serde(default)]
    pub session_ids: Vec<String>,
}

const MAX_SESSION_ACTION_DEDUPE: usize = 1024;

/// Shared daemon state backing the local `mmmuxd.sock` IPC bus.
pub struct DaemonIpcState {
    pub daemon_instance_id: String,
    pub guard: Arc<LocalGuardPipeline>,
    pub pool: Arc<dyn ResidentDirectPoolPort + Send + Sync>,
    pub mutation_dedupe: Arc<SharedMutationDedupeRegistry>,
    pub entitlement: RwLock<EntitlementTicket>,
    pub computers: RwLock<Vec<ComputerStatus>>,
    pub p2p_state: RwLock<(P2pMeshState, Option<f64>)>,
    pub active_region: RwLock<Option<String>>,
    pub pty_attach: RwLock<Option<Arc<PtyAttachHostManager>>>,
    full_access_enabled: std::sync::atomic::AtomicBool,
    last_relay_rtt_ms: std::sync::atomic::AtomicU64,
    pub workspace_revocation_handler: RwLock<Option<WorkspaceRevocationHandler>>,
    pub session_action_handler: RwLock<Option<SessionActionHandler>>,
    pub local_mcp_handler: RwLock<Option<LocalMcpDispatchHandler>>,
    pub mesh_observability_provider: RwLock<Option<MeshObservabilityProvider>>,
    pub session_registry: RwLock<Option<Arc<SessionKernelRegistry>>>,
    graph_nodes_fallback: RwLock<std::collections::BTreeMap<String, SessionNodeRecord>>,
    graph_edges_fallback: RwLock<Vec<SessionEdgeRecord>>,
    session_action_dedupe: std::sync::Mutex<(
        std::collections::BTreeMap<String, SessionActReceipt>,
        VecDeque<String>,
    )>,
    graph_event_tx: tokio::sync::broadcast::Sender<GraphPushEvent>,
    graph_seq: std::sync::atomic::AtomicU64,
    graph_history_fallback: std::sync::Mutex<VecDeque<GraphPushEvent>>,
    graph_history_notify: tokio::sync::Notify,
    pub wake_events: RwLock<VecDeque<WakeEvent>>,
    pub seen_wake_event_ids: RwLock<BTreeSet<String>>,
    pub seen_wake_event_order: RwLock<VecDeque<String>>,
    pub acked_wake_event_ids: RwLock<BTreeSet<String>>,
    pub task_events: RwLock<VecDeque<TaskStatusEvent>>,
    pub acked_task_event_ids: RwLock<BTreeSet<String>>,
    pub local_audit_queue:
        std::sync::Mutex<VecDeque<mmmux_proto::orchestration::LocalAuditEventV2>>,
    mcp_call_seq: std::sync::atomic::AtomicU64,
    mcp_mutation_seq: std::sync::atomic::AtomicU64,
    last_mcp_call_at_ms: std::sync::atomic::AtomicU64,
    last_mcp_mutation_at_ms: std::sync::atomic::AtomicU64,
    pub event_ledger: std::sync::Mutex<Option<SqliteEventLedger>>,
    pub event_ledger_path: std::sync::Mutex<Option<std::path::PathBuf>>,
    pub task_event_notify: tokio::sync::Notify,
    pub connect_mode: ConnectMode,
    pub started_at: Instant,
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_read_only_mcp_sub_action(sub_action: &str) -> bool {
    let s = sub_action.trim().to_ascii_lowercase();
    s.ends_with(".read")
        || s.ends_with(".list")
        || s.ends_with(".status")
        || s.ends_with(".inspect")
        || matches!(s.as_str(), "read" | "list" | "status" | "inspect" | "get")
}

fn is_mutating_mcp_audit_event(ev: &mmmux_proto::orchestration::LocalAuditEventV2) -> bool {
    if ev.outcome == "denied" {
        return false;
    }
    if matches!(
        ev.tool_name.as_str(),
        "mmmux_fs_write"
            | "mmmux_fs_edit"
            | "mmmux_fs_patch"
            | "mmmux_exec"
            | "mmmux_exec_start"
            | "mmmux_exec_kill"
            | "mmmux_prompt"
            | "mmmux_tell"
            | "mmmux_spawn"
            | "mmmux_stop"
            | "write_file"
            | "run_command"
            | "dispatch_agent"
    ) {
        return true;
    }
    if ev.tool_name == "mmmux_call" {
        return ev
            .sub_action
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|sub| !is_read_only_mcp_sub_action(sub));
    }
    false
}

fn generate_daemon_instance_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    let mut out = String::with_capacity(6 + 32);
    out.push_str("dinst_");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

impl DaemonIpcState {
    pub fn new(
        guard: Arc<LocalGuardPipeline>,
        pool: Arc<dyn ResidentDirectPoolPort + Send + Sync>,
        entitlement: EntitlementTicket,
        computers: Vec<ComputerStatus>,
        connect_mode: ConnectMode,
    ) -> Self {
        Self::with_shared_dedupe(
            guard,
            pool,
            Arc::new(SharedMutationDedupeRegistry::default()),
            entitlement,
            computers,
            connect_mode,
        )
    }

    pub fn with_shared_dedupe(
        guard: Arc<LocalGuardPipeline>,
        pool: Arc<dyn ResidentDirectPoolPort + Send + Sync>,
        mutation_dedupe: Arc<SharedMutationDedupeRegistry>,
        entitlement: EntitlementTicket,
        computers: Vec<ComputerStatus>,
        connect_mode: ConnectMode,
    ) -> Self {
        Self {
            daemon_instance_id: generate_daemon_instance_id(),
            guard,
            pool,
            mutation_dedupe,
            entitlement: RwLock::new(entitlement),
            computers: RwLock::new(computers),
            p2p_state: RwLock::new((P2pMeshState::RelayWssActive, None)),
            active_region: RwLock::new(None),
            pty_attach: RwLock::new(None),
            workspace_revocation_handler: RwLock::new(None),
            session_action_handler: RwLock::new(None),
            local_mcp_handler: RwLock::new(None),
            mesh_observability_provider: RwLock::new(None),
            session_registry: RwLock::new(None),
            graph_nodes_fallback: RwLock::new(std::collections::BTreeMap::new()),
            graph_edges_fallback: RwLock::new(Vec::new()),
            session_action_dedupe: std::sync::Mutex::new((
                std::collections::BTreeMap::new(),
                VecDeque::new(),
            )),
            graph_event_tx: tokio::sync::broadcast::channel(256).0,
            graph_seq: std::sync::atomic::AtomicU64::new(0),
            graph_history_fallback: Default::default(),
            graph_history_notify: Default::default(),
            wake_events: RwLock::new(VecDeque::new()),
            seen_wake_event_ids: RwLock::new(BTreeSet::new()),
            seen_wake_event_order: RwLock::new(VecDeque::new()),
            acked_wake_event_ids: RwLock::new(BTreeSet::new()),
            task_events: RwLock::new(VecDeque::new()),
            acked_task_event_ids: RwLock::new(BTreeSet::new()),
            local_audit_queue: std::sync::Mutex::new(VecDeque::with_capacity(64)),
            mcp_call_seq: std::sync::atomic::AtomicU64::new(0),
            mcp_mutation_seq: std::sync::atomic::AtomicU64::new(0),
            last_mcp_call_at_ms: std::sync::atomic::AtomicU64::new(0),
            last_mcp_mutation_at_ms: std::sync::atomic::AtomicU64::new(0),
            event_ledger: std::sync::Mutex::new(None),
            event_ledger_path: std::sync::Mutex::new(None),
            task_event_notify: tokio::sync::Notify::new(),
            connect_mode,
            started_at: Instant::now(),
            full_access_enabled: std::sync::atomic::AtomicBool::new(false),
            last_relay_rtt_ms: std::sync::atomic::AtomicU64::new(u64::MAX),
        }
    }

    pub fn set_workspace_revocation_handler(&self, handler: Option<WorkspaceRevocationHandler>) {
        if let Ok(mut g) = self.workspace_revocation_handler.write() {
            *g = handler;
        }
    }

    pub fn set_local_mcp_handler(&self, handler: Option<LocalMcpDispatchHandler>) {
        if let Ok(mut g) = self.local_mcp_handler.write() {
            *g = handler;
        }
    }

    pub fn set_mesh_observability_provider(&self, provider: Option<MeshObservabilityProvider>) {
        if let Ok(mut g) = self.mesh_observability_provider.write() {
            *g = provider;
        }
    }

    pub fn set_pty_attach(&self, mgr: Option<Arc<PtyAttachHostManager>>) {
        if let Ok(mut g) = self.pty_attach.write() {
            *g = mgr;
        }
    }

    pub fn set_session_action_handler(&self, handler: Option<SessionActionHandler>) {
        if let Ok(mut g) = self.session_action_handler.write() {
            *g = handler;
        }
    }

    pub fn set_session_registry(&self, registry: Option<Arc<SessionKernelRegistry>>) {
        if let Ok(mut g) = self.session_registry.write() {
            *g = registry;
        }
    }

    pub fn session_registry(&self) -> Option<Arc<SessionKernelRegistry>> {
        self.session_registry.read().ok().and_then(|g| g.clone())
    }

    /// Sync all live sessions discovered by the mounted [`SessionKernelRegistry`]
    /// into `session_nodes` and `session_edges` (SQLite WAL or fallback map).
    pub async fn sync_session_registry_to_graph(&self) -> Vec<KernelSessionSnapshot> {
        let Some(reg) = self.session_registry() else {
            return Vec::new();
        };
        let list = reg.list_all_sessions().await;
        let device_id = reg.device_id().to_owned();
        for snap in &list {
            let node = snapshot_to_node_record(&device_id, snap);
            let _ = self.upsert_graph_node(node);
            if let Some(ref parent) = snap.parent_session_id {
                let edge = SessionEdgeRecord {
                    edge_id: generate_uuid_v7(snap.updated_at_ms),
                    from_node_id: parent.to_string(),
                    from_node_kind: SessionNodeKind::Session,
                    to_node_id: snap.session_id.to_string(),
                    to_node_kind: SessionNodeKind::Session,
                    edge_kind: SessionEdgeKind::SpawnedBy,
                    metadata_json: None,
                    created_at_ms: snap.updated_at_ms,
                    last_active_at_ms: snap.updated_at_ms,
                };
                let _ = self.upsert_graph_edge(edge);
            }
        }
        list
    }

    async fn handle_graph_snapshot_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        if self.session_registry().is_some() {
            let _ = self.sync_session_registry_to_graph().await;
        }
        self.handle_graph_snapshot(id, params)
    }

    async fn handle_sessions_list_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        let kernel_filter = params
            .get("kernel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let state_filter = params
            .get("state")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let include_ended = params
            .get("include_ended")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || matches!(
                state_filter,
                Some("ended" | "destroyed" | "done" | "failed")
            );
        let sessions = self.sync_session_registry_to_graph().await;
        let out: Vec<Value> = sessions
            .into_iter()
            .filter(|s| {
                include_ended || !matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
            })
            .filter(|s| kernel_filter.is_none_or(|k| s.kernel.as_str() == k))
            .filter(|s| {
                let Some(sf) = state_filter else {
                    return true;
                };
                if sf == "needs-input" {
                    matches!(
                        s.exec_status.as_str(),
                        "blocked" | "needs_input" | "waiting_approval"
                    )
                } else {
                    s.exec_status == sf || s.lifecycle_state == sf
                }
            })
            .map(|s| {
                let exec_status = crate::session_kernel::converge_ended_exec_status(
                    &s.lifecycle_state,
                    &s.exec_status,
                );
                json!({
                    "session_id": s.session_id.as_str(),
                    "kernel": s.kernel.as_str(),
                    "native_id": s.native_id,
                    "enrollment_mode": s.enrollment_mode.as_str(),
                    "remote_machine": s.remote_machine,
                    "name": s.title,
                    "parent_session_id": s.parent_session_id.map(|p| p.to_string()),
                    "state": exec_status,
                    "lifecycle_state": s.lifecycle_state,
                    "workspace": s.cwd,
                    "agent": s.agent_kind,
                    "updated_at_ms": s.updated_at_ms,
                })
            })
            .collect();
        JsonRpcResponse::ok(id, json!({ "sessions": out }))
    }

    async fn handle_sessions_spawn_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        if self.guard.kill_switch.is_engaged() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_KILL_SWITCH_ENGAGED,
                    "kill switch engaged: refusing sessions.spawn",
                ),
            );
        }
        let Some(reg) = self.session_registry() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "session registry not configured"),
            );
        };
        #[derive(Deserialize)]
        struct SpawnParams {
            #[serde(default)]
            kernel: Option<String>,
            command: Vec<String>,
            #[serde(default)]
            cwd: Option<String>,
            #[serde(default)]
            parent_session_id: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            agent_kind: Option<String>,
            #[serde(default)]
            cols: Option<u16>,
            #[serde(default)]
            rows: Option<u16>,
        }
        let Ok(parsed) = serde_json::from_value::<SpawnParams>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "expected { command: string[], kernel?, cwd?, parent_session_id?, name? }",
                ),
            );
        };
        if parsed.command.is_empty() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "command must not be empty"),
            );
        }
        let requested_kernel = match parsed.kernel.as_deref().map(str::trim) {
            None | Some("") | Some("auto") => None,
            Some(raw) => match KernelKind::parse(raw) {
                Some(k) => Some(k),
                None => {
                    return JsonRpcResponse::err(
                        id,
                        JsonRpcError::new(
                            ERR_INVALID_PARAMS,
                            format!("unsupported kernel '{raw}'"),
                        ),
                    );
                }
            },
        };
        let parent_session_id = parsed
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| CanonicalSessionId::parse(s).ok());
        let req = SpawnSessionRequest {
            command: parsed.command,
            cwd: parsed.cwd.map(PathBuf::from),
            parent_session_id,
            title: parsed.name,
            agent_kind: parsed.agent_kind,
            cols: parsed.cols.unwrap_or(80),
            rows: parsed.rows.unwrap_or(24),
            extra_env: std::collections::BTreeMap::new(),
        };
        match reg.spawn(requested_kernel, req).await {
            Ok(snap) => {
                let node = snapshot_to_node_record(reg.device_id(), &snap);
                let _ = self.upsert_graph_node(node);
                if let Some(ref parent) = snap.parent_session_id {
                    let edge = SessionEdgeRecord {
                        edge_id: generate_uuid_v7(snap.updated_at_ms),
                        from_node_id: parent.to_string(),
                        from_node_kind: SessionNodeKind::Session,
                        to_node_id: snap.session_id.to_string(),
                        to_node_kind: SessionNodeKind::Session,
                        edge_kind: SessionEdgeKind::SpawnedBy,
                        metadata_json: None,
                        created_at_ms: snap.updated_at_ms,
                        last_active_at_ms: snap.updated_at_ms,
                    };
                    let _ = self.upsert_graph_edge(edge);
                }
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "session_id": snap.session_id.as_str(),
                        "kernel": snap.kernel.as_str(),
                        "native_id": snap.native_id,
                        "enrollment_mode": snap.enrollment_mode.as_str(),
                        "parent_session_id": snap.parent_session_id.map(|p| p.to_string()),
                        "name": snap.title,
                        "state": snap.exec_status,
                    }),
                )
            }
            Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string())),
        }
    }

    async fn handle_sessions_send_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        if self.guard.kill_switch.is_engaged() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_KILL_SWITCH_ENGAGED,
                    "kill switch engaged: refusing sessions.send",
                ),
            );
        }
        let Some(reg) = self.session_registry() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "session registry not configured"),
            );
        };
        #[derive(Deserialize)]
        struct SendParams {
            session_id: String,
            text: String,
            #[serde(default = "default_true_bool")]
            submit: bool,
            #[serde(default)]
            idempotency_key: Option<String>,
        }
        let Ok(parsed) = serde_json::from_value::<SendParams>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "expected { session_id, text, submit?, idempotency_key? }",
                ),
            );
        };
        let Ok(cid) = CanonicalSessionId::parse(&parsed.session_id) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "invalid session_id"),
            );
        };
        if let Some(ref key) = parsed
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(guard) = self.session_action_dedupe.lock()
            && guard.0.contains_key(*key)
        {
            return JsonRpcResponse::ok(
                id,
                json!({
                    "ok": true,
                    "session_id": cid.as_str(),
                    "duplicate_ignored": true,
                    "idempotency_key": key,
                }),
            );
        }
        match reg.send_text(&cid, &parsed.text, parsed.submit).await {
            Ok(()) => {
                let (redacted, sha) =
                    crate::secret_redactor::redact_and_truncate_summary(&parsed.text);
                let now = now_unix_ms();
                let seq = self.next_graph_cursor();
                let _ = self.record_session_comm(SessionCommRecord {
                    comm_id: generate_uuid_v7(now),
                    local_seq: seq,
                    from_node_id: "cli:mm".to_owned(),
                    to_session_id: cid.to_string(),
                    reply_to_comm_id: None,
                    delivery_status: "delivered".to_owned(),
                    excerpt_redacted: (!redacted.is_empty()).then_some(redacted),
                    payload_sha256: sha.clone(),
                    created_at_ms: now,
                });
                if let Some(key) = parsed
                    .idempotency_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.cache_session_act_receipt(SessionActReceipt {
                        session_id: cid.to_string(),
                        idempotency_key: key.to_owned(),
                        action: "steer".to_owned(),
                        outcome: "executed".to_owned(),
                        detail: None,
                        executed_at_ms: now,
                    });
                }
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "ok": true,
                        "session_id": cid.as_str(),
                        "duplicate_ignored": false,
                        "submitted": parsed.submit,
                        "payload_sha256": sha,
                    }),
                )
            }
            Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string())),
        }
    }

    pub async fn sessions_tell(&self, req: SessionTellRequest) -> Result<Value, JsonRpcError> {
        let cid = req
            .validate()
            .map_err(|e| JsonRpcError::new(ERR_INVALID_PARAMS, e))?;
        let reg = self
            .session_registry()
            .ok_or_else(|| JsonRpcError::new(ERR_INTERNAL, "session registry not configured"))?;
        let kernel = cid
            .kernel()
            .ok_or_else(|| JsonRpcError::new(ERR_INVALID_PARAMS, "unknown session kernel"))?;
        let sender = req.sender();
        let wait_ms = req.wait_ms.unwrap_or_default();
        let mut kill_switch_changes = self.guard.kill_switch.subscribe();
        let before = if wait_ms > 0 {
            TellTargetState::read(&reg, &cid).await
        } else {
            None
        };
        if self.guard.kill_switch.is_engaged() {
            return Err(JsonRpcError::new(
                ERR_KILL_SWITCH_ENGAGED,
                "kill switch engaged: refusing tell",
            ));
        }
        // Kernel errors can contain terminal input, so keep the envelope out of receipts and audit logs.
        reg.send_text(&cid, &req.envelope(&sender), true)
            .await
            .map_err(|_| {
                JsonRpcError::new(
                    ERR_INTERNAL,
                    "tell delivery failed or could not be confirmed",
                )
            })?;
        let graph_recorded = self
            .record_tell(
                &sender,
                cid.as_str(),
                kernel.as_str(),
                req.message.chars().count(),
            )
            .is_ok();
        let mut receipt =
            json!({ "ok": true, "session_id": cid.as_str(), "graph_recorded": graph_recorded });
        if wait_ms > 0 {
            receipt["wait"] = tokio::select! {
                biased;
                _ = kill_switch_changes.changed() => json!({"state": "stopped", "timed_out": false}),
                outcome = TellTargetState::wait(&reg, &cid, before, wait_ms) => outcome,
            };
        }
        Ok(receipt)
    }

    fn record_tell(
        &self,
        from: &str,
        to: &str,
        kernel: &str,
        char_len: usize,
    ) -> Result<(), String> {
        let now = now_unix_ms();
        let mut guard = self
            .event_ledger
            .lock()
            .map_err(|_| "event ledger unavailable")?;
        let edge = if let Some(ledger) = guard.as_mut() {
            ledger.record_communication(from, to, kernel, char_len, now)?
        } else {
            let mut edges = self
                .graph_edges_fallback
                .write()
                .map_err(|_| "graph edges unavailable")?;
            let previous = edges.iter_mut().find(|edge| {
                edge.from_node_id == from
                    && edge.to_node_id == to
                    && edge.edge_kind == SessionEdgeKind::CommunicatesWith
            });
            let edge = communication_edge(from, to, char_len, now, previous.as_deref());
            if let Some(existing) = previous {
                *existing = edge.clone();
            } else {
                edges.push(edge.clone());
            }
            push_graph_event(
                &mut *self
                    .graph_history_fallback
                    .lock()
                    .map_err(|_| "graph history unavailable")?,
                "communicates_with",
                communication_payload(&edge, kernel),
            );
            edge
        };
        drop(guard);
        self.graph_history_notify.notify_waiters();
        self.emit_graph_event("communicates_with", communication_payload(&edge, kernel));
        Ok(())
    }

    pub fn session_communication_edges(&self) -> Result<Vec<SessionEdgeRecord>, String> {
        let ledger = self
            .event_ledger
            .lock()
            .map_err(|_| "event ledger unavailable")?;
        if let Some(ledger) = ledger.as_ref() {
            return ledger.list_session_edges(None, Some(SessionEdgeKind::CommunicatesWith));
        }
        let mut edges: Vec<_> = self
            .graph_edges_fallback
            .read()
            .map_err(|_| "graph edges unavailable")?
            .iter()
            .filter(|edge| edge.edge_kind == SessionEdgeKind::CommunicatesWith)
            .cloned()
            .collect();
        edges.sort_by_key(|edge| std::cmp::Reverse(edge.last_active_at_ms));
        Ok(edges)
    }

    async fn handle_sessions_stop_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        let Some(reg) = self.session_registry() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "session registry not configured"),
            );
        };
        #[derive(Deserialize)]
        struct StopParams {
            session_id: String,
            #[serde(default)]
            force: bool,
        }
        let Ok(parsed) = serde_json::from_value::<StopParams>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected { session_id, force? }"),
            );
        };
        let Ok(cid) = CanonicalSessionId::parse(&parsed.session_id) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "invalid session_id"),
            );
        };
        let res = if parsed.force || cid.kernel() == Some(KernelKind::MmNative) {
            reg.kill(&cid, parsed.force).await
        } else {
            reg.interrupt(&cid).await
        };
        match res {
            Ok(()) => {
                let state = if parsed.force {
                    "killed"
                } else if cid.kernel() == Some(KernelKind::MmNative) {
                    "ended"
                } else {
                    "interrupted"
                };
                if let Some(snap) = reg.get_session(&cid).await {
                    let _ = self.upsert_graph_node(snapshot_to_node_record(reg.device_id(), &snap));
                }
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "ok": true,
                        "session_id": cid.as_str(),
                        "force": parsed.force,
                        "state": state,
                    }),
                )
            }
            Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string())),
        }
    }

    async fn handle_sessions_wait_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        let Some(reg) = self.session_registry() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "session registry not configured"),
            );
        };
        #[derive(Deserialize)]
        struct WaitParams {
            session_id: String,
            #[serde(default = "default_wait_until")]
            until: String,
            #[serde(default = "default_wait_timeout_sec")]
            timeout_sec: u64,
        }
        let Ok(parsed) = serde_json::from_value::<WaitParams>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "expected { session_id, until?, timeout_sec? }",
                ),
            );
        };
        let Ok(cid) = CanonicalSessionId::parse(&parsed.session_id) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "invalid session_id"),
            );
        };
        let deadline =
            Instant::now() + std::time::Duration::from_secs(parsed.timeout_sec.clamp(1, 300));
        let mut timed_out = false;
        let final_state = loop {
            let state = match reg.get_session(&cid).await {
                Some(snap) => {
                    if snap.lifecycle_state == "ended" {
                        "done".to_owned()
                    } else {
                        snap.exec_status
                    }
                }
                None => "not_found".to_owned(),
            };
            let matched = match parsed.until.as_str() {
                "done" => matches!(
                    state.as_str(),
                    "done" | "ended" | "killed" | "failed" | "not_found"
                ),
                "blocked" => matches!(
                    state.as_str(),
                    "blocked" | "needs_input" | "waiting_approval"
                ),
                "any" => matches!(
                    state.as_str(),
                    "done"
                        | "ended"
                        | "killed"
                        | "failed"
                        | "blocked"
                        | "needs_input"
                        | "waiting_approval"
                        | "not_found"
                ),
                _ => false,
            };
            if matched {
                break state;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                break state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        };
        JsonRpcResponse::ok(
            id,
            json!({
                "session_id": cid.as_str(),
                "state": final_state,
                "until": parsed.until,
                "timed_out": timed_out,
            }),
        )
    }

    pub fn subscribe_graph_events(&self) -> tokio::sync::broadcast::Receiver<GraphPushEvent> {
        self.graph_event_tx.subscribe()
    }

    fn next_graph_cursor(&self) -> u64 {
        let ledger_max = self.max_local_task_seq();
        let next = self
            .graph_seq
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        let resolved = next.max(ledger_max);
        if resolved > next {
            self.graph_seq
                .store(resolved, std::sync::atomic::Ordering::Release);
        }
        resolved
    }

    pub fn emit_graph_event(&self, event: &str, payload: Value) -> u64 {
        let cursor = self.next_graph_cursor();
        let _ = self.graph_event_tx.send(GraphPushEvent {
            cursor,
            event: event.to_owned(),
            payload,
        });
        cursor
    }

    fn publish_graph_history(&self, event: &str, payload: Value) -> Result<(), String> {
        let mut guard = self
            .event_ledger
            .lock()
            .map_err(|_| "event ledger unavailable")?;
        if let Some(ledger) = guard.as_mut() {
            ledger.append_graph_event(event, &payload)?;
        } else {
            let mut queue = self
                .graph_history_fallback
                .lock()
                .map_err(|_| "graph history unavailable")?;
            push_graph_event(&mut queue, event, payload);
        }
        self.graph_history_notify.notify_waiters();
        Ok(())
    }

    fn graph_history_cursor(&self) -> Result<u64, String> {
        let guard = self
            .event_ledger
            .lock()
            .map_err(|_| "event ledger unavailable")?;
        if let Some(ledger) = guard.as_ref() {
            ledger.graph_event_cursor()
        } else {
            let queue = self
                .graph_history_fallback
                .lock()
                .map_err(|_| "graph history unavailable")?;
            Ok(queue.back().map_or(0, |event| event.cursor))
        }
    }

    fn query_graph_history(&self, since: u64, limit: usize) -> Result<Vec<GraphPushEvent>, String> {
        let guard = self
            .event_ledger
            .lock()
            .map_err(|_| "event ledger unavailable")?;
        if let Some(ledger) = guard.as_ref() {
            ledger.query_graph_events(since, limit)
        } else {
            let queue = self
                .graph_history_fallback
                .lock()
                .map_err(|_| "graph history unavailable")?;
            Ok(queue
                .iter()
                .filter(|event| event.cursor > since)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    pub fn upsert_graph_node(&self, node: SessionNodeRecord) -> Result<(), String> {
        let mut sanitized = node;
        if let Some(ref raw) = sanitized.compact_summary {
            let (red, _) = crate::secret_redactor::redact_and_truncate_summary(raw);
            sanitized.compact_summary = if red.is_empty() { None } else { Some(red) };
        }
        let previous = if let Ok(mut lg) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *lg
        {
            let prev = ledger
                .get_session_node(&sanitized.session_id)
                .ok()
                .flatten();
            ledger.upsert_session_node(&sanitized)?;
            prev
        } else {
            let mut g = self
                .graph_nodes_fallback
                .write()
                .map_err(|_| "graph_nodes lock poisoned".to_owned())?;
            g.insert(sanitized.session_id.clone(), sanitized.clone())
        };
        let ev_name =
            if sanitized.lifecycle_state == "ended" || sanitized.lifecycle_state == "destroyed" {
                "session.ended"
            } else if previous
                .as_ref()
                .is_some_and(|p| p.exec_status != sanitized.exec_status)
            {
                "session.status_changed"
            } else {
                "session.upserted"
            };
        if previous.as_ref().is_none_or(|p| {
            p.exec_status != sanitized.exec_status
                || p.lifecycle_state != sanitized.lifecycle_state
                || p.title != sanitized.title
                || p.compact_summary != sanitized.compact_summary
        }) {
            self.publish_graph_history(
                ev_name,
                json!({
                    "session_id": watch_text(&sanitized.session_id),
                    "kernel": sanitized.kernel,
                    "exec_status": watch_text(&sanitized.exec_status),
                    "lifecycle_state": watch_text(&sanitized.lifecycle_state),
                    "summary": sanitized.compact_summary.as_deref().map(watch_text),
                }),
            )?;
        }
        self.emit_graph_event(
            ev_name,
            serde_json::to_value(&sanitized).unwrap_or(Value::Null),
        );
        Ok(())
    }

    pub fn upsert_graph_edge(&self, edge: SessionEdgeRecord) -> Result<(), String> {
        if let Ok(mut lg) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *lg
        {
            ledger.upsert_session_edge(&edge)?;
        } else {
            let mut g = self
                .graph_edges_fallback
                .write()
                .map_err(|_| "graph_edges lock poisoned".to_owned())?;
            if let Some(existing) = g.iter_mut().find(|e| {
                e.from_node_id == edge.from_node_id
                    && e.to_node_id == edge.to_node_id
                    && e.edge_kind == edge.edge_kind
            }) {
                existing.metadata_json = edge.metadata_json.clone();
                existing.last_active_at_ms = edge.last_active_at_ms;
            } else {
                g.push(edge.clone());
            }
        }
        self.emit_graph_event(
            "edge.upserted",
            serde_json::to_value(&edge).unwrap_or(Value::Null),
        );
        Ok(())
    }

    pub fn record_session_comm(&self, comm: SessionCommRecord) -> Result<bool, String> {
        let mut sanitized = comm;
        if let Some(ref raw) = sanitized.excerpt_redacted {
            let (red, _) = crate::secret_redactor::redact_and_truncate_summary(raw);
            sanitized.excerpt_redacted = if red.is_empty() { None } else { Some(red) };
        }
        let inserted = if let Ok(mut lg) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *lg
        {
            ledger.append_session_comm(&sanitized)?
        } else {
            true
        };
        if inserted {
            self.task_event_notify.notify_waiters();
            self.emit_graph_event(
                "comm.dispatched",
                serde_json::to_value(&sanitized).unwrap_or(Value::Null),
            );
        }
        Ok(inserted)
    }

    pub fn graph_snapshot_payload(&self) -> Result<Value, String> {
        self.graph_snapshot_payload_with_options(false)
    }

    pub fn graph_snapshot_payload_with_options(
        &self,
        include_ended: bool,
    ) -> Result<Value, String> {
        // Take the replay watermark first so changes during a snapshot remain replayable.
        let watch_cursor = self.graph_history_cursor()?;
        let snapshot: SessionGraphSnapshot = if let Ok(lg) = self.event_ledger.lock()
            && let Some(ref ledger) = *lg
        {
            ledger.graph_snapshot()?
        } else {
            let mut nodes: Vec<SessionNodeRecord> = self
                .graph_nodes_fallback
                .read()
                .map_err(|_| "graph_nodes lock poisoned".to_owned())?
                .values()
                .cloned()
                .collect();
            for n in &mut nodes {
                n.exec_status = crate::session_kernel::converge_ended_exec_status(
                    &n.lifecycle_state,
                    &n.exec_status,
                );
            }
            let edges = self
                .graph_edges_fallback
                .read()
                .map_err(|_| "graph_edges lock poisoned".to_owned())?
                .clone();
            let cursor = self
                .max_local_task_seq()
                .max(self.graph_seq.load(std::sync::atomic::Ordering::Acquire));
            SessionGraphSnapshot {
                cursor,
                nodes,
                edges,
            }
        };
        let (nodes, edges) = if include_ended {
            (snapshot.nodes, snapshot.edges)
        } else {
            let active_nodes: Vec<SessionNodeRecord> = snapshot
                .nodes
                .into_iter()
                .filter(|n| !matches!(n.lifecycle_state.as_str(), "ended" | "destroyed"))
                .collect();
            let active_ids: std::collections::BTreeSet<&str> =
                active_nodes.iter().map(|n| n.session_id.as_str()).collect();
            let active_edges: Vec<SessionEdgeRecord> = snapshot
                .edges
                .into_iter()
                .filter(|e| {
                    e.edge_kind == SessionEdgeKind::CommunicatesWith
                        || active_ids.contains(e.to_node_id.as_str())
                })
                .collect();
            (active_nodes, active_edges)
        };
        let cursor = snapshot
            .cursor
            .max(self.graph_seq.load(std::sync::atomic::Ordering::Acquire));
        let pending_approvals = self.guard.list_pending_approvals(current_unix_secs())?;
        Ok(json!({
            "cursor": cursor,
            "nodes": nodes,
            "edges": edges,
            "pending_approvals": pending_approvals,
            "watch_cursor": watch_cursor,
        }))
    }

    fn handle_graph_snapshot(&self, id: Value, params: Value) -> JsonRpcResponse {
        let include_ended = params
            .get("include_ended")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match self.graph_snapshot_payload_with_options(include_ended) {
            Ok(payload) => JsonRpcResponse::ok(id, payload),
            Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err)),
        }
    }

    fn cache_session_act_receipt(&self, receipt: SessionActReceipt) {
        if let Ok(mut guard) = self.session_action_dedupe.lock() {
            let (map, order) = &mut *guard;
            if !map.contains_key(&receipt.idempotency_key) {
                order.push_back(receipt.idempotency_key.clone());
                while order.len() > MAX_SESSION_ACTION_DEDUPE {
                    if let Some(old) = order.pop_front() {
                        map.remove(&old);
                    }
                }
            }
            map.insert(receipt.idempotency_key.clone(), receipt);
        }
    }

    async fn handle_session_act_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        let Ok(req) = serde_json::from_value::<SessionActRequest>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "expected { session_id, idempotency_key, action, payload? }",
                ),
            );
        };
        let action = req.action.trim().to_ascii_lowercase();
        let allowed = matches!(
            action.as_str(),
            "steer" | "approve" | "deny" | "select_option" | "interrupt" | "stop"
        );
        if !allowed {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    format!("unsupported session.act action '{action}'"),
                ),
            );
        }
        if req.session_id.trim().is_empty() || req.idempotency_key.trim().is_empty() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "session_id and idempotency_key must be non-empty",
                ),
            );
        }

        // Kill Switch fail-closed: only `stop` and `deny` pass while engaged.
        if self.guard.kill_switch.is_engaged() && !matches!(action.as_str(), "stop" | "deny") {
            let receipt = SessionActReceipt {
                session_id: req.session_id,
                idempotency_key: req.idempotency_key,
                action,
                outcome: "rejected_kill_switch".to_owned(),
                detail: Some("kill switch engaged".to_owned()),
                executed_at_ms: now_unix_ms(),
            };
            return JsonRpcResponse::err(
                id,
                JsonRpcError {
                    code: ERR_KILL_SWITCH_ENGAGED,
                    message: "kill switch engaged: only stop/deny allowed".to_owned(),
                    data: serde_json::to_value(receipt).ok(),
                },
            );
        }

        // Idempotent deduplication by `idempotency_key`.
        if let Ok(guard) = self.session_action_dedupe.lock()
            && let Some(prev) = guard.0.get(&req.idempotency_key)
        {
            let mut dup = prev.clone();
            dup.outcome = "duplicate_ignored".to_owned();
            return JsonRpcResponse::ok(id, serde_json::to_value(dup).unwrap_or(Value::Null));
        }

        // Built-in approval resolution if `approval_id` is supplied for approve/deny.
        if matches!(action.as_str(), "approve" | "deny")
            && let Some(approval_id) = req
                .payload
                .get("approval_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let decision = if action == "approve" {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::Deny
            };
            let res = self.guard.submit_decision_with_trust_folder(
                approval_id,
                decision,
                None,
                current_unix_secs(),
            );
            match res {
                Ok(_) => {
                    let receipt = SessionActReceipt {
                        session_id: req.session_id.clone(),
                        idempotency_key: req.idempotency_key.clone(),
                        action,
                        outcome: "executed".to_owned(),
                        detail: Some(format!("approval {approval_id} resolved")),
                        executed_at_ms: now_unix_ms(),
                    };
                    self.emit_graph_event(
                        "approval.resolved",
                        json!({ "approval_id": approval_id, "decision": receipt.action }),
                    );
                    self.cache_session_act_receipt(receipt.clone());
                    return JsonRpcResponse::ok(
                        id,
                        serde_json::to_value(receipt).unwrap_or(Value::Null),
                    );
                }
                Err(err) => {
                    return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, err));
                }
            }
        }

        let handler = self
            .session_action_handler
            .read()
            .ok()
            .and_then(|g| g.clone());
        if let Some(handler) = handler {
            return match handler(SessionActRequest {
                session_id: req.session_id,
                idempotency_key: req.idempotency_key,
                action,
                payload: req.payload,
            })
            .await
            {
                Ok(receipt) => {
                    self.cache_session_act_receipt(receipt.clone());
                    JsonRpcResponse::ok(id, serde_json::to_value(receipt).unwrap_or(Value::Null))
                }
                Err(err) => {
                    JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string()))
                }
            };
        }
        if let Some(reg) = self.session_registry() {
            let Ok(cid) = CanonicalSessionId::parse(&req.session_id) else {
                return JsonRpcResponse::err(
                    id,
                    JsonRpcError::new(ERR_INVALID_PARAMS, "invalid session_id"),
                );
            };
            let op_res = match action.as_str() {
                "steer" => {
                    let text = req
                        .payload
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    reg.send_text(&cid, text, true).await
                }
                "select_option" => {
                    let idx = req
                        .payload
                        .get("option_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    reg.send_text(&cid, &idx.to_string(), true).await
                }
                "interrupt" => reg.interrupt(&cid).await,
                "stop" => reg.kill(&cid, false).await,
                _ => Err(crate::session_kernel::KernelError::Unsupported(format!(
                    "action '{action}' requires approval_id or custom handler"
                ))),
            };
            return match op_res {
                Ok(()) => {
                    let receipt = SessionActReceipt {
                        session_id: cid.to_string(),
                        idempotency_key: req.idempotency_key,
                        action,
                        outcome: "executed".to_owned(),
                        detail: Some("dispatched via session_registry".to_owned()),
                        executed_at_ms: now_unix_ms(),
                    };
                    self.cache_session_act_receipt(receipt.clone());
                    JsonRpcResponse::ok(id, serde_json::to_value(receipt).unwrap_or(Value::Null))
                }
                Err(err) => {
                    JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string()))
                }
            };
        }
        JsonRpcResponse::err(
            id,
            JsonRpcError::new(
                ERR_INTERNAL,
                "session action handler is not configured".to_owned(),
            ),
        )
    }

    /// Record a [`TaskStatusEvent`] into the local SQLite ledger (if configured)
    /// or in-memory ring buffer and wake any `uplift_task` waiters.
    /// Returns `Ok(true)` when newly inserted, `Ok(false)` when deduplicated.
    pub fn publish_local_task_event(&self, ev: TaskStatusEvent) -> Result<bool, String> {
        let inserted = if let Ok(mut ledger_guard) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *ledger_guard
        {
            ledger.append_event(&ev)?
        } else {
            let mut queue = self
                .task_events
                .write()
                .map_err(|_| "task_events poisoned".to_owned())?;
            if queue
                .iter()
                .any(|existing| existing.event_id == ev.event_id)
            {
                return Ok(false);
            }
            while queue.len() >= 256 {
                queue.pop_front();
            }
            queue.push_back(ev.clone());
            true
        };
        if inserted {
            self.task_event_notify.notify_waiters();
            if KernelKind::parse(ev.channel.as_str()).is_some() {
                let summary =
                    if ev.status == mmmux_proto::orchestration::TaskExecutionStatus::Working {
                        None
                    } else {
                        ev.summary.as_deref().map(watch_text)
                    };
                self.publish_graph_history(
                    "session.status_changed",
                    json!({
                        "session_id": watch_text(&ev.task_id), "kernel": ev.channel.as_str(),
                        "exec_status": ev.status.as_str(), "summary": summary,
                    }),
                )?;
            }
        }
        Ok(inserted)
    }

    pub fn set_full_access_enabled(&self, enabled: bool) {
        self.full_access_enabled
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    pub fn full_access_enabled(&self) -> bool {
        self.full_access_enabled
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn record_mcp_activity(&self, is_mutating: bool) {
        let now_ms = now_unix_ms();
        self.mcp_call_seq
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.last_mcp_call_at_ms
            .store(now_ms, std::sync::atomic::Ordering::Release);
        if is_mutating {
            self.mcp_mutation_seq
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.last_mcp_mutation_at_ms
                .store(now_ms, std::sync::atomic::Ordering::Release);
        }
    }

    pub fn push_local_audit_event(&self, ev: mmmux_proto::orchestration::LocalAuditEventV2) {
        self.record_mcp_activity(is_mutating_mcp_audit_event(&ev));
        if let Ok(mut q) = self.local_audit_queue.lock() {
            while q.len() >= 256 {
                q.pop_front();
            }
            q.push_back(ev);
        }
    }

    pub fn drain_local_audit_events(
        &self,
        max: usize,
    ) -> Vec<mmmux_proto::orchestration::LocalAuditEventV2> {
        let mut out = Vec::new();
        if let Ok(mut q) = self.local_audit_queue.lock() {
            for _ in 0..max {
                if let Some(ev) = q.pop_front() {
                    out.push(ev);
                } else {
                    break;
                }
            }
        }
        out
    }

    pub fn checkpoint_event_ledger_wal(&self) {
        if let Ok(ledger_guard) = self.event_ledger.lock()
            && let Some(ref ledger) = *ledger_guard
        {
            ledger.checkpoint_wal_truncate();
        }
    }

    pub fn set_relay_rtt_ms(&self, rtt_ms: Option<u32>) {
        let encoded = rtt_ms.map_or(u64::MAX, u64::from);
        self.last_relay_rtt_ms
            .store(encoded, std::sync::atomic::Ordering::Release);
    }

    pub fn relay_rtt_ms(&self) -> Option<u32> {
        let raw = self
            .last_relay_rtt_ms
            .load(std::sync::atomic::Ordering::Acquire);
        u32::try_from(raw).ok()
    }

    pub fn set_event_ledger_path(&self, path: &Path) -> Result<(), String> {
        let mut ledger = SqliteEventLedger::open(path)?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if let Err(err) = ledger.run_storage_maintenance(now_ms) {
            eprintln!("warn: startup event ledger maintenance failed: {err}");
        }
        {
            let mut p = self
                .event_ledger_path
                .lock()
                .map_err(|_| "event_ledger_path lock poisoned".to_owned())?;
            *p = if path.as_os_str() == ":memory:" {
                None
            } else {
                Some(path.to_path_buf())
            };
        }
        let mut g = self
            .event_ledger
            .lock()
            .map_err(|_| "event_ledger lock poisoned".to_owned())?;
        *g = Some(ledger);
        Ok(())
    }

    pub fn run_event_ledger_maintenance(&self, now_ms: u64) -> Result<bool, String> {
        let path_opt = self
            .event_ledger_path
            .lock()
            .map_err(|_| "event_ledger_path lock poisoned".to_owned())?
            .clone();
        if let Some(path) = path_opt {
            // Open a separate connection so VACUUM/checkpoint never blocks live IPC callers.
            let mut ledger = SqliteEventLedger::open(&path)?;
            return ledger.run_storage_maintenance(now_ms);
        }
        let mut g = self
            .event_ledger
            .lock()
            .map_err(|_| "event_ledger lock poisoned".to_owned())?;
        let Some(ref mut ledger) = *g else {
            return Ok(false);
        };
        ledger.run_storage_maintenance(now_ms)
    }

    pub fn query_local_task_events(
        &self,
        since_seq: u64,
        include_acked: bool,
        task_ids: Option<&[String]>,
        limit: usize,
    ) -> (u64, bool, Vec<TaskStatusEvent>) {
        let clamped_limit = limit.clamp(1, 200);
        let matches_task = |ev: &TaskStatusEvent| {
            task_ids.is_none_or(|ids| {
                ids.is_empty()
                    || ids.iter().any(|id| {
                        Self::task_ids_equivalent(id, &ev.task_id)
                            || Self::task_ids_equivalent(id, &ev.target)
                    })
            })
        };
        let mut events: Vec<TaskStatusEvent> = if let Ok(g) = self.event_ledger.lock()
            && let Some(ref ledger) = *g
        {
            ledger
                .query_matching_since(since_seq, include_acked, clamped_limit + 1, matches_task)
                .unwrap_or_default()
        } else {
            let acked = self
                .acked_task_event_ids
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            self.task_events
                .read()
                .map(|q| {
                    q.iter()
                        .filter(|ev| {
                            ev.local_seq > since_seq
                                && (include_acked || !acked.contains(&ev.event_id))
                                && matches_task(ev)
                        })
                        .take(clamped_limit + 1)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };
        let has_more = events.len() > clamped_limit;
        if has_more {
            events.truncate(clamped_limit);
        }
        let latest_seq = events.last().map(|e| e.local_seq).unwrap_or(since_seq);
        (latest_seq, has_more, events)
    }

    /// Canonical equivalence for `task_wait` / `task_events` task IDs.
    /// Matches `"hc:t2ny"`, `"task_t2ny"`, and `"t2ny"` identically while keeping
    /// distinct kernel namespaces (e.g. `tmux:%0` vs `hc:%0`) separate.
    pub fn task_ids_equivalent(a: &str, b: &str) -> bool {
        let a = a.trim();
        let b = b.trim();
        if a.is_empty() || b.is_empty() {
            return false;
        }
        if a.eq_ignore_ascii_case(b) {
            return true;
        }
        fn strip_hc_or_task_prefix(s: &str) -> &str {
            if let Some(rest) = s.strip_prefix("hc:") {
                rest
            } else if let Some(rest) = s.strip_prefix("task_hc:") {
                rest
            } else if let Some(rest) = s.strip_prefix("task_") {
                rest
            } else {
                s
            }
        }
        let a_has_other_kernel = a.starts_with("tmux:")
            || a.starts_with("rex:")
            || a.starts_with("mm_native:")
            || a.starts_with("cloud:");
        let b_has_other_kernel = b.starts_with("tmux:")
            || b.starts_with("rex:")
            || b.starts_with("mm_native:")
            || b.starts_with("cloud:");
        if a_has_other_kernel || b_has_other_kernel {
            return false;
        }
        strip_hc_or_task_prefix(a).eq_ignore_ascii_case(strip_hc_or_task_prefix(b))
    }

    pub fn max_local_task_seq(&self) -> u64 {
        if let Ok(ledger_guard) = self.event_ledger.lock()
            && let Some(ref ledger) = *ledger_guard
        {
            return ledger.max_local_seq().unwrap_or(0);
        }
        self.task_events
            .read()
            .map(|q| q.iter().map(|e| e.local_seq).max().unwrap_or(0))
            .unwrap_or(0)
    }

    pub fn ack_task_event_ids(&self, event_ids: &[String]) {
        if event_ids.is_empty() {
            return;
        }
        if let Ok(mut ledger_guard) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *ledger_guard
        {
            for id in event_ids {
                let _ = ledger.ack_event(id);
            }
            return;
        }
        if let Ok(mut acked) = self.acked_task_event_ids.write() {
            for id in event_ids {
                acked.insert(id.clone());
            }
        }
    }

    pub fn set_p2p_status(&self, state: P2pMeshState, rtt_ms: Option<f64>) {
        if let Ok(mut g) = self.p2p_state.write() {
            *g = (state, rtt_ms);
        }
    }

    pub fn set_active_region(&self, region: Option<String>) {
        if let Ok(mut g) = self.active_region.write() {
            *g = region;
        }
    }

    pub fn set_computers(&self, next: Vec<ComputerStatus>) {
        if let Ok(mut g) = self.computers.write() {
            *g = next;
        }
    }

    /// Dispatch a single JSON-RPC 2.0 request against daemon state using an
    /// in-process local peer context.
    pub fn handle_request(&self, req: JsonRpcRequest) -> JsonRpcResponse {
        self.handle_request_with_context(req, &IpcPeerContext::local_in_process())
    }

    /// Dispatch a single JSON-RPC 2.0 request against daemon state with an
    /// explicit transport-authenticated [`IpcPeerContext`], supporting async
    /// workspace revocation drain.
    pub async fn handle_request_with_context_async(
        &self,
        req: JsonRpcRequest,
        peer_ctx: &IpcPeerContext,
    ) -> JsonRpcResponse {
        let id = req.id.clone();
        if req.jsonrpc != "2.0" {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_REQUEST, "jsonrpc must be '2.0'"),
            );
        }
        if req.origin.is_some() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_ORIGIN_FORBIDDEN,
                    "browser Origin header/field is forbidden on local IPC",
                ),
            );
        }
        match req.method.as_str() {
            "workspaces.revoke" => {
                return self.handle_workspaces_revoke_async(id, req.params).await;
            }
            "session.act" => return self.handle_session_act_async(id, req.params).await,
            "graph.snapshot" => return self.handle_graph_snapshot_async(id, req.params).await,
            "sessions.list" => return self.handle_sessions_list_async(id, req.params).await,
            "sessions.spawn" => return self.handle_sessions_spawn_async(id, req.params).await,
            "sessions.send" => return self.handle_sessions_send_async(id, req.params).await,
            SESSIONS_TELL_METHOD => {
                return match serde_json::from_value::<SessionTellRequest>(req.params) {
                    Ok(parsed) => match self.sessions_tell(parsed).await {
                        Ok(result) => JsonRpcResponse::ok(id, result),
                        Err(err) => JsonRpcResponse::err(id, err),
                    },
                    Err(_) => JsonRpcResponse::err(
                        id,
                        JsonRpcError::new(ERR_INVALID_PARAMS, "expected tell target and message"),
                    ),
                };
            }
            "sessions.stop" => return self.handle_sessions_stop_async(id, req.params).await,
            "sessions.wait" => return self.handle_sessions_wait_async(id, req.params).await,
            "mcp.jsonrpc" => {
                return self
                    .handle_mcp_jsonrpc_async(id, req.params, peer_ctx)
                    .await;
            }
            _ => {}
        }
        self.handle_request_with_context(req, peer_ctx)
    }

    /// Dispatch a single JSON-RPC 2.0 request against daemon state with an
    /// explicit transport-authenticated [`IpcPeerContext`].
    pub fn handle_request_with_context(
        &self,
        req: JsonRpcRequest,
        peer_ctx: &IpcPeerContext,
    ) -> JsonRpcResponse {
        let id = req.id.clone();
        if req.jsonrpc != "2.0" {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_REQUEST, "jsonrpc must be '2.0'"),
            );
        }
        if req.origin.is_some() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_ORIGIN_FORBIDDEN,
                    "browser Origin header/field is forbidden on local IPC",
                ),
            );
        }

        match req.method.as_str() {
            "daemon.status" => self.handle_daemon_status(id),
            "mesh.observability" => self.handle_mesh_observability(id),
            "mcp.activity" => self.handle_mcp_activity(id),
            "computers.list" => self.handle_computers_list(id),
            "workspaces.add" => self.handle_workspaces_add(id, req.params),
            "workspaces.revoke" => self.handle_workspaces_revoke(id, req.params),
            #[cfg(unix)]
            "tray.trust_folder"
                if peer_ctx.caller_principal
                    == IpcPeerContext::local_in_process().caller_principal =>
            {
                let Some(path) = req.params["path"].as_str() else {
                    return JsonRpcResponse::err(
                        id,
                        JsonRpcError::new(ERR_INVALID_PARAMS, "expected { path: string }"),
                    );
                };
                match self.guard.trust_setup_folder(Path::new(path)) {
                    Ok(folder) => JsonRpcResponse::ok(id, json!({ "folder": folder })),
                    Err(err) => {
                        JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, err))
                    }
                }
            }
            "guard.list_pending" => self.handle_guard_list_pending(id, req.params),
            "guard.list_trusted" => match self.guard.trusted_folders() {
                Ok(folders) => JsonRpcResponse::ok(id, json!({ "folders": folders })),
                Err(err) => {
                    JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string()))
                }
            },
            "guard.revoke_all_trust" => match self.guard.revoke_all_trust() {
                Ok(()) => JsonRpcResponse::ok(id, json!({ "folders": [] })),
                Err(err) => {
                    JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string()))
                }
            },
            "guard.submit_decision" => self.handle_guard_submit_decision(id, req.params),
            "guard.set_kill_switch" => self.handle_guard_set_kill_switch(id, req.params),
            "entitlement.status" => self.handle_entitlement_status(id),
            "pool.dispatch" => self.handle_pool_dispatch(id, req.params, peer_ctx),
            "wake.publish" => self.handle_wake_publish(id, req.params),
            "wake.list" => self.handle_wake_list(id),
            "wake.ack" => self.handle_wake_ack(id, req.params),
            "events.publish" => self.handle_events_publish(id, req.params),
            "events.list" => self.handle_events_list(id, req.params),
            "events.ack" => self.handle_events_ack(id, req.params),
            "graph.snapshot" => self.handle_graph_snapshot(id, req.params),
            "audit.ingest_local" => self.handle_audit_ingest_local(id, req.params),
            other => JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_METHOD_NOT_FOUND, format!("unknown method '{other}'")),
            ),
        }
    }

    async fn handle_mcp_jsonrpc_async(
        &self,
        id: Value,
        params: Value,
        peer_ctx: &IpcPeerContext,
    ) -> JsonRpcResponse {
        let local_same_uid = peer_ctx.authority == IngressAuthority::LocalLoopbackOrIpc
            && (peer_ctx.caller_principal.starts_with("local_uid:")
                || peer_ctx.caller_principal
                    == IpcPeerContext::local_in_process().caller_principal);
        if !local_same_uid {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_ORIGIN_FORBIDDEN,
                    "mcp.jsonrpc requires authenticated same-UID Unix socket peer",
                ),
            );
        }
        let Some(handler) = self
            .local_mcp_handler
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(Arc::clone))
        else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_METHOD_NOT_FOUND,
                    "local MCP handler not attached on resident daemon",
                ),
            );
        };
        let req: LocalMcpDispatchRequest = match serde_json::from_value(params) {
            Ok(v) => v,
            Err(err) => {
                return JsonRpcResponse::err(
                    id,
                    JsonRpcError::new(
                        ERR_INVALID_PARAMS,
                        format!("invalid mcp.jsonrpc params: {err}"),
                    ),
                );
            }
        };
        let response = handler(req).await;
        JsonRpcResponse::ok(id, json!({ "response": response }))
    }

    fn handle_mesh_observability(&self, id: Value) -> JsonRpcResponse {
        let payload = self
            .mesh_observability_provider
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|f| f()))
            .unwrap_or_else(|| {
                json!({
                    "cloud_ingress_path": "wss_relay",
                    "peers": [],
                })
            });
        JsonRpcResponse::ok(id, payload)
    }

    fn handle_daemon_status(&self, id: Value) -> JsonRpcResponse {
        let (p2p_state, p2p_rtt_ms) = self
            .p2p_state
            .read()
            .map(|g| *g)
            .unwrap_or((P2pMeshState::RelayWssActive, None));
        let active_region = self.active_region.read().ok().and_then(|g| g.clone());
        let pending_count = self
            .guard
            .list_pending_approvals(current_unix_secs())
            .map(|v| v.len())
            .unwrap_or(0);
        let workspaces_count = self
            .guard
            .authorized_workspaces
            .lock()
            .map(|v| v.len())
            .unwrap_or(0);
        let (kill_switch_engaged, kill_switch_epoch) = self.guard.kill_switch.snapshot();
        let last_call = self
            .last_mcp_call_at_ms
            .load(std::sync::atomic::Ordering::Acquire);
        let last_mutation = self
            .last_mcp_mutation_at_ms
            .load(std::sync::atomic::Ordering::Acquire);

        JsonRpcResponse::ok(
            id,
            json!({
                "daemon_name": BRAND_DAEMON,
                "daemon_instance_id": self.daemon_instance_id,
                "version": env!("CARGO_PKG_VERSION"),
                "protocol_version": PROTOCOL_VERSION_V2,
                "kill_switch_engaged": kill_switch_engaged,
                "kill_switch_epoch": kill_switch_epoch.to_string(),
                "full_access_enabled": self.full_access_enabled() && !kill_switch_engaged,
                "relay_rtt_ms": self.relay_rtt_ms(),
                "connect_mode": self.connect_mode,
                "active_p2p_state": p2p_state,
                "p2p_rtt_ms": p2p_rtt_ms,
                "active_region": active_region,
                "pending_approvals_count": pending_count,
                "authorized_workspaces_count": workspaces_count,
                "uptime_ms": self.started_at.elapsed().as_millis() as u64,
                "mcp_call_seq": self.mcp_call_seq.load(std::sync::atomic::Ordering::Acquire),
                "mcp_mutation_seq": self.mcp_mutation_seq.load(std::sync::atomic::Ordering::Acquire),
                "last_mcp_call_at_ms": (last_call > 0).then_some(last_call),
                "last_mcp_mutation_at_ms": (last_mutation > 0).then_some(last_mutation),
            }),
        )
    }

    fn handle_mcp_activity(&self, id: Value) -> JsonRpcResponse {
        let last_call = self
            .last_mcp_call_at_ms
            .load(std::sync::atomic::Ordering::Acquire);
        let last_mutation = self
            .last_mcp_mutation_at_ms
            .load(std::sync::atomic::Ordering::Acquire);
        JsonRpcResponse::ok(
            id,
            json!({
                "daemon_instance_id": self.daemon_instance_id,
                "mcp_call_seq": self.mcp_call_seq.load(std::sync::atomic::Ordering::Acquire),
                "mcp_mutation_seq": self.mcp_mutation_seq.load(std::sync::atomic::Ordering::Acquire),
                "last_mcp_call_at_ms": (last_call > 0).then_some(last_call),
                "last_mcp_mutation_at_ms": (last_mutation > 0).then_some(last_mutation),
            }),
        )
    }

    fn handle_computers_list(&self, id: Value) -> JsonRpcResponse {
        let computers = self.computers.read().map(|g| g.clone()).unwrap_or_default();
        JsonRpcResponse::ok(id, json!({ "computers": computers }))
    }

    fn handle_workspaces_add(&self, id: Value, params: Value) -> JsonRpcResponse {
        #[derive(Deserialize)]
        struct Params {
            path: String,
        }
        let Ok(parsed) = serde_json::from_value::<Params>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected { path: string }"),
            );
        };
        let existed = self
            .guard
            .authorized_workspaces
            .lock()
            .map(|w| w.iter().any(|p| p == Path::new(&parsed.path)))
            .unwrap_or(false);
        let canonical = match self.guard.authorize_workspace(Path::new(&parsed.path)) {
            Ok(p) => p,
            Err(reason) => {
                return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, reason));
            }
        };
        self.guard.tier3.changed();
        let Ok(workspaces) = self.guard.authorized_workspaces.lock() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "poisoned workspaces lock"),
            );
        };
        let list: Vec<String> = workspaces
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        JsonRpcResponse::ok(
            id,
            json!({
                "added": !existed,
                "canonical_path": canonical.to_string_lossy(),
                "authorized_workspaces": list,
            }),
        )
    }

    async fn handle_workspaces_revoke_async(&self, id: Value, params: Value) -> JsonRpcResponse {
        #[derive(Deserialize)]
        struct Params {
            path: String,
        }
        let Ok(parsed) = serde_json::from_value::<Params>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected { path: string }"),
            );
        };
        let custom_handler = self
            .workspace_revocation_handler
            .read()
            .ok()
            .and_then(|g| g.clone());
        let revoke_res = if let Some(handler) = custom_handler {
            handler(Path::new(&parsed.path)).await
        } else {
            self.guard
                .begin_revoke_workspace_and_drain(
                    Path::new(&parsed.path),
                    std::time::Duration::from_secs(5),
                )
                .await
        };
        match revoke_res {
            Ok(removed) => JsonRpcResponse::ok(
                id,
                json!({
                    "revoked": removed.is_some(),
                    "revoked_path": removed.map(|p| p.to_string_lossy().into_owned()),
                }),
            ),
            Err(reason) => {
                JsonRpcResponse::err(id, JsonRpcError::new(ERR_REVOCATION_INCOMPLETE, reason))
            }
        }
    }

    fn handle_workspaces_revoke(&self, id: Value, params: Value) -> JsonRpcResponse {
        #[derive(Deserialize)]
        struct Params {
            path: String,
        }
        let Ok(parsed) = serde_json::from_value::<Params>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected { path: string }"),
            );
        };
        if self
            .workspace_revocation_handler
            .read()
            .ok()
            .is_some_and(|g| g.is_some())
        {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_REVOCATION_INCOMPLETE,
                    "synchronous workspaces.revoke cannot drain active async processes; use async IPC",
                ),
            );
        }
        match self.guard.revoke_workspace(Path::new(&parsed.path)) {
            Ok(removed) => JsonRpcResponse::ok(
                id,
                json!({
                    "revoked": removed.is_some(),
                    "revoked_path": removed.map(|p| p.to_string_lossy().into_owned()),
                }),
            ),
            Err(reason) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, reason)),
        }
    }

    fn handle_guard_list_pending(&self, id: Value, params: Value) -> JsonRpcResponse {
        let now_unix = params
            .get("now_unix")
            .and_then(Value::as_u64)
            .unwrap_or_else(current_unix_secs);
        match self.guard.list_pending_approvals(now_unix) {
            Ok(pending) => JsonRpcResponse::ok(id, json!({ "pending": pending })),
            Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err)),
        }
    }

    fn handle_guard_submit_decision(&self, id: Value, params: Value) -> JsonRpcResponse {
        #[derive(Deserialize)]
        struct Params {
            approval_id: String,
            decision: ApprovalDecision,
            now_unix: Option<u64>,
            trust_folder_path: Option<String>,
            daemon_instance_id: Option<String>,
        }
        let Ok(parsed) = serde_json::from_value::<Params>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "expected { approval_id, decision: AllowOnce | TrustFolderSession | Deny }",
                ),
            );
        };
        if parsed
            .daemon_instance_id
            .as_deref()
            .is_some_and(|instance| instance != self.daemon_instance_id)
        {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    "approval belongs to a previous daemon instance",
                ),
            );
        }
        let now_unix = parsed.now_unix.unwrap_or_else(current_unix_secs);
        let trusted_folder = match self.guard.submit_decision_with_trust_folder(
            &parsed.approval_id,
            parsed.decision,
            parsed.trust_folder_path.as_deref(),
            now_unix,
        ) {
            Ok(folder) => folder.map(|p| p.to_string_lossy().into_owned()),
            Err(err) => {
                return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, err));
            }
        };

        JsonRpcResponse::ok(
            id,
            json!({
                "approval_id": parsed.approval_id,
                "decision": parsed.decision,
                "accepted": true,
                "trusted_folder": trusted_folder,
            }),
        )
    }

    fn handle_guard_set_kill_switch(&self, id: Value, params: Value) -> JsonRpcResponse {
        #[derive(Deserialize)]
        struct Params {
            engaged: bool,
            #[serde(default)]
            mutation_id: Option<String>,
        }
        let Ok(parsed) = serde_json::from_value::<Params>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected { engaged: bool }"),
            );
        };
        let (engaged, epoch) = self.guard.kill_switch.set(parsed.engaged);
        JsonRpcResponse::ok(
            id,
            json!({
                "engaged": engaged,
                "kill_switch_engaged": engaged,
                "daemon_instance_id": self.daemon_instance_id,
                "kill_switch_epoch": epoch.to_string(),
                "mutation_id": parsed.mutation_id,
            }),
        )
    }

    fn handle_entitlement_status(&self, id: Value) -> JsonRpcResponse {
        let Ok(ticket) = self.entitlement.read() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "poisoned entitlement lock"),
            );
        };
        JsonRpcResponse::ok(
            id,
            json!({
                "jti": ticket.jti,
                "tenant_id": ticket.tenant_id,
                "tier": ticket.tier,
                "max_devices": ticket.max_devices,
                "device_rank": ticket.device_rank,
                "capabilities": ticket.capabilities,
                "exp": ticket.exp,
                "offline_grace_until": ticket.offline_grace_until,
            }),
        )
    }

    fn handle_pool_dispatch(
        &self,
        id: Value,
        params: Value,
        peer_ctx: &IpcPeerContext,
    ) -> JsonRpcResponse {
        if self.guard.kill_switch.is_engaged() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_KILL_SWITCH_ENGAGED,
                    "kill switch engaged: cross-device pool dispatch blocked",
                ),
            );
        }
        if !peer_ctx.authority.allows_secondary_cross_device_hop() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_ORIGIN_FORBIDDEN,
                    "hosted_secondary_hop_forbidden: hosted sessions cannot forward across devices",
                ),
            );
        }
        let Ok(mut req) = serde_json::from_value::<CrossDeviceDispatchRequest>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected CrossDeviceDispatchRequest"),
            );
        };
        let safety = match canonicalize_dispatch_safety(&req) {
            Ok(s) => s,
            Err(reason) => {
                return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, reason));
            }
        };
        req.is_mutating = safety.is_mutating;
        req.required_dedupe_kind = safety.required_dedupe_kind.to_owned();
        if let Some(canon_cid) = safety.business_id.clone() {
            req.client_request_id = canon_cid;
        }
        let canonical_device_id = self
            .computers
            .read()
            .ok()
            .and_then(|list| {
                list.iter()
                    .find(|c| {
                        c.device_id == req.target_device_or_alias
                            || c.name == req.target_device_or_alias
                    })
                    .map(|c| c.device_id.clone())
            })
            .unwrap_or_else(|| req.target_device_or_alias.clone());

        let started = Instant::now();
        let now = current_unix_secs();
        let digest = dispatch_request_digest_b64(&req.method, &req.payload);
        let mut inflight_guard = if req.is_mutating {
            let dedupe_key = match SharedDedupeKey::try_new(
                &peer_ctx.tenant_id,
                &peer_ctx.caller_principal,
                &canonical_device_id,
                &safety.canonical_tool_name,
                &req.client_request_id,
            ) {
                Ok(k) => k,
                Err(msg) => {
                    return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, msg));
                }
            };
            match self
                .mutation_dedupe
                .begin_or_lookup_key(&dedupe_key, &digest, now)
            {
                SharedDedupeLookup::Proceed => Some(OwnedInFlightDedupeGuard::new(
                    Arc::clone(&self.mutation_dedupe),
                    dedupe_key,
                )),
                SharedDedupeLookup::ReplayCached(cached) => {
                    let outcome_val = if cached.get("Delivered").is_some() {
                        cached
                    } else {
                        serde_json::to_value(CrossDeviceOutcome::Delivered {
                            route: DirectRoute::ManagedCloudRelay,
                            result: cached,
                        })
                        .unwrap_or(Value::Null)
                    };
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "outcome": outcome_val,
                            "dedupe_replayed": true,
                            "elapsed_us": started.elapsed().as_micros() as u64,
                        }),
                    );
                }
                SharedDedupeLookup::InFlightDuplicate => {
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "outcome": CrossDeviceOutcome::InFlightDuplicate {
                                route: DirectRoute::ManagedCloudRelay,
                                reason: format!("request '{}' already in-flight", req.client_request_id),
                            },
                            "elapsed_us": started.elapsed().as_micros() as u64,
                        }),
                    );
                }
                SharedDedupeLookup::UnknownPostSend(reason) => {
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "outcome": CrossDeviceOutcome::PostSendUnknownFailClosed {
                                route: DirectRoute::ManagedCloudRelay,
                                reason,
                            },
                            "elapsed_us": started.elapsed().as_micros() as u64,
                        }),
                    );
                }
                SharedDedupeLookup::Conflict(msg) => {
                    return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, msg));
                }
                SharedDedupeLookup::CapacityExhausted => {
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "outcome": CrossDeviceOutcome::DedupeCapacityExhausted {
                                route: DirectRoute::ManagedCloudRelay,
                                reason: "shared mutation dedupe registry full of unexpired entries".to_owned(),
                            },
                            "elapsed_us": started.elapsed().as_micros() as u64,
                        }),
                    );
                }
            }
        } else {
            None
        };

        if let Some(g) = inflight_guard.as_mut() {
            g.mark_side_effect_started();
        }
        let outcome = dispatch_with_authority(self.pool.as_ref(), &req, &peer_ctx.authority);
        if let Some(guard) = inflight_guard {
            let done_now = current_unix_secs();
            match &outcome {
                CrossDeviceOutcome::Delivered { .. } => {
                    guard.complete(
                        serde_json::to_value(&outcome).unwrap_or(Value::Null),
                        done_now,
                    );
                }
                CrossDeviceOutcome::PostSendUnknownFailClosed { reason, .. } => {
                    guard.mark_post_send_unknown(reason.clone(), done_now);
                }
                CrossDeviceOutcome::NotDelivered { .. }
                | CrossDeviceOutcome::InFlightDuplicate { .. }
                | CrossDeviceOutcome::DedupeCapacityExhausted { .. } => {
                    guard.abort_pre_send();
                }
            }
        }
        let elapsed_us = started.elapsed().as_micros() as u64;
        JsonRpcResponse::ok(
            id,
            json!({
                "outcome": outcome,
                "elapsed_us": elapsed_us,
            }),
        )
    }

    fn handle_wake_publish(&self, id: Value, params: Value) -> JsonRpcResponse {
        if self.guard.kill_switch.is_engaged() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_KILL_SWITCH_ENGAGED,
                    "kill switch engaged: wake publish blocked",
                ),
            );
        }
        let Ok(ev) = serde_json::from_value::<WakeEvent>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "expected WakeEvent payload"),
            );
        };
        if let Err(err) = ev.validate() {
            return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, err));
        }
        let Ok(mut seen) = self.seen_wake_event_ids.write() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "wake seen lock poisoned"),
            );
        };
        if seen.contains(&ev.event_id) {
            return JsonRpcResponse::ok(
                id,
                json!({
                    "accepted": true,
                    "deduped": true,
                    "event_id": ev.event_id,
                    "compact_receipt": ev.format_compact_receipt(),
                }),
            );
        }
        if let Ok(mut order) = self.seen_wake_event_order.write() {
            while seen.len() >= 512 {
                if let Some(oldest) = order.pop_front() {
                    seen.remove(&oldest);
                } else {
                    break;
                }
            }
            order.push_back(ev.event_id.clone());
        }
        seen.insert(ev.event_id.clone());
        drop(seen);

        let compact_receipt = ev.format_compact_receipt();
        let event_id = ev.event_id.clone();
        let session = CanonicalSessionId::parse(&ev.pane_id).ok();
        let _ = self.publish_graph_history("wakeup.summary", json!({
            "session_id": session.as_ref().map(|s| watch_text(s.as_str())),
            "kernel": session.as_ref().and_then(CanonicalSessionId::kernel).map(KernelKind::as_str),
            "outcome": ev.outcome,
            "summary": watch_text(&ev.compact_summary),
        }));
        if let Ok(mut queue) = self.wake_events.write() {
            while queue.len() >= 64 {
                queue.pop_front();
            }
            queue.push_back(ev);
        }
        JsonRpcResponse::ok(
            id,
            json!({
                "accepted": true,
                "deduped": false,
                "event_id": event_id,
                "compact_receipt": compact_receipt,
            }),
        )
    }

    fn handle_wake_list(&self, id: Value) -> JsonRpcResponse {
        let acked = self
            .acked_wake_event_ids
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let events: Vec<Value> = self
            .wake_events
            .read()
            .map(|q| {
                q.iter()
                    .filter(|ev| !acked.contains(&ev.event_id))
                    .map(|ev| {
                        json!({
                            "event_id": ev.event_id,
                            "run_id": ev.run_id,
                            "task_id": ev.task_id,
                            "dispatch_id": ev.dispatch_id,
                            "pane_id": ev.pane_id,
                            "device_id": ev.device_id,
                            "outcome": ev.outcome,
                            "artifact_head_sha": ev.artifact_head_sha,
                            "compact_summary": ev.compact_summary,
                            "decision_gate": ev.decision_gate,
                            "created_at_ms": ev.created_at_ms,
                            "compact_receipt": ev.format_compact_receipt(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        JsonRpcResponse::ok(id, json!({ "events": events }))
    }

    fn handle_wake_ack(&self, id: Value, params: Value) -> JsonRpcResponse {
        let event_id = params
            .get("event_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if event_id.is_empty() || event_id.len() > 128 {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "event_id must be 1..=128 chars"),
            );
        }
        let Ok(mut acked) = self.acked_wake_event_ids.write() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "wake ack lock poisoned"),
            );
        };
        let first_ack = acked.insert(event_id.to_owned());
        JsonRpcResponse::ok(
            id,
            json!({
                "ok": true,
                "event_id": event_id,
                "action_id": format!("tray_ack_{}", event_id),
                "deduped": !first_ack,
            }),
        )
    }

    fn handle_events_publish(&self, id: Value, params: Value) -> JsonRpcResponse {
        if self.guard.kill_switch.is_engaged() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(
                    ERR_KILL_SWITCH_ENGAGED,
                    "kill switch engaged: refusing events.publish",
                ),
            );
        }
        let Ok(mut ev) = serde_json::from_value::<TaskStatusEvent>(params) else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "invalid TaskStatusEvent payload"),
            );
        };
        if ev.payload_mode
            == mmmux_proto::orchestration::TaskEventPayloadMode::CompactSummaryRedacted
            && let Some(raw) = ev.summary.as_deref()
            && !raw.trim().is_empty()
        {
            let (redacted, sha256) = crate::secret_redactor::redact_and_truncate_summary(raw);
            ev.summary = Some(redacted);
            ev.summary_sha256 = Some(sha256);
        } else {
            ev.summary_sha256 = None;
        }
        if let Err(reason) = ev.validate() {
            return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, reason));
        }
        if let Ok(mut ledger_guard) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *ledger_guard
        {
            match ledger.append_event(&ev) {
                Ok(inserted) => {
                    if inserted {
                        self.task_event_notify.notify_waiters();
                    }
                    return JsonRpcResponse::ok(
                        id,
                        json!({ "accepted": true, "deduped": !inserted, "event_id": ev.event_id, "local_seq": ev.local_seq }),
                    );
                }
                Err(err) => {
                    return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err));
                }
            }
        }
        let Ok(mut queue) = self.task_events.write() else {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INTERNAL, "task_events poisoned"),
            );
        };
        if queue
            .iter()
            .any(|existing| existing.event_id == ev.event_id)
        {
            return JsonRpcResponse::ok(
                id,
                json!({ "accepted": true, "deduped": true, "event_id": ev.event_id, "local_seq": ev.local_seq }),
            );
        }
        while queue.len() >= 256 {
            queue.pop_front();
        }
        let event_id = ev.event_id.clone();
        let local_seq = ev.local_seq;
        queue.push_back(ev);
        self.task_event_notify.notify_waiters();
        JsonRpcResponse::ok(
            id,
            json!({ "accepted": true, "deduped": false, "event_id": event_id, "local_seq": local_seq }),
        )
    }

    fn handle_events_list(&self, id: Value, params: Value) -> JsonRpcResponse {
        if params["stream"] == "graph" {
            let since = params["since_seq"].as_u64().unwrap_or_default();
            return match self.query_graph_history(since, 201) {
                Ok(mut events) => {
                    let has_more = events.len() > 200;
                    events.truncate(200);
                    let latest = events.last().map_or(since, |ev| ev.cursor);
                    JsonRpcResponse::ok(
                        id,
                        json!({ "latest_seq": latest, "has_more": has_more, "events": events }),
                    )
                }
                Err(err) => JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err)),
            };
        }
        let since_seq = params.get("since_seq").and_then(Value::as_u64).unwrap_or(0);
        let include_acked = params
            .get("include_acked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (latest_seq, has_more, events) =
            self.query_local_task_events(since_seq, include_acked, None, 200);
        JsonRpcResponse::ok(
            id,
            json!({ "latest_seq": latest_seq, "has_more": has_more, "events": events }),
        )
    }

    fn handle_events_ack(&self, id: Value, params: Value) -> JsonRpcResponse {
        let event_id = params
            .get("event_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if event_id.is_empty() {
            return JsonRpcResponse::err(
                id,
                JsonRpcError::new(ERR_INVALID_PARAMS, "event_id is required"),
            );
        }
        if let Ok(mut ledger_guard) = self.event_ledger.lock()
            && let Some(ref mut ledger) = *ledger_guard
        {
            return match ledger.ack_event(event_id) {
                Ok(acked) => {
                    JsonRpcResponse::ok(id, json!({ "acked": acked, "event_id": event_id }))
                }
                Err(err) => {
                    JsonRpcResponse::err(id, JsonRpcError::new(ERR_INTERNAL, err.to_string()))
                }
            };
        }
        let ok = if let Ok(mut acked) = self.acked_task_event_ids.write() {
            acked.insert(event_id.to_owned());
            true
        } else {
            false
        };
        JsonRpcResponse::ok(id, json!({ "acked": ok, "event_id": event_id }))
    }

    fn handle_audit_ingest_local(&self, id: Value, params: Value) -> JsonRpcResponse {
        let uplift: mmmux_proto::orchestration::DeviceAuditUpliftV2 =
            match serde_json::from_value(params) {
                Ok(u) => u,
                Err(err) => {
                    return JsonRpcResponse::err(
                        id,
                        JsonRpcError::new(
                            ERR_INVALID_PARAMS,
                            format!("invalid audit.ingest_local params: {err}"),
                        ),
                    );
                }
            };
        if let Err(err) = uplift.validate() {
            return JsonRpcResponse::err(id, JsonRpcError::new(ERR_INVALID_PARAMS, err));
        }
        let count = uplift.events.len();
        for ev in uplift.events {
            self.push_local_audit_event(ev);
        }
        JsonRpcResponse::ok(id, json!({ "ingested": count }))
    }
}

fn has_case_insensitive_origin_key(raw: &Value) -> bool {
    raw.as_object()
        .is_some_and(|obj| obj.keys().any(|k| k.eq_ignore_ascii_case("origin")))
}

async fn parse_and_dispatch_raw_jsonrpc_async(
    state: &DaemonIpcState,
    trimmed: &str,
    peer_ctx: &IpcPeerContext,
) -> JsonRpcResponse {
    match serde_json::from_str::<Value>(trimmed) {
        Ok(raw_val) => {
            if has_case_insensitive_origin_key(&raw_val) {
                let id = raw_val.get("id").cloned().unwrap_or(Value::Null);
                return JsonRpcResponse::err(
                    id,
                    JsonRpcError::new(
                        ERR_ORIGIN_FORBIDDEN,
                        "browser Origin header/field is forbidden on local IPC",
                    ),
                );
            }
            match serde_json::from_value::<JsonRpcRequest>(raw_val) {
                Ok(req) => state.handle_request_with_context_async(req, peer_ctx).await,
                Err(err) => JsonRpcResponse::err(
                    Value::Null,
                    JsonRpcError::new(ERR_PARSE, format!("invalid json-rpc request: {err}")),
                ),
            }
        }
        Err(err) => JsonRpcResponse::err(
            Value::Null,
            JsonRpcError::new(ERR_PARSE, format!("invalid json-rpc request: {err}")),
        ),
    }
}

fn parse_and_dispatch_raw_jsonrpc(
    state: &DaemonIpcState,
    trimmed: &str,
    peer_ctx: &IpcPeerContext,
) -> JsonRpcResponse {
    match serde_json::from_str::<Value>(trimmed) {
        Ok(raw_val) => {
            if has_case_insensitive_origin_key(&raw_val) {
                let id = raw_val.get("id").cloned().unwrap_or(Value::Null);
                return JsonRpcResponse::err(
                    id,
                    JsonRpcError::new(
                        ERR_ORIGIN_FORBIDDEN,
                        "browser Origin header/field is forbidden on local IPC",
                    ),
                );
            }
            match serde_json::from_value::<JsonRpcRequest>(raw_val) {
                Ok(req) => state.handle_request_with_context(req, peer_ctx),
                Err(err) => JsonRpcResponse::err(
                    Value::Null,
                    JsonRpcError::new(ERR_PARSE, format!("invalid json-rpc request: {err}")),
                ),
            }
        }
        Err(err) => JsonRpcResponse::err(
            Value::Null,
            JsonRpcError::new(ERR_PARSE, format!("invalid json-rpc request: {err}")),
        ),
    }
}

/// Synchronous NDJSON IPC entrypoint matching `desktop/mmmux-tray`'s
/// `host.call("mmmux_ipc_send_line", ndjsonLine)` contract.
pub fn handle_nsh_ipc_send_line(state: &DaemonIpcState, line: &str) -> Result<String, String> {
    if line.len() > MAX_IPC_LINE_BYTES {
        return Err("frame exceeds MAX_IPC_LINE_BYTES".to_owned());
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty ipc line".to_owned());
    }
    let response =
        parse_and_dispatch_raw_jsonrpc(state, trimmed, &IpcPeerContext::local_in_process());
    let resp_id = response.id.clone();
    let mut out = serde_json::to_string(&response).map_err(|e| format!("encode response: {e}"))?;
    out.push('\n');
    if out.len() > MAX_IPC_LINE_BYTES {
        let cap_err = JsonRpcResponse::err(
            resp_id,
            JsonRpcError::new(ERR_INTERNAL, "ipc response exceeds MAX_IPC_LINE_BYTES"),
        );
        out = serde_json::to_string(&cap_err).map_err(|e| format!("encode response: {e}"))?;
        out.push('\n');
    }
    Ok(out)
}

/// Active IPC listener bound to either a Unix domain socket or loopback TCP.
pub enum IpcListener {
    #[cfg(unix)]
    Unix {
        path: PathBuf,
        listener: UnixListener,
    },
    LoopbackTcp {
        addr: SocketAddr,
        listener: TcpListener,
    },
}

/// Local IPC server serving newline-delimited JSON-RPC 2.0 requests.
pub struct IpcServer {
    listener: IpcListener,
    state: Arc<DaemonIpcState>,
}

/// Handle for shutting down a running [`IpcServer`].
pub struct IpcServerHandle {
    shutdown_tx: watch::Sender<bool>,
    join_handle: JoinHandle<()>,
    unix_path: Option<PathBuf>,
    tcp_addr: Option<SocketAddr>,
}

impl IpcServerHandle {
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp_addr
    }

    pub fn unix_path(&self) -> Option<&Path> {
        self.unix_path.as_deref()
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join_handle.await;
        if let Some(path) = self.unix_path {
            let _ = fs::remove_file(path);
        }
    }
}

impl IpcServer {
    /// Bind a Unix domain socket listener with `0o600` permissions.
    /// Probes any existing path before unlinking so non-sockets and live
    /// daemons are never clobbered.
    #[cfg(unix)]
    pub async fn bind_unix(
        path: impl AsRef<Path>,
        state: Arc<DaemonIpcState>,
    ) -> Result<Self, String> {
        use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};

        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create socket parent {}: {e}", parent.display()))?;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    return Err(format!(
                        "refusing to unlink non-socket path {}",
                        path.display()
                    ));
                }
                if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                    return Err(format!("ipc socket already active at {}", path.display()));
                }
                fs::remove_file(&path)
                    .map_err(|e| format!("remove stale socket {}: {e}", path.display()))?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("stat socket {}: {err}", path.display())),
        }
        let listener =
            UnixListener::bind(&path).map_err(|e| format!("bind {}: {e}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 {}: {e}", path.display()))?;

        Ok(Self {
            listener: IpcListener::Unix { path, listener },
            state,
        })
    }

    /// Bind a loopback-only TCP listener (strictly rejects non-loopback addresses
    /// and enforces no-`Origin` header checking against browser CSRF).
    pub async fn bind_loopback_tcp(
        addr: SocketAddr,
        state: Arc<DaemonIpcState>,
    ) -> Result<Self, String> {
        if !addr.ip().is_loopback() {
            return Err(format!(
                "refusing non-loopback TCP IPC bind address {}; only loopback is allowed",
                addr.ip()
            ));
        }
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("bind loopback {addr}: {e}"))?;
        let bound = listener
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?;
        Ok(Self {
            listener: IpcListener::LoopbackTcp {
                addr: bound,
                listener,
            },
            state,
        })
    }

    /// Spawn the accept loop on the Tokio runtime.
    pub fn spawn(self) -> IpcServerHandle {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let state = self.state;
        let (join_handle, unix_path, tcp_addr) = match self.listener {
            #[cfg(unix)]
            IpcListener::Unix { path, listener } => {
                let handle = tokio::spawn(async move {
                    let registry = state.session_registry();
                    let native = registry.as_ref().map(|reg| reg.mm_native());
                    let mut native_events = match &native {
                        Some(kernel) => kernel.subscribe_events().await.ok(),
                        None => None,
                    };
                    loop {
                        tokio::select! {
                            event = async { native_events.as_mut().expect("enabled receiver").recv().await }, if native_events.is_some() => {
                                let kernel = native.as_ref().expect("receiver has a kernel");
                                let device_id = registry.as_ref().expect("receiver has a registry").device_id();
                                let snapshot = match event {
                                    Ok(KernelEvent::SessionUpserted { session }) => kernel.get_snapshot(&session.session_id),
                                    Ok(KernelEvent::SessionStatusChanged { session_id, .. } | KernelEvent::SessionEnded { session_id, .. }) => kernel.get_snapshot(&session_id),
                                    Ok(KernelEvent::EdgeUpserted { .. }) => None,
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                        if let Ok(sessions) = kernel.list_sessions().await {
                                            for snap in sessions {
                                                let _ = state.upsert_graph_node(snapshot_to_node_record(device_id, &snap));
                                            }
                                        }
                                        None
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                        native_events = None;
                                        None
                                    }
                                };
                                if let Some(snap) = snapshot {
                                    let _ = state.upsert_graph_node(snapshot_to_node_record(device_id, &snap));
                                }
                            }
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                if let Ok((stream, _)) = accepted {
                                    let Ok(cred) = stream.peer_cred() else {
                                        continue;
                                    };
                                    let expected_uid = unsafe { libc::geteuid() };
                                    if cred.uid() != expected_uid {
                                        continue;
                                    }
                                    let peer_ctx = IpcPeerContext::local_unix(cred.uid());
                                    let st = Arc::clone(&state);
                                    tokio::spawn(async move {
                                        let _ = serve_ndjson_stream(stream, st, false, peer_ctx).await;
                                    });
                                }
                            }
                        }
                    }
                });
                (handle, Some(path), None)
            }
            IpcListener::LoopbackTcp { addr, listener } => {
                let handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                if let Ok((stream, _)) = accepted {
                                    let st = Arc::clone(&state);
                                    tokio::spawn(async move {
                                        let _ = serve_ndjson_stream(
                                            stream,
                                            st,
                                            true,
                                            IpcPeerContext::local_loopback(),
                                        )
                                        .await;
                                    });
                                }
                            }
                        }
                    }
                });
                (handle, None, Some(addr))
            }
        };

        IpcServerHandle {
            shutdown_tx,
            join_handle,
            unix_path,
            tcp_addr,
        }
    }
}

fn looks_like_http_request_line(line: &str) -> bool {
    let prefixes = [
        "GET ", "POST ", "PUT ", "DELETE ", "OPTIONS ", "HEAD ", "PATCH ",
    ];
    prefixes.iter().any(|p| line.starts_with(p)) && line.contains("HTTP/")
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut buf = Vec::with_capacity(256);
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("read line: {e}"))?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("utf8: {e}"));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos + 1 > max_bytes {
                return Err("frame exceeds MAX_IPC_LINE_BYTES".to_owned());
            }
            buf.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            return String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("utf8: {e}"));
        }
        if buf.len() + available.len() > max_bytes {
            return Err("frame exceeds MAX_IPC_LINE_BYTES".to_owned());
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

async fn serve_ndjson_stream<S>(
    stream: S,
    state: Arc<DaemonIpcState>,
    enforce_no_origin: bool,
    peer_ctx: IpcPeerContext,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut is_first_line = true;

    let (write_tx, mut write_rx) = mpsc::channel::<Vec<u8>>(128);
    let writer_task = tokio::spawn(async move {
        while let Some(bytes) = write_rx.recv().await {
            if write_half.write_all(&bytes).await.is_err() {
                break;
            }
            if write_half.flush().await.is_err() {
                break;
            }
        }
    });

    let (session_alive_tx, session_alive_rx) = watch::channel(true);
    let mut conn_bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut conn_bytes);
    let mut origin_conn_id = String::with_capacity(4 + 32);
    origin_conn_id.push_str("ipc_");
    for b in conn_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut origin_conn_id, "{b:02x}");
    }
    let (pty_out_tx, mut pty_out_rx) = mpsc::channel::<ControlFrameV2>(128);
    let write_tx_pty = write_tx.clone();
    let connect_mode = state.connect_mode;
    let pty_fwd_task = tokio::spawn(async move {
        while let Some(frame) = pty_out_rx.recv().await {
            if let Ok(encoded) = encode_frame(&frame, connect_mode) {
                let mut line = encoded.into_bytes();
                line.push(b'\n');
                if write_tx_pty.send(line).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut read_res: Result<(), String> = Ok(());
    loop {
        let raw_line = match read_bounded_line(&mut reader, MAX_IPC_LINE_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                read_res = Err(err);
                break;
            }
        };
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if is_first_line && enforce_no_origin && looks_like_http_request_line(trimmed) {
            let mut has_origin = false;
            for _ in 0..64 {
                let Ok(Some(hdr)) = read_bounded_line(&mut reader, 16 * 1024).await else {
                    break;
                };
                let hdr_trimmed = hdr.trim();
                if hdr_trimmed.is_empty() {
                    break;
                }
                if hdr_trimmed.to_ascii_lowercase().starts_with("origin:") {
                    has_origin = true;
                }
            }
            let http_resp = if has_origin {
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"error\":{\"code\":-32003,\"message\":\"browser Origin header forbidden on loopback IPC\"}}\n"
            } else {
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"error\":{\"code\":-32600,\"message\":\"use newline-delimited JSON-RPC over loopback IPC\"}}\n"
            };
            let _ = write_tx.send(http_resp.as_bytes().to_vec()).await;
            break;
        }
        is_first_line = false;

        if !enforce_no_origin
            && let Ok(request) = serde_json::from_str::<Value>(trimmed)
            && request["jsonrpc"] == "2.0"
            && request["method"] == "tray.subscribe"
            && !has_case_insensitive_origin_key(&request)
        {
            read_res =
                stream_tray_snapshots(&state, &mut reader, &write_tx, request["id"].clone()).await;
            break;
        }

        if !enforce_no_origin
            && let Ok(request) = serde_json::from_str::<Value>(trimmed)
            && request["jsonrpc"] == "2.0"
            && request["method"] == "graph.subscribe"
            && !has_case_insensitive_origin_key(&request)
        {
            let since_cursor = request["params"]
                .get("since_cursor")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let filter: GraphSubscribeFilter = request
                .get("params")
                .and_then(|p| p.get("filter"))
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if request["params"]["stream"] == "graph" {
                read_res = stream_graph_history(
                    &state,
                    &mut reader,
                    &write_tx,
                    request["id"].clone(),
                    request["params"]["since_cursor"].as_u64(),
                    filter,
                )
                .await;
                break;
            }
            read_res = stream_graph_events(
                &state,
                &mut reader,
                &write_tx,
                request["id"].clone(),
                since_cursor,
                filter,
            )
            .await;
            break;
        }

        let is_pty_attach_kind = serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| {
                v.get("kind")
                    .and_then(Value::as_str)
                    .map(|k| k == "pty_attach_v2")
            })
            .unwrap_or(false);

        if is_pty_attach_kind {
            match decode_frame(trimmed, state.connect_mode) {
                Ok(ControlFrameV2::PtyAttachV2(pty_frame)) => {
                    let mgr = state.pty_attach.read().ok().and_then(|g| g.clone());
                    if let Some(mgr) = mgr {
                        mgr.handle_inbound_frame_with_origin(
                            pty_frame,
                            peer_ctx.authority.clone(),
                            peer_ctx.caller_principal.clone(),
                            origin_conn_id.clone(),
                            pty_out_tx.clone(),
                            session_alive_rx.clone(),
                        );
                    } else {
                        let _ = pty_out_tx.try_send(ControlFrameV2::PtyAttachV2(
                            PtyAttachFrameV2::Closed {
                                protocol_version: PROTOCOL_VERSION_V2,
                                attach_id: pty_frame.attach_id().to_owned(),
                                code: "pty_attach_unavailable".to_owned(),
                                reason: "pty attach host manager is not configured".to_owned(),
                            },
                        ));
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    let attach_id = serde_json::from_str::<Value>(trimmed)
                        .ok()
                        .and_then(|v| {
                            v.get("attach_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .unwrap_or_else(|| "unknown".to_owned());
                    let _ = pty_out_tx.try_send(ControlFrameV2::PtyAttachV2(
                        PtyAttachFrameV2::Closed {
                            protocol_version: PROTOCOL_VERSION_V2,
                            attach_id,
                            code: err.code.as_str().to_owned(),
                            reason: err.message,
                        },
                    ));
                }
            }
            continue;
        }

        let response = parse_and_dispatch_raw_jsonrpc_async(&state, trimmed, &peer_ctx).await;
        let mut out = serde_json::to_vec(&response).map_err(|e| format!("encode response: {e}"))?;
        out.push(b'\n');
        if write_tx.send(out).await.is_err() {
            break;
        }
    }

    let _ = session_alive_tx.send(false);
    drop(pty_out_tx);
    drop(write_tx);
    let _ = pty_fwd_task.await;
    let _ = writer_task.await;
    read_res
}

fn graph_event_matches_filter(ev: &GraphPushEvent, filter: &GraphSubscribeFilter) -> bool {
    if filter.kernels.is_empty() && filter.states.is_empty() && filter.session_ids.is_empty() {
        return true;
    }
    if !filter.kernels.is_empty()
        && let Some(k) = ev.payload.get("kernel").and_then(Value::as_str)
        && !filter.kernels.iter().any(|want| want == k)
    {
        return false;
    }
    if !filter.states.is_empty() {
        let exec = ev.payload.get("exec_status").and_then(Value::as_str);
        let lc = ev.payload.get("lifecycle_state").and_then(Value::as_str);
        if exec.is_some() || lc.is_some() {
            let matched = filter
                .states
                .iter()
                .any(|s| exec == Some(s.as_str()) || lc == Some(s.as_str()));
            if !matched {
                return false;
            }
        }
    }
    if !filter.session_ids.is_empty() {
        let sid = ev
            .payload
            .get("session_id")
            .or_else(|| ev.payload.get("to_session_id"))
            .or_else(|| ev.payload.get("to_node_id"))
            .and_then(Value::as_str);
        if let Some(s) = sid
            && !filter.session_ids.iter().any(|want| want == s)
        {
            return false;
        }
    }
    true
}

fn watch_text(raw: &str) -> String {
    crate::secret_redactor::redact_and_truncate_summary(raw)
        .0
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn history_event_matches(ev: &GraphPushEvent, filter: &GraphSubscribeFilter) -> bool {
    let kernel_matches = filter.kernels.is_empty()
        || filter
            .kernels
            .iter()
            .any(|want| ev.payload["kernel"] == *want);
    let session_matches = filter.session_ids.is_empty()
        || filter.session_ids.iter().any(|want| {
            ["session_id", "from_session_id", "to_session_id"]
                .iter()
                .any(|key| ev.payload[*key] == *want)
        });
    let state_matches = filter.states.is_empty()
        || filter.states.iter().any(|want| {
            ev.payload["exec_status"] == *want || ev.payload["lifecycle_state"] == *want
        });
    kernel_matches && session_matches && state_matches
}

async fn stream_graph_history<R: AsyncBufReadExt + Unpin>(
    state: &DaemonIpcState,
    reader: &mut R,
    writer: &mpsc::Sender<Vec<u8>>,
    id: Value,
    since: Option<u64>,
    filter: GraphSubscribeFilter,
) -> Result<(), String> {
    let mut cursor = match since {
        Some(since) => since,
        None => state.graph_history_cursor()?,
    };
    let stream = async {
        loop {
            let changed = state.graph_history_notify.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let events = state.query_graph_history(cursor, 200)?;
            if events.is_empty() {
                changed.await;
                continue;
            }
            for ev in events {
                cursor = ev.cursor;
                if history_event_matches(&ev, &filter) {
                    let frame = JsonRpcResponse::ok(
                        id.clone(),
                        serde_json::to_value(ev).map_err(|e| e.to_string())?,
                    );
                    let mut line = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
                    line.push(b'\n');
                    if writer.send(line).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    };
    tokio::select! {
        _ = reader.fill_buf() => Ok(()),
        result = stream => result,
    }
}

/// Streaming NDJSON handler for `graph.subscribe`. Replays missed persisted
/// events after `since_cursor` and then pushes live graph events until EOF.
async fn stream_graph_events<R: AsyncBufReadExt + Unpin>(
    state: &DaemonIpcState,
    reader: &mut R,
    writer: &mpsc::Sender<Vec<u8>>,
    id: Value,
    since_cursor: u64,
    filter: GraphSubscribeFilter,
) -> Result<(), String> {
    let mut rx = state.subscribe_graph_events();
    let (_, _, backlog) = state.query_local_task_events(since_cursor, true, None, 200);
    for ev in backlog {
        let push = GraphPushEvent {
            cursor: ev.local_seq,
            event: "session.status_changed".to_owned(),
            payload: serde_json::to_value(&ev).unwrap_or(Value::Null),
        };
        if !graph_event_matches_filter(&push, &filter) {
            continue;
        }
        let frame = JsonRpcResponse::ok(
            id.clone(),
            serde_json::to_value(&push).unwrap_or(Value::Null),
        );
        let mut line = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
        line.push(b'\n');
        if writer.send(line).await.is_err() {
            return Ok(());
        }
    }
    loop {
        tokio::select! {
            _ = reader.fill_buf() => return Ok(()),
            recv = rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if ev.cursor <= since_cursor || !graph_event_matches_filter(&ev, &filter) {
                            continue;
                        }
                        let frame = JsonRpcResponse::ok(
                            id.clone(),
                            serde_json::to_value(&ev).unwrap_or(Value::Null),
                        );
                        let mut line = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
                        line.push(b'\n');
                        if line.len() > MAX_IPC_LINE_BYTES {
                            continue;
                        }
                        if writer.send(line).await.is_err() {
                            return Ok(());
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
}

/// A dedicated authenticated socket streams changes. EOF cancels the subscription.
async fn stream_tray_snapshots<R: AsyncBufReadExt + Unpin>(
    state: &DaemonIpcState,
    reader: &mut R,
    writer: &mpsc::Sender<Vec<u8>>,
    id: Value,
) -> Result<(), String> {
    let mut approvals = state.guard.tier3.subscribe();
    let mut kill_switch = state.guard.kill_switch.subscribe();
    loop {
        let tasks_changed = state.task_event_notify.notified();
        tokio::pin!(tasks_changed);
        tasks_changed.as_mut().enable();
        let now = current_unix_secs();
        let pending = state.guard.list_pending_approvals(now)?;
        let expiry = pending.iter().map(|p| p.expires_at_unix).min();
        let folders = state.guard.trusted_folders()?;
        let authorized = state
            .guard
            .authorized_workspaces
            .lock()
            .map_err(|_| "workspaces unavailable")?
            .clone();
        let tasks = if let Some(ledger) = state
            .event_ledger
            .lock()
            .map_err(|_| "task history unavailable")?
            .as_ref()
        {
            let latest = ledger.max_local_seq()?;
            ledger.query_since(latest.saturating_sub(32), 32)?
        } else {
            let queue = state
                .task_events
                .read()
                .map_err(|_| "task history unavailable")?;
            queue
                .iter()
                .skip(queue.len().saturating_sub(32))
                .cloned()
                .collect()
        };
        let snapshot = JsonRpcResponse::ok(
            id.clone(),
            json!({
                "status": state.handle_daemon_status(Value::Null).result,
                "pending": pending,
                "trusted_folders": folders,
                "authorized_folders": authorized,
                "tasks": tasks,
            }),
        );
        let mut line = serde_json::to_vec(&snapshot).map_err(|e| e.to_string())?;
        line.push(b'\n');
        if line.len() > MAX_IPC_LINE_BYTES {
            return Err("tray snapshot exceeds IPC frame budget".to_owned());
        }
        if writer.send(line).await.is_err() {
            return Ok(());
        }
        tokio::select! {
            _ = reader.fill_buf() => return Ok(()),
            _ = approvals.changed() => {},
            _ = kill_switch.changed() => {},
            _ = &mut tasks_changed => {},
            _ = async {
                if let Some(expiry) = expiry {
                    tokio::time::sleep(std::time::Duration::from_secs(expiry.saturating_sub(now) + 1)).await;
                }
            }, if expiry.is_some() => {},
        }
    }
}

/// Async NDJSON JSON-RPC 2.0 client over Unix domain socket or loopback TCP.
pub struct IpcClient {
    reader: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
    next_id: u64,
}

impl IpcClient {
    #[cfg(unix)]
    pub async fn connect_unix(path: impl AsRef<Path>) -> Result<Self, String> {
        Self::try_connect_unix(path.as_ref())
            .await
            .map_err(|e| format!("connect {}: {e}", path.as_ref().display()))
    }

    #[cfg(unix)]
    pub async fn try_connect_unix(path: &Path) -> std::io::Result<Self> {
        let stream = UnixStream::connect(path).await?;
        let (r, w) = tokio::io::split(stream);
        Ok(Self {
            reader: BufReader::new(Box::new(r)),
            writer: Box::new(w),
            next_id: 0,
        })
    }

    pub async fn connect_tcp(addr: SocketAddr) -> Result<Self, String> {
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect {addr}: {e}"))?;
        let (r, w) = tokio::io::split(stream);
        Ok(Self {
            reader: BufReader::new(Box::new(r)),
            writer: Box::new(w),
            next_id: 0,
        })
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<(), JsonRpcError> {
        self.next_id += 1;
        let id = Value::from(self.next_id);
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_owned(),
            id,
            method: method.to_owned(),
            params,
            origin: None,
        };
        let mut line =
            serde_json::to_vec(&req).map_err(|e| JsonRpcError::new(ERR_INTERNAL, e.to_string()))?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .await
            .map_err(|e| JsonRpcError::new(ERR_INTERNAL, e.to_string()))?;
        self.writer
            .flush()
            .await
            .map_err(|e| JsonRpcError::new(ERR_INTERNAL, e.to_string()))?;

        Ok(())
    }

    async fn read_response(&mut self) -> Result<Option<Value>, JsonRpcError> {
        let id = Value::from(self.next_id);
        let Some(raw) = read_bounded_line(&mut self.reader, MAX_IPC_LINE_BYTES)
            .await
            .map_err(|e| JsonRpcError::new(ERR_INTERNAL, e))?
        else {
            return Ok(None);
        };
        let resp: JsonRpcResponse = serde_json::from_str(raw.trim())
            .map_err(|e| JsonRpcError::new(ERR_PARSE, e.to_string()))?;
        if resp.id != id {
            return Err(JsonRpcError::new(
                ERR_INTERNAL,
                format!("mismatched response id: expected {id}, got {}", resp.id),
            ));
        }
        if let Some(err) = resp.error {
            return Err(err);
        }
        resp.result.map(Some).ok_or_else(|| {
            JsonRpcError::new(ERR_INTERNAL, "malformed json-rpc response: missing result")
        })
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, JsonRpcError> {
        self.send_request(method, params).await?;
        self.read_response()
            .await?
            .ok_or_else(|| JsonRpcError::new(ERR_INTERNAL, "ipc server closed connection"))
    }

    pub async fn subscribe_graph_history(
        &mut self,
        since: Option<u64>,
        filter: GraphSubscribeFilter,
    ) -> Result<(), JsonRpcError> {
        self.send_request(
            "graph.subscribe",
            json!({ "stream": "graph", "since_cursor": since, "filter": filter }),
        )
        .await
    }

    pub async fn next_graph_event(&mut self) -> Result<Option<GraphPushEvent>, JsonRpcError> {
        self.read_response()
            .await?
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| JsonRpcError::new(ERR_PARSE, e.to_string()))
    }

    pub async fn daemon_status(&mut self) -> Result<Value, JsonRpcError> {
        self.call("daemon.status", json!({})).await
    }

    pub async fn computers_list(&mut self) -> Result<Value, JsonRpcError> {
        self.call("computers.list", json!({})).await
    }

    pub async fn workspaces_add(&mut self, path: &str) -> Result<Value, JsonRpcError> {
        self.call("workspaces.add", json!({ "path": path })).await
    }

    pub async fn workspaces_revoke(&mut self, path: &str) -> Result<Value, JsonRpcError> {
        self.call("workspaces.revoke", json!({ "path": path }))
            .await
    }

    pub async fn guard_list_pending(
        &mut self,
        now_unix: Option<u64>,
    ) -> Result<Value, JsonRpcError> {
        self.call("guard.list_pending", json!({ "now_unix": now_unix }))
            .await
    }

    pub async fn guard_submit_decision(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        now_unix: Option<u64>,
        trust_folder_path: Option<&str>,
    ) -> Result<Value, JsonRpcError> {
        self.call(
            "guard.submit_decision",
            json!({
                "approval_id": approval_id,
                "decision": decision,
                "now_unix": now_unix,
                "trust_folder_path": trust_folder_path,
            }),
        )
        .await
    }

    pub async fn guard_set_kill_switch(&mut self, engaged: bool) -> Result<Value, JsonRpcError> {
        self.call("guard.set_kill_switch", json!({ "engaged": engaged }))
            .await
    }

    pub async fn entitlement_status(&mut self) -> Result<Value, JsonRpcError> {
        self.call("entitlement.status", json!({})).await
    }

    pub async fn pool_dispatch(
        &mut self,
        req: &CrossDeviceDispatchRequest,
    ) -> Result<Value, JsonRpcError> {
        let params = serde_json::to_value(req)
            .map_err(|e| JsonRpcError::new(ERR_INTERNAL, e.to_string()))?;
        self.call("pool.dispatch", params).await
    }

    pub async fn graph_snapshot(&mut self) -> Result<Value, JsonRpcError> {
        self.call("graph.snapshot", json!({})).await
    }

    pub async fn session_act(&mut self, req: &SessionActRequest) -> Result<Value, JsonRpcError> {
        let params = serde_json::to_value(req)
            .map_err(|e| JsonRpcError::new(ERR_INTERNAL, e.to_string()))?;
        self.call("session.act", params).await
    }

    pub async fn sessions_list(
        &mut self,
        kernel: Option<&str>,
        state: Option<&str>,
    ) -> Result<Value, JsonRpcError> {
        self.sessions_list_with_options(kernel, state, false).await
    }

    pub async fn sessions_list_with_options(
        &mut self,
        kernel: Option<&str>,
        state: Option<&str>,
        include_ended: bool,
    ) -> Result<Value, JsonRpcError> {
        self.call(
            "sessions.list",
            json!({ "kernel": kernel, "state": state, "include_ended": include_ended }),
        )
        .await
    }

    pub async fn sessions_spawn(&mut self, params: Value) -> Result<Value, JsonRpcError> {
        self.call("sessions.spawn", params).await
    }

    pub async fn sessions_send(&mut self, params: Value) -> Result<Value, JsonRpcError> {
        self.call("sessions.send", params).await
    }

    pub async fn sessions_stop(
        &mut self,
        session_id: &str,
        force: bool,
    ) -> Result<Value, JsonRpcError> {
        self.call(
            "sessions.stop",
            json!({ "session_id": session_id, "force": force }),
        )
        .await
    }

    pub async fn sessions_wait(
        &mut self,
        session_id: &str,
        until: &str,
        timeout_sec: u64,
    ) -> Result<Value, JsonRpcError> {
        self.call(
            "sessions.wait",
            json!({
                "session_id": session_id,
                "until": until,
                "timeout_sec": timeout_sec,
            }),
        )
        .await
    }
}

const fn default_true_bool() -> bool {
    true
}

fn default_wait_until() -> String {
    "done".to_owned()
}

const fn default_wait_timeout_sec() -> u64 {
    30
}
