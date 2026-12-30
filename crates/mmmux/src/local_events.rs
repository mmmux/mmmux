//! Local Bot zero-polling SSE event stream (`GET /v2/events/stream`),
//! authenticated session action route (`POST /v2/sessions/{session_id}/action`),
//! and `mm wake-hook` proactive local callback dispatcher.

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use mmmux_core::ipc::{DaemonIpcState, GraphPushEvent, IpcPeerContext, JsonRpcRequest};
use mmmux_core::secret_redactor::redact_and_truncate_summary;
use mmmux_proto::orchestration::{TaskExecutionStatus, TaskStatusEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::io::Write as _;
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Default SSE heartbeat interval (`15s`).
pub const DEFAULT_SSE_HEARTBEAT: Duration = Duration::from_secs(15);
const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DEDUPE_KEYS: usize = 2048;

#[derive(Clone)]
pub struct LocalEventsState {
    pub ipc_state: Arc<DaemonIpcState>,
    pub auth_token: Option<String>,
    pub heartbeat_interval: Duration,
}

impl LocalEventsState {
    pub fn new(ipc_state: Arc<DaemonIpcState>, auth_token: Option<String>) -> Self {
        Self {
            ipc_state,
            auth_token,
            heartbeat_interval: DEFAULT_SSE_HEARTBEAT,
        }
    }
}

/// Build the loopback-only authenticated local events router.
pub fn build_local_events_router(state: LocalEventsState) -> Router {
    Router::new()
        .route("/v2/events/stream", get(sse_events_stream_handler))
        .route(
            "/v2/sessions/{session_id}/action",
            post(session_action_handler),
        )
        .with_state(state)
}

#[derive(Debug, Default, Deserialize)]
struct StreamQuery {
    since_cursor: Option<u64>,
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        let addr = &rest[..end];
        let after = &rest[end + 1..];
        let port_ok = after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        return addr == "::1" && port_ok;
    }
    let host_only = match trimmed.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => trimmed,
    };
    host_only.eq_ignore_ascii_case("localhost") || host_only == "127.0.0.1"
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn authorize_loopback_request(
    headers: &HeaderMap,
    state: &LocalEventsState,
) -> Result<(), Box<Response>> {
    let host_ok = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_loopback_host);
    if !host_ok {
        return Err(Box::new((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "code": "forbidden_host", "message": "non-loopback Host rejected" })),
        )
            .into_response()));
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(Box::new((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "code": "forbidden_origin", "message": "browser Origin rejected" })),
        )
            .into_response()));
    }
    let expected = state
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Box::new(
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "code": "unauthorized", "message": "daemon auth_token not configured" })),
                )
                    .into_response(),
            )
        })?;
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    if !provided.is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected.as_bytes())) {
        return Err(Box::new((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "code": "unauthorized", "message": "invalid or missing Bearer token" })),
        )
            .into_response()));
    }
    Ok(())
}

fn format_sse_event(seq: u64, event: &str, data: &Value) -> String {
    let json_text = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_owned());
    format!("id: {seq}\nevent: {event}\ndata: {json_text}\n\n")
}

struct SseStreamState {
    ipc: Arc<DaemonIpcState>,
    graph_rx: tokio::sync::broadcast::Receiver<GraphPushEvent>,
    cursor: u64,
    initialized: bool,
    heartbeat_interval: Duration,
    pending: VecDeque<String>,
}

