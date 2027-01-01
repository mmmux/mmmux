//! Six kernel-agnostic `mm` CLI fallback subcommand trees (Spec §3):
//! 1. `mm doctor [--json] [--fix]`
//! 2. `mm runtime <check|install|upgrade|adopt>`
//! 3. `mm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]`
//! 4. `mm command <start|list|read|kill>` (SQLite `TaskChannelKind::Exec` ledger)
//! 5. `mm skill <list|load|install|sync>`
//! 6. Session orchestration: `mm ls|spawn|send|tell|watch|wait|stop|graph` (with `mm attach` in `host.rs`)
//!
//! All six trees operate cleanly even when zero external multiplexers (`hc`, `rex`, `tmux`)
//! are installed, using the built-in `mm_native` session store and `SqliteEventLedger`.

use mmmux_core::brand::BRAND_VERSION;
use mmmux_core::channel_adapter::HcCliAdapter;
use mmmux_core::event_ledger::{SqliteEventLedger, generate_uuid_v7};
use mmmux_core::guard::SensitivePathGuard;
#[cfg(unix)]
use mmmux_core::ipc::SESSIONS_TELL_METHOD;
use mmmux_core::ipc::{
    GraphPushEvent, GraphSubscribeFilter, IpcClient, MAX_TELL_WAIT_MS, SessionTellRequest,
    TellTargetState, default_ipc_socket_path,
};
use mmmux_core::secret_redactor::redact_and_truncate_summary;
use mmmux_core::session_kernel::{
    CanonicalSessionId, ENV_SOCKET, KernelKind, SessionKernelRegistry,
};
use mmmux_core::sha256_digest;
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus, TaskStatusEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_EXEC_CAPTURE_BYTES: usize = 512 * 1024;
const MAX_READ_SLICE_BYTES: usize = 256 * 1024;
const DEFAULT_EXEC_TIMEOUT_SEC: u64 = 60;
const DEFAULT_WAIT_TIMEOUT_SEC: u64 = 30;
const MAX_SEND_EXCERPT_BYTES: usize = 280;

const KERNEL_PRIORITY: &[(&str, &str)] = &[
    ("hc", "herdr-core"),
    ("rex", "rex"),
    ("tmux", "tmux"),
    ("mm_native", "mm-native (built-in)"),
];

const AGENT_CLIS: &[&str] = &["codex", "agy", "claude", "opencode", "pi"];

/// Error type carrying a suggested CLI exit code (`2` for usage errors, `1` for runtime errors).
#[derive(Debug, Clone)]
pub struct FallbackCliError {
    pub exit_code: u8,
    pub message: String,
}

