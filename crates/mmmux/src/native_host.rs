//! `mm extension-host` — Chrome Native Messaging 4-byte length-prefixed stdio
//! bridge connecting the browser extension to `~/.config/mmmux/mmmuxd.sock`
//! and local `HcCliAdapter`.

use crate::native_host_install::{
    default_config_dir, default_home_dir, load_recorded_origins, normalize_origin,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use mmmux_core::brand::BRAND_VERSION;
use mmmux_core::channel_adapter::{ChannelAdapter as _, HcCliAdapter, HcLsSnapshot};
#[cfg(unix)]
use mmmux_core::ipc::IpcClient;
use mmmux_core::sha256_digest;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

pub const MAX_NATIVE_FRAME_BYTES: usize = 8 * 1024 * 1024;
#[cfg(unix)]
const IPC_CALL_TIMEOUT: Duration = Duration::from_millis(1200);
const HC_CALL_TIMEOUT: Duration = Duration::from_millis(1500);
const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const SSE_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct NativeHostContext {
    pub config_dir: PathBuf,
    pub socket_path: PathBuf,
    pub caller_origin: Option<String>,
    pub allowed_origins: Vec<String>,
    pub hc_binary: Option<String>,
}

impl NativeHostContext {
    pub fn from_env_and_args(args: &[String]) -> Result<Self, String> {
        let home = default_home_dir()?;
        let config_dir = default_config_dir(&home);
        let socket_path = config_dir.join("mmmuxd.sock");
        let origins_path = config_dir.join("native").join("origins.json");
        let allowed_origins = load_recorded_origins(&origins_path);
        let caller_origin = args.first().and_then(|arg| normalize_origin(arg));
        Ok(Self {
            config_dir,
            socket_path,
            caller_origin,
            allowed_origins,
            hc_binary: None,
        })
    }

    pub fn is_origin_authorized(&self) -> bool {
        match &self.caller_origin {
            Some(origin) => self.allowed_origins.iter().any(|allowed| allowed == origin),
            None => false,
        }
    }

    fn hc_adapter(&self) -> HcCliAdapter {
        match &self.hc_binary {
            Some(bin) => HcCliAdapter {
                binary: bin.clone(),
            },
            None => HcCliAdapter::default(),
        }
    }
}

/// Read one Chrome Native Messaging frame (`u32` native-endian length + UTF-8 JSON).
pub fn read_native_frame<R: Read>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_ne_bytes(len_buf) as usize;
    if len == 0 || len > MAX_NATIVE_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("native frame length out of bounds: {len}"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    let val = serde_json::from_slice::<Value>(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid json: {e}")))?;
    Ok(Some(val))
}

/// Write one Chrome Native Messaging frame (`u32` native-endian length + UTF-8 JSON).
pub fn write_native_frame<W: Write>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode json: {e}")))?;
    if bytes.len() > MAX_NATIVE_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "outbound native frame exceeds {} bytes",
                MAX_NATIVE_FRAME_BYTES
            ),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame length overflow u32"))?;
    writer.write_all(&len.to_ne_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn with_request_id(mut obj: Value, req: &Value) -> Value {
    if let Some(req_id) = req.get("request_id")
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("request_id".to_owned(), req_id.clone());
    }
    obj
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(unix)]
async fn ipc_call(socket_path: &Path, method: &str, params: Value) -> Result<Value, String> {
    let fut = async {
        let mut client = IpcClient::connect_unix(socket_path).await?;
        client
            .call(method, params)
            .await
            .map_err(|e| format!("ipc {method}: {} ({})", e.message, e.code))
    };
    tokio::time::timeout(IPC_CALL_TIMEOUT, fut)
        .await
        .map_err(|_| format!("ipc {method} timed out"))?
}

#[cfg(not(unix))]
async fn ipc_call(_socket_path: &Path, method: &str, _params: Value) -> Result<Value, String> {
    Err(format!(
        "ipc {method}: unix socket unsupported on this platform"
    ))
}

async fn hc_ls_bounded(hc: HcCliAdapter) -> Option<HcLsSnapshot> {
    let fut = tokio::task::spawn_blocking(move || hc.ls_json().ok());
    tokio::time::timeout(HC_CALL_TIMEOUT, fut)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
}

fn sha256_hex64(input: &str) -> String {
    let digest = sha256_digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn daemon_boot_id(ctx: &NativeHostContext, daemon_val: &Value) -> String {
    for key in ["daemon_instance_id", "boot_id"] {
        if let Some(id) = daemon_val
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let h = sha256_hex64(id);
            return format!("boot_{}", &h[..16]);
        }
    }
    if let Ok(meta) = fs::metadata(&ctx.socket_path) {
        #[cfg(unix)]
        let seed = {
            use std::os::unix::fs::MetadataExt as _;
            format!("{}:{}:{BRAND_VERSION}", meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let seed = {
            let (secs, nanos) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| (d.as_secs(), d.subsec_nanos()))
                .unwrap_or((0, 0));
            format!(
                "{}:{secs}:{nanos}:{BRAND_VERSION}",
                ctx.socket_path.display()
            )
        };
        let h = sha256_hex64(&seed);
        return format!("boot_{}", &h[..16]);
    }
    let h = sha256_hex64(&format!("{}:{BRAND_VERSION}", ctx.socket_path.display()));
    format!("boot_{}", &h[..16])
}

fn stable_workspace_id(cwd: &str) -> String {
    if cwd.is_empty() {
        return "ws_default".to_owned();
    }
    let digest = sha256_digest(cwd.as_bytes());
    let mut hex = String::with_capacity(11);
    hex.push_str("ws_");
    for b in &digest[..4] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn workspace_label(cwd: &str) -> String {
    if cwd.is_empty() {
        return "workspace".to_owned();
    }
    Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_owned()
}

fn normalize_hc_status(raw: Option<&str>) -> &'static str {
    let (status, _) = HcCliAdapter::map_status(raw);
    match status {
        mmmux_proto::orchestration::TaskExecutionStatus::Blocked => "blocked",
        mmmux_proto::orchestration::TaskExecutionStatus::Working => "working",
        mmmux_proto::orchestration::TaskExecutionStatus::Done => "done",
        mmmux_proto::orchestration::TaskExecutionStatus::Failed => "blocked",
        mmmux_proto::orchestration::TaskExecutionStatus::Idle => "idle",
    }
}

fn normalize_hc_terminal_status(raw_status: Option<&str>, agent: Option<&str>) -> &'static str {
    if raw_status
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        let agent_norm = agent.unwrap_or("").trim().to_ascii_lowercase();
        let base = agent_norm.rsplit('/').next().unwrap_or(&agent_norm);
        if matches!(
            base,
            "" | "shell"
                | "sh"
                | "zsh"
                | "bash"
                | "fish"
                | "dash"
                | "ksh"
                | "tcsh"
                | "nu"
                | "pwsh"
                | "powershell"
                | "cmd"
        ) {
            return "idle";
        }
    }
    normalize_hc_status(raw_status)
}

