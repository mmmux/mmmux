//! Native zero-config offline stdio MCP server (`mm mcp`).
//!
//! Executes directly against [`HostV2Runtime`] with
//! [`IngressAuthority::LocalLoopbackOrIpc`] — no Herdr TUI and no Cloudflare
//! Edge enrollment required.

use crate::host::HostV2Runtime;
use mmmux_core::brand::{BRAND_CONFIG_DIR_NAME, BRAND_VERSION};
use mmmux_core::consumer_facade::{ToolProfile, detect_tool_profile};
use mmmux_proto::authz::IngressAuthority;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_MCP_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Debug, Clone, Default)]
pub struct StdioMcpOptions {
    pub workspaces: Vec<PathBuf>,
    pub profile: Option<ToolProfile>,
    pub print_config: bool,
    pub offline: bool,
    pub config_dir: Option<PathBuf>,
}

pub fn parse_stdio_args(args: &[String]) -> Result<StdioMcpOptions, String> {
    let mut opts = StdioMcpOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(val) = arg.strip_prefix("--workspace=") {
            opts.workspaces.push(PathBuf::from(val));
            i += 1;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--config-dir=") {
            opts.config_dir = Some(PathBuf::from(val));
            i += 1;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--profile=") {
            opts.profile = Some(match val {
                "pro" => ToolProfile::Pro18,
                "consumer" => ToolProfile::Consumer6,
                other => return Err(format!("unknown profile '{other}' (expected consumer|pro)")),
            });
            i += 1;
            continue;
        }
        match arg {
            "--print-config" => {
                opts.print_config = true;
                i += 1;
            }
            "--offline" => {
                opts.offline = true;
                i += 1;
            }
            "--config-dir" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing path after --config-dir".to_owned())?;
                opts.config_dir = Some(PathBuf::from(raw));
                i += 2;
            }
            "--workspace" | "-w" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing path after --workspace".to_owned())?;
                opts.workspaces.push(PathBuf::from(raw));
                i += 2;
            }
            "--profile" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value after --profile".to_owned())?;
                opts.profile = Some(match raw.as_str() {
                    "pro" => ToolProfile::Pro18,
                    "consumer" => ToolProfile::Consumer6,
                    other => {
                        return Err(format!("unknown profile '{other}' (expected consumer|pro)"));
                    }
                });
                i += 2;
            }
            other => return Err(format!("unknown mcp option '{other}'")),
        }
    }
    Ok(opts)
}