impl FallbackCliError {
    pub fn usage(msg: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            message: msg.into(),
        }
    }

    pub fn runtime(msg: impl Into<String>) -> Self {
        Self {
            exit_code: 1,
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for FallbackCliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FallbackCliError {}

/// Returns `true` when `cmd` belongs to one of the six `mm` CLI fallback command trees.
pub fn is_fallback_subcommand(cmd: &str) -> bool {
    matches!(
        cmd,
        "doctor"
            | "runtime"
            | "exec"
            | "command"
            | "skill"
            | "ls"
            | "spawn"
            | "send"
            | "tell"
            | "watch"
            | "wait"
            | "stop"
            | "graph"
    )
}

/// Injectable confirmation hook for `mm runtime install|upgrade`.
pub type ConfirmFn = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Injectable environment context so all six command trees are unit/integration testable
/// offline with isolated temp homes, stripped PATHs, and mocked confirmation prompts.
pub struct CliContext {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub socket_path: PathBuf,
    pub path_dirs: Vec<PathBuf>,
    pub os: String,
    pub is_tty: bool,
    pub confirm_fn: Option<ConfirmFn>,
}

impl CliContext {
    pub fn from_env() -> Result<Self, FallbackCliError> {
        let home_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| FallbackCliError::runtime("HOME is not set"))?;
        let config_dir =
            crate::host::default_mmmux_config_dir().map_err(FallbackCliError::runtime)?;
        let socket_path = std::env::var_os(ENV_SOCKET)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_ipc_socket_path(&home_dir));
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| std::env::split_paths(&raw).collect())
            .unwrap_or_default();
        Ok(Self {
            home_dir,
            config_dir,
            socket_path,
            path_dirs,
            os: std::env::consts::OS.to_owned(),
            is_tty: std::io::stdin().is_terminal(),
            confirm_fn: None,
        })
    }

    fn ledger_path(&self) -> PathBuf {
        self.config_dir.join("events.sqlite3")
    }

    fn execs_dir(&self) -> PathBuf {
        self.config_dir.join("execs")
    }

    fn native_sessions_dir(&self) -> PathBuf {
        self.config_dir.join("native-sessions")
    }

    fn skills_dir(&self) -> PathBuf {
        self.config_dir.join("skills")
    }

    fn find_bin(&self, name: &str) -> Option<PathBuf> {
        for dir in &self.path_dirs {
            let candidate = dir.join(name);
            if candidate.is_file() && is_executable_file(&candidate) {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
        None
    }

    fn confirm(&self, prompt: &str) -> bool {
        if let Some(ref cb) = self.confirm_fn {
            return cb(prompt);
        }
        if !self.is_tty {
            return false;
        }
        eprint!("{prompt} [y/N]: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return false;
        }
        matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

/// Dispatch any of the six fallback CLI subcommands using the live process environment.
pub async fn run_fallback_cli(args: &[String]) -> Result<String, FallbackCliError> {
    let ctx = CliContext::from_env()?;
    run_fallback_cli_with_ctx(args, &ctx).await
}

/// Dispatch any of the six fallback CLI subcommands against an explicit [`CliContext`].
pub async fn run_fallback_cli_with_ctx(
    args: &[String],
    ctx: &CliContext,
) -> Result<String, FallbackCliError> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(FallbackCliError::usage("missing command"));
    };
    let rest = &args[1..];
    match cmd {
        "doctor" => run_doctor(rest, ctx).await,
        "runtime" => run_runtime(rest, ctx),
        "exec" => run_exec(rest, ctx),
        "command" => run_command(rest, ctx),
        "skill" => run_skill(rest, ctx),
        "ls" => run_session_ls(rest, ctx).await,
        "spawn" => run_session_spawn(rest, ctx).await,
        "send" => run_session_send(rest, ctx).await,
        "tell" => run_session_tell(rest, ctx).await,
        "watch" => run_session_watch(rest, ctx).await,
        "wait" => run_session_wait(rest, ctx).await,
        "stop" => run_session_stop(rest, ctx).await,
        "graph" => run_session_graph(rest, ctx).await,
        other => Err(FallbackCliError::usage(format!(
            "unrecognized fallback command '{other}'"
        ))),
    }
}

pub fn render_fallback_help(cmd: &str) -> Option<String> {
    let text = match cmd {
        "doctor" => {
            "mm doctor — Health check for daemon, kernels, Agent CLIs, sandbox, native-host & relay\n\
             \n\
             Usage:\n\
             \tmm doctor [--json] [--fix] [--socket <path>] [--config-dir <dir>]\n"
        }
        "runtime" => {
            "mm runtime — Probe, install/upgrade (confirmed), or adopt terminal kernels\n\
             \n\
             Usage:\n\
             \tmm runtime check [--json]\n\
             \tmm runtime install <hc|rex|tmux> [--yes] [--json]\n\
             \tmm runtime upgrade <hc|rex|tmux|all> [--yes] [--json]\n\
             \tmm runtime adopt <hc-machine> [--json]\n"
        }
        "exec" => {
            "mm exec — Run a synchronous controlled command without external multiplexers\n\
             \n\
             Usage:\n\
             \tmm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]\n"
        }
        "command" => {
            "mm command — Manage background commands backed by SQLite TaskChannelKind::Exec ledger\n\
             \n\
             Usage:\n\
             \tmm command start [--workspace <dir>] [--name <label>] [--json] -- <cmd> [args...]\n\
             \tmm command list [--active|--all] [--json]\n\
             \tmm command read <exec_id> [--offset <n>] [--tail <lines>] [--follow] [--json]\n\
             \tmm command kill <exec_id> [--signal <TERM|KILL|INT>] [--json]\n"
        }
        "skill" => {
            "mm skill — List, load, install (SHA-256 checked), and sync skills to Agent homes\n\
             \n\
             Usage:\n\
             \tmm skill list [--builtin|--user|--all] [--json]\n\
             \tmm skill load <name> [--raw] [--json]\n\
             \tmm skill install <path> [--name <override>] [--sha256 <hex>] [--json]\n\
             \tmm skill sync [--target <codex|agy|claude|opencode|pi|all>] [--json]\n"
        }
        "ls" => {
            "mm ls — List sessions across installed kernels and built-in mm_native\n\
             \n\
             Usage:\n\
             \tmm ls [--kernel <hc|rex|tmux|mm_native>] [--state <active|working|blocked|done|ended|needs-input>] [--json]\n"
        }
        "spawn" => {
            "mm spawn — Spawn a session on auto/selected kernel with MMMUX_* ancestry env\n\
             \n\
             Usage:\n\
             \tmm spawn [--kernel <auto|hc|rex|tmux|mm_native>] [--workspace <dir>] [--parent <session_id>] [--name <label>] [--json] [--] <cmd> [args...]\n"
        }
        "send" => {
            "mm send — Send input to a session with optional idempotency deduplication\n\
             \n\
             Usage:\n\
             \tmm send <session_id> <text> [--no-submit] [--queue] [--idempotency-key <k>] [--json]\n"
        }
        "tell" => {
            "mm tell — Send a structured message to a session on any kernel\n\
             \tmm tell <target> <message> [--from <session_id>] [--reply-to <session_id>] [--wait [--timeout <sec>]] [--json]\n\
             Use a kernel-prefixed target or a bare hc address. --wait observes the next completion or block (default 30s, max 45s).\n"
        }
        "watch" => {
            "mm watch — Stream compact NDJSON events from the local daemon\n\
             \tmm watch [--since <cursor>] [--session <id>] [--kernel <hc|rex|tmux|mm_native>] [--once | --timeout <sec>] [--json]\n\
             Without --since, only new events are streamed. --once exits after the first matching event.\n"
        }
        "wait" => {
            "mm wait — Wait until a session reaches done/blocked/any state\n\
             \n\
             Usage:\n\
             \tmm wait <session_id> [--until <done|blocked|any>] [--timeout <sec>] [--json]\n"
        }
        "stop" => {
            "mm stop — Interrupt or forcefully terminate a session\n\
             \n\
             Usage:\n\
             \tmm stop <session_id> [--force] [--json]\n"
        }
        "graph" => {
            "mm graph — Render cross-kernel session ancestry graph\n\
             \n\
             Usage:\n\
             \tmm graph [--format <tree|json|dot>] [--root <session_id>] [--json]\n"
        }
        _ => return None,
    };
    Some(text.to_owned())
}

// ============================================================================
// Shared helpers
// ============================================================================

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_unix() -> u64 {
    now_ms() / 1000
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256_digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn format_output(json_mode: bool, val: &Value, human: String) -> Result<String, FallbackCliError> {
    if json_mode {
        serde_json::to_string_pretty(val)
            .map_err(|e| FallbackCliError::runtime(format!("serialize json: {e}")))
    } else {
        Ok(human)
    }
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn ensure_private_dir(dir: &Path) -> Result<(), FallbackCliError> {
    fs::create_dir_all(dir)
        .map_err(|e| FallbackCliError::runtime(format!("create dir {}: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), FallbackCliError> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| FallbackCliError::runtime(format!("open {}: {e}", tmp.display())))?;
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| FallbackCliError::runtime(format!("write {}: {e}", tmp.display())))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, bytes)
            .map_err(|e| FallbackCliError::runtime(format!("write {}: {e}", tmp.display())))?;
    }
    fs::rename(&tmp, path)
        .map_err(|e| FallbackCliError::runtime(format!("rename {}: {e}", path.display())))?;
    Ok(())
}

fn is_safe_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 96
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_safe_machine_name(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw.starts_with('-')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn version_probe_arg_for_binary(bin_path: &Path) -> &'static str {
    let stem = bin_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if stem.eq_ignore_ascii_case("tmux") {
        "-V"
    } else {
        "--version"
    }
}

fn probe_binary_version(bin_path: &Path) -> Option<String> {
    let out = Command::new(bin_path)
        .arg(version_probe_arg_for_binary(bin_path))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = if !out.stdout.is_empty() {
        String::from_utf8_lossy(&out.stdout)
    } else {
        String::from_utf8_lossy(&out.stderr)
    };
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(80).collect())
}

fn detect_kernels(ctx: &CliContext) -> (Vec<Value>, &'static str) {
    let mut rows = Vec::with_capacity(KERNEL_PRIORITY.len());
    let mut recommended: &'static str = "mm_native";
    let mut picked = false;

    for &(id, label) in KERNEL_PRIORITY {
        if id == "mm_native" {
            if !picked {
                recommended = "mm_native";
                picked = true;
            }
            rows.push(json!({
                "id": id,
                "label": label,
                "available": true,
                "path": "builtin",
                "version": BRAND_VERSION,
                "recommended": recommended == id,
            }));
            continue;
        }
        let found = ctx.find_bin(id);
        let available = found.is_some();
        if available && !picked {
            recommended = id;
            picked = true;
        }
        let version = found.as_deref().and_then(probe_binary_version);
        rows.push(json!({
            "id": id,
            "label": label,
            "available": available,
            "path": found.map(|p| p.display().to_string()),
            "version": version,
            "recommended": recommended == id,
        }));
    }
    (rows, recommended)
}

fn detect_agent_clis(ctx: &CliContext) -> Vec<Value> {
    AGENT_CLIS
        .iter()
        .map(|&name| {
            let found = ctx.find_bin(name);
            let version = found.as_deref().and_then(probe_binary_version);
            json!({
                "name": name,
                "available": found.is_some(),
                "path": found.map(|p| p.display().to_string()),
                "version": version,
            })
        })
        .collect()
}

fn validate_workspace_arg(raw: &Path) -> Result<PathBuf, FallbackCliError> {
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| FallbackCliError::runtime(format!("resolve cwd: {e}")))?
            .join(raw)
    };
    let canonical = SensitivePathGuard::check_path(&abs).map_err(FallbackCliError::runtime)?;
    if !canonical.is_dir() {
        return Err(FallbackCliError::runtime(format!(
            "workspace is not a directory: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn append_exec_ledger_event(
    ctx: &CliContext,
    exec_id: &str,
    status: TaskExecutionStatus,
    summary: &str,
) {
    if ensure_private_dir(&ctx.config_dir).is_err() {
        return;
    }
    let Ok(mut ledger) = SqliteEventLedger::open(&ctx.ledger_path()) else {
        return;
    };
    let next_seq = ledger.max_local_seq().unwrap_or(0).saturating_add(1);
    let ms = now_ms();
    let (redacted, sha) = redact_and_truncate_summary(summary);
    let event = TaskStatusEvent {
        event_id: generate_uuid_v7(ms),
        local_seq: next_seq,
        cloud_cursor: None,
        device_id: "local".to_owned(),
        channel: TaskChannelKind::Exec,
        task_id: exec_id.to_owned(),
        parent_session: std::env::var("MMMUX_SESSION_ID")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        target: exec_id.to_owned(),
        turn_id: None,
        dispatch_id: None,
        prev_status: if status == TaskExecutionStatus::Working {
            TaskExecutionStatus::Idle
        } else {
            TaskExecutionStatus::Working
        },
        status,
        status_confidence: StatusConfidence::Exact,
        payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
        summary: if redacted.is_empty() {
            None
        } else {
            Some(redacted)
        },
        summary_sha256: Some(sha),
        encrypted_payload_b64: None,
        completed_at_ms: ms,
    };
    let _ = ledger.append_event(&event);
}

fn read_bounded_slice(path: &Path, offset: u64, tail_lines: Option<usize>) -> (String, u64) {
    let Ok(mut file) = File::open(path) else {
        return (String::new(), 0);
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if let Some(lines) = tail_lines {
        let start = len.saturating_sub(MAX_READ_SLICE_BYTES as u64);
        let mut buf = Vec::new();
        if start > 0 {
            use std::io::Seek as _;
            let _ = file.seek(std::io::SeekFrom::Start(start));
        }
        let _ = file.take(MAX_READ_SLICE_BYTES as u64).read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let all: Vec<&str> = text.lines().collect();
        let keep = lines.clamp(1, 5000);
        let skip = all.len().saturating_sub(keep);
        return (all[skip..].join("\n"), len);
    }
    let start = offset.min(len);
    if start > 0 {
        use std::io::Seek as _;
        let _ = file.seek(std::io::SeekFrom::Start(start));
    }
    let mut buf = Vec::new();
    let _ = file.take(MAX_READ_SLICE_BYTES as u64).read_to_end(&mut buf);
    let next = start.saturating_add(buf.len() as u64);
    (String::from_utf8_lossy(&buf).into_owned(), next)
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    // Reap our own exited child non-blockingly so zombie processes transition to done immediately.
    let mut status: libc::c_int = 0;
    let wait_rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
    if wait_rc == pid as libc::pid_t {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, sig: libc::c_int) -> Result<(), FallbackCliError> {
    if pgid <= 1 {
        return Err(FallbackCliError::runtime("refusing to signal invalid pgid"));
    }
    let rc = unsafe { libc::kill(-(pgid as libc::pid_t), sig) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    Err(FallbackCliError::runtime(format!(
        "kill -{pgid} failed: {err}"
    )))
}

fn spawn_with_ancestry_env(
    cmd_bin: &str,
    cmd_args: &[String],
    cwd: Option<&Path>,
    session_id: &str,
    parent_session_id: Option<&str>,
    socket_path: &Path,
) -> Command {
    let mut cmd = Command::new(cmd_bin);
    cmd.args(cmd_args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.env("MMMUX_SESSION_ID", session_id);
    if let Some(parent) = parent_session_id
        && !parent.trim().is_empty()
    {
        cmd.env("MMMUX_PARENT_SESSION_ID", parent.trim());
    } else {
        cmd.env_remove("MMMUX_PARENT_SESSION_ID");
    }
    cmd.env("MMMUX_SOCKET", socket_path);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd
}

// ============================================================================
// Tree 1: mm doctor [--json] [--fix]
// ============================================================================

/// Relay WSS RTT warning threshold in milliseconds.
pub const RELAY_HIGH_RTT_WARN_MS: u64 = 300;
/// Heuristic LAN Direct RTT ceiling when explicit peer address class is unavailable.
pub const LAN_DIRECT_RTT_THRESHOLD_MS: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportPath {
    LanDirect,
    P2pUdp,
    RelayWss,
}

impl TransportPath {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LanDirect => "LAN Direct",
            Self::P2pUdp => "P2P UDP",
            Self::RelayWss => "Relay WSS",
        }
    }
}

/// Classify active connection path into `LAN Direct`, `P2P UDP`, or `Relay WSS`.
pub fn classify_transport_path(
    active_p2p_state: &str,
    p2p_rtt_ms: Option<f64>,
    peer_class: Option<&str>,
) -> TransportPath {
    match active_p2p_state {
        "direct_p2p_promoted" | "direct_p2_p_promoted" => {
            if matches!(peer_class, Some("lan_private" | "loopback"))
                || (peer_class.is_none()
                    && p2p_rtt_ms
                        .is_some_and(|ms| ms.is_finite() && ms <= LAN_DIRECT_RTT_THRESHOLD_MS))
            {
                TransportPath::LanDirect
            } else {
                TransportPath::P2pUdp
            }
        }
        _ => TransportPath::RelayWss,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionPathDiagnostic {
    pub transport_path: TransportPath,
    pub active_p2p_state: String,
    pub rtt_ms: Option<u64>,
    pub relay_rtt_ms: Option<u64>,
    pub p2p_rtt_ms: Option<f64>,
    pub local_p2p_capable: bool,
    pub nat_udp_probe_state: String,
    pub downgraded: bool,
    pub downgrade_reasons: Vec<String>,
    pub warnings: Vec<String>,
}

impl ConnectionPathDiagnostic {
    pub fn to_json(&self) -> Value {
        json!({
            "transport_path": self.transport_path.as_str(),
            "active_p2p_state": self.active_p2p_state,
            "rtt_ms": self.rtt_ms,
            "relay_rtt_ms": self.relay_rtt_ms,
            "p2p_rtt_ms": self.p2p_rtt_ms,
            "local_p2p_capable": self.local_p2p_capable,
            "nat_udp_probe_state": self.nat_udp_probe_state,
            "downgraded": self.downgraded,
            "downgrade_reasons": self.downgrade_reasons,
            "warnings": self.warnings,
        })
    }
}

/// Build structured connection-path & P2P downgrade diagnostics for `mm doctor`.
pub fn diagnose_connection_path(
    daemon_running: bool,
    daemon_status: Option<&Value>,
    paired: bool,
    local_p2p_capable: bool,
) -> ConnectionPathDiagnostic {
    let active_p2p_state = daemon_status
        .and_then(|v| v.get("active_p2p_state"))
        .and_then(Value::as_str)
        .unwrap_or(if daemon_running {
            "relay_wss_active"
        } else {
            "offline"
        })
        .to_owned();
    let relay_rtt_ms = daemon_status
        .and_then(|v| v.get("relay_rtt_ms"))
        .and_then(Value::as_u64);
    let p2p_rtt_ms = daemon_status
        .and_then(|v| v.get("p2p_rtt_ms"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let peer_class = daemon_status
        .and_then(|v| v.get("p2p_peer_class"))
        .and_then(Value::as_str);

    let transport_path = classify_transport_path(&active_p2p_state, p2p_rtt_ms, peer_class);
    let rtt_ms = match transport_path {
        TransportPath::LanDirect | TransportPath::P2pUdp => p2p_rtt_ms
            .map(|ms| ms.round().max(0.0) as u64)
            .or(relay_rtt_ms),
        TransportPath::RelayWss => relay_rtt_ms,
    };

    let nat_udp_probe_state = if !daemon_running {
        "daemon_offline"
    } else {
        match active_p2p_state.as_str() {
            "direct_p2p_promoted" | "direct_p2_p_promoted" => "promoted",
            "parallel_direct_probe" => "probing",
            "zero_drop_wss_failover" => "failover_to_relay",
            _ => "idle_or_unprobed",
        }
    }
    .to_owned();

    let downgraded = transport_path == TransportPath::RelayWss;
    let mut downgrade_reasons = Vec::new();
    let mut warnings = Vec::new();

    if downgraded {
        if !daemon_running {
            downgrade_reasons.push(
                "daemon_offline: local mmmuxd daemon is not running; start with 'mm serve' or 'mm up'"
                    .to_owned(),
            );
        }
        if !paired {
            downgrade_reasons.push(
                "unpaired: device is not paired with cloud hub; peer discovery and P2P signaling unavailable"
                    .to_owned(),
            );
        }
        if !local_p2p_capable {
            downgrade_reasons.push(
                "local_udp_unavailable: host failed unprivileged UDP socket bind (firewall or sandbox restriction)"
                    .to_owned(),
            );
        }
        if daemon_running {
            match active_p2p_state.as_str() {
                "parallel_direct_probe" => downgrade_reasons.push(
                    "udp_probe_in_progress: parallel direct UDP NAT probe is in flight; traffic stays on Relay WSS until 2 consecutive probes < 50ms"
                        .to_owned(),
                ),
                "zero_drop_wss_failover" => downgrade_reasons.push(
                    "p2p_heartbeat_failover: direct UDP path missed 3 consecutive 500ms heartbeats (1.5s) and failed over to Relay WSS"
                        .to_owned(),
                ),
                _ => downgrade_reasons.push(
                    "p2p_not_promoted: no direct LAN/UDP peer promoted yet (peer/local P2P capability or NAT traversal probe not completed; requires 2 consecutive UDP probes < 50ms)"
                        .to_owned(),
                ),
            }
        }
        if let Some(rtt) = relay_rtt_ms
            && rtt > RELAY_HIGH_RTT_WARN_MS
        {
            warnings.push(format!(
                "high_relay_rtt: Relay WSS RTT is {rtt}ms (> {RELAY_HIGH_RTT_WARN_MS}ms threshold); interactive latency may degrade — verify NAT/UDP reachability or nearest relay region"
            ));
        }
    }

    ConnectionPathDiagnostic {
        transport_path,
        active_p2p_state,
        rtt_ms,
        relay_rtt_ms,
        p2p_rtt_ms,
        local_p2p_capable,
        nat_udp_probe_state,
        downgraded,
        downgrade_reasons,
        warnings,
    }
}

async fn run_doctor(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut json_mode = false;
    let mut fix = false;
    let mut socket_override: Option<PathBuf> = None;
    let mut config_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--fix" => {
                fix = true;
                i += 1;
            }
            "--socket" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing value for --socket"))?;
                socket_override = Some(PathBuf::from(v));
                i += 2;
            }
            "--config-dir" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing value for --config-dir"))?;
                config_override = Some(PathBuf::from(v));
                i += 2;
            }
            other => {
                return Err(FallbackCliError::usage(format!(
                    "unknown doctor flag '{other}'"
                )));
            }
        }
    }

    let socket = socket_override.unwrap_or_else(|| ctx.socket_path.clone());
    let config_dir = config_override.unwrap_or_else(|| ctx.config_dir.clone());
    let mut fixed = Vec::new();
    if fix && !config_dir.exists() {
        ensure_private_dir(&config_dir)?;
        fixed.push(format!("created config dir {}", config_dir.display()));
    }

    // 1. Daemon health + live resident mesh observability
    let (daemon_running, daemon_status, daemon_mesh_obs): (bool, Option<Value>, Option<Value>) = {
        #[cfg(unix)]
        {
            match IpcClient::connect_unix(&socket).await {
                Ok(mut client) => match client.daemon_status().await {
                    Ok(v) => {
                        let mesh = client.call("mesh.observability", json!({})).await.ok();
                        (true, Some(v), mesh)
                    }
                    Err(_) => (false, None, None),
                },
                Err(_) => (false, None, None),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &socket;
            (false, None, None)
        }
    };

    // 2. Kernels & Agent CLIs
    let (kernels, recommended_kernel) = detect_kernels(ctx);
    let agents = detect_agent_clis(ctx);

    // 3. Sandbox & config dir permissions
    let config_dir_exists = config_dir.is_dir();
    #[cfg(unix)]
    let config_dir_mode = fs::metadata(&config_dir).ok().map(|m| {
        use std::os::unix::fs::PermissionsExt as _;
        format!("{:04o}", m.permissions().mode() & 0o777)
    });
    #[cfg(not(unix))]
    let config_dir_mode: Option<String> = None;

    // 4. Native host status (read-only)
    let native_host_status = crate::native_host_install::run_native_host_cli(&[
        "status".to_owned(),
        "--json".to_owned(),
    ])
    .ok()
    .and_then(|s| serde_json::from_str::<Value>(&s).ok());

    // 5. Cloud relay pairing & connectivity (read-only, no external network calls)
    #[cfg(unix)]
    let (paired, cloud_device_id, relay_url) =
        match crate::cloud_client::CloudCredentials::load(&config_dir.join("cloud.json")) {
            Ok(Some(c)) => (
                true,
                Some(c.device_id.clone()),
                Some(c.relay_ws_url.clone()),
            ),
            _ => (false, None, None),
        };
    #[cfg(not(unix))]
    let (paired, cloud_device_id, relay_url): (bool, Option<String>, Option<String>) =
        (false, None, None);
    let relay_rtt_ms = daemon_status
        .as_ref()
        .and_then(|v| v.get("relay_rtt_ms"))
        .and_then(Value::as_u64);
    let active_region = daemon_status
        .as_ref()
        .and_then(|v| v.get("active_region"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let local_p2p_capable = std::net::UdpSocket::bind("0.0.0.0:0").is_ok();
    let connection_diag = diagnose_connection_path(
        daemon_running,
        daemon_status.as_ref(),
        paired,
        local_p2p_capable,
    );
    let mesh_observability = match daemon_mesh_obs {
        Some(live) if live.get("peers").is_some() => live,
        _ => {
            let local_mesh_probe = crate::direct_mesh_pool::ResidentDirectMeshPool::new(
                cloud_device_id
                    .clone()
                    .unwrap_or_else(|| "dev_local".to_owned()),
            );
            crate::direct_mesh_pool::format_mesh_observability_json(&local_mesh_probe)
        }
    };

    let report = json!({
        "version": BRAND_VERSION,
        "recommended_kernel": recommended_kernel,
        "fixed": fixed,
        "daemon": {
            "running": daemon_running,
            "socket": socket.display().to_string(),
            "status": daemon_status,
        },
        "kernels": kernels,
        "agents": agents,
        "sandbox": {
            "openat_nofollow": cfg!(unix),
            "sensitive_path_guard": true,
            "config_dir": config_dir.display().to_string(),
            "config_dir_exists": config_dir_exists,
            "config_dir_mode": config_dir_mode,
        },
        "native_host": native_host_status,
        "relay": {
            "paired": paired,
            "device_id": cloud_device_id,
            "relay_ws_url": relay_url,
            "active_region": active_region,
            "relay_rtt_ms": relay_rtt_ms,
        },
        "connection": connection_diag.to_json(),
        "mesh_observability": mesh_observability,
    });

    let mut lines = vec![
        format!("mmmux doctor (v{BRAND_VERSION})"),
        format!(
            "  daemon:  {} ({})",
            if daemon_running { "running" } else { "offline" },
            socket.display()
        ),
        format!("  kernel:  recommended={recommended_kernel}"),
    ];
    for k in report["kernels"].as_array().unwrap_or(&Vec::new()) {
        lines.push(format!(
            "    - {}: {}{}",
            k["id"].as_str().unwrap_or("?"),
            if k["available"].as_bool() == Some(true) {
                "available"
            } else {
                "missing"
            },
            k["version"]
                .as_str()
                .map(|v| format!(" ({v})"))
                .unwrap_or_default()
        ));
    }
    let installed_agents: Vec<&str> = report["agents"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|a| a["available"].as_bool() == Some(true))
                .filter_map(|a| a["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!(
        "  agents:  {}",
        if installed_agents.is_empty() {
            "none detected".to_owned()
        } else {
            installed_agents.join(", ")
        }
    ));
    lines.push(format!(
        "  sandbox: openat_nofollow={} config_dir={}",
        cfg!(unix),
        config_dir.display()
    ));
    lines.push(format!(
        "  relay:   paired={} rtt={}ms",
        paired,
        relay_rtt_ms.map_or_else(|| "--".to_owned(), |m| m.to_string())
    ));
    lines.push(format!(
        "  connection: path={} rtt={}ms (p2p_state={}, local_udp_capable={}, probe={})",
        connection_diag.transport_path.as_str(),
        connection_diag
            .rtt_ms
            .map_or_else(|| "--".to_owned(), |m| m.to_string()),
        connection_diag.active_p2p_state,
        connection_diag.local_p2p_capable,
        connection_diag.nat_udp_probe_state,
    ));
    for reason in &connection_diag.downgrade_reasons {
        lines.push(format!("    downgrade: {reason}"));
    }
    for warn in &connection_diag.warnings {
        lines.push(format!("    warning:   {warn}"));
    }
    format_output(json_mode, &report, lines.join("\n"))
}

// ============================================================================
// Tree 2: mm runtime <check|install|upgrade|adopt>
// ============================================================================

fn build_package_manager_plan(
    os: &str,
    kernel: &str,
    upgrade: bool,
    ctx: &CliContext,
) -> Option<(String, Vec<String>)> {
    match kernel {
        "tmux" => {
            if os == "macos" && ctx.find_bin("brew").is_some() {
                let sub = if upgrade { "upgrade" } else { "install" };
                return Some(("brew".to_owned(), vec![sub.to_owned(), "tmux".to_owned()]));
            }
            if os == "linux" {
                if ctx.find_bin("apt-get").is_some() {
                    let sub = if upgrade { "upgrade" } else { "install" };
                    return Some((
                        "apt-get".to_owned(),
                        vec![sub.to_owned(), "-y".to_owned(), "tmux".to_owned()],
                    ));
                }
                if ctx.find_bin("dnf").is_some() {
                    let sub = if upgrade { "upgrade" } else { "install" };
                    return Some((
                        "dnf".to_owned(),
                        vec![sub.to_owned(), "-y".to_owned(), "tmux".to_owned()],
                    ));
                }
                if ctx.find_bin("pacman").is_some() {
                    let flags = if upgrade { "-Syu" } else { "-S" };
                    return Some((
                        "pacman".to_owned(),
                        vec![
                            flags.to_owned(),
                            "--noconfirm".to_owned(),
                            "tmux".to_owned(),
                        ],
                    ));
                }
            }
            None
        }
        "hc" => {
            if os == "macos" && ctx.find_bin("brew").is_some() {
                let sub = if upgrade { "upgrade" } else { "install" };
                return Some((
                    "brew".to_owned(),
                    vec![sub.to_owned(), "herdr-core".to_owned()],
                ));
            }
            None
        }
        "rex" => {
            if os == "macos" && ctx.find_bin("brew").is_some() {
                let sub = if upgrade { "upgrade" } else { "install" };
                return Some(("brew".to_owned(), vec![sub.to_owned(), "rex".to_owned()]));
            }
            None
        }
        _ => None,
    }
}

fn run_runtime(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(FallbackCliError::usage(
            render_fallback_help("runtime").unwrap_or_default(),
        ));
    };
    let rest = &args[1..];
    match sub {
        "check" => {
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--json" => json_mode = true,
                    other => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown runtime check flag '{other}'"
                        )));
                    }
                }
            }
            let (kernels, recommended) = detect_kernels(ctx);
            let agents = detect_agent_clis(ctx);
            let val = json!({
                "os": ctx.os,
                "recommended_kernel": recommended,
                "kernels": kernels,
                "agents": agents,
            });
            let human = format!(
                "recommended_kernel={recommended} | kernels={} | agents={}",
                kernels
                    .iter()
                    .filter(|k| k["available"].as_bool() == Some(true))
                    .filter_map(|k| k["id"].as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                agents
                    .iter()
                    .filter(|a| a["available"].as_bool() == Some(true))
                    .filter_map(|a| a["name"].as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            format_output(json_mode, &val, human)
        }
        "install" | "upgrade" => {
            let is_upgrade = sub == "upgrade";
            let mut target: Option<String> = None;
            let mut yes = false;
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--yes" | "-y" => yes = true,
                    "--json" => json_mode = true,
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown runtime {sub} flag '{f}'"
                        )));
                    }
                    pos => {
                        if target.is_some() {
                            return Err(FallbackCliError::usage(format!(
                                "unexpected extra argument '{pos}'"
                            )));
                        }
                        target = Some(pos.to_owned());
                    }
                }
            }
            let Some(target) = target else {
                return Err(FallbackCliError::usage(format!(
                    "usage: mm runtime {sub} <hc|rex|tmux{}> [--yes] [--json]",
                    if is_upgrade { "|all" } else { "" }
                )));
            };
            let targets: Vec<&str> = match target.as_str() {
                "hc" => vec!["hc"],
                "rex" => vec!["rex"],
                "tmux" => vec!["tmux"],
                "all" if is_upgrade => vec!["hc", "rex", "tmux"],
                other => {
                    return Err(FallbackCliError::usage(format!(
                        "unsupported runtime '{other}' (expected hc, rex, tmux{})",
                        if is_upgrade { ", or all" } else { "" }
                    )));
                }
            };

            let mut results = Vec::new();
            for rt in targets {
                let Some((pm_bin, pm_args)) =
                    build_package_manager_plan(&ctx.os, rt, is_upgrade, ctx)
                else {
                    results.push(json!({
                        "runtime": rt,
                        "action": sub,
                        "planned_command": Value::Null,
                        "executed": false,
                        "confirmed": yes,
                        "status": "manual_guidance_required",
                        "guidance": format!(
                            "No supported local package manager found for '{rt}' on {}. Install via your OS package manager or official signed release; mm refuses to pipe remote scripts into a shell.",
                            ctx.os
                        ),
                    }));
                    continue;
                };
                let cmd_display = format!("{pm_bin} {}", pm_args.join(" "));
                let confirmed =
                    yes || ctx.confirm(&format!("Run `{cmd_display}` to {sub} '{rt}'?"));
                if !confirmed {
                    results.push(json!({
                        "runtime": rt,
                        "action": sub,
                        "planned_command": cmd_display,
                        "executed": false,
                        "confirmed": false,
                        "status": "confirmation_required",
                        "guidance": format!("Re-run with --yes or execute manually: {cmd_display}"),
                    }));
                    continue;
                }
                let pm_path = ctx
                    .find_bin(&pm_bin)
                    .unwrap_or_else(|| PathBuf::from(&pm_bin));
                let status = Command::new(pm_path)
                    .args(&pm_args)
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .status()
                    .map_err(|e| {
                        FallbackCliError::runtime(format!("execute '{cmd_display}': {e}"))
                    })?;
                results.push(json!({
                    "runtime": rt,
                    "action": sub,
                    "planned_command": cmd_display,
                    "executed": true,
                    "confirmed": true,
                    "exit_code": status.code(),
                    "status": if status.success() { "ok" } else { "failed" },
                }));
            }

            let val = json!({
                "action": sub,
                "remote_script_execution": "refused",
                "results": results,
            });
            let human = results
                .iter()
                .map(|r| {
                    format!(
                        "{}: {} ({})",
                        r["runtime"].as_str().unwrap_or("?"),
                        r["status"].as_str().unwrap_or("?"),
                        r["guidance"]
                            .as_str()
                            .or_else(|| r["planned_command"].as_str())
                            .unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format_output(json_mode, &val, human)
        }
        "adopt" => {
            let mut machine: Option<String> = None;
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--json" => json_mode = true,
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown runtime adopt flag '{f}'"
                        )));
                    }
                    pos => {
                        if machine.is_some() {
                            return Err(FallbackCliError::usage("expected single <hc-machine>"));
                        }
                        machine = Some(pos.to_owned());
                    }
                }
            }
            let Some(machine) = machine else {
                return Err(FallbackCliError::usage(
                    "usage: mm runtime adopt <hc-machine> [--json]",
                ));
            };
            if !is_safe_machine_name(&machine) {
                return Err(FallbackCliError::usage(format!(
                    "invalid machine name '{machine}'"
                )));
            }
            let steps = vec![
                format!("1. On '{machine}', install mmmux (`mm` / `mmmuxd`)."),
                format!("2. On '{machine}', run: mm login --device-name {machine}"),
                format!("3. On '{machine}', start daemon: mmmuxd serve --cloud"),
                format!(
                    "4. On this host, run `mm computers --json` to confirm '{machine}' is now `direct_enrolled`."
                ),
            ];
            let val = json!({
                "machine": machine,
                "from_enrollment_mode": "bridged_via_hc",
                "target_enrollment_mode": "direct_enrolled",
                "steps": steps,
            });
            format_output(json_mode, &val, steps.join("\n"))
        }
        other => Err(FallbackCliError::usage(format!(
            "unknown runtime subcommand '{other}' (expected check|install|upgrade|adopt)"
        ))),
    }
}

