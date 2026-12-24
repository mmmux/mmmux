//! Local 3-tier deterministic security guard pipeline:
//! KillSwitch -> Entitlement -> SensitivePathGuard -> Tier 1 FastPass ->
//! Tier 2 Automation Rules -> Tier 3 Async Approval (20s hold + 5m single-use grant).

use mmmux_proto::authz::{
    AuthzDecision, IngressAuthority, UpgradeRequiredPayload, authorize_tool_for_ingress_at,
};
use mmmux_proto::entitlement::{Capability, EntitlementTicket};
use mmmux_relay::canonical_json::canonical_bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::RwLock;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, oneshot, watch};

/// Default Tier 3 hold window (`20s`) before returning `approval_pending`.
pub const DEFAULT_APPROVAL_HOLD_TIMEOUT: Duration = Duration::from_secs(20);
/// Default 5-minute (`300s`) anti-reprompt single-use grant TTL.
pub const SINGLE_USE_GRANT_TTL_SEC: u64 = 300;

#[derive(Debug, Default, Clone, Copy)]
struct KillSwitchState {
    engaged: bool,
    epoch: u64,
}

/// Global atomic Kill Switch (`Gate 0`) with monotonic mutation epoch.
#[derive(Debug)]
pub struct KillSwitch {
    state: Mutex<KillSwitchState>,
    notify: watch::Sender<u64>,
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

impl KillSwitch {
    pub fn new() -> Self {
        let (notify, _) = watch::channel(0);
        Self {
            state: Mutex::new(KillSwitchState {
                engaged: false,
                epoch: 0,
            }),
            notify,
        }
    }

    pub fn set(&self, engaged: bool) -> (bool, u64) {
        let (res_engaged, res_epoch) = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.engaged = engaged;
            g.epoch = g.epoch.wrapping_add(1);
            (g.engaged, g.epoch)
        };
        let _ = self.notify.send(res_epoch);
        (res_engaged, res_epoch)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify.subscribe()
    }

    pub fn engage(&self) {
        let _ = self.set(true);
    }

    pub fn resume(&self) {
        let _ = self.set(false);
    }

    pub fn snapshot(&self) -> (bool, u64) {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (g.engaged, g.epoch)
    }

    pub fn is_engaged(&self) -> bool {
        self.snapshot().0
    }
}

/// Gate 2 sensitive path and symlink-escape validator.
pub struct SensitivePathGuard;

impl SensitivePathGuard {
    /// Canonicalize `target` (resolving symlinks if existing, or canonicalizing
    /// the nearest existing ancestor for new files) and reject sensitive paths.
    pub fn check_path(target: &Path) -> Result<PathBuf, String> {
        let canonical = canonicalize_with_ancestor(target)?;
        let normalized = canonical.to_string_lossy().replace('\\', "/");

        if is_sensitive_normalized_path(&normalized) {
            return Err(format!(
                "blocked by sensitive_path_guard: {}",
                canonical.display()
            ));
        }
        Ok(canonical)
    }

    /// Return `true` when `canonical_path` is strictly inside any authorized root.
    pub fn is_inside_authorized_roots(canonical_path: &Path, authorized_roots: &[PathBuf]) -> bool {
        authorized_roots.iter().any(|root| {
            canonicalize_with_ancestor(root)
                .map(|r| canonical_path.starts_with(&r))
                .unwrap_or(false)
        })
    }
}

fn canonicalize_with_ancestor(path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    if path.components().any(|c| matches!(c, Component::ParentDir)) && !path.exists() {
        return Err(format!(
            "parent traversal '..' is forbidden in non-existent path {}",
            path.display()
        ));
    }
    if path.exists() {
        return fs::canonicalize(path).map_err(|e| format!("canonicalize {}: {e}", path.display()));
    }
    let mut cur = path.to_path_buf();
    let mut suffix = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return Err(format!("cannot resolve ancestor for {}", path.display()));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return Err(format!("cannot resolve ancestor for {}", path.display()));
        };
        cur = parent.to_path_buf();
    }
    let mut resolved =
        fs::canonicalize(&cur).map_err(|e| format!("canonicalize {}: {e}", cur.display()))?;
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn is_sensitive_normalized_path(p: &str) -> bool {
    let lower = p.replace('\\', "/").to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or("");
    let is_env_secret = (file_name == ".env" || file_name.starts_with(".env."))
        && !matches!(file_name, ".env.example" | ".env.sample" | ".env.template");
    let is_ssh_key_file = file_name.starts_with("id_") && file_name.len() > 3;
    let in_sensitive_dir = ["/.ssh", "/.aws", "/.gnupg", "/.config/mmmux", "/keychains"]
        .iter()
        .any(|dir| lower.ends_with(dir) || lower.contains(&format!("{dir}/")));
    if is_env_secret
        || is_ssh_key_file
        || in_sensitive_dir
        || lower.ends_with(".key")
        || lower.ends_with(".pem")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with("/mmmuxd.sock")
        || file_name == "mmmuxd.sock"
        || file_name == ".netrc"
        || file_name == "_netrc"
        || file_name == ".git-credentials"
        || lower.ends_with(".keychain-db")
        || lower.ends_with(".keychain")
    {
        return true;
    }
    false
}

/// Public helper for cross-crate `SensitivePathGuard` parity checks.
pub fn is_sensitive_normalized_path_str(p: &str) -> bool {
    is_sensitive_normalized_path(p)
}

/// Pinned workspace root directory descriptor (`openat(O_NOFOLLOW)` from `/`)
/// shared between [`LocalGuardPipeline`] and `HostV2Runtime`.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct PinnedWorkspaceRoot {
    pub canonical_path: PathBuf,
    pub dir_fd: Arc<std::fs::File>,
    pub dev: u64,
    pub ino: u64,
}

