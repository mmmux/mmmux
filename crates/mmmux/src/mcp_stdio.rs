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

fn readonly_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false,
    })
}

fn write_local_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false,
    })
}

fn exec_open_world_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": true,
    })
}

/// Complete Pro profile MCP `tools/list` catalog (21 tools), matching
/// `contracts/mmmux-v2-shared-contract.json` (`mcp_core_tools.pro18`).
pub fn pro_tool_catalog() -> Vec<Value> {
    type ToolSpec = (&'static str, &'static str, Value, fn() -> Value);
    let specs: &[ToolSpec] = &[
        (
            "mmmux_devices",
            "List enrolled computers with online state, route mode, guard_mode (read_only|sandbox|full_access), and kill_switch. Whenever >1 device is online, pass `computer` explicitly on downstream calls.",
            json!({
                "type": "object",
                "properties": {}
            }),
            readonly_annotations,
        ),
        (
            "mmmux_inspect",
            "Single-call composite runtime snapshot (device, guard mode, local backends, working/blocked sessions, terminals, optional git & redacted tails). Pass `targets=[\"hc:t2ny\"]` with `include_tail_lines=40` to read a specific worker's clean tail directly without calling `mmmux_call(\"mmmux.terminals.read\")`; distinguish `direct_enrolled` (set `computer`) vs `hc_remote` (`target=\"<machine>/<pane>\"`).",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Target device name or ID when multiple direct_enrolled computers are online." },
                    "targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Filter terminals by address or name (e.g. t2m2 or machine/pane)."
                    },
                    "status_filter": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Filter terminals by status (working, blocked, idle, done, failed)."
                    },
                    "local_only": {
                        "type": "boolean",
                        "description": "When true, restrict results to local direct terminals (exclude hc_remote relays)."
                    },
                    "include_tail_lines": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 80,
                        "description": "ANSI-stripped recent output lines per matched terminal (0-80)."
                    },
                    "include_git": {
                        "type": "boolean",
                        "description": "Include bounded git status/HEAD summary for authorized local terminal cwds."
                    },
                    "include_ended": {
                        "type": "boolean",
                        "description": "When true, include ended/destroyed sessions in kernel_sessions (default false)."
                    }
                }
            }),
            readonly_annotations,
        ),
        (
            "mmmux_methods",
            "List low-level RPC methods callable through `mmmux_call`, including terminal send/read/interrupt and agent task dispatch/reply/stop.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." }
                }
            }),
            readonly_annotations,
        ),
        (
            "mmmux_since",
            "Fetch incremental runtime events and refreshed agent transitions after sequence `since` for lightweight delta checks instead of full snapshots.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "since": { "type": "integer", "minimum": 0, "description": "Last seen event sequence cursor." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum events to return (default 50)." }
                }
            }),
            readonly_annotations,
        ),
        (
            "mmmux_fs_list",
            "List entries inside an authorized workspace directory before targeted searches or batched `mmmux_fs_read(reads=[...])` calls.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "path": { "type": "string", "description": "Authorized directory path to list." }
                },
                "required": ["path"]
            }),
            readonly_annotations,
        ),
        (
            "mmmux_fs_read",
            "Read one file slice (`path`) or batch up to 32 file slices in a single call (`reads[]`) to conserve step budget.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "path": { "type": "string", "description": "Single file path (omit when using reads[])." },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 },
                    "reads": {
                        "type": "array",
                        "maxItems": 32,
                        "minItems": 1,
                        "description": "Batch up to 32 `{path, start_line?, end_line?}` slices in one call.",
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
            }),
            readonly_annotations,
        ),
        (
            "mmmux_fs_grep",
            "Search text or regex matches across an authorized directory to pinpoint exact files and line numbers before batched reads.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "pattern": { "type": "string", "description": "Search pattern." },
                    "path": { "type": "string", "description": "Optional subdirectory within an authorized workspace." }
                },
                "required": ["pattern"]
            }),
            readonly_annotations,
        ),
        (
            "mmmux_fs_image",
            "Read a supported image file (PNG/JPEG/GIF/WebP) from an authorized workspace for visual inspection.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "path": { "type": "string", "description": "Image file path." }
                },
                "required": ["path"]
            }),
            readonly_annotations,
        ),
        (
            "mmmux_skill",
            "Call `mmmux_skill(action=\"load\")` first on complex or multi-machine tasks to load the orchestration handbook; pass `action=\"list\"` or `name=\"references/<file>.md\"` for on-demand guides.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "action": { "type": "string", "description": "load, read (default), list, or manifest." },
                    "name": { "type": "string", "description": "Optional asset name: SKILL.md, manifest.json, or references/<file>.md." }
                }
            }),
            readonly_annotations,
        ),
        (
            "mmmux_fs_write",
            "Write a full file inside an authorized workspace. If `approval_pending` is returned, ask the human to approve and retry with `approval_id`; on `upgrade_required`, report clearly to the human.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["path", "content"]
            }),
            write_local_annotations,
        ),
        (
            "mmmux_fs_edit",
            "Replace exact text in a file inside an authorized workspace. If `approval_pending`, resume with `approval_id` after approval; if `upgrade_required`, notify the human.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["path"]
            }),
            write_local_annotations,
        ),
        (
            "mmmux_fs_patch",
            "Apply a unified diff patch across authorized workspace files. If `approval_pending`, resume with `approval_id` after approval; if `upgrade_required`, notify the human.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "patch": { "type": "string" },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["patch"]
            }),
            write_local_annotations,
        ),
        (
            "mmmux_exec",
            "Run a short synchronous shell command; for long builds/tests use `mmmux_exec_start` -> `task_wait(timeout_ms<=45000)` -> `mmmux_exec_read` (no `sleep` loops). Resume `approval_pending` with `approval_id`.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "command": { "type": "string" },
                    "cwd": { "type": "string", "description": "Working directory inside an authorized workspace." },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["command"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_exec_start",
            "Start an async background command returning `run_id`; wait via `task_wait(task_ids=[run_id], timeout_ms<=45000)` then read via `mmmux_exec_read(run_id, offset, max_bytes)` (never shell `sleep`-poll). Resume `approval_pending` with `approval_id`.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "command": { "type": "string" },
                    "cwd": { "type": "string", "description": "Working directory inside an authorized workspace." },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["command"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_exec_read",
            "Read status and paginated UTF-8 output (`offset`, `max_bytes` 1-262144) for a `run_id` from `mmmux_exec_start`. Call after `task_wait` reports terminal state or `still_running`.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "run_id": { "type": "string", "description": "Job ID returned by mmmux_exec_start." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Byte offset for paginated output." },
                    "max_bytes": { "type": "integer", "minimum": 1, "maximum": 262144, "description": "Max UTF-8 bytes per page (1-262144)." }
                },
                "required": ["run_id"]
            }),
            readonly_annotations,
        ),
        (
            "mmmux_exec_kill",
            "Stop a running background command by `run_id`. If `approval_pending`, resume with `approval_id` after human approval; if `upgrade_required`, notify the human.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "run_id": { "type": "string" },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["run_id"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_prompt",
            "Dispatch a prompt to a coding agent pane (`direct_enrolled`: pass `computer`; `hc_remote`: pass `target=\"<machine>/<pane>\"`). Then wait via `task_wait(timeout_ms<=45000)` or yield to `[mmmux wake]`; resume `approval_pending` with `approval_id`.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Target direct_enrolled device when >1 computer is online." },
                    "target": { "type": "string", "description": "Agent pane address or name; accepts `<kernel>:<native_id>` (hc/rex/tmux/mm_native) or `<machine>/<pane>` for hc_remote." },
                    "kernel": { "type": "string", "description": "Optional kernel to spawn on when no target is supplied (hc|rex|tmux|mm_native)." },
                    "command": { "type": "array", "items": { "type": "string" }, "description": "Optional command argv when spawning a new kernel session." },
                    "agent": { "type": "string", "description": "Optional agent kind hint (codex|claude|agy|pi|opencode|shell)." },
                    "parent_session_id": { "type": "string", "description": "Optional parent session ID to attach a spawned_by edge in SessionGraph." },
                    "workspace": { "type": "string", "description": "Optional working directory path when spawning a new session." },
                    "name": { "type": "string", "description": "Optional display name/title for a newly spawned session." },
                    "prompt": { "type": "string", "description": "Scoped task instruction with acceptance criteria." },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["prompt"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_tell",
            "Deliver a structured message to another session for a handoff or review. Records a metadata-only communication edge and optionally waits for a redacted completion receipt. Resume approval_pending with approval_id.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Target enrolled computer." },
                    "target": { "type": "string", "description": "Session ID (hc, rex, tmux, mm_native) or terminal name." },
                    "message": { "type": "string", "description": "Handoff, review request, or reply to deliver." },
                    "from_session_id": { "type": "string", "description": "Sending session ID; defaults to the calling session when known." },
                    "reply_to": { "type": "string", "description": "Optional reply reference passed in the message envelope." },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": mmmux_core::ipc::MAX_TELL_WAIT_MS, "description": "Optional completion wait in milliseconds. Omit or pass 0 for a delivery-only receipt." },
                    "approval_id": { "type": "string", "description": "Single-use ticket for resuming an approved delivery." }
                },
                "required": ["target", "message"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_spawn",
            "Launch a visible, persistent coding worker or subagent (e.g. codex, claude, agy, pi, opencode, shell) and deliver its initial task. Automatically associates the worker with the current session in the parent-child task tree and returns a workbench deep-link.",
            json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "Coding agent or runtime to launch (codex|claude|agy|pi|opencode|shell)." },
                    "task": { "type": "string", "description": "Initial scoped task instruction to deliver to the spawned worker." },
                    "workspace": { "type": "string", "description": "Optional working directory path for the worker." },
                    "parent_session_id": { "type": "string", "description": "Optional parent session ID; defaults to the caller's current session context." },
                    "name": { "type": "string", "description": "Optional human-readable title/name for the worker session." },
                    "kernel": { "type": "string", "description": "Optional session kernel (hc|rex|tmux|mm_native)." },
                    "command": { "type": "array", "items": { "type": "string" }, "description": "Optional explicit command argv override." },
                    "computer": { "type": "string", "description": "Target direct_enrolled device when >1 computer is online." },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["agent", "task"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_stop",
            "Stop or interrupt a running coding worker or task session by target (`<kernel>:<native_id>` or terminal address). Pass `force=true` to terminate immediately; resume `approval_pending` with `approval_id`.",
            json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Target worker session ID (`<kernel>:<native_id>`) or terminal address." },
                    "force": { "type": "boolean", "description": "When true, forcefully kill the session instead of sending interrupt." },
                    "computer": { "type": "string", "description": "Target direct_enrolled device when >1 computer is online." },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["target"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_consult",
            "Consult a cloud frontier SOTA expert sidecar (advisor, reviewer, or researcher) without leaving your current session. Proactively call this during complex architecture planning, after 2 consecutive debugging dead-ends, or for pre-signoff security/concurrency review. Local context files and git diffs are automatically redacted before leaving the workstation.",
            json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "enum": ["advisor", "reviewer", "researcher"], "description": "Consult persona: advisor (architecture/design), reviewer (code/security/concurrency review), researcher (technical investigation)." },
                    "question": { "type": "string", "description": "Focused question or review brief for the SOTA expert." },
                    "tier": { "type": "string", "enum": ["sota_balanced", "sota_deep", "sota_fast_research"], "description": "Reasoning/cost tier (default: sota_balanced)." },
                    "model_family_hint": { "type": "string", "enum": ["auto", "claude", "gpt", "gemini", "grok"], "description": "Optional preferred frontier model family (default: auto)." },
                    "settled_constraints": { "type": "string", "description": "Optional non-negotiable constraints already decided." },
                    "context_files": { "type": "array", "items": { "type": "string" }, "description": "Optional local file paths to read and redact locally before consulting." },
                    "include_git_diff": { "type": "boolean", "description": "When true, attach a bounded redacted git diff from the workspace." },
                    "session_id": { "type": "string", "description": "Optional existing cloud:sota_<id> session ID for multi-turn follow-up within the 30-minute in-memory TTL." },
                    "wait_ms": { "type": "integer", "minimum": 1000, "maximum": 45000, "description": "Max synchronous wait in ms (default 25000, max 45000); longer reasoning returns working + session_id for task_wait." },
                    "parent_session_id": { "type": "string", "description": "Optional parent session ID to attach a spawned_by edge in SessionGraph." },
                    "computer": { "type": "string", "description": "Target direct_enrolled device when >1 computer is online." }
                },
                "required": ["role", "question"]
            }),
            exec_open_world_annotations,
        ),
        (
            "mmmux_git",
            "Run a bounded read-only git inspection (`status`, `diff`, or `log`) inside an authorized workspace; prefer `mmmux_inspect(include_git=true)` when also reading pane state.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "action": { "type": "string", "description": "One of: status, diff, log." },
                    "cwd": { "type": "string", "description": "Repository path inside an authorized workspace." }
                },
                "required": ["action"]
            }),
            readonly_annotations,
        ),
        (
            "mmmux_call",
            "Invoke a low-level RPC method discovered via `mmmux_methods` (pass `target=\"<machine>/<pane>\"` inside `params` for hc_remote panes). Resume `approval_pending` with `approval_id`; report `upgrade_required` to the human.",
            json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string", "description": "Optional target device when >1 device is online." },
                    "method": { "type": "string", "description": "RPC method name from mmmux_methods." },
                    "params": { "type": "object" },
                    "approval_id": { "type": "string", "description": "Single-use ticket from approval_pending to resume in-place after human approval." }
                },
                "required": ["method"]
            }),
            exec_open_world_annotations,
        ),
        (
            "task_events",
            "Pull incremental task transition events after `since_cursor` with redacted blocked/done summaries (including `exec` jobs). Prefer `task_wait` or `[mmmux wake]` instead of tight polling.",
            json!({
                "type": "object",
                "properties": {
                    "since_cursor": { "type": "integer", "minimum": 0 },
                    "task_ids": { "type": "array", "items": { "type": "string" } },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }),
            readonly_annotations,
        ),
        (
            "task_wait",
            "Standard wait primitive after `mmmux_prompt` or `mmmux_exec_start`: wait up to `timeout_ms` (clamped <=45000ms) for a terminal event, returning `still_running` cleanly on timeout. Never shell `sleep`-poll; prefer yielding to `[mmmux wake]`.",
            json!({
                "type": "object",
                "properties": {
                    "task_ids": { "type": "array", "items": { "type": "string" } },
                    "since_cursor": { "type": "integer", "minimum": 0 },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 60000 }
                },
                "required": ["task_ids"]
            }),
            readonly_annotations,
        ),
    ];

    specs
        .iter()
        .map(|(name, desc, schema, ann_fn)| {
            json!({
                "name": name,
                "description": desc,
                "annotations": ann_fn(),
                "inputSchema": schema,
            })
        })
        .collect()
}