async fn sse_events_stream_handler(
    State(state): State<LocalEventsState>,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Response {
    if let Err(resp) = authorize_loopback_request(&headers, &state) {
        return *resp;
    }

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(query.since_cursor)
        .unwrap_or(0);

    let graph_rx = state.ipc_state.subscribe_graph_events();
    let initial_state = SseStreamState {
        ipc: Arc::clone(&state.ipc_state),
        graph_rx,
        cursor: last_event_id,
        initialized: false,
        heartbeat_interval: state.heartbeat_interval,
        pending: VecDeque::new(),
    };

    let stream = futures_util::stream::unfold(initial_state, |mut st| async move {
        loop {
            if let Some(chunk) = st.pending.pop_front() {
                return Some((Ok::<Bytes, std::io::Error>(Bytes::from(chunk)), st));
            }
            if !st.initialized {
                st.initialized = true;
                st.pending.push_back("retry: 2000\n\n".to_owned());
                // Replay persisted task events after `Last-Event-ID` from SQLite WAL.
                let (_, _, task_backlog) =
                    st.ipc.query_local_task_events(st.cursor, true, None, 200);
                for ev in task_backlog {
                    if ev.local_seq > st.cursor {
                        st.cursor = ev.local_seq;
                    }
                    let data = serde_json::to_value(&ev).unwrap_or(Value::Null);
                    st.pending.push_back(format_sse_event(
                        ev.local_seq,
                        "task.status_changed",
                        &data,
                    ));
                }
                // Replay persisted `session_comms` after `Last-Event-ID` if ledger is attached.
                let comms_backlog = if let Ok(lg) = st.ipc.event_ledger.lock()
                    && let Some(ref ledger) = *lg
                {
                    ledger
                        .query_session_comms_since(st.cursor, 200)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                for comm in comms_backlog {
                    if comm.local_seq > st.cursor {
                        st.cursor = comm.local_seq;
                    }
                    let data = serde_json::to_value(&comm).unwrap_or(Value::Null);
                    st.pending.push_back(format_sse_event(
                        comm.local_seq,
                        "comm.dispatched",
                        &data,
                    ));
                }
                continue;
            }

            let notify = st.ipc.task_event_notify.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();

            tokio::select! {
                _ = &mut notify => {
                    let (_, _, events) = st.ipc.query_local_task_events(st.cursor, true, None, 200);
                    for ev in events {
                        if ev.local_seq > st.cursor {
                            st.cursor = ev.local_seq;
                        }
                        let data = serde_json::to_value(&ev).unwrap_or(Value::Null);
                        st.pending.push_back(format_sse_event(ev.local_seq, "task.status_changed", &data));
                    }
                }
                recv = st.graph_rx.recv() => {
                    match recv {
                        Ok(ev) => {
                            if ev.cursor > st.cursor {
                                st.cursor = ev.cursor;
                            }
                            st.pending.push_back(format_sse_event(ev.cursor, &ev.event, &ev.payload));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
                _ = tokio::time::sleep(st.heartbeat_interval) => {
                    st.pending.push_back(": heartbeat\n\n".to_owned());
                }
            }
        }
    });

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

#[derive(Debug, Deserialize)]
struct SessionActionBody {
    idempotency_key: String,
    action: String,
    #[serde(default)]
    payload: Value,
}

async fn session_action_handler(
    State(state): State<LocalEventsState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(body): Json<SessionActionBody>,
) -> Response {
    if let Err(resp) = authorize_loopback_request(&headers, &state) {
        return *resp;
    }
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Value::from(1),
        method: "session.act".to_owned(),
        params: json!({
            "session_id": session_id,
            "idempotency_key": body.idempotency_key,
            "action": body.action,
            "payload": body.payload,
        }),
        origin: None,
    };
    let resp = state
        .ipc_state
        .handle_request_with_context_async(req, &IpcPeerContext::local_loopback())
        .await;
    if let Some(err) = resp.error {
        let status = if err.code == mmmux_core::ipc::ERR_KILL_SWITCH_ENGAGED {
            StatusCode::FORBIDDEN
        } else if err.code == mmmux_core::ipc::ERR_INVALID_PARAMS {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return (status, Json(json!({ "ok": false, "error": err }))).into_response();
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "result": resp.result })),
    )
        .into_response()
}

/// Target transport kind for a declarative `mm wake-hook`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeHookKind {
    LoopbackWebhook { url: String },
    Command { argv: Vec<String> },
}

/// Declarative `[[wake_hooks]]` configuration entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeHookConfig {
    pub hook_id: String,
    #[serde(default = "default_hook_statuses")]
    pub on: Vec<String>,
    #[serde(flatten)]
    pub target: WakeHookKind,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_hook_statuses() -> Vec<String> {
    vec!["blocked".to_owned(), "done".to_owned()]
}

const fn default_hook_timeout_ms() -> u64 {
    5_000
}

const fn default_true() -> bool {
    true
}

impl WakeHookConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.hook_id.trim().is_empty() || self.hook_id.len() > 128 {
            return Err("hook_id must be 1..=128 chars".to_owned());
        }
        match &self.target {
            WakeHookKind::LoopbackWebhook { url } => {
                parse_loopback_webhook_url(url)?;
            }
            WakeHookKind::Command { argv } => {
                if argv.is_empty() || argv[0].trim().is_empty() {
                    return Err("command wake-hook requires non-empty argv".to_owned());
                }
            }
        }
        Ok(())
    }
}