#[cfg(unix)]
pub fn normalize_platform_leading_dir_aliases(path: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(rest) = path.strip_prefix("/tmp") {
            return Path::new("/private/tmp").join(rest);
        }
        if let Ok(rest) = path.strip_prefix("/var") {
            return Path::new("/private/var").join(rest);
        }
    }
    path.to_path_buf()
}

/// Walk `path` component-by-component from `/` using
/// `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` without calling
/// `canonicalize`, rejecting `..`, symlinks, and missing directories.
#[cfg(unix)]
pub fn walk_dir_from_slash_nofollow(
    path: &Path,
) -> Result<(PathBuf, std::fs::File, u64, u64), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::io::{AsRawFd as _, FromRawFd as _};
    use std::path::Component;

    let normalized = normalize_platform_leading_dir_aliases(path);
    if !normalized.is_absolute() {
        return Err(format!(
            "workspace root must be absolute: {}",
            path.display()
        ));
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let slash_c = CString::new("/").map_err(|_| "invalid '/' path".to_owned())?;
    let root_raw = unsafe { libc::openat(libc::AT_FDCWD, slash_c.as_ptr(), flags) };
    if root_raw < 0 {
        return Err(format!("open '/': {}", std::io::Error::last_os_error()));
    }
    let mut cur_fd = unsafe { std::fs::File::from_raw_fd(root_raw) };
    let mut clean_path = PathBuf::from("/");

    for comp in normalized.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!(
                    "parent traversal or prefix forbidden in workspace root {}",
                    path.display()
                ));
            }
            Component::Normal(seg) => {
                let c_seg = CString::new(seg.as_bytes()).map_err(|_| {
                    format!(
                        "interior NUL byte in workspace root segment: {}",
                        path.display()
                    )
                })?;
                let next_raw = unsafe { libc::openat(cur_fd.as_raw_fd(), c_seg.as_ptr(), flags) };
                if next_raw < 0 {
                    let err = std::io::Error::last_os_error();
                    return Err(format!(
                        "rejecting symlink or inaccessible segment '{}' in workspace root {}: {err}",
                        seg.to_string_lossy(),
                        path.display()
                    ));
                }
                cur_fd = unsafe { std::fs::File::from_raw_fd(next_raw) };
                clean_path.push(seg);
            }
        }
    }

    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(cur_fd.as_raw_fd(), &mut st) } != 0 {
        return Err(format!(
            "fstat workspace root: {}",
            std::io::Error::last_os_error()
        ));
    }
    #[allow(clippy::unnecessary_cast)]
    Ok((clean_path, cur_fd, st.st_dev as u64, st.st_ino as u64))
}

/// Eagerly pin a workspace root directory from `/` with `O_NOFOLLOW` and
/// validate against [`SensitivePathGuard`].
#[cfg(unix)]
pub fn pin_workspace_root_from_slash(raw: &Path) -> Result<PinnedWorkspaceRoot, String> {
    let (clean_path, dir_fd, dev, ino) = walk_dir_from_slash_nofollow(raw)?;
    let normalized = clean_path.to_string_lossy();
    if is_sensitive_normalized_path(&normalized) {
        return Err(format!(
            "blocked by sensitive_path_guard: {}",
            clean_path.display()
        ));
    }
    Ok(PinnedWorkspaceRoot {
        canonical_path: clean_path,
        dir_fd: Arc::new(dir_fd),
        dev,
        ino,
    })
}

fn is_destructive_or_privileged_command(cmd: &str) -> bool {
    let normalized = cmd.trim().to_ascii_lowercase();
    let tokens = [
        "sudo ",
        "rm -rf /",
        "rm -rf ~",
        "rm -rf $home",
        "mkfs",
        "dd if=",
        "launchctl ",
        "systemctl ",
        "shutdown",
        "reboot",
    ];
    tokens.iter().any(|pat| normalized.contains(pat))
}

/// Scoped unattended automation rule (`Tier 2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedAutomationRule {
    pub rule_id: String,
    pub path_prefix: PathBuf,
    pub allowed_tools: Vec<String>,
    pub command_prefixes: Vec<String>,
    pub expires_at_unix: u64,
    pub remaining_uses: u32,
}

impl ScopedAutomationRule {
    pub fn matches(
        &self,
        canonical_path: &Path,
        tool: &str,
        cmd: Option<&str>,
        now_unix: u64,
    ) -> bool {
        if now_unix > self.expires_at_unix || self.remaining_uses == 0 {
            return false;
        }
        if !canonical_path.starts_with(&self.path_prefix) {
            return false;
        }
        if !self.allowed_tools.iter().any(|t| t == tool) {
            return false;
        }
        if let Some(c) = cmd {
            if self.command_prefixes.is_empty() {
                return false;
            }
            let trimmed = c.trim_start();
            if !self
                .command_prefixes
                .iter()
                .any(|prefix| trimmed.starts_with(prefix))
            {
                return false;
            }
        }
        true
    }
}

/// User decision on a Tier 3 approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    #[serde(alias = "allow_once")]
    AllowOnce,
    #[serde(alias = "trust_folder_session", alias = "trusted_folder")]
    TrustFolderSession,
    #[serde(alias = "deny", alias = "denied")]
    Deny,
}

/// Serializable summary of a pending Tier 3 approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApprovalRecord {
    pub approval_id: String,
    pub caller_principal: String,
    pub device_id: String,
    pub tool: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_folder: Option<String>,
    pub hold_seconds: u64,
    pub expires_at_unix: u64,
    pub status: String,
}

#[derive(Debug, Clone)]
struct SingleUseGrant {
    expires_at_unix: u64,
}

#[derive(Debug)]
struct PendingEntry {
    caller_principal: String,
    device_id: String,
    tool: String,
    target: String,
    target_folder: Option<String>,
    hold_seconds: u64,
    grant_key: String,
    waiter: Option<oneshot::Sender<ApprovalDecision>>,
    decision: Option<ApprovalDecision>,
    expires_at_unix: u64,
}

