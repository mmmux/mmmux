//! Dual-point tool entitlement authorizer covering Consumer 6-Tool and Pro
//! 18-Tool profiles identically at cloud relay and local `host.rs`.

use crate::entitlement::{Capability, EntitlementTicket};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical upgrade URL returned on Free-tier write/exec/agent denials.
pub const UPGRADE_BILLING_URL: &str = "https://app.mmmux.com/billing?intent=unlock_write";

/// Machine- and LLM-friendly read-only capability response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeRequiredPayload {
    pub ok: bool,
    pub error_code: String,
    pub human_message: String,
    pub ai_instruction: String,
    pub upgrade_url: String,
    pub retry_same_session_supported: bool,
    pub required_capability: Capability,
}

impl UpgradeRequiredPayload {
    pub fn for_capability(required_capability: Capability) -> Self {
        Self {
            ok: false,
            error_code: "upgrade_required_for_write_and_exec".to_owned(),
            human_message: "This managed session is in read-only mode. Enable write and execution capabilities in your account console to unlock file edits, command execution, and local agent dispatch, or use local/self-hosted mode.".to_owned(),
            ai_instruction: "Inform the user concisely that mmmux Read-Only mode protected their computer from modifications. They can enable write and execution capabilities in their account console or switch to local/self-hosted mode, then say 'continue' in this exact chat.".to_owned(),
            upgrade_url: UPGRADE_BILLING_URL.to_owned(),
            retry_same_session_supported: true,
            required_capability,
        }
    }
}

/// Non-serializable transport-stamped ingress authority.
///
/// Separates local safety policy & tool recognition from cloud billing
/// (`EntitlementTicket`): standalone local, owner-paired direct peer, and
/// self-hosted DIY single-tenant Worker origins execute 100% free offline
/// without a cloud ticket, while `HostedCloudRelay` enforces `EntitlementTicket`
/// capabilities and forbids secondary cross-device hops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressAuthority {
    LocalLoopbackOrIpc,
    OwnerPairedDirectPeer,
    DiySingleTenantWorker,
    HostedCloudRelay {
        tenant_id: String,
        session_epoch: u64,
    },
}

// Compile-time guarantee: `IngressAuthority` must NEVER implement `serde::Serialize`
// or `serde::Deserialize` so it cannot be forged from wire payloads.
#[allow(dead_code)]
const _: () = {
    trait NotSerialize {
        fn check() {}
    }
    trait NotDeserialize {
        fn check() {}
    }
    struct Wrapper<T>(core::marker::PhantomData<T>);
    impl<T: serde::Serialize> NotSerialize for Wrapper<T> {}
    impl NotSerialize for Wrapper<IngressAuthority> {}
    impl<'de, T: serde::Deserialize<'de>> NotDeserialize for Wrapper<T> {}
    impl NotDeserialize for Wrapper<IngressAuthority> {}
    fn _assert_ingress_authority_non_serde() {
        <Wrapper<IngressAuthority> as NotSerialize>::check();
        <Wrapper<IngressAuthority> as NotDeserialize>::check();
    }
};

impl IngressAuthority {
    /// Returns `true` when the request originated from (or traversed) the
    /// hosted multi-region cloud relay.
    pub fn is_hosted_cloud(&self) -> bool {
        matches!(self, Self::HostedCloudRelay { .. })
    }

    /// Returns `true` only when cloud `EntitlementTicket` checks apply.
    pub fn requires_cloud_entitlement(&self) -> bool {
        self.is_hosted_cloud()
    }

    /// Returns `true` when secondary cross-device forwarding is permitted.
    /// In RC1, `HostedCloudRelay` origins cannot initiate secondary hops so a
    /// `FreeStarter` session on Machine A can never launder a call into
    /// `OwnerPairedDirectPeer` on Machine B.
    pub fn allows_secondary_cross_device_hop(&self) -> bool {
        !self.is_hosted_cloud()
    }