// ============================================================================
// Tree 3: mm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]
// ============================================================================

fn run_exec(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut workspace: Option<PathBuf> = None;
    let mut timeout_sec = DEFAULT_EXEC_TIMEOUT_SEC;
    let mut json_mode = false;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            cmd_parts.extend_from_slice(&args[i + 1..]);
            break;
        }
        match args[i].as_str() {
            "--workspace" | "-w" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing value for --workspace"))?;
                workspace = Some(PathBuf::from(v));
                i += 2;
            }
            "--timeout" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing value for --timeout"))?;
                timeout_sec = v
                    .parse::<u64>()
                    .map_err(|_| FallbackCliError::usage("invalid --timeout value"))?
                    .clamp(1, 3600);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(FallbackCliError::usage(format!(
                    "unknown exec flag '{other}'"
                )));
            }
            _ => {
                cmd_parts.extend_from_slice(&args[i..]);
                break;
            }
        }
    }

    if cmd_parts.is_empty() {
        return Err(FallbackCliError::usage(
            "usage: mm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]",
        ));
    }
    let cwd = match workspace {
        Some(ref ws) => Some(validate_workspace_arg(ws)?),
        None => None,
    };

    let exec_id = format!("exec_{}", generate_uuid_v7(now_ms()));
    let parent = std::env::var("MMMUX_SESSION_ID").ok();
    let started = Instant::now();
    let mut child = spawn_with_ancestry_env(
        &cmd_parts[0],
        &cmd_parts[1..],
        cwd.as_deref(),
        &exec_id,
        parent.as_deref(),
        &ctx.socket_path,
    )
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|e| FallbackCliError::runtime(format!("spawn '{}': {e}", cmd_parts[0])))?;

    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_handle {
            let _ = r.take(MAX_EXEC_CAPTURE_BYTES as u64).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_handle {
            let _ = r.take(MAX_EXEC_CAPTURE_BYTES as u64).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_sec);
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                #[cfg(unix)]
                {
                    let pid = child.id();
                    let _ = signal_process_group(pid, libc::SIGTERM);
                    std::thread::sleep(Duration::from_millis(150));
                    let _ = signal_process_group(pid, libc::SIGKILL);
                }
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_thread.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_thread.join().unwrap_or_default()).into_owned();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let exit_code = exit_status.and_then(|s| s.code());
    let ok = !timed_out && exit_code == Some(0);

    append_exec_ledger_event(
        ctx,
        &exec_id,
        if ok {
            TaskExecutionStatus::Done
        } else {
            TaskExecutionStatus::Failed
        },
        &format!(
            "exec {} exit={:?} timed_out={timed_out}",
            cmd_parts[0], exit_code
        ),
    );

    let val = json!({
        "exec_id": exec_id,
        "ok": ok,
        "timed_out": timed_out,
        "exit_code": exit_code,
        "duration_ms": elapsed_ms,
        "stdout": stdout,
        "stderr": stderr,
    });
    if json_mode {
        return format_output(true, &val, String::new());
    }
    let mut out = stdout;
    if !stderr.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&stderr);
    }
    if timed_out {
        return Err(FallbackCliError::runtime(format!(
            "command timed out after {timeout_sec}s"
        )));
    }
    if !ok {
        return Err(FallbackCliError::runtime(format!(
            "command exited with code {:?}\n{}",
            exit_code,
            out.trim_end()
        )));
    }
    Ok(out.trim_end().to_owned())
}

