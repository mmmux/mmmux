//! `v1.7.1` Resident Daemon Cross-Device Direct Pool reuse contract (`Spec §5.3`).
//!
//! Enforces `v1.7.1`'s exact safety invariant:
//! - Pre-send failures (`NotDelivered`) may fall back across routes
//!   (`UserSpaceEasyTier -> TailnetDirect -> ManagedCloudRelay`).
//! - `PostSendUnknown` on ANY mutating call MUST fail closed immediately with
//!   zero fallback replay.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mmmux_proto::authz::IngressAuthority;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Pluggable transport route selected by the resident pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectRoute {
    UserSpaceEasyTier,
    TailnetDirect,
    ManagedCloudRelay,
    DiyCloudflareEdge,
}

/// Cross-device dispatch request delegated to the resident daemon pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossDeviceDispatchRequest {
    pub target_device_or_alias: String,
    pub client_request_id: String,
    pub is_mutating: bool,
    pub required_dedupe_kind: String,
    pub method: String,
    pub payload: Value,
}

/// Outcome returned by a single route attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrossDeviceOutcome {
    Delivered { route: DirectRoute, result: Value },
    NotDelivered { route: DirectRoute, reason: String },
    PostSendUnknownFailClosed { route: DirectRoute, reason: String },
    InFlightDuplicate { route: DirectRoute, reason: String },
    DedupeCapacityExhausted { route: DirectRoute, reason: String },
}

/// Port trait bridged onto `v1.7.1`'s resident daemon direct connection pool.
pub trait ResidentDirectPoolPort {
    /// Ordered candidate routes for `target_device_or_alias`.
    fn candidate_routes(&self, target_device_or_alias: &str) -> Vec<DirectRoute>;

    /// Attempt a single dispatch on `route`.
    fn dispatch_on_route(
        &self,
        route: DirectRoute,
        req: &CrossDeviceDispatchRequest,
    ) -> CrossDeviceOutcome;
}

/// Dispatch across `port` enforcing `v1.7.1` pre-send fallback vs `post-send unknown`
/// fail-closed semantics.
pub fn dispatch_with_fail_closed_fallback(
    port: &dyn ResidentDirectPoolPort,
    req: &CrossDeviceDispatchRequest,
) -> CrossDeviceOutcome {
    let routes = port.candidate_routes(&req.target_device_or_alias);
    if routes.is_empty() {
        return CrossDeviceOutcome::NotDelivered {
            route: DirectRoute::ManagedCloudRelay,
            reason: format!("no routes available for '{}'", req.target_device_or_alias),
        };
    }

    let mut last_not_delivered = None;
    for route in routes {
        match port.dispatch_on_route(route, req) {
            ok @ CrossDeviceOutcome::Delivered { .. } => return ok,
            fail @ (CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
            | CrossDeviceOutcome::InFlightDuplicate { .. }
            | CrossDeviceOutcome::DedupeCapacityExhausted { .. }) => {
                // Hard invariant: NEVER replay or fall back to another route once
                // a mutating request may have been sent, is in-flight, or dedupe is full.
                return fail;
            }
            nd @ CrossDeviceOutcome::NotDelivered { .. } => {
                last_not_delivered = Some(nd);
            }
        }
    }

    last_not_delivered.unwrap_or(CrossDeviceOutcome::NotDelivered {
        route: DirectRoute::ManagedCloudRelay,
        reason: "all routes failed before send".to_owned(),
    })
}

/// Dispatch across `port` while enforcing the RC1 cross-hop taint invariant:
/// `HostedCloudRelay` origins cannot initiate secondary cross-device forwarding.
pub fn dispatch_with_authority(
    port: &dyn ResidentDirectPoolPort,
    req: &CrossDeviceDispatchRequest,
    authority: &IngressAuthority,
) -> CrossDeviceOutcome {
    if !authority.allows_secondary_cross_device_hop() {
        return CrossDeviceOutcome::NotDelivered {
            route: DirectRoute::ManagedCloudRelay,
            reason: "hosted_secondary_hop_forbidden: secondary cross-device forwarding from HostedCloudRelay is forbidden".to_owned(),
        };
    }
    dispatch_with_fail_closed_fallback(port, req)
}