    /// Monotonic cross-hop taint propagation invariant:
    /// `hosted_out = hosted_in || hop_is_hosted`.
    pub fn taint_cross_hop(
        origin: &Self,
        hop_is_hosted: bool,
        hop_tenant_id: &str,
        hop_session_epoch: u64,
    ) -> Self {
        match origin {
            Self::HostedCloudRelay {
                tenant_id,
                session_epoch,
            } => Self::HostedCloudRelay {
                tenant_id: tenant_id.clone(),
                session_epoch: *session_epoch,
            },
            _ if hop_is_hosted => Self::HostedCloudRelay {
                tenant_id: hop_tenant_id.to_owned(),
                session_epoch: hop_session_epoch,
            },
            other => other.clone(),
        }
    }
}

/// Authorization decision returned by [`authorize_tool_entitlement`] and
/// [`authorize_tool_for_ingress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthzDecision {
    Allowed,
    UpgradeRequired(UpgradeRequiredPayload),
    UnknownTool { tool_name: String },
}

/// Determine the minimum required capability for a Consumer 6-Tool or Pro
/// 18-Tool invocation. Returns `None` for unknown tools or methods so callers
/// fail closed instead of treating unknown inputs as valid `ExecCmd`.
pub fn required_capability_for_tool(tool_name: &str, args: &Value) -> Option<Capability> {
    match tool_name {
        // Consumer 6-Tool Read-Only + Read-Only Task Event Backbone Tools
        "list_computers" => Some(Capability::InspectDevices),
        "task_events" | "task_wait" => Some(Capability::InspectDevices),
        "browse_files" | "read_files" => Some(Capability::ReadFs),

        // Consumer 6-Tool Paid Actions
        "write_file" => Some(Capability::WriteFs),
        "run_command" => Some(Capability::ExecCmd),
        "dispatch_agent" => Some(Capability::DispatchAgent),

        // Pro 18-Tool Read-Only
        "mmmux_devices" | "mmmux_methods" | "mmmux_since" | "mmmux_consult" => {
            Some(Capability::InspectDevices)
        }
        "mmmux_inspect" => classify_inspect_capabilities(args).into_iter().next(),
        "mmmux_fs_list" | "mmmux_fs_read" | "mmmux_fs_grep" | "mmmux_fs_image" => {
            Some(Capability::ReadFs)
        }
        "mmmux_skill" => Some(classify_skill_tool_capability(args)),

        // Pro 18-Tool Write / Exec / Agent
        "mmmux_fs_write" | "mmmux_fs_edit" | "mmmux_fs_patch" => Some(Capability::WriteFs),
        "mmmux_exec" | "mmmux_exec_start" | "mmmux_exec_read" | "mmmux_exec_kill" => {
            Some(Capability::ExecCmd)
        }
        "mmmux_prompt" | "mmmux_tell" | "mmmux_spawn" | "mmmux_stop" => {
            Some(Capability::DispatchAgent)
        }

        // `mmmux_git` distinguishes read-only inspection from mutating git ops
        "mmmux_git" => Some(classify_git_capability(args)),

        // `mmmux_call` inspects the `method` parameter
        "mmmux_call" => classify_call_capability(args),

        // Fail closed: unknown tools are rejected explicitly rather than defaulted
        _ => None,
    }
}

/// Determine **all** capabilities required for a tool call.
///
/// For `mmmux_inspect`, requesting `include_tail_lines > 0` requires `ReadFs`
/// and requesting `include_git == true` requires `ReadGit`; supplying both
/// requires both capabilities. Unknown tools return `None` so callers fail closed.
pub fn required_capabilities_for_tool(tool_name: &str, args: &Value) -> Option<Vec<Capability>> {
    match tool_name {
        "mmmux_inspect" => Some(classify_inspect_capabilities(args)),
        _ => required_capability_for_tool(tool_name, args).map(|cap| vec![cap]),
    }
}

fn classify_inspect_capabilities(args: &Value) -> Vec<Capability> {
    let wants_tail = args
        .get("include_tail_lines")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0);
    let wants_git = args.get("include_git").and_then(Value::as_bool) == Some(true);
    let mut caps = Vec::new();
    if wants_tail {
        caps.push(Capability::ReadFs);
    }
    if wants_git {
        caps.push(Capability::ReadGit);
    }
    if caps.is_empty() {
        caps.push(Capability::InspectDevices);
    }
    caps
}