/// Strictly parse a loopback-only HTTP webhook URL (`127.0.0.1`, `localhost`, `[::1]`).
pub fn parse_loopback_webhook_url(raw: &str) -> Result<(SocketAddr, String, String), String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|e| format!("invalid webhook url: {e}"))?;
    if parsed.scheme() != "http" {
        return Err("loopback wake-hook webhook must use http://".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "webhook url missing host".to_owned())?;
    let port = parsed.port().unwrap_or(80);
    let addr: SocketAddr = match host {
        "127.0.0.1" => SocketAddr::from(([127, 0, 0, 1], port)),
        "localhost" => SocketAddr::from(([127, 0, 0, 1], port)),
        "[::1]" | "::1" => SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
        other => {
            return Err(format!(
                "refusing non-loopback wake-hook webhook host '{other}'"
            ));
        }
    };
    let mut path_and_query = parsed.path().to_owned();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }
    let host_header = format!("{host}:{port}");
    Ok((addr, host_header, path_and_query))
}

/// Redacted callback payload delivered to `mm wake-hook` targets (`summary <= 280B`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeHookPayload {
    pub event_id: String,
    pub hook_id: String,
    pub session_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub summary_sha256: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeHookOutcome {
    Delivered,
    Deduped,
    IgnoredStatus,
    BlockedKillSwitch,
    Failed,
}

type DedupeState = (BTreeSet<(String, String)>, VecDeque<(String, String)>);

/// Bounded idempotent `mm wake-hook` dispatcher enforcing `<= 280B` redaction
/// and Kill Switch fail-closed semantics.
pub struct WakeHookDispatcher {
    ipc_state: Arc<DaemonIpcState>,
    hooks: Vec<WakeHookConfig>,
    dedupe: Mutex<DedupeState>,
}

impl WakeHookDispatcher {
    pub fn new(ipc_state: Arc<DaemonIpcState>, hooks: Vec<WakeHookConfig>) -> Result<Self, String> {
        for hook in &hooks {
            hook.validate()?;
        }
        Ok(Self {
            ipc_state,
            hooks,
            dedupe: Mutex::new((BTreeSet::new(), VecDeque::new())),
        })
    }

    fn claim_dedupe(&self, event_id: &str, hook_id: &str) -> bool {
        let key = (event_id.to_owned(), hook_id.to_owned());
        let mut g = self.dedupe.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.contains(&key) {
            return false;
        }
        g.0.insert(key.clone());
        g.1.push_back(key);
        while g.1.len() > MAX_DEDUPE_KEYS {
            if let Some(old) = g.1.pop_front() {
                g.0.remove(&old);
            }
        }
        true
    }

    pub async fn dispatch_task_event(
        &self,
        ev: &TaskStatusEvent,
    ) -> Vec<(String, WakeHookOutcome)> {
        self.dispatch(
            &ev.event_id,
            &ev.target,
            ev.status.as_str(),
            ev.summary.as_deref(),
            ev.completed_at_ms,
        )
        .await
    }