pub fn ensure_local_device_id(config_dir: &Path) -> String {
    let id_file = config_dir.join("local-device-id");
    if let Ok(meta) = fs::symlink_metadata(&id_file)
        && !meta.file_type().is_symlink()
        && let Ok(existing) = fs::read_to_string(&id_file)
    {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let _ = fs::create_dir_all(config_dir);
    let mut rnd = [0u8; 16];
    let _ = getrandom::fill(&mut rnd);
    let mut generated = String::with_capacity(10 + 32);
    generated.push_str("dev_local_");
    for b in rnd {
        use std::fmt::Write as _;
        let _ = write!(&mut generated, "{b:02x}");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut opts = fs::OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        match opts.open(&id_file) {
            Ok(mut f) => {
                let _ = f.write_all(format!("{generated}\n").as_bytes());
                return generated;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::symlink_metadata(&id_file)
                    && !meta.file_type().is_symlink()
                    && let Ok(existing) = fs::read_to_string(&id_file)
                {
                    let trimmed = existing.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
            Err(_) => {}
        }
    }
    #[cfg(not(unix))]
    {
        if fs::write(&id_file, format!("{generated}\n")).is_ok() {
            return generated;
        }
    }
    generated
}

pub fn default_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MMMUX_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join(BRAND_CONFIG_DIR_NAME);
    }
    std::env::temp_dir().join(BRAND_CONFIG_DIR_NAME)
}

pub async fn handle_jsonrpc_request(
    runtime: &Arc<HostV2Runtime>,
    device_id: &str,
    default_profile: Option<ToolProfile>,
    req: Value,
) -> Option<Value> {
    handle_jsonrpc_request_with_caller(runtime, device_id, default_profile, "local_stdio", req)
        .await
}

pub async fn handle_jsonrpc_request_with_caller(
    runtime: &Arc<HostV2Runtime>,
    device_id: &str,
    default_profile: Option<ToolProfile>,
    caller_principal: &str,
    req: Value,
) -> Option<Value> {
    if req.is_array() {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "code": -32600,
                "message": "Invalid Request: JSON-RPC batching is not supported"
            }
        }));
    }
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if method == "notifications/initialized" || id.is_none() {
        return None;
    }
    let req_id = id.unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let protocol = SUPPORTED_MCP_PROTOCOL_VERSIONS
                .iter()
                .copied()
                .find(|v| *v == requested)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": protocol,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "mmmux",
                        "version": BRAND_VERSION
                    }
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })),
        "tools/list" => {
            let profile = default_profile.unwrap_or_else(|| detect_tool_profile(None, Some("pro")));
            let tools = match profile {
                ToolProfile::Consumer6 => {
                    let mut list = runtime.consumer_tool_catalog();
                    list.extend([
                        json!({
                            "name": "task_events",
                            "description": "Pull incremental task status transition events after since_cursor.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "since_cursor": { "type": "integer", "minimum": 0 },
                                    "task_ids": { "type": "array", "items": { "type": "string" } },
                                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                                }
                            }
                        }),
                        json!({
                            "name": "task_wait",
                            "description": "Wait up to timeout_ms (server-clamped <=45000ms to stay safely inside 60s client MCP limits) for any task terminal transition, returning still_running cleanly on timeout.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "task_ids": { "type": "array", "items": { "type": "string" } },
                                    "since_cursor": { "type": "integer", "minimum": 0 },
                                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 60000 }
                                },
                                "required": ["task_ids"]
                            }
                        }),
                    ]);
                    list
                }
                ToolProfile::Pro18 => {
                    let mut list = runtime.consumer_tool_catalog();
                    list.extend([
                        json!({
                            "name": "mmmux_fs_list",
                            "description": "List entries inside an authorized workspace directory.",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "path": { "type": "string" } },
                                "required": ["path"]
                            }
                        }),
                        json!({
                            "name": "mmmux_fs_read",
                            "description": "Read one file slice (path) or up to 32 file slices in one call (reads[]).",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "path": { "type": "string" },
                                    "start_line": { "type": "integer", "minimum": 1 },
                                    "end_line": { "type": "integer", "minimum": 1 },
                                    "reads": {
                                        "type": "array",
                                        "maxItems": 32,
                                        "minItems": 1,
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "path": { "type": "string" },
                                                "start_line": { "type": "integer", "minimum": 1 },
                                                "end_line": { "type": "integer", "minimum": 1 }
                                            },
                                            "required": ["path"]
                                        }
                                    }
                                }
                            }
                        }),
                        json!({
                            "name": "mmmux_fs_write",
                            "description": "Write a file inside an authorized workspace directory.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "path": { "type": "string" },
                                    "content": { "type": "string" }
                                },
                                "required": ["path", "content"]
                            }
                        }),
                    ]);
                    list
                }
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            if matches!(tool_name, "task_events" | "task_wait") {
                if runtime.guard.kill_switch.is_engaged() {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": "mmmux kill switch is engaged" }],
                            "structuredContent": {
                                "ok": false,
                                "code": "kill_switch_engaged",
                                "message": "mmmux kill switch is engaged"
                            }
                        }
                    }));
                }
                let since_cursor = args
                    .get("since_cursor")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let task_ids: Option<Vec<String>> =
                    args.get("task_ids").and_then(Value::as_array).map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.trim().to_owned()))
                            .filter(|s| !s.is_empty())
                            .collect()
                    });
                let resp = if tool_name == "task_events" {
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                    let (latest_cursor, has_more, events) = runtime
                        .ipc_state
                        .query_local_task_events(since_cursor, true, task_ids.as_deref(), limit);
                    json!({
                        "latest_cursor": latest_cursor,
                        "has_more": has_more,
                        "events": events
                    })
                } else {
                    let timeout_ms = args
                        .get("timeout_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(mmmux_proto::orchestration::DEFAULT_TASK_WAIT_TIMEOUT_MS)
                        .clamp(1, mmmux_proto::orchestration::MAX_TASK_WAIT_TIMEOUT_MS);
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
                    loop {
                        let (latest_cursor, _has_more, events) = runtime
                            .ipc_state
                            .query_local_task_events(since_cursor, true, task_ids.as_deref(), 50);
                        let terminal: Vec<_> = events
                            .into_iter()
                            .filter(|e| e.status.is_terminal())
                            .collect();
                        if !terminal.is_empty() {
                            let cur = terminal
                                .last()
                                .map(|e| e.local_seq)
                                .unwrap_or(latest_cursor);
                            break json!({
                                "outcome": "terminal",
                                "cloud_cursor": cur,
                                "timed_out": false,
                                "events": terminal
                            });
                        }
                        if std::time::Instant::now() >= deadline {
                            break json!({
                                "outcome": "still_running",
                                "cloud_cursor": latest_cursor,
                                "timed_out": true,
                                "events": []
                            });
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                };
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&resp).unwrap_or_default()
                        }],
                        "structuredContent": resp
                    }
                }));
            }

            if tool_name == "list_computers" {
                if runtime.guard.kill_switch.is_engaged() {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": "mmmux kill switch is engaged" }],
                            "structuredContent": {
                                "ok": false,
                                "code": "kill_switch_engaged",
                                "message": "mmmux kill switch is engaged"
                            }
                        }
                    }));
                }
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&json!({
                                "devices": [{
                                    "device_id": device_id,
                                    "transport": "local_stdio",
                                    "online": true
                                }]
                            })).unwrap_or_default()
                        }],
                        "structuredContent": {
                            "devices": [{
                                "device_id": device_id,
                                "transport": "local_stdio",
                                "online": true
                            }]
                        }
                    }
                }));
            }

            let result = runtime
                .execute_admitted_tool_call_arc(
                    &IngressAuthority::LocalLoopbackOrIpc,
                    req_id.clone(),
                    tool_name,
                    &args,
                    default_profile,
                    caller_principal,
                    device_id,
                    None,
                    Duration::from_secs(5),
                )
                .await;
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": result
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("method not found: {method}")
            }
        })),
    }
}