async fn build_push_mcp_activity(ctx: &NativeHostContext) -> Value {
    let act_res = ipc_call(&ctx.socket_path, "mcp.activity", json!({})).await;
    let daemon_online = act_res.is_ok();
    let act_val = act_res.unwrap_or_else(|_| json!({}));
    let mcp_call_seq = act_val
        .get("mcp_call_seq")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mcp_mutation_seq = act_val
        .get("mcp_mutation_seq")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let last_mcp_call_at_ms = act_val.get("last_mcp_call_at_ms").and_then(Value::as_u64);
    let last_mcp_mutation_at_ms = act_val
        .get("last_mcp_mutation_at_ms")
        .and_then(Value::as_u64);
    let boot_id = daemon_boot_id(ctx, &act_val);
    json!({
        "ok": daemon_online,
        "boot_id": boot_id,
        "mcp_call_seq": mcp_call_seq,
        "mcp_mutation_seq": mcp_mutation_seq,
        "last_mcp_call_at_ms": last_mcp_call_at_ms,
        "last_mcp_mutation_at_ms": last_mcp_mutation_at_ms,
        "mcp_calls": mcp_call_seq,
    })
}

async fn build_push_state(ctx: &NativeHostContext) -> Value {
    let (daemon_res, ent_res, pending_res, hc_snap) = tokio::join!(
        ipc_call(&ctx.socket_path, "daemon.status", json!({})),
        ipc_call(&ctx.socket_path, "entitlement.status", json!({})),
        ipc_call(
            &ctx.socket_path,
            "guard.list_pending",
            json!({ "now_unix": now_unix() })
        ),
        hc_ls_bounded(ctx.hc_adapter()),
    );

    let daemon_online = daemon_res.is_ok();
    let daemon_val = daemon_res.unwrap_or_else(|_| json!({}));
    let ent_val = ent_res.unwrap_or_else(|_| json!({}));
    let pending_val = pending_res.unwrap_or_else(|_| json!({ "pending": [] }));

    let pending_approvals = pending_val
        .get("pending")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut blocked_panes = HashSet::new();
    for item in &pending_approvals {
        for key in ["pane_id", "target", "task_id", "address"] {
            if let Some(s) = item.get(key).and_then(Value::as_str) {
                blocked_panes.insert(s.to_owned());
            }
        }
    }

    let mut ws_map: BTreeMap<String, (String, String, Vec<Value>)> = BTreeMap::new();
    let mut agents = Vec::new();
    if let Some(snap) = hc_snap {
        for t in snap.terminals {
            let cwd = t.cwd.clone().unwrap_or_default();
            let ws_id = stable_workspace_id(&cwd);
            let label = workspace_label(&cwd);
            let mut status = normalize_hc_terminal_status(t.status.as_deref(), t.agent.as_deref());
            if blocked_panes.contains(&t.address) {
                status = "blocked";
            }
            let title = t.where_label.clone().unwrap_or_default();
            let agent_name = t.agent.clone().unwrap_or_else(|| "shell".to_owned());
            let pane_obj = json!({
                "id": t.address,
                "pane": t.address,
                "pane_id": t.address,
                "workspace": ws_id,
                "workspace_id": ws_id,
                "name": agent_name,
                "agent": agent_name,
                "terminal_name": t.name,
                "parent": t.parent,
                "title": title,
                "where": title,
                "cwd": cwd,
                "backend": "hc",
                "status": status,
            });
            agents.push(pane_obj.clone());
            ws_map
                .entry(ws_id)
                .or_insert_with(|| (label, cwd, Vec::new()))
                .2
                .push(pane_obj);
        }
    }

    let workspaces: Vec<Value> = ws_map
        .into_iter()
        .map(|(id, (label, cwd, panes))| {
            let roots = if cwd.is_empty() { vec![] } else { vec![cwd] };
            json!({
                "id": id,
                "label": label,
                "roots": roots,
                "panes": panes,
            })
        })
        .collect();

    let kill_switch = ent_val
        .get("kill_switch")
        .and_then(Value::as_bool)
        .or_else(|| daemon_val.get("kill_switch").and_then(Value::as_bool))
        .unwrap_or(false);

    json!({
        "ok": true,
        "version": BRAND_VERSION,
        "runtime_version": BRAND_VERSION,
        "boot_id": daemon_boot_id(ctx, &daemon_val),
        "endpoint_registered": true,
        "daemon_online": daemon_online,
        "entitlement": {
            "tier": ent_val.get("tier").and_then(Value::as_str).unwrap_or("free_starter"),
            "capabilities": ent_val.get("capabilities").cloned().unwrap_or_else(|| json!([])),
            "full_access": ent_val.get("full_access").and_then(Value::as_bool).unwrap_or(false),
            "kill_switch": kill_switch,
        },
        "workspaces": workspaces,
        "agents": agents,
        "pending_approvals": pending_approvals,
    })
}