/// Authoritatively classify whether a cross-device dispatch request is mutating
/// and what deduplication requirement applies (`(is_mutating, required_dedupe_kind)`).
///
/// Fail-closed: unknown methods/tools default to `(true, "client_request_id")`.
pub fn classify_dispatch_mutation(method: &str, payload: &Value) -> (bool, &'static str) {
    let effective_name = if method == "tools/call" {
        payload
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| payload.pointer("/params/name").and_then(Value::as_str))
            .unwrap_or("")
    } else {
        method
    };

    match effective_name {
        "list_computers" | "browse_files" | "read_files" | "mmmux_fs_list" | "mmmux_fs_grep"
        | "mmmux_fs_read" | "mmmux_inspect" | "mmmux_exec_read" | "tools/list"
        | "daemon.status" | "computers.list" | "entitlement.status" | "guard.list_pending" => {
            (false, "none")
        }
        "run_command" => {
            let args = payload
                .get("arguments")
                .or_else(|| payload.pointer("/params/arguments"))
                .unwrap_or(payload);
            let has_continue = args
                .get("continue_run_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_command = args
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_stop = args
                .get("stop_run_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if has_continue && !has_command && !has_stop {
                (false, "none")
            } else {
                (true, "client_request_id")
            }
        }
        _ => (true, "client_request_id"),
    }
}

/// Authoritatively derived mutation safety tuple for a cross-device dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalDispatchSafety {
    pub is_mutating: bool,
    pub required_dedupe_kind: &'static str,
    pub canonical_tool_name: String,
    pub business_id: Option<String>,
}

/// Authoritatively derive and verify [`CanonicalDispatchSafety`] against `req`.
pub fn canonicalize_dispatch_safety(
    req: &CrossDeviceDispatchRequest,
) -> Result<CanonicalDispatchSafety, String> {
    let canonical_tool_name = if req.method == "tools/call" {
        req.payload
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| req.payload.pointer("/params/name").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_owned()
    } else {
        req.method.trim().to_owned()
    };

    let (derived_mutating, derived_dedupe_kind) =
        classify_dispatch_mutation(&req.method, &req.payload);
    if derived_mutating && !req.is_mutating {
        return Err(
            "mutation safety violation: mutating method cannot declare is_mutating=false"
                .to_owned(),
        );
    }
    if derived_mutating {
        let cid = req.client_request_id.trim();
        if cid.is_empty() {
            return Err(
                "mutation safety violation: mutating method requires client_request_id".to_owned(),
            );
        }
        let declared_kind = req.required_dedupe_kind.trim();
        if declared_kind != derived_dedupe_kind {
            return Err(format!(
                "mutation safety violation: required_dedupe_kind '{declared_kind}' mismatches canonical '{derived_dedupe_kind}'"
            ));
        }
        for ptr in [
            "/client_request_id",
            "/request_id",
            "/arguments/client_request_id",
            "/arguments/request_id",
            "/params/arguments/client_request_id",
            "/params/arguments/request_id",
        ] {
            if let Some(emb) = req.payload.pointer(ptr).and_then(Value::as_str)
                && !emb.trim().is_empty()
                && emb.trim() != cid
            {
                return Err(
                    "mutation safety violation: payload request id mismatches envelope client_request_id"
                        .to_owned(),
                );
            }
        }
    }
    let business_id = if req.client_request_id.trim().is_empty() {
        None
    } else {
        Some(req.client_request_id.trim().to_owned())
    };
    Ok(CanonicalDispatchSafety {
        is_mutating: derived_mutating,
        required_dedupe_kind: derived_dedupe_kind,
        canonical_tool_name,
        business_id,
    })
}

/// Validate that `req.is_mutating` and `req.client_request_id` do not downgrade
/// a mutating or unknown operation to `is_mutating: false`.
pub fn validate_dispatch_request_safety(req: &CrossDeviceDispatchRequest) -> Result<(), String> {
    canonicalize_dispatch_safety(req).map(|_| ())
}