    pub async fn dispatch(
        &self,
        event_id: &str,
        session_id: &str,
        status: &str,
        raw_summary: Option<&str>,
        at_ms: u64,
    ) -> Vec<(String, WakeHookOutcome)> {
        let normalized_status = status.trim().to_ascii_lowercase();
        let (summary_opt, summary_sha256) = match raw_summary {
            Some(raw) if !raw.trim().is_empty() => {
                let (red, sha) = redact_and_truncate_summary(raw);
                (if red.is_empty() { None } else { Some(red) }, sha)
            }
            _ => {
                let (_, sha) = redact_and_truncate_summary("");
                (None, sha)
            }
        };

        let mut results = Vec::new();
        for hook in &self.hooks {
            if !hook.enabled {
                continue;
            }
            if !hook
                .on
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case(&normalized_status))
            {
                results.push((hook.hook_id.clone(), WakeHookOutcome::IgnoredStatus));
                continue;
            }
            if self.ipc_state.guard.kill_switch.is_engaged() {
                results.push((hook.hook_id.clone(), WakeHookOutcome::BlockedKillSwitch));
                continue;
            }
            if !self.claim_dedupe(event_id, &hook.hook_id) {
                results.push((hook.hook_id.clone(), WakeHookOutcome::Deduped));
                continue;
            }

            let payload = WakeHookPayload {
                event_id: event_id.to_owned(),
                hook_id: hook.hook_id.clone(),
                session_id: session_id.to_owned(),
                status: normalized_status.clone(),
                summary: summary_opt.clone(),
                summary_sha256: summary_sha256.clone(),
                at_ms: if at_ms == 0 { now_ms() } else { at_ms },
            };
            let timeout = Duration::from_millis(hook.timeout_ms.clamp(200, 30_000));
            let ok = match &hook.target {
                WakeHookKind::LoopbackWebhook { url } => {
                    send_loopback_webhook(url, &payload, timeout).await.is_ok()
                }
                WakeHookKind::Command { argv } => {
                    let argv_owned = argv.clone();
                    let body = serde_json::to_vec(&payload).unwrap_or_default();
                    tokio::task::spawn_blocking(move || {
                        run_isolated_command_hook(&argv_owned, &body, timeout)
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
                }
            };
            results.push((
                hook.hook_id.clone(),
                if ok {
                    WakeHookOutcome::Delivered
                } else {
                    WakeHookOutcome::Failed
                },
            ));
        }
        results
    }
}

async fn send_loopback_webhook(
    url: &str,
    payload: &WakeHookPayload,
    timeout: Duration,
) -> Result<(), String> {
    let (addr, host_hdr, path_q) = parse_loopback_webhook_url(url)?;
    let body = serde_json::to_vec(payload).map_err(|e| format!("encode payload: {e}"))?;
    let req = format!(
        "POST {path_q} HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let fut = async move {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect webhook {addr}: {e}"))?;
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("write headers: {e}"))?;
        stream
            .write_all(&body)
            .await
            .map_err(|e| format!("write body: {e}"))?;
        stream.flush().await.map_err(|e| format!("flush: {e}"))?;
        let mut resp = [0u8; 64];
        let n = stream
            .read(&mut resp)
            .await
            .map_err(|e| format!("read webhook response: {e}"))?;
        let head = String::from_utf8_lossy(&resp[..n]);
        let ok = head.lines().next().is_some_and(|line| line.contains(" 2"));
        if ok {
            Ok(())
        } else {
            Err(format!("webhook returned non-2xx: {}", head.trim()))
        }
    };
    match tokio::time::timeout(timeout.min(DEFAULT_HOOK_TIMEOUT.max(timeout)), fut).await {
        Ok(res) => res,
        Err(_) => Err("loopback webhook timed out".to_owned()),
    }
}

fn run_isolated_command_hook(
    argv: &[String],
    stdin_payload: &[u8],
    timeout: Duration,
) -> Result<(), String> {
    let mut cmd = Command::new(&argv[0]);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    cmd.env_clear();
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn wake-hook '{}': {e}", argv[0]))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_payload);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("wake-hook exited {status}"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("wake-hook timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("wait wake-hook: {e}"));
            }
        }
    }
}