/// Authorize a tool call against a verified [`EntitlementTicket`].
pub fn authorize_tool_entitlement(
    ticket: &EntitlementTicket,
    tool_name: &str,
    args: &Value,
) -> AuthzDecision {
    let Some(required) = required_capabilities_for_tool(tool_name, args) else {
        return AuthzDecision::UnknownTool {
            tool_name: tool_name.to_owned(),
        };
    };
    if let Some(missing) = required
        .into_iter()
        .find(|cap| !ticket.has_capability(*cap))
    {
        AuthzDecision::UpgradeRequired(UpgradeRequiredPayload::for_capability(missing))
    } else {
        AuthzDecision::Allowed
    }
}

/// Authorize a tool call for a transport-stamped [`IngressAuthority`].
///
/// Unknown tools fail closed for ALL origins. Standalone local/direct/DIY
/// origins bypass cloud `EntitlementTicket` billing checks while `HostedCloudRelay`
/// strictly verifies tenant-matching `EntitlementTicket` capabilities.
pub fn authorize_tool_for_ingress(
    authority: &IngressAuthority,
    ticket: Option<&EntitlementTicket>,
    tool_name: &str,
    args: &Value,
) -> AuthzDecision {
    let Some(required) = required_capabilities_for_tool(tool_name, args) else {
        return AuthzDecision::UnknownTool {
            tool_name: tool_name.to_owned(),
        };
    };
    if !authority.requires_cloud_entitlement() {
        return AuthzDecision::Allowed;
    }
    match authority {
        IngressAuthority::HostedCloudRelay { tenant_id, .. } => {
            let Some(t) = ticket.filter(|t| t.tenant_id == *tenant_id) else {
                return AuthzDecision::UpgradeRequired(UpgradeRequiredPayload::for_capability(
                    required[0],
                ));
            };
            if let Some(missing) = required.into_iter().find(|cap| !t.has_capability(*cap)) {
                AuthzDecision::UpgradeRequired(UpgradeRequiredPayload::for_capability(missing))
            } else {
                AuthzDecision::Allowed
            }
        }
        _ => AuthzDecision::Allowed,
    }
}

/// Time-checked variant of [`authorize_tool_for_ingress`] enforcing
/// `EntitlementTicket::is_active_at(now_unix_sec)` for `HostedCloudRelay`.
pub fn authorize_tool_for_ingress_at(
    authority: &IngressAuthority,
    ticket: Option<&EntitlementTicket>,
    tool_name: &str,
    args: &Value,
    now_unix_sec: u64,
) -> AuthzDecision {
    let Some(required) = required_capabilities_for_tool(tool_name, args) else {
        return AuthzDecision::UnknownTool {
            tool_name: tool_name.to_owned(),
        };
    };
    if !authority.requires_cloud_entitlement() {
        return AuthzDecision::Allowed;
    }
    match authority {
        IngressAuthority::HostedCloudRelay { tenant_id, .. } => {
            let Some(t) =
                ticket.filter(|t| t.tenant_id == *tenant_id && t.is_active_at(now_unix_sec))
            else {
                return AuthzDecision::UpgradeRequired(UpgradeRequiredPayload::for_capability(
                    required[0],
                ));
            };
            if let Some(missing) = required.into_iter().find(|cap| !t.has_capability(*cap)) {
                AuthzDecision::UpgradeRequired(UpgradeRequiredPayload::for_capability(missing))
            } else {
                AuthzDecision::Allowed
            }
        }
        _ => AuthzDecision::Allowed,
    }
}

fn classify_skill_tool_capability(args: &Value) -> Capability {
    let action = args
        .get("action")
        .or_else(|| args.get("operation"))
        .and_then(Value::as_str)
        .unwrap_or("load")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "" | "list" | "load" | "get" | "read" | "search" => Capability::ReadFs,
        _ => Capability::WriteFs,
    }
}