// ============================================================================
// Tree 4: mm command <start|list|read|kill>
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExecRecord {
    exec_id: String,
    name: Option<String>,
    command: Vec<String>,
    workspace: Option<String>,
    pid: u32,
    pgid: u32,
    status: String,
    started_at_ms: u64,
    ended_at_ms: Option<u64>,
}

fn load_exec_record(ctx: &CliContext, exec_id: &str) -> Result<ExecRecord, FallbackCliError> {
    if !is_safe_id(exec_id) {
        return Err(FallbackCliError::usage(format!(
            "invalid exec_id '{exec_id}'"
        )));
    }
    let path = ctx.execs_dir().join(exec_id).join("meta.json");
    let raw = fs::read_to_string(&path)
        .map_err(|_| FallbackCliError::runtime(format!("exec '{exec_id}' not found")))?;
    serde_json::from_str(&raw)
        .map_err(|e| FallbackCliError::runtime(format!("parse exec meta: {e}")))
}

fn save_exec_record(ctx: &CliContext, rec: &ExecRecord) -> Result<(), FallbackCliError> {
    let dir = ctx.execs_dir().join(&rec.exec_id);
    ensure_private_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| FallbackCliError::runtime(format!("serialize exec meta: {e}")))?;
    write_private_file(&dir.join("meta.json"), &bytes)
}

fn refresh_exec_status(ctx: &CliContext, rec: &mut ExecRecord) {
    if rec.status == "running" && !is_pid_alive(rec.pid) {
        rec.status = "done".to_owned();
        rec.ended_at_ms = Some(now_ms());
        let _ = save_exec_record(ctx, rec);
        append_exec_ledger_event(
            ctx,
            &rec.exec_id,
            TaskExecutionStatus::Done,
            &format!(
                "command {} finished",
                rec.name.as_deref().unwrap_or(&rec.exec_id)
            ),
        );
    }
}

fn run_command(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(FallbackCliError::usage(
            render_fallback_help("command").unwrap_or_default(),
        ));
    };
    let rest = &args[1..];
    match sub {
        "start" => {
            let mut workspace: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut json_mode = false;
            let mut cmd_parts: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--" {
                    cmd_parts.extend_from_slice(&rest[i + 1..]);
                    break;
                }
                match rest[i].as_str() {
                    "--workspace" | "-w" => {
                        let v = rest.get(i + 1).ok_or_else(|| {
                            FallbackCliError::usage("missing value for --workspace")
                        })?;
                        workspace = Some(PathBuf::from(v));
                        i += 2;
                    }
                    "--name" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing value for --name"))?;
                        name = Some(v.to_owned());
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown command start flag '{other}'"
                        )));
                    }
                    _ => {
                        cmd_parts.extend_from_slice(&rest[i..]);
                        break;
                    }
                }
            }
            if cmd_parts.is_empty() {
                return Err(FallbackCliError::usage(
                    "usage: mm command start [--workspace <dir>] [--name <label>] [--json] -- <cmd> [args...]",
                ));
            }
            let cwd = match workspace {
                Some(ref ws) => Some(validate_workspace_arg(ws)?),
                None => None,
            };
            let exec_id = format!("exec_{}", generate_uuid_v7(now_ms()));
            let dir = ctx.execs_dir().join(&exec_id);
            ensure_private_dir(&dir)?;
            let log_path = dir.join("output.log");
            let log_out = File::create(&log_path)
                .map_err(|e| FallbackCliError::runtime(format!("create output.log: {e}")))?;
            let log_err = log_out
                .try_clone()
                .map_err(|e| FallbackCliError::runtime(format!("clone output.log: {e}")))?;
            let parent = std::env::var("MMMUX_SESSION_ID").ok();
            let child = spawn_with_ancestry_env(
                &cmd_parts[0],
                &cmd_parts[1..],
                cwd.as_deref(),
                &exec_id,
                parent.as_deref(),
                &ctx.socket_path,
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| FallbackCliError::runtime(format!("spawn '{}': {e}", cmd_parts[0])))?;
            let pid = child.id();
            drop(child);

            let rec = ExecRecord {
                exec_id: exec_id.clone(),
                name,
                command: cmd_parts,
                workspace: cwd.map(|p| p.display().to_string()),
                pid,
                pgid: pid,
                status: "running".to_owned(),
                started_at_ms: now_ms(),
                ended_at_ms: None,
            };
            save_exec_record(ctx, &rec)?;
            append_exec_ledger_event(
                ctx,
                &exec_id,
                TaskExecutionStatus::Working,
                &format!("started {}", rec.command[0]),
            );
            let val = json!({
                "exec_id": rec.exec_id,
                "name": rec.name,
                "pid": rec.pid,
                "pgid": rec.pgid,
                "status": rec.status,
                "channel": "exec",
            });
            format_output(
                json_mode,
                &val,
                format!("started {} (pid={})", rec.exec_id, rec.pid),
            )
        }
        "list" => {
            let mut active_only = false;
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--active" => active_only = true,
                    "--all" => active_only = false,
                    "--json" => json_mode = true,
                    other => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown command list flag '{other}'"
                        )));
                    }
                }
            }
            let mut items = Vec::new();
            if let Ok(entries) = fs::read_dir(ctx.execs_dir()) {
                for entry in entries.flatten() {
                    let meta_path = entry.path().join("meta.json");
                    if let Ok(raw) = fs::read_to_string(&meta_path)
                        && let Ok(mut rec) = serde_json::from_str::<ExecRecord>(&raw)
                    {
                        refresh_exec_status(ctx, &mut rec);
                        if active_only && rec.status != "running" {
                            continue;
                        }
                        items.push(rec);
                    }
                }
            }
            items.sort_by_key(|b| std::cmp::Reverse(b.started_at_ms));
            let val = json!({ "commands": items });
            let human = if items.is_empty() {
                "0 command(s)".to_owned()
            } else {
                items
                    .iter()
                    .map(|r| {
                        format!(
                            "{} | {} | pid={} | {}",
                            r.exec_id,
                            r.status,
                            r.pid,
                            r.name.as_deref().unwrap_or(&r.command[0])
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            format_output(json_mode, &val, human)
        }
        "read" => {
            let mut exec_id: Option<String> = None;
            let mut offset: u64 = 0;
            let mut tail_lines: Option<usize> = None;
            let mut follow = false;
            let mut json_mode = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--offset" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --offset"))?;
                        offset = v
                            .parse()
                            .map_err(|_| FallbackCliError::usage("invalid --offset"))?;
                        i += 2;
                    }
                    "--tail" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --tail"))?;
                        tail_lines = Some(
                            v.parse()
                                .map_err(|_| FallbackCliError::usage("invalid --tail"))?,
                        );
                        i += 2;
                    }
                    "--follow" => {
                        follow = true;
                        i += 1;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown command read flag '{f}'"
                        )));
                    }
                    pos => {
                        exec_id = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let Some(exec_id) = exec_id else {
                return Err(FallbackCliError::usage(
                    "usage: mm command read <exec_id> [--offset <n>] [--tail <lines>] [--follow] [--json]",
                ));
            };
            let mut rec = load_exec_record(ctx, &exec_id)?;
            let log_path = ctx.execs_dir().join(&exec_id).join("output.log");
            let mut content;
            let mut next_offset;
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                refresh_exec_status(ctx, &mut rec);
                let (slice, next) = read_bounded_slice(&log_path, offset, tail_lines);
                content = slice;
                next_offset = next;
                if !follow || rec.status != "running" || Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let val = json!({
                "exec_id": exec_id,
                "status": rec.status,
                "offset": offset,
                "next_offset": next_offset,
                "output": content,
            });
            format_output(json_mode, &val, content)
        }
        "kill" => {
            let mut exec_id: Option<String> = None;
            let mut sig_name = "TERM".to_owned();
            let mut json_mode = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--signal" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --signal"))?;
                        sig_name = v.to_ascii_uppercase();
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown command kill flag '{f}'"
                        )));
                    }
                    pos => {
                        exec_id = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let Some(exec_id) = exec_id else {
                return Err(FallbackCliError::usage(
                    "usage: mm command kill <exec_id> [--signal <TERM|KILL|INT>] [--json]",
                ));
            };
            let mut rec = load_exec_record(ctx, &exec_id)?;
            #[cfg(unix)]
            {
                let sig = match sig_name.as_str() {
                    "TERM" | "SIGTERM" => libc::SIGTERM,
                    "KILL" | "SIGKILL" => libc::SIGKILL,
                    "INT" | "SIGINT" => libc::SIGINT,
                    other => {
                        return Err(FallbackCliError::usage(format!(
                            "unsupported signal '{other}' (expected TERM, KILL, or INT)"
                        )));
                    }
                };
                signal_process_group(rec.pgid, sig)?;
            }
            rec.status = "killed".to_owned();
            rec.ended_at_ms = Some(now_ms());
            save_exec_record(ctx, &rec)?;
            append_exec_ledger_event(
                ctx,
                &exec_id,
                TaskExecutionStatus::Failed,
                &format!("killed with SIG{sig_name}"),
            );
            let val = json!({
                "ok": true,
                "exec_id": exec_id,
                "pgid": rec.pgid,
                "signal": sig_name,
                "status": rec.status,
            });
            format_output(
                json_mode,
                &val,
                format!("killed {exec_id} (pgid={}, SIG{sig_name})", rec.pgid),
            )
        }
        other => Err(FallbackCliError::usage(format!(
            "unknown command subcommand '{other}' (expected start|list|read|kill)"
        ))),
    }
}

// ============================================================================
// Tree 5: mm skill <list|load|install|sync>
// ============================================================================

fn skill_target_dirs(
    ctx: &CliContext,
    target: &str,
) -> Result<Vec<(&'static str, PathBuf)>, FallbackCliError> {
    let h = &ctx.home_dir;
    match target {
        "codex" => Ok(vec![("codex", h.join(".codex").join("skills"))]),
        "agy" => Ok(vec![(
            "agy",
            h.join(".gemini").join("antigravity").join("skills"),
        )]),
        "claude" => Ok(vec![("claude", h.join(".claude").join("skills"))]),
        "opencode" => Ok(vec![(
            "opencode",
            h.join(".config").join("opencode").join("skills"),
        )]),
        "pi" => Ok(vec![("pi", h.join(".pi").join("agent").join("skills"))]),
        "all" => Ok(vec![
            ("codex", h.join(".codex").join("skills")),
            ("agy", h.join(".gemini").join("antigravity").join("skills")),
            ("claude", h.join(".claude").join("skills")),
            (
                "opencode",
                h.join(".config").join("opencode").join("skills"),
            ),
            ("pi", h.join(".pi").join("agent").join("skills")),
            ("universal", h.join(".agents").join("skills")),
        ]),
        other => Err(FallbackCliError::usage(format!(
            "unknown skill sync target '{other}' (expected codex|agy|claude|opencode|pi|all)"
        ))),
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<usize, FallbackCliError> {
    ensure_private_dir(dst)?;
    let mut count = 0usize;
    let entries = fs::read_dir(src)
        .map_err(|e| FallbackCliError::runtime(format!("read dir {}: {e}", src.display())))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let file_name = entry.file_name();
        let dst_path = dst.join(&file_name);
        let meta = fs::symlink_metadata(&src_path)
            .map_err(|e| FallbackCliError::runtime(format!("stat {}: {e}", src_path.display())))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            count += copy_dir_recursive(&src_path, &dst_path)?;
        } else if meta.is_file() {
            let bytes = fs::read(&src_path).map_err(|e| {
                FallbackCliError::runtime(format!("read {}: {e}", src_path.display()))
            })?;
            write_private_file(&dst_path, &bytes)?;
            count += 1;
        }
    }
    Ok(count)
}