/// Spawn a background bridge watching `task_event_notify` and firing configured `mm wake-hook`s.
pub fn spawn_wake_hook_bridge(
    ipc_state: Arc<DaemonIpcState>,
    dispatcher: Arc<WakeHookDispatcher>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let mut cursor = ipc_state.max_local_task_seq();
    tokio::spawn(async move {
        loop {
            let notify = ipc_state.task_event_notify.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = &mut notify => {
                    let (_, _, events) = ipc_state.query_local_task_events(cursor, true, None, 200);
                    for ev in events {
                        if ev.local_seq > cursor {
                            cursor = ev.local_seq;
                        }
                        if matches!(
                            ev.status,
                            TaskExecutionStatus::Blocked | TaskExecutionStatus::Done | TaskExecutionStatus::Failed
                        ) {
                            let _ = dispatcher.dispatch_task_event(&ev).await;
                        }
                    }
                }
            }
        }
    })
}

/// Filename under `socket_dir` holding the loopback SSE endpoint and Bearer token (`0600`).
pub const LOCAL_EVENTS_RUNTIME_FILE: &str = "local-events.json";

/// Runtime state written (`0600`) by `mmmuxd serve` for Local Bot and CLI SSE clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEventsRuntimeInfo {
    pub bind_addr: String,
    pub port: u16,
    pub events_url: String,
    pub bearer_token: String,
    pub pid: u32,
    pub updated_at_unix: u64,
}

pub fn generate_local_bearer_token() -> String {
    let mut raw = [0u8; 32];
    let _ = getrandom::fill(&mut raw);
    let mut tok = String::with_capacity(6 + 64);
    tok.push_str("mm_ev_");
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut tok, "{b:02x}");
    }
    tok
}

pub fn write_local_events_runtime_info(
    socket_dir: &std::path::Path,
    info: &LocalEventsRuntimeInfo,
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(socket_dir)
        .map_err(|e| format!("create socket_dir {}: {e}", socket_dir.display()))?;
    let path = socket_dir.join(LOCAL_EVENTS_RUNTIME_FILE);
    let tmp = socket_dir.join(format!(
        "{LOCAL_EVENTS_RUNTIME_FILE}.tmp.{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let bytes = serde_json::to_vec_pretty(info)
        .map_err(|e| format!("serialize local-events runtime info: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(&bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, &bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

pub fn read_local_events_runtime_info(
    socket_dir: &std::path::Path,
) -> Result<Option<LocalEventsRuntimeInfo>, String> {
    let path = socket_dir.join(LOCAL_EVENTS_RUNTIME_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let info: LocalEventsRuntimeInfo =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
    Ok(Some(info))
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return Some(inner.to_owned());
    }
    None
}

fn parse_toml_string_array(raw: &str) -> Option<Vec<String>> {
    let s = raw.trim();
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    let mut out = Vec::new();
    for item in inner.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(parse_toml_string(trimmed)?);
    }
    Some(out)
}

/// Zero-dependency parser for `[[wake_hooks]]` blocks in `config.toml`.
pub fn parse_wake_hooks_toml(raw: &str) -> Vec<WakeHookConfig> {
    #[derive(Default)]
    struct DraftHook {
        hook_id: Option<String>,
        kind: Option<String>,
        url: Option<String>,
        argv: Option<Vec<String>>,
        on: Option<Vec<String>>,
        timeout_ms: Option<u64>,
        enabled: Option<bool>,
    }
    fn finalize(d: DraftHook) -> Option<WakeHookConfig> {
        let hook_id = d.hook_id?;
        let target = match d.kind.as_deref() {
            Some("loopback_webhook") => WakeHookKind::LoopbackWebhook { url: d.url? },
            Some("command") => WakeHookKind::Command { argv: d.argv? },
            _ => return None,
        };
        let cfg = WakeHookConfig {
            hook_id,
            on: d.on.unwrap_or_else(default_hook_statuses),
            target,
            timeout_ms: d.timeout_ms.unwrap_or_else(default_hook_timeout_ms),
            enabled: d.enabled.unwrap_or(true),
        };
        cfg.validate().ok().map(|()| cfg)
    }

    let mut hooks = Vec::new();
    let mut current: Option<DraftHook> = None;

    for raw_line in raw.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(d) = current.take()
                && let Some(cfg) = finalize(d)
            {
                hooks.push(cfg);
            }
            if line == "[[wake_hooks]]" {
                current = Some(DraftHook::default());
            }
            continue;
        }
        let Some(draft) = current.as_mut() else {
            continue;
        };
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "hook_id" | "id" => draft.hook_id = parse_toml_string(val),
            "kind" => draft.kind = parse_toml_string(val),
            "url" => draft.url = parse_toml_string(val),
            "argv" => draft.argv = parse_toml_string_array(val),
            "on" => draft.on = parse_toml_string_array(val),
            "timeout_ms" => draft.timeout_ms = val.parse::<u64>().ok(),
            "enabled" => draft.enabled = val.parse::<bool>().ok(),
            _ => {}
        }
    }
    if let Some(d) = current.take()
        && let Some(cfg) = finalize(d)
    {
        hooks.push(cfg);
    }
    hooks
}

pub fn load_wake_hooks_from_config(config_path: &std::path::Path) -> Vec<WakeHookConfig> {
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return Vec::new();
    };
    parse_wake_hooks_toml(&raw)
}