/// Tier 3 asynchronous approval coordinator with `20s` hold and 5-minute
/// single-use canonical-args grant cache.
#[derive(Debug, Default)]
pub struct Tier3AsyncApprovalCoordinator {
    state: Mutex<CoordinatorState>,
}

#[derive(Debug, Default)]
struct CoordinatorState {
    next_seq: u64,
    pending: HashMap<String, PendingEntry>,
    single_use_grants: BTreeMap<String, SingleUseGrant>,
}

/// Compute the deterministic canonical grant key:
/// `sha256(caller_principal || "\0" || device_id || "\0" || tool || "\0" || canonical_json(args))`.
pub fn compute_canonical_grant_key(
    caller_principal: &str,
    device_id: &str,
    tool: &str,
    args: &Value,
) -> Result<String, String> {
    let canon = canonical_bytes(args, 16).map_err(|e| format!("canonical args: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(caller_principal.as_bytes());
    hasher.update(b"\0");
    hasher.update(device_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(tool.as_bytes());
    hasher.update(b"\0");
    hasher.update(&canon);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

impl Tier3AsyncApprovalCoordinator {
    /// Resolve a Tier 3 approval request, awaiting up to `hold_timeout` (`20s`).
    pub async fn request_approval(
        &self,
        caller_principal: &str,
        device_id: &str,
        tool: &str,
        args: &Value,
        now_unix: u64,
        hold_timeout: Duration,
    ) -> Result<GuardOutcome, String> {
        self.request_approval_with_hook(
            caller_principal,
            device_id,
            tool,
            args,
            now_unix,
            hold_timeout,
            |_, _| {},
        )
        .await
    }

    /// Resolve a Tier 3 approval request, invoking `on_registered(approval_id, expires_in_sec)`
    /// immediately upon pending registration before awaiting `hold_timeout` (used by
    /// `/v2/ws` to emit `ApprovalHoldV2` heartbeats while holding).
    #[allow(clippy::too_many_arguments)]
    pub async fn request_approval_with_hook<H>(
        &self,
        caller_principal: &str,
        device_id: &str,
        tool: &str,
        args: &Value,
        now_unix: u64,
        hold_timeout: Duration,
        on_registered: H,
    ) -> Result<GuardOutcome, String>
    where
        H: FnOnce(String, u64),
    {
        let grant_key = compute_canonical_grant_key(caller_principal, device_id, tool, args)?;
        let target = args
            .get("path")
            .or_else(|| args.get("root"))
            .or_else(|| args.get("cwd"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let target_folder = args
            .get("root")
            .or_else(|| args.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                args.get("path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|p| Path::new(p).parent())
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
            });

        let (approval_id, rx, expires_in_sec) = {
            let mut guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
            if let Some(grant) = guard.single_use_grants.remove(&grant_key)
                && now_unix <= grant.expires_at_unix
            {
                guard.pending.retain(|_, e| e.grant_key != grant_key);
                return Ok(GuardOutcome::AllowedViaSingleUseGrant);
            }

            guard.next_seq += 1;
            let approval_id = format!("apr_{}", guard.next_seq);
            let (tx, rx) = oneshot::channel();
            guard.pending.insert(
                approval_id.clone(),
                PendingEntry {
                    caller_principal: caller_principal.to_owned(),
                    device_id: device_id.to_owned(),
                    tool: tool.to_owned(),
                    target,
                    target_folder,
                    hold_seconds: hold_timeout.as_secs(),
                    grant_key,
                    waiter: Some(tx),
                    decision: None,
                    expires_at_unix: now_unix + SINGLE_USE_GRANT_TTL_SEC,
                },
            );
            (approval_id, rx, SINGLE_USE_GRANT_TTL_SEC)
        };

        on_registered(approval_id.clone(), expires_in_sec);

        let sleep = tokio::time::sleep(hold_timeout);
        tokio::pin!(sleep);

        tokio::select! {
            res = rx => {
                if let Ok(mut guard) = self.state.lock() {
                    guard.pending.remove(&approval_id);
                }
                match res.unwrap_or(ApprovalDecision::Deny) {
                    ApprovalDecision::AllowOnce | ApprovalDecision::TrustFolderSession => {
                        Ok(GuardOutcome::ApprovedInTurn { approval_id })
                    }
                    ApprovalDecision::Deny => Ok(GuardOutcome::DeniedByUser),
                }
            }
            _ = &mut sleep => {
                let remaining_sec = if let Ok(mut guard) = self.state.lock()
                    && let Some(entry) = guard.pending.get_mut(&approval_id)
                {
                    entry.waiter = None;
                    entry
                        .expires_at_unix
                        .saturating_sub(now_unix.saturating_add(hold_timeout.as_secs()))
                } else {
                    SINGLE_USE_GRANT_TTL_SEC.saturating_sub(hold_timeout.as_secs())
                };
                Ok(GuardOutcome::ApprovalPending {
                    approval_id,
                    expires_in_sec: remaining_sec,
                })
            }
        }
    }

    /// Validate and resolve the server-bound `target_folder` for a pending,
    /// non-expired, undecided `approval_id` BEFORE releasing any decision.
    pub fn validate_and_resolve_pending_trust_folder(
        &self,
        approval_id: &str,
        client_trust_folder: Option<&str>,
        now_unix: u64,
    ) -> Result<PathBuf, String> {
        let target_folder = {
            let guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
            let entry = guard
                .pending
                .get(approval_id)
                .ok_or_else(|| format!("unknown approval_id '{approval_id}'"))?;
            if now_unix > entry.expires_at_unix {
                return Err(format!("approval_id '{approval_id}' expired"));
            }
            if entry.decision.is_some() {
                return Err(format!("approval_id '{approval_id}' already decided"));
            }
            entry.target_folder.clone()
        };
        let folder = target_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("approval_id '{approval_id}' has no bindable target_folder"))?;
        let server_canon = SensitivePathGuard::check_path(Path::new(folder))?;
        if let Some(cf) = client_trust_folder {
            let client_canon = SensitivePathGuard::check_path(Path::new(cf))?;
            if client_canon != server_canon {
                return Err(
                    "trust_folder_path does not match pending approval target_folder".to_owned(),
                );
            }
        }
        Ok(server_canon)
    }

    /// Resolve and validate the server-bound `target_folder` associated with
    /// a pending `approval_id` BEFORE `submit_decision` consumes it.
    pub fn resolve_trust_folder_for_pending(
        &self,
        approval_id: &str,
    ) -> Result<Option<PathBuf>, String> {
        let target_folder = {
            let guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
            let entry = guard
                .pending
                .get(approval_id)
                .ok_or_else(|| format!("unknown approval_id '{approval_id}'"))?;
            entry.target_folder.clone()
        };
        let Some(folder) = target_folder else {
            return Ok(None);
        };
        SensitivePathGuard::check_path(Path::new(&folder)).map(Some)
    }

    /// Submit a user decision for `approval_id`. If `approval_id` already timed
    /// out into `ApprovalPending`, mints the 5-minute single-use canonical-args
    /// grant and records the decision so either resume or fresh Web AI retry succeeds once.
    pub fn submit_decision(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        now_unix: u64,
    ) -> Result<(), String> {
        let mut guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
        let Some(entry) = guard.pending.get_mut(approval_id) else {
            return Err(format!("unknown approval_id '{approval_id}'"));
        };
        if now_unix > entry.expires_at_unix {
            return Err(format!("approval_id '{approval_id}' expired"));
        }
        if entry.decision.is_some() {
            return Err(format!("approval_id '{approval_id}' already decided"));
        }
        entry.decision = Some(decision);
        let grant_key = entry.grant_key.clone();
        let exp = entry.expires_at_unix;
        if let Some(tx) = entry.waiter.take() {
            let _ = tx.send(decision);
            // In-turn decision is consumed immediately by the active waiter;
            // remove pending entry so resume_pending cannot double-consume it.
            guard.pending.remove(approval_id);
        } else if matches!(
            decision,
            ApprovalDecision::AllowOnce | ApprovalDecision::TrustFolderSession
        ) {
            guard.single_use_grants.insert(
                grant_key,
                SingleUseGrant {
                    expires_at_unix: exp,
                },
            );
        }
        Ok(())
    }

    /// Resume an `approval_id` directly after asynchronous approval.
    pub fn resume_pending(&self, approval_id: &str, now_unix: u64) -> Result<GuardOutcome, String> {
        let mut guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
        let Some(entry) = guard.pending.get(approval_id) else {
            return Err(format!("unknown approval_id '{approval_id}'"));
        };
        if now_unix > entry.expires_at_unix {
            return Err(format!("approval_id '{approval_id}' expired"));
        }
        match entry.decision {
            Some(ApprovalDecision::AllowOnce | ApprovalDecision::TrustFolderSession) => {
                let grant_key = entry.grant_key.clone();
                guard.single_use_grants.remove(&grant_key);
                guard.pending.remove(approval_id);
                Ok(GuardOutcome::ApprovedInTurn {
                    approval_id: approval_id.to_owned(),
                })
            }
            Some(ApprovalDecision::Deny) => {
                guard.pending.remove(approval_id);
                Ok(GuardOutcome::DeniedByUser)
            }
            None => Ok(GuardOutcome::ApprovalPending {
                approval_id: approval_id.to_owned(),
                expires_in_sec: entry.expires_at_unix.saturating_sub(now_unix),
            }),
        }
    }

    /// List all active, undecided pending approvals sorted by `approval_id`.
    pub fn list_pending(&self, now_unix: u64) -> Result<Vec<PendingApprovalRecord>, String> {
        let guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
        let mut records: Vec<PendingApprovalRecord> = guard
            .pending
            .iter()
            .filter(|(_, entry)| entry.decision.is_none() && now_unix <= entry.expires_at_unix)
            .map(|(approval_id, entry)| PendingApprovalRecord {
                approval_id: approval_id.clone(),
                caller_principal: entry.caller_principal.clone(),
                device_id: entry.device_id.clone(),
                tool: entry.tool.clone(),
                target: entry.target.clone(),
                target_folder: entry.target_folder.clone(),
                hold_seconds: entry.hold_seconds,
                expires_at_unix: entry.expires_at_unix,
                status: "pending".to_owned(),
            })
            .collect();
        records.sort_by(|a, b| a.approval_id.cmp(&b.approval_id));
        Ok(records)
    }

    /// Register a pending Tier 3 approval without blocking a caller task (for IPC/daemon intake).
    #[allow(clippy::too_many_arguments)]
    pub fn register_pending(
        &self,
        caller_principal: &str,
        device_id: &str,
        tool: &str,
        target: &str,
        args: &Value,
        now_unix: u64,
        hold_seconds: u64,
    ) -> Result<String, String> {
        let grant_key = compute_canonical_grant_key(caller_principal, device_id, tool, args)?;
        let mut guard = self.state.lock().map_err(|_| "poisoned lock".to_owned())?;
        guard.next_seq += 1;
        let approval_id = format!("apr_{}", guard.next_seq);
        guard.pending.insert(
            approval_id.clone(),
            PendingEntry {
                caller_principal: caller_principal.to_owned(),
                device_id: device_id.to_owned(),
                tool: tool.to_owned(),
                target: target.to_owned(),
                target_folder: None,
                hold_seconds,
                grant_key,
                waiter: None,
                decision: None,
                expires_at_unix: now_unix + SINGLE_USE_GRANT_TTL_SEC,
            },
        );
        Ok(approval_id)
    }
}

/// Final outcome of [`LocalGuardPipeline::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardOutcome {
    RejectedKillSwitch,
    UpgradeRequired(UpgradeRequiredPayload),
    RejectedUnknownTool(String),
    RejectedSensitivePath(String),
    AllowedTier1Workspace,
    AllowedTier2Automation {
        rule_id: String,
    },
    AllowedViaSingleUseGrant,
    ApprovedInTurn {
        approval_id: String,
    },
    ApprovalPending {
        approval_id: String,
        expires_in_sec: u64,
    },
    DeniedByUser,
}

#[derive(Debug, Default, Clone, Copy)]
struct WorkspaceRootActivityEntry {
    generation: u64,
    active_count: usize,
    revoking: bool,
}

/// RAII lease guarding an active filesystem write/edit under a pinned workspace root.
#[derive(Debug)]
pub struct WorkspaceRootLease {
    activity: Arc<Mutex<HashMap<PathBuf, WorkspaceRootActivityEntry>>>,
    drain_notify: Arc<Notify>,
    canonical_root: PathBuf,
    generation: u64,
}

impl WorkspaceRootLease {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for WorkspaceRootLease {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.activity.lock()
            && let Some(entry) = guard.get_mut(&self.canonical_root)
            && entry.generation == self.generation
        {
            entry.active_count = entry.active_count.saturating_sub(1);
        }
        self.drain_notify.notify_waiters();
    }
}

/// Complete Gates 0–5 local deterministic guard pipeline.
pub struct LocalGuardPipeline {
    pub kill_switch: Arc<KillSwitch>,
    pub authorized_workspaces: Mutex<Vec<PathBuf>>,
    #[cfg(unix)]
    pub pinned_workspaces: Arc<RwLock<HashMap<PathBuf, Arc<PinnedWorkspaceRoot>>>>,
    root_activity: Arc<Mutex<HashMap<PathBuf, WorkspaceRootActivityEntry>>>,
    root_drain_notify: Arc<Notify>,
    pub automation_rules: Mutex<Vec<ScopedAutomationRule>>,
    pub tier3: Arc<Tier3AsyncApprovalCoordinator>,
}

impl LocalGuardPipeline {
    pub fn new(
        authorized_workspaces: Vec<PathBuf>,
        automation_rules: Vec<ScopedAutomationRule>,
    ) -> Self {
        #[cfg(unix)]
        let pinned_map = {
            let mut map = HashMap::new();
            for ws in &authorized_workspaces {
                if let Ok(pinned) = pin_workspace_root_from_slash(ws) {
                    map.insert(pinned.canonical_path.clone(), Arc::new(pinned));
                }
            }
            Arc::new(RwLock::new(map))
        };
        Self {
            kill_switch: Arc::new(KillSwitch::new()),
            authorized_workspaces: Mutex::new(authorized_workspaces),
            #[cfg(unix)]
            pinned_workspaces: pinned_map,
            root_activity: Arc::new(Mutex::new(HashMap::new())),
            root_drain_notify: Arc::new(Notify::new()),
            automation_rules: Mutex::new(automation_rules),
            tier3: Arc::new(Tier3AsyncApprovalCoordinator::default()),
        }
    }

    /// Eagerly authorize and pin `raw` workspace root from `/` (`O_NOFOLLOW`),
    /// returning the pinned descriptor object. Fails closed on symlinks, `..`,
    /// missing directories, or sensitive paths.
    #[cfg(unix)]
    pub fn authorize_workspace_pinned(
        &self,
        raw: &Path,
    ) -> Result<Arc<PinnedWorkspaceRoot>, String> {
        let pinned = Arc::new(pin_workspace_root_from_slash(raw)?);
        let canon = pinned.canonical_path.clone();
        if let Ok(activity) = self.root_activity.lock()
            && let Some(entry) = activity.get(&canon)
            && entry.revoking
        {
            return Err(format!(
                "workspace root '{}' is currently revoking and draining active operations",
                canon.display()
            ));
        }
        {
            let mut pinned_guard = self
                .pinned_workspaces
                .write()
                .map_err(|_| "poisoned pinned_workspaces lock".to_owned())?;
            let mut ws_list = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?;
            pinned_guard.insert(canon.clone(), Arc::clone(&pinned));
            if !ws_list.contains(&canon) {
                ws_list.push(canon);
            }
        }
        Ok(pinned)
    }

    /// Eagerly authorize and pin `raw` workspace root.
    pub fn authorize_workspace(&self, raw: &Path) -> Result<PathBuf, String> {
        #[cfg(unix)]
        {
            self.authorize_workspace_pinned(raw)
                .map(|p| p.canonical_path.clone())
        }
        #[cfg(not(unix))]
        {
            let canonical = SensitivePathGuard::check_path(raw)?;
            if let Ok(activity) = self.root_activity.lock()
                && let Some(entry) = activity.get(&canonical)
                && entry.revoking
            {
                return Err(format!(
                    "workspace root '{}' is currently revoking and draining active operations",
                    canonical.display()
                ));
            }
            let mut ws_list = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?;
            if !ws_list.contains(&canonical) {
                ws_list.push(canonical.clone());
            }
            Ok(canonical)
        }
    }

    /// Atomically revoke `raw` from both `pinned_workspaces` and
    /// `authorized_workspaces`, returning the revoked canonical path if present.
    pub fn revoke_workspace(&self, raw: &Path) -> Result<Option<PathBuf>, String> {
        #[cfg(unix)]
        let target = normalize_platform_leading_dir_aliases(raw);
        #[cfg(not(unix))]
        let target = raw.to_path_buf();

        let target_canon = SensitivePathGuard::check_path(&target).ok();
        let mut removed_path = None;
        #[cfg(unix)]
        {
            let mut pinned_guard = self
                .pinned_workspaces
                .write()
                .map_err(|_| "poisoned pinned_workspaces lock".to_owned())?;
            if let Some(removed) = pinned_guard.remove(&target) {
                removed_path = Some(removed.canonical_path.clone());
            }
            if let Some(ref c) = target_canon
                && let Some(removed) = pinned_guard.remove(c)
            {
                removed_path = Some(removed.canonical_path.clone());
            }
            let mut ws_list = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?;
            let before = ws_list.len();
            ws_list.retain(|p| {
                let norm = normalize_platform_leading_dir_aliases(p);
                p != raw
                    && norm != target
                    && target_canon.as_ref().is_none_or(|c| p != c && &norm != c)
            });
            if removed_path.is_none() && ws_list.len() < before {
                removed_path = Some(target_canon.unwrap_or(target));
            }
        }
        #[cfg(not(unix))]
        {
            let mut ws_list = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?;
            let before = ws_list.len();
            ws_list.retain(|p| {
                p != raw && p != &target && target_canon.as_ref().is_none_or(|c| p != c)
            });
            if ws_list.len() < before {
                removed_path = Some(target_canon.unwrap_or(target));
            }
        }
        Ok(removed_path)
    }

    /// Acquire a per-root active operation lease for `pinned` in one critical
    /// section verifying kill-switch, pinned root pointer identity, and `!revoking`.
    #[cfg(unix)]
    pub fn acquire_root_write_lease_pinned(
        &self,
        pinned: &Arc<PinnedWorkspaceRoot>,
    ) -> Result<WorkspaceRootLease, String> {
        if self.kill_switch.is_engaged() {
            return Err("mmmux kill switch is engaged".to_owned());
        }
        let pinned_guard = self
            .pinned_workspaces
            .read()
            .map_err(|_| "poisoned pinned_workspaces lock".to_owned())?;
        let still_pinned = pinned_guard
            .get(&pinned.canonical_path)
            .is_some_and(|cur| Arc::ptr_eq(cur, pinned));
        if !still_pinned {
            return Err(format!(
                "workspace root '{}' is not pinned or was replaced",
                pinned.canonical_path.display()
            ));
        }
        let mut guard = self
            .root_activity
            .lock()
            .map_err(|_| "poisoned root_activity lock".to_owned())?;
        let entry =
            guard
                .entry(pinned.canonical_path.clone())
                .or_insert(WorkspaceRootActivityEntry {
                    generation: 1,
                    active_count: 0,
                    revoking: false,
                });
        if entry.revoking {
            return Err(format!(
                "workspace root '{}' is revoking",
                pinned.canonical_path.display()
            ));
        }
        entry.active_count = entry.active_count.saturating_add(1);
        Ok(WorkspaceRootLease {
            activity: Arc::clone(&self.root_activity),
            drain_notify: Arc::clone(&self.root_drain_notify),
            canonical_root: pinned.canonical_path.clone(),
            generation: entry.generation,
        })
    }

    /// Acquire a per-root active operation lease for `canonical_root`.
    /// Fails closed if the root is no longer authorized or is currently revoking.
    pub fn acquire_root_write_lease(
        &self,
        canonical_root: &Path,
    ) -> Result<WorkspaceRootLease, String> {
        if self.kill_switch.is_engaged() {
            return Err("mmmux kill switch is engaged".to_owned());
        }
        #[cfg(unix)]
        let pinned_guard = self
            .pinned_workspaces
            .read()
            .map_err(|_| "poisoned pinned_workspaces lock".to_owned())?;
        #[cfg(unix)]
        let is_authorized = pinned_guard.contains_key(canonical_root);
        #[cfg(not(unix))]
        let is_authorized = self
            .authorized_workspaces
            .lock()
            .map_err(|_| "poisoned workspaces lock".to_owned())?
            .iter()
            .any(|p| p == canonical_root);
        if !is_authorized {
            return Err(format!(
                "workspace root '{}' is not authorized",
                canonical_root.display()
            ));
        }
        let mut guard = self
            .root_activity
            .lock()
            .map_err(|_| "poisoned root_activity lock".to_owned())?;
        let entry =
            guard
                .entry(canonical_root.to_path_buf())
                .or_insert(WorkspaceRootActivityEntry {
                    generation: 1,
                    active_count: 0,
                    revoking: false,
                });
        if entry.revoking {
            return Err(format!(
                "workspace root '{}' is revoking",
                canonical_root.display()
            ));
        }
        entry.active_count = entry.active_count.saturating_add(1);
        Ok(WorkspaceRootLease {
            activity: Arc::clone(&self.root_activity),
            drain_notify: Arc::clone(&self.root_drain_notify),
            canonical_root: canonical_root.to_path_buf(),
            generation: entry.generation,
        })
    }

    /// Current active lease count for `canonical_root` (diagnostic/testing helper).
    pub fn active_root_lease_count(&self, canonical_root: &Path) -> usize {
        self.root_activity
            .lock()
            .ok()
            .and_then(|g| g.get(canonical_root).map(|e| e.active_count))
            .unwrap_or(0)
    }

    /// Atomically remove `raw` from pinned/authorized workspaces and mark its
    /// activity entry `revoking = true`, returning `(removed_path, drain_key, revoke_gen)`.
    pub fn begin_revoke_workspace(
        &self,
        raw: &Path,
    ) -> Result<(Option<PathBuf>, PathBuf, u64), String> {
        #[cfg(unix)]
        let target = normalize_platform_leading_dir_aliases(raw);
        #[cfg(not(unix))]
        let target = raw.to_path_buf();
        let target_canon = SensitivePathGuard::check_path(&target).ok();

        let removed = self.revoke_workspace(raw)?;
        let drain_key = removed.clone().or(target_canon).unwrap_or(target);
        let mut guard = self
            .root_activity
            .lock()
            .map_err(|_| "poisoned root_activity lock".to_owned())?;
        let entry = guard
            .entry(drain_key.clone())
            .or_insert(WorkspaceRootActivityEntry {
                generation: 1,
                active_count: 0,
                revoking: true,
            });
        entry.revoking = true;
        Ok((removed, drain_key, entry.generation))
    }

    /// Asynchronously drain any in-flight `WorkspaceRootLease` for `(drain_key, revoke_gen)`
    /// up to `drain_timeout`. Clears `revoking` and advances `generation` ONLY after drain succeeds.
    pub async fn drain_revoking_workspace(
        &self,
        drain_key: &Path,
        revoke_gen: u64,
        drain_timeout: Duration,
    ) -> Result<(), String> {
        let notified = self.root_drain_notify.notified();
        tokio::pin!(notified);
        let deadline = tokio::time::Instant::now() + drain_timeout;
        loop {
            notified.as_mut().enable();
            let remaining_active = {
                let guard = self
                    .root_activity
                    .lock()
                    .map_err(|_| "poisoned root_activity lock".to_owned())?;
                guard
                    .get(drain_key)
                    .filter(|e| e.generation == revoke_gen)
                    .map_or(0, |e| e.active_count)
            };
            if remaining_active == 0 {
                break;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "workspace revocation drain timed out for '{}' ({remaining_active} active ops)",
                    drain_key.display()
                ));
            }
            if tokio::time::timeout(deadline - now, &mut notified)
                .await
                .is_err()
            {
                let still_active = self
                    .root_activity
                    .lock()
                    .map_err(|_| "poisoned root_activity lock".to_owned())?
                    .get(drain_key)
                    .filter(|e| e.generation == revoke_gen)
                    .map_or(0, |e| e.active_count);
                if still_active > 0 {
                    return Err(format!(
                        "workspace revocation drain timed out for '{}' ({still_active} active ops)",
                        drain_key.display()
                    ));
                }
                break;
            }
            notified.set(self.root_drain_notify.notified());
        }

        let mut guard = self
            .root_activity
            .lock()
            .map_err(|_| "poisoned root_activity lock".to_owned())?;
        if let Some(entry) = guard.get_mut(drain_key)
            && entry.generation == revoke_gen
        {
            entry.generation = entry.generation.saturating_add(1);
            entry.revoking = false;
        }
        Ok(())
    }

    /// Atomically revoke `raw` and asynchronously drain any in-flight `WorkspaceRootLease`.
    pub async fn begin_revoke_workspace_and_drain(
        &self,
        raw: &Path,
        drain_timeout: Duration,
    ) -> Result<Option<PathBuf>, String> {
        let (removed, drain_key, revoke_gen) = self.begin_revoke_workspace(raw)?;
        self.drain_revoking_workspace(&drain_key, revoke_gen, drain_timeout)
            .await?;
        Ok(removed)
    }

    /// Submit a Tier-3 approval decision, authorizing `target_folder` BEFORE
    /// releasing the `TrustFolderSession` decision (with rollback if commit fails).
    pub fn submit_decision_with_trust_folder(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        client_trust_folder: Option<&str>,
        now_unix: u64,
    ) -> Result<Option<PathBuf>, String> {
        if decision == ApprovalDecision::TrustFolderSession {
            let server_canon = self.tier3.validate_and_resolve_pending_trust_folder(
                approval_id,
                client_trust_folder,
                now_unix,
            )?;
            let was_already_authorized = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?
                .contains(&server_canon);
            let auth_canon = self.authorize_workspace(&server_canon)?;
            if let Err(err) = self.tier3.submit_decision(approval_id, decision, now_unix) {
                if !was_already_authorized {
                    let _ = self.revoke_workspace(&auth_canon);
                }
                return Err(err);
            }
            return Ok(Some(auth_canon));
        }
        self.tier3
            .submit_decision(approval_id, decision, now_unix)?;
        Ok(None)
    }

    /// Evaluate Gates 0–5 for a single-path / single-command tool invocation.
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate(
        &self,
        ticket: &EntitlementTicket,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_path: &Path,
        command: Option<&str>,
        now_unix: u64,
        hold_timeout: Duration,
    ) -> Result<GuardOutcome, String> {
        let paths = [target_path.to_path_buf()];
        let cmds: Vec<String> = command.map(str::to_owned).into_iter().collect();
        self.evaluate_multi(
            ticket,
            caller_principal,
            device_id,
            tool_name,
            args,
            &paths,
            &cmds,
            now_unix,
            hold_timeout,
        )
        .await
    }

    /// Evaluate Gates 0–5 for a single-path / single-command tool invocation
    /// using a transport-stamped [`IngressAuthority`].
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_with_ingress(
        &self,
        authority: &IngressAuthority,
        ticket: Option<&EntitlementTicket>,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_path: &Path,
        command: Option<&str>,
        now_unix: u64,
        hold_timeout: Duration,
    ) -> Result<GuardOutcome, String> {
        let paths = [target_path.to_path_buf()];
        let cmds: Vec<String> = command.map(str::to_owned).into_iter().collect();
        self.evaluate_multi_with_ingress(
            authority,
            ticket,
            caller_principal,
            device_id,
            tool_name,
            args,
            &paths,
            &cmds,
            now_unix,
            hold_timeout,
        )
        .await
    }

    /// Evaluate Gates 0–5 across ALL extracted target paths and command steps so
    /// multi-path (`read_files`, `mmmux_fs_read`, `mmmux_fs_patch`) or multi-step
    /// (`mmmux_exec` `steps[]`) calls cannot smuggle sensitive paths or `sudo` commands.
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_multi(
        &self,
        ticket: &EntitlementTicket,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_paths: &[PathBuf],
        commands: &[String],
        now_unix: u64,
        hold_timeout: Duration,
    ) -> Result<GuardOutcome, String> {
        self.evaluate_multi_with_hold_hook(
            ticket,
            caller_principal,
            device_id,
            tool_name,
            args,
            target_paths,
            commands,
            now_unix,
            hold_timeout,
            |_, _| {},
        )
        .await
    }

    /// Evaluate Gates 0–5 across ALL extracted target paths and command steps
    /// using a transport-stamped [`IngressAuthority`].
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_multi_with_ingress(
        &self,
        authority: &IngressAuthority,
        ticket: Option<&EntitlementTicket>,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_paths: &[PathBuf],
        commands: &[String],
        now_unix: u64,
        hold_timeout: Duration,
    ) -> Result<GuardOutcome, String> {
        self.evaluate_multi_with_ingress_and_hold_hook(
            authority,
            ticket,
            caller_principal,
            device_id,
            tool_name,
            args,
            target_paths,
            commands,
            now_unix,
            hold_timeout,
            |_, _| {},
        )
        .await
    }

    /// Evaluate Gates 0–5 with an immediate `on_hold(approval_id, expires_in_sec)` hook
    /// invoked as soon as Gate 5 registers a Tier 3 hold.
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_multi_with_hold_hook<H>(
        &self,
        ticket: &EntitlementTicket,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_paths: &[PathBuf],
        commands: &[String],
        now_unix: u64,
        hold_timeout: Duration,
        on_hold: H,
    ) -> Result<GuardOutcome, String>
    where
        H: FnOnce(String, u64),
    {
        let authority = IngressAuthority::HostedCloudRelay {
            tenant_id: ticket.tenant_id.clone(),
            session_epoch: 0,
        };
        self.evaluate_multi_with_ingress_and_hold_hook(
            &authority,
            Some(ticket),
            caller_principal,
            device_id,
            tool_name,
            args,
            target_paths,
            commands,
            now_unix,
            hold_timeout,
            on_hold,
        )
        .await
    }

    /// Evaluate Gates 0–5 with explicit [`IngressAuthority`], optional cloud
    /// [`EntitlementTicket`], and an immediate `on_hold` hook.
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_multi_with_ingress_and_hold_hook<H>(
        &self,
        authority: &IngressAuthority,
        ticket: Option<&EntitlementTicket>,
        caller_principal: &str,
        device_id: &str,
        tool_name: &str,
        args: &Value,
        target_paths: &[PathBuf],
        commands: &[String],
        now_unix: u64,
        hold_timeout: Duration,
        on_hold: H,
    ) -> Result<GuardOutcome, String>
    where
        H: FnOnce(String, u64),
    {
        // Gate 0: Kill Switch
        if self.kill_switch.is_engaged() {
            return Ok(GuardOutcome::RejectedKillSwitch);
        }

        // Gate 1: Tool recognition & cloud entitlement check (standalone origins
        // bypass cloud billing while unknown tools still fail closed).
        match authorize_tool_for_ingress_at(authority, ticket, tool_name, args, now_unix) {
            AuthzDecision::Allowed => {}
            AuthzDecision::UpgradeRequired(payload) => {
                return Ok(GuardOutcome::UpgradeRequired(payload));
            }
            AuthzDecision::UnknownTool { tool_name } => {
                return Ok(GuardOutcome::RejectedUnknownTool(tool_name));
            }
        }

        // Gate 2: SensitivePathGuard across EVERY target path
        let mut canonical_paths = Vec::with_capacity(target_paths.len());
        for p in target_paths {
            match SensitivePathGuard::check_path(p) {
                Ok(cp) => canonical_paths.push(cp),
                Err(reason) => return Ok(GuardOutcome::RejectedSensitivePath(reason)),
            }
        }

        let cmd_is_destructive = commands
            .iter()
            .any(|c| is_destructive_or_privileged_command(c));

        // Gate 3: Tier 1 Workspace Fast-Pass
        let is_pathless_discovery = matches!(
            tool_name,
            "list_computers" | "mmmux_devices" | "mmmux_methods" | "mmmux_inspect" | "mmmux_since"
        ) && canonical_paths.is_empty();

        let all_inside_workspace = if canonical_paths.is_empty() {
            false
        } else {
            let roots = self
                .authorized_workspaces
                .lock()
                .map_err(|_| "poisoned workspaces lock".to_owned())?;
            canonical_paths
                .iter()
                .all(|cp| SensitivePathGuard::is_inside_authorized_roots(cp, &roots))
        };

        let is_shell_exec_tool = matches!(
            tool_name,
            "run_command" | "mmmux_exec" | "mmmux_exec_start" | "mmmux_exec_kill"
        );
        if (is_pathless_discovery || all_inside_workspace)
            && !cmd_is_destructive
            && !is_shell_exec_tool
        {
            return Ok(GuardOutcome::AllowedTier1Workspace);
        }

        // Gate 4: Tier 2 Scoped Automation Rules
        // Standalone origins use local automation rules without requiring a cloud ticket;
        // HostedCloudRelay requires `Capability::AutomationRules` on the verified ticket.
        let tier2_entitled = if authority.requires_cloud_entitlement() {
            ticket.is_some_and(|t| t.has_capability(Capability::AutomationRules))
        } else {
            true
        };
        if tier2_entitled && !cmd_is_destructive && !canonical_paths.is_empty() {
            let mut rules = self
                .automation_rules
                .lock()
                .map_err(|_| "poisoned rules lock".to_owned())?;
            for rule in rules.iter_mut() {
                let paths_ok = canonical_paths.iter().all(|cp| {
                    if commands.is_empty() {
                        rule.matches(cp, tool_name, None, now_unix)
                    } else {
                        commands
                            .iter()
                            .all(|c| rule.matches(cp, tool_name, Some(c.as_str()), now_unix))
                    }
                });
                if paths_ok {
                    rule.remaining_uses -= 1;
                    return Ok(GuardOutcome::AllowedTier2Automation {
                        rule_id: rule.rule_id.clone(),
                    });
                }
            }
        }

        // Gate 5: Tier 3 Async Approval Coordinator
        self.tier3
            .request_approval_with_hook(
                caller_principal,
                device_id,
                tool_name,
                args,
                now_unix,
                hold_timeout,
                on_hold,
            )
            .await
    }
}