fn run_skill(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(FallbackCliError::usage(
            render_fallback_help("skill").unwrap_or_default(),
        ));
    };
    let rest = &args[1..];
    match sub {
        "list" => {
            let mut scope = "all";
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--builtin" => scope = "builtin",
                    "--user" => scope = "user",
                    "--all" => scope = "all",
                    "--json" => json_mode = true,
                    other => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown skill list flag '{other}'"
                        )));
                    }
                }
            }
            let mut skills = Vec::new();
            if matches!(scope, "all" | "builtin") {
                skills.push(json!({
                    "name": "mmmux",
                    "source": "builtin",
                    "files": crate::host::embedded_skill_files().len(),
                }));
            }
            if matches!(scope, "all" | "user")
                && let Ok(entries) = fs::read_dir(ctx.skills_dir())
            {
                let mut names: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.path().join("SKILL.md").is_file())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                names.sort();
                for name in names {
                    skills.push(json!({
                        "name": name,
                        "source": "user",
                        "path": ctx.skills_dir().join(&name).display().to_string(),
                    }));
                }
            }
            let val = json!({ "skills": skills });
            let human = skills
                .iter()
                .map(|s| {
                    format!(
                        "{} ({})",
                        s["name"].as_str().unwrap_or("?"),
                        s["source"].as_str().unwrap_or("?")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format_output(json_mode, &val, human)
        }
        "load" => {
            let mut name: Option<String> = None;
            let mut raw = false;
            let mut json_mode = false;
            for a in rest {
                match a.as_str() {
                    "--raw" => raw = true,
                    "--json" => json_mode = true,
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown skill load flag '{f}'"
                        )));
                    }
                    pos => name = Some(pos.to_owned()),
                }
            }
            let Some(name) = name else {
                return Err(FallbackCliError::usage(
                    "usage: mm skill load <name> [--raw] [--json]",
                ));
            };
            if name.contains("..") || name.starts_with('/') || name.starts_with('\\') {
                return Err(FallbackCliError::usage("invalid skill name"));
            }
            if name == "mmmux" || name == "SKILL.md" {
                let body = crate::host::embedded_skill_files()[0].1;
                if raw && !json_mode {
                    return Ok(body.to_owned());
                }
                let val = json!({ "name": "mmmux", "source": "builtin", "content": body });
                return format_output(json_mode, &val, body.to_owned());
            }
            if let Some((_, body)) = crate::host::embedded_skill_files()
                .iter()
                .find(|(rel, _)| *rel == name)
            {
                if raw && !json_mode {
                    return Ok((*body).to_owned());
                }
                let val = json!({ "name": name, "source": "builtin", "content": body });
                return format_output(json_mode, &val, (*body).to_owned());
            }
            if !is_safe_id(&name) {
                return Err(FallbackCliError::usage(format!(
                    "invalid skill name '{name}'"
                )));
            }
            let skill_md = ctx.skills_dir().join(&name).join("SKILL.md");
            let body = fs::read_to_string(&skill_md)
                .map_err(|_| FallbackCliError::runtime(format!("skill '{name}' not found")))?;
            if raw && !json_mode {
                return Ok(body);
            }
            let val = json!({ "name": name, "source": "user", "content": body });
            format_output(json_mode, &val, body)
        }
        "install" => {
            let mut src_str: Option<String> = None;
            let mut name_override: Option<String> = None;
            let mut expected_sha: Option<String> = None;
            let mut json_mode = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--name" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --name"))?;
                        name_override = Some(v.to_owned());
                        i += 2;
                    }
                    "--sha256" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --sha256"))?;
                        expected_sha = Some(v.trim().to_ascii_lowercase());
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    f if f.starts_with('-') => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown skill install flag '{f}'"
                        )));
                    }
                    pos => {
                        src_str = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let Some(src_str) = src_str else {
                return Err(FallbackCliError::usage(
                    "usage: mm skill install <path> [--name <override>] [--sha256 <hex>] [--json]",
                ));
            };
            if src_str.starts_with("http://") || src_str.starts_with("https://") {
                return Err(FallbackCliError::runtime(
                    "remote unverified URL skill install is disabled; download locally and pass --sha256",
                ));
            }
            let src = PathBuf::from(&src_str);
            if !src.exists() {
                return Err(FallbackCliError::runtime(format!(
                    "skill source not found: {}",
                    src.display()
                )));
            }
            let skill_md_bytes = if src.is_file() {
                fs::read(&src).map_err(|e| {
                    FallbackCliError::runtime(format!("read {}: {e}", src.display()))
                })?
            } else {
                fs::read(src.join("SKILL.md")).map_err(|_| {
                    FallbackCliError::runtime("skill directory must contain SKILL.md")
                })?
            };
            let actual_sha = sha256_hex(&skill_md_bytes);
            if let Some(ref exp) = expected_sha {
                let clean = exp.strip_prefix("sha256:").unwrap_or(exp);
                if actual_sha != clean {
                    return Err(FallbackCliError::runtime(format!(
                        "sha256 mismatch: expected {clean}, got {actual_sha}"
                    )));
                }
            }
            let inferred_name = name_override.unwrap_or_else(|| {
                if src.is_dir() {
                    src.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("skill")
                        .to_owned()
                } else {
                    src.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("skill")
                        .to_owned()
                }
            });
            if !is_safe_id(&inferred_name) {
                return Err(FallbackCliError::usage(format!(
                    "invalid skill name '{inferred_name}'"
                )));
            }
            let dst = ctx.skills_dir().join(&inferred_name);
            ensure_private_dir(&dst)?;
            if src.is_file() {
                write_private_file(&dst.join("SKILL.md"), &skill_md_bytes)?;
            } else {
                let _ = copy_dir_recursive(&src, &dst)?;
            }
            let manifest = json!({
                "name": inferred_name,
                "sha256": actual_sha,
                "installed_at_unix": now_unix(),
            });
            write_private_file(
                &dst.join("manifest.json"),
                serde_json::to_string_pretty(&manifest)
                    .unwrap_or_default()
                    .as_bytes(),
            )?;
            let val = json!({
                "ok": true,
                "name": inferred_name,
                "sha256": actual_sha,
                "path": dst.display().to_string(),
            });
            format_output(
                json_mode,
                &val,
                format!("installed skill '{inferred_name}' (sha256={actual_sha})"),
            )
        }
        "sync" => {
            let mut target = "all".to_owned();
            let mut json_mode = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--target" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| FallbackCliError::usage("missing --target"))?;
                        target = v.to_ascii_lowercase();
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    other => {
                        return Err(FallbackCliError::usage(format!(
                            "unknown skill sync flag '{other}'"
                        )));
                    }
                }
            }
            let dests = skill_target_dirs(ctx, &target)?;
            let user_skills: Vec<(String, PathBuf)> = fs::read_dir(ctx.skills_dir())
                .ok()
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|e| e.path().join("SKILL.md").is_file())
                        .filter_map(|e| {
                            let n = e.file_name().into_string().ok()?;
                            is_safe_id(&n).then_some((n, e.path()))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut synced = Vec::new();
            for (agent_name, base_dir) in dests {
                let builtin_dst = base_dir.join("mmmux");
                ensure_private_dir(&builtin_dst)?;
                let mut files_written = 0usize;
                for &(rel, body) in crate::host::embedded_skill_files() {
                    write_private_file(&builtin_dst.join(rel), body.as_bytes())?;
                    files_written += 1;
                }
                for (uname, upath) in &user_skills {
                    files_written += copy_dir_recursive(upath, &base_dir.join(uname))?;
                }
                synced.push(json!({
                    "target": agent_name,
                    "dir": base_dir.display().to_string(),
                    "builtin_skill": "mmmux",
                    "user_skills_synced": user_skills.len(),
                    "files_written": files_written,
                }));
            }
            let val = json!({ "ok": true, "synced": synced });
            let human = synced
                .iter()
                .map(|s| {
                    format!(
                        "synced {} -> {} ({} files)",
                        s["target"].as_str().unwrap_or("?"),
                        s["dir"].as_str().unwrap_or("?"),
                        s["files_written"].as_u64().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format_output(json_mode, &val, human)
        }
        other => Err(FallbackCliError::usage(format!(
            "unknown skill subcommand '{other}' (expected list|load|install|sync)"
        ))),
    }
}

// ============================================================================
// Tree 6: Kernel-agnostic session orchestration (ls/spawn/send/wait/stop/graph)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NativeSessionMeta {
    session_id: String,
    native_id: String,
    kernel: String,
    name: Option<String>,
    parent_session_id: Option<String>,
    workspace: Option<String>,
    command: Vec<String>,
    pid: u32,
    pgid: u32,
    status: String,
    created_at_ms: u64,
    updated_at_ms: u64,
    ended_at_ms: Option<u64>,
    #[serde(default)]
    seen_idempotency_keys: Vec<String>,
}

fn load_native_session(
    ctx: &CliContext,
    native_id: &str,
) -> Result<NativeSessionMeta, FallbackCliError> {
    if !is_safe_id(native_id) {
        return Err(FallbackCliError::usage(format!(
            "invalid native session id '{native_id}'"
        )));
    }
    let path = ctx.native_sessions_dir().join(native_id).join("meta.json");
    let raw = fs::read_to_string(&path).map_err(|_| {
        FallbackCliError::runtime(format!("session 'mm_native:{native_id}' not found"))
    })?;
    serde_json::from_str(&raw)
        .map_err(|e| FallbackCliError::runtime(format!("parse session meta: {e}")))
}

fn save_native_session(ctx: &CliContext, meta: &NativeSessionMeta) -> Result<(), FallbackCliError> {
    let dir = ctx.native_sessions_dir().join(&meta.native_id);
    ensure_private_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(meta)
        .map_err(|e| FallbackCliError::runtime(format!("serialize session meta: {e}")))?;
    write_private_file(&dir.join("meta.json"), &bytes)
}

fn refresh_native_session(ctx: &CliContext, meta: &mut NativeSessionMeta) {
    if matches!(meta.status.as_str(), "working" | "active" | "blocked") && !is_pid_alive(meta.pid) {
        meta.status = "done".to_owned();
        let ms = now_ms();
        meta.updated_at_ms = ms;
        meta.ended_at_ms = Some(ms);
        let _ = save_native_session(ctx, meta);
    }
}

fn list_all_sessions(ctx: &CliContext) -> Vec<Value> {
    let mut rows = Vec::new();
    // 1. Built-in mm_native sessions
    if let Ok(entries) = fs::read_dir(ctx.native_sessions_dir()) {
        for entry in entries.flatten() {
            let meta_path = entry.path().join("meta.json");
            if let Ok(raw) = fs::read_to_string(&meta_path)
                && let Ok(mut meta) = serde_json::from_str::<NativeSessionMeta>(&raw)
            {
                refresh_native_session(ctx, &mut meta);
                rows.push(json!({
                    "session_id": meta.session_id,
                    "kernel": meta.kernel,
                    "native_id": meta.native_id,
                    "name": meta.name,
                    "parent_session_id": meta.parent_session_id,
                    "state": meta.status,
                    "lifecycle_state": if meta.ended_at_ms.is_some() { "ended" } else { "active" },
                    "workspace": meta.workspace,
                    "pid": meta.pid,
                    "created_at_ms": meta.created_at_ms,
                    "updated_at_ms": meta.updated_at_ms,
                }));
            }
        }
    }
    // 2. Discover external hc sessions if binary is present in ctx.path_dirs
    if let Some(hc_bin) = ctx.find_bin("hc") {
        let adapter = HcCliAdapter {
            binary: hc_bin.display().to_string(),
        };
        if let Ok(snap) = adapter.ls_json() {
            for t in snap.terminals {
                let state = t
                    .status
                    .clone()
                    .or(t.state.clone())
                    .unwrap_or_else(|| "active".to_owned());
                rows.push(json!({
                    "session_id": format!("hc:{}", t.address),
                    "kernel": "hc",
                    "native_id": t.address,
                    "name": t.name,
                    "parent_session_id": t.parent.map(|p| if p.contains(':') { p } else { format!("hc:{p}") }),
                    "state": state,
                    "workspace": t.cwd,
                    "agent": t.agent,
                }));
            }
        }
    }
    // 3. Discover external tmux panes when tmux binary is available
    if let Some(tmux_bin) = ctx.find_bin("tmux") {
        let out = Command::new(&tmux_bin)
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pane_id}|MM|#{session_name}|MM|#{window_name}|MM|#{pane_current_path}|MM|#{pane_current_command}|MM|#{pane_dead}|MM|#{pane_title}",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let parts: Vec<&str> = if line.contains("|MM|") {
                    line.split("|MM|").collect()
                } else {
                    line.split('\t').collect()
                };
                if parts.len() < 7 {
                    continue;
                }
                let pane_id = parts[0].trim();
                if pane_id.is_empty() {
                    continue;
                }
                let sess = parts[1].trim();
                let win = parts[2].trim();
                let cwd = parts[3].trim();
                let is_dead = parts[5].trim() == "1";
                let title = parts[6].trim();
                rows.push(json!({
                    "session_id": format!("tmux:{pane_id}"),
                    "kernel": "tmux",
                    "native_id": pane_id,
                    "name": if title.is_empty() { format!("{sess}:{win}") } else { title.to_owned() },
                    "parent_session_id": Value::Null,
                    "state": if is_dead { "done" } else { "active" },
                    "workspace": (!cwd.is_empty()).then_some(cwd),
                }));
            }
        }
    }
    // 4. Discover external rex sessions when rex binary is available
    if let Some(rex_bin) = ctx.find_bin("rex") {
        let out = Command::new(&rex_bin).args(["ls", "--json"]).output();
        if let Ok(o) = out
            && o.status.success()
            && let Ok(val) = serde_json::from_slice::<Value>(&o.stdout)
        {
            let arr = val
                .get("sessions")
                .or_else(|| val.get("panes"))
                .or_else(|| val.get("blocks"))
                .and_then(Value::as_array)
                .or_else(|| val.as_array());
            if let Some(items) = arr {
                for item in items {
                    let Some(nid) = item
                        .get("id")
                        .or_else(|| item.get("session_id"))
                        .or_else(|| item.get("block_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    rows.push(json!({
                        "session_id": format!("rex:{nid}"),
                        "kernel": "rex",
                        "native_id": nid,
                        "name": item.get("title").or_else(|| item.get("name")).and_then(Value::as_str),
                        "parent_session_id": item.get("parent_session_id").or_else(|| item.get("parent")).and_then(Value::as_str),
                        "state": item.get("status").and_then(Value::as_str).unwrap_or("active"),
                        "workspace": item.get("cwd").and_then(Value::as_str),
                    }));
                }
            }
        }
    }
    rows.sort_by(|a, b| {
        a["session_id"]
            .as_str()
            .unwrap_or("")
            .cmp(b["session_id"].as_str().unwrap_or(""))
    });
    rows
}

async fn connect_daemon_if_running(ctx: &CliContext) -> Option<IpcClient> {
    #[cfg(unix)]
    {
        if !ctx.socket_path.exists() {
            return None;
        }
        IpcClient::connect_unix(&ctx.socket_path).await.ok()
    }
    #[cfg(not(unix))]
    {
        let _ = ctx;
        None
    }
}