fn local_hostname() -> String {
    if let Ok(raw) = std::env::var("HOSTNAME") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.strip_suffix(".local").unwrap_or(trimmed).to_owned();
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").arg("-s").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s.strip_suffix(".local").unwrap_or(&s).to_owned();
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s.strip_suffix(".local").unwrap_or(&s).to_owned();
        }
    }
    "local-workstation".to_owned()
}

fn fleet_device_entry(
    device_id: &str,
    name: &str,
    this_device: bool,
    online: bool,
    transport: &str,
    version: &str,
    last_seen_ms: u64,
) -> Value {
    json!({
        "device_id": device_id,
        "name": name,
        "this_device": this_device,
        "authorization": "active",
        "connection": if online { "online" } else { "offline" },
        "health": if online { "ok" } else { "offline" },
        "runtime_version": version,
        "last_seen_ago_ms": 0,
        "online": online,
        "status": if online { "online" } else { "offline" },
        "transport": transport,
        "version": version,
        "last_seen_ms": last_seen_ms,
    })
}

async fn build_extension_fleet(ctx: &NativeHostContext) -> Value {
    let (daemon_res, computers_res, hc_snap) = tokio::join!(
        ipc_call(&ctx.socket_path, "daemon.status", json!({})),
        ipc_call(&ctx.socket_path, "computers.list", json!({})),
        hc_ls_bounded(ctx.hc_adapter()),
    );
    let local_id_file = ctx.config_dir.join("local-device-id");
    let local_id_from_file = fs::read_to_string(&local_id_file)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let daemon_val = daemon_res.as_ref().ok();
    let local_device_id = daemon_val
        .and_then(|v| v.get("device_id").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .or(local_id_from_file)
        .unwrap_or_else(|| "dev_local".to_owned());
    let local_name = local_hostname();
    let ts_ms = now_ms();

    let mut seen_ids = HashSet::new();
    seen_ids.insert(local_device_id.clone());
    let mut seen_names = HashSet::new();
    seen_names.insert(local_name.to_ascii_lowercase());

    let mut devices = vec![fleet_device_entry(
        &local_device_id,
        &local_name,
        true,
        daemon_res.is_ok(),
        "Local IPC",
        BRAND_VERSION,
        ts_ms,
    )];

    if let Ok(comp_val) = computers_res
        && let Some(list) = comp_val.get("computers").and_then(Value::as_array)
    {
        for item in list {
            let did = item.get("device_id").and_then(Value::as_str).unwrap_or("");
            if did.is_empty() || !seen_ids.insert(did.to_owned()) {
                continue;
            }
            let name = item.get("name").and_then(Value::as_str).unwrap_or(did);
            seen_names.insert(name.to_ascii_lowercase());
            let online = item.get("online").and_then(Value::as_bool).unwrap_or(false);
            devices.push(fleet_device_entry(
                did,
                name,
                false,
                online,
                item.get("transport")
                    .and_then(Value::as_str)
                    .unwrap_or("LAN / SSH"),
                item.get("version")
                    .and_then(Value::as_str)
                    .unwrap_or(BRAND_VERSION),
                item.get("last_seen_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(ts_ms),
            ));
        }
    }

    if let Some(snap) = hc_snap {
        for machine in snap.machines {
            let mname = machine.name.trim();
            if mname.is_empty()
                || !seen_ids.insert(mname.to_owned())
                || !seen_names.insert(mname.to_ascii_lowercase())
            {
                continue;
            }
            let online = machine.state.eq_ignore_ascii_case("connected");
            devices.push(fleet_device_entry(
                mname,
                mname,
                false,
                online,
                "LAN / SSH",
                BRAND_VERSION,
                ts_ms,
            ));
        }
    }

    json!({
        "ok": true,
        "observed_at_ms": ts_ms,
        "local": {
            "device_id": local_device_id,
            "link_generation_stale": false,
        },
        "devices": devices,
    })
}

async fn is_kill_switch_engaged(ctx: &NativeHostContext) -> bool {
    if let Ok(ent) = ipc_call(&ctx.socket_path, "entitlement.status", json!({})).await
        && let Some(ks) = ent.get("kill_switch").and_then(Value::as_bool)
    {
        return ks;
    }
    if let Ok(st) = ipc_call(&ctx.socket_path, "daemon.status", json!({})).await
        && let Some(ks) = st.get("kill_switch").and_then(Value::as_bool)
    {
        return ks;
    }
    false
}

fn parse_request_body_json(req: &Value) -> Value {
    match req.get("body") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
        }
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => json!({}),
    }
}