async fn flush_local_audit_to_daemon(runtime: &HostV2Runtime, config_dir: &Path) {
    let batch = runtime.drain_local_audit_events(64);
    if batch.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        let sock_path = config_dir.join(mmmux_core::brand::BRAND_IPC_SOCKET_NAME);
        if !sock_path.exists() {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(150), async move {
            if let Ok(mut client) = mmmux_core::ipc::IpcClient::connect_unix(&sock_path).await {
                let _ = client
                    .call("audit.ingest_local", json!({ "events": batch }))
                    .await;
            }
        })
        .await;
    }
    #[cfg(not(unix))]
    {
        let _ = config_dir;
    }
}

pub async fn run_stdio(opts: StdioMcpOptions) -> Result<(), String> {
    if opts.print_config {
        let cfg = json!({
            "mcpServers": {
                "mmmux": {
                    "command": "mm",
                    "args": ["mcp"]
                }
            }
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    let config_dir = opts.config_dir.clone().unwrap_or_else(default_config_dir);
    let device_id = ensure_local_device_id(&config_dir);
    let runtime = Arc::new(HostV2Runtime::new(
        crate::pool_slot::CrossDevicePoolSlot::default(),
        Some(device_id.clone()),
    ));
    for ws in &opts.workspaces {
        runtime.authorize_workspace(ws)?;
    }

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let raw = line.map_err(|e| format!("stdin read failed: {e}"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(stdout, "{err}").map_err(|we| we.to_string())?;
                stdout.flush().map_err(|fe| fe.to_string())?;
                continue;
            }
        };
        if let Some(resp) = handle_jsonrpc_request(&runtime, &device_id, opts.profile, req).await {
            writeln!(stdout, "{resp}").map_err(|we| we.to_string())?;
            stdout.flush().map_err(|fe| fe.to_string())?;
        }
        flush_local_audit_to_daemon(&runtime, &config_dir).await;
    }
    flush_local_audit_to_daemon(&runtime, &config_dir).await;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use mmmux_core::ipc::IpcServer;

    #[tokio::test]
    async fn mcp_stdio_flushes_local_audit_events_to_mmmuxd_sock() {
        let dir = PathBuf::from("/tmp").join(format!(
            "mm_sa_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join(mmmux_core::brand::BRAND_IPC_SOCKET_NAME);

        let daemon_rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_daemon_ipc".to_owned()),
        ));
        let ipc_handle = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt.ipc_state))
            .await
            .unwrap()
            .spawn();

        let stdio_rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_stdio_child".to_owned()),
        ));
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "mmmux_methods",
                "arguments": {}
            }
        });
        let resp = handle_jsonrpc_request(&stdio_rt, "dev_stdio_child", None, req)
            .await
            .unwrap();
        assert!(resp.get("result").is_some());

        flush_local_audit_to_daemon(&stdio_rt, &dir).await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let drained = daemon_rt.drain_local_audit_events(16);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].tool_name, "mmmux_methods");
        assert_eq!(drained[0].route, "LocalStdio");

        ipc_handle.shutdown().await;
        let _ = fs::remove_dir_all(&dir);
    }
}