/// Normalize tool alias names so dedupe digests match across stdio/HTTP/IPC/Pool.
pub fn normalize_tool_name_for_dedupe(tool_name: &str) -> &str {
    match tool_name.trim() {
        "fs_list" => "mmmux_fs_list",
        "fs_grep" => "mmmux_fs_grep",
        "fs_read" => "mmmux_fs_read",
        "fs_write" => "mmmux_fs_write",
        "fs_edit" => "mmmux_fs_edit",
        "exec_start" => "mmmux_exec_start",
        "exec_read" => "mmmux_exec_read",
        other => other,
    }
}

/// Extract a business `client_request_id` (or `request_id`) from tool arguments,
/// supporting both non-empty strings and non-negative JSON numbers.
pub fn extract_business_client_request_id(args: &Value) -> Option<String> {
    for key in ["client_request_id", "request_id"] {
        if let Some(val) = args.get(key) {
            if let Some(s) = val.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            } else if let Some(n) = val.as_u64() {
                return Some(n.to_string());
            } else if let Some(n) = val.as_i64()
                && n >= 0
            {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// Compute a deterministic SHA-256 digest of a canonical `(tool_name, args)` pair,
/// normalizing tool aliases and stripping transport-only keys (`client_request_id`,
/// `request_id`, `_meta`, `session_epoch`) before hashing.
pub fn canonical_compiled_digest_b64(tool_name: &str, args: &Value) -> String {
    let normalized = normalize_tool_name_for_dedupe(tool_name);
    let stripped = match args {
        Value::Object(map) => {
            let mut filtered = map.clone();
            filtered.remove("client_request_id");
            filtered.remove("request_id");
            filtered.remove("_meta");
            filtered.remove("session_epoch");
            Value::Object(filtered)
        }
        other => other.clone(),
    };
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    hasher.update(b"\0");
    if let Ok(canon) = mmmux_relay::canonical_json::canonical_bytes(&stripped, 16) {
        hasher.update(&canon);
    } else {
        hasher.update(stripped.to_string().as_bytes());
    }
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

/// Compute a deterministic SHA-256 digest of a canonical `(tool_name, args)` pair.
pub fn canonical_tool_digest_b64(tool_name: &str, args: &Value) -> String {
    canonical_compiled_digest_b64(tool_name, args)
}

/// Compute a deterministic SHA-256 digest of a dispatch request's `(method, payload)`.
/// When `method == "tools/call"`, hashes the canonical `(tool_name, arguments)` pair
/// so IPC, Pool, WSS, and UDP produce identical digests for the same tool call.
pub fn dispatch_request_digest_b64(method: &str, payload: &Value) -> String {
    if method == "tools/call" {
        let tool_name = payload
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| payload.pointer("/params/name").and_then(Value::as_str))
            .unwrap_or("");
        let empty = Value::Object(serde_json::Map::new());
        let args = payload
            .get("arguments")
            .or_else(|| payload.pointer("/params/arguments"))
            .unwrap_or(&empty);
        return canonical_tool_digest_b64(tool_name, args);
    }
    let mut hasher = Sha256::new();
    hasher.update(method.as_bytes());
    hasher.update(b"\0");
    if let Ok(canon) = mmmux_relay::canonical_json::canonical_bytes(payload, 16) {
        hasher.update(&canon);
    } else {
        hasher.update(payload.to_string().as_bytes());
    }
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedDedupeState {
    InFlight,
    Completed(Value),
    UnknownPostSend(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SharedDedupeEntry {
    request_digest: String,
    state: SharedDedupeState,
    expires_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedDedupeLookup {
    Proceed,
    ReplayCached(Value),
    InFlightDuplicate,
    UnknownPostSend(String),
    Conflict(String),
    CapacityExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SharedDedupeKey {
    pub tenant_id: String,
    pub caller_principal: String,
    pub target_device_id: String,
    pub tool_name: String,
    pub request_id: String,
}

impl SharedDedupeKey {
    pub fn new(
        tenant_id: impl Into<String>,
        caller_principal: impl Into<String>,
        target_device_id: impl Into<String>,
        tool_name: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self {
            tenant_id: tenant_id.into().trim().to_owned(),
            caller_principal: caller_principal.into().trim().to_owned(),
            target_device_id: target_device_id.into().trim().to_owned(),
            tool_name: tool_name.into().trim().to_owned(),
            request_id: request_id.into().trim().to_owned(),
        }
    }

    pub fn try_new(
        tenant_id: impl Into<String>,
        caller_principal: impl Into<String>,
        target_device_id: impl Into<String>,
        tool_name: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Result<Self, String> {
        let key = Self::new(
            tenant_id,
            caller_principal,
            target_device_id,
            tool_name,
            request_id,
        );
        if key.has_empty_component() {
            return Err("dedupe key components must be non-empty".to_owned());
        }
        Ok(key)
    }

    pub fn has_empty_component(&self) -> bool {
        self.tenant_id.trim().is_empty()
            || self.caller_principal.trim().is_empty()
            || self.target_device_id.trim().is_empty()
            || self.tool_name.trim().is_empty()
            || self.request_id.trim().is_empty()
    }
}

/// Shared cross-transport mutation deduplication registry (`WSS` / `IPC` / `Pool` / `UDP P2P`).
/// Evicts ONLY expired `Completed` terminal entries; never expires or evicts `InFlight` or
/// `UnknownPostSend` entries.
pub struct SharedMutationDedupeRegistry {
    max_entries: usize,
    ttl_secs: u64,
    entries: Mutex<HashMap<SharedDedupeKey, SharedDedupeEntry>>,
}

impl Default for SharedMutationDedupeRegistry {
    fn default() -> Self {
        Self::new(2048, 300)
    }
}

impl SharedMutationDedupeRegistry {
    pub fn new(max_entries: usize, ttl_secs: u64) -> Self {
        Self {
            max_entries: max_entries.max(1),
            ttl_secs: ttl_secs.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn begin_or_lookup_key(
        &self,
        key: &SharedDedupeKey,
        request_digest: &str,
        now_unix: u64,
    ) -> SharedDedupeLookup {
        if key.has_empty_component() {
            return SharedDedupeLookup::Conflict(
                "dedupe key components must be non-empty".to_owned(),
            );
        }
        let Ok(mut guard) = self.entries.lock() else {
            return SharedDedupeLookup::CapacityExhausted;
        };
        if let Some(existing) = guard.get(key).cloned() {
            // ONLY `Completed` entries expire by TTL; `InFlight` and `UnknownPostSend` remain pinned.
            let expired_completed = matches!(existing.state, SharedDedupeState::Completed(_))
                && now_unix >= existing.expires_at_unix;
            if !expired_completed {
                if existing.request_digest != request_digest {
                    return SharedDedupeLookup::Conflict(format!(
                        "conflicting payload for existing client_request_id '{}'",
                        key.request_id
                    ));
                }
                return match existing.state {
                    SharedDedupeState::InFlight => SharedDedupeLookup::InFlightDuplicate,
                    SharedDedupeState::Completed(val) => SharedDedupeLookup::ReplayCached(val),
                    SharedDedupeState::UnknownPostSend(reason) => {
                        SharedDedupeLookup::UnknownPostSend(reason)
                    }
                };
            }
            guard.remove(key);
        }

        if guard.len() >= self.max_entries {
            guard.retain(|_, v| {
                !matches!(v.state, SharedDedupeState::Completed(_)) || now_unix < v.expires_at_unix
            });
            if guard.len() >= self.max_entries {
                return SharedDedupeLookup::CapacityExhausted;
            }
        }

        guard.insert(
            key.clone(),
            SharedDedupeEntry {
                request_digest: request_digest.to_owned(),
                state: SharedDedupeState::InFlight,
                expires_at_unix: now_unix.saturating_add(self.ttl_secs),
            },
        );
        SharedDedupeLookup::Proceed
    }

    pub fn complete_key(&self, key: &SharedDedupeKey, result: Value, now_unix: u64) {
        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(key)
        {
            entry.state = SharedDedupeState::Completed(result);
            entry.expires_at_unix = now_unix.saturating_add(self.ttl_secs);
        }
    }

    pub fn mark_post_send_unknown_key(&self, key: &SharedDedupeKey, reason: String, now_unix: u64) {
        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(key)
        {
            entry.state = SharedDedupeState::UnknownPostSend(reason);
            entry.expires_at_unix = now_unix.saturating_add(self.ttl_secs);
        }
    }

    pub fn abort_pre_send_key(&self, key: &SharedDedupeKey) {
        if let Ok(mut guard) = self.entries.lock()
            && guard
                .get(key)
                .is_some_and(|e| matches!(e.state, SharedDedupeState::InFlight))
        {
            guard.remove(key);
        }
    }

    pub fn begin_or_lookup(
        &self,
        caller_principal: &str,
        target_device_id: &str,
        request_id: &str,
        request_digest: &str,
        now_unix: u64,
    ) -> SharedDedupeLookup {
        let key = SharedDedupeKey::new(
            "default",
            caller_principal,
            target_device_id,
            "*",
            request_id,
        );
        self.begin_or_lookup_key(&key, request_digest, now_unix)
    }

    pub fn complete(
        &self,
        caller_principal: &str,
        target_device_id: &str,
        request_id: &str,
        result: Value,
        now_unix: u64,
    ) {
        let key = SharedDedupeKey::new(
            "default",
            caller_principal,
            target_device_id,
            "*",
            request_id,
        );
        self.complete_key(&key, result, now_unix);
    }

    pub fn mark_post_send_unknown(
        &self,
        caller_principal: &str,
        target_device_id: &str,
        request_id: &str,
        reason: String,
        now_unix: u64,
    ) {
        let key = SharedDedupeKey::new(
            "default",
            caller_principal,
            target_device_id,
            "*",
            request_id,
        );
        self.mark_post_send_unknown_key(&key, reason, now_unix);
    }

    pub fn abort_pre_send(&self, caller_principal: &str, target_device_id: &str, request_id: &str) {
        let key = SharedDedupeKey::new(
            "default",
            caller_principal,
            target_device_id,
            "*",
            request_id,
        );
        self.abort_pre_send_key(&key);
    }
}

/// RAII guard for an acquired `InFlight` slot in [`SharedMutationDedupeRegistry`].
/// If dropped without explicit completion/abort, automatically aborts pre-send if
/// `mark_side_effect_started()` was not called, or records `UnknownPostSend` if it was.
pub struct OwnedInFlightDedupeGuard {
    registry: Arc<SharedMutationDedupeRegistry>,
    key: SharedDedupeKey,
    side_effect_started: bool,
    armed: bool,
}

impl OwnedInFlightDedupeGuard {
    pub fn new(registry: Arc<SharedMutationDedupeRegistry>, key: SharedDedupeKey) -> Self {
        Self {
            registry,
            key,
            side_effect_started: false,
            armed: true,
        }
    }

    pub fn mark_side_effect_started(&mut self) {
        self.side_effect_started = true;
    }

    pub fn complete(mut self, result: Value, now_unix: u64) {
        self.armed = false;
        self.registry.complete_key(&self.key, result, now_unix);
    }

    pub fn mark_post_send_unknown(mut self, reason: String, now_unix: u64) {
        self.armed = false;
        self.registry
            .mark_post_send_unknown_key(&self.key, reason, now_unix);
    }

    pub fn abort_pre_send(mut self) {
        self.armed = false;
        self.registry.abort_pre_send_key(&self.key);
    }
}

impl Drop for OwnedInFlightDedupeGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if self.side_effect_started {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            self.registry.mark_post_send_unknown_key(
                &self.key,
                "dropped_or_cancelled_after_side_effect_start".to_owned(),
                now,
            );
        } else {
            self.registry.abort_pre_send_key(&self.key);
        }
    }
}