async fn run_session_ls(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut kernel_filter: Option<String> = None;
    let mut state_filter: Option<String> = None;
    let mut include_ended = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--kernel" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --kernel"))?;
                kernel_filter = Some(v.to_owned());
                i += 2;
            }
            "--state" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --state"))?;
                state_filter = Some(v.to_owned());
                i += 2;
            }
            "--all" | "-a" => {
                include_ended = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                return Err(FallbackCliError::usage(format!(
                    "unknown ls flag '{other}'"
                )));
            }
        }
    }
    let show_ended = include_ended
        || matches!(
            state_filter.as_deref(),
            Some("ended" | "destroyed" | "done" | "failed")
        );
    let sessions: Vec<Value> = if let Some(mut client) = connect_daemon_if_running(ctx).await {
        match client
            .sessions_list_with_options(
                kernel_filter.as_deref(),
                state_filter.as_deref(),
                show_ended,
            )
            .await
        {
            Ok(val) => val["sessions"].as_array().cloned().unwrap_or_default(),
            Err(_) => list_all_sessions(ctx),
        }
    } else {
        list_all_sessions(ctx)
    }
    .into_iter()
    .filter(|s| {
        if show_ended {
            return true;
        }
        let lc = s["lifecycle_state"].as_str().unwrap_or("");
        let st = s["state"].as_str().unwrap_or("");
        !matches!(lc, "ended" | "destroyed") && !(lc.is_empty() && st == "ended")
    })
    .filter(|s| {
        kernel_filter
            .as_deref()
            .is_none_or(|k| s["kernel"].as_str() == Some(k))
    })
    .filter(|s| {
        let Some(sf) = state_filter.as_deref() else {
            return true;
        };
        let st = s["state"].as_str().unwrap_or("");
        if sf == "needs-input" {
            matches!(st, "blocked" | "needs_input" | "waiting_approval")
        } else {
            st == sf
        }
    })
    .collect();
    let val = json!({ "sessions": sessions });
    let human = if sessions.is_empty() {
        "0 session(s)".to_owned()
    } else {
        sessions
            .iter()
            .map(|s| {
                format!(
                    "{} | {} | {}{}",
                    s["session_id"].as_str().unwrap_or("?"),
                    s["state"].as_str().unwrap_or("?"),
                    s["name"].as_str().unwrap_or("-"),
                    s["parent_session_id"]
                        .as_str()
                        .map(|p| format!(" (parent={p})"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    format_output(json_mode, &val, human)
}

async fn run_session_spawn(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut kernel = "auto".to_owned();
    let mut workspace: Option<PathBuf> = None;
    let mut parent: Option<String> = std::env::var("MMMUX_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut name: Option<String> = None;
    let mut json_mode = false;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            cmd_parts.extend_from_slice(&args[i + 1..]);
            break;
        }
        match args[i].as_str() {
            "--kernel" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --kernel"))?;
                kernel = v.to_owned();
                i += 2;
            }
            "--workspace" | "-w" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --workspace"))?;
                workspace = Some(PathBuf::from(v));
                i += 2;
            }
            "--parent" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --parent"))?;
                parent = Some(v.to_owned());
                i += 2;
            }
            "--name" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --name"))?;
                name = Some(v.to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(FallbackCliError::usage(format!(
                    "unknown spawn flag '{other}'"
                )));
            }
            _ => {
                cmd_parts.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    if cmd_parts.is_empty() {
        return Err(FallbackCliError::usage(
            "usage: mm spawn [--kernel <auto|hc|rex|tmux|mm_native>] [--workspace <dir>] [--parent <session_id>] [--name <label>] [--json] [--] <cmd> [args...]",
        ));
    }
    let cwd = match workspace {
        Some(ref ws) => Some(validate_workspace_arg(ws)?),
        None => None,
    };

    let selected_kernel = if kernel == "auto" {
        detect_kernels(ctx).1.to_owned()
    } else if matches!(kernel.as_str(), "hc" | "rex" | "tmux" | "mm_native") {
        kernel
    } else {
        return Err(FallbackCliError::usage(format!(
            "unsupported kernel '{kernel}' (expected auto|hc|rex|tmux|mm_native)"
        )));
    };

    // Prefer mmmuxd's live SessionKernelRegistry when daemon socket is online.
    if let Some(mut client) = connect_daemon_if_running(ctx).await
        && matches!(
            selected_kernel.as_str(),
            "hc" | "rex" | "tmux" | "mm_native"
        )
    {
        let resp = client
            .sessions_spawn(json!({
                "kernel": selected_kernel,
                "command": cmd_parts,
                "cwd": cwd.as_ref().map(|p| p.display().to_string()),
                "parent_session_id": parent,
                "name": name,
            }))
            .await
            .map_err(|e| {
                FallbackCliError::runtime(format!("daemon sessions.spawn failed: {}", e.message))
            })?;
        let sid = resp["session_id"].as_str().unwrap_or("").to_owned();
        return format_output(json_mode, &resp, sid);
    }

    // Route to mm_native whenever no external multiplexer is available or explicitly requested.
    let use_native = selected_kernel == "mm_native" || ctx.find_bin(&selected_kernel).is_none();
    if !use_native && selected_kernel == "hc" {
        let hc_bin = ctx.find_bin("hc").expect("checked above");
        let adapter = HcCliAdapter {
            binary: hc_bin.display().to_string(),
        };
        let parent_native = parent
            .as_deref()
            .map(|p| p.strip_prefix("hc:").unwrap_or(p));
        let info = adapter
            .run_bg_json(&cmd_parts, name.as_deref(), cwd.as_deref(), parent_native)
            .map_err(|e| FallbackCliError::runtime(format!("hc run --bg --json failed: {e}")))?;
        let native_id = info.address;
        let session_id = format!("hc:{native_id}");
        let val = json!({
            "session_id": session_id,
            "kernel": "hc",
            "native_id": native_id,
            "parent_session_id": parent,
            "name": info.name.or(name),
            "state": info.status.unwrap_or_else(|| "working".to_owned()),
        });
        return format_output(json_mode, &val, session_id);
    }
    if !use_native && selected_kernel == "tmux" {
        let tmux_bin = ctx.find_bin("tmux").expect("checked above");
        let parent_id = parent
            .as_deref()
            .and_then(|p| mmmux_core::session_kernel::CanonicalSessionId::parse(p).ok());
        let tmux_kernel = mmmux_core::session_kernel::TmuxControlKernel::new(
            "dev_local",
            Some(tmux_bin.display().to_string()),
            ctx.socket_path.clone(),
            None,
        );
        let req = mmmux_core::session_kernel::SpawnSessionRequest {
            command: cmd_parts,
            cwd,
            parent_session_id: parent_id,
            title: name,
            agent_kind: None,
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        };
        use mmmux_core::session_kernel::SessionKernel as _;
        let snap = tmux_kernel
            .spawn(req)
            .await
            .map_err(|e| FallbackCliError::runtime(format!("tmux spawn failed: {e}")))?;
        let val = json!({
            "session_id": snap.session_id.as_str(),
            "kernel": "tmux",
            "native_id": snap.native_id,
            "parent_session_id": snap.parent_session_id.as_ref().map(|p| p.as_str()),
            "name": snap.title,
            "state": snap.exec_status,
        });
        return format_output(json_mode, &val, snap.session_id.to_string());
    }
    if !use_native && selected_kernel == "rex" {
        let rex_bin = ctx.find_bin("rex").expect("checked above");
        let parent_id = parent
            .as_deref()
            .and_then(|p| mmmux_core::session_kernel::CanonicalSessionId::parse(p).ok());
        let rex_kernel = mmmux_core::session_kernel::RexKernel::new(
            "dev_local",
            mmmux_core::session_kernel::discover_rex_socket(),
            Some(rex_bin.display().to_string()),
            ctx.socket_path.clone(),
            None,
        );
        let req = mmmux_core::session_kernel::SpawnSessionRequest {
            command: cmd_parts,
            cwd,
            parent_session_id: parent_id,
            title: name,
            agent_kind: None,
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        };
        use mmmux_core::session_kernel::SessionKernel as _;
        let snap = rex_kernel
            .spawn(req)
            .await
            .map_err(|e| FallbackCliError::runtime(format!("rex spawn failed: {e}")))?;
        let val = json!({
            "session_id": snap.session_id.as_str(),
            "kernel": "rex",
            "native_id": snap.native_id,
            "parent_session_id": snap.parent_session_id.as_ref().map(|p| p.as_str()),
            "name": snap.title,
            "state": snap.exec_status,
        });
        return format_output(json_mode, &val, snap.session_id.to_string());
    }

    let native_id = format!("pty_{}", generate_uuid_v7(now_ms()));
    let session_id = format!("mm_native:{native_id}");
    let dir = ctx.native_sessions_dir().join(&native_id);
    ensure_private_dir(&dir)?;
    let log_path = dir.join("output.log");
    let fifo_path = dir.join("stdin.fifo");
    let log_out = File::create(&log_path)
        .map_err(|e| FallbackCliError::runtime(format!("create output.log: {e}")))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| FallbackCliError::runtime(format!("clone output.log: {e}")))?;

    #[cfg(unix)]
    let stdin_stdio = {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        let c_path = CString::new(fifo_path.as_os_str().as_bytes())
            .map_err(|_| FallbackCliError::runtime("invalid fifo path"))?;
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        if rc != 0 {
            return Err(FallbackCliError::runtime(format!(
                "mkfifo {}: {}",
                fifo_path.display(),
                std::io::Error::last_os_error()
            )));
        }
        // Open O_RDWR so child never gets premature EOF before `mm send` writes.
        use std::os::unix::fs::OpenOptionsExt as _;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&fifo_path)
            .map_err(|e| FallbackCliError::runtime(format!("open stdin.fifo: {e}")))?;
        Stdio::from(f)
    };
    #[cfg(not(unix))]
    let stdin_stdio = {
        let _ = &fifo_path;
        Stdio::null()
    };

    let child = spawn_with_ancestry_env(
        &cmd_parts[0],
        &cmd_parts[1..],
        cwd.as_deref(),
        &session_id,
        parent.as_deref(),
        &ctx.socket_path,
    )
    .stdin(stdin_stdio)
    .stdout(Stdio::from(log_out))
    .stderr(Stdio::from(log_err))
    .spawn()
    .map_err(|e| FallbackCliError::runtime(format!("spawn '{}': {e}", cmd_parts[0])))?;
    let pid = child.id();
    drop(child);

    let ms = now_ms();
    let meta = NativeSessionMeta {
        session_id: session_id.clone(),
        native_id,
        kernel: "mm_native".to_owned(),
        name,
        parent_session_id: parent,
        workspace: cwd.map(|p| p.display().to_string()),
        command: cmd_parts,
        pid,
        pgid: pid,
        status: "working".to_owned(),
        created_at_ms: ms,
        updated_at_ms: ms,
        ended_at_ms: None,
        seen_idempotency_keys: Vec::new(),
    };
    save_native_session(ctx, &meta)?;
    let val = json!({
        "session_id": meta.session_id,
        "kernel": meta.kernel,
        "native_id": meta.native_id,
        "parent_session_id": meta.parent_session_id,
        "name": meta.name,
        "pid": meta.pid,
        "state": meta.status,
    });
    format_output(
        json_mode,
        &val,
        format!("spawned {} (pid={})", meta.session_id, meta.pid),
    )
}

async fn run_session_send(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut no_submit = false;
    let mut queue = false;
    let mut idempotency_key: Option<String> = None;
    let mut json_mode = false;
    let mut positional: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--no-submit" => {
                no_submit = true;
                i += 1;
            }
            "--queue" => {
                queue = true;
                i += 1;
            }
            "--idempotency-key" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --idempotency-key"))?;
                idempotency_key = Some(v.to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            f if f.starts_with('-') => {
                return Err(FallbackCliError::usage(format!("unknown send flag '{f}'")));
            }
            pos => {
                positional.push(pos.to_owned());
                i += 1;
            }
        }
    }
    if positional.len() < 2 {
        return Err(FallbackCliError::usage(
            "usage: mm send <session_id> <text> [--no-submit] [--queue] [--idempotency-key <k>] [--json]",
        ));
    }
    let session_id = &positional[0];
    let text = positional[1..].join(" ");
    let _ = queue;

    if let Some(mut client) = connect_daemon_if_running(ctx).await
        && let Ok(val) = client
            .sessions_send(json!({
                "session_id": session_id,
                "text": text,
                "submit": !no_submit,
                "idempotency_key": idempotency_key,
            }))
            .await
    {
        let dup = val["duplicate_ignored"].as_bool().unwrap_or(false);
        let human = if dup {
            format!("duplicate send ignored for {session_id}")
        } else {
            format!("sent to {session_id}")
        };
        return format_output(json_mode, &val, human);
    }

    if let Some(native_id) = session_id.strip_prefix("mm_native:") {
        let mut meta = load_native_session(ctx, native_id)?;
        refresh_native_session(ctx, &mut meta);
        if let Some(ref key) = idempotency_key
            && meta.seen_idempotency_keys.iter().any(|k| k == key)
        {
            let val = json!({
                "ok": true,
                "session_id": meta.session_id,
                "duplicate_ignored": true,
                "idempotency_key": key,
            });
            return format_output(
                json_mode,
                &val,
                format!("duplicate send ignored for {}", meta.session_id),
            );
        }
        let dir = ctx.native_sessions_dir().join(native_id);
        let fifo_path = dir.join("stdin.fifo");
        let payload = if no_submit {
            text.clone()
        } else {
            format!("{text}\n")
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&fifo_path)
                .map_err(|e| FallbackCliError::runtime(format!("open stdin.fifo: {e}")))?;
            f.write_all(payload.as_bytes())
                .map_err(|e| FallbackCliError::runtime(format!("write stdin.fifo: {e}")))?;
        }
        #[cfg(not(unix))]
        {
            let _ = (&fifo_path, &payload);
        }
        let (excerpt, sha) = redact_and_truncate_summary(&text);
        let excerpt_capped: String = excerpt.chars().take(MAX_SEND_EXCERPT_BYTES).collect();
        let comm = json!({
            "ts_ms": now_ms(),
            "to": meta.session_id,
            "excerpt_redacted": excerpt_capped,
            "payload_sha256": sha,
            "idempotency_key": idempotency_key,
        });
        if let Ok(mut log) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("comms.jsonl"))
        {
            let _ = writeln!(log, "{comm}");
        }
        if let Some(key) = idempotency_key {
            meta.seen_idempotency_keys.push(key);
            if meta.seen_idempotency_keys.len() > 256 {
                let drop_n = meta.seen_idempotency_keys.len() - 256;
                meta.seen_idempotency_keys.drain(..drop_n);
            }
        }
        meta.updated_at_ms = now_ms();
        save_native_session(ctx, &meta)?;
        let val = json!({
            "ok": true,
            "session_id": meta.session_id,
            "duplicate_ignored": false,
            "submitted": !no_submit,
            "payload_sha256": sha,
        });
        return format_output(json_mode, &val, format!("sent to {}", meta.session_id));
    }

    if let Some(hc_addr) = session_id.strip_prefix("hc:") {
        let hc_bin = ctx
            .find_bin("hc")
            .ok_or_else(|| FallbackCliError::runtime("hc binary not found"))?;
        let status = Command::new(hc_bin)
            .args(["send", hc_addr, &text])
            .status()
            .map_err(|e| FallbackCliError::runtime(format!("hc send failed: {e}")))?;
        if !status.success() {
            return Err(FallbackCliError::runtime("hc send returned non-zero"));
        }
        let val = json!({
            "ok": true,
            "session_id": session_id,
            "duplicate_ignored": false,
            "submitted": !no_submit,
        });
        return format_output(json_mode, &val, format!("sent to {session_id}"));
    }

    Err(FallbackCliError::runtime(format!(
        "unsupported or unknown session_id '{session_id}'"
    )))
}