/// Start the loopback SSE/action HTTP server (`127.0.0.1:<port>`), persist
/// `local-events.json` (`0600`), and spawn the `[[wake_hooks]]` bridge.
pub async fn start_local_events_server(
    socket_dir: &std::path::Path,
    ipc_state: Arc<DaemonIpcState>,
    config_dir: &std::path::Path,
    stop_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<(LocalEventsRuntimeInfo, tokio::task::JoinHandle<()>), String> {
    let requested_port: u16 = std::env::var("MMMUX_LOCAL_EVENTS_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", requested_port))
        .await
        .map_err(|e| format!("bind local events loopback port {requested_port}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("read local events bound addr: {e}"))?;
    let port = local_addr.port();
    let bearer_token = generate_local_bearer_token();
    let info = LocalEventsRuntimeInfo {
        bind_addr: local_addr.to_string(),
        port,
        events_url: format!("http://127.0.0.1:{port}/v2/events/stream"),
        bearer_token: bearer_token.clone(),
        pid: std::process::id(),
        updated_at_unix: now_ms() / 1000,
    };
    let runtime_file = write_local_events_runtime_info(socket_dir, &info)?;

    let hooks = load_wake_hooks_from_config(&config_dir.join("config.toml"));
    let bridge_handle = if !hooks.is_empty() {
        match WakeHookDispatcher::new(Arc::clone(&ipc_state), hooks) {
            Ok(dispatcher) => Some(spawn_wake_hook_bridge(
                Arc::clone(&ipc_state),
                Arc::new(dispatcher),
                stop_rx.clone(),
            )),
            Err(err) => {
                eprintln!("warn: invalid wake_hooks configuration ignored: {err}");
                None
            }
        }
    } else {
        None
    };

    let router = build_local_events_router(LocalEventsState::new(
        Arc::clone(&ipc_state),
        Some(bearer_token),
    ));
    let info_pid = info.pid;
    let task = tokio::spawn(async move {
        let mut stop_srv = stop_rx.clone();
        let serve_fut = axum::serve(listener, router);
        tokio::select! {
            _ = serve_fut => {}
            _ = async move {
                while !*stop_srv.borrow() {
                    if stop_srv.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
        }
        if let Some(h) = bridge_handle {
            let _ = tokio::time::timeout(Duration::from_secs(2), h).await;
        }
        // Only remove runtime file if it still belongs to this daemon PID.
        if let Ok(raw) = std::fs::read_to_string(&runtime_file)
            && serde_json::from_str::<LocalEventsRuntimeInfo>(&raw)
                .is_ok_and(|cur| cur.pid == info_pid)
        {
            let _ = std::fs::remove_file(&runtime_file);
        }
    });

    Ok((info, task))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