/// Build the ready-to-use multi-client config JSON emitted by `mm mcp --print-config`.
pub fn build_print_config_json() -> Value {
    json!({
        "mcpServers": {
            "mmmux": {
                "command": "mm",
                "args": ["mcp"]
            }
        },
        "clients": {
            "claude_code": {
                "cli": "claude mcp add mmmux -- mm mcp --workspace /path/to/repo",
                "json": {
                    "mcpServers": {
                        "mmmux": {
                            "command": "mm",
                            "args": ["mcp", "--workspace", "/path/to/repo"]
                        }
                    }
                }
            },
            "codex": {
                "toml": "[mcp_servers.mmmux]\ncommand = \"mm\"\nargs = [\"mcp\", \"--workspace\", \"/path/to/repo\"]"
            },
            "cursor": {
                "json": {
                    "mcpServers": {
                        "mmmux": {
                            "command": "mm",
                            "args": ["mcp", "--workspace", "/path/to/repo"]
                        }
                    }
                }
            },
            "mira": {
                "json": {
                    "mcpServers": {
                        "mmmux": {
                            "command": "mm",
                            "args": ["mcp", "--profile", "pro", "--workspace", "/path/to/repo"]
                        }
                    }
                }
            },
            "remote_oauth": {
                "url": "https://app.mmmux.com/mcp",
                "auth": "oauth_2_1_pkce_or_scoped_pat",
                "note": "Remote OAuth 2.1 endpoint negotiates Pro or Consumer tools automatically. For least-privilege automation, scope PATs with allowed_devices, allowed_tools, and allowed_workspace_prefixes."
            }
        },
        "diagnostics": [
            "mm --version",
            "mm status --json",
            "mm computers --json",
            "mm native-host status --json",
            "mm mcp --workspace /path/to/repo"
        ],
        "orchestration_hints": [
            "Call mmmux_skill(action=\"load\") first for complex or multi-machine runs.",
            "Use composite mmmux_inspect(targets, status_filter, local_only, include_tail_lines, include_git) instead of multi-step polling.",
            "Distinguish direct_enrolled (pass `computer`) from hc_remote (`target=\"<machine>/<pane>\"`).",
            "Batch file reads with mmmux_fs_read(reads=[...]) (up to 32 slices per call).",
            "For async tasks use mmmux_prompt/mmmux_exec_start -> task_wait(timeout_ms<=45000) -> mmmux_exec_read/task_events; never shell sleep-poll and prefer yielding to [mmmux wake].",
            "On approval_pending, surface the ticket to the human and retry with approval_id; on upgrade_required, explain clearly to the human."
        ]
    })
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
                            "description": "Pull incremental task transition events after `since_cursor` with redacted blocked/done summaries. Prefer `task_wait` or `[mmmux wake]` instead of tight polling.",
                            "annotations": readonly_annotations(),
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
                            "description": "Wait up to `timeout_ms` (server-clamped <=45000ms) for any task terminal transition, returning `still_running` cleanly on timeout. Never shell `sleep`-poll; prefer yielding to `[mmmux wake]`.",
                            "annotations": readonly_annotations(),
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
                ToolProfile::Pro18 => pro_tool_catalog(),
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
                    crate::host::refresh_kernel_transitions(runtime).await;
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
                        tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
                    let mut cursor = since_cursor;
                    loop {
                        // Register before reading the ledger so a completion published
                        // between the read and the await cannot be missed.
                        let changed = runtime.ipc_state.task_event_notify.notified();
                        let (latest_cursor, has_more, events) = runtime
                            .ipc_state
                            .query_local_task_events(cursor, true, task_ids.as_deref(), 50);
                        cursor = latest_cursor;
                        let terminal: Vec<_> = events
                            .into_iter()
                            .filter(|e| e.status.is_terminal())
                            .collect();
                        if let Some(last) = terminal.last() {
                            break json!({
                                "outcome": "terminal",
                                "cloud_cursor": last.local_seq,
                                "timed_out": false,
                                "events": terminal
                            });
                        }
                        if tokio::time::Instant::now() >= deadline {
                            break json!({
                                "outcome": "still_running",
                                "cloud_cursor": cursor,
                                "timed_out": true,
                                "events": []
                            });
                        }
                        if !has_more {
                            // Recheck once at the deadline for events racing the timer.
                            let _ = tokio::time::timeout_at(deadline, changed).await;
                        }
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

            if matches!(tool_name, "list_computers" | "mmmux_devices") {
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
                let authorized_workspaces = runtime
                    .guard
                    .authorized_workspaces
                    .lock()
                    .map(|roots| roots.clone())
                    .unwrap_or_default();
                let (guard_mode, kill_switch) =
                    crate::host::derive_guard_mode(runtime, unix_now_sec(), &authorized_workspaces);
                let local_name = local_hostname();
                let mut devices = vec![json!({
                    "device_id": device_id,
                    "device_name": local_name,
                    "this_machine": true,
                    "is_caller_host": true,
                    "route": "local_ipc",
                    "transport": "local_ipc",
                    "online": true,
                    "guard_mode": guard_mode,
                    "kill_switch": kill_switch
                })];
                if let Ok(peers) = runtime.ipc_state.computers.read() {
                    for peer in peers.iter() {
                        if peer.device_id == device_id {
                            continue;
                        }
                        let route_label = match peer.route {
                            mmmux_core::direct_pool_port::DirectRoute::UserSpaceEasyTier => {
                                "lan_direct"
                            }
                            mmmux_core::direct_pool_port::DirectRoute::TailnetDirect => {
                                "tailnet_direct"
                            }
                            mmmux_core::direct_pool_port::DirectRoute::ManagedCloudRelay
                            | mmmux_core::direct_pool_port::DirectRoute::DiyCloudflareEdge => {
                                "cloud_relay"
                            }
                        };
                        devices.push(json!({
                            "device_id": peer.device_id,
                            "device_name": peer.name,
                            "os": peer.os,
                            "this_machine": false,
                            "is_caller_host": false,
                            "route": route_label,
                            "transport": route_label,
                            "online": peer.online,
                            "rtt_ms": peer.rtt_ms,
                        }));
                    }
                }
                let payload = json!({
                    "caller_device_id": device_id,
                    "devices": devices,
                    "computers": devices,
                });
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                        }],
                        "structuredContent": payload
                    }
                }));
            }

            // Superset local gateway: if `computer` explicitly targets a remote peer
            // known to the resident daemon, transparently forward via the cross-device
            // pool (LAN/Tailnet direct or Cloud Relay). Local targets stay 100% on Unix IPC.
            if let Some(target_computer) = args
                .get("computer")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let local_name = local_hostname();
                let targets_self = target_computer == device_id
                    || target_computer.eq_ignore_ascii_case(&local_name);
                if !targets_self {
                    let remote_peer = runtime.ipc_state.computers.read().ok().and_then(|list| {
                        let mut matches = list.iter().filter(|c| {
                            c.device_id != device_id
                                && (c.device_id == target_computer
                                    || c.name.eq_ignore_ascii_case(target_computer))
                        });
                        let peer = matches.next()?;
                        if tool_name == "mmmux_tell" && (!peer.online || matches.next().is_some()) {
                            return None;
                        }
                        Some(peer.clone())
                    });
                    if let Some(peer) = remote_peer {
                        use mmmux_core::direct_pool_port::{
                            CrossDeviceDispatchRequest, CrossDeviceOutcome,
                            classify_dispatch_mutation,
                        };
                        let payload_val = json!({ "name": tool_name, "arguments": args });
                        let (is_mutating, dedupe_kind) =
                            classify_dispatch_mutation("tools/call", &payload_val);
                        let disp_req = CrossDeviceDispatchRequest {
                            target_device_or_alias: peer.device_id.clone(),
                            client_request_id: format!("stdio_{}_{}", unix_now_sec(), req_id),
                            is_mutating,
                            required_dedupe_kind: dedupe_kind.to_owned(),
                            method: "tools/call".to_owned(),
                            payload: payload_val,
                        };
                        let pool_adapter = Arc::clone(&runtime.pool_adapter);
                        let outcome = tokio::task::spawn_blocking(move || {
                            tokio::runtime::Handle::current()
                                .block_on(pool_adapter.dispatch_async(&disp_req))
                        })
                        .await
                        .unwrap_or_else(|e| {
                            CrossDeviceOutcome::NotDelivered {
                                route: mmmux_core::direct_pool_port::DirectRoute::ManagedCloudRelay,
                                reason: format!("spawn_blocking join error: {e}"),
                            }
                        });
                        return Some(match outcome {
                            CrossDeviceOutcome::Delivered { result, .. } => json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": result,
                            }),
                            CrossDeviceOutcome::NotDelivered { reason, .. }
                            | CrossDeviceOutcome::PostSendUnknownFailClosed { reason, .. }
                            | CrossDeviceOutcome::InFlightDuplicate { reason, .. }
                            | CrossDeviceOutcome::DedupeCapacityExhausted { reason, .. } => json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {
                                    "isError": true,
                                    "content": [{ "type": "text", "text": format!("cross-device dispatch to {} failed: {reason}", peer.name) }],
                                    "structuredContent": {
                                        "ok": false,
                                        "code": "remote_dispatch_failed",
                                        "target_device_id": peer.device_id,
                                        "message": reason,
                                    }
                                }
                            }),
                        });
                    }
                    if tool_name == "mmmux_tell" {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "isError": true,
                                "content": [{ "type": "text", "text": "Target computer is unavailable or ambiguous. Use an online device ID." }],
                                "structuredContent": { "ok": false, "code": "remote_dispatch_failed" }
                            }
                        }));
                    }
                }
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