async fn run_session_tell(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let [target, message, flags @ ..] = args else {
        return Err(FallbackCliError::usage(
            "usage: mm tell <target> <message> [flags]",
        ));
    };
    let mut request = SessionTellRequest {
        target: target.to_owned(),
        message: message.to_owned(),
        from_session_id: None,
        reply_to: None,
        wait_ms: None,
    };
    let mut wait = false;
    let mut timeout = None;
    let mut json_mode = false;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--from" => request.from_session_id = Some(flag_value(&mut flags, flag)?.to_owned()),
            "--reply-to" => request.reply_to = Some(flag_value(&mut flags, flag)?.to_owned()),
            "--wait" => wait = true,
            "--timeout" => {
                timeout = Some(parse_timeout(
                    flag_value(&mut flags, flag)?,
                    MAX_TELL_WAIT_MS / 1000,
                )?)
            }
            "--json" => json_mode = true,
            other => {
                return Err(FallbackCliError::usage(format!(
                    "unknown tell flag '{other}'"
                )));
            }
        }
    }
    if timeout.is_some() && !wait {
        return Err(FallbackCliError::usage("--timeout requires --wait"));
    }
    request.wait_ms = wait.then(|| timeout.unwrap_or(DEFAULT_WAIT_TIMEOUT_SEC) * 1000);
    request.from_session_id = Some(request.sender());
    let id = request.validate().map_err(FallbackCliError::usage)?;
    #[cfg(unix)]
    let value = if !ctx.socket_path.exists() {
        tell_offline(ctx, &id, &request).await?
    } else {
        match IpcClient::try_connect_unix(&ctx.socket_path).await {
            Ok(mut client) => {
                let params = serde_json::to_value(&request)
                    .map_err(|e| FallbackCliError::runtime(e.to_string()))?;
                client
                    .call(SESSIONS_TELL_METHOD, params)
                    .await
                    .map_err(|e| FallbackCliError::runtime(e.message))?
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                tell_offline(ctx, &id, &request).await?
            }
            Err(err) => {
                return Err(FallbackCliError::runtime(format!(
                    "connect to daemon: {err}"
                )));
            }
        }
    };
    #[cfg(not(unix))]
    let value = tell_offline(ctx, &id, &request).await?;
    let mut human = format!("sent to {id}");
    if value["graph_recorded"] != true {
        human.push_str(" (graph recording failed)");
    }
    if value["wait"]["timed_out"] == true {
        human.push_str(" (wait timed out)");
    } else if let Some(state) = value["wait"]["state"].as_str() {
        human.push_str(&format!(" ({state})"));
    }
    format_output(json_mode, &value, human)
}

fn flag_value<'a>(
    args: &mut impl Iterator<Item = &'a String>,
    flag: &str,
) -> Result<&'a str, FallbackCliError> {
    args.next()
        .map(String::as_str)
        .ok_or_else(|| FallbackCliError::usage(format!("missing value for {flag}")))
}

fn parse_timeout(raw: &str, max: u64) -> Result<u64, FallbackCliError> {
    raw.parse::<u64>()
        .ok()
        .filter(|secs| (1..=max).contains(secs))
        .ok_or_else(|| FallbackCliError::usage(format!("--timeout must be 1..={max} seconds")))
}

fn graph_ledger_path(ctx: &CliContext) -> PathBuf {
    ctx.socket_path.with_file_name("events.db")
}

async fn tell_offline(
    ctx: &CliContext,
    id: &CanonicalSessionId,
    req: &SessionTellRequest,
) -> Result<Value, FallbackCliError> {
    let kernel = id
        .kernel()
        .ok_or_else(|| FallbackCliError::usage("unknown session kernel"))?;
    let ledger_path = graph_ledger_path(ctx);
    if let Some(dir) = ledger_path.parent()
        && !dir.as_os_str().is_empty()
        && !dir.exists()
    {
        ensure_private_dir(dir)?;
    }
    let mut ledger = SqliteEventLedger::open(&ledger_path).map_err(FallbackCliError::runtime)?;
    let from = req.sender();
    let envelope = req.envelope(&from);
    let wait_ms = req.wait_ms.unwrap_or_default();
    let external = if kernel == KernelKind::MmNative {
        send_offline_native(ctx, id.native_id(), &envelope)?;
        None
    } else {
        let reg = SessionKernelRegistry::new(
            "dev_local",
            ctx.socket_path.clone(),
            ctx.config_dir.join("native-tmp"),
            None,
            ctx.find_bin("hc").map(|p| p.to_string_lossy().into_owned()),
            None,
        );
        let before = if wait_ms > 0 {
            TellTargetState::read(&reg, id).await
        } else {
            None
        };
        reg.send_text(id, &envelope, true).await.map_err(|_| {
            FallbackCliError::runtime("tell delivery failed or could not be confirmed")
        })?;
        Some((reg, before))
    };
    let graph_recorded = ledger
        .record_communication(
            &from,
            id.as_str(),
            kernel.as_str(),
            req.message.chars().count(),
            now_ms(),
        )
        .is_ok();
    let mut receipt =
        json!({ "ok": true, "session_id": id.as_str(), "graph_recorded": graph_recorded });
    if wait_ms > 0 {
        receipt["wait"] = match external {
            Some((reg, before)) => TellTargetState::wait(&reg, id, before, wait_ms).await,
            None => wait_offline_native(ctx, id.native_id(), wait_ms).await,
        };
    }
    Ok(receipt)
}

async fn wait_offline_native(ctx: &CliContext, native_id: &str, wait_ms: u64) -> Value {
    let result = tokio::time::timeout(Duration::from_millis(wait_ms), async {
        loop {
            let mut meta = load_native_session(ctx, native_id)?;
            refresh_native_session(ctx, &mut meta);
            if meta.ended_at_ms.is_some() {
                return Ok::<_, FallbackCliError>(meta.status);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    match result {
        Ok(Ok(state)) => json!({ "state": state, "timed_out": false }),
        Ok(Err(err)) => json!({ "error": err.message }),
        Err(_) => json!({ "timed_out": true }),
    }
}

#[cfg(unix)]
fn send_offline_native(
    ctx: &CliContext,
    native_id: &str,
    envelope: &str,
) -> Result<(), FallbackCliError> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
    let mut meta = load_native_session(ctx, native_id)?;
    refresh_native_session(ctx, &mut meta);
    if meta.ended_at_ms.is_some() {
        return Err(FallbackCliError::runtime("native session has ended"));
    }
    let path = ctx.native_sessions_dir().join(native_id).join("stdin.fifo");
    let mut fifo = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| FallbackCliError::runtime(format!("open session stdin: {e}")))?;
    if !fifo
        .metadata()
        .map_err(|e| FallbackCliError::runtime(e.to_string()))?
        .file_type()
        .is_fifo()
    {
        return Err(FallbackCliError::runtime("session stdin is not a FIFO"));
    }
    let atomic_limit = unsafe { libc::fpathconf(fifo.as_raw_fd(), libc::_PC_PIPE_BUF) };
    if atomic_limit <= 0 || envelope.len() >= atomic_limit as usize {
        return Err(FallbackCliError::runtime(
            "message exceeds offline native FIFO write limit",
        ));
    }
    fifo.write_all(format!("{envelope}\n").as_bytes())
        .map_err(|e| FallbackCliError::runtime(format!("write session stdin: {e}")))
}

#[cfg(not(unix))]
fn send_offline_native(
    _ctx: &CliContext,
    _native_id: &str,
    _envelope: &str,
) -> Result<(), FallbackCliError> {
    Err(FallbackCliError::runtime(
        "offline native input requires Unix",
    ))
}

async fn run_session_watch(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut since = None;
    let mut filter = GraphSubscribeFilter::default();
    let mut once = false;
    let mut timeout = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--since" => {
                since = Some(
                    flag_value(&mut args, flag)?
                        .parse::<u64>()
                        .map_err(|_| FallbackCliError::usage("invalid --since cursor"))?,
                )
            }
            "--session" => {
                let raw = flag_value(&mut args, flag)?;
                let id = if raw == "cli" {
                    raw.to_owned()
                } else {
                    CanonicalSessionId::parse(raw)
                        .map_err(|_| FallbackCliError::usage("invalid session id"))?
                        .to_string()
                };
                if id != raw {
                    filter.session_ids.push(raw.to_owned());
                }
                filter.session_ids.push(id);
            }
            "--kernel" => {
                let kernel = KernelKind::parse(flag_value(&mut args, flag)?)
                    .ok_or_else(|| FallbackCliError::usage("invalid kernel"))?;
                filter.kernels.push(kernel.as_str().to_owned());
            }
            "--once" => once = true,
            "--timeout" => timeout = Some(parse_timeout(flag_value(&mut args, flag)?, 86_400)?),
            "--json" => {}
            other => {
                return Err(FallbackCliError::usage(format!(
                    "unknown watch flag '{other}'"
                )));
            }
        }
    }
    if once && timeout.is_some() {
        return Err(FallbackCliError::usage("use either --once or --timeout"));
    }
    let stream = async {
        let mut client = connect_daemon_if_running(ctx)
            .await
            .ok_or_else(|| FallbackCliError::runtime("cannot connect to mmmuxd.sock"))?;
        client
            .subscribe_graph_history(since, filter)
            .await
            .map_err(|e| FallbackCliError::runtime(e.message))?;
        while let Some(event) = client
            .next_graph_event()
            .await
            .map_err(|e| FallbackCliError::runtime(e.message))?
        {
            let mut stdout = std::io::stdout().lock();
            let line = compact_watch_line(event);
            if let Err(err) = writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(String::new());
                }
                return Err(FallbackCliError::runtime(err.to_string()));
            }
            if once {
                return Ok(String::new());
            }
        }
        Err(FallbackCliError::runtime("daemon closed the event stream"))
    };
    tokio::select! {
        result = stream => result,
        signal = tokio::signal::ctrl_c() => signal.map(|()| String::new()).map_err(|e| FallbackCliError::runtime(e.to_string())),
        _ = async { tokio::time::sleep(Duration::from_secs(timeout.unwrap_or_default())).await }, if timeout.is_some() => Ok(String::new()),
    }
}

fn compact_watch_line(mut event: GraphPushEvent) -> String {
    use mmmux_core::secret_redactor::truncate_utf8_bytes;
    use mmmux_proto::orchestration::MAX_EXTERNAL_AI_SUMMARY_BYTES;
    let budget = MAX_EXTERNAL_AI_SUMMARY_BYTES - 1;
    // Keep JSON framing and the cursor within the same byte budget as the summary.
    // Measure the escaped JSON, since quotes and backslashes can expand the text.
    for field in [
        "summary",
        "from_session_id",
        "to_session_id",
        "session_id",
        "exec_status",
        "lifecycle_state",
    ] {
        let Some(text) = event.payload[field].as_str().map(str::to_owned) else {
            continue;
        };
        let len = serde_json::to_string(&event).unwrap_or_default().len();
        if len <= budget {
            break;
        }
        let mut cap = text.len().saturating_sub(len - budget);
        loop {
            event.payload[field] = json!(truncate_utf8_bytes(&text, cap));
            if serde_json::to_string(&event).unwrap_or_default().len() <= budget || cap == 0 {
                break;
            }
            cap /= 2;
        }
    }
    serde_json::to_string(&event).unwrap_or_default()
}

async fn run_session_wait(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut session_id: Option<String> = None;
    let mut until = "done".to_owned();
    let mut timeout_sec = DEFAULT_WAIT_TIMEOUT_SEC;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--until" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --until"))?;
                until = v.to_owned();
                i += 2;
            }
            "--timeout" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --timeout"))?;
                timeout_sec = v
                    .parse::<u64>()
                    .map_err(|_| FallbackCliError::usage("invalid --timeout"))?
                    .clamp(1, 3600);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            f if f.starts_with('-') => {
                return Err(FallbackCliError::usage(format!("unknown wait flag '{f}'")));
            }
            pos => {
                session_id = Some(pos.to_owned());
                i += 1;
            }
        }
    }
    let Some(session_id) = session_id else {
        return Err(FallbackCliError::usage(
            "usage: mm wait <session_id> [--until <done|blocked|any>] [--timeout <sec>] [--json]",
        ));
    };
    if !matches!(until.as_str(), "done" | "blocked" | "any") {
        return Err(FallbackCliError::usage(
            "invalid --until value (expected done|blocked|any)",
        ));
    }

    if let Some(mut client) = connect_daemon_if_running(ctx).await
        && let Ok(val) = client.sessions_wait(&session_id, &until, timeout_sec).await
    {
        let timed_out = val["timed_out"].as_bool().unwrap_or(false);
        let final_state = val["state"].as_str().unwrap_or("unknown");
        if timed_out && !json_mode {
            return Err(FallbackCliError::runtime(format!(
                "timed out waiting for {session_id} (last state={final_state})"
            )));
        }
        return format_output(json_mode, &val, format!("{session_id}: {final_state}"));
    }

    let deadline = Instant::now() + Duration::from_secs(timeout_sec);
    let mut timed_out = false;
    let final_state = loop {
        let state = if let Some(native_id) = session_id.strip_prefix("mm_native:") {
            let mut meta = load_native_session(ctx, native_id)?;
            refresh_native_session(ctx, &mut meta);
            meta.status
        } else if let Some(hc_addr) = session_id.strip_prefix("hc:") {
            let hc_bin = ctx
                .find_bin("hc")
                .ok_or_else(|| FallbackCliError::runtime("hc binary not found"))?;
            let adapter = HcCliAdapter {
                binary: hc_bin.display().to_string(),
            };
            let info = adapter
                .get_json(hc_addr)
                .map_err(FallbackCliError::runtime)?;
            info.status
                .or(info.state)
                .unwrap_or_else(|| "active".to_owned())
        } else {
            return Err(FallbackCliError::runtime(format!(
                "unsupported session_id '{session_id}'"
            )));
        };
        let matched = match until.as_str() {
            "done" => matches!(state.as_str(), "done" | "ended" | "killed" | "failed"),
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
        std::thread::sleep(Duration::from_millis(50));
    };

    let val = json!({
        "session_id": session_id,
        "state": final_state,
        "until": until,
        "timed_out": timed_out,
    });
    if timed_out && !json_mode {
        return Err(FallbackCliError::runtime(format!(
            "timed out waiting for {session_id} (last state={final_state})"
        )));
    }
    format_output(json_mode, &val, format!("{session_id}: {final_state}"))
}