async fn handle_control_action(ctx: &NativeHostContext, body: Value) -> (u16, Value) {
    let action = body
        .get("action")
        .or_else(|| body.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let target = body
        .get("pane")
        .or_else(|| body.get("pane_id"))
        .or_else(|| body.get("target"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let hc = ctx.hc_adapter();

    match action {
        "inspect" | "read_tail" => {
            if target.is_empty() {
                return (400, json!({ "ok": false, "error": "missing_pane_target" }));
            }
            let lines = body
                .get("lines")
                .and_then(Value::as_u64)
                .map(|n| n.min(500) as usize)
                .unwrap_or(80);
            let is_inspect = action == "inspect";
            let res = tokio::task::spawn_blocking(move || {
                if is_inspect {
                    hc.get_json(&target)
                        .and_then(|info| serde_json::to_value(info).map_err(|e| e.to_string()))
                } else {
                    hc.read_tail(&target, lines).map(Value::String)
                }
            })
            .await;
            match res {
                Ok(Ok(output)) => (
                    200,
                    json!({ "ok": true, "outcome": "applied", "output": output }),
                ),
                Ok(Err(e)) => (502, json!({ "ok": false, "error": e })),
                Err(e) => (500, json!({ "ok": false, "error": e.to_string() })),
            }
        }
        "prompt" | "steer" | "send" => {
            if is_kill_switch_engaged(ctx).await {
                return (403, json!({ "ok": false, "error": "kill_switch_engaged" }));
            }
            let text = body
                .get("text")
                .or_else(|| body.get("prompt"))
                .or_else(|| body.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if target.is_empty() || text.is_empty() {
                return (
                    400,
                    json!({ "ok": false, "error": "missing_target_or_text" }),
                );
            }
            let res = tokio::task::spawn_blocking(move || hc.dispatch(&target, &text)).await;
            match res {
                Ok(Ok(())) => (200, json!({ "ok": true, "outcome": "applied" })),
                Ok(Err(e)) => (502, json!({ "ok": false, "error": e })),
                Err(e) => (500, json!({ "ok": false, "error": e.to_string() })),
            }
        }
        "interrupt" | "stop" => {
            if target.is_empty() {
                return (400, json!({ "ok": false, "error": "missing_pane_target" }));
            }
            let res = tokio::task::spawn_blocking(move || hc.interrupt(&target)).await;
            match res {
                Ok(Ok(())) => (200, json!({ "ok": true, "outcome": "applied" })),
                Ok(Err(e)) => (502, json!({ "ok": false, "error": e })),
                Err(e) => (500, json!({ "ok": false, "error": e.to_string() })),
            }
        }
        "guard_decision" => {
            let approval_id = body
                .get("approval_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let decision = body
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("deny");
            let trust_folder = body.get("trust_folder").cloned().unwrap_or(Value::Null);
            match ipc_call(
                &ctx.socket_path,
                "guard.submit_decision",
                json!({
                    "approval_id": approval_id,
                    "decision": decision,
                    "trust_folder": trust_folder,
                }),
            )
            .await
            {
                Ok(out) => (
                    200,
                    json!({ "ok": true, "outcome": "applied", "result": out }),
                ),
                Err(e) => (502, json!({ "ok": false, "error": e })),
            }
        }
        "kill_switch" => {
            let engaged = body
                .get("engaged")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match ipc_call(
                &ctx.socket_path,
                "guard.set_kill_switch",
                json!({ "engaged": engaged }),
            )
            .await
            {
                Ok(out) => (
                    200,
                    json!({ "ok": true, "outcome": "applied", "result": out }),
                ),
                Err(e) => (502, json!({ "ok": false, "error": e })),
            }
        }
        _ => (
            400,
            json!({ "ok": false, "error": "unsupported_control_action" }),
        ),
    }
}

async fn handle_mcp_post(ctx: &NativeHostContext, body: Value) -> (u16, Value) {
    let rpc_id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
    if method != "tools/call" {
        return (
            200,
            json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": { "code": -32601, "message": format!("unsupported mcp method '{method}'") }
            }),
        );
    }

    let params = body.get("params").unwrap_or(&Value::Null);
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").unwrap_or(&Value::Null);
    let hc = ctx.hc_adapter();

    let (text, is_error) = match tool_name {
        "mmmux_inspect" => {
            let snap = build_push_state(ctx).await;
            (snap.to_string(), false)
        }
        "mmmux_prompt" => {
            if is_kill_switch_engaged(ctx).await {
                ("kill_switch_engaged".to_owned(), true)
            } else {
                let target = args
                    .get("target")
                    .or_else(|| args.get("pane_id"))
                    .or_else(|| args.get("pane"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let prompt = args
                    .get("prompt")
                    .or_else(|| args.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if target.is_empty() || prompt.is_empty() {
                    ("missing target or prompt".to_owned(), true)
                } else {
                    match tokio::task::spawn_blocking(move || hc.dispatch(&target, &prompt)).await {
                        Ok(Ok(())) => (json!({ "ok": true }).to_string(), false),
                        Ok(Err(e)) => (e, true),
                        Err(e) => (e.to_string(), true),
                    }
                }
            }
        }
        "mmmux_call" => {
            let sub_method = args.get("method").and_then(Value::as_str).unwrap_or("");
            let sub_params = args.get("params").unwrap_or(&Value::Null);
            match sub_method {
                "pane.read" | "terminal.read" => {
                    let target = sub_params
                        .get("target")
                        .or_else(|| sub_params.get("pane_id"))
                        .or_else(|| sub_params.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let lines = sub_params
                        .get("lines")
                        .and_then(Value::as_u64)
                        .map(|n| n.min(500) as usize)
                        .unwrap_or(80);
                    if target.is_empty() {
                        ("missing pane target".to_owned(), true)
                    } else {
                        match tokio::task::spawn_blocking(move || hc.read_tail(&target, lines))
                            .await
                        {
                            Ok(Ok(tail)) => {
                                (json!({ "ok": true, "output": tail }).to_string(), false)
                            }
                            Ok(Err(e)) => (e, true),
                            Err(e) => (e.to_string(), true),
                        }
                    }
                }
                "pane.send" | "terminal.send" => {
                    if is_kill_switch_engaged(ctx).await {
                        ("kill_switch_engaged".to_owned(), true)
                    } else {
                        let target = sub_params
                            .get("target")
                            .or_else(|| sub_params.get("pane_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let text = sub_params
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        if target.is_empty() || text.is_empty() {
                            ("missing target or text".to_owned(), true)
                        } else {
                            match tokio::task::spawn_blocking(move || hc.dispatch(&target, &text))
                                .await
                            {
                                Ok(Ok(())) => (json!({ "ok": true }).to_string(), false),
                                Ok(Err(e)) => (e, true),
                                Err(e) => (e.to_string(), true),
                            }
                        }
                    }
                }
                other => (format!("unsupported mmmux_call method '{other}'"), true),
            }
        }
        other => (format!("unsupported mcp tool '{other}'"), true),
    };

    (
        200,
        json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "content": [{ "type": "text", "text": text }],
                "isError": is_error,
            }
        }),
    )
}

fn http_json_response(status: u16, payload: &Value, req: &Value) -> Value {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    with_request_id(
        json!({
            "ok": true,
            "status": status,
            "headers": { "content-type": "application/json" },
            "body": body,
        }),
        req,
    )
}

async fn handle_browser_registry(ctx: &NativeHostContext, body: Value) -> (u16, Value) {
    let operation = body
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    match operation {
        "endpoint.register" | "endpoint.consent" => {
            let profile_seed = body
                .get("profile_seed")
                .or_else(|| body.get("endpoint_seed"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(ctx.caller_origin.as_deref())
                .unwrap_or("default_profile");
            let endpoint_ref = format!("be_{}", sha256_hex64(profile_seed));
            let local_id_file = ctx.config_dir.join("local-device-id");
            let local_device_id = fs::read_to_string(&local_id_file)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "dev_local".to_owned());
            (
                200,
                json!({
                    "ok": true,
                    "endpoint": {
                        "endpoint_ref": endpoint_ref,
                        "device_id": local_device_id,
                        "browser_family": "chromium",
                        "extension_version": BRAND_VERSION,
                        "consent_revision": 1,
                        "consent": {
                            "webchat_control": true,
                            "tool_bridge": false,
                            "tool_bridge_workstation_mutation": false,
                            "revision": 1,
                        }
                    }
                }),
            )
        }
        "resource.observe" => {
            let kind = body
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("account")
                .trim();
            let provider = body
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let native_identity = body
                .get("native_identity")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let obs_gen = body
                .get("observation_generation")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let resource_ref = format!(
                "br_{}",
                sha256_hex64(&format!("{provider}:{kind}:{native_identity}"))
            );
            (
                200,
                json!({
                    "ok": true,
                    "resource": {
                        "resource_ref": resource_ref,
                        "kind": kind,
                        "provider": provider,
                        "native_identity": native_identity,
                    },
                    "observation_generation": obs_gen,
                }),
            )
        }
        _ => (200, json!({ "ok": true })),
    }
}

async fn handle_http_request(ctx: &NativeHostContext, req: &Value) -> Value {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let raw_path = req.get("path").and_then(Value::as_str).unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or(raw_path);

    let (status, payload) = match (method.as_str(), path) {
        ("GET", "/push/state") | ("GET", "/health") => (200, build_push_state(ctx).await),
        ("GET", "/push/mcp-activity") => (200, build_push_mcp_activity(ctx).await),
        ("GET", "/extension/fleet") => (200, build_extension_fleet(ctx).await),
        ("POST", "/extension/browser/registry") => {
            handle_browser_registry(ctx, parse_request_body_json(req)).await
        }
        ("POST", "/extension/control/action") => {
            handle_control_action(ctx, parse_request_body_json(req)).await
        }
        ("POST", "/mcp") => handle_mcp_post(ctx, parse_request_body_json(req)).await,
        (_, p)
            if p.starts_with("/extension/browser/")
                || p.starts_with("/extension/agent/tasks")
                || p == "/extension/semantic/status"
                || p.starts_with("/extension/continuity/") =>
        {
            (
                200,
                json!({
                    "ok": true,
                    "tasks": [],
                    "available": false,
                    "mcp_calls": 0,
                }),
            )
        }
        _ => (
            404,
            json!({ "ok": false, "error": "not_found", "path": path }),
        ),
    };

    http_json_response(status, &payload, req)
}

fn encode_sse_chunk(stream_id: &str, sse_text: &str) -> Value {
    json!({
        "type": "stream_chunk",
        "stream_id": stream_id,
        "chunk_b64": BASE64_STANDARD.encode(sse_text.as_bytes()),
    })
}

pub async fn poll_and_emit_sse_transitions(
    ctx: &NativeHostContext,
    stream_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    prev_panes: &mut HashMap<String, (String, String, String)>,
    prev_workspaces: &mut HashSet<String>,
    seq_counter: &mut u64,
) -> bool {
    let Some(snap) = hc_ls_bounded(ctx.hc_adapter()).await else {
        return true;
    };
    let ts_ms = now_ms();
    let mut next_panes: HashMap<String, (String, String, String)> = HashMap::new();
    let mut pane_meta: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut next_workspaces: HashSet<String> = HashSet::new();

    for t in &snap.terminals {
        let cwd = t.cwd.clone().unwrap_or_default();
        let ws = stable_workspace_id(&cwd);
        next_workspaces.insert(ws.clone());
        let agent = t.agent.clone().unwrap_or_else(|| "shell".to_owned());
        let status =
            normalize_hc_terminal_status(t.status.as_deref(), t.agent.as_deref()).to_owned();
        next_panes.insert(t.address.clone(), (ws, agent, status));
        pane_meta.insert(t.address.clone(), (t.parent.clone(), t.name.clone()));
    }

    for ws in &next_workspaces {
        if !prev_workspaces.contains(ws) {
            let sse = format!(
                "event: workspace_upsert\ndata: {}\n\n",
                json!({ "workspace": ws })
            );
            if out_tx.send(encode_sse_chunk(stream_id, &sse)).is_err() {
                return false;
            }
        }
    }

    for (pane, (ws, agent, status)) in &next_panes {
        let (parent, terminal_name) = pane_meta
            .get(pane)
            .map(|(p, n)| (p.as_deref(), n.as_deref()))
            .unwrap_or((None, None));
        let prev_status = prev_panes.get(pane).map(|(_, _, s)| s.as_str());
        if status == "working" && prev_status != Some("working") {
            let sse = format!(
                "event: agent_working\ndata: {}\n\n",
                json!({
                    "workspace": ws,
                    "pane": pane,
                    "agent": agent,
                    "parent": parent,
                    "terminal_name": terminal_name,
                    "status": "working",
                    "at": ts_ms,
                })
            );
            if out_tx.send(encode_sse_chunk(stream_id, &sse)).is_err() {
                return false;
            }
        } else if prev_status == Some("working")
            && matches!(status.as_str(), "done" | "blocked" | "idle")
        {
            let hc = ctx.hc_adapter();
            let pane_clone = pane.clone();
            let tail = tokio::task::spawn_blocking(move || hc.read_tail(&pane_clone, 25))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let out_sse = format!(
                "event: agent_output\ndata: {}\n\n",
                json!({
                    "workspace": ws,
                    "pane": pane,
                    "output": tail,
                })
            );
            if out_tx.send(encode_sse_chunk(stream_id, &out_sse)).is_err() {
                return false;
            }
            *seq_counter += 1;
            let settled_sse = format!(
                "event: agent_settled\ndata: {}\n\n",
                json!({
                    "workspace": ws,
                    "pane": pane,
                    "agent": agent,
                    "parent": parent,
                    "terminal_name": terminal_name,
                    "status": status,
                    "seq": *seq_counter,
                    "at": ts_ms,
                })
            );
            if out_tx
                .send(encode_sse_chunk(stream_id, &settled_sse))
                .is_err()
            {
                return false;
            }
        }
    }

    *prev_panes = next_panes;
    *prev_workspaces = next_workspaces;
    true
}

/// Process a single decoded Native Messaging frame, sending zero or more outbound
/// frames on `out_tx`.
pub async fn dispatch_native_message(
    ctx: &Arc<NativeHostContext>,
    streams: &Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
    out_tx: &mpsc::UnboundedSender<Value>,
    msg: Value,
) {
    let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
    match msg_type {
        "identity" => {
            let reply = if ctx.is_origin_authorized() {
                json!({
                    "ok": true,
                    "active": true,
                    "active_extension_origin": ctx.caller_origin,
                    "version": BRAND_VERSION,
                })
            } else {
                json!({
                    "ok": true,
                    "active": false,
                    "reason": "native-origin-not-active",
                })
            };
            let _ = out_tx.send(with_request_id(reply, &msg));
        }
        "native_host_capabilities" => {
            let reply = json!({
                "ok": true,
                "capabilities": {
                    "artifact_capture_request_id": true,
                    "mmmux_v2_ipc": true,
                }
            });
            let _ = out_tx.send(with_request_id(reply, &msg));
        }
        "request" => {
            let reply = handle_http_request(ctx, &msg).await;
            let _ = out_tx.send(reply);
        }
        "request_batch" => {
            let reqs = msg
                .get("requests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut responses = Vec::with_capacity(reqs.len());
            for item in &reqs {
                responses.push(handle_http_request(ctx, item).await);
            }
            let _ = out_tx.send(with_request_id(
                json!({
                    "ok": true,
                    "responses": responses,
                }),
                &msg,
            ));
        }
        "stream" | "stream_open" => {
            let stream_id = msg
                .get("stream_id")
                .and_then(Value::as_str)
                .unwrap_or("stream_1")
                .to_owned();
            let _ = out_tx.send(with_request_id(
                json!({
                    "type": "stream_open",
                    "stream_id": stream_id,
                    "status": 200,
                    "transport": "native",
                    "headers": { "content-type": "text/event-stream" },
                }),
                &msg,
            ));
            let initial_state = build_push_state(ctx).await;
            let hello_sse = format!("event: hello\ndata: {}\n\n", initial_state);
            let _ = out_tx.send(encode_sse_chunk(&stream_id, &hello_sse));

            let mut prev_panes: HashMap<String, (String, String, String)> = HashMap::new();
            if let Some(arr) = initial_state.get("agents").and_then(Value::as_array) {
                for a in arr {
                    if let (Some(pane), Some(ws), Some(agent), Some(status)) = (
                        a.get("pane").and_then(Value::as_str),
                        a.get("workspace").and_then(Value::as_str),
                        a.get("agent").and_then(Value::as_str),
                        a.get("status").and_then(Value::as_str),
                    ) {
                        prev_panes.insert(
                            pane.to_owned(),
                            (ws.to_owned(), agent.to_owned(), status.to_owned()),
                        );
                    }
                }
            }
            let mut prev_workspaces: HashSet<String> = HashSet::new();
            if let Some(arr) = initial_state.get("workspaces").and_then(Value::as_array) {
                for w in arr {
                    if let Some(id) = w.get("id").and_then(Value::as_str) {
                        prev_workspaces.insert(id.to_owned());
                    }
                }
            }

            let ctx_bg = Arc::clone(ctx);
            let tx_bg = out_tx.clone();
            let sid_bg = stream_id.clone();
            let handle = tokio::spawn(async move {
                let mut hb = tokio::time::interval(SSE_HEARTBEAT_INTERVAL);
                hb.tick().await;
                let mut poll = tokio::time::interval(SSE_POLL_INTERVAL);
                poll.tick().await;
                let mut seq_counter: u64 = 0;

                loop {
                    tokio::select! {
                        _ = hb.tick() => {
                            if tx_bg.send(encode_sse_chunk(&sid_bg, ": heartbeat\n\n")).is_err() {
                                break;
                            }
                        }
                        _ = poll.tick() => {
                            if !poll_and_emit_sse_transitions(
                                &ctx_bg,
                                &sid_bg,
                                &tx_bg,
                                &mut prev_panes,
                                &mut prev_workspaces,
                                &mut seq_counter,
                            ).await {
                                break;
                            }
                        }
                    }
                }
            });

            if let Some(old) = streams.lock().await.insert(stream_id, handle) {
                old.abort();
            }
        }
        "stream_close" => {
            if let Some(stream_id) = msg.get("stream_id").and_then(Value::as_str)
                && let Some(handle) = streams.lock().await.remove(stream_id)
            {
                handle.abort();
                let _ = out_tx.send(json!({
                    "type": "stream_end",
                    "stream_id": stream_id,
                }));
            }
        }
        _ => {
            let _ = out_tx.send(with_request_id(
                json!({
                    "ok": false,
                    "error": format!("unsupported_native_message_type:{msg_type}"),
                }),
                &msg,
            ));
        }
    }
}

pub async fn run_extension_host(args: &[String]) -> Result<(), String> {
    let ctx = Arc::new(NativeHostContext::from_env_and_args(args)?);
    let streams: Arc<Mutex<HashMap<String, JoinHandle<()>>>> = Arc::new(Mutex::new(HashMap::new()));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    let writer_handle = tokio::task::spawn_blocking(move || {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        while let Some(msg) = out_rx.blocking_recv() {
            if write_native_frame(&mut lock, &msg).is_err() {
                break;
            }
        }
    });

    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<Value>();
    let reader_handle = tokio::task::spawn_blocking(move || {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        while let Ok(Some(msg)) = read_native_frame(&mut lock) {
            if in_tx.send(msg).is_err() {
                break;
            }
        }
    });

    while let Some(msg) = in_rx.recv().await {
        dispatch_native_message(&ctx, &streams, &out_tx, msg).await;
    }

    for (_, handle) in streams.lock().await.drain() {
        handle.abort();
    }
    drop(out_tx);
    let _ = reader_handle.await;
    let _ = writer_handle.await;
    Ok(())
}