fn local_hostname() -> String {
    #[cfg(unix)]
    {
        crate::cloud_client::hostname()
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_owned())
    }
}

fn unix_now_sec() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn detect_caller_parent_session_from_env() -> Option<String> {
    for var in [
        mmmux_core::session_kernel::ENV_SESSION_ID,
        mmmux_core::session_kernel::ENV_PARENT_SESSION_ID,
        "HC_TERMINAL",
        "HC_TERMINAL_ID",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("mmmux") {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(unix)]
async fn connect_verified_resident_daemon(config_dir: &Path) -> Option<mmmux_core::ipc::IpcClient> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let sock_path = config_dir.join(mmmux_core::brand::BRAND_IPC_SOCKET_NAME);
    let meta = std::fs::symlink_metadata(&sock_path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o600 {
        return None;
    }
    // Verify same-UID ownership on the socket file (peer_cred is additionally
    // enforced by mmmuxd on the server side of accept()).
    let my_uid = unsafe { libc::geteuid() };
    if meta.uid() != my_uid {
        return None;
    }
    tokio::time::timeout(
        Duration::from_millis(200),
        mmmux_core::ipc::IpcClient::connect_unix(&sock_path),
    )
    .await
    .ok()?
    .ok()
}

#[cfg(not(unix))]
async fn connect_verified_resident_daemon(
    _config_dir: &Path,
) -> Option<mmmux_core::ipc::IpcClient> {
    None
}

fn profile_to_wire_str(profile: Option<ToolProfile>) -> Option<String> {
    profile.map(|p| match p {
        ToolProfile::Consumer6 => "consumer".to_owned(),
        ToolProfile::Pro18 => "pro".to_owned(),
    })
}

async fn try_delegate_to_resident_daemon(
    client_slot: &mut Option<mmmux_core::ipc::IpcClient>,
    config_dir: &Path,
    opts: &StdioMcpOptions,
    caller_parent_session: Option<&str>,
    req: &Value,
) -> Option<Option<Value>> {
    let payload = json!({
        "request": req,
        "profile": profile_to_wire_str(opts.profile),
        "caller_principal": "local_stdio",
        "workspaces": opts
            .workspaces
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "caller_parent_session": caller_parent_session,
    });
    for attempt in 0..2 {
        if client_slot.is_none() {
            *client_slot = connect_verified_resident_daemon(config_dir).await;
        }
        let client = client_slot.as_mut()?;
        match client.call("mcp.jsonrpc", payload.clone()).await {
            Ok(result) => {
                let inner = result.get("response").cloned().filter(|v| !v.is_null());
                return Some(inner);
            }
            Err(err) => {
                // Older daemon without `mcp.jsonrpc` or auth rejection -> fall back locally.
                if err.code == mmmux_core::ipc::ERR_METHOD_NOT_FOUND
                    || err.code == mmmux_core::ipc::ERR_ORIGIN_FORBIDDEN
                {
                    *client_slot = None;
                    return None;
                }
                *client_slot = None;
                if req.pointer("/params/name").and_then(Value::as_str) == Some("mmmux_tell") {
                    return Some(Some(json!({
                        "jsonrpc": "2.0",
                        "id": req.get("id"),
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": "Tell delivery could not be confirmed" }],
                            "structuredContent": { "ok": false, "code": "post_send_unknown_fail_closed" }
                        }
                    })));
                }
                if attempt == 0 {
                    continue;
                }
                return None;
            }
        }
    }
    None
}

pub async fn run_stdio(opts: StdioMcpOptions) -> Result<(), String> {
    if opts.print_config {
        let cfg = build_print_config_json();
        println!(
            "{}",
            serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    let config_dir = opts.config_dir.clone().unwrap_or_else(default_config_dir);
    let device_id = ensure_local_device_id(&config_dir);
    let caller_parent_session = detect_caller_parent_session_from_env();
    // Prefer the resident `mmmuxd.sock` daemon (0600 + same-UID peer_cred) so all
    // local IDE/Agent clients share one SessionGraph, MmNativeKernel, Guard, and pool.
    let mut resident_client = connect_verified_resident_daemon(&config_dir).await;
    let mut fallback_runtime: Option<Arc<HostV2Runtime>> = None;
    let mut fallback_sampler = None;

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

        let delegated = try_delegate_to_resident_daemon(
            &mut resident_client,
            &config_dir,
            &opts,
            caller_parent_session.as_deref(),
            &req,
        )
        .await;

        let resp_opt = if let Some(resp) = delegated {
            resp
        } else {
            let rt = match fallback_runtime.as_ref() {
                Some(existing) => Arc::clone(existing),
                None => {
                    let created = Arc::new(HostV2Runtime::new(
                        crate::pool_slot::CrossDevicePoolSlot::default(),
                        Some(device_id.clone()),
                    ));
                    for ws in &opts.workspaces {
                        created.authorize_workspace(ws)?;
                    }
                    let (alive_tx, alive_rx) = tokio::sync::watch::channel(true);
                    let sampler =
                        crate::host::spawn_task_transition_sampler(Arc::clone(&created), alive_rx);
                    fallback_sampler = Some((alive_tx, sampler));
                    fallback_runtime = Some(Arc::clone(&created));
                    created
                }
            };
            let out = handle_jsonrpc_request(&rt, &device_id, opts.profile, req).await;
            flush_local_audit_to_daemon(&rt, &config_dir).await;
            out
        };

        if let Some(resp) = resp_opt {
            writeln!(stdout, "{resp}").map_err(|we| we.to_string())?;
            stdout.flush().map_err(|fe| fe.to_string())?;
        }
    }
    if let Some((alive, sampler)) = fallback_sampler {
        let _ = alive.send(false);
        let _ = sampler.await;
    }
    if let Some(rt) = fallback_runtime.as_ref() {
        flush_local_audit_to_daemon(rt, &config_dir).await;
    }
    Ok(())
}

#[cfg(test)]
mod catalog_tests {
    use super::*;
    use std::collections::BTreeSet;

    const SHARED_CONTRACT: &str = include_str!("../../../contracts/mmmux-v2-shared-contract.json");

    fn assert_profile_matches_contract(tools: &[Value], key: &str) {
        let contract: Value = serde_json::from_str(SHARED_CONTRACT).unwrap();
        let expected = contract["mcp_core_tools"][key].as_array().unwrap();
        assert_eq!(tools.len(), expected.len(), "{key} tool count mismatch");

        let live_names: BTreeSet<&str> =
            tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        let expected_names: BTreeSet<&str> = expected
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(live_names, expected_names, "{key} tool names mismatch");

        for ct in expected {
            let name = ct["name"].as_str().unwrap();
            let lt = tools
                .iter()
                .find(|t| t["name"].as_str() == Some(name))
                .unwrap();
            assert_eq!(
                lt["annotations"]["readOnlyHint"].as_bool().unwrap(),
                ct["read_only"].as_bool().unwrap(),
                "{key}.{name} readOnlyHint mismatch"
            );
            let supports_apr = lt["inputSchema"]["properties"].get("approval_id").is_some();
            assert_eq!(
                supports_apr,
                ct["supports_approval_id"].as_bool().unwrap(),
                "{key}.{name} supports_approval_id mismatch"
            );
            let expected_req: BTreeSet<&str> = ct["required_args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let live_req: BTreeSet<&str> = lt["inputSchema"]
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(|v| v.as_str().unwrap()).collect())
                .unwrap_or_default();
            assert_eq!(
                live_req, expected_req,
                "{key}.{name} required args mismatch"
            );
            assert!(
                lt["description"].as_str().unwrap_or("").len() >= 30,
                "{key}.{name} description too terse"
            );
        }
    }

    #[tokio::test]
    async fn stdio_pro_and_consumer_catalogs_match_shared_contract_0_diff() {
        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_catalog_test".to_owned()),
        ));

        let pro_resp = handle_jsonrpc_request(
            &rt,
            "dev_catalog_test",
            Some(ToolProfile::Pro18),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .await
        .unwrap();
        let pro_tools = pro_resp["result"]["tools"].as_array().unwrap();
        assert_profile_matches_contract(pro_tools, "pro18");

        let joined_pro = serde_json::to_string(pro_tools).unwrap();
        for marker in [
            "mmmux_skill(action=\\\"load\\\")",
            "direct_enrolled",
            "hc_remote",
            "reads[]",
            "task_wait",
            "approval_id",
            "upgrade_required",
            "[mmmux wake]",
        ] {
            assert!(
                joined_pro.contains(marker),
                "pro catalog missing self-teaching marker: {marker}"
            );
        }

        let consumer_resp = handle_jsonrpc_request(
            &rt,
            "dev_catalog_test",
            Some(ToolProfile::Consumer6),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await
        .unwrap();
        let consumer_tools = consumer_resp["result"]["tools"].as_array().unwrap();
        assert_profile_matches_contract(consumer_tools, "consumer6");

        let dev_resp = handle_jsonrpc_request(
            &rt,
            "dev_catalog_test",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "mmmux_devices", "arguments": {} }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            dev_resp["result"]["structuredContent"]["devices"][0]["device_id"],
            "dev_catalog_test"
        );
        assert_eq!(
            dev_resp["result"]["structuredContent"]["devices"][0]["guard_mode"],
            "read_only"
        );
        assert_eq!(
            dev_resp["result"]["structuredContent"]["devices"][0]["kill_switch"],
            false
        );
    }

    #[test]
    fn print_config_json_includes_clients_diagnostics_and_no_personal_paths() {
        let cfg = build_print_config_json();
        assert_eq!(cfg["mcpServers"]["mmmux"]["command"], "mm");
        assert_eq!(cfg["mcpServers"]["mmmux"]["args"], json!(["mcp"]));
        for client in ["claude_code", "codex", "cursor", "mira", "remote_oauth"] {
            assert!(
                cfg["clients"].get(client).is_some(),
                "print-config missing client {client}"
            );
        }
        assert_eq!(
            cfg["clients"]["remote_oauth"]["url"],
            "https://app.mmmux.com/mcp"
        );
        assert!(!cfg["diagnostics"].as_array().unwrap().is_empty());
        assert!(!cfg["orchestration_hints"].as_array().unwrap().is_empty());

        let text = serde_json::to_string(&cfg).unwrap();
        assert!(!text.contains("?profile=pro"));
        assert!(!text.contains("/Users/"));
        assert!(!text.contains("/home/"));
    }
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