async fn run_session_stop(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut session_id: Option<String> = None;
    let mut force = false;
    let mut json_mode = false;
    for a in args {
        match a.as_str() {
            "--force" | "-f" => force = true,
            "--json" => json_mode = true,
            f if f.starts_with('-') => {
                return Err(FallbackCliError::usage(format!("unknown stop flag '{f}'")));
            }
            pos => session_id = Some(pos.to_owned()),
        }
    }
    let Some(session_id) = session_id else {
        return Err(FallbackCliError::usage(
            "usage: mm stop <session_id> [--force] [--json]",
        ));
    };

    if let Some(mut client) = connect_daemon_if_running(ctx).await
        && let Ok(val) = client.sessions_stop(&session_id, force).await
    {
        let state = val["state"].as_str().unwrap_or("stopped");
        return format_output(json_mode, &val, format!("stopped {session_id} ({state})"));
    }

    if let Some(native_id) = session_id.strip_prefix("mm_native:") {
        let mut meta = load_native_session(ctx, native_id)?;
        #[cfg(unix)]
        {
            let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
            signal_process_group(meta.pgid, sig)?;
        }
        meta.status = if force { "killed" } else { "ended" }.to_owned();
        let ms = now_ms();
        meta.updated_at_ms = ms;
        meta.ended_at_ms = Some(ms);
        save_native_session(ctx, &meta)?;
        let val = json!({
            "ok": true,
            "session_id": meta.session_id,
            "force": force,
            "state": meta.status,
        });
        return format_output(
            json_mode,
            &val,
            format!("stopped {} ({})", meta.session_id, meta.status),
        );
    }

    if let Some(hc_addr) = session_id.strip_prefix("hc:") {
        let hc_bin = ctx
            .find_bin("hc")
            .ok_or_else(|| FallbackCliError::runtime("hc binary not found"))?;
        let adapter = HcCliAdapter {
            binary: hc_bin.display().to_string(),
        };
        let state = if force {
            adapter.kill(hc_addr).map_err(FallbackCliError::runtime)?;
            "killed"
        } else {
            adapter
                .interrupt(hc_addr)
                .map_err(FallbackCliError::runtime)?;
            "interrupted"
        };
        let val = json!({
            "ok": true,
            "session_id": session_id,
            "force": force,
            "state": state,
        });
        return format_output(json_mode, &val, format!("{state} {session_id}"));
    }

    Err(FallbackCliError::runtime(format!(
        "unsupported or unknown session_id '{session_id}'"
    )))
}

#[allow(clippy::too_many_arguments)]
fn render_graph_tree(
    node_id: &str,
    by_id: &BTreeMap<String, &Value>,
    children: &BTreeMap<String, Vec<String>>,
    prefix: &str,
    is_last: bool,
    is_root: bool,
    visited: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    if !visited.insert(node_id.to_owned()) {
        return;
    }
    let label = if let Some(n) = by_id.get(node_id) {
        format!(
            "{} [{}]{}",
            node_id,
            n["state"].as_str().unwrap_or("?"),
            n["name"]
                .as_str()
                .map(|s| format!(" {s}"))
                .unwrap_or_default()
        )
    } else {
        node_id.to_owned()
    };
    if is_root {
        out.push(label);
    } else {
        let connector = if is_last { "└── " } else { "├── " };
        out.push(format!("{prefix}{connector}{label}"));
    }
    if let Some(kids) = children.get(node_id) {
        let next_prefix = if is_root {
            String::new()
        } else if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}│   ")
        };
        for (idx, kid) in kids.iter().enumerate() {
            render_graph_tree(
                kid,
                by_id,
                children,
                &next_prefix,
                idx + 1 == kids.len(),
                false,
                visited,
                out,
            );
        }
    }
}

async fn run_session_graph(args: &[String], ctx: &CliContext) -> Result<String, FallbackCliError> {
    let mut format = "tree".to_owned();
    let mut root_filter: Option<String> = None;
    let mut force_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --format"))?;
                format = v.to_ascii_lowercase();
                i += 2;
            }
            "--root" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| FallbackCliError::usage("missing --root"))?;
                root_filter = Some(v.to_owned());
                i += 2;
            }
            "--json" => {
                force_json = true;
                i += 1;
            }
            other => {
                return Err(FallbackCliError::usage(format!(
                    "unknown graph flag '{other}'"
                )));
            }
        }
    }
    if force_json {
        format = "json".to_owned();
    }
    let (nodes, mut edges): (Vec<Value>, Vec<Value>) = if let Some(mut client) =
        connect_daemon_if_running(ctx).await
        && let Ok(snap) = client.graph_snapshot().await
    {
        let ns: Vec<Value> = snap["nodes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|n| {
                json!({
                    "session_id": n["session_id"],
                    "kernel": n["kernel"],
                    "native_id": n["native_id"],
                    "enrollment_mode": n["enrollment_mode"],
                    "name": n["title"],
                    "state": n["exec_status"],
                    "lifecycle_state": n["lifecycle_state"],
                })
            })
            .collect();
        let es: Vec<Value> = snap["edges"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                json!({
                    "from": e["from_node_id"],
                    "to": e["to_node_id"],
                    "kind": e["edge_kind"],
                    "metadata": e["metadata_json"].as_str().and_then(|raw| serde_json::from_str::<Value>(raw).ok()),
                })
            })
            .collect();
        (ns, es)
    } else {
        let path = graph_ledger_path(ctx);
        let edges = if path.is_file() {
            SqliteEventLedger::open(&path).and_then(|ledger| {
                ledger.list_session_edges(None, Some(mmmux_core::event_ledger::SessionEdgeKind::CommunicatesWith))
            }).map_err(FallbackCliError::runtime)?.into_iter().map(|edge| json!({
                "from": edge.from_node_id, "to": edge.to_node_id, "kind": edge.edge_kind,
                "metadata": edge.metadata_json.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok()),
            })).collect()
        } else {
            Vec::new()
        };
        (list_all_sessions(ctx), edges)
    };
    let mut by_id: BTreeMap<String, &Value> = BTreeMap::new();
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut has_parent: BTreeSet<String> = BTreeSet::new();

    for n in &nodes {
        let sid = n["session_id"].as_str().unwrap_or("").to_owned();
        by_id.insert(sid.clone(), n);
    }
    if !edges.iter().any(|e| e["kind"] == "spawned_by") {
        for n in &nodes {
            let sid = n["session_id"].as_str().unwrap_or("").to_owned();
            if let Some(pid) = n["parent_session_id"].as_str().filter(|s| !s.is_empty()) {
                edges.push(json!({
                    "from": pid,
                    "to": sid,
                    "kind": "spawned_by",
                }));
            }
        }
    }
    for e in &edges {
        if e["kind"] == "communicates_with" {
            continue;
        }
        let pid = e["from"].as_str().unwrap_or("");
        let sid = e["to"].as_str().unwrap_or("");
        if !pid.is_empty() && !sid.is_empty() {
            children
                .entry(pid.to_owned())
                .or_default()
                .push(sid.to_owned());
            has_parent.insert(sid.to_owned());
        }
    }
    for kids in children.values_mut() {
        kids.sort();
    }

    match format.as_str() {
        "json" => {
            let val = json!({
                "nodes": nodes,
                "edges": edges,
            });
            format_output(true, &val, String::new())
        }
        "dot" => {
            let mut lines = vec!["digraph mmmux_sessions {".to_owned()];
            for n in &nodes {
                let sid = n["session_id"].as_str().unwrap_or("");
                let st = n["state"].as_str().unwrap_or("");
                lines.push(format!("  \"{sid}\" [label=\"{sid}\\n({st})\"];"));
            }
            for e in &edges {
                lines.push(format!(
                    "  \"{}\" -> \"{}\" [label=\"{}\"];",
                    e["from"].as_str().unwrap_or(""),
                    e["to"].as_str().unwrap_or(""),
                    e["kind"].as_str().unwrap_or("spawned_by"),
                ));
            }
            lines.push("}".to_owned());
            Ok(lines.join("\n"))
        }
        "tree" => {
            let mut out = Vec::new();
            let mut visited = BTreeSet::new();
            let roots: Vec<String> = if let Some(ref rf) = root_filter {
                vec![rf.clone()]
            } else {
                nodes
                    .iter()
                    .filter_map(|n| n["session_id"].as_str())
                    .filter(|sid| !has_parent.contains(*sid))
                    .map(str::to_owned)
                    .collect()
            };
            for r in roots {
                render_graph_tree(
                    &r,
                    &by_id,
                    &children,
                    "",
                    true,
                    true,
                    &mut visited,
                    &mut out,
                );
            }
            for e in edges.iter().filter(|e| e["kind"] == "communicates_with") {
                let from = e["from"].as_str().unwrap_or_default();
                let to = e["to"].as_str().unwrap_or_default();
                if root_filter.is_none() || visited.contains(from) || visited.contains(to) {
                    out.push(format!("{from} ── communicates_with ──▶ {to}"));
                }
            }
            if out.is_empty() {
                out.push("(no sessions)".to_owned());
            }
            Ok(out.join("\n"))
        }
        other => Err(FallbackCliError::usage(format!(
            "unsupported graph format '{other}' (expected tree|json|dot)"
        ))),
    }
}

#[cfg(test)]
mod doctor_connection_tests {
    use super::*;

    #[test]
    fn classify_transport_path_distinguishes_lan_p2p_and_relay() {
        assert_eq!(
            classify_transport_path("direct_p2_p_promoted", Some(2.4), None),
            TransportPath::LanDirect
        );
        assert_eq!(
            classify_transport_path("direct_p2p_promoted", Some(12.0), Some("lan_private")),
            TransportPath::LanDirect
        );
        assert_eq!(
            classify_transport_path("direct_p2_p_promoted", Some(18.5), None),
            TransportPath::P2pUdp
        );
        assert_eq!(
            classify_transport_path("direct_p2p_promoted", Some(3.0), Some("public_direct")),
            TransportPath::P2pUdp
        );
        assert_eq!(
            classify_transport_path("relay_wss_active", None, None),
            TransportPath::RelayWss
        );
        assert_eq!(
            classify_transport_path("parallel_direct_probe", None, None),
            TransportPath::RelayWss
        );
        assert_eq!(
            classify_transport_path("zero_drop_wss_failover", None, None),
            TransportPath::RelayWss
        );
    }

    #[test]
    fn diagnose_connection_path_reports_downgrade_reasons_and_rtt_threshold() {
        let relay_ok = json!({
            "active_p2p_state": "relay_wss_active",
            "relay_rtt_ms": 42,
            "p2p_rtt_ms": null
        });
        let diag = diagnose_connection_path(true, Some(&relay_ok), true, true);
        assert_eq!(diag.transport_path, TransportPath::RelayWss);
        assert_eq!(diag.rtt_ms, Some(42));
        assert!(diag.downgraded);
        assert_eq!(diag.nat_udp_probe_state, "idle_or_unprobed");
        assert!(
            diag.downgrade_reasons
                .iter()
                .any(|r| r.starts_with("p2p_not_promoted:"))
        );
        assert!(diag.warnings.is_empty());

        // Strictly > 300ms triggers high_relay_rtt warning; 300ms does not.
        let relay_300 = json!({
            "active_p2p_state": "relay_wss_active",
            "relay_rtt_ms": 300,
            "p2p_rtt_ms": null
        });
        assert!(
            diagnose_connection_path(true, Some(&relay_300), true, true)
                .warnings
                .is_empty()
        );

        let relay_slow = json!({
            "active_p2p_state": "relay_wss_active",
            "relay_rtt_ms": 420,
            "p2p_rtt_ms": null
        });
        let slow_diag = diagnose_connection_path(true, Some(&relay_slow), false, false);
        assert!(
            slow_diag
                .downgrade_reasons
                .iter()
                .any(|r| r.starts_with("unpaired:"))
        );
        assert!(
            slow_diag
                .downgrade_reasons
                .iter()
                .any(|r| r.starts_with("local_udp_unavailable:"))
        );
        assert!(
            slow_diag
                .warnings
                .iter()
                .any(|w| w.starts_with("high_relay_rtt:") && w.contains("420ms"))
        );

        let probing = json!({
            "active_p2p_state": "parallel_direct_probe",
            "relay_rtt_ms": 65,
            "p2p_rtt_ms": null
        });
        let probe_diag = diagnose_connection_path(true, Some(&probing), true, true);
        assert_eq!(probe_diag.nat_udp_probe_state, "probing");
        assert!(
            probe_diag
                .downgrade_reasons
                .iter()
                .any(|r| r.starts_with("udp_probe_in_progress:"))
        );

        let failover = json!({
            "active_p2p_state": "zero_drop_wss_failover",
            "relay_rtt_ms": 80,
            "p2p_rtt_ms": null
        });
        let fo_diag = diagnose_connection_path(true, Some(&failover), true, true);
        assert_eq!(fo_diag.nat_udp_probe_state, "failover_to_relay");
        assert!(
            fo_diag
                .downgrade_reasons
                .iter()
                .any(|r| r.starts_with("p2p_heartbeat_failover:"))
        );

        let direct = json!({
            "active_p2p_state": "direct_p2_p_promoted",
            "relay_rtt_ms": 90,
            "p2p_rtt_ms": 14.2
        });
        let direct_diag = diagnose_connection_path(true, Some(&direct), true, true);
        assert_eq!(direct_diag.transport_path, TransportPath::P2pUdp);
        assert_eq!(direct_diag.rtt_ms, Some(14));
        assert!(!direct_diag.downgraded);
        assert!(direct_diag.downgrade_reasons.is_empty());
        assert!(direct_diag.warnings.is_empty());
    }

    #[test]
    fn version_probe_arg_uses_dash_v_for_tmux() {
        assert_eq!(
            version_probe_arg_for_binary(Path::new("/opt/homebrew/bin/tmux")),
            "-V"
        );
        assert_eq!(
            version_probe_arg_for_binary(Path::new("/usr/local/bin/hc")),
            "--version"
        );
        assert_eq!(
            version_probe_arg_for_binary(Path::new("/usr/local/bin/rex")),
            "--version"
        );
    }
}