fn classify_git_capability(args: &Value) -> Capability {
    let action = args
        .get("action")
        .or_else(|| args.get("subcommand"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "status" | "diff" | "log" | "show" | "identity" => Capability::ReadGit,
        "branch" => {
            let list_only = args
                .get("args")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("--list")))
                || args.get("list").and_then(Value::as_bool) == Some(true);
            if list_only {
                Capability::ReadGit
            } else {
                Capability::WriteFs
            }
        }
        _ => Capability::WriteFs,
    }
}

fn classify_call_capability(args: &Value) -> Option<Capability> {
    let method = args
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if matches!(
        method,
        "mmmux.core.status"
            | "mmmux.core.terminals.list"
            | "mmmux.core.terminals.get"
            | "mmmux.core.terminals.read"
            | "mmmux.terminals.list"
            | "mmmux.terminals.get"
            | "mmmux.terminals.read"
            | "mmmux.terminal.list"
            | "mmmux.terminal.get"
            | "mmmux.terminal.read"
            | "mmmux.terminal.search"
            | "mmmux.machine.list"
            | "mmmux.machine.file.read"
            | "mmmux.request.status"
            | "mmmux.skill.list"
            | "mmmux.skill.load"
            | "mmmux.skill.get"
            | "mmmux.skill.read"
            | "mmmux.skill.search"
    ) {
        return Some(Capability::ReadFs);
    }

    if matches!(
        method,
        "mmmux.skill.save" | "mmmux.skill.write" | "mmmux.skill.delete"
    ) || method.starts_with("mmmux.skill.")
    {
        return Some(Capability::WriteFs);
    }

    if matches!(
        method,
        "mmmux.agent.task.dispatch"
            | "mmmux.agent.run"
            | "mmmux.agent.cancel"
            | "mmmux.sessions.tell"
    ) || method.starts_with("mmmux.agent.")
    {
        return Some(Capability::DispatchAgent);
    }

    if matches!(
        method,
        "mmmux.terminal.run"
            | "mmmux.terminal.send"
            | "mmmux.terminal.keys"
            | "mmmux.terminal.kill"
            | "mmmux.terminals.run"
            | "mmmux.terminals.send"
            | "mmmux.terminals.keys"
            | "mmmux.terminals.kill"
            | "mmmux.terminals.interrupt"
            | "mmmux.machine.exec"
            | "mmmux.exec.wait"
    ) {
        return Some(Capability::ExecCmd);
    }

    if matches!(
        method,
        "mmmux.browser.open"
            | "mmmux.browser.actuate"
            | "mmmux.browser.observe"
            | "mmmux.browser.close"
            | "mmmux.webchat.send"
            | "mmmux.webchat.wake"
            | "mmmux.webchat.status"
    ) || method.starts_with("mmmux.browser")
        || method.starts_with("mmmux.webchat")
    {
        return Some(Capability::BrowserActuate);
    }

    if matches!(
        method,
        "mmmux.machine.file.write" | "mmmux.machine.file.edit"
    ) {
        return Some(Capability::WriteFs);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_call_covers_all_nine_mmmux_methods() {
        for ro in [
            "mmmux.terminals.list",
            "mmmux.terminals.get",
            "mmmux.terminals.read",
        ] {
            assert_eq!(
                classify_call_capability(&serde_json::json!({ "method": ro })),
                Some(Capability::ReadFs),
                "expected ReadFs for {ro}"
            );
        }
        for exec in ["mmmux.terminals.send", "mmmux.terminals.interrupt"] {
            assert_eq!(
                classify_call_capability(&serde_json::json!({ "method": exec })),
                Some(Capability::ExecCmd),
                "expected ExecCmd for {exec}"
            );
        }
        for agent in [
            "mmmux.agent.task.dispatch",
            "mmmux.agent.task.status",
            "mmmux.agent.task.reply",
            "mmmux.agent.task.stop",
        ] {
            assert_eq!(
                classify_call_capability(&serde_json::json!({ "method": agent })),
                Some(Capability::DispatchAgent),
                "expected DispatchAgent for {agent}"
            );
        }
    }
}
