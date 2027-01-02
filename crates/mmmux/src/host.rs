//! `v2.0` (`mmmux`) host runtime (`crates/mmmux`):
//! - `argv[0]` multi-entrypoint dispatch (`mm` / `mmmux` / `mmmuxd`)
//! - `ResidentDirectPoolPort` cross-device connection pool adapter
//! - Shared `LocalGuardPipeline` (Gates 0–5), `Consumer6` facade, and `mmmuxd.sock` IPC

use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signer as _, SigningKey};
use futures_util::{SinkExt as _, StreamExt as _};
use mmmux_core::brand::{BRAND_CLI_ALIAS, BRAND_CLI_PRIMARY, BRAND_DAEMON, BRAND_IPC_SOCKET_NAME};
use mmmux_core::channel_adapter::{
    ChannelAdapter as _, HcCliAdapter, HcTerminalInfo, TransitionMonitor,
};
use mmmux_core::consumer_facade::{
    AdaptiveCommandOutcome, DEFAULT_SYNC_COMMAND_BUDGET, ToolProfile, consumer_tool_definitions,
    execute_adaptive_command,
};
use mmmux_core::direct_pool_port::{
    CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, OwnedInFlightDedupeGuard,
    ResidentDirectPoolPort, SharedDedupeKey, SharedDedupeLookup, SharedMutationDedupeRegistry,
    canonical_tool_digest_b64, canonicalize_dispatch_safety, dispatch_request_digest_b64,
};
use mmmux_core::guard::ApprovalDecision;
#[cfg(target_os = "macos")]
use mmmux_core::guard::walk_dir_from_slash_nofollow;
use mmmux_core::guard::{
    DEFAULT_APPROVAL_HOLD_TIMEOUT, GuardOutcome, LocalGuardPipeline, SensitivePathGuard,
};
#[cfg(unix)]
use mmmux_core::guard::{PinnedWorkspaceRoot, normalize_platform_leading_dir_aliases};
use mmmux_core::ipc::{
    ComputerStatus, DaemonIpcState, IpcServerHandle, default_ipc_socket_path,
    handle_nsh_ipc_send_line as core_handle_nsh_ipc_send_line,
};
#[cfg(unix)]
use mmmux_core::ipc::{IpcClient, IpcServer};
#[cfg(any(unix, test))]
use mmmux_core::p2p_mesh::generate_ephemeral_signing_key;
use mmmux_core::p2p_mesh::{
    P2pMeshState, PairEd25519Identity, PeerKeyring, TrackedInFlightFrame, UdpDataHandler,
    UserSpaceUdpMeshNode, preferred_route_for_addr, reconcile_with_wss_fallback,
};
use mmmux_core::pty_attach_host::{
    PtyAttachHostManager, PtyOpenSpec, PtyReadOutcome, PtyTerminalBackend, PtyTerminalHandle,
};
use mmmux_proto::authz::{IngressAuthority, authorize_tool_for_ingress};
use mmmux_proto::entitlement::{
    Capability, EntitlementKeyring, EntitlementTicket, PlanTier, verify_ticket,
};
use mmmux_proto::frames::{
    ApprovalHoldV2, ConnectMode, ControlFrameV2, HelloV2, MAX_FRAME_BYTES,
    MAX_SUPERVISOR_SUMMARY_BYTES, P2pSignalV2, PROTOCOL_VERSION_V2, SupervisorActionDispatchV2,
    SupervisorActionKind, SupervisorActionOutcome, SupervisorActionReceiptV2, decode_frame,
    encode_frame,
};
use mmmux_proto::pty_attach::PTY_MAX_RESIZE_DIM;
#[cfg(unix)]
use mmmux_proto::pty_attach::{CreditWindow, PTY_INPUT_MAX_FRAME_BYTES, PtyStreamDirection};
#[cfg(any(unix, test))]
use mmmux_proto::pty_attach::{
    PTY_INPUT_WINDOW_BYTES, PTY_OUTPUT_DEFAULT_WINDOW_BYTES, PtyAttachFrameV2, PtyAttachMode,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

#[cfg(unix)]
use crate::cloud_client::CloudCredentials;

#[cfg(all(test, unix))]
mod executor_tests;
#[cfg(unix)]
mod patch;

/// Result of `argv[0]` dispatch across `mm`, `mmmux`, `mmmuxd`.
#[derive(Debug, PartialEq, Eq)]
pub enum BinaryDispatch {
    Public(Vec<String>),
}

/// Resolved invocation plan for `mm` / `mmmux` / `mmmuxd`.
#[derive(Debug, PartialEq, Eq)]
pub struct ResolvedDispatch {
    pub dispatch: BinaryDispatch,
}

fn is_public_lifecycle_command(arg: &str) -> bool {
    matches!(
        arg,
        "service"
            | "host"
            | "link"
            | "attach"
            | "mcp"
            | "mcp-stdio"
            | "extension-host"
            | "update"
            | "permissions"
            | "instance"
            | "doctor"
            | "status"
            | "config"
            | "scan"
            | "help"
            | "version"
            | "lang"
            | "candidate"
            | "serve"
            | "computers"
            | "pause"
            | "resume"
            | "guard"
            | "connector"
            | "webchat"
            | "browser-page"
            | "worker"
            | "continuity"
            | "memory"
            | "agent"
            | "device"
            | "extension"
            | "native-host"
            | "dev"
            | "network"
            | "semantic"
            | "automation"
            | "qualification"
            | "rollback"
            | "uninstall"
            | "reinstall"
            | "artifact"
            | "profile"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    ) || arg.starts_with("__")
}

fn first_positional_command(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            return None;
        }
        if matches!(
            arg,
            "--on"
                | "-m"
                | "--machine"
                | "--cwd"
                | "--dir"
                | "--env"
                | "--session"
                | "--tab"
                | "--pane"
                | "--worktree"
                | "-C"
                | "-w"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            if matches!(arg, "--help" | "-h" | "--version" | "-V") {
                return Some(arg);
            }
            i += 1;
            continue;
        }
        return Some(arg);
    }
    args.first().map(String::as_str)
}

/// Resolve `argv[0]` and CLI arguments according to the `P1-W3` dispatch table.
pub fn resolve_binary_dispatch(argv0: Option<&OsStr>, args: &[String]) -> ResolvedDispatch {
    let stem = argv0
        .and_then(|raw| Path::new(raw).file_stem())
        .and_then(OsStr::to_str)
        .unwrap_or("");

    if stem.eq_ignore_ascii_case(BRAND_DAEMON) {
        let forwarded = if args.is_empty() {
            vec!["host".to_owned(), "run".to_owned()]
        } else {
            args.to_vec()
        };
        return ResolvedDispatch {
            dispatch: BinaryDispatch::Public(forwarded),
        };
    }

    let _ = (
        BRAND_CLI_PRIMARY,
        BRAND_CLI_ALIAS,
        first_positional_command(args),
        is_public_lifecycle_command("status"),
    );
    ResolvedDispatch {
        dispatch: BinaryDispatch::Public(args.to_vec()),
    }
}

/// Active tun-less user-space UDP peer session tracked by [`HostP2pMeshController`].
#[derive(Clone)]
#[allow(dead_code)]
pub struct P2pPeerEndpointState {
    pub device_id: String,
    pub peer_addr: SocketAddr,
    pub preferred_route: DirectRoute,
    pub state: P2pMeshState,
    pub rtt_ms: Option<f64>,
    pub derp_region: Option<String>,
    pub node: Arc<UserSpaceUdpMeshNode>,
    pub peer_gen: u64,
}

/// Symmetric deterministic UDP P2P session identifier shared by two peers.
pub fn p2p_session_id(tenant_id: &str, device_a: &str, device_b: &str) -> String {
    let (lo, hi) = if device_a <= device_b {
        (device_a, device_b)
    } else {
        (device_b, device_a)
    };
    format!("mmx_p2p_{tenant_id}_{lo}_{hi}")
}

struct ResponderEntry {
    peer_gen: u64,
    stop_tx: watch::Sender<bool>,
    join_handle: tokio::task::JoinHandle<()>,
}

/// Host-owned tun-less user-space UDP P2P mesh controller (`zero utun/WinTun`,
/// `Pair-Ed25519` challenge-response pinning, `<50ms` promotion, `1.5s` zero-drop WSS failover).
#[derive(Default)]
pub struct HostP2pMeshController {
    peers: RwLock<BTreeMap<String, P2pPeerEndpointState>>,
    responder_shutdowns: Mutex<BTreeMap<String, ResponderEntry>>,
    data_handler: RwLock<Option<UdpDataHandler>>,
    shared_dedupe: RwLock<Option<Arc<SharedMutationDedupeRegistry>>>,
    next_peer_gen: AtomicU64,
}

impl HostP2pMeshController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_shared_dedupe(&self, dedupe: Option<Arc<SharedMutationDedupeRegistry>>) {
        if let Ok(mut g) = self.shared_dedupe.write() {
            *g = dedupe.clone();
        }
        if let Ok(peers) = self.peers.read() {
            for p in peers.values() {
                p.node.set_shared_dedupe(dedupe.clone());
            }
        }
    }

    /// Register or clear the handler invoked on inbound authenticated UDP data frames.
    #[allow(dead_code)]
    pub fn set_data_handler(&self, handler: Option<UdpDataHandler>) {
        if let Ok(mut g) = self.data_handler.write() {
            *g = handler.clone();
        }
        if let Ok(peers) = self.peers.read() {
            for p in peers.values() {
                p.node.set_data_handler(handler.clone());
            }
        }
    }

    /// Bind an unprivileged UDP P2P responder listener for `peer_device_id`
    /// using the symmetric [`p2p_session_id`] and attach `self.data_handler`.
    #[allow(dead_code)]
    pub async fn start_peer_listener(
        &self,
        peer_device_id: &str,
        tenant_id: &str,
        local_identity: PairEd25519Identity,
        pinned_peers: PeerKeyring,
        bind_addr: SocketAddr,
    ) -> Result<SocketAddr, String> {
        let key = format!("listener:{peer_device_id}");
        self.stop_peer_responder_and_wait(&key).await;
        let session_id = p2p_session_id(tenant_id, &local_identity.device_id, peer_device_id);
        let node = Arc::new(
            UserSpaceUdpMeshNode::bind_unprivileged(
                bind_addr,
                session_id,
                local_identity,
                pinned_peers,
            )
            .await
            .map_err(|e| format!("bind peer udp listener: {e}"))?,
        );
        let handler = self.data_handler.read().ok().and_then(|g| g.clone());
        node.set_data_handler(handler);
        let dedupe = self.shared_dedupe.read().ok().and_then(|g| g.clone());
        node.set_shared_dedupe(dedupe);
        let addr = node
            .local_addr()
            .map_err(|e| format!("listener local_addr: {e}"))?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let join_handle = Arc::clone(&node).serve_until_shutdown(stop_rx);
        if let Ok(mut stops) = self.responder_shutdowns.lock() {
            stops.insert(
                key,
                ResponderEntry {
                    peer_gen: 0,
                    stop_tx,
                    join_handle,
                },
            );
        }
        Ok(addr)
    }

    /// Dispatch a signed `Pair-Ed25519` RPC over promoted UDP P2P to `req.target_device_or_alias`.
    pub async fn dispatch_data_rpc(
        &self,
        req: &CrossDeviceDispatchRequest,
        ack_timeout: Duration,
    ) -> CrossDeviceOutcome {
        let Some(peer) = self.peer_state(&req.target_device_or_alias) else {
            return CrossDeviceOutcome::NotDelivered {
                route: DirectRoute::UserSpaceEasyTier,
                reason: format!(
                    "no promoted direct udp p2p peer '{}'",
                    req.target_device_or_alias
                ),
            };
        };
        if peer.state != P2pMeshState::DirectP2PPromoted {
            return CrossDeviceOutcome::NotDelivered {
                route: peer.preferred_route,
                reason: format!(
                    "peer '{}' not in DirectP2PPromoted state",
                    req.target_device_or_alias
                ),
            };
        }
        peer.node
            .dispatch_data_rpc(&peer.device_id, peer.peer_addr, req, ack_timeout)
            .await
    }

    pub fn promoted_route_for(&self, device_id: &str) -> Option<DirectRoute> {
        let guard = self.peers.read().ok()?;
        let entry = guard.get(device_id)?;
        if entry.state == P2pMeshState::DirectP2PPromoted {
            Some(entry.preferred_route)
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn peer_state(&self, device_id: &str) -> Option<P2pPeerEndpointState> {
        self.peers.read().ok()?.get(device_id).cloned()
    }

    #[allow(dead_code)]
    fn stop_peer_responder(&self, key: &str) {
        if let Ok(mut stops) = self.responder_shutdowns.lock()
            && let Some(entry) = stops.remove(key)
        {
            let _ = entry.stop_tx.send(true);
            entry.join_handle.abort();
        }
    }

    async fn stop_peer_responder_and_wait(&self, key: &str) {
        let removed = self
            .responder_shutdowns
            .lock()
            .ok()
            .and_then(|mut stops| stops.remove(key));
        if let Some(entry) = removed {
            let _ = entry.stop_tx.send(true);
            let mut jh = entry.join_handle;
            if tokio::time::timeout(Duration::from_millis(500), &mut jh)
                .await
                .is_err()
            {
                jh.abort();
                let _ = jh.await;
            }
        }
    }

    fn sync_peer_computers(&self, ipc_state: &DaemonIpcState) {
        let Ok(peer_guard) = self.peers.read() else {
            return;
        };
        Self::sync_peer_computers_locked(&peer_guard, ipc_state);
    }

    fn sync_peer_computers_locked(
        peer_guard: &BTreeMap<String, P2pPeerEndpointState>,
        ipc_state: &DaemonIpcState,
    ) {
        let mut merged = ipc_state
            .computers
            .read()
            .map(|g| {
                g.iter()
                    .filter(|c| c.os != "peer" || peer_guard.contains_key(&c.device_id))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for p in peer_guard.values() {
            let route = if p.state == P2pMeshState::DirectP2PPromoted {
                p.preferred_route
            } else {
                DirectRoute::ManagedCloudRelay
            };
            let rtt_ms = if p.state == P2pMeshState::DirectP2PPromoted {
                p.rtt_ms.map(|r| r.round() as u32)
            } else {
                None
            };
            if let Some(existing) = merged.iter_mut().find(|c| c.device_id == p.device_id) {
                existing.online = true;
                existing.route = route;
                existing.rtt_ms = rtt_ms;
            } else {
                merged.push(ComputerStatus {
                    device_id: p.device_id.clone(),
                    name: p.device_id.clone(),
                    os: "peer".to_owned(),
                    online: true,
                    route,
                    rtt_ms,
                    authorized_folders: Vec::new(),
                });
            }
        }
        ipc_state.set_computers(merged);
    }

    /// Tear down all active UDP P2P responders synchronously (prefer [`Self::shutdown_all_async`]
    /// in async contexts to await responder exit).
    #[allow(dead_code)]
    pub fn shutdown_all(&self, ipc_state: &DaemonIpcState) {
        if let Ok(mut stops) = self.responder_shutdowns.lock() {
            for (_, entry) in std::mem::take(&mut *stops) {
                let _ = entry.stop_tx.send(true);
                entry.join_handle.abort();
            }
        }
        if let Ok(mut guard) = self.peers.write() {
            guard.clear();
        }
        ipc_state.set_active_region(None);
        ipc_state.set_p2p_status(P2pMeshState::RelayWssActive, None);
        self.sync_peer_computers(ipc_state);
    }

    /// Tear down all active UDP P2P responders, await clean exit, release all peer
    /// `Arc<UserSpaceUdpMeshNode>` handles, and clear derived region/computer state.
    pub async fn shutdown_all_async(&self, ipc_state: &DaemonIpcState) {
        let entries = self
            .responder_shutdowns
            .lock()
            .ok()
            .map(|mut stops| std::mem::take(&mut *stops))
            .unwrap_or_default();
        for (_, entry) in entries {
            let _ = entry.stop_tx.send(true);
            let mut jh = entry.join_handle;
            if tokio::time::timeout(Duration::from_millis(500), &mut jh)
                .await
                .is_err()
            {
                jh.abort();
                let _ = jh.await;
            }
        }
        if let Ok(mut guard) = self.peers.write() {
            guard.clear();
        }
        ipc_state.set_active_region(None);
        ipc_state.set_p2p_status(P2pMeshState::RelayWssActive, None);
        self.sync_peer_computers(ipc_state);
    }

    /// Process an inbound `/v2/ws` [`P2pSignalV2`] frame:
    /// - Enforces `Capability::P2pMesh` and matching `tenant_id`.
    /// - Preserves explicit `local_bind` (`127.0.0.1` / `::1` is NEVER widened to `0.0.0.0` / `[::]`).
    /// - Binds an unprivileged user-space UDP socket (no `utun`/`WinTun`).
    /// - Runs 2 authenticated `Pair-Ed25519` probes; promotes to `DirectP2PPromoted`
    ///   on `< 50ms` RTT and projects live P2P/region/computer status to `DaemonIpcState`.
    #[allow(clippy::too_many_arguments)]
    pub async fn process_p2p_signal(
        &self,
        sig: &P2pSignalV2,
        ticket: &EntitlementTicket,
        local_identity: PairEd25519Identity,
        pinned_peers: PeerKeyring,
        local_bind: Option<SocketAddr>,
        probe_timeout: Duration,
        ipc_state: &DaemonIpcState,
    ) -> Result<P2pPeerEndpointState, String> {
        if !ticket.has_capability(Capability::P2pMesh) {
            return Err("p2p_signal_v2 rejected: entitlement lacks p2p_mesh capability".to_owned());
        }
        if sig.tenant_id != ticket.tenant_id {
            return Err("p2p_signal_v2 rejected: tenant_id mismatch".to_owned());
        }
        let Some(peer_addr) = sig
            .candidate_endpoints
            .iter()
            .find_map(|raw| raw.parse::<SocketAddr>().ok())
        else {
            return Err("p2p_signal_v2 has no parseable SocketAddr candidate_endpoints".to_owned());
        };

        self.stop_peer_responder_and_wait(&sig.from_device_id).await;
        if let Ok(mut guard) = self.peers.write() {
            guard.remove(&sig.from_device_id);
        }

        let effective_bind = match local_bind {
            Some(explicit) => {
                if explicit.ip().is_loopback() && !peer_addr.ip().is_loopback() {
                    return Err(format!(
                        "explicit loopback p2p_bind {explicit} cannot reach non-loopback peer {peer_addr}"
                    ));
                }
                if explicit.is_ipv4() != peer_addr.is_ipv4() {
                    return Err(format!(
                        "explicit p2p_bind {explicit} address family mismatches peer {peer_addr}"
                    ));
                }
                explicit
            }
            None => {
                if peer_addr.ip().is_loopback() {
                    match peer_addr {
                        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
                    }
                } else {
                    match peer_addr {
                        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
                    }
                }
            }
        };

        let preferred_route = preferred_route_for_addr(peer_addr);
        let session_id = p2p_session_id(&sig.tenant_id, &sig.to_device_id, &sig.from_device_id);

        let node = Arc::new(
            UserSpaceUdpMeshNode::bind_unprivileged(
                effective_bind,
                session_id,
                local_identity,
                pinned_peers,
            )
            .await
            .map_err(|e| format!("bind unprivileged udp mesh: {e}"))?,
        );
        let handler = self.data_handler.read().ok().and_then(|g| g.clone());
        node.set_data_handler(handler);
        let dedupe = self.shared_dedupe.read().ok().and_then(|g| g.clone());
        node.set_shared_dedupe(dedupe);

        ipc_state.set_p2p_status(P2pMeshState::ParallelDirectProbe, None);
        ipc_state.set_active_region(sig.derp_region.clone());

        let mut last_rtt = None;
        for _ in 0..mmmux_core::p2p_mesh::PROMOTE_CONSECUTIVE_PROBES {
            match node
                .probe_peer_once(&sig.from_device_id, peer_addr, probe_timeout, None)
                .await
            {
                Ok(rtt) => last_rtt = Some(rtt.as_secs_f64() * 1000.0),
                Err(_) => break,
            }
        }

        let state = node.state();
        let rtt_ms = if state == P2pMeshState::DirectP2PPromoted {
            node.last_rtt_ms().or(last_rtt)
        } else {
            None
        };

        let peer_gen = self.next_peer_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let promoted_state = if state == P2pMeshState::DirectP2PPromoted {
            P2pMeshState::DirectP2PPromoted
        } else {
            P2pMeshState::RelayWssActive
        };
        let peer_entry = P2pPeerEndpointState {
            device_id: sig.from_device_id.clone(),
            peer_addr,
            preferred_route,
            state: promoted_state,
            rtt_ms,
            derp_region: sig.derp_region.clone(),
            node: Arc::clone(&node),
            peer_gen,
        };
        // Commit peer + responder shutdown handle + IPC projection atomically under
        // strict lock order (`peers` -> `responder_shutdowns`).
        if let Ok(mut guard) = self.peers.write() {
            if state == P2pMeshState::DirectP2PPromoted {
                let (stop_tx, stop_rx) = watch::channel(false);
                let join_handle = Arc::clone(&node).serve_until_shutdown(stop_rx);
                if let Ok(mut stops) = self.responder_shutdowns.lock() {
                    stops.insert(
                        sig.from_device_id.clone(),
                        ResponderEntry {
                            peer_gen,
                            stop_tx,
                            join_handle,
                        },
                    );
                }
                ipc_state.set_p2p_status(state, rtt_ms);
            } else {
                ipc_state.set_p2p_status(P2pMeshState::RelayWssActive, None);
            }
            guard.insert(sig.from_device_id.clone(), peer_entry.clone());
            Self::sync_peer_computers_locked(&guard, ipc_state);
        }
        Ok(peer_entry)
    }

    /// Track an in-flight P2P frame for `1.5s` zero-drop WSS failover reconciliation.
    #[allow(dead_code)]
    pub fn track_inflight(&self, peer_device_id: &str, frame: TrackedInFlightFrame) {
        if let Ok(guard) = self.peers.read()
            && let Some(peer) = guard.get(peer_device_id)
        {
            peer.node.track_inflight(frame);
        }
    }

    /// Run one `500ms` UDP heartbeat against `peer_device_id`. After 3 consecutive
    /// misses (`1.5s`), demote cleanly to `RelayWssActive`, update `DaemonIpcState`,
    /// and reconcile in-flight frames via `wss_port` (`PostSendUnknownFailClosed`
    /// preserved for sent mutating frames; read-only/unsent frames re-dispatched).
    pub async fn heartbeat_peer_once(
        &self,
        peer_device_id: &str,
        ipc_state: &DaemonIpcState,
        wss_port: &(dyn ResidentDirectPoolPort + Send + Sync),
    ) -> Result<Option<Vec<CrossDeviceOutcome>>, String> {
        let peer = self
            .peer_state(peer_device_id)
            .ok_or_else(|| format!("unknown p2p peer '{peer_device_id}'"))?;
        let expected_gen = peer.peer_gen;
        let expected_node = Arc::clone(&peer.node);
        let reconciliation = expected_node
            .run_heartbeat_once(peer_device_id, peer.peer_addr)
            .await
            .map_err(|e| format!("p2p heartbeat: {e}"))?;

        let next_state = expected_node.state();
        let next_rtt = expected_node.last_rtt_ms();
        let mut stale = false;
        let mut stop_entry: Option<ResponderEntry> = None;
        if let Ok(mut guard) = self.peers.write() {
            match guard.get_mut(peer_device_id) {
                Some(entry)
                    if entry.peer_gen == expected_gen
                        && Arc::ptr_eq(&entry.node, &expected_node) =>
                {
                    entry.state = next_state;
                    entry.rtt_ms = next_rtt;
                    ipc_state.set_p2p_status(next_state, next_rtt);
                    if next_state != P2pMeshState::DirectP2PPromoted
                        && let Ok(mut stops) = self.responder_shutdowns.lock()
                        && stops
                            .get(peer_device_id)
                            .is_some_and(|r| r.peer_gen == expected_gen)
                    {
                        stop_entry = stops.remove(peer_device_id);
                    }
                    Self::sync_peer_computers_locked(&guard, ipc_state);
                }
                _ => {
                    stale = true;
                }
            }
        } else {
            stale = true;
        }
        if let Some(entry) = stop_entry {
            let _ = entry.stop_tx.send(true);
            entry.join_handle.abort();
        }
        if stale {
            return Ok(None);
        }

        Ok(reconciliation.map(|rec| reconcile_with_wss_fallback(rec, wss_port)))
    }

    /// Run `500ms` UDP heartbeats across all currently promoted peers.
    pub async fn heartbeat_all_promoted(
        &self,
        ipc_state: &DaemonIpcState,
        wss_port: &(dyn ResidentDirectPoolPort + Send + Sync),
    ) {
        let promoted_ids: Vec<String> = self
            .peers
            .read()
            .map(|g| {
                g.values()
                    .filter(|p| p.state == P2pMeshState::DirectP2PPromoted)
                    .map(|p| p.device_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for peer_id in promoted_ids {
            let _ = self
                .heartbeat_peer_once(&peer_id, ipc_state, wss_port)
                .await;
        }
    }
}

impl Drop for HostP2pMeshController {
    fn drop(&mut self) {
        if let Ok(stops) = self.responder_shutdowns.lock() {
            for entry in stops.values() {
                let _ = entry.stop_tx.send(true);
                entry.join_handle.abort();
            }
        }
    }
}

/// Production adapter bridging `mmmux_core`'s [`ResidentDirectPoolPort`] onto
/// `v1.7.1`'s live [`crate::pool_slot::CrossDevicePoolSlot`] plus promoted tun-less
/// UDP P2P routes from [`HostP2pMeshController`].
///
/// Resolves the slot per call (never capturing a stale `None` before lazy Link
/// initialization) and preserves `v1.7.1` pre-send fallback vs post-send
/// `unknown` fail-closed semantics.
pub struct HostCrossDevicePoolAdapter {
    slot: crate::pool_slot::CrossDevicePoolSlot,
    p2p: Arc<HostP2pMeshController>,
    mutation_dedupe: Arc<SharedMutationDedupeRegistry>,
    wss_fallback: RwLock<Option<Arc<dyn ResidentDirectPoolPort + Send + Sync>>>,
    p2p_rpc_timeout: Duration,
}

impl HostCrossDevicePoolAdapter {
    #[allow(dead_code)]
    pub fn new(
        slot: crate::pool_slot::CrossDevicePoolSlot,
        p2p: Arc<HostP2pMeshController>,
    ) -> Self {
        Self::with_shared_dedupe(slot, p2p, Arc::new(SharedMutationDedupeRegistry::default()))
    }

    pub fn with_shared_dedupe(
        slot: crate::pool_slot::CrossDevicePoolSlot,
        p2p: Arc<HostP2pMeshController>,
        mutation_dedupe: Arc<SharedMutationDedupeRegistry>,
    ) -> Self {
        Self {
            slot,
            p2p,
            mutation_dedupe,
            wss_fallback: RwLock::new(None),
            p2p_rpc_timeout: Duration::from_millis(500),
        }
    }

    #[allow(dead_code)]
    pub fn set_wss_fallback(
        &self,
        fallback: Option<Arc<dyn ResidentDirectPoolPort + Send + Sync>>,
    ) {
        if let Ok(mut g) = self.wss_fallback.write() {
            *g = fallback;
        }
    }

    fn dispatch_pool_or_fallback(
        &self,
        route: DirectRoute,
        req: &CrossDeviceDispatchRequest,
    ) -> CrossDeviceOutcome {
        let pool = {
            let Ok(guard) = self.slot.read() else {
                return CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: "cross_device_pool_slot lock poisoned".to_owned(),
                };
            };
            guard.as_ref().map(Arc::clone)
        };
        if let Some(pool) = pool
            && route != DirectRoute::ManagedCloudRelay
        {
            let request_id = Value::String(req.client_request_id.clone());
            let mut rpc = json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": req.method,
                "params": req.payload,
            });
            if req.is_mutating
                && let Some(args) = rpc
                    .pointer_mut("/params/arguments")
                    .and_then(Value::as_object_mut)
                && !args.contains_key("client_request_id")
            {
                args.insert(
                    "client_request_id".to_owned(),
                    Value::String(req.client_request_id.clone()),
                );
            }

            return match pool.dispatch_rpc(&req.target_device_or_alias, &rpc, &request_id) {
                Ok(outcome) => {
                    let mapped_route = match outcome.route.transport {
                        crate::pool_slot::RemoteTransportRoute::TailnetDirect => {
                            DirectRoute::TailnetDirect
                        }
                        crate::pool_slot::RemoteTransportRoute::Edge => {
                            DirectRoute::DiyCloudflareEdge
                        }
                    };
                    CrossDeviceOutcome::Delivered {
                        route: mapped_route,
                        result: outcome.response,
                    }
                }
                Err(err) if err.delivery_state == "unknown" => {
                    CrossDeviceOutcome::PostSendUnknownFailClosed {
                        route,
                        reason: format!("{}: {}", err.code, err.message),
                    }
                }
                Err(err) => CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: format!("{}: {}", err.code, err.message),
                },
            };
        }

        if let Ok(fb_guard) = self.wss_fallback.read()
            && let Some(fb) = fb_guard.as_ref()
        {
            return fb.dispatch_on_route(route, req);
        }

        CrossDeviceOutcome::NotDelivered {
            route,
            reason: "cross_device_pool_unavailable".to_owned(),
        }
    }

    /// Async dispatch prioritizing promoted tun-less UDP P2P before falling back
    /// on pre-send `NotDelivered` to `CrossDevicePool` / WSS, while strictly
    /// preserving `PostSendUnknownFailClosed` with zero write replay.
    #[allow(dead_code)]
    pub async fn dispatch_async(&self, req: &CrossDeviceDispatchRequest) -> CrossDeviceOutcome {
        self.dispatch_async_with_context(
            req,
            &IngressAuthority::LocalLoopbackOrIpc,
            "local",
            "host_adapter",
        )
        .await
    }

    /// Context-aware async cross-device dispatch enforcing the RC1 cross-hop
    /// taint invariant (`hosted_secondary_hop_forbidden`) and canonical 5-tuple dedupe.
    #[allow(dead_code)]
    pub async fn dispatch_async_with_context(
        &self,
        req: &CrossDeviceDispatchRequest,
        authority: &IngressAuthority,
        tenant_id: &str,
        caller_principal: &str,
    ) -> CrossDeviceOutcome {
        if !authority.allows_secondary_cross_device_hop() {
            return CrossDeviceOutcome::NotDelivered {
                route: DirectRoute::ManagedCloudRelay,
                reason: "hosted_secondary_hop_forbidden: secondary cross-device forwarding from HostedCloudRelay is forbidden".to_owned(),
            };
        }
        let safety = match canonicalize_dispatch_safety(req) {
            Ok(s) => s,
            Err(reason) => {
                return CrossDeviceOutcome::NotDelivered {
                    route: DirectRoute::ManagedCloudRelay,
                    reason,
                };
            }
        };
        let mut canonical_req = req.clone();
        canonical_req.is_mutating = safety.is_mutating;
        canonical_req.required_dedupe_kind = safety.required_dedupe_kind.to_owned();
        if let Some(canon_cid) = safety.business_id.clone() {
            canonical_req.client_request_id = canon_cid;
        }

        let digest = dispatch_request_digest_b64(&canonical_req.method, &canonical_req.payload);
        let now = unix_now();
        let mut inflight_guard = if canonical_req.is_mutating {
            let dedupe_key = match SharedDedupeKey::try_new(
                tenant_id,
                caller_principal,
                &canonical_req.target_device_or_alias,
                &safety.canonical_tool_name,
                &canonical_req.client_request_id,
            ) {
                Ok(k) => k,
                Err(reason) => {
                    return CrossDeviceOutcome::NotDelivered {
                        route: DirectRoute::ManagedCloudRelay,
                        reason,
                    };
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
                SharedDedupeLookup::ReplayCached(result) => {
                    return CrossDeviceOutcome::Delivered {
                        route: DirectRoute::ManagedCloudRelay,
                        result,
                    };
                }
                SharedDedupeLookup::InFlightDuplicate => {
                    return CrossDeviceOutcome::InFlightDuplicate {
                        route: DirectRoute::ManagedCloudRelay,
                        reason: format!(
                            "mutating request '{}' already in-flight",
                            canonical_req.client_request_id
                        ),
                    };
                }
                SharedDedupeLookup::UnknownPostSend(reason) => {
                    return CrossDeviceOutcome::PostSendUnknownFailClosed {
                        route: DirectRoute::ManagedCloudRelay,
                        reason,
                    };
                }
                SharedDedupeLookup::Conflict(reason) => {
                    return CrossDeviceOutcome::NotDelivered {
                        route: DirectRoute::ManagedCloudRelay,
                        reason,
                    };
                }
                SharedDedupeLookup::CapacityExhausted => {
                    return CrossDeviceOutcome::DedupeCapacityExhausted {
                        route: DirectRoute::ManagedCloudRelay,
                        reason: "shared mutation dedupe registry full of unexpired entries"
                            .to_owned(),
                    };
                }
            }
        } else {
            None
        };

        let routes = self.candidate_routes(&canonical_req.target_device_or_alias);
        if routes.is_empty() {
            if let Some(guard) = inflight_guard {
                guard.abort_pre_send();
            }
            return CrossDeviceOutcome::NotDelivered {
                route: DirectRoute::ManagedCloudRelay,
                reason: format!(
                    "no routes available for '{}'",
                    canonical_req.target_device_or_alias
                ),
            };
        }

        if let Some(g) = inflight_guard.as_mut() {
            g.mark_side_effect_started();
        }
        let mut final_outcome = CrossDeviceOutcome::NotDelivered {
            route: DirectRoute::ManagedCloudRelay,
            reason: "all routes failed before send".to_owned(),
        };
        for route in routes {
            let outcome = if self
                .p2p
                .promoted_route_for(&canonical_req.target_device_or_alias)
                == Some(route)
            {
                let udp_out = self
                    .p2p
                    .dispatch_data_rpc(&canonical_req, self.p2p_rpc_timeout)
                    .await;
                match udp_out {
                    ok @ CrossDeviceOutcome::Delivered { .. } => {
                        final_outcome = ok;
                        break;
                    }
                    fail @ (CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
                    | CrossDeviceOutcome::InFlightDuplicate { .. }
                    | CrossDeviceOutcome::DedupeCapacityExhausted { .. }) => {
                        final_outcome = fail;
                        break;
                    }
                    nd @ CrossDeviceOutcome::NotDelivered { .. } => {
                        if route == DirectRoute::TailnetDirect {
                            self.dispatch_pool_or_fallback(route, &canonical_req)
                        } else {
                            nd
                        }
                    }
                }
            } else {
                self.dispatch_pool_or_fallback(route, &canonical_req)
            };

            match outcome {
                ok @ CrossDeviceOutcome::Delivered { .. } => {
                    final_outcome = ok;
                    break;
                }
                fail @ (CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
                | CrossDeviceOutcome::InFlightDuplicate { .. }
                | CrossDeviceOutcome::DedupeCapacityExhausted { .. }) => {
                    final_outcome = fail;
                    break;
                }
                nd @ CrossDeviceOutcome::NotDelivered { .. } => {
                    final_outcome = nd;
                }
            }
        }

        if let Some(guard) = inflight_guard {
            let done_now = unix_now();
            match &final_outcome {
                CrossDeviceOutcome::Delivered { result, .. } => {
                    guard.complete(result.clone(), done_now);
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

        final_outcome
    }
}

impl ResidentDirectPoolPort for HostCrossDevicePoolAdapter {
    fn candidate_routes(&self, target_device_or_alias: &str) -> Vec<DirectRoute> {
        let mut routes = Vec::new();
        if let Some(promoted) = self.p2p.promoted_route_for(target_device_or_alias) {
            routes.push(promoted);
        }
        let has_pool = self.slot.read().ok().is_some_and(|guard| guard.is_some());
        if has_pool {
            for r in [DirectRoute::TailnetDirect, DirectRoute::DiyCloudflareEdge] {
                if !routes.contains(&r) {
                    routes.push(r);
                }
            }
        }
        if let Ok(fb_guard) = self.wss_fallback.read()
            && let Some(fb) = fb_guard.as_ref()
        {
            for r in fb.candidate_routes(target_device_or_alias) {
                if !routes.contains(&r) {
                    routes.push(r);
                }
            }
        }
        routes
    }

    fn dispatch_on_route(
        &self,
        route: DirectRoute,
        req: &CrossDeviceDispatchRequest,
    ) -> CrossDeviceOutcome {
        let safety = match canonicalize_dispatch_safety(req) {
            Ok(s) => s,
            Err(reason) => return CrossDeviceOutcome::NotDelivered { route, reason },
        };
        let mut canonical_req = req.clone();
        canonical_req.is_mutating = safety.is_mutating;
        canonical_req.required_dedupe_kind = safety.required_dedupe_kind.to_owned();

        if self
            .p2p
            .promoted_route_for(&canonical_req.target_device_or_alias)
            == Some(route)
        {
            let udp_out = match tokio::runtime::Handle::try_current() {
                Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                    tokio::task::block_in_place(|| {
                        h.block_on(
                            self.p2p
                                .dispatch_data_rpc(&canonical_req, self.p2p_rpc_timeout),
                        )
                    })
                }
                Ok(_) => CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: "udp p2p sync dispatch requires multi_thread tokio runtime; use dispatch_async".to_owned(),
                },
                Err(_) => match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(
                        self.p2p
                            .dispatch_data_rpc(&canonical_req, self.p2p_rpc_timeout),
                    ),
                    Err(e) => CrossDeviceOutcome::NotDelivered {
                        route,
                        reason: format!("build tokio runtime for udp p2p dispatch: {e}"),
                    },
                },
            };
            match udp_out {
                ok @ CrossDeviceOutcome::Delivered { .. } => return ok,
                fail @ (CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
                | CrossDeviceOutcome::InFlightDuplicate { .. }
                | CrossDeviceOutcome::DedupeCapacityExhausted { .. }) => return fail,
                nd @ CrossDeviceOutcome::NotDelivered { .. } => {
                    if route != DirectRoute::TailnetDirect {
                        return nd;
                    }
                }
            }
        }

        self.dispatch_pool_or_fallback(route, &canonical_req)
    }
}

/// Tracked background `run_command` entry scoped by `(tenant_id, session_epoch, caller_principal)`.
pub const MAX_COMPLETED_BG_COMMANDS: usize = 32;
pub const COMPLETED_BG_COMMAND_TTL_SEC: u64 = 15 * 60;
pub const MAX_BG_JOB_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct CompletedBackgroundCommand {
    pub tenant_id: String,
    pub session_epoch: u64,
    pub caller_principal: String,
    pub workspace_root: Option<PathBuf>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub completed_at_unix: u64,
    pub access_seq: u64,
    pub output_bytes: String,
    pub raw_result: Value,
}

fn cap_utf8_bytes_head(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn inject_run_id_into_tool_result(mut res: Value, run_id: &str) -> Value {
    if let Some(sc) = res
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    {
        sc.entry("run_id".to_owned())
            .or_insert_with(|| json!(run_id));
    } else if let Some(sc) = res
        .pointer_mut("/result/structuredContent")
        .and_then(Value::as_object_mut)
    {
        sc.entry("run_id".to_owned())
            .or_insert_with(|| json!(run_id));
    }
    res
}

fn extract_exec_job_outcome(
    res: &Value,
) -> (
    mmmux_proto::orchestration::TaskExecutionStatus,
    String,
    Option<i32>,
    String,
) {
    use mmmux_proto::orchestration::TaskExecutionStatus;

    let root = res.get("result").unwrap_or(res);
    let is_error = root.get("isError").and_then(Value::as_bool) == Some(true);
    let sc = root.get("structuredContent");
    let status_label = sc
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .unwrap_or(if is_error { "error" } else { "completed" })
        .to_owned();
    let exit_code = sc
        .and_then(|s| s.get("exit_code"))
        .and_then(Value::as_i64)
        .map(|n| n as i32);
    let raw_output = sc
        .and_then(|s| s.get("output"))
        .and_then(Value::as_str)
        .or_else(|| {
            root.get("content")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let capped_output = cap_utf8_bytes_head(raw_output, MAX_BG_JOB_OUTPUT_BYTES);
    let exec_status = if !is_error && status_label == "completed" && exit_code == Some(0) {
        TaskExecutionStatus::Done
    } else {
        TaskExecutionStatus::Failed
    };
    (exec_status, status_label, exit_code, capped_output)
}

fn build_exec_terminal_summary(
    exit_code: Option<i32>,
    duration_ms: u64,
    status_label: &str,
    output: &str,
) -> String {
    let head = match exit_code {
        Some(code) => format!("exit={code} ({duration_ms}ms)"),
        None => format!("{status_label} ({duration_ms}ms)"),
    };
    let tail = mmmux_core::secret_redactor::extract_meaningful_tail_snippet(output);
    let combined = match tail {
        Some(snippet) => format!("{head} | {snippet}"),
        None => head,
    };
    mmmux_core::secret_redactor::redact_and_truncate_summary(&combined).0
}

fn snap_char_boundary_floor(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn snap_char_boundary_ceil(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn format_bg_exec_read_result(
    run_id: &str,
    completed: &CompletedBackgroundCommand,
    args: &Value,
) -> Value {
    let has_offset = args.get("offset").and_then(Value::as_u64).is_some();
    let has_max_bytes = args.get("max_bytes").and_then(Value::as_u64).is_some();
    let total_bytes = completed.output_bytes.len();
    if !has_offset && !has_max_bytes {
        let mut bare = normalize_to_bare_tool_result(completed.raw_result.clone());
        if let Some(sc) = bare
            .get_mut("structuredContent")
            .and_then(Value::as_object_mut)
        {
            sc.entry("run_id".to_owned())
                .or_insert_with(|| json!(run_id));
            sc.insert("duration_ms".to_owned(), json!(completed.duration_ms));
            sc.insert("total_bytes".to_owned(), json!(total_bytes));
        }
        return bare;
    }
    let req_offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(MAX_BG_JOB_OUTPUT_BYTES as u64)
        .clamp(1, MAX_BG_JOB_OUTPUT_BYTES as u64) as usize;
    let start = snap_char_boundary_floor(&completed.output_bytes, req_offset);
    let raw_end = start.saturating_add(max_bytes).min(total_bytes);
    let mut end = snap_char_boundary_floor(&completed.output_bytes, raw_end);
    if end == start && start < total_bytes {
        end = snap_char_boundary_ceil(&completed.output_bytes, start + 1);
    }
    let slice = &completed.output_bytes[start..end];
    let has_more = end < total_bytes;
    json!({
        "content": [{ "type": "text", "text": slice }],
        "structuredContent": {
            "status": completed.status,
            "run_id": run_id,
            "exit_code": completed.exit_code,
            "duration_ms": completed.duration_ms,
            "output": slice,
            "offset": start,
            "returned_bytes": slice.len(),
            "next_offset": end,
            "total_bytes": total_bytes,
            "has_more": has_more,
        }
    })
}

pub struct BackgroundCommandEntry {
    pub tenant_id: String,
    pub session_epoch: u64,
    pub caller_principal: String,
    pub workspace_root: Option<PathBuf>,
    pub cancel_tx: watch::Sender<bool>,
    pub outcome: Arc<Mutex<Option<Value>>>,
    pub join_handle: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
struct ActiveExecHandle {
    workspace_root: PathBuf,
    pgid: Option<libc::pid_t>,
    cancel_tx: watch::Sender<bool>,
    reaped_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunCommandMode {
    Start { command: String, cwd: String },
    Continue { run_id: String },
    Stop { run_id: String },
}

/// Validate that `run_command` specifies exactly one of `command`,
/// `continue_run_id`, or `stop_run_id` (with non-empty `cwd` for `command`).
pub fn validate_run_command_mutex(args: &Value) -> Result<RunCommandMode, String> {
    let cmd = args
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cont = args
        .get("continue_run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let stop = args
        .get("stop_run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let count = [cmd.is_some(), cont.is_some(), stop.is_some()]
        .into_iter()
        .filter(|&b| b)
        .count();
    if count != 1 {
        return Err(
            "run_command requires exactly one of command, continue_run_id, or stop_run_id"
                .to_owned(),
        );
    }
    if let Some(c) = cmd {
        let Some(cwd) = args
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err("run_command requires cwd".to_owned());
        };
        Ok(RunCommandMode::Start {
            command: c.to_owned(),
            cwd: cwd.to_owned(),
        })
    } else if let Some(id) = cont {
        Ok(RunCommandMode::Continue {
            run_id: id.to_owned(),
        })
    } else {
        Ok(RunCommandMode::Stop {
            run_id: stop.unwrap_or("").to_owned(),
        })
    }
}

/// Module-private proof that a shell execution request passed Gate 4
/// (`ScopedAutomationRule`) or Gate 5 (`LocalApprovalGate`), bound to the
/// pinned workspace root descriptor and exact command string.
#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct ExecAuthorizationProof {
    #[cfg(unix)]
    pinned_root: Arc<PinnedWorkspaceRoot>,
    canon_root: PathBuf,
    command: String,
}

#[cfg(unix)]
type DirMutationLockMap = BTreeMap<(u64, u64), Arc<tokio::sync::Mutex<()>>>;

/// Persistent local terminal session backed by an in-memory ring/notification
/// buffer and optional Unix PTY fd whose lifetime outlives individual `PtyAttachV2`
/// bridges (`detach()` never kills the underlying shell).
pub struct LocalPtySession {
    generation: AtomicU64,
    alive: AtomicBool,
    output_eof: AtomicBool,
    input_eof_closed: AtomicBool,
    cols: Mutex<u16>,
    rows: Mutex<u16>,
    output_buf: Mutex<std::collections::VecDeque<u8>>,
    output_notify: Arc<tokio::sync::Notify>,
    #[cfg(test)]
    written_inputs: Mutex<Vec<u8>>,
    resize_history: Mutex<Vec<(u16, u16)>>,
    #[cfg(unix)]
    pty_master: Mutex<Option<std::os::fd::OwnedFd>>,
}

impl LocalPtySession {
    pub fn new(_terminal_id: impl Into<String>) -> Self {
        Self {
            generation: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            output_eof: AtomicBool::new(false),
            input_eof_closed: AtomicBool::new(false),
            cols: Mutex::new(80),
            rows: Mutex::new(24),
            output_buf: Mutex::new(std::collections::VecDeque::new()),
            output_notify: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            written_inputs: Mutex::new(Vec::new()),
            resize_history: Mutex::new(Vec::new()),
            #[cfg(unix)]
            pty_master: Mutex::new(None),
        }
    }

    pub fn push_output(&self, bytes: &[u8]) {
        const MAX_OUTPUT_RING_BYTES: usize = 256 * 1024;
        if bytes.is_empty() {
            return;
        }
        {
            let mut buf = self.output_buf.lock().unwrap_or_else(|e| e.into_inner());
            if bytes.len() >= MAX_OUTPUT_RING_BYTES {
                buf.clear();
                buf.extend(&bytes[bytes.len() - MAX_OUTPUT_RING_BYTES..]);
            } else {
                let overflow = (buf.len() + bytes.len()).saturating_sub(MAX_OUTPUT_RING_BYTES);
                if overflow > 0 {
                    buf.drain(..overflow);
                }
                buf.extend(bytes);
            }
        }
        self.output_notify.notify_waiters();
    }

    pub fn mark_output_eof(&self) {
        self.output_eof.store(true, Ordering::Release);
        self.output_notify.notify_waiters();
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn write_raw_input(&self, data: &[u8]) -> Result<(), String> {
        if !self.is_alive() {
            return Err("terminal session is not alive".to_owned());
        }
        #[cfg(not(any(unix, test)))]
        let _ = data;
        #[cfg(test)]
        {
            let mut guard = self
                .written_inputs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.extend_from_slice(data);
        }
        #[cfg(unix)]
        if let Ok(guard) = self.pty_master.lock()
            && let Some(ref fd) = *guard
        {
            use std::os::fd::AsRawFd as _;
            let mut off = 0usize;
            while off < data.len() {
                let rc = unsafe {
                    libc::write(
                        fd.as_raw_fd(),
                        data[off..].as_ptr().cast::<libc::c_void>(),
                        data.len() - off,
                    )
                };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(format!("pty write failed: {err}"));
                }
                off += rc as usize;
            }
        }
        Ok(())
    }

    pub fn stop_session(&self) {
        let _ = self.write_raw_input(b"\x03");
        self.alive.store(false, Ordering::Release);
        self.mark_output_eof();
    }

    #[cfg(test)]
    pub fn take_written_input(&self) -> Vec<u8> {
        let mut guard = self
            .written_inputs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }
}

struct LocalPtySessionHandle {
    session: Arc<LocalPtySession>,
}

impl PtyTerminalHandle for LocalPtySessionHandle {
    fn terminal_generation(&self) -> u64 {
        self.session.generation.load(Ordering::Acquire)
    }

    fn read_output(
        &self,
        max_bytes: usize,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PtyReadOutcome, String>> + Send + '_>,
    > {
        Box::pin(async move {
            loop {
                let notified = self.session.output_notify.notified();
                {
                    let mut buf = self
                        .session
                        .output_buf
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
        self.session.write_raw_input(data)
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        if let Ok(mut c) = self.session.cols.lock() {
            *c = cols;
        }
        if let Ok(mut r) = self.session.rows.lock() {
            *r = rows;
        }
        if let Ok(mut hist) = self.session.resize_history.lock() {
            hist.push((cols, rows));
        }
        #[cfg(unix)]
        if let Ok(guard) = self.session.pty_master.lock()
            && let Some(ref fd) = *guard
        {
            use std::os::fd::AsRawFd as _;
            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let _ = unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        }
        Ok(())
    }

    fn close_input_eof(&self) -> Result<(), String> {
        self.session.input_eof_closed.store(true, Ordering::Release);
        Ok(())
    }

    fn detach(&self) {
        // Non-destructive detach: leave underlying shell/session alive.
    }
}

/// Registry of live local terminal sessions backing [`PtyAttachHostManager`].
#[derive(Default)]
pub struct LocalPtySessionRegistry {
    sessions: Mutex<BTreeMap<String, Arc<LocalPtySession>>>,
}

impl LocalPtySessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn register_session(&self, terminal_id: impl Into<String>) -> Arc<LocalPtySession> {
        let tid = terminal_id.into();
        let session = Arc::new(LocalPtySession::new(tid.clone()));
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(tid, Arc::clone(&session));
        session
    }

    pub fn get_session(&self, terminal_id: &str) -> Option<Arc<LocalPtySession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(terminal_id)
            .cloned()
    }

    pub fn list_session_ids(&self) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    #[cfg(unix)]
    pub fn spawn_shell_session(
        &self,
        terminal_id: impl Into<String>,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<LocalPtySession>, String> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        let tid = terminal_id.into();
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
            return Err(format!("openpty: {}", std::io::Error::last_os_error()));
        }
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = unsafe { libc::ioctl(master_fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(format!(
                "fork pty shell: {}",
                std::io::Error::last_os_error()
            ));
        }
        if pid == 0 {
            drop(master_fd);
            unsafe {
                libc::setsid();
                #[cfg(target_env = "musl")]
                libc::ioctl(slave_raw, libc::TIOCSCTTY as libc::c_int, 0);
                #[cfg(not(target_env = "musl"))]
                libc::ioctl(slave_raw, libc::TIOCSCTTY as libc::c_ulong, 0);
                libc::dup2(slave_raw, libc::STDIN_FILENO);
                libc::dup2(slave_raw, libc::STDOUT_FILENO);
                libc::dup2(slave_raw, libc::STDERR_FILENO);
                if slave_raw > 2 {
                    libc::close(slave_raw);
                }
                let sh = c"/bin/sh";
                let arg0 = c"sh";
                let argv = [arg0.as_ptr(), std::ptr::null()];
                libc::execvp(sh.as_ptr(), argv.as_ptr());
                libc::_exit(127);
            }
        }
        drop(slave_fd);

        let session = Arc::new(LocalPtySession::new(tid.clone()));
        if let Ok(mut c) = session.cols.lock() {
            *c = cols;
        }
        if let Ok(mut r) = session.rows.lock() {
            *r = rows;
        }
        let read_raw = unsafe { libc::dup(master_fd.as_raw_fd()) };
        if read_raw >= 0 {
            let read_fd = unsafe { OwnedFd::from_raw_fd(read_raw) };
            let session_reader = Arc::clone(&session);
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
                        session_reader.push_output(&buf[..rc as usize]);
                    } else if rc == 0 {
                        session_reader.mark_output_eof();
                        break;
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        session_reader.mark_output_eof();
                        break;
                    }
                }
            });
        }
        if let Ok(mut g) = session.pty_master.lock() {
            *g = Some(master_fd);
        }
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(tid, Arc::clone(&session));
        Ok(session)
    }
}

impl PtyTerminalBackend for LocalPtySessionRegistry {
    fn terminal_generation(&self, terminal_id: &str) -> Result<u64, String> {
        let session = self
            .get_session(terminal_id)
            .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
        if !session.is_alive() {
            return Err(format!("terminal '{terminal_id}' is not alive"));
        }
        Ok(session.generation.load(Ordering::Acquire))
    }

    fn open_session(&self, spec: PtyOpenSpec) -> Result<Arc<dyn PtyTerminalHandle>, String> {
        let session = self
            .get_session(&spec.terminal_id)
            .ok_or_else(|| format!("unknown terminal_id '{}'", spec.terminal_id))?;
        if !session.is_alive() {
            return Err(format!("terminal '{}' is not alive", spec.terminal_id));
        }
        let handle = Arc::new(LocalPtySessionHandle { session });
        let _ = handle.resize(spec.cols, spec.rows);
        Ok(handle)
    }
}

#[cfg(unix)]
static ATTACH_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(unix)]
fn build_sanitized_attach_cmd(bin: &str, isolated_tmp_dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TMUX",
        "TMUX_TMPDIR",
        "HC_SOCKET",
        "REX_SOCKET",
        "XDG_RUNTIME_DIR",
    ] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            cmd.env(key, val);
        }
    }
    if std::env::var_os("PATH").is_none_or(|v| v.is_empty()) {
        cmd.env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
    }
    if std::env::var_os("LANG").is_none_or(|v| v.is_empty())
        && std::env::var_os("LC_ALL").is_none_or(|v| v.is_empty())
    {
        cmd.env("LANG", "C.UTF-8");
    }
    cmd.env("TERM", "xterm-256color");
    let tmp_s = isolated_tmp_dir.to_string_lossy().into_owned();
    cmd.env("TMPDIR", &tmp_s);
    cmd.env("TMP", &tmp_s);
    cmd.env("TEMP", tmp_s);
    cmd
}

#[cfg(unix)]
fn create_isolated_attach_tmp_dir(tmp_root: &Path, tag: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let seq = ATTACH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = tmp_root.join(format!(
        "attach-{tag}-{}-{}-{seq}",
        std::process::id(),
        unix_now()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create isolated attach dir: {e}"))?;
    let perms = std::fs::Permissions::from_mode(0o700);
    let _ = std::fs::set_permissions(&dir, perms);
    Ok(dir)
}

#[cfg(unix)]
fn resolve_tmux_session_target(
    tmux_bin: &str,
    server_name: Option<&str>,
    native_pane_id: &str,
    tmp_dir: &Path,
) -> String {
    let mut sel = build_sanitized_attach_cmd(tmux_bin, tmp_dir);
    if let Some(srv) = server_name.filter(|s| !s.is_empty()) {
        sel.args(["-L", srv]);
    }
    let _ = sel.args(["select-pane", "-t", native_pane_id]).output();

    let mut query = build_sanitized_attach_cmd(tmux_bin, tmp_dir);
    if let Some(srv) = server_name.filter(|s| !s.is_empty()) {
        query.args(["-L", srv]);
    }
    if let Ok(out) = query
        .args([
            "display-message",
            "-p",
            "-t",
            native_pane_id,
            "#{session_name}",
        ])
        .output()
        && out.status.success()
    {
        let sess = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !sess.is_empty() {
            return sess;
        }
    }
    native_pane_id.to_owned()
}

/// Non-destructive sub-PTY bridge wrapping an external kernel attach client
/// (`hc attach`, `tmux attach-session`, `rex attach`) inside an isolated
/// `setsid()` + `env_clear()` + `0700` temp-dir child process.
#[cfg(unix)]
struct ExternalKernelPtyHandle {
    session: Arc<LocalPtySession>,
    kernel: mmmux_core::session_kernel::KernelKind,
    child: Mutex<Option<std::process::Child>>,
    isolated_tmp_dir: PathBuf,
    detached: AtomicBool,
}

#[cfg(unix)]
impl ExternalKernelPtyHandle {
    fn open(
        kernel_registry: &mmmux_core::session_kernel::SessionKernelRegistry,
        tmp_root: &Path,
        kernel: mmmux_core::session_kernel::KernelKind,
        native_id: &str,
        spec: PtyOpenSpec,
    ) -> Result<Arc<Self>, String> {
        use mmmux_core::session_kernel::KernelKind;
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        let isolated_tmp_dir = create_isolated_attach_tmp_dir(tmp_root, kernel.as_str())?;
        let mut cmd = match kernel {
            KernelKind::HerdrCore => {
                let bin = kernel_registry
                    .herdr()
                    .cli_binary()
                    .map(str::to_owned)
                    .or({
                        #[cfg(not(test))]
                        {
                            mmmux_core::channel_adapter::discover_hc_binary()
                        }
                        #[cfg(test)]
                        {
                            None
                        }
                    })
                    .ok_or_else(|| "hc binary not available for attach".to_owned())?;
                let mut c = build_sanitized_attach_cmd(&bin, &isolated_tmp_dir);
                c.arg("attach");
                if spec.rw_mode == PtyAttachMode::ReadOnly {
                    c.arg("--observe");
                }
                c.arg(native_id);
                c
            }
            KernelKind::Tmux => {
                let tmux = kernel_registry.tmux();
                let bin = tmux
                    .cli_binary()
                    .map(str::to_owned)
                    .ok_or_else(|| "tmux binary not available for attach".to_owned())?;
                let srv = tmux.server_name().map(str::to_owned);
                let target_session =
                    resolve_tmux_session_target(&bin, srv.as_deref(), native_id, &isolated_tmp_dir);
                let mut c = build_sanitized_attach_cmd(&bin, &isolated_tmp_dir);
                if let Some(s) = srv.as_deref().filter(|v| !v.is_empty()) {
                    c.args(["-L", s]);
                }
                c.args(["attach-session", "-t", &target_session]);
                if spec.rw_mode == PtyAttachMode::ReadOnly {
                    c.arg("-r");
                }
                c
            }
            KernelKind::Rex => {
                let bin = kernel_registry
                    .rex()
                    .cli_binary()
                    .map(str::to_owned)
                    .ok_or_else(|| "rex binary not available for attach".to_owned())?;
                let mut c = build_sanitized_attach_cmd(&bin, &isolated_tmp_dir);
                c.args(["attach", native_id]);
                c
            }
            KernelKind::MmNative => {
                let _ = std::fs::remove_dir_all(&isolated_tmp_dir);
                return Err("mm_native does not use ExternalKernelPtyHandle".to_owned());
            }
        };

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
            return Err(format!("openpty: {}", std::io::Error::last_os_error()));
        }
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        let ws = libc::winsize {
            ws_row: spec.rows.max(1),
            ws_col: spec.cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = unsafe { libc::ioctl(master_fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };

        let slave_in = unsafe { OwnedFd::from_raw_fd(libc::dup(slave_fd.as_raw_fd())) };
        let slave_out = unsafe { OwnedFd::from_raw_fd(libc::dup(slave_fd.as_raw_fd())) };
        let slave_err = unsafe { OwnedFd::from_raw_fd(libc::dup(slave_fd.as_raw_fd())) };
        cmd.stdin(std::process::Stdio::from(slave_in))
            .stdout(std::process::Stdio::from(slave_out))
            .stderr(std::process::Stdio::from(slave_err));
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_env = "musl")]
                let _ = libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_int, 0);
                #[cfg(not(target_env = "musl"))]
                let _ = libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0);
                Ok(())
            });
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                drop(slave_fd);
                drop(master_fd);
                let _ = std::fs::remove_dir_all(&isolated_tmp_dir);
                return Err(format!("spawn {} attach client: {e}", kernel.as_str()));
            }
        };
        drop(slave_fd);

        let session = Arc::new(LocalPtySession::new(spec.terminal_id.clone()));
        if let Ok(mut c) = session.cols.lock() {
            *c = spec.cols;
        }
        if let Ok(mut r) = session.rows.lock() {
            *r = spec.rows;
        }
        let read_raw = unsafe { libc::dup(master_fd.as_raw_fd()) };
        if read_raw >= 0 {
            let read_fd = unsafe { OwnedFd::from_raw_fd(read_raw) };
            let session_reader = Arc::clone(&session);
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
                        session_reader.push_output(&buf[..rc as usize]);
                    } else if rc == 0 {
                        session_reader.mark_output_eof();
                        break;
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        session_reader.mark_output_eof();
                        break;
                    }
                }
            });
        }
        if let Ok(mut g) = session.pty_master.lock() {
            *g = Some(master_fd);
        }

        Ok(Arc::new(Self {
            session,
            kernel,
            child: Mutex::new(Some(child)),
            isolated_tmp_dir,
            detached: AtomicBool::new(false),
        }))
    }

    fn detach_internal(&self) {
        if self.detached.swap(true, Ordering::AcqRel) {
            return;
        }
        // Best-effort client-side detach sequence before tearing down the bridge PTY.
        match self.kernel {
            mmmux_core::session_kernel::KernelKind::HerdrCore => {
                let _ = self.session.write_raw_input(b"\x1c");
            }
            mmmux_core::session_kernel::KernelKind::Tmux => {
                let _ = self.session.write_raw_input(b"\x02d");
            }
            _ => {}
        }
        self.session.alive.store(false, Ordering::Release);
        if let Ok(mut g) = self.session.pty_master.lock() {
            drop(g.take());
        }
        if let Ok(mut child_opt) = self.child.lock()
            && let Some(mut child) = child_opt.take()
        {
            // Terminate ONLY the local attach client child, never the underlying pane/server.
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        self.session.mark_output_eof();
        let _ = std::fs::remove_dir_all(&self.isolated_tmp_dir);
    }
}

#[cfg(unix)]
impl Drop for ExternalKernelPtyHandle {
    fn drop(&mut self) {
        self.detach_internal();
    }
}

#[cfg(unix)]
impl PtyTerminalHandle for ExternalKernelPtyHandle {
    fn terminal_generation(&self) -> u64 {
        self.session.generation.load(Ordering::Acquire)
    }

    fn read_output(
        &self,
        max_bytes: usize,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PtyReadOutcome, String>> + Send + '_>,
    > {
        Box::pin(async move {
            loop {
                let notified = self.session.output_notify.notified();
                {
                    let mut buf = self
                        .session
                        .output_buf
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
        self.session.write_raw_input(data)
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        if let Ok(mut c) = self.session.cols.lock() {
            *c = cols;
        }
        if let Ok(mut r) = self.session.rows.lock() {
            *r = rows;
        }
        if let Ok(guard) = self.session.pty_master.lock()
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

    fn close_input_eof(&self) -> Result<(), String> {
        self.session.input_eof_closed.store(true, Ordering::Release);
        Ok(())
    }

    fn detach(&self) {
        self.detach_internal();
    }
}

/// Composite PTY backend unifying legacy [`LocalPtySessionRegistry`] entries
/// and all four [`mmmux_core::session_kernel::SessionKernelRegistry`] kernels
/// (`hc`, `rex`, `tmux`, `mm_native`) behind one [`PtyAttachHostManager`]
/// single-writer lease table.
pub struct CompositePtyBackend {
    legacy: Arc<LocalPtySessionRegistry>,
    kernel_registry: Arc<mmmux_core::session_kernel::SessionKernelRegistry>,
    #[cfg_attr(not(unix), allow(dead_code))]
    tmp_root: PathBuf,
}

impl CompositePtyBackend {
    fn verify_external_target(
        &self,
        kernel: mmmux_core::session_kernel::KernelKind,
        native_id: &str,
        terminal_id: &str,
    ) -> Result<u64, String> {
        use mmmux_core::session_kernel::KernelKind;
        match kernel {
            KernelKind::Tmux => {
                let tmux = self.kernel_registry.tmux();
                let bin = tmux
                    .cli_binary()
                    .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
                let mut cmd = std::process::Command::new(bin);
                if let Some(srv) = tmux.server_name().filter(|s| !s.is_empty()) {
                    cmd.args(["-L", srv]);
                }
                let out = cmd
                    .args(["list-panes", "-a", "-F", "#{pane_id}"])
                    .output()
                    .map_err(|e| format!("tmux list-panes failed: {e}"))?;
                if !out.status.success() {
                    return Err(format!("unknown terminal_id '{terminal_id}'"));
                }
                let exists = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.trim() == native_id);
                if exists {
                    Ok(1)
                } else {
                    Err(format!("unknown terminal_id '{terminal_id}'"))
                }
            }
            KernelKind::HerdrCore => {
                let bin = self
                    .kernel_registry
                    .herdr()
                    .cli_binary()
                    .map(str::to_owned)
                    .or({
                        #[cfg(not(test))]
                        {
                            mmmux_core::channel_adapter::discover_hc_binary()
                        }
                        #[cfg(test)]
                        {
                            None
                        }
                    })
                    .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
                let adapter = HcCliAdapter { binary: bin };
                let snap = adapter
                    .ls_json()
                    .map_err(|e| format!("hc ls failed: {e}"))?;
                let exists = snap
                    .terminals
                    .iter()
                    .any(|t| t.address == native_id || t.name.as_deref() == Some(native_id));
                if exists {
                    Ok(1)
                } else {
                    Err(format!("unknown terminal_id '{terminal_id}'"))
                }
            }
            KernelKind::Rex => {
                let rex = self.kernel_registry.rex();
                let bin = rex
                    .cli_binary()
                    .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
                let out = std::process::Command::new(bin)
                    .args(["ls", "--json"])
                    .output()
                    .map_err(|e| format!("rex ls failed: {e}"))?;
                if !out.status.success() {
                    return Err(format!("unknown terminal_id '{terminal_id}'"));
                }
                let val: Value = serde_json::from_slice(&out.stdout)
                    .map_err(|e| format!("parse rex ls: {e}"))?;
                let arr = val
                    .get("sessions")
                    .or_else(|| val.get("panes"))
                    .or_else(|| val.get("blocks"))
                    .and_then(Value::as_array)
                    .or_else(|| val.as_array());
                let exists = arr.is_some_and(|items| {
                    items.iter().any(|item| {
                        item.get("id")
                            .or_else(|| item.get("session_id"))
                            .or_else(|| item.get("block_id"))
                            .and_then(Value::as_str)
                            == Some(native_id)
                    })
                });
                if exists {
                    Ok(1)
                } else {
                    Err(format!("unknown terminal_id '{terminal_id}'"))
                }
            }
            KernelKind::MmNative => self
                .kernel_registry
                .mm_native()
                .terminal_generation(terminal_id),
        }
    }
}

impl PtyTerminalBackend for CompositePtyBackend {
    fn terminal_generation(&self, terminal_id: &str) -> Result<u64, String> {
        if self.legacy.get_session(terminal_id).is_some() {
            return self.legacy.terminal_generation(terminal_id);
        }
        let stripped = strip_kernel_prefix(terminal_id);
        if stripped != terminal_id && self.legacy.get_session(stripped).is_some() {
            return self.legacy.terminal_generation(stripped);
        }
        if let Ok(gen_id) = self
            .kernel_registry
            .mm_native()
            .terminal_generation(terminal_id)
        {
            return Ok(gen_id);
        }
        let parsed = mmmux_core::session_kernel::CanonicalSessionId::parse(terminal_id)
            .map_err(|_| format!("unknown terminal_id '{terminal_id}'"))?;
        let Some(kernel) = parsed.kernel() else {
            return Err(format!("unknown terminal_id '{terminal_id}'"));
        };
        if kernel == mmmux_core::session_kernel::KernelKind::MmNative {
            return Err(format!("unknown terminal_id '{terminal_id}'"));
        }
        self.verify_external_target(kernel, parsed.native_id(), terminal_id)
    }

    fn open_session(&self, spec: PtyOpenSpec) -> Result<Arc<dyn PtyTerminalHandle>, String> {
        if self.legacy.get_session(&spec.terminal_id).is_some() {
            return self.legacy.open_session(spec);
        }
        let stripped = strip_kernel_prefix(&spec.terminal_id).to_owned();
        if stripped != spec.terminal_id && self.legacy.get_session(&stripped).is_some() {
            let mut adjusted = spec;
            adjusted.terminal_id = stripped;
            return self.legacy.open_session(adjusted);
        }
        let parsed = mmmux_core::session_kernel::CanonicalSessionId::parse(&spec.terminal_id)
            .map_err(|_| format!("unknown terminal_id '{}'", spec.terminal_id))?;
        let Some(kernel) = parsed.kernel() else {
            return Err(format!("unknown terminal_id '{}'", spec.terminal_id));
        };
        if kernel == mmmux_core::session_kernel::KernelKind::MmNative {
            return self.kernel_registry.mm_native().open_session(spec);
        }
        #[cfg(unix)]
        {
            self.verify_external_target(kernel, parsed.native_id(), &spec.terminal_id)?;
            let handle = ExternalKernelPtyHandle::open(
                &self.kernel_registry,
                &self.tmp_root,
                kernel,
                parsed.native_id(),
                spec,
            )?;
            Ok(handle as Arc<dyn PtyTerminalHandle>)
        }
        #[cfg(not(unix))]
        {
            let _ = kernel;
            Err("external kernel sub-PTY attach requires unix".to_owned())
        }
    }
}

/// Shared Host-owned `v2.0` runtime state: single `LocalGuardPipeline`,
/// verified `EntitlementTicket`, live pool adapter, and `mmmuxd.sock` IPC state.
pub struct HostV2Runtime {
    pub guard: Arc<LocalGuardPipeline>,
    pub entitlement: Arc<RwLock<EntitlementTicket>>,
    pub pool_slot: crate::pool_slot::CrossDevicePoolSlot,
    pub local_device_id: Option<String>,
    pub p2p: Arc<HostP2pMeshController>,
    pub direct_mesh_pool: Arc<crate::direct_mesh_pool::ResidentDirectMeshPool>,
    pub mutation_dedupe: Arc<SharedMutationDedupeRegistry>,
    pub pool_adapter: Arc<HostCrossDevicePoolAdapter>,
    pub ipc_state: Arc<DaemonIpcState>,
    pub pty_backend: Arc<LocalPtySessionRegistry>,
    pub kernel_registry: Arc<mmmux_core::session_kernel::SessionKernelRegistry>,
    pub pty_attach: Arc<PtyAttachHostManager>,
    pub bg_commands: Mutex<BTreeMap<String, BackgroundCommandEntry>>,
    pub completed_bg_commands: Mutex<BTreeMap<String, CompletedBackgroundCommand>>,
    pub hc_monitor: Mutex<TransitionMonitor>,
    pub hc_bin_override: RwLock<Option<String>>,
    pub hc_list_cache: Mutex<
        Option<(
            std::time::Instant,
            mmmux_core::channel_adapter::HcLsSnapshot,
        )>,
    >,
    pub supervisor_auto_continue: Mutex<BTreeMap<String, bool>>,
    pub supervisor_queued_followups: Mutex<BTreeMap<String, std::collections::VecDeque<String>>>,
    #[cfg(unix)]
    active_exec_commands: Arc<Mutex<BTreeMap<u64, ActiveExecHandle>>>,
    #[cfg(target_os = "macos")]
    next_exec_seq: AtomicU64,
    #[cfg(unix)]
    pub dir_mutation_locks: Mutex<DirMutationLockMap>,
    next_session_epoch: AtomicU64,
    next_bg_run_seq: AtomicU64,
    next_bg_access_seq: AtomicU64,
}

impl HostV2Runtime {
    pub fn new(
        pool_slot: crate::pool_slot::CrossDevicePoolSlot,
        local_device_id: Option<String>,
    ) -> Self {
        let now = unix_now();
        let default_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:local_free_starter".to_owned(),
            jti: format!("ent_local_{now}"),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: local_device_id
                .clone()
                .unwrap_or_else(|| "local_free_tenant".to_owned()),
            tier: PlanTier::FreeStarter,
            max_devices: 1,
            device_rank: 1,
            capabilities: EntitlementTicket::free_starter_capabilities(),
            iat: now,
            exp: now + 3600,
            offline_grace_until: now + 86400,
        };
        let guard = Arc::new(LocalGuardPipeline::new(Vec::new(), Vec::new()));
        let p2p = Arc::new(HostP2pMeshController::new());
        let mutation_dedupe = Arc::new(SharedMutationDedupeRegistry::default());
        p2p.set_shared_dedupe(Some(Arc::clone(&mutation_dedupe)));
        let pool_adapter = Arc::new(HostCrossDevicePoolAdapter::with_shared_dedupe(
            pool_slot.clone(),
            Arc::clone(&p2p),
            Arc::clone(&mutation_dedupe),
        ));
        let ipc_state = Arc::new(DaemonIpcState::with_shared_dedupe(
            Arc::clone(&guard),
            Arc::clone(&pool_adapter) as Arc<dyn ResidentDirectPoolPort + Send + Sync>,
            Arc::clone(&mutation_dedupe),
            default_ticket.clone(),
            Vec::new(),
            ConnectMode::DiyCloudflare,
        ));
        let entitlement = Arc::new(RwLock::new(default_ticket));
        let resolved_dev_id = local_device_id
            .clone()
            .unwrap_or_else(|| "dev_local".to_owned());
        let direct_mesh_pool = Arc::new(crate::direct_mesh_pool::ResidentDirectMeshPool::new(
            resolved_dev_id.clone(),
        ));
        let pty_backend = Arc::new(LocalPtySessionRegistry::new());
        let default_sock = default_mmmux_config_dir()
            .map(|d| d.join(BRAND_IPC_SOCKET_NAME))
            .unwrap_or_else(|_| PathBuf::from(BRAND_IPC_SOCKET_NAME));
        let default_tmp_root = std::env::temp_dir().join("mmmux-native-pty");
        let kernel_registry = Arc::new(mmmux_core::session_kernel::SessionKernelRegistry::new(
            resolved_dev_id.clone(),
            default_sock,
            default_tmp_root.clone(),
            None,
            None,
            None,
        ));
        ipc_state.set_session_registry(Some(Arc::clone(&kernel_registry)));
        let composite_pty = Arc::new(CompositePtyBackend {
            legacy: Arc::clone(&pty_backend),
            kernel_registry: Arc::clone(&kernel_registry),
            tmp_root: default_tmp_root,
        });
        let pty_attach = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            Arc::clone(&entitlement),
            resolved_dev_id.clone(),
            composite_pty as Arc<dyn PtyTerminalBackend>,
        ));
        ipc_state.set_pty_attach(Some(Arc::clone(&pty_attach)));
        let hc_monitor = Mutex::new(TransitionMonitor::new(
            resolved_dev_id,
            5_000,
            15_000,
            mmmux_proto::orchestration::TaskEventPayloadMode::CompactSummaryRedacted,
            1,
        ));
        Self {
            guard,
            entitlement,
            pool_slot,
            local_device_id,
            p2p,
            direct_mesh_pool,
            mutation_dedupe,
            pool_adapter,
            ipc_state,
            pty_backend,
            kernel_registry,
            pty_attach,
            bg_commands: Mutex::new(BTreeMap::new()),
            completed_bg_commands: Mutex::new(BTreeMap::new()),
            hc_monitor,
            hc_bin_override: RwLock::new(None),
            hc_list_cache: Mutex::new(None),
            supervisor_auto_continue: Mutex::new(BTreeMap::new()),
            supervisor_queued_followups: Mutex::new(BTreeMap::new()),
            #[cfg(unix)]
            active_exec_commands: Arc::new(Mutex::new(BTreeMap::new())),
            #[cfg(target_os = "macos")]
            next_exec_seq: AtomicU64::new(1),
            #[cfg(unix)]
            dir_mutation_locks: Mutex::new(BTreeMap::new()),
            next_session_epoch: AtomicU64::new(1),
            next_bg_run_seq: AtomicU64::new(1),
            next_bg_access_seq: AtomicU64::new(1),
        }
    }

    /// Wire the native 2.x `ResidentDirectMeshPool` into `pool_slot` for production `mmmuxd`.
    pub fn install_resident_direct_mesh_pool(&self) {
        if let Ok(mut slot) = self.pool_slot.write()
            && slot.is_none()
        {
            *slot = Some(Arc::clone(&self.direct_mesh_pool)
                as Arc<dyn crate::pool_slot::PoolRpcPort + Send + Sync>);
        }
    }

    /// Queue a local `/supervisor` follow-up prompt for `session_id`.
    pub fn enqueue_supervisor_followup(&self, session_id: &str, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut map) = self.supervisor_queued_followups.lock() {
            map.entry(session_id.to_owned())
                .or_default()
                .push_back(trimmed.to_owned());
        }
    }

    /// Evaluate `/supervisor` Auto-Continue / Queued Follow-ups on a session transition.
    /// Auto-dispatches the next queued follow-up on `working -> done`, and halts
    /// immediately on `blocked`, `failed`, or an engaged Kill Switch.
    pub async fn process_auto_continue_on_transition(
        &self,
        session_id: &str,
        prev_status: &str,
        next_status: &str,
    ) -> &'static str {
        if self.guard.kill_switch.is_engaged() {
            return "stopped_by_kill_switch";
        }
        if matches!(
            next_status,
            "blocked" | "needs_input" | "waiting_approval" | "failed" | "error"
        ) {
            return "stopped_by_blocked_or_failed";
        }
        if prev_status != "working" || next_status != "done" {
            return "no_transition_match";
        }
        let enabled = self
            .supervisor_auto_continue
            .lock()
            .ok()
            .and_then(|m| m.get(session_id).copied())
            .unwrap_or(false);
        if !enabled {
            return "auto_continue_disabled";
        }
        let next_followup = self
            .supervisor_queued_followups
            .lock()
            .ok()
            .and_then(|mut m| m.get_mut(session_id).and_then(|q| q.pop_front()));
        let Some(text) = next_followup else {
            return "queue_empty";
        };
        let Ok(sid) = mmmux_core::session_kernel::CanonicalSessionId::parse(session_id) else {
            return "invalid_session_id";
        };
        if self
            .kernel_registry
            .send_text(&sid, &text, true)
            .await
            .is_ok()
        {
            self.invalidate_terminal_list_caches();
            "dispatched_queued_followup"
        } else {
            "dispatch_failed"
        }
    }

    /// Invalidate all short-TTL terminal list caches (called on spawn/stop/send/interrupt).
    pub fn invalidate_terminal_list_caches(&self) {
        if let Ok(mut g) = self.hc_list_cache.lock() {
            *g = None;
        }
        self.kernel_registry.invalidate_list_caches();
    }

    /// Register the resident daemon's local MCP JSON-RPC dispatcher on `mmmuxd.sock`,
    /// allowing `mm mcp` (stdio) to delegate directly into the shared `HostV2Runtime`.
    pub fn install_local_mcp_handler(self: &Arc<Self>) {
        let rt_weak = Arc::downgrade(self);
        let handler: mmmux_core::ipc::LocalMcpDispatchHandler = Arc::new(move |dispatch_req| {
            let rt_opt = rt_weak.upgrade();
            Box::pin(async move {
                let rt = rt_opt?;
                for ws in &dispatch_req.workspaces {
                    let trimmed = ws.trim();
                    if !trimmed.is_empty() {
                        let _ = rt.authorize_workspace(Path::new(trimmed));
                    }
                }
                let profile = dispatch_req.profile.as_deref().and_then(|raw| {
                    match raw.trim().to_ascii_lowercase().as_str() {
                        "consumer" | "consumer6" => Some(ToolProfile::Consumer6),
                        "pro" | "pro18" => Some(ToolProfile::Pro18),
                        _ => None,
                    }
                });
                let caller = dispatch_req
                    .caller_principal
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "local_stdio".to_owned());
                let dev_id = rt
                    .local_device_id
                    .clone()
                    .unwrap_or_else(|| "dev_local".to_owned());
                let mut req = dispatch_req.request;
                if let Some(parent_hint) = dispatch_req
                    .caller_parent_session
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && req.get("method").and_then(Value::as_str) == Some("tools/call")
                    && let Some(args_obj) = req
                        .pointer_mut("/params/arguments")
                        .and_then(Value::as_object_mut)
                    && !args_obj.contains_key("_caller_parent_session")
                {
                    args_obj.insert(
                        "_caller_parent_session".to_owned(),
                        Value::String(parent_hint.to_owned()),
                    );
                }
                crate::mcp_stdio::handle_jsonrpc_request_with_caller(
                    &rt, &dev_id, profile, &caller, req,
                )
                .await
            })
        });
        self.ipc_state.set_local_mcp_handler(Some(handler));
    }

    #[cfg(unix)]
    #[allow(dead_code)]
    pub fn authorize_workspace(&self, raw: &Path) -> Result<Arc<PinnedWorkspaceRoot>, String> {
        self.guard.authorize_workspace_pinned(raw)
    }

    #[cfg(not(unix))]
    #[allow(dead_code)]
    pub fn authorize_workspace(&self, raw: &Path) -> Result<PathBuf, String> {
        self.guard.authorize_workspace(raw)
    }

    /// Atomically revoke `raw` from `guard.pinned_workspaces` and
    /// `guard.authorized_workspaces`, and terminate/fence any active commands
    /// rooted in that workspace.
    #[allow(dead_code)]
    fn purge_completed_bg_for_workspace(&self, revoked_root: &Path, raw: Option<&Path>) {
        if let Ok(mut map) = self.completed_bg_commands.lock() {
            map.retain(|_, entry| {
                !entry.workspace_root.as_ref().is_some_and(|r| {
                    r == revoked_root
                        || r.starts_with(revoked_root)
                        || raw.is_some_and(|raw_p| r == raw_p)
                })
            });
        }
    }

    pub fn revoke_workspace(&self, raw: &Path) -> Result<bool, String> {
        let Some(revoked_root) = self.guard.revoke_workspace(raw)? else {
            return Ok(false);
        };
        #[cfg(unix)]
        {
            let mut pgids_to_kill = Vec::new();
            if let Ok(active) = self.active_exec_commands.lock() {
                for handle in active.values() {
                    if handle.workspace_root == revoked_root
                        || handle.workspace_root.starts_with(&revoked_root)
                    {
                        let _ = handle.cancel_tx.send(true);
                        if let Some(pgid) = handle.pgid
                            && pgid > 1
                        {
                            pgids_to_kill.push(pgid);
                        }
                    }
                }
            }
            for pgid in pgids_to_kill {
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                }
            }
        }
        if let Ok(bgs) = self.bg_commands.lock() {
            for entry in bgs.values() {
                if entry
                    .workspace_root
                    .as_ref()
                    .is_some_and(|r| r == &revoked_root || r.starts_with(&revoked_root))
                {
                    let _ = entry.cancel_tx.send(true);
                }
            }
        }
        self.purge_completed_bg_for_workspace(&revoked_root, Some(raw));
        Ok(true)
    }

    /// Install the async workspace revocation handler on `ipc_state` so IPC
    /// `workspaces.revoke` drains both filesystem leases and active child processes.
    pub fn install_workspace_revocation_handler(self: &Arc<Self>) {
        let rt_weak = Arc::downgrade(self);
        self.ipc_state
            .set_workspace_revocation_handler(Some(Arc::new(move |path: &Path| {
                let path_owned = path.to_path_buf();
                let rt_opt = rt_weak.upgrade();
                Box::pin(async move {
                    let Some(rt) = rt_opt else {
                        return Err("host runtime dropped".to_owned());
                    };
                    rt.revoke_workspace_async(&path_owned, Duration::from_secs(5))
                        .await
                })
            })));
    }

    /// Asynchronously revoke `raw`, draining active `WorkspaceRootLease` operations
    /// and waiting for all active sandboxed child processes rooted in the workspace
    /// to terminate and be reaped within `drain_timeout`.
    pub async fn revoke_workspace_async(
        self: &Arc<Self>,
        raw: &Path,
        drain_timeout: Duration,
    ) -> Result<Option<PathBuf>, String> {
        // Phase 1: Atomically close new admissions under pinned_workspaces.write()
        // and mark root_activity revoking BEFORE snapshotting active execs.
        let (removed, drain_key, revoke_gen) = self.guard.begin_revoke_workspace(raw)?;
        let canon_target = drain_key.clone();

        #[cfg(unix)]
        let exec_waiters: Vec<(Option<libc::pid_t>, watch::Receiver<bool>)> = {
            let mut waiters = Vec::new();
            if let Ok(active) = self.active_exec_commands.lock() {
                for handle in active.values() {
                    if handle.workspace_root == canon_target
                        || handle.workspace_root.starts_with(&canon_target)
                        || handle.workspace_root == raw
                    {
                        let _ = handle.cancel_tx.send(true);
                        waiters.push((handle.pgid, handle.reaped_tx.subscribe()));
                    }
                }
            }
            waiters
        };

        if let Ok(bgs) = self.bg_commands.lock() {
            for entry in bgs.values() {
                if entry
                    .workspace_root
                    .as_ref()
                    .is_some_and(|r| r == &canon_target || r.starts_with(&canon_target) || r == raw)
                {
                    let _ = entry.cancel_tx.send(true);
                }
            }
        }
        self.purge_completed_bg_for_workspace(&canon_target, Some(raw));

        #[cfg(unix)]
        for (pgid_opt, _) in &exec_waiters {
            if let Some(pgid) = pgid_opt
                && *pgid > 1
            {
                unsafe {
                    libc::kill(-*pgid, libc::SIGTERM);
                }
            }
        }

        self.guard
            .drain_revoking_workspace(&drain_key, revoke_gen, drain_timeout)
            .await?;

        #[cfg(unix)]
        {
            let deadline = tokio::time::Instant::now() + drain_timeout;
            for (pgid_opt, mut reaped_rx) in exec_waiters {
                while !*reaped_rx.borrow() {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        if let Some(pgid) = pgid_opt
                            && pgid > 1
                        {
                            unsafe {
                                libc::kill(-pgid, libc::SIGKILL);
                            }
                        }
                        return Err("revocation incomplete: active exec child did not exit within drain timeout".to_owned());
                    }
                    if tokio::time::timeout(deadline - now, reaped_rx.changed())
                        .await
                        .is_err()
                    {
                        return Err(
                            "revocation incomplete: active exec child reap timed out".to_owned()
                        );
                    }
                }
            }
        }

        self.purge_completed_bg_for_workspace(&canon_target, Some(raw));
        Ok(removed)
    }

    /// Unified admitted MCP tool execution path for stdio and HTTP transports.
    ///
    /// Checks kill-switch first, compiles consumer requests, computes post-compile
    /// canonical dedupe digests, enforces `SharedMutationDedupeRegistry` + Gates 0–5,
    /// and returns the **bare tool result `Value`** (never wrapped in a JSON-RPC envelope).
    pub fn push_local_audit_event(&self, ev: mmmux_proto::orchestration::LocalAuditEventV2) {
        self.ipc_state.push_local_audit_event(ev);
    }

    pub fn drain_local_audit_events(
        &self,
        max: usize,
    ) -> Vec<mmmux_proto::orchestration::LocalAuditEventV2> {
        self.ipc_state.drain_local_audit_events(max)
    }

    pub fn prune_and_store_completed_bg(
        &self,
        run_id: String,
        mut entry: CompletedBackgroundCommand,
    ) {
        let now = unix_now();
        entry.access_seq = self.next_bg_access_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.completed_bg_commands.lock() {
            map.retain(|_, v| {
                now.saturating_sub(v.completed_at_unix) <= COMPLETED_BG_COMMAND_TTL_SEC
            });
            map.insert(run_id, entry);
            while map.len() > MAX_COMPLETED_BG_COMMANDS {
                let oldest_key = map
                    .iter()
                    .min_by_key(|(_, v)| v.access_seq)
                    .map(|(k, _)| k.clone());
                match oldest_key {
                    Some(k) => {
                        map.remove(&k);
                    }
                    None => break,
                }
            }
        }
    }

    pub fn lookup_completed_bg(
        &self,
        run_id: &str,
        tenant_id: &str,
        session_epoch: Option<u64>,
        caller_principal: &str,
    ) -> Option<CompletedBackgroundCommand> {
        let now = unix_now();
        let mut map = self.completed_bg_commands.lock().ok()?;
        map.retain(|_, v| now.saturating_sub(v.completed_at_unix) <= COMPLETED_BG_COMMAND_TTL_SEC);
        let entry = map.get_mut(run_id)?;
        let authorized = entry.tenant_id == tenant_id
            && entry.caller_principal == caller_principal
            && session_epoch.is_none_or(|ep| entry.session_epoch == ep);
        if !authorized {
            return None;
        }
        entry.access_seq = self.next_bg_access_seq.fetch_add(1, Ordering::Relaxed);
        Some(entry.clone())
    }

    pub fn is_bg_run_owned(
        &self,
        run_id: &str,
        caller_principal: &str,
        session_scope: Option<(&str, u64)>,
        include_completed: bool,
    ) -> bool {
        let active_owned = self.bg_commands.lock().ok().is_some_and(|map| {
            map.get(run_id).is_some_and(|entry| {
                entry.caller_principal == caller_principal
                    && session_scope.is_none_or(|(tid, epoch)| {
                        entry.tenant_id == tid && entry.session_epoch == epoch
                    })
            })
        });
        if active_owned || !include_completed {
            return active_owned;
        }
        let now = unix_now();
        self.completed_bg_commands
            .lock()
            .ok()
            .is_some_and(|mut map| {
                map.retain(|_, v| {
                    now.saturating_sub(v.completed_at_unix) <= COMPLETED_BG_COMMAND_TTL_SEC
                });
                map.get(run_id).is_some_and(|entry| {
                    entry.caller_principal == caller_principal
                        && session_scope.is_none_or(|(tid, epoch)| {
                            entry.tenant_id == tid && entry.session_epoch == epoch
                        })
                })
            })
    }

    pub fn publish_exec_job_event(
        &self,
        run_id: &str,
        status: mmmux_proto::orchestration::TaskExecutionStatus,
        raw_summary: String,
    ) {
        use mmmux_proto::orchestration::{StatusConfidence, TaskChannelKind};

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let sample = mmmux_core::channel_adapter::ChannelSample {
            task_id: run_id.to_owned(),
            parent_session: None,
            turn_id: None,
            dispatch_id: Some(run_id.to_owned()),
            status,
            confidence: StatusConfidence::Exact,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: now_ms,
            session_file_mtime_ms: None,
            raw_summary: Some(raw_summary),
        };
        let event_id = mmmux_core::event_ledger::generate_uuid_v7(now_ms);
        if let Ok(mut mon) = self.hc_monitor.lock()
            && let Some(ev) = mon.observe(TaskChannelKind::Exec, run_id, &sample, now_ms, event_id)
        {
            let _ = self.ipc_state.publish_local_task_event(ev);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_local_audit_event_if_needed(
        &self,
        authority: &IngressAuthority,
        raw_tool_name: &str,
        raw_args: &Value,
        caller_principal: &str,
        started: std::time::Instant,
        req_bytes: u64,
        out: &Value,
    ) {
        if !authority.is_hosted_cloud() {
            static LOCAL_AUDIT_SEQ: AtomicU64 = AtomicU64::new(1);
            let seq = LOCAL_AUDIT_SEQ.fetch_add(1, Ordering::Relaxed);
            let now = unix_now();
            let route = match authority {
                IngressAuthority::OwnerPairedDirectPeer => "DirectP2p",
                IngressAuthority::DiySingleTenantWorker => "DiyWorker",
                IngressAuthority::LocalLoopbackOrIpc => {
                    if caller_principal.contains("stdio") {
                        "LocalStdio"
                    } else if caller_principal.contains("http") {
                        "LocalHttp"
                    } else {
                        "LocalIpc"
                    }
                }
                IngressAuthority::HostedCloudRelay { .. } => "CloudRelay",
            };
            let is_err = out.get("isError").and_then(Value::as_bool) == Some(true);
            let raw_err_code = out
                .get("structuredContent")
                .and_then(|s| s.get("code"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let raw_text = out
                .get("content")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let outcome = if !is_err {
                "ok"
            } else if raw_err_code.as_deref() == Some("approval_pending") {
                "approval_pending"
            } else if raw_err_code.as_deref().is_some_and(|c| {
                matches!(
                    c,
                    "path_denied"
                        | "permission_denied"
                        | "kill_switch_engaged"
                        | "exec_approval_required"
                        | "upgrade_required"
                )
            }) {
                "denied"
            } else {
                "error"
            };
            let path_hint = raw_args
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| raw_args.get("cwd").and_then(Value::as_str))
                .or_else(|| raw_args.get("root").and_then(Value::as_str))
                .unwrap_or("");
            let path_hash = if path_hint.is_empty() {
                "sha256:none".to_owned()
            } else {
                let (_, hex) = mmmux_core::secret_redactor::redact_and_truncate_summary(path_hint);
                format!("sha256:{}", &hex[..16.min(hex.len())])
            };
            let safe_tool: String = raw_tool_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                .take(64)
                .collect();
            let sub_action = match safe_tool.as_str() {
                "mmmux_call" => raw_args.get("method").and_then(Value::as_str),
                "mmmux_git" | "dispatch_agent" => raw_args.get("action").and_then(Value::as_str),
                "write_file" => raw_args.get("mode").and_then(Value::as_str),
                _ => None,
            }
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
                    .take(64)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());
            let error_detail = if outcome != "ok" && !raw_text.is_empty() {
                Some(mmmux_core::secret_redactor::redact_and_truncate_summary(raw_text).0)
            } else {
                None
            };
            let resp_bytes = out.to_string().len() as u64;
            let caller: String = caller_principal
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | '.'))
                .take(48)
                .collect();
            self.push_local_audit_event(mmmux_proto::orchestration::LocalAuditEventV2 {
                event_id: format!("loc_{now}_{seq}"),
                created_at_unix: now,
                tool_name: if safe_tool.is_empty() {
                    "unknown_tool".to_owned()
                } else {
                    safe_tool
                },
                sub_action,
                route: route.to_owned(),
                caller: if caller.is_empty() {
                    route.to_ascii_lowercase()
                } else {
                    caller
                },
                outcome: outcome.to_owned(),
                latency_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                path_hash,
                bytes_meta: req_bytes + resp_bytes,
                error_code: if outcome != "ok" { raw_err_code } else { None },
                error_detail,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_admitted_tool_call_arc(
        self: &Arc<Self>,
        authority: &IngressAuthority,
        req_id: Value,
        raw_tool_name: &str,
        raw_args: &Value,
        default_profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
    ) -> Value {
        if raw_tool_name != "mmmux_exec_start" {
            return self
                .execute_admitted_tool_call(
                    authority,
                    req_id,
                    raw_tool_name,
                    raw_args,
                    default_profile,
                    caller_principal,
                    device_id,
                    session_scope,
                    hold_timeout,
                )
                .await;
        }
        let started_audit = std::time::Instant::now();
        let req_bytes = raw_args.to_string().len() as u64;
        let out = self
            .execute_admitted_exec_start_arc(
                authority,
                req_id,
                raw_args,
                default_profile,
                caller_principal,
                device_id,
                session_scope,
                hold_timeout,
            )
            .await;
        self.record_local_audit_event_if_needed(
            authority,
            raw_tool_name,
            raw_args,
            caller_principal,
            started_audit,
            req_bytes,
            &out,
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_admitted_exec_start_arc(
        self: &Arc<Self>,
        authority: &IngressAuthority,
        req_id: Value,
        raw_args: &Value,
        default_profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
    ) -> Value {
        let mut clean_args = raw_args.clone();
        let approval_id = clean_args
            .as_object_mut()
            .and_then(|obj| obj.remove("approval_id"));
        let client_request_id = clean_args
            .as_object_mut()
            .and_then(|obj| obj.remove("client_request_id"))
            .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty());
        if self.guard.kill_switch.is_engaged() {
            return mcp_bare_tool_error("kill_switch_engaged", "mmmux kill switch is engaged");
        }
        let raw_req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/call",
            "params": {
                "name": "mmmux_exec_start",
                "arguments": clean_args,
            }
        });
        let compiled = match compile_consumer_tool_request(&raw_req, self) {
            Ok(ConsumerCompiledAction::DispatchMcp(c)) => c,
            Ok(ConsumerCompiledAction::DirectResponse(resp)) => {
                return normalize_to_bare_tool_result(resp);
            }
            Err(err_resp) => {
                return normalize_to_bare_tool_result(err_resp);
            }
        };
        let compiled_name = compiled
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or("mmmux_exec_start")
            .to_owned();
        let compiled_args = compiled
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let tenant_id = session_scope.map_or("local_standalone", |(t, _)| t);
        let session_epoch = session_scope.map_or(0, |(_, e)| e);
        let mut active_dedupe_key: Option<mmmux_core::direct_pool_port::SharedDedupeKey> = None;
        if let Some(cid) = client_request_id {
            let digest = mmmux_core::direct_pool_port::canonical_compiled_digest_b64(
                &compiled_name,
                &compiled_args,
            );
            let key = mmmux_core::direct_pool_port::SharedDedupeKey::new(
                tenant_id,
                caller_principal,
                device_id,
                mmmux_core::direct_pool_port::normalize_tool_name_for_dedupe(&compiled_name),
                cid,
            );
            match self
                .mutation_dedupe
                .begin_or_lookup_key(&key, &digest, unix_now())
            {
                mmmux_core::direct_pool_port::SharedDedupeLookup::Proceed => {
                    active_dedupe_key = Some(key);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::ReplayCached(cached) => {
                    return normalize_to_bare_tool_result(cached);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::InFlightDuplicate => {
                    return mcp_bare_tool_error(
                        "in_flight_duplicate",
                        "request with same client_request_id is already in flight",
                    );
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::Conflict(msg) => {
                    return mcp_bare_tool_error("dedupe_conflict", msg);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::UnknownPostSend(msg) => {
                    return mcp_bare_tool_error("post_send_unknown_fail_closed", msg);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::CapacityExhausted => {
                    return mcp_bare_tool_error(
                        "dedupe_capacity_exhausted",
                        "mutation dedupe registry is full",
                    );
                }
            }
        }
        let mut guard_request = if authority.is_hosted_cloud() {
            raw_req
        } else {
            compiled.clone()
        };
        if let Some(approval_id) = approval_id {
            guard_request["approval_id"] = approval_id;
        }
        let (guard_err, exec_proof) = self
            .guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
                authority,
                &guard_request,
                default_profile,
                caller_principal,
                device_id,
                session_scope,
                hold_timeout,
                |_, _| {},
            )
            .await;
        if let Some(err_resp) = guard_err {
            if let Some(ref key) = active_dedupe_key {
                self.mutation_dedupe.abort_pre_send_key(key);
            }
            return normalize_to_bare_tool_result(err_resp);
        }
        if self.guard.kill_switch.is_engaged() {
            if let Some(ref key) = active_dedupe_key {
                self.mutation_dedupe.abort_pre_send_key(key);
            }
            return mcp_bare_tool_error("kill_switch_engaged", "mmmux kill switch is engaged");
        }
        let bg_id = self.next_bg_run_id(session_epoch);
        let cmd_preview = clean_args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("exec");
        self.publish_exec_job_event(
            &bg_id,
            mmmux_proto::orchestration::TaskExecutionStatus::Working,
            format!("exec started: {cmd_preview}"),
        );
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let outcome_slot = Arc::new(Mutex::new(None::<Value>));
        let outcome_slot_cb = Arc::clone(&outcome_slot);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let rt_bg = Arc::clone(self);
        let bg_id_task = bg_id.clone();
        let tenant_bg = tenant_id.to_owned();
        let caller_bg = caller_principal.to_owned();
        let ws_root_for_bg = exec_proof.as_ref().map(|p| p.canon_root.clone());
        let ws_root_for_completed = ws_root_for_bg.clone();
        let join_handle = tokio::spawn(async move {
            let started = std::time::Instant::now();
            let res = execute_local_sandboxed_mcp_tool_with_proof(
                compiled, &rt_bg, exec_proof, cancel_rx,
            )
            .await;
            let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let (exec_status, status_label, exit_code, output_bytes) =
                extract_exec_job_outcome(&res);
            let bare_with_id =
                inject_run_id_into_tool_result(normalize_to_bare_tool_result(res), &bg_id_task);
            rt_bg.prune_and_store_completed_bg(
                bg_id_task.clone(),
                CompletedBackgroundCommand {
                    tenant_id: tenant_bg,
                    session_epoch,
                    caller_principal: caller_bg,
                    workspace_root: ws_root_for_completed,
                    status: status_label.clone(),
                    exit_code,
                    duration_ms,
                    completed_at_unix: unix_now(),
                    access_seq: 0,
                    output_bytes: output_bytes.clone(),
                    raw_result: bare_with_id.clone(),
                },
            );
            let summary =
                build_exec_terminal_summary(exit_code, duration_ms, &status_label, &output_bytes);
            rt_bg.publish_exec_job_event(&bg_id_task, exec_status, summary);
            if let Ok(mut g) = outcome_slot_cb.lock() {
                *g = Some(bare_with_id);
            }
            let _ = done_tx.send(());
        });
        if let Ok(mut map) = self.bg_commands.lock() {
            map.insert(
                bg_id.clone(),
                BackgroundCommandEntry {
                    tenant_id: tenant_id.to_owned(),
                    session_epoch,
                    caller_principal: caller_principal.to_owned(),
                    workspace_root: ws_root_for_bg,
                    cancel_tx,
                    outcome: Arc::clone(&outcome_slot),
                    join_handle,
                },
            );
        }
        let result = match tokio::time::timeout(Duration::from_millis(250), done_rx).await {
            Ok(Ok(())) => {
                let removed = self
                    .bg_commands
                    .lock()
                    .ok()
                    .and_then(|mut m| m.remove(&bg_id));
                if let Some(e) = removed {
                    let _ = e.join_handle.await;
                }
                let val = outcome_slot
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| {
                        mcp_bare_tool_error(
                            "exec_wait_failed",
                            "background command produced no result",
                        )
                    });
                inject_run_id_into_tool_result(normalize_to_bare_tool_result(val), &bg_id)
            }
            Ok(Err(_)) => {
                if let Ok(mut m) = self.bg_commands.lock() {
                    m.remove(&bg_id);
                }
                mcp_bare_tool_error("exec_wait_failed", "command task terminated unexpectedly")
            }
            Err(_) => json!({
                "content": [{
                    "type": "text",
                    "text": format!("background command started (run_id='{bg_id}'); poll with mmmux_exec_read(run_id='{bg_id}') or task_wait(task_ids=['{bg_id}'])")
                }],
                "structuredContent": {
                    "status": "running_in_background",
                    "run_id": bg_id,
                    "session_id": bg_id,
                    "continue_run_id": bg_id
                }
            }),
        };
        if let Some(ref key) = active_dedupe_key {
            self.mutation_dedupe
                .complete_key(key, result.clone(), unix_now());
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_admitted_tool_call(
        &self,
        authority: &IngressAuthority,
        req_id: Value,
        raw_tool_name: &str,
        raw_args: &Value,
        default_profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
    ) -> Value {
        let started = std::time::Instant::now();
        let req_bytes = raw_args.to_string().len() as u64;
        let out = self
            .execute_admitted_tool_call_inner(
                authority,
                req_id,
                raw_tool_name,
                raw_args,
                default_profile,
                caller_principal,
                device_id,
                session_scope,
                hold_timeout,
            )
            .await;

        self.record_local_audit_event_if_needed(
            authority,
            raw_tool_name,
            raw_args,
            caller_principal,
            started,
            req_bytes,
            &out,
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_admitted_tool_call_inner(
        &self,
        authority: &IngressAuthority,
        req_id: Value,
        raw_tool_name: &str,
        raw_args: &Value,
        default_profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
    ) -> Value {
        if self.guard.kill_switch.is_engaged() {
            return mcp_bare_tool_error("kill_switch_engaged", "mmmux kill switch is engaged");
        }

        let client_request_id =
            mmmux_core::direct_pool_port::extract_business_client_request_id(raw_args);
        let mut raw_args = raw_args.clone();
        let approval_id = raw_args
            .as_object_mut()
            .and_then(|args| args.remove("approval_id"));
        let raw_req = json!({
            "jsonrpc": "2.0",
            "id": req_id.clone(),
            "method": "tools/call",
            "params": {
                "name": raw_tool_name,
                "arguments": raw_args,
            }
        });
        let compiled = match compile_consumer_tool_request(&raw_req, self) {
            Ok(ConsumerCompiledAction::DispatchMcp(c)) => c,
            Ok(ConsumerCompiledAction::DirectResponse(resp)) => {
                return normalize_to_bare_tool_result(resp);
            }
            Err(err_resp) => {
                return normalize_to_bare_tool_result(err_resp);
            }
        };

        let compiled_name = compiled
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or(raw_tool_name)
            .to_owned();
        let compiled_args = compiled
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let is_mutating =
            mmmux_core::direct_pool_port::classify_dispatch_mutation("tools/call", &compiled).0;
        let tenant_id = session_scope.map_or("local_standalone", |(t, _)| t);
        let mut active_dedupe_key: Option<mmmux_core::direct_pool_port::SharedDedupeKey> = None;

        if is_mutating && let Some(cid) = client_request_id {
            let digest = mmmux_core::direct_pool_port::canonical_compiled_digest_b64(
                &compiled_name,
                &compiled_args,
            );
            let key = mmmux_core::direct_pool_port::SharedDedupeKey::new(
                tenant_id,
                caller_principal,
                device_id,
                mmmux_core::direct_pool_port::normalize_tool_name_for_dedupe(&compiled_name),
                cid,
            );
            match self
                .mutation_dedupe
                .begin_or_lookup_key(&key, &digest, unix_now())
            {
                mmmux_core::direct_pool_port::SharedDedupeLookup::Proceed => {
                    active_dedupe_key = Some(key);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::ReplayCached(cached) => {
                    return normalize_to_bare_tool_result(cached);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::InFlightDuplicate => {
                    return mcp_bare_tool_error(
                        "in_flight_duplicate",
                        "request with same client_request_id is already in flight",
                    );
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::Conflict(msg) => {
                    return mcp_bare_tool_error("dedupe_conflict", msg);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::UnknownPostSend(msg) => {
                    return mcp_bare_tool_error("post_send_unknown_fail_closed", msg);
                }
                mmmux_core::direct_pool_port::SharedDedupeLookup::CapacityExhausted => {
                    return mcp_bare_tool_error(
                        "dedupe_capacity_exhausted",
                        "mutation dedupe registry is full",
                    );
                }
            }
        }

        let mut guard_request = if authority.is_hosted_cloud() {
            raw_req
        } else {
            compiled.clone()
        };
        if let Some(approval_id) = approval_id {
            guard_request["approval_id"] = approval_id;
        }
        let (guard_err, exec_proof) = self
            .guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
                authority,
                &guard_request,
                default_profile,
                caller_principal,
                device_id,
                session_scope,
                hold_timeout,
                |_, _| {},
            )
            .await;

        if let Some(err_resp) = guard_err {
            if let Some(ref key) = active_dedupe_key {
                self.mutation_dedupe.abort_pre_send_key(key);
            }
            return normalize_to_bare_tool_result(err_resp);
        }
        if self.guard.kill_switch.is_engaged() {
            if let Some(ref key) = active_dedupe_key {
                self.mutation_dedupe.abort_pre_send_key(key);
            }
            return mcp_bare_tool_error("kill_switch_engaged", "mmmux kill switch is engaged");
        }

        let result = if matches!(raw_tool_name, "mmmux_exec_read" | "mmmux_exec_kill") {
            let run_id = extract_bg_run_id(&compiled_args).unwrap_or_default();
            if raw_tool_name == "mmmux_exec_read" {
                let entry_info = {
                    let map = self.bg_commands.lock().unwrap();
                    map.get(&run_id).and_then(|e| {
                        let owned = e.caller_principal == caller_principal
                            && session_scope.is_none_or(|(tid, epoch)| {
                                e.tenant_id == tid && e.session_epoch == epoch
                            });
                        if owned {
                            Some((e.join_handle.is_finished(), Arc::clone(&e.outcome)))
                        } else {
                            None
                        }
                    })
                };
                match entry_info {
                    None => {
                        if let Some(completed) = self.lookup_completed_bg(
                            &run_id,
                            tenant_id,
                            session_scope.map(|(_, e)| e),
                            caller_principal,
                        ) {
                            format_bg_exec_read_result(&run_id, &completed, &compiled_args)
                        } else {
                            mcp_bare_tool_error(
                                "unknown_run_id",
                                format!("unknown or unauthorized run_id '{run_id}'"),
                            )
                        }
                    }
                    Some((true, outcome_arc)) => {
                        let finished_entry = self
                            .bg_commands
                            .lock()
                            .ok()
                            .and_then(|mut m| m.remove(&run_id));
                        if let Some(e) = finished_entry {
                            let _ = e.join_handle.await;
                        }
                        if let Some(completed) = self.lookup_completed_bg(
                            &run_id,
                            tenant_id,
                            session_scope.map(|(_, e)| e),
                            caller_principal,
                        ) {
                            format_bg_exec_read_result(&run_id, &completed, &compiled_args)
                        } else {
                            let val = outcome_arc
                                .lock()
                                .ok()
                                .and_then(|mut g| g.take())
                                .unwrap_or_else(|| {
                                    mcp_bare_tool_error(
                                        "exec_wait_failed",
                                        "background command produced no result",
                                    )
                                });
                            normalize_to_bare_tool_result(val)
                        }
                    }
                    Some((false, _)) => json!({
                        "content": [{ "type": "text", "text": "still running" }],
                        "structuredContent": { "status": "running_in_background", "run_id": run_id, "continue_run_id": run_id }
                    }),
                }
            } else {
                let entry_opt = {
                    let mut map = self.bg_commands.lock().unwrap();
                    let authorized = map.get(&run_id).is_some_and(|e| {
                        e.tenant_id == tenant_id && e.caller_principal == caller_principal
                    });
                    if authorized {
                        map.remove(&run_id)
                    } else {
                        None
                    }
                };
                if let Some(mut entry) = entry_opt {
                    let _ = entry.cancel_tx.send(true);
                    match tokio::time::timeout(Duration::from_secs(2), &mut entry.join_handle).await
                    {
                        Ok(Ok(())) => json!({
                            "content": [{ "type": "text", "text": "stopped background command" }],
                            "structuredContent": { "status": "stopped", "run_id": run_id, "stop_run_id": run_id }
                        }),
                        _ => {
                            entry.join_handle.abort();
                            mcp_bare_tool_error(
                                "stop_unconfirmed",
                                format!("failed to confirm exit of '{run_id}' within 2s"),
                            )
                        }
                    }
                } else {
                    mcp_bare_tool_error(
                        "unknown_run_id",
                        format!("unknown or unauthorized run_id '{run_id}'"),
                    )
                }
            }
        } else {
            let mut compiled_with_caller = compiled;
            if let Some(params_obj) = compiled_with_caller
                .get_mut("params")
                .and_then(Value::as_object_mut)
            {
                params_obj.insert("caller_principal".to_owned(), json!(caller_principal));
            }
            let (_cancel_tx, cancel_rx) = watch::channel(false);
            normalize_to_bare_tool_result(
                execute_local_sandboxed_mcp_tool_with_proof(
                    compiled_with_caller,
                    self,
                    exec_proof,
                    cancel_rx,
                )
                .await,
            )
        };
        if let Some(ref key) = active_dedupe_key {
            self.mutation_dedupe
                .complete_key(key, result.clone(), unix_now());
        }
        result
    }

    #[cfg(unix)]
    pub fn dir_mutation_lock_for(&self, dev: u64, ino: u64) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .dir_mutation_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry((dev, ino))
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    pub fn next_session_epoch(&self) -> u64 {
        self.next_session_epoch.fetch_add(1, Ordering::Relaxed)
    }

    pub fn next_bg_run_id(&self, session_epoch: u64) -> String {
        let seq = self.next_bg_run_seq.fetch_add(1, Ordering::Relaxed);
        format!("bg_{session_epoch}_{seq}")
    }

    /// Install a fail-closed UDP data-frame handler on `self.p2p` that re-checks
    /// live `kill_switch` and, when in `ManagedCloud` mode, live `EntitlementTicket`
    /// (`Capability::P2pMesh` + tool capability), or in standalone `DiyCloudflare`
    /// mode uses `IngressAuthority::OwnerPairedDirectPeer` (100% free offline),
    /// then refuses execution until a guarded UDP executor is attached.
    pub fn install_default_udp_data_handler(self: &Arc<Self>) {
        let rt = Arc::clone(self);
        self.p2p.set_data_handler(Some(Arc::new(
            move |_from_device_id, _req_id, _is_mutating, envelope| {
                if rt.guard.kill_switch.is_engaged() {
                    return json!({
                        "ok": false,
                        "code": "kill_switch_engaged",
                        "message": "kill switch engaged on target peer"
                    });
                }
                let ticket = match rt.entitlement.read() {
                    Ok(g) => g.clone(),
                    Err(_) => {
                        return json!({
                            "ok": false,
                            "code": "entitlement_unavailable",
                            "message": "entitlement lock poisoned"
                        });
                    }
                };
                let is_managed_cloud = rt.ipc_state.connect_mode == ConnectMode::ManagedCloud;
                if is_managed_cloud && !ticket.has_capability(Capability::P2pMesh) {
                    return json!({
                        "ok": false,
                        "code": "p2p_capability_revoked",
                        "message": "target peer entitlement lacks p2p_mesh capability"
                    });
                }
                let method = envelope
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("tools/call");
                let inner_payload = envelope
                    .get("payload")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let tool_name = if method == "tools/call" {
                    inner_payload
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            inner_payload
                                .pointer("/params/name")
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("")
                } else {
                    method
                };
                let args = inner_payload
                    .get("arguments")
                    .or_else(|| inner_payload.pointer("/params/arguments"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let authority = if is_managed_cloud {
                    IngressAuthority::HostedCloudRelay {
                        tenant_id: ticket.tenant_id.clone(),
                        session_epoch: 0,
                    }
                } else {
                    IngressAuthority::OwnerPairedDirectPeer
                };
                match authorize_tool_for_ingress(&authority, Some(&ticket), tool_name, &args) {
                    mmmux_proto::authz::AuthzDecision::Allowed => {}
                    mmmux_proto::authz::AuthzDecision::UpgradeRequired(payload) => {
                        return json!({
                            "ok": false,
                            "code": payload.error_code,
                            "message": payload.human_message
                        });
                    }
                    mmmux_proto::authz::AuthzDecision::UnknownTool { tool_name } => {
                        return json!({
                            "ok": false,
                            "code": "unknown_tool",
                            "message": format!("unsupported tool '{tool_name}'")
                        });
                    }
                }
                json!({
                    "ok": false,
                    "code": "udp_executor_unattached",
                    "message": "UDP tool executor not attached"
                })
            },
        )));
    }

    pub fn update_ticket(&self, ticket: EntitlementTicket) {
        if let Ok(mut g) = self.entitlement.write() {
            *g = ticket.clone();
        }
        if let Ok(mut g) = self.ipc_state.entitlement.write() {
            *g = ticket;
        }
        let active = self.is_full_host_access_active(unix_now());
        self.ipc_state.set_full_access_enabled(active);
        self.pty_attach.notify_policy_change();
    }

    pub fn is_full_host_access_active(&self, now_unix: u64) -> bool {
        if self.guard.kill_switch.is_engaged() {
            return false;
        }
        if self.guard.is_local_full_access() {
            return true;
        }
        self.entitlement.read().is_ok_and(|t| {
            t.is_active_at(now_unix)
                && t.has_capability(mmmux_proto::entitlement::Capability::FullHostAccess)
        })
    }

    /// Return MCP `tools/list` JSON definitions for the Consumer 6-Tool profile.
    pub fn consumer_tool_catalog(&self) -> Vec<Value> {
        consumer_tool_definitions()
            .into_iter()
            .map(|def| {
                let (description, mut schema) = match def.name {
                    "list_computers" => (
                        "List enrolled computers with online state, latency, route mode, and authorized folders. Pass `computer` explicitly on downstream calls whenever >1 computer is online.",
                        def.input_schema,
                    ),
                    "browse_files" => (
                        "List entries, search contents, and optionally return git summary for an authorized folder before reading targeted slices.",
                        def.input_schema,
                    ),
                    "read_files" => (
                        "Batch-read up to 10 text/code/image files in one call with optional line range to conserve step budget.",
                        def.input_schema,
                    ),
                    "write_file" => (
                        "Create, overwrite, or uniquely replace text inside an authorized folder. On `approval_pending`, retry with `approval_id` after human approval; on `upgrade_required`, notify the human.",
                        def.input_schema,
                    ),
                    "run_command" => (
                        "Run a shell command with automatic sync/background promotion; for long runs use `task_wait(timeout_ms<=45000)` instead of `sleep` polling. Resume `approval_pending` with `approval_id`.",
                        def.input_schema,
                    ),
                    "dispatch_agent" => (
                        "Start, inspect, reply to, or stop a local coding agent task; then wait via `task_wait(timeout_ms<=45000)` or yield to `[mmmux wake]`. Resume `approval_pending` with `approval_id`.",
                        def.input_schema,
                    ),
                    _ => (def.description, def.input_schema),
                };
                if !def.read_only
                    && let Some(props) = schema
                        .get_mut("properties")
                        .and_then(Value::as_object_mut)
                {
                    props.entry("approval_id".to_owned()).or_insert_with(|| {
                        json!({
                            "type": "string",
                            "description": "Single-use ticket from approval_pending to resume in-place after human approval."
                        })
                    });
                }
                json!({
                    "name": def.name,
                    "description": description,
                    "inputSchema": schema,
                    "annotations": {
                        "readOnlyHint": def.read_only,
                        "destructiveHint": !def.read_only,
                        "idempotentHint": def.read_only,
                        "openWorldHint": matches!(def.name, "run_command" | "dispatch_agent"),
                    }
                })
            })
            .collect()
    }

    /// Enforce Gate 0 (`KillSwitch`) for all calls, and full Gates 0–5 when
    /// an explicit `v2` tool profile or Consumer6 tool name is requested.
    pub async fn guard_mcp_tool_call_with_ingress(
        &self,
        authority: &IngressAuthority,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
    ) -> Option<Value> {
        let (blocked, _) = self
            .guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
                authority,
                request,
                profile,
                caller_principal,
                device_id,
                None,
                DEFAULT_APPROVAL_HOLD_TIMEOUT,
                |_, _| {},
            )
            .await;
        blocked
    }

    /// Enforce Gate 0 (`KillSwitch`) for all calls, and full Gates 0–5 when
    /// an explicit `v2` tool profile or Consumer6 tool name is requested.
    #[allow(dead_code)]
    pub async fn guard_mcp_tool_call(
        &self,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
    ) -> Option<Value> {
        self.guard_mcp_tool_call_with_hold_hook(
            request,
            profile,
            caller_principal,
            device_id,
            DEFAULT_APPROVAL_HOLD_TIMEOUT,
            |_, _| {},
        )
        .await
    }

    /// Same as [`Self::guard_mcp_tool_call`] with configurable `hold_timeout`
    /// and an immediate `on_hold(approval_id, expires_in_sec)` callback for
    /// emitting `ApprovalHoldV2` heartbeats over `/v2/ws`.
    #[allow(dead_code)]
    pub async fn guard_mcp_tool_call_with_hold_hook<H>(
        &self,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        hold_timeout: Duration,
        on_hold: H,
    ) -> Option<Value>
    where
        H: FnOnce(String, u64),
    {
        self.guard_mcp_tool_call_with_hold_hook_scoped(
            request,
            profile,
            caller_principal,
            device_id,
            None,
            hold_timeout,
            on_hold,
        )
        .await
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub async fn guard_mcp_tool_call_with_hold_hook_scoped<H>(
        &self,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
        on_hold: H,
    ) -> Option<Value>
    where
        H: FnOnce(String, u64),
    {
        let (blocked, _) = self
            .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                request,
                profile,
                caller_principal,
                device_id,
                session_scope,
                hold_timeout,
                on_hold,
            )
            .await;
        blocked
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub async fn guard_mcp_tool_call_with_hold_hook_and_exec_proof<H>(
        &self,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
        on_hold: H,
    ) -> (Option<Value>, Option<ExecAuthorizationProof>)
    where
        H: FnOnce(String, u64),
    {
        let (tenant_id, session_epoch) = if let Some((tid, ep)) = session_scope {
            (tid.to_owned(), ep)
        } else {
            let tid = self
                .entitlement
                .read()
                .map(|g| g.tenant_id.clone())
                .unwrap_or_else(|_| "local_free_tenant".to_owned());
            (tid, 0)
        };
        let authority = IngressAuthority::HostedCloudRelay {
            tenant_id,
            session_epoch,
        };
        self.guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
            &authority,
            request,
            profile,
            caller_principal,
            device_id,
            session_scope,
            hold_timeout,
            on_hold,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof<H>(
        &self,
        authority: &IngressAuthority,
        request: &Value,
        profile: Option<ToolProfile>,
        caller_principal: &str,
        device_id: &str,
        session_scope: Option<(&str, u64)>,
        hold_timeout: Duration,
        on_hold: H,
    ) -> (Option<Value>, Option<ExecAuthorizationProof>)
    where
        H: FnOnce(String, u64),
    {
        let _ = profile;
        let req_id = request.get("id").cloned().unwrap_or(Value::Null);
        if self.guard.kill_switch.is_engaged() {
            return (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": "mmmux kill switch is engaged" }],
                        "structuredContent": {
                            "ok": false,
                            "code": "kill_switch_engaged",
                            "retryable": false
                        }
                    }
                })),
                None,
            );
        }

        let tool_name = request
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or("");

        let mut args = request
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(approval_id) = request.get("approval_id") {
            let Some(arguments) = args.as_object_mut() else {
                return (
                    Some(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "expected tool arguments object",
                    )),
                    None,
                );
            };
            arguments.insert("approval_id".to_owned(), approval_id.clone());
        }
        let ticket = self
            .entitlement
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| EntitlementTicket {
                v: 1,
                kid: "ed25519:local_free_starter".to_owned(),
                jti: "ent_fallback".to_owned(),
                iss: "https://app.mmmux.com".to_owned(),
                tenant_id: "local_free_tenant".to_owned(),
                tier: PlanTier::FreeStarter,
                max_devices: 1,
                device_rank: 1,
                capabilities: EntitlementTicket::free_starter_capabilities(),
                iat: 0,
                exp: u64::MAX,
                offline_grace_until: u64::MAX,
            });
        let ticket_opt = if authority.requires_cloud_entitlement() {
            Some(&ticket)
        } else {
            None
        };

        let target_paths = if tool_name == "mmmux_fs_grep" {
            grep_root(&args).map(PathBuf::from).into_iter().collect()
        } else {
            extract_all_target_paths(&args)
        };
        let commands = extract_all_commands(&args);
        #[cfg(unix)]
        let (target_paths, commands) = {
            let mut target_paths = target_paths;
            let mut commands = commands;
            match tool_name {
                "mmmux_exec" | "mmmux_exec_start" | "mmmux_git" => {
                    let cwd = match workspace_command_dir(&args, self) {
                        Ok(cwd) => cwd,
                        Err((code, message)) => {
                            return (Some(mcp_tool_error(req_id, code, message)), None);
                        }
                    };
                    target_paths = vec![cwd.clone()];
                    if tool_name == "mmmux_exec" {
                        commands = match synchronous_command(&args) {
                            Ok((command, _)) => vec![command.to_owned()],
                            Err(message) => {
                                return (
                                    Some(mcp_tool_error(req_id, "invalid_params", message)),
                                    None,
                                );
                            }
                        };
                    } else if tool_name == "mmmux_exec_start" {
                        let Some(cmd) = args["command"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return (
                                Some(mcp_tool_error(
                                    req_id,
                                    "invalid_params",
                                    "mmmux_exec_start requires a non-empty command",
                                )),
                                None,
                            );
                        };
                        commands = vec![cmd.to_owned()];
                    } else {
                        let git = match GitInspection::parse(&args, &cwd) {
                            Ok(git) => git,
                            Err(message) => {
                                return (
                                    Some(mcp_tool_error(req_id, "invalid_params", message)),
                                    None,
                                );
                            }
                        };
                        target_paths.extend(git.path);
                    }
                    if !self.is_full_host_access_active(unix_now()) {
                        for path in &target_paths {
                            if let Err(message) = resolve_workspace_root_and_rel_segments(
                                &path.to_string_lossy(),
                                self,
                            ) {
                                return (
                                    Some(mcp_tool_error(req_id, "path_denied", message)),
                                    None,
                                );
                            }
                        }
                    }
                }
                "mmmux_fs_patch" => {
                    target_paths = match patch::parse(&args, self) {
                        Ok(files) => files.into_iter().map(|file| file.path).collect(),
                        Err((code, message)) => {
                            return (Some(mcp_tool_error(req_id, code, message)), None);
                        }
                    };
                }
                _ => {}
            }
            (target_paths, commands)
        };

        if matches!(tool_name, "mmmux_exec_read" | "mmmux_exec_kill") {
            let Some(run_id) = extract_bg_run_id(&args) else {
                return (
                    Some(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        format!("{tool_name} requires run_id"),
                    )),
                    None,
                );
            };
            let owned_registered = self.is_bg_run_owned(
                &run_id,
                caller_principal,
                session_scope,
                tool_name == "mmmux_exec_read",
            );
            if !owned_registered {
                return (
                    Some(mcp_tool_error(
                        req_id,
                        "unknown_run_id",
                        format!("unknown or unauthorized run_id '{run_id}'"),
                    )),
                    None,
                );
            }
            match authorize_tool_for_ingress(authority, ticket_opt, tool_name, &args) {
                mmmux_proto::authz::AuthzDecision::Allowed => return (None, None),
                mmmux_proto::authz::AuthzDecision::UpgradeRequired(payload) => {
                    return (
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "isError": true,
                                "content": [{ "type": "text", "text": payload.human_message }],
                                "structuredContent": payload
                            }
                        })),
                        None,
                    );
                }
                mmmux_proto::authz::AuthzDecision::UnknownTool { tool_name: name } => {
                    return (
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "isError": true,
                                "content": [{ "type": "text", "text": format!("unsupported tool '{name}'") }],
                                "structuredContent": { "ok": false, "code": "unknown_tool", "tool": name }
                            }
                        })),
                        None,
                    );
                }
            }
        }

        if tool_name == "run_command" {
            match validate_run_command_mutex(&args) {
                Err(msg) => {
                    return (Some(mcp_tool_error(req_id, "invalid_params", msg)), None);
                }
                Ok(RunCommandMode::Continue { run_id }) => {
                    let owned_registered =
                        self.is_bg_run_owned(&run_id, caller_principal, session_scope, true);
                    if !owned_registered {
                        return (
                            Some(mcp_tool_error(
                                req_id,
                                "unknown_run_id",
                                format!("unknown or unauthorized continue_run_id '{run_id}'"),
                            )),
                            None,
                        );
                    }
                    match authorize_tool_for_ingress(authority, ticket_opt, tool_name, &args) {
                        mmmux_proto::authz::AuthzDecision::Allowed => return (None, None),
                        mmmux_proto::authz::AuthzDecision::UpgradeRequired(payload) => {
                            return (
                                Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": {
                                        "isError": true,
                                        "content": [{ "type": "text", "text": payload.human_message }],
                                        "structuredContent": payload
                                    }
                                })),
                                None,
                            );
                        }
                        mmmux_proto::authz::AuthzDecision::UnknownTool { tool_name: name } => {
                            return (
                                Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": {
                                        "isError": true,
                                        "content": [{ "type": "text", "text": format!("unsupported tool '{name}'") }],
                                        "structuredContent": { "ok": false, "code": "unknown_tool", "tool": name }
                                    }
                                })),
                                None,
                            );
                        }
                    }
                }
                Ok(RunCommandMode::Stop { .. }) | Ok(RunCommandMode::Start { .. }) => {}
            }
        }

        // Capture pinned_root BEFORE any async approval hold so revocation during hold
        // is detected by `Arc::ptr_eq` at execution time (`宿 1`).
        #[cfg(unix)]
        let captured_pinned_root =
            if matches!(tool_name, "run_command" | "mmmux_exec_start" | "mmmux_exec")
                && let Some(raw_root) = target_paths.first()
            {
                resolve_workspace_root_and_rel_segments(&raw_root.to_string_lossy(), self)
                    .ok()
                    .map(|(p, _)| p)
            } else {
                None
            };

        let outcome = match self
            .guard
            .evaluate_multi_with_ingress_and_hold_hook(
                authority,
                ticket_opt,
                caller_principal,
                device_id,
                tool_name,
                &args,
                &target_paths,
                &commands,
                unix_now(),
                hold_timeout,
                on_hold,
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                return (
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": err }],
                            "structuredContent": { "ok": false, "code": if args.get("approval_id").is_some() { "invalid_approval" } else { "guard_error" } }
                        }
                    })),
                    None,
                );
            }
        };

        match outcome {
            GuardOutcome::AllowedTier1Workspace => (None, None),
            GuardOutcome::AllowedTier2Automation { .. }
            | GuardOutcome::AllowedViaSingleUseGrant
            | GuardOutcome::ApprovedInTurn { .. } => {
                let proof =
                    if matches!(tool_name, "run_command" | "mmmux_exec_start" | "mmmux_exec")
                        && let Some(cmd_str) = commands.first()
                        && let Some(raw_root) = target_paths.first()
                        && let Ok(canon_root) = SensitivePathGuard::check_path(raw_root)
                    {
                        #[cfg(unix)]
                        let pinned_root_opt = captured_pinned_root.or_else(|| {
                            if tool_name == "mmmux_exec" {
                                return None;
                            }
                            resolve_workspace_root_and_rel_segments(
                                &raw_root.to_string_lossy(),
                                self,
                            )
                            .ok()
                            .map(|(p, _)| p)
                        });
                        #[cfg(unix)]
                        {
                            pinned_root_opt.map(|pinned_root| ExecAuthorizationProof {
                                pinned_root,
                                canon_root,
                                command: cmd_str.clone(),
                            })
                        }
                        #[cfg(not(unix))]
                        {
                            Some(ExecAuthorizationProof {
                                canon_root,
                                command: cmd_str.clone(),
                            })
                        }
                    } else {
                        None
                    };
                (None, proof)
            }
            GuardOutcome::RejectedKillSwitch => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": "mmmux kill switch is engaged" }],
                        "structuredContent": { "ok": false, "code": "kill_switch_engaged" }
                    }
                })),
                None,
            ),
            GuardOutcome::UpgradeRequired(payload) => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": payload.human_message }],
                        "structuredContent": payload
                    }
                })),
                None,
            ),
            GuardOutcome::RejectedUnknownTool(name) => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("unsupported tool '{name}'") }],
                        "structuredContent": { "ok": false, "code": "unknown_tool", "tool": name }
                    }
                })),
                None,
            ),
            GuardOutcome::RejectedSensitivePath(reason) => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": reason }],
                        "structuredContent": { "ok": false, "code": "sensitive_path_blocked", "message": reason }
                    }
                })),
                None,
            ),
            GuardOutcome::ApprovalPending {
                approval_id,
                expires_in_sec,
            } => {
                let folder = self
                    .guard
                    .tier3
                    .resolve_trust_folder_for_pending(&approval_id)
                    .ok()
                    .flatten();
                let target_folder =
                    folder
                        .as_ref()
                        .and_then(|folder| folder.file_name())
                        .map(|name| {
                            let (name, _) =
                                mmmux_core::secret_redactor::redact_and_truncate_summary(
                                    &name.to_string_lossy(),
                                );
                            format!("…/{name}")
                        });
                let operation_summary = match tool_name {
                    "mmmux_fs_list" => "List files",
                    "read_files" | "mmmux_fs_read" => "Read files",
                    "mmmux_fs_image" => "Read image",
                    "browse_files" | "mmmux_fs_grep" => "Browse or search files",
                    "write_file" | "mmmux_fs_write" | "mmmux_fs_edit" | "mmmux_fs_patch" => {
                        "Modify files"
                    }
                    "run_command" | "mmmux_exec" | "mmmux_exec_start" | "mmmux_exec_kill" => {
                        "Run or manage a command"
                    }
                    "mmmux_tell" => "Send a session message",
                    "dispatch_agent" | "mmmux_prompt" | "mmmux_spawn" | "mmmux_stop" => {
                        "Dispatch an agent"
                    }
                    "mmmux_consult" => "Consult cloud SOTA expert",
                    _ => "Use a workstation tool",
                };
                #[cfg(unix)]
                let device_name = crate::cloud_client::hostname();
                #[cfg(not(unix))]
                let device_name = std::env::var("COMPUTERNAME")
                    .or_else(|_| std::env::var("HOSTNAME"))
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| device_id.to_owned());
                let guard_deeplink = format!("mmmux://guard?approval_id={approval_id}");
                let guard_panel_hint =
                    format!("Open Guard on {device_id} ({device_name}) to review this request.");
                let resume_hint =
                    format!("Retry with the same arguments and approval_id {approval_id}.");
                (
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{
                                "type": "text",
                                "text": format!("approval_pending: {approval_id} (expires in {expires_in_sec}s)\n{guard_panel_hint}\n{resume_hint}")
                            }],
                            "structuredContent": {
                                "ok": false,
                                "code": "approval_pending",
                                "device_id": device_id,
                                "device_name": device_name,
                                "approval_id": approval_id,
                                "expires_in_sec": expires_in_sec,
                                "expires_in_seconds": expires_in_sec,
                                "hold_window_seconds": hold_timeout.as_secs(),
                                "ticket_ttl_seconds": mmmux_core::guard::SINGLE_USE_GRANT_TTL_SEC,
                                "guard_deeplink": guard_deeplink,
                                "guard_panel_hint": guard_panel_hint,
                                "resume_hint": resume_hint,
                                "target_folder": target_folder,
                                "operation_summary": operation_summary,
                            }
                        }
                    })),
                    None,
                )
            }
            GuardOutcome::DeniedByUser => (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": "action denied by user" }],
                        "structuredContent": { "ok": false, "code": "denied_by_user" }
                    }
                })),
                None,
            ),
        }
    }

    /// Spawn the Unix domain socket `mmmuxd.sock` IPC server under `config_dir`.
    #[cfg(unix)]
    pub async fn spawn_ipc_server(
        &self,
        config_dir: &Path,
    ) -> Result<Option<IpcServerHandle>, String> {
        let sock_path = config_dir.join(BRAND_IPC_SOCKET_NAME);
        // Unix domain socket sun_path is capped (~104 bytes on macOS); skip cleanly
        // when isolated test temp directories exceed the kernel path limit.
        if sock_path.to_string_lossy().len() >= 100 {
            return Ok(None);
        }
        let server = IpcServer::bind_unix(&sock_path, Arc::clone(&self.ipc_state)).await?;
        Ok(Some(server.spawn()))
    }

    #[cfg(not(unix))]
    pub async fn spawn_ipc_server(
        &self,
        _config_dir: &Path,
    ) -> Result<Option<IpcServerHandle>, String> {
        Ok(None)
    }
}

/// Result of compiling an incoming Consumer 6-Tool request onto existing
/// Pro 18-Tool `mcp::handle` primitives or a Hub/Host-local inventory response.
#[derive(Debug, Clone, PartialEq)]
pub enum ConsumerCompiledAction {
    DispatchMcp(Value),
    DirectResponse(Value),
}

fn mcp_bare_tool_error(code: &str, message: impl Into<String>) -> Value {
    let msg = message.into();
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": msg }],
        "structuredContent": {
            "ok": false,
            "code": code,
            "message": msg
        }
    })
}

fn normalize_to_bare_tool_result(val: Value) -> Value {
    if val.get("jsonrpc").is_some()
        && let Some(res) = val.get("result")
    {
        return res.clone();
    }
    val
}

fn mcp_tool_error(req_id: Value, code: &str, message: impl Into<String>) -> Value {
    let bare = mcp_bare_tool_error(code, message);
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": bare
    })
}

/// Compile a Consumer 6-Tool JSON-RPC `tools/call` into existing `mmmux_*`
/// primitives (or a direct `list_computers` inventory response). Non-Consumer
/// tools pass through unchanged as `DispatchMcp(request.clone())`.
pub fn compile_consumer_tool_request(
    request: &Value,
    v2_runtime: &HostV2Runtime,
) -> Result<ConsumerCompiledAction, Value> {
    let req_id = request.get("id").cloned().unwrap_or(Value::Null);
    let tool_name = request
        .pointer("/params/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let args = request
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let compiled = match tool_name {
        "list_computers" => {
            let mut computers = v2_runtime
                .ipc_state
                .computers
                .read()
                .map(|g| {
                    g.iter()
                        .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if computers.is_empty() {
                let folders = v2_runtime
                    .guard
                    .authorized_workspaces
                    .lock()
                    .map(|g| {
                        g.iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let pool_ready = v2_runtime
                    .pool_slot
                    .read()
                    .ok()
                    .is_some_and(|g| g.is_some());
                computers.push(json!({
                    "device_id": v2_runtime.local_device_id.as_deref().unwrap_or("local"),
                    "name": "this-workstation",
                    "online": true,
                    "pool_ready": pool_ready,
                    "authorized_folders": folders
                }));
            }
            return Ok(ConsumerCompiledAction::DirectResponse(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&computers).unwrap_or_else(|_| "[]".to_owned())
                    }],
                    "structuredContent": { "computers": computers }
                }
            })));
        }
        "browse_files" => {
            let Some(path) = args
                .get("folder_or_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "browse_files requires folder_or_path",
                ));
            };
            if let Some(q) = args
                .get("search_query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                json!({
                    "name": "mmmux_fs_grep",
                    "arguments": { "root": path, "pattern": q }
                })
            } else {
                json!({
                    "name": "mmmux_fs_list",
                    "arguments": { "path": path }
                })
            }
        }
        "read_files" => {
            let Some(paths) = args.get("paths").and_then(Value::as_array) else {
                return Err(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "read_files requires paths[]",
                ));
            };
            if paths.is_empty() || paths.len() > 10 {
                return Err(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "read_files accepts 1..=10 paths",
                ));
            }
            let (start_line, end_line) = match args.get("line_range").and_then(Value::as_array) {
                Some(arr) if arr.len() == 2 => (arr[0].as_u64(), arr[1].as_u64()),
                Some(_) => {
                    return Err(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "line_range must be [start, end]",
                    ));
                }
                None => (None, None),
            };
            let mut reads = Vec::with_capacity(paths.len());
            for p in paths {
                let Some(path_str) = p.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "each path must be a non-empty string",
                    ));
                };
                let mut item = serde_json::Map::new();
                item.insert("path".to_owned(), Value::String(path_str.to_owned()));
                if let Some(s) = start_line {
                    item.insert("start_line".to_owned(), Value::from(s));
                }
                if let Some(e) = end_line {
                    item.insert("end_line".to_owned(), Value::from(e));
                }
                reads.push(Value::Object(item));
            }
            json!({
                "name": "mmmux_fs_read",
                "arguments": { "reads": reads }
            })
        }
        "write_file" => {
            let Some(path) = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "write_file requires path",
                ));
            };
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("");
            match mode {
                "create" | "overwrite" => {
                    let Some(content) = args.get("content").and_then(Value::as_str) else {
                        return Err(mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "create/overwrite requires content",
                        ));
                    };
                    if args.get("old_text").is_some() || args.get("new_text").is_some() {
                        return Err(mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "create/overwrite cannot be combined with old_text/new_text",
                        ));
                    }
                    let mut out_args = serde_json::Map::new();
                    out_args.insert("path".to_owned(), Value::String(path.to_owned()));
                    out_args.insert("content".to_owned(), Value::String(content.to_owned()));
                    out_args.insert("overwrite".to_owned(), Value::Bool(mode == "overwrite"));
                    if let Some(cid) = args.get("client_request_id").cloned() {
                        out_args.insert("client_request_id".to_owned(), cid);
                    }
                    json!({ "name": "mmmux_fs_write", "arguments": Value::Object(out_args) })
                }
                "replace_text" => {
                    let (Some(old_t), Some(new_t)) = (
                        args.get("old_text").and_then(Value::as_str),
                        args.get("new_text").and_then(Value::as_str),
                    ) else {
                        return Err(mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "replace_text requires old_text and new_text",
                        ));
                    };
                    if old_t.is_empty() || args.get("content").is_some() {
                        return Err(mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "replace_text requires non-empty old_text without content",
                        ));
                    }
                    let mut out_args = serde_json::Map::new();
                    out_args.insert("path".to_owned(), Value::String(path.to_owned()));
                    out_args.insert("old_string".to_owned(), Value::String(old_t.to_owned()));
                    out_args.insert("new_string".to_owned(), Value::String(new_t.to_owned()));
                    if let Some(cid) = args.get("client_request_id").cloned() {
                        out_args.insert("client_request_id".to_owned(), cid);
                    }
                    json!({ "name": "mmmux_fs_edit", "arguments": Value::Object(out_args) })
                }
                _ => {
                    return Err(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "write_file mode must be create, overwrite, or replace_text",
                    ));
                }
            }
        }
        "run_command" => {
            let cmd = args
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let cont = args
                .get("continue_run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let stop = args
                .get("stop_run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let count = [cmd.is_some(), cont.is_some(), stop.is_some()]
                .into_iter()
                .filter(|&b| b)
                .count();
            if count != 1 {
                return Err(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "run_command requires exactly one of command, continue_run_id, or stop_run_id",
                ));
            }
            if let Some(c) = cmd {
                let Some(cwd) = args
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Err(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "run_command requires cwd",
                    ));
                };
                json!({
                    "name": "mmmux_exec_start",
                    "arguments": { "command": c, "root": cwd }
                })
            } else if let Some(id) = cont {
                json!({
                    "name": "mmmux_exec_read",
                    "arguments": { "session_id": id }
                })
            } else {
                json!({
                    "name": "mmmux_exec_kill",
                    "arguments": { "session_id": stop.unwrap_or("") }
                })
            }
        }
        "dispatch_agent" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            match action {
                "start" => json!({
                    "name": "mmmux_call",
                    "arguments": {
                        "method": "mmmux.agent.task.dispatch",
                        "params": {
                            "agent": args.get("agent").cloned().unwrap_or_else(|| json!("auto")),
                            "workspace_path": args.get("workspace_path").cloned().unwrap_or(Value::Null),
                            "instruction": args.get("instruction").cloned().unwrap_or(Value::Null)
                        }
                    }
                }),
                "status" => json!({
                    "name": "mmmux_call",
                    "arguments": {
                        "method": "mmmux.agent.task.status",
                        "params": {
                            "task_id": args.get("task_id").cloned().unwrap_or(Value::Null)
                        }
                    }
                }),
                "reply" => json!({
                    "name": "mmmux_call",
                    "arguments": {
                        "method": "mmmux.agent.task.reply",
                        "params": {
                            "task_id": args.get("task_id").cloned().unwrap_or(Value::Null),
                            "target": args.get("target").cloned().unwrap_or(Value::Null),
                            "message": args.get("message").or_else(|| args.get("instruction")).cloned().unwrap_or(Value::Null)
                        }
                    }
                }),
                "stop" => json!({
                    "name": "mmmux_call",
                    "arguments": {
                        "method": "mmmux.agent.task.stop",
                        "params": {
                            "task_id": args.get("task_id").cloned().unwrap_or(Value::Null),
                            "target": args.get("target").cloned().unwrap_or(Value::Null)
                        }
                    }
                }),
                _ => {
                    return Err(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "dispatch_agent action must be start, status, reply, or stop",
                    ));
                }
            }
        }
        _ => return Ok(ConsumerCompiledAction::DispatchMcp(request.clone())),
    };

    let mut next_req = request.clone();
    if let Some(obj) = next_req.as_object_mut() {
        obj.insert("params".to_owned(), compiled);
    }
    Ok(ConsumerCompiledAction::DispatchMcp(next_req))
}

/// Execute a Consumer `run_command` task with `sync_budget` (`12s` default):
/// returns `status: "completed"` if finished within budget, or promotes cleanly
/// to background (`status: "running_in_background"`, `continue_run_id`) without
/// killing the in-flight task.
#[allow(dead_code)]
pub async fn execute_consumer_run_command_adaptive<F>(
    run_id: String,
    sync_budget: Duration,
    fut: F,
    tail_preview: String,
) -> (Value, Option<tokio::task::JoinHandle<(i32, String)>>)
where
    F: std::future::Future<Output = (i32, String)> + Send + 'static,
{
    let (outcome, bg_handle) =
        execute_adaptive_command(run_id, sync_budget, fut, tail_preview).await;
    let result = match outcome {
        AdaptiveCommandOutcome::SyncCompleted { exit_code, output } => json!({
            "content": [{ "type": "text", "text": output }],
            "structuredContent": {
                "status": "completed",
                "exit_code": exit_code,
                "output": output
            }
        }),
        AdaptiveCommandOutcome::PromotedToBackground {
            continue_run_id,
            tail_preview,
        } => json!({
            "content": [{
                "type": "text",
                "text": format!("command promoted to background; call run_command(continue_run_id=\"{continue_run_id}\") to collect output\n{tail_preview}")
            }],
            "structuredContent": {
                "status": "running_in_background",
                "continue_run_id": continue_run_id,
                "tail_preview": tail_preview
            }
        }),
    };
    (result, bg_handle)
}

fn extract_bg_run_id(args: &Value) -> Option<String> {
    for key in ["run_id", "session_id", "continue_run_id", "stop_run_id"] {
        if let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_owned());
        }
    }
    None
}

#[cfg(unix)]
fn workspace_command_dir(
    args: &Value,
    runtime: &HostV2Runtime,
) -> Result<PathBuf, (&'static str, String)> {
    let raw_dir = args
        .get("cwd")
        .filter(|v| !v.is_null())
        .or_else(|| args.get("root").filter(|v| !v.is_null()));
    let cwd = match raw_dir {
        None => None,
        Some(Value::String(value)) if !value.trim().is_empty() => Some(value.trim()),
        _ => return Err(("invalid_params", "cwd must be a non-empty path".into())),
    };
    if runtime.is_full_host_access_active(unix_now()) {
        if let Some(raw) = cwd {
            return expand_full_host_path(raw).map_err(|e| ("invalid_params", e));
        }
        if let Ok(roots) = runtime.guard.authorized_workspaces.lock()
            && let Some(first) = roots.first()
        {
            return Ok(first.clone());
        }
        if let Some(home) = real_user_home_dir() {
            return Ok(home);
        }
        return std::env::current_dir().map_err(|e| ("io_error", format!("current_dir: {e}")));
    }
    let cwd_path = cwd.map(Path::new);
    if let Some(path) = cwd_path.filter(|path| path.is_absolute()) {
        return Ok(path.to_owned());
    }
    let roots = runtime
        .guard
        .authorized_workspaces
        .lock()
        .map_err(|_| ("guard_error", "workspace lock unavailable".into()))?;
    let root = roots
        .first()
        .ok_or(("path_denied", "no authorized workspaces configured".into()))?;
    Ok(cwd_path.map_or_else(|| root.clone(), |path| root.join(path)))
}

#[cfg(unix)]
fn synchronous_command(args: &Value) -> Result<(&str, Duration), String> {
    let command = args["command"]
        .as_str()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or("mmmux_exec requires a non-empty command")?;
    let timeout_ms = match args.get("timeout_ms") {
        None => 25_000,
        Some(value) => value
            .as_u64()
            .filter(|&value| (1..=60_000).contains(&value))
            .ok_or("timeout_ms must be an integer from 1 to 60000")?,
    };
    Ok((command, Duration::from_millis(timeout_ms)))
}

#[cfg(unix)]
struct GitInspection {
    #[cfg(target_os = "macos")]
    action: &'static str,
    path: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    staged: bool,
    #[cfg(target_os = "macos")]
    max_count: u64,
}

#[cfg(unix)]
impl GitInspection {
    fn parse(args: &Value, cwd: &Path) -> Result<Self, String> {
        let action = match args["action"].as_str() {
            Some("status") => "status",
            Some("diff") => "diff",
            Some("log") => "log",
            _ => return Err("mmmux_git action must be status, diff or log".into()),
        };
        let staged = match args.get("staged") {
            None => false,
            Some(value) => value.as_bool().ok_or("staged must be a boolean")?,
        };
        let max_count = match args.get("max_count") {
            None => 20,
            Some(value) => value
                .as_u64()
                .filter(|&count| count > 0)
                .ok_or("max_count must be a positive integer")?
                .min(100),
        };
        let path = match args.get("path") {
            None => None,
            Some(Value::String(raw)) if !raw.trim().is_empty() => {
                let path = cwd.join(raw);
                if path.strip_prefix(cwd).is_err()
                    || path
                        .components()
                        .any(|segment| segment == std::path::Component::ParentDir)
                {
                    return Err("Git path must stay inside cwd".into());
                }
                Some(path)
            }
            _ => return Err("Git path must be a non-empty path".into()),
        };
        #[cfg(not(target_os = "macos"))]
        let _ = (action, staged, max_count);
        Ok(Self {
            #[cfg(target_os = "macos")]
            action,
            path,
            #[cfg(target_os = "macos")]
            staged,
            #[cfg(target_os = "macos")]
            max_count,
        })
    }

    #[cfg(target_os = "macos")]
    fn add_command_args(&self, command: &mut std::process::Command, cwd: &Path) {
        command.args([
            "-C",
            ".",
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            self.action,
        ]);
        match self.action {
            "status" => {
                command.args(["--short", "--branch", "--ignore-submodules=all"]);
            }
            "diff" => {
                command.args([
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--ignore-submodules=all",
                ]);
                if self.staged {
                    command.arg("--cached");
                }
            }
            "log" => {
                command
                    .arg("--oneline")
                    .arg("--no-color")
                    .arg("--no-show-signature")
                    .arg(format!("--max-count={}", self.max_count));
            }
            _ => unreachable!("Git actions are validated at argument parsing"),
        }
        command.arg("--");
        if let Some(path) = &self.path {
            let rel = path
                .strip_prefix(cwd)
                .expect("Git path was validated against cwd");
            command.arg(if rel.as_os_str().is_empty() {
                Path::new(".")
            } else {
                rel
            });
        }
    }
}

#[cfg(unix)]
fn resolve_workspace_root_and_rel_segments(
    raw: &str,
    runtime: &HostV2Runtime,
) -> Result<(Arc<PinnedWorkspaceRoot>, Vec<std::ffi::OsString>), String> {
    use std::path::Component;

    let raw_trimmed = raw.trim();
    if raw_trimmed.is_empty() {
        return Err("empty path".to_owned());
    }
    let _ = SensitivePathGuard::check_path(Path::new(raw_trimmed))?;

    let mut clean_input = PathBuf::new();
    for comp in Path::new(raw_trimmed).components() {
        match comp {
            Component::Prefix(p) => clean_input.push(p.as_os_str()),
            Component::RootDir => clean_input.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("parent traversal '..' is forbidden".to_owned());
            }
            Component::Normal(s) => clean_input.push(s),
        }
    }
    let normalized_input = normalize_platform_leading_dir_aliases(&clean_input);

    let pinned_guard = runtime
        .guard
        .pinned_workspaces
        .read()
        .map_err(|_| "poisoned pinned_workspaces lock".to_owned())?;
    if pinned_guard.is_empty() {
        return Err("no authorized workspaces configured".to_owned());
    }

    for pinned in pinned_guard.values() {
        if let Ok(rel) = normalized_input.strip_prefix(&pinned.canonical_path) {
            let segs: Vec<std::ffi::OsString> = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_os_string()),
                    _ => None,
                })
                .collect();
            return Ok((Arc::clone(pinned), segs));
        }
    }

    Err(format!(
        "path '{}' is outside authorized workspaces",
        clean_input.display()
    ))
}

#[cfg(unix)]
fn open_dir_chain_nofollow(
    pinned: &PinnedWorkspaceRoot,
    dir_segments: &[std::ffi::OsString],
    create_missing: bool,
) -> Result<std::fs::File, (String, String)> {
    use rustix::fs::{Mode, OFlags, mkdirat, openat};
    use std::os::unix::ffi::OsStrExt as _;

    let mut dir_fd: std::fs::File = pinned.dir_fd.try_clone().map_err(|e| {
        (
            "io_error".to_owned(),
            format!("dup pinned workspace root: {e}"),
        )
    })?;

    for seg in dir_segments {
        let seg_bytes = seg.as_bytes();
        if create_missing {
            match mkdirat(&dir_fd, seg_bytes, Mode::from_raw_mode(0o755)) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => {}
                Err(e) => {
                    return Err(("io_error".to_owned(), format!("mkdirat: {e}")));
                }
            }
        }
        let next = openat(
            &dir_fd,
            seg_bytes,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(std::fs::File::from)
        .map_err(|err| {
            if err == rustix::io::Errno::LOOP || err == rustix::io::Errno::NOTDIR {
                (
                    "symlink_not_allowed".to_owned(),
                    "symbolic links or non-directories are forbidden inside workspace traversal"
                        .to_owned(),
                )
            } else if err == rustix::io::Errno::NOENT {
                (
                    "path_not_found".to_owned(),
                    format!("directory not found: {err}"),
                )
            } else {
                ("io_error".to_owned(), format!("openat dir: {err}"))
            }
        })?;
        dir_fd = next;
    }

    Ok(dir_fd)
}

#[cfg(unix)]
fn open_leaf_file_nofollow(
    parent_fd: &std::fs::File,
    leaf: &std::ffi::OsStr,
) -> Result<(std::fs::File, rustix::fs::Stat), (String, String)> {
    use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
    use std::os::unix::ffi::OsStrExt as _;

    let file: std::fs::File = openat(
        parent_fd,
        leaf.as_bytes(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|err| {
        if err == rustix::io::Errno::LOOP {
            (
                "symlink_not_allowed".to_owned(),
                "symbolic links are forbidden inside authorized workspace".to_owned(),
            )
        } else if err == rustix::io::Errno::NOENT {
            (
                "path_not_found".to_owned(),
                format!("file not found: {err}"),
            )
        } else {
            ("io_error".to_owned(), format!("openat file: {err}"))
        }
    })?;

    let st = fstat(&file).map_err(|e| ("io_error".to_owned(), format!("fstat: {e}")))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err((
            "path_not_file".to_owned(),
            "target is not a regular file".to_owned(),
        ));
    }
    if st.st_size > 1024 * 1024 {
        return Err((
            "file_too_large".to_owned(),
            "target file exceeds 1 MiB read limit".to_owned(),
        ));
    }
    Ok((file, st))
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
#[inline]
fn stat_dev_u64(st: &rustix::fs::Stat) -> u64 {
    st.st_dev as u64
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
#[inline]
fn stat_ino_u64(st: &rustix::fs::Stat) -> u64 {
    st.st_ino as u64
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
#[inline]
fn stat_mode_perm_u32(st: &rustix::fs::Stat) -> u32 {
    (st.st_mode as u32) & 0o777
}

#[cfg(unix)]
struct TempFileUnlinkGuard<'a> {
    parent_fd: &'a std::fs::File,
    name: Vec<u8>,
    expected_dev: u64,
    expected_ino: u64,
    armed: bool,
}

#[cfg(unix)]
impl<'a> TempFileUnlinkGuard<'a> {
    fn new(
        parent_fd: &'a std::fs::File,
        name: Vec<u8>,
        expected_dev: u64,
        expected_ino: u64,
    ) -> Self {
        Self {
            parent_fd,
            name,
            expected_dev,
            expected_ino,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for TempFileUnlinkGuard<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Ok(st) = rustix::fs::statat(
                self.parent_fd,
                self.name.as_slice(),
                rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            )
            && stat_dev_u64(&st) == self.expected_dev
            && stat_ino_u64(&st) == self.expected_ino
        {
            let _ = rustix::fs::unlinkat(
                self.parent_fd,
                self.name.as_slice(),
                rustix::fs::AtFlags::empty(),
            );
        }
    }
}

#[cfg(unix)]
fn random_hex_16() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("getrandom: {e}"))?;
    let mut s = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    Ok(s)
}

#[cfg(unix)]
fn commit_atomic_temp_in_dir(
    parent_fd: &std::fs::File,
    leaf: &std::ffi::OsStr,
    content: &[u8],
    expected_existing_stat: Option<&rustix::fs::Stat>,
    create_only: bool,
) -> Result<(), (String, String)> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, fchmod, linkat, openat, renameat, statat};
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;

    let rand_hex = random_hex_16().map_err(|e| ("io_error".to_owned(), e))?;
    let tmp_name = format!(".mmmux_tmp_{}", &rand_hex[..16]);
    let mut tmp_file: std::fs::File = openat(
        parent_fd,
        tmp_name.as_bytes(),
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map(std::fs::File::from)
    .map_err(|e| ("io_error".to_owned(), format!("create temp file: {e}")))?;
    let tmp_stat = rustix::fs::fstat(&tmp_file)
        .map_err(|e| ("io_error".to_owned(), format!("fstat temp file: {e}")))?;
    let mut tmp_guard = TempFileUnlinkGuard::new(
        parent_fd,
        tmp_name.as_bytes().to_vec(),
        stat_dev_u64(&tmp_stat),
        stat_ino_u64(&tmp_stat),
    );

    tmp_file
        .write_all(content)
        .map_err(|e| ("io_error".to_owned(), format!("write temp file: {e}")))?;

    let target_mode: u32 = match statat(parent_fd, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(cur) => {
            if FileType::from_raw_mode(cur.st_mode) != FileType::RegularFile {
                return Err((
                    "symlink_not_allowed".to_owned(),
                    "target is a symlink or non-regular file".to_owned(),
                ));
            }
            if let Some(exp) = expected_existing_stat
                && (cur.st_dev != exp.st_dev
                    || cur.st_ino != exp.st_ino
                    || cur.st_size != exp.st_size
                    || cur.st_mtime != exp.st_mtime
                    || cur.st_mtime_nsec != exp.st_mtime_nsec)
            {
                return Err((
                    "edit_concurrent_modification".to_owned(),
                    "target file changed concurrently during edit".to_owned(),
                ));
            }
            stat_mode_perm_u32(&cur)
        }
        Err(rustix::io::Errno::NOENT) => {
            if expected_existing_stat.is_some() {
                return Err((
                    "edit_concurrent_modification".to_owned(),
                    "target file disappeared during edit".to_owned(),
                ));
            }
            0o644
        }
        Err(e) => {
            return Err(("io_error".to_owned(), format!("statat target: {e}")));
        }
    };

    fchmod(&tmp_file, Mode::from_raw_mode(target_mode as _))
        .map_err(|e| ("io_error".to_owned(), format!("fchmod temp file: {e}")))?;
    tmp_file
        .sync_all()
        .map_err(|e| ("io_error".to_owned(), format!("fsync temp file: {e}")))?;
    drop(tmp_file);

    if create_only {
        linkat(
            parent_fd,
            tmp_name.as_bytes(),
            parent_fd,
            leaf.as_bytes(),
            AtFlags::empty(),
        )
        .map_err(|e| ("io_error".to_owned(), format!("install new file: {e}")))?;
    } else {
        renameat(parent_fd, tmp_name.as_bytes(), parent_fd, leaf.as_bytes())
            .map_err(|e| ("io_error".to_owned(), format!("renameat: {e}")))?;
        tmp_guard.disarm();
    }
    let _ = parent_fd.sync_all();
    Ok(())
}

#[cfg(unix)]
fn pgid_is_alive(pgid: libc::pid_t) -> bool {
    if pgid <= 1 {
        return false;
    }
    let rc = unsafe { libc::kill(-pgid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(unix)]
type PipeCollector = (Arc<Mutex<Vec<u8>>>, Option<tokio::task::JoinHandle<()>>);

#[cfg(unix)]
fn spawn_nonblocking_pipe_collector(
    pipe: Option<impl Into<std::os::unix::io::OwnedFd>>,
    limit: usize,
) -> Result<PipeCollector, String> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use std::io::Read as _;
    use tokio::io::unix::AsyncFd;

    const MAX_BYTES_PER_POLL: usize = 64 * 1024;

    let buf = Arc::new(Mutex::new(Vec::new()));
    let Some(owned) = pipe.map(Into::into) else {
        return Ok((buf, None));
    };
    let file = std::fs::File::from(owned);
    let flags = fcntl_getfl(&file).map_err(|e| format!("fcntl_getfl pipe: {e}"))?;
    fcntl_setfl(&file, flags | OFlags::NONBLOCK)
        .map_err(|e| format!("fcntl_setfl O_NONBLOCK pipe: {e}"))?;
    let async_fd = AsyncFd::new(file).map_err(|e| format!("AsyncFd::new pipe: {e}"))?;
    let buf_clone = Arc::clone(&buf);
    let handle = tokio::spawn(async move {
        let mut chunk = [0u8; 8192];
        loop {
            let Ok(mut guard) = async_fd.readable().await else {
                break;
            };
            let mut eof = false;
            let mut poll_bytes = 0usize;
            loop {
                if poll_bytes >= MAX_BYTES_PER_POLL {
                    break;
                }
                match guard.get_inner().read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        poll_bytes += n;
                        if let Ok(mut retained) = buf_clone.lock() {
                            let rem = (limit + 1).saturating_sub(retained.len());
                            if rem > 0 {
                                retained.extend_from_slice(&chunk[..n.min(rem)]);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        guard.clear_ready();
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            if eof {
                break;
            }
            if poll_bytes >= MAX_BYTES_PER_POLL {
                tokio::task::yield_now().await;
            }
        }
    });
    Ok((buf, Some(handle)))
}

#[cfg(unix)]
async fn terminate_and_verify_pgid(
    pgid: libc::pid_t,
    child: &mut std::process::Child,
    mut reaped: bool,
) -> bool {
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    let term_deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    while tokio::time::Instant::now() < term_deadline {
        if !reaped && matches!(child.try_wait(), Ok(Some(_))) {
            reaped = true;
        }
        if reaped && !pgid_is_alive(pgid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    if !reaped || pgid_is_alive(pgid) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        if !reaped {
            let _ = child.kill();
        }
        let kill_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while tokio::time::Instant::now() < kill_deadline {
            if !reaped && matches!(child.try_wait(), Ok(Some(_))) {
                reaped = true;
            }
            if reaped && !pgid_is_alive(pgid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    reaped && !pgid_is_alive(pgid)
}

#[cfg(target_os = "macos")]
async fn drain_pipe_collector(
    buf: Arc<Mutex<Vec<u8>>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    budget: Duration,
    limit: usize,
) -> (String, bool) {
    if let Some(h) = handle {
        let abort_h = h.abort_handle();
        if tokio::time::timeout(budget, h).await.is_err() {
            abort_h.abort();
        }
    }
    let bytes = buf.lock().unwrap_or_else(|e| e.into_inner());
    (
        String::from_utf8_lossy(&bytes[..bytes.len().min(limit)]).into_owned(),
        bytes.len() > limit,
    )
}

#[cfg(target_os = "macos")]
fn workspace_process_result(
    cwd: &Path,
    status: &str,
    exit_code: i32,
    (stdout, stdout_truncated): (String, bool),
    (stderr, stderr_truncated): (String, bool),
    git_action: Option<&str>,
) -> Value {
    let text = match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("{stdout}\n{stderr}"),
        (false, true) => stdout.clone(),
        (true, false) => stderr.clone(),
        (true, true) if status == "timed_out" => "Command timed out".to_owned(),
        (true, true) => format!("Exit code {exit_code}"),
    };
    let mut result = json!({
        "status": status, "exit_code": exit_code, "cwd": cwd,
        "stdout": stdout, "stderr": stderr,
        "stdout_truncated": stdout_truncated, "stderr_truncated": stderr_truncated,
    });
    if let Some(action) = git_action {
        result["action"] = json!(action);
    }
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": result })
}

#[cfg(target_os = "macos")]
fn resolve_passwd_home_dir() -> Result<PathBuf, String> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt as _;

    let uid = unsafe { libc::geteuid() };
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return Err(format!("getpwuid_r failed for uid {uid}: rc={rc}"));
    }
    let pwd = unsafe { pwd.assume_init() };
    if pwd.pw_dir.is_null() {
        return Err("getpwuid_r returned null pw_dir".to_owned());
    }
    let cstr = unsafe { CStr::from_ptr(pwd.pw_dir) };
    let home = PathBuf::from(std::ffi::OsStr::from_bytes(cstr.to_bytes()));
    Ok(std::fs::canonicalize(&home).unwrap_or(home))
}

#[cfg(target_os = "macos")]
fn validate_sbpl_param_value(val: &str, name: &str) -> Result<String, String> {
    if val.is_empty() || val.contains('\0') {
        return Err(format!("invalid sandbox param '{name}'"));
    }
    Ok(val.to_owned())
}

#[cfg(target_os = "macos")]
fn build_macos_sandbox_profile(
    canon_root: &Path,
    run_tmp: &Path,
    git_binary: Option<&Path>,
) -> Result<(String, Vec<(String, String)>), String> {
    let real_home = resolve_passwd_home_dir()?;
    let mut homes = vec![real_home.clone()];
    if let Some(env_home) = std::env::var_os("HOME") {
        let p = PathBuf::from(env_home);
        let p_canon = std::fs::canonicalize(&p).unwrap_or(p);
        if !homes.contains(&p_canon) {
            homes.push(p_canon);
        }
    }

    let mut params = vec![
        (
            "ROOT".to_owned(),
            validate_sbpl_param_value(&canon_root.to_string_lossy(), "ROOT")?,
        ),
        (
            "RUNTMP".to_owned(),
            validate_sbpl_param_value(&run_tmp.to_string_lossy(), "RUNTMP")?,
        ),
    ];

    let mut sbpl = String::from(
        "(version 1)\n\
         (allow default)\n\
         (deny file-write* (subpath \"/\"))\n\
         (allow file-write* (subpath (param \"ROOT\")) (subpath (param \"RUNTMP\")))\n\
         (allow file-read* file-write-data (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\"))\n\
         (deny file-read-data (subpath \"/\"))\n\
         (allow file-read-metadata (subpath \"/\"))\n\
         (allow file-read-data (literal \"/\") (subpath \"/usr/lib\") (subpath \"/usr/libexec\") (subpath \"/usr/share\") (subpath \"/usr/bin\") (subpath \"/usr/sbin\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library/Preferences\") (subpath \"/Library/Apple\") (subpath \"/Library/Developer\") (subpath \"/Applications/Xcode.app\") (subpath \"/private/var/db\") (subpath \"/private/var/cryptexes\") (subpath \"/private/etc\") (subpath \"/dev\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\"))\n\
         (allow file-read* file-read-data (subpath (param \"ROOT\")) (subpath (param \"RUNTMP\")))\n",
    );

    if let Some(git_binary) = git_binary {
        params.push((
            "GIT".to_owned(),
            validate_sbpl_param_value(&git_binary.to_string_lossy(), "GIT")?,
        ));
        sbpl.push_str(
            r#"
            (deny file-write* (subpath (param "ROOT")))
            (allow file-write* (subpath (param "RUNTMP")))
            (deny network*)
            (deny process-exec)
            (allow process-exec file-read* (literal (param "GIT")))
        "#,
        );
    }

    // Narrow read-only toolchain subpaths only (never ~/.local/share or ~/.cargo/git).
    let mut tc_idx = 0usize;
    for rel in [".cargo/bin", ".cargo/registry", ".rustup", ".local/bin"] {
        let tc = real_home.join(rel);
        if tc.is_dir() {
            let key = format!("TC{tc_idx}");
            tc_idx += 1;
            params.push((
                key.clone(),
                validate_sbpl_param_value(&tc.to_string_lossy(), &key)?,
            ));
            sbpl.push_str(&format!(
                "(allow file-read* file-read-data (subpath (param \"{key}\")))\n"
            ));
        }
    }

    // Trailing sensitive path denials (unified with mmmux-core SensitivePathGuard).
    let mut sens_idx = 0usize;
    for home_path in &homes {
        for sensitive in [
            home_path.join(".ssh"),
            home_path.join(".aws"),
            home_path.join(".gnupg"),
            home_path.join("Library/Keychains"),
            home_path.join(".config/mmmux"),
            home_path.join(".netrc"),
            home_path.join("_netrc"),
            home_path.join(".git-credentials"),
        ] {
            let key = format!("SENS{sens_idx}");
            sens_idx += 1;
            params.push((
                key.clone(),
                validate_sbpl_param_value(&sensitive.to_string_lossy(), &key)?,
            ));
            sbpl.push_str(&format!(
                "(deny file-read* file-read-data file-read-metadata file-write* (subpath (param \"{key}\")))\n"
            ));
        }
    }
    // Case-insensitive POSIX ERE regexes for sensitive files anywhere (including inside workspace).
    sbpl.push_str(
        "(deny file-read* file-read-data file-read-metadata file-write*\n  \
         (regex #\"/[.][eE][nN][vV]([^/]*($|/))\"\n         \
                #\"[.]([pP][eE][mM]|[kK][eE][yY]|[pP]12|[pP][fF][xX]|[kK][eE][yY][cC][hH][aA][iI][nN](-[dD][bB])?)$\"\n         \
                #\"/[iI][dD]_[^/]+$\"\n         \
                #\"/[.]?[nN][eE][tT][rR][cC]$\"\n         \
                #\"/[_][nN][eE][tT][rR][cC]$\"\n         \
                #\"/[.][gG][iI][tT]-[cC][rR][eE][dD][eE][nN][tT][iI][aA][lL][sS]$\"\n         \
                #\"/[mM][mM][mM][uU][xX][dD][.][sS][oO][cC][kK]$\"\n         \
                #\"/([.][sS][sS][hH]|[.][aA][wW][sS]|[.][gG][nN][uU][pP][gG]|[.][cC][oO][nN][fF][iI][gG]/[mM][mM][mM][uU][xX]|[kK][eE][yY][cC][hH][aA][iI][nN][sS])($|/)\"))\n",
    );
    Ok((sbpl, params))
}

#[cfg(target_os = "macos")]
fn macos_git_binary() -> Option<PathBuf> {
    // Invoke the installed binary directly so the xcrun shim cannot launch other tools.
    let command_line_tools = Path::new("/Library/Developer/CommandLineTools/usr/bin/git");
    if command_line_tools.is_file() {
        return Some(command_line_tools.to_owned());
    }
    let developer_dir = std::fs::read_link("/var/db/xcode_select_link")
        .unwrap_or_else(|_| PathBuf::from("/Applications/Xcode.app/Contents/Developer"));
    let git = std::fs::canonicalize(developer_dir.join("usr/bin/git")).ok()?;
    git.is_file().then_some(git)
}

#[cfg(target_os = "macos")]
struct PerRunTempDir {
    parent_fd: std::fs::File,
    name: String,
    dir_fd: std::fs::File,
    dev: u64,
    ino: u64,
    path: PathBuf,
}

#[cfg(target_os = "macos")]
impl PerRunTempDir {
    fn create() -> Result<Self, String> {
        use rustix::fs::{AtFlags, Mode, OFlags, fstat, mkdirat, openat, statat, unlinkat};

        let base_tmp = Path::new("/private/tmp");

        let (base_clean, parent_fd, _, _) = walk_dir_from_slash_nofollow(base_tmp)?;
        let current_uid = rustix::process::geteuid().as_raw();

        for _ in 0..8 {
            let name = format!("mmx_run_{}", random_hex_16()?);
            match mkdirat(&parent_fd, name.as_bytes(), Mode::from_raw_mode(0o700)) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(format!("mkdirat run tmpdir: {e}")),
            }
            let open_res = openat(
                &parent_fd,
                name.as_bytes(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map(std::fs::File::from);
            let dir_fd = match open_res {
                Ok(fd) => fd,
                Err(e) => {
                    if let Ok(st) = statat(&parent_fd, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW)
                        && st.st_uid == current_uid
                    {
                        let _ = unlinkat(&parent_fd, name.as_bytes(), AtFlags::REMOVEDIR);
                    }
                    return Err(format!("openat run tmpdir: {e}"));
                }
            };
            let st = match fstat(&dir_fd) {
                Ok(s) => s,
                Err(e) => {
                    if let Ok(cur_st) =
                        statat(&parent_fd, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW)
                        && cur_st.st_uid == current_uid
                    {
                        let _ = unlinkat(&parent_fd, name.as_bytes(), AtFlags::REMOVEDIR);
                    }
                    return Err(format!("fstat run tmpdir: {e}"));
                }
            };
            if st.st_uid != current_uid {
                return Err("run tmpdir uid mismatch".to_owned());
            }
            if (st.st_mode & 0o777) != 0o700 {
                let _ = unlinkat(&parent_fd, name.as_bytes(), AtFlags::REMOVEDIR);
                return Err("run tmpdir permissions != 0700".to_owned());
            }
            return Ok(Self {
                parent_fd,
                path: base_clean.join(&name),
                name,
                dir_fd,
                dev: stat_dev_u64(&st),
                ino: stat_ino_u64(&st),
            });
        }
        Err("failed to create unique PerRunTempDir after retries".to_owned())
    }
}

#[cfg(target_os = "macos")]
fn remove_dir_contents_fd_nofollow(dir_fd: &std::fs::File, depth: usize) -> bool {
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat};

    if depth > 32 {
        return false;
    }
    let Ok(dup_fd) = dir_fd.try_clone() else {
        return false;
    };
    let Ok(mut dir_iter) = Dir::read_from(&dup_fd) else {
        return false;
    };
    let mut names = Vec::new();
    for entry in dir_iter.by_ref().flatten() {
        let nb = entry.file_name().to_bytes();
        if nb == b"." || nb == b".." {
            continue;
        }
        names.push(nb.to_vec());
    }
    let mut all_ok = true;
    for nb in names {
        let Ok(st) = statat(dir_fd, nb.as_slice(), AtFlags::SYMLINK_NOFOLLOW) else {
            all_ok = false;
            continue;
        };
        if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
            if let Ok(sub_fd) = openat(
                dir_fd,
                nb.as_slice(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map(std::fs::File::from)
            {
                if !remove_dir_contents_fd_nofollow(&sub_fd, depth + 1) {
                    all_ok = false;
                }
            } else {
                all_ok = false;
            }
            if unlinkat(dir_fd, nb.as_slice(), AtFlags::REMOVEDIR).is_err() {
                all_ok = false;
            }
        } else if unlinkat(dir_fd, nb.as_slice(), AtFlags::empty()).is_err() {
            all_ok = false;
        }
    }
    all_ok
}

#[cfg(target_os = "macos")]
impl Drop for PerRunTempDir {
    fn drop(&mut self) {
        let fd_ok = rustix::fs::fstat(&self.dir_fd)
            .is_ok_and(|st| stat_dev_u64(&st) == self.dev && stat_ino_u64(&st) == self.ino);
        let parent_entry_ok = rustix::fs::statat(
            &self.parent_fd,
            self.name.as_bytes(),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        )
        .is_ok_and(|st| stat_dev_u64(&st) == self.dev && stat_ino_u64(&st) == self.ino);
        if fd_ok && parent_entry_ok {
            let drained = remove_dir_contents_fd_nofollow(&self.dir_fd, 0);
            let rmdir_ok = rustix::fs::unlinkat(
                &self.parent_fd,
                self.name.as_bytes(),
                rustix::fs::AtFlags::REMOVEDIR,
            )
            .is_ok();
            if !drained || !rmdir_ok {
                eprintln!(
                    "mmmux: incomplete PerRunTempDir cleanup for {}",
                    self.path.display()
                );
            }
        }
    }
}

/// Real sandboxed local tool executor used by `mmmuxd serve`.
/// Fails closed if `mmmux_exec_start` is invoked without a matching Gate 4/5 [`ExecAuthorizationProof`].
#[allow(dead_code)]
pub async fn execute_local_sandboxed_mcp_tool(
    compiled: Value,
    runtime: &HostV2Runtime,
    cancel_rx: watch::Receiver<bool>,
) -> Value {
    execute_local_sandboxed_mcp_tool_with_proof(compiled, runtime, None, cancel_rx).await
}

const EMBEDDED_SKILL_MD: &str = include_str!("../../../assets/mmmux-skill/SKILL.md");
const EMBEDDED_SKILL_MANIFEST: &str = include_str!("../../../assets/mmmux-skill/manifest.json");
const EMBEDDED_SKILL_REF_BOOTSTRAP: &str =
    include_str!("../../../assets/mmmux-skill/references/bootstrap-and-self-optimization.md");
const EMBEDDED_SKILL_REF_BACKENDS: &str =
    include_str!("../../../assets/mmmux-skill/references/middleware-backends.md");
const EMBEDDED_SKILL_REF_PROTOCOL: &str =
    include_str!("../../../assets/mmmux-skill/references/orchestration-protocol.md");
const EMBEDDED_SKILL_REF_CLIENTS: &str =
    include_str!("../../../assets/mmmux-skill/references/upper-clients-and-mcp.md");
const EMBEDDED_SKILL_REF_DELEGATION: &str =
    include_str!("../../../assets/mmmux-skill/references/delegation-policy-templates.md");

pub(crate) fn embedded_skill_files() -> &'static [(&'static str, &'static str)] {
    &[
        ("SKILL.md", EMBEDDED_SKILL_MD),
        ("manifest.json", EMBEDDED_SKILL_MANIFEST),
        (
            "references/bootstrap-and-self-optimization.md",
            EMBEDDED_SKILL_REF_BOOTSTRAP,
        ),
        (
            "references/middleware-backends.md",
            EMBEDDED_SKILL_REF_BACKENDS,
        ),
        (
            "references/orchestration-protocol.md",
            EMBEDDED_SKILL_REF_PROTOCOL,
        ),
        (
            "references/upper-clients-and-mcp.md",
            EMBEDDED_SKILL_REF_CLIENTS,
        ),
        (
            "references/delegation-policy-templates.md",
            EMBEDDED_SKILL_REF_DELEGATION,
        ),
    ]
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    let digest = mmmux_core::sha256_digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hmac_sha256_bytes(key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner_buf = Vec::with_capacity(64 + data.len());
    inner_buf.extend_from_slice(&ipad);
    inner_buf.extend_from_slice(data);
    let inner_digest = mmmux_core::sha256_digest(&inner_buf);

    let mut outer_buf = [0u8; 96];
    outer_buf[..64].copy_from_slice(&opad);
    outer_buf[64..].copy_from_slice(&inner_digest);
    mmmux_core::sha256_digest(&outer_buf)
}

/// Byte-for-byte parity with `mmmux-relayd::derive_supervisor_session_key`.
pub fn derive_supervisor_session_key(
    tenant_id: &str,
    device_id: &str,
    conn_epoch: u64,
    auth_nonce: &[u8; 32],
    signature_b64: &str,
    pubkey_ed25519: &str,
) -> [u8; 32] {
    let mut buf = Vec::with_capacity(
        26 + tenant_id.len()
            + device_id.len()
            + 8
            + 32
            + signature_b64.len()
            + pubkey_ed25519.len()
            + 6,
    );
    buf.extend_from_slice(b"mmmux-supervisor-steer-v1\0");
    buf.extend_from_slice(tenant_id.as_bytes());
    buf.push(0);
    buf.extend_from_slice(device_id.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&conn_epoch.to_be_bytes());
    buf.push(0);
    buf.extend_from_slice(auth_nonce);
    buf.push(0);
    buf.extend_from_slice(signature_b64.trim().as_bytes());
    buf.push(0);
    buf.extend_from_slice(pubkey_ed25519.trim().as_bytes());
    mmmux_core::sha256_digest(&buf)
}

fn supervisor_steer_keystream_block(session_key: &[u8; 32], iv: &[u8; 16], ctr: u32) -> [u8; 32] {
    let mut buf = [0u8; 19 + 32 + 16 + 4];
    buf[..19].copy_from_slice(b"mmmux-steer-ctr-v1\0");
    buf[19..51].copy_from_slice(session_key);
    buf[51..67].copy_from_slice(iv);
    buf[67..71].copy_from_slice(&ctr.to_be_bytes());
    mmmux_core::sha256_digest(&buf)
}

fn supervisor_steer_mac_tag(
    session_key: &[u8; 32],
    iv: &[u8; 16],
    action_id: &str,
    idempotency_key: &str,
    target_session_id: &str,
    ciphertext: &[u8],
) -> [u8; 32] {
    let mut mk_buf = [0u8; 19 + 32 + 16];
    mk_buf[..19].copy_from_slice(b"mmmux-steer-mac-v1\0");
    mk_buf[19..51].copy_from_slice(session_key);
    mk_buf[51..67].copy_from_slice(iv);
    let mac_key = mmmux_core::sha256_digest(&mk_buf);

    let mut aad =
        Vec::with_capacity(action_id.len() + idempotency_key.len() + target_session_id.len() + 2);
    aad.extend_from_slice(action_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(idempotency_key.as_bytes());
    aad.push(0);
    aad.extend_from_slice(target_session_id.as_bytes());

    let mut mac_input = Vec::with_capacity(1 + 16 + 8 + aad.len() + 8 + ciphertext.len());
    mac_input.push(0x01u8);
    mac_input.extend_from_slice(iv);
    mac_input.extend_from_slice(&(aad.len() as u64).to_be_bytes());
    mac_input.extend_from_slice(&aad);
    mac_input.extend_from_slice(&(ciphertext.len() as u64).to_be_bytes());
    mac_input.extend_from_slice(ciphertext);
    hmac_sha256_bytes(&mac_key, &mac_input)
}

/// Seal a `Steer` instruction blob (byte-for-byte parity with `mmmux-relayd`).
pub fn seal_supervisor_steer_instruction(
    session_key: &[u8; 32],
    action_id: &str,
    idempotency_key: &str,
    target_session_id: &str,
    plaintext: &[u8],
) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD;
    let mut iv = [0u8; 16];
    getrandom::fill(&mut iv).map_err(|e| format!("generate steer iv: {e}"))?;
    let mut ct = Vec::with_capacity(plaintext.len());
    for (block_idx, chunk) in plaintext.chunks(32).enumerate() {
        let block = supervisor_steer_keystream_block(session_key, &iv, block_idx as u32);
        for (i, &b) in chunk.iter().enumerate() {
            ct.push(b ^ block[i]);
        }
    }
    let tag = supervisor_steer_mac_tag(
        session_key,
        &iv,
        action_id,
        idempotency_key,
        target_session_id,
        &ct,
    );
    let mut envelope = Vec::with_capacity(1 + 16 + ct.len() + 32);
    envelope.push(0x01u8);
    envelope.extend_from_slice(&iv);
    envelope.extend_from_slice(&ct);
    envelope.extend_from_slice(&tag);
    Ok(STANDARD.encode(&envelope))
}

/// Unseal and authenticate a `Steer` instruction blob (constant-time MAC verification).
pub fn unseal_supervisor_steer_instruction(
    session_key: &[u8; 32],
    action_id: &str,
    idempotency_key: &str,
    target_session_id: &str,
    sealed_b64: &str,
) -> Result<Vec<u8>, String> {
    use base64::engine::general_purpose::STANDARD;
    let raw = STANDARD
        .decode(sealed_b64.as_bytes())
        .map_err(|e| format!("decode steer envelope: {e}"))?;
    if raw.len() < 1 + 16 + 32 || raw[0] != 0x01 {
        return Err("invalid steer envelope header or length".to_owned());
    }
    let iv: [u8; 16] = raw[1..17]
        .try_into()
        .map_err(|_| "invalid steer iv".to_owned())?;
    let ct_end = raw.len() - 32;
    let ct = &raw[17..ct_end];
    let tag = &raw[ct_end..];
    let expected = supervisor_steer_mac_tag(
        session_key,
        &iv,
        action_id,
        idempotency_key,
        target_session_id,
        ct,
    );
    if !constant_time_eq_bytes(tag, &expected) {
        return Err("steer envelope authentication failed".to_owned());
    }
    let mut pt = Vec::with_capacity(ct.len());
    for (block_idx, chunk) in ct.chunks(32).enumerate() {
        let block = supervisor_steer_keystream_block(session_key, &iv, block_idx as u32);
        for (i, &b) in chunk.iter().enumerate() {
            pt.push(b ^ block[i]);
        }
    }
    Ok(pt)
}

fn sanitize_supervisor_summary(raw: &str) -> Option<String> {
    let (redacted, _) = mmmux_core::secret_redactor::redact_and_truncate_summary(raw);
    let cleaned: String = redacted
        .chars()
        .map(|c| {
            let b = c as u32;
            if b < 0x20 || b == 0x7f { ' ' } else { c }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut end = trimmed.len().min(MAX_SUPERVISOR_SUMMARY_BYTES);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let slice = trimmed[..end].trim();
    if slice.is_empty() {
        None
    } else {
        Some(slice.to_owned())
    }
}

fn strip_kernel_prefix(target: &str) -> &str {
    for prefix in ["mm_native:", "hc:", "tmux:", "rex:", "exec:"] {
        if let Some(rest) = target.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    target
}

impl HostV2Runtime {
    fn resolve_pty_session(&self, target: &str) -> Option<(String, Arc<LocalPtySession>)> {
        if let Some(s) = self.pty_backend.get_session(target) {
            return Some((target.to_owned(), s));
        }
        let stripped = strip_kernel_prefix(target);
        if stripped != target
            && let Some(s) = self.pty_backend.get_session(stripped)
        {
            return Some((stripped.to_owned(), s));
        }
        None
    }

    fn resolve_mm_native_id(
        &self,
        target: &str,
    ) -> Option<mmmux_core::session_kernel::CanonicalSessionId> {
        let cid = if target.contains(':') {
            mmmux_core::session_kernel::CanonicalSessionId::parse(target).ok()?
        } else {
            mmmux_core::session_kernel::CanonicalSessionId::new(
                mmmux_core::session_kernel::KernelKind::MmNative,
                target,
            )
            .ok()?
        };
        if cid.kernel() == Some(mmmux_core::session_kernel::KernelKind::MmNative)
            && self.kernel_registry.mm_native().has_session(&cid)
        {
            Some(cid)
        } else {
            None
        }
    }

    fn resolve_registry_kernel_id(
        &self,
        target: &str,
    ) -> Option<mmmux_core::session_kernel::CanonicalSessionId> {
        let cid = mmmux_core::session_kernel::CanonicalSessionId::parse(target).ok()?;
        match cid.kernel() {
            Some(
                mmmux_core::session_kernel::KernelKind::Tmux
                | mmmux_core::session_kernel::KernelKind::Rex,
            ) => Some(cid),
            _ => None,
        }
    }

    fn run_kernel_future<F, T>(fut: F) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, mmmux_core::session_kernel::KernelError>>
            + Send
            + 'static,
        T: Send + 'static,
    {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| handle.block_on(fut)).map_err(|e| e.to_string())
            }
            _ => std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("kernel dispatch runtime init: {e}"))?;
                rt.block_on(fut).map_err(|e| e.to_string())
            })
            .join()
            .map_err(|_| "kernel dispatch thread panicked".to_owned())?,
        }
    }

    fn resolve_hc_adapter_opt(&self) -> Option<HcCliAdapter> {
        if let Ok(g) = self.hc_bin_override.read()
            && let Some(ref explicit) = *g
        {
            return Some(HcCliAdapter {
                binary: explicit.clone(),
            });
        }
        HcCliAdapter::with_discovered().ok()
    }

    fn build_supervisor_receipt(
        &self,
        dispatch: &SupervisorActionDispatchV2,
        outcome: SupervisorActionOutcome,
        error_code: Option<&str>,
        summary: Option<&str>,
        executed_at_unix: u64,
    ) -> SupervisorActionReceiptV2 {
        let receipt = SupervisorActionReceiptV2 {
            protocol_version: PROTOCOL_VERSION_V2,
            action_id: dispatch.action_id.clone(),
            idempotency_key: dispatch.idempotency_key.clone(),
            device_id: dispatch.device_id.clone(),
            target_session_id: dispatch.target_session_id.clone(),
            outcome,
            executed_at_unix: executed_at_unix.max(1),
            error_code: error_code.map(str::to_owned),
            compact_summary: summary.and_then(sanitize_supervisor_summary),
        };
        let outcome_audit = match outcome {
            SupervisorActionOutcome::Executed => "executed",
            SupervisorActionOutcome::DuplicateIgnored => "duplicate_ignored",
            SupervisorActionOutcome::RejectedKillSwitch => "rejected_kill_switch",
            SupervisorActionOutcome::RejectedExpired => "rejected_expired",
            SupervisorActionOutcome::RejectedSessionNotFound => "rejected_session_not_found",
            SupervisorActionOutcome::RejectedLeaseConflict => "rejected_lease_conflict",
            SupervisorActionOutcome::ExecutionFailed => "execution_failed",
        };
        self.ipc_state
            .push_local_audit_event(mmmux_proto::orchestration::LocalAuditEventV2 {
                event_id: format!("sup_{}", dispatch.action_id),
                created_at_unix: receipt.executed_at_unix,
                tool_name: "supervisor.action".to_owned(),
                route: "SupervisorWSS".to_owned(),
                outcome: outcome_audit.to_owned(),
                latency_ms: 1,
                path_hash: format!(
                    "sha256:{}",
                    dispatch
                        .instruction_sha256
                        .strip_prefix("sha256:")
                        .unwrap_or(&dispatch.instruction_sha256)
                        .chars()
                        .take(16)
                        .collect::<String>()
                ),
                bytes_meta: 0,
                caller: "cloud:supervisor".to_owned(),
                sub_action: None,
                error_code: receipt.error_code.clone(),
                error_detail: None,
            });
        receipt
    }

    /// Execute a [`SupervisorActionDispatchV2`] frame locally with TTL check,
    /// local Kill Switch + epoch check, cross-transport `idempotency_key` deduplication,
    /// session routing, and redacted (`<= 280B`) receipt generation.
    pub fn handle_supervisor_action_dispatch(
        &self,
        dispatch: SupervisorActionDispatchV2,
        session_key: &[u8; 32],
        now_unix: u64,
    ) -> SupervisorActionReceiptV2 {
        if dispatch.validate().is_err() {
            return self.build_supervisor_receipt(
                &dispatch,
                SupervisorActionOutcome::ExecutionFailed,
                Some("invalid_dispatch_frame"),
                Some("invalid supervisor action dispatch frame"),
                now_unix,
            );
        }
        if let Some(ref local_id) = self.local_device_id
            && !local_id.is_empty()
            && local_id != &dispatch.device_id
        {
            return self.build_supervisor_receipt(
                &dispatch,
                SupervisorActionOutcome::ExecutionFailed,
                Some("device_id_mismatch"),
                Some("dispatch device_id does not match local daemon"),
                now_unix,
            );
        }
        if dispatch.is_expired_at(now_unix) {
            return self.build_supervisor_receipt(
                &dispatch,
                SupervisorActionOutcome::RejectedExpired,
                Some("action_expired"),
                Some("supervisor action expired before execution"),
                now_unix,
            );
        }

        let (ks_engaged, local_ks_epoch) = self.guard.kill_switch.snapshot();
        if !dispatch.is_allowed_under_kill_switch() {
            if ks_engaged {
                return self.build_supervisor_receipt(
                    &dispatch,
                    SupervisorActionOutcome::RejectedKillSwitch,
                    Some("kill_switch_engaged"),
                    Some("blocked by local kill switch"),
                    now_unix,
                );
            }
            if dispatch.is_stale_kill_switch_epoch(local_ks_epoch) {
                return self.build_supervisor_receipt(
                    &dispatch,
                    SupervisorActionOutcome::RejectedKillSwitch,
                    Some("stale_kill_switch_epoch"),
                    Some("blocked by newer local kill switch epoch"),
                    now_unix,
                );
            }
        }

        let dedupe_key = match SharedDedupeKey::try_new(
            &dispatch.tenant_id,
            "supervisor_action_v2",
            &dispatch.device_id,
            "supervisor_action_v2",
            &dispatch.idempotency_key,
        ) {
            Ok(k) => k,
            Err(_) => {
                return self.build_supervisor_receipt(
                    &dispatch,
                    SupervisorActionOutcome::ExecutionFailed,
                    Some("invalid_idempotency_key"),
                    Some("invalid idempotency key"),
                    now_unix,
                );
            }
        };
        let dedupe_digest = format!(
            "{}:{:?}:{}",
            dispatch.target_session_id, dispatch.action_kind, dispatch.instruction_sha256
        );
        let mut dedupe_guard =
            match self
                .mutation_dedupe
                .begin_or_lookup_key(&dedupe_key, &dedupe_digest, now_unix)
            {
                SharedDedupeLookup::Proceed => {
                    OwnedInFlightDedupeGuard::new(Arc::clone(&self.mutation_dedupe), dedupe_key)
                }
                SharedDedupeLookup::ReplayCached(_)
                | SharedDedupeLookup::InFlightDuplicate
                | SharedDedupeLookup::UnknownPostSend(_) => {
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::DuplicateIgnored,
                        None,
                        Some("duplicate idempotency_key ignored"),
                        now_unix,
                    );
                }
                SharedDedupeLookup::Conflict(_) => {
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("idempotency_conflict"),
                        Some("idempotency_key reused with different payload"),
                        now_unix,
                    );
                }
                SharedDedupeLookup::CapacityExhausted => {
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("dedupe_capacity_exhausted"),
                        Some("dedupe table exhausted"),
                        now_unix,
                    );
                }
            };

        let target = dispatch.target_session_id.as_str();
        let receipt = match dispatch.action_kind {
            SupervisorActionKind::Steer => {
                let sealed = dispatch.encrypted_instruction_b64.as_deref().unwrap_or("");
                let mut pt_bytes = match unseal_supervisor_steer_instruction(
                    session_key,
                    &dispatch.action_id,
                    &dispatch.idempotency_key,
                    target,
                    sealed,
                ) {
                    Ok(b) => b,
                    Err(_) => {
                        dedupe_guard.abort_pre_send();
                        return self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::ExecutionFailed,
                            Some("decrypt_failed"),
                            Some("failed to decrypt steer instruction"),
                            now_unix,
                        );
                    }
                };
                let pt_res = String::from_utf8(pt_bytes.clone());
                pt_bytes.fill(0);
                let mut pt = match pt_res {
                    Ok(s) => s,
                    Err(_) => {
                        dedupe_guard.abort_pre_send();
                        return self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::ExecutionFailed,
                            Some("invalid_utf8_instruction"),
                            Some("steer instruction is not valid UTF-8"),
                            now_unix,
                        );
                    }
                };
                let trimmed = pt.trim();
                let expected_hex = dispatch
                    .instruction_sha256
                    .strip_prefix("sha256:")
                    .unwrap_or(&dispatch.instruction_sha256);
                if sha256_lower_hex(trimmed.as_bytes()) != expected_hex {
                    unsafe {
                        pt.as_bytes_mut().fill(0);
                    }
                    drop(pt);
                    dedupe_guard.abort_pre_send();
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("instruction_digest_mismatch"),
                        Some("instruction_sha256 verification failed"),
                        now_unix,
                    );
                }

                let send_res = if let Some((_tid, pty)) = self.resolve_pty_session(target) {
                    dedupe_guard.mark_side_effect_started();
                    let mut line = String::with_capacity(trimmed.len() + 1);
                    line.push_str(trimmed);
                    line.push('\n');
                    let r = pty.write_raw_input(line.as_bytes());
                    unsafe {
                        line.as_bytes_mut().fill(0);
                    }
                    r.map(|()| format!("steered {target}"))
                } else if let Some(cid) = self.resolve_mm_native_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    self.kernel_registry
                        .mm_native()
                        .send_text_sync(&cid, trimmed, true)
                        .map(|()| format!("steered {target}"))
                        .map_err(|e| e.to_string())
                } else if let Some(cid) = self.resolve_registry_kernel_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    let reg = Arc::clone(&self.kernel_registry);
                    let body = trimmed.to_owned();
                    Self::run_kernel_future(async move { reg.send_text(&cid, &body, true).await })
                        .map(|()| format!("steered {target}"))
                } else if let Some(hc) = self.resolve_hc_adapter_opt() {
                    let addr = strip_kernel_prefix(target);
                    dedupe_guard.mark_side_effect_started();
                    hc.dispatch(addr, trimmed)
                        .map(|()| format!("steered {target}"))
                } else {
                    dedupe_guard.abort_pre_send();
                    unsafe {
                        pt.as_bytes_mut().fill(0);
                    }
                    drop(pt);
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::RejectedSessionNotFound,
                        Some("session_not_found"),
                        Some("target session not found"),
                        now_unix,
                    );
                };
                unsafe {
                    pt.as_bytes_mut().fill(0);
                }
                drop(pt);
                match send_res {
                    Ok(summary) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&summary),
                        now_unix,
                    ),
                    Err(err) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("steer_dispatch_failed"),
                        Some(&err),
                        now_unix,
                    ),
                }
            }
            SupervisorActionKind::SelectOption => {
                let idx = dispatch.option_index.unwrap_or(0);
                let payload = format!("{idx}");
                let res = if let Some((_tid, pty)) = self.resolve_pty_session(target) {
                    dedupe_guard.mark_side_effect_started();
                    pty.write_raw_input(format!("{payload}\n").as_bytes())
                        .map(|()| format!("selected option {idx} on {target}"))
                } else if let Some(cid) = self.resolve_mm_native_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    self.kernel_registry
                        .mm_native()
                        .send_text_sync(&cid, &payload, true)
                        .map(|()| format!("selected option {idx} on {target}"))
                        .map_err(|e| e.to_string())
                } else if let Some(cid) = self.resolve_registry_kernel_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    let reg = Arc::clone(&self.kernel_registry);
                    let body = payload.clone();
                    Self::run_kernel_future(async move { reg.send_text(&cid, &body, true).await })
                        .map(|()| format!("selected option {idx} on {target}"))
                } else if let Some(hc) = self.resolve_hc_adapter_opt() {
                    dedupe_guard.mark_side_effect_started();
                    hc.dispatch(strip_kernel_prefix(target), &payload)
                        .map(|()| format!("selected option {idx} on {target}"))
                } else {
                    dedupe_guard.abort_pre_send();
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::RejectedSessionNotFound,
                        Some("session_not_found"),
                        Some("target session not found"),
                        now_unix,
                    );
                };
                match res {
                    Ok(summary) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&summary),
                        now_unix,
                    ),
                    Err(err) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("select_option_failed"),
                        Some(&err),
                        now_unix,
                    ),
                }
            }
            SupervisorActionKind::Interrupt => {
                let res = if let Some((_tid, pty)) = self.resolve_pty_session(target) {
                    dedupe_guard.mark_side_effect_started();
                    pty.write_raw_input(b"\x03")
                        .map(|()| format!("interrupted {target}"))
                } else if let Some(cid) = self.resolve_mm_native_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    self.kernel_registry
                        .mm_native()
                        .interrupt_sync(&cid)
                        .map(|()| format!("interrupted {target}"))
                        .map_err(|e| e.to_string())
                } else if let Some(cid) = self.resolve_registry_kernel_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    let reg = Arc::clone(&self.kernel_registry);
                    Self::run_kernel_future(async move { reg.interrupt(&cid).await })
                        .map(|()| format!("interrupted {target}"))
                } else if let Some(hc) = self.resolve_hc_adapter_opt() {
                    dedupe_guard.mark_side_effect_started();
                    hc.interrupt(strip_kernel_prefix(target))
                        .map(|()| format!("interrupted {target}"))
                } else {
                    dedupe_guard.abort_pre_send();
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::RejectedSessionNotFound,
                        Some("session_not_found"),
                        Some("target session not found"),
                        now_unix,
                    );
                };
                match res {
                    Ok(summary) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&summary),
                        now_unix,
                    ),
                    Err(err) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("interrupt_failed"),
                        Some(&err),
                        now_unix,
                    ),
                }
            }
            SupervisorActionKind::Stop => {
                if let Some((_tid, pty)) = self.resolve_pty_session(target) {
                    dedupe_guard.mark_side_effect_started();
                    pty.stop_session();
                    self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&format!("stopped {target}")),
                        now_unix,
                    )
                } else if let Some(entry) = self.bg_commands.lock().ok().and_then(|mut m| {
                    m.remove(target)
                        .or_else(|| m.remove(strip_kernel_prefix(target)))
                }) {
                    dedupe_guard.mark_side_effect_started();
                    let _ = entry.cancel_tx.send(true);
                    self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&format!("stopped background command {target}")),
                        now_unix,
                    )
                } else if let Some(cid) = self.resolve_mm_native_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    match self.kernel_registry.mm_native().kill_sync(&cid, false) {
                        Ok(()) => {
                            if let Some(snap) = self.kernel_registry.mm_native().get_snapshot(&cid)
                            {
                                let _ = self.ipc_state.upsert_graph_node(
                                    mmmux_core::session_kernel::snapshot_to_node_record(
                                        self.kernel_registry.device_id(),
                                        &snap,
                                    ),
                                );
                            }
                            self.build_supervisor_receipt(
                                &dispatch,
                                SupervisorActionOutcome::Executed,
                                None,
                                Some(&format!("stopped {target}")),
                                now_unix,
                            )
                        }
                        Err(err) => self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::ExecutionFailed,
                            Some("stop_failed"),
                            Some(&err.to_string()),
                            now_unix,
                        ),
                    }
                } else if let Some(cid) = self.resolve_registry_kernel_id(target) {
                    dedupe_guard.mark_side_effect_started();
                    let reg = Arc::clone(&self.kernel_registry);
                    match Self::run_kernel_future(async move { reg.kill(&cid, false).await }) {
                        Ok(()) => self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::Executed,
                            None,
                            Some(&format!("stopped {target}")),
                            now_unix,
                        ),
                        Err(err) => self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::ExecutionFailed,
                            Some("stop_failed"),
                            Some(&err),
                            now_unix,
                        ),
                    }
                } else if let Some(hc) = self.resolve_hc_adapter_opt() {
                    dedupe_guard.mark_side_effect_started();
                    match hc.interrupt(strip_kernel_prefix(target)) {
                        Ok(()) => self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::Executed,
                            None,
                            Some(&format!("stopped {target}")),
                            now_unix,
                        ),
                        Err(err) => self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::ExecutionFailed,
                            Some("stop_failed"),
                            Some(&err),
                            now_unix,
                        ),
                    }
                } else {
                    dedupe_guard.abort_pre_send();
                    return self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::RejectedSessionNotFound,
                        Some("session_not_found"),
                        Some("target session not found"),
                        now_unix,
                    );
                }
            }
            SupervisorActionKind::Approve | SupervisorActionKind::Deny => {
                let approval_id = dispatch.approval_id.as_deref().unwrap_or("");
                let decision = if dispatch.action_kind == SupervisorActionKind::Approve {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::Deny
                };
                dedupe_guard.mark_side_effect_started();
                match self
                    .guard
                    .tier3
                    .submit_decision(approval_id, decision, now_unix)
                {
                    Ok(()) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::Executed,
                        None,
                        Some(&format!("approval {approval_id} resolved")),
                        now_unix,
                    ),
                    Err(err) if err.contains("expired") => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::RejectedExpired,
                        Some("approval_expired"),
                        Some(&err),
                        now_unix,
                    ),
                    Err(err) if err.contains("already decided") => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::DuplicateIgnored,
                        None,
                        Some("approval already decided"),
                        now_unix,
                    ),
                    Err(err) if err.contains("unknown approval_id") => {
                        dedupe_guard.abort_pre_send();
                        return self.build_supervisor_receipt(
                            &dispatch,
                            SupervisorActionOutcome::RejectedSessionNotFound,
                            Some("approval_not_found"),
                            Some(&err),
                            now_unix,
                        );
                    }
                    Err(err) => self.build_supervisor_receipt(
                        &dispatch,
                        SupervisorActionOutcome::ExecutionFailed,
                        Some("approval_decision_failed"),
                        Some(&err),
                        now_unix,
                    ),
                }
            }
            SupervisorActionKind::SetAutoContinue => {
                let enabled = dispatch.auto_continue.unwrap_or(false);
                dedupe_guard.mark_side_effect_started();
                if let Ok(mut map) = self.supervisor_auto_continue.lock() {
                    map.insert(target.to_owned(), enabled);
                }
                self.build_supervisor_receipt(
                    &dispatch,
                    SupervisorActionOutcome::Executed,
                    None,
                    Some(&format!("auto_continue={enabled} on {target}")),
                    now_unix,
                )
            }
        };

        dedupe_guard.complete(
            json!({
                "action_id": receipt.action_id,
                "outcome": format!("{:?}", receipt.outcome),
            }),
            now_unix,
        );
        receipt
    }
}

fn discover_hc_adapter(runtime: &HostV2Runtime) -> Result<HcCliAdapter, String> {
    if let Ok(g) = runtime.hc_bin_override.read()
        && let Some(ref explicit) = *g
    {
        return Ok(HcCliAdapter {
            binary: explicit.clone(),
        });
    }
    if cfg!(test) {
        return Err("hc disabled in unit tests unless hc_bin_override is set".to_owned());
    }
    HcCliAdapter::with_discovered()
}

fn hc_terminal_public_json(t: &HcTerminalInfo) -> Value {
    let redacted_where = HcCliAdapter::redacted_where(t.where_label.as_deref());
    let redacted_title = t
        .status_title
        .as_deref()
        .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
        .filter(|s| !s.is_empty());
    let redacted_msg = t
        .status_msg
        .as_deref()
        .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
        .filter(|s| !s.is_empty());
    json!({
        "address": t.address,
        "name": t.name,
        "agent": t.agent,
        "status": t.status,
        "status_app": t.status_app,
        "status_title": redacted_title,
        "status_msg": redacted_msg,
        "state": t.state,
        "turn": t.turn,
        "cwd": t.cwd,
        "where": redacted_where,
    })
}

fn local_hostname() -> String {
    #[cfg(unix)]
    {
        crate::cloud_client::hostname()
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "workstation".to_owned())
    }
}

pub(crate) fn derive_guard_mode(
    runtime: &HostV2Runtime,
    now_unix: u64,
    authorized_workspaces: &[PathBuf],
) -> (&'static str, bool) {
    let kill_switch = runtime.guard.kill_switch.is_engaged();
    let mode = if runtime.is_full_host_access_active(now_unix) {
        "full_access"
    } else if !authorized_workspaces.is_empty() {
        "sandbox"
    } else {
        "read_only"
    };
    (mode, kill_switch)
}

fn parse_string_list_arg(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn terminal_matches_targets(t: &HcTerminalInfo, targets: &[String]) -> bool {
    if targets.is_empty() {
        return true;
    }
    let short_addr = t.address.split_once('/').map(|(_, rest)| rest);
    targets.iter().any(|raw_q| {
        let q = raw_q
            .trim()
            .strip_prefix("hc:")
            .or_else(|| raw_q.trim().strip_prefix("task_"))
            .unwrap_or(raw_q.trim());
        t.address.eq_ignore_ascii_case(q)
            || short_addr.is_some_and(|s| s.eq_ignore_ascii_case(q))
            || t.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(q))
    })
}

fn terminal_matches_status_filter(t: &HcTerminalInfo, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    let mapped = match t.status.as_deref() {
        None if is_shell_agent(t.agent.as_deref()) => "idle",
        raw => HcCliAdapter::map_status(raw).0.as_str(),
    };
    filters.iter().any(|f| {
        t.status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(f))
            || mapped.eq_ignore_ascii_case(f)
    })
}

fn run_bounded_git_cmd(canonical_dir: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(canonical_dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let out = child.wait_with_output().ok()?;
                return Some(String::from_utf8_lossy(&out.stdout).into_owned());
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn authorize_git_cwd(
    cwd: &str,
    full_access: bool,
    authorized_workspaces: &[PathBuf],
) -> Result<PathBuf, &'static str> {
    let canonical = SensitivePathGuard::check_path(Path::new(cwd)).map_err(|_| "sensitive_path")?;
    if !full_access
        && !SensitivePathGuard::is_inside_authorized_roots(&canonical, authorized_workspaces)
    {
        return Err("unauthorized_workspace");
    }
    if !canonical.is_dir() {
        return Err("not_a_directory");
    }
    Ok(canonical)
}

fn collect_bounded_git_snapshot(
    cwd: &str,
    full_access: bool,
    authorized_workspaces: &[PathBuf],
) -> Value {
    let canonical = match authorize_git_cwd(cwd, full_access, authorized_workspaces) {
        Ok(path) => path,
        Err(reason) => return json!({ "ok": false, "reason": reason }),
    };
    let timeout = Duration::from_millis(500);
    let head = run_bounded_git_cmd(&canonical, &["rev-parse", "--short", "HEAD"], timeout)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let Some(raw_status) =
        run_bounded_git_cmd(&canonical, &["status", "--short", "--branch"], timeout)
    else {
        return json!({ "ok": false, "reason": "not_git_repo_or_timeout" });
    };
    let mut branch: Option<String> = None;
    let mut entry_lines: Vec<&str> = Vec::new();
    for line in raw_status.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            if branch.is_none() {
                branch = Some(rest.trim().to_owned());
            }
        } else if !line.trim().is_empty() {
            entry_lines.push(line);
        }
    }
    let dirty_count = entry_lines.len();
    let status_joined = entry_lines.join("\n");
    let status_short = mmmux_core::secret_redactor::redact_terminal_tail(&status_joined, 20, 1536);
    json!({
        "ok": true,
        "head": head,
        "branch": branch,
        "dirty_count": dirty_count,
        "status_short": status_short,
    })
}

fn collect_compact_git_done_tag(
    cwd: &str,
    full_access: bool,
    authorized_workspaces: &[PathBuf],
) -> Option<String> {
    let canonical = authorize_git_cwd(cwd, full_access, authorized_workspaces).ok()?;
    let timeout = Duration::from_millis(500);
    let head = run_bounded_git_cmd(&canonical, &["rev-parse", "--short", "HEAD"], timeout)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    let dirty_count = run_bounded_git_cmd(&canonical, &["status", "--short"], timeout)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count());
    match dirty_count {
        Some(0) => Some(format!("HEAD {head} (clean)")),
        Some(n) => Some(format!("HEAD {head} ({n} changed)")),
        None => Some(format!("HEAD {head}")),
    }
}

fn compose_hc_transition_summary(
    status: mmmux_proto::orchestration::TaskExecutionStatus,
    t: &HcTerminalInfo,
    tail_snippet: Option<&str>,
    git_tag: Option<&str>,
) -> String {
    use mmmux_proto::orchestration::TaskExecutionStatus;

    let msg = t
        .status_msg
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = t
        .status_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let where_clean = HcCliAdapter::redacted_where(t.where_label.as_deref());
    let where_ref = where_clean
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let raw = match status {
        TaskExecutionStatus::Blocked => {
            let detail = msg
                .or(tail_snippet)
                .or(title)
                .or(where_ref)
                .unwrap_or("blocked");
            if let Some(t_title) = title
                && t_title.chars().count() <= 60
                && !detail.contains(t_title)
            {
                format!("{t_title}: {detail}")
            } else {
                detail.to_owned()
            }
        }
        TaskExecutionStatus::Done => msg
            .or(git_tag)
            .or(tail_snippet)
            .or(title)
            .or(where_ref)
            .unwrap_or("done")
            .to_owned(),
        TaskExecutionStatus::Failed => msg
            .or(tail_snippet)
            .or(title)
            .or(where_ref)
            .unwrap_or("failed")
            .to_owned(),
        _ => where_ref
            .or(t.status.as_deref())
            .unwrap_or(status.as_str())
            .to_owned(),
    };
    mmmux_core::secret_redactor::redact_and_truncate_summary(&raw).0
}

fn resolve_hc_terminal_address(snap: &[HcTerminalInfo], query: &str) -> Option<String> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    snap.iter()
        .find(|t| t.address.eq_ignore_ascii_case(q))
        .or_else(|| {
            snap.iter()
                .find(|t| t.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(q)))
        })
        .map(|t| t.address.clone())
}

fn is_shell_agent(agent: Option<&str>) -> bool {
    matches!(agent, Some("zsh" | "bash" | "sh" | "fish" | "nu"))
}

fn shorten_workspace_display(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/');
        if !home.is_empty() && trimmed == home {
            return "~".to_owned();
        }
        if !home.is_empty()
            && let Some(rest) = trimmed.strip_prefix(home)
            && rest.starts_with('/')
        {
            let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() <= 3 {
                return format!("~{rest}");
            }
            return format!("~/.../{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
        }
    }
    if trimmed == "/private/tmp" {
        return "/tmp".to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("/private/tmp/") {
        return format!("/tmp/{rest}");
    }
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() <= 3 {
        return trimmed.to_owned();
    }
    format!(".../{}/{}", segs[segs.len() - 2], segs[segs.len() - 1])
}

fn find_bin_in_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local_cand = std::path::Path::new(&home).join(".local/bin").join(name);
        if local_cand.is_file() {
            return Some(local_cand.to_string_lossy().into_owned());
        }
    }
    let hb = std::path::Path::new("/opt/homebrew/bin").join(name);
    if hb.is_file() {
        return Some(hb.to_string_lossy().into_owned());
    }
    None
}

type RuntimeProbeEntry = (&'static str, &'static str, bool, Option<String>);

fn probe_cached_runtime_bins() -> Vec<RuntimeProbeEntry> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<(u64, Vec<RuntimeProbeEntry>)>> =
        std::sync::OnceLock::new();
    let now = unix_now();
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new((0, Vec::new())));
    if let Ok(guard) = lock.lock()
        && now.saturating_sub(guard.0) < 60
        && !guard.1.is_empty()
    {
        return guard.1.clone();
    }
    let specs: [(&str, &str, &str); 6] = [
        ("hc", "channel", "--version"),
        ("rex", "channel", "--version"),
        ("tmux", "channel", "-V"),
        ("codex", "agent", "--version"),
        ("claude", "agent", "--version"),
        ("agy", "agent", "--version"),
    ];
    let mut probed = Vec::with_capacity(specs.len());
    for (id, kind, ver_arg) in specs {
        let bin = find_bin_in_path(id);
        let installed = bin.is_some();
        let version = bin.and_then(|path| {
            std::process::Command::new(path)
                .arg(ver_arg)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                    if s.is_empty() {
                        None
                    } else {
                        Some(s.lines().next().unwrap_or("").chars().take(48).collect())
                    }
                })
        });
        probed.push((id, kind, installed, version));
    }
    if let Ok(mut guard) = lock.lock() {
        *guard = (now, probed.clone());
    }
    probed
}

fn inventory_session_state_priority(state: &str) -> u8 {
    match state {
        "blocked" => 0,
        "working" => 1,
        "idle" => 2,
        "done" => 3,
        _ => 4,
    }
}

fn map_kernel_exec_status_to_inventory_state(
    lifecycle_state: &str,
    exec_status: &str,
) -> &'static str {
    let converged =
        mmmux_core::session_kernel::converge_ended_exec_status(lifecycle_state, exec_status);
    match converged.as_str() {
        "blocked" | "needs_input" | "waiting_approval" | "failed" | "error" => "blocked",
        "working" | "running" | "active" => "working",
        "done" | "completed" | "exited" => "done",
        _ => "idle",
    }
}

fn session_cwd_allowed_for_inventory(
    cwd: Option<&str>,
    full_access: bool,
    authorized_workspaces: &[PathBuf],
) -> bool {
    if full_access {
        return true;
    }
    let Some(raw) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Ok(canonical) = SensitivePathGuard::check_path(Path::new(raw)) else {
        return false;
    };
    SensitivePathGuard::is_inside_authorized_roots(&canonical, authorized_workspaces)
}

pub async fn collect_device_inventory_uplift(
    runtime: &Arc<HostV2Runtime>,
    transport: &str,
) -> mmmux_proto::orchestration::DeviceInventoryUpliftV2 {
    use mmmux_core::session_kernel::{CanonicalSessionId, KernelHealth, KernelKind};
    use mmmux_proto::orchestration::{
        DeviceInventoryUpliftV2, MAX_INVENTORY_COMMUNICATION_EDGES, MAX_INVENTORY_SESSIONS,
        MAX_INVENTORY_WORKSPACES, RuntimeInventoryItem, SessionCommunicationEdge,
        SupervisorSessionSnapshot, TaskExecutionStatus, WorkspaceInventoryItem,
    };

    let now = unix_now();
    let full_access =
        runtime.is_full_host_access_active(now) || runtime.guard.is_local_full_access();
    let authorized_roots: Vec<PathBuf> = runtime
        .guard
        .authorized_workspaces
        .lock()
        .map(|list| list.clone())
        .unwrap_or_default();

    let workspaces: Vec<WorkspaceInventoryItem> = authorized_roots
        .iter()
        .take(MAX_INVENTORY_WORKSPACES)
        .map(|p| {
            let raw = p.to_string_lossy().into_owned();
            let (_, path_hash) = mmmux_core::secret_redactor::redact_and_truncate_summary(&raw);
            WorkspaceInventoryItem {
                display_name: shorten_workspace_display(p),
                path_hash,
                mode: "read_write".to_owned(),
                generation: 1,
            }
        })
        .collect();

    let rt_blocking = Arc::clone(runtime);
    let (hc_ok, hc_terminals, probed) = tokio::task::spawn_blocking(move || {
        let (hc_ok, hc_terminals) = match discover_hc_adapter(&rt_blocking) {
            Ok(hc) => match hc.ls_json() {
                Ok(snap) => (true, snap.terminals),
                Err(_) => (false, Vec::new()),
            },
            Err(_) => (false, Vec::new()),
        };
        let probed = probe_cached_runtime_bins();
        (hc_ok, hc_terminals, probed)
    })
    .await
    .unwrap_or_else(|_| (false, Vec::new(), Vec::new()));

    let (health_matrix, kernel_sessions) = tokio::join!(
        runtime.kernel_registry.kernel_health_matrix(),
        runtime.kernel_registry.list_all_sessions(),
    );

    let health_by_kernel: std::collections::HashMap<KernelKind, KernelHealth> =
        health_matrix.into_iter().map(|h| (h.kernel, h)).collect();

    let mut active_kernel_counts: std::collections::HashMap<KernelKind, u32> =
        std::collections::HashMap::new();
    let mut active_non_hc_sessions = Vec::new();
    let mut fallback_hc_sessions = Vec::new();

    for snap in kernel_sessions {
        if matches!(snap.lifecycle_state.as_str(), "ended" | "destroyed") {
            continue;
        }
        if !session_cwd_allowed_for_inventory(snap.cwd.as_deref(), full_access, &authorized_roots) {
            continue;
        }
        *active_kernel_counts.entry(snap.kernel).or_insert(0) += 1;
        if snap.kernel == KernelKind::HerdrCore {
            if !hc_ok {
                fallback_hc_sessions.push(snap);
            }
        } else {
            active_non_hc_sessions.push(snap);
        }
    }

    let hc_pane_count = if hc_ok {
        hc_terminals.len() as u32
    } else {
        active_kernel_counts
            .get(&KernelKind::HerdrCore)
            .copied()
            .unwrap_or(0)
    };
    let rex_pane_count = active_kernel_counts
        .get(&KernelKind::Rex)
        .copied()
        .unwrap_or(0);
    let tmux_pane_count = active_kernel_counts
        .get(&KernelKind::Tmux)
        .copied()
        .unwrap_or(0);
    let mm_native_pane_count = active_kernel_counts
        .get(&KernelKind::MmNative)
        .copied()
        .unwrap_or(0);

    let mut runtimes: Vec<RuntimeInventoryItem> = Vec::with_capacity(probed.len() + 1);
    let mut inserted_mm_native = false;

    for (id, kind, installed, version) in probed {
        let item = match id {
            "hc" => {
                let health = health_by_kernel.get(&KernelKind::HerdrCore);
                let available = health.is_some_and(|h| h.available);
                RuntimeInventoryItem {
                    runtime_id: id.to_owned(),
                    kind: kind.to_owned(),
                    installed: installed || hc_ok || available,
                    running: hc_ok || available,
                    version: health.and_then(|h| h.version.clone()).or(version),
                    active_panes: hc_pane_count,
                }
            }
            "rex" => {
                let health = health_by_kernel.get(&KernelKind::Rex);
                let available = health.is_some_and(|h| h.available);
                RuntimeInventoryItem {
                    runtime_id: id.to_owned(),
                    kind: kind.to_owned(),
                    installed: installed || available,
                    running: available,
                    version: health.and_then(|h| h.version.clone()).or(version),
                    active_panes: rex_pane_count,
                }
            }
            "tmux" => {
                let health = health_by_kernel.get(&KernelKind::Tmux);
                let available = health.is_some_and(|h| h.available);
                RuntimeInventoryItem {
                    runtime_id: id.to_owned(),
                    kind: kind.to_owned(),
                    installed: installed || available,
                    running: available,
                    version: health.and_then(|h| h.version.clone()).or(version),
                    active_panes: tmux_pane_count,
                }
            }
            _ => RuntimeInventoryItem {
                runtime_id: id.to_owned(),
                kind: kind.to_owned(),
                installed,
                running: false,
                version,
                active_panes: 0,
            },
        };
        runtimes.push(item);
        if id == "tmux" && !inserted_mm_native {
            let mm_health = health_by_kernel.get(&KernelKind::MmNative);
            runtimes.push(RuntimeInventoryItem {
                runtime_id: KernelKind::MmNative.as_str().to_owned(),
                kind: "channel".to_owned(),
                installed: true,
                running: mm_health.is_none_or(|h| h.available),
                version: mm_health
                    .and_then(|h| h.version.clone())
                    .or_else(|| Some(env!("CARGO_PKG_VERSION").to_owned())),
                active_panes: mm_native_pane_count,
            });
            inserted_mm_native = true;
        }
    }
    if !inserted_mm_native {
        let mm_health = health_by_kernel.get(&KernelKind::MmNative);
        runtimes.push(RuntimeInventoryItem {
            runtime_id: KernelKind::MmNative.as_str().to_owned(),
            kind: "channel".to_owned(),
            installed: true,
            running: mm_health.is_none_or(|h| h.available),
            version: mm_health
                .and_then(|h| h.version.clone())
                .or_else(|| Some(env!("CARGO_PKG_VERSION").to_owned())),
            active_panes: mm_native_pane_count,
        });
    }

    let mut seen_panes = std::collections::HashSet::new();
    let mut sessions: Vec<SupervisorSessionSnapshot> = Vec::new();

    for t in hc_terminals {
        if !session_cwd_allowed_for_inventory(t.cwd.as_deref(), full_access, &authorized_roots) {
            continue;
        }
        if !seen_panes.insert(t.address.clone()) {
            continue;
        }
        let (mapped, _) = HcCliAdapter::map_status(t.status.as_deref());
        let state = match mapped {
            TaskExecutionStatus::Blocked | TaskExecutionStatus::Failed => "blocked",
            TaskExecutionStatus::Done => "done",
            TaskExecutionStatus::Idle => "idle",
            TaskExecutionStatus::Working => "working",
        };
        let title = t
            .name
            .as_deref()
            .or(t.status_title.as_deref())
            .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
            .filter(|s| !s.is_empty());
        let summary = t
            .where_label
            .as_deref()
            .or(t.status_msg.as_deref())
            .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
            .filter(|s| !s.is_empty());
        sessions.push(SupervisorSessionSnapshot {
            pane_id: t.address,
            title,
            agent: t.agent,
            backend: "hc".to_owned(),
            state: state.to_owned(),
            turn: t.turn,
            summary,
            updated_at_unix: now,
            communicates_with: Vec::new(),
        });
    }

    for snap in fallback_hc_sessions
        .into_iter()
        .chain(active_non_hc_sessions)
    {
        let pane_id = snap.session_id.as_str().to_owned();
        if !seen_panes.insert(pane_id.clone()) {
            continue;
        }
        let state =
            map_kernel_exec_status_to_inventory_state(&snap.lifecycle_state, &snap.exec_status);
        let title = snap
            .title
            .as_deref()
            .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
            .filter(|s| !s.is_empty());
        let summary = snap
            .compact_summary
            .as_deref()
            .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
            .filter(|s| !s.is_empty());
        let updated_at_unix = if snap.updated_at_ms > 0 {
            snap.updated_at_ms / 1000
        } else {
            now
        };
        sessions.push(SupervisorSessionSnapshot {
            pane_id,
            title,
            agent: snap.agent_kind,
            backend: snap.kernel.as_str().to_owned(),
            state: state.to_owned(),
            turn: None,
            summary,
            updated_at_unix,
            communicates_with: Vec::new(),
        });
    }

    // Prioritize blocked and working sessions before capping at MAX_INVENTORY_SESSIONS.
    sessions.sort_by(|a, b| {
        inventory_session_state_priority(&a.state)
            .cmp(&inventory_session_state_priority(&b.state))
            .then_with(|| b.updated_at_unix.cmp(&a.updated_at_unix))
            .then_with(|| a.pane_id.cmp(&b.pane_id))
    });
    sessions.truncate(MAX_INVENTORY_SESSIONS);

    let session_indices: std::collections::HashMap<_, _> = sessions
        .iter()
        .enumerate()
        .filter_map(|(index, session)| {
            // HC CLI inventory preserves native addresses, which can contain a colon.
            let id = if session.backend == "hc" {
                let native_id = session
                    .pane_id
                    .strip_prefix("hc:")
                    .unwrap_or(&session.pane_id);
                CanonicalSessionId::new(KernelKind::HerdrCore, native_id)
            } else {
                CanonicalSessionId::parse(&session.pane_id)
            }
            .ok()?;
            Some((id.to_string(), index))
        })
        .collect();
    // Reserve space for the rest of the inventory in the relay's bounded frame.
    let mut edge_bytes_left = mmmux_proto::frames::MAX_FRAME_BYTES / 2;
    for edge in runtime
        .ipc_state
        .session_communication_edges()
        .unwrap_or_default()
    {
        use mmmux_core::event_ledger::SessionNodeKind;
        if edge.from_node_kind != SessionNodeKind::Session
            || edge.to_node_kind != SessionNodeKind::Session
        {
            continue;
        }
        let (Some(&from_index), Some(&to_index)) = (
            session_indices.get(&edge.from_node_id),
            session_indices.get(&edge.to_node_id),
        ) else {
            continue;
        };
        let Some(metadata) = edge
            .metadata_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        else {
            continue;
        };
        let Some(msg_count) = metadata["msg_count"].as_u64().filter(|count| *count > 0) else {
            continue;
        };
        let relation = SessionCommunicationEdge {
            from_session_id: edge.from_node_id,
            to_session_id: edge.to_node_id,
            msg_count,
            last_msg_at_ms: metadata["last_msg_at_ms"]
                .as_u64()
                .unwrap_or(edge.last_active_at_ms),
            char_len: metadata["char_len"].as_u64(),
        };
        let Ok(encoded) = serde_json::to_vec(&relation) else {
            continue;
        };
        let edge_bytes = encoded.len() + 1;
        for index in std::iter::once(from_index).chain((from_index != to_index).then_some(to_index))
        {
            let relations = &mut sessions[index].communicates_with;
            if relations.len() < MAX_INVENTORY_COMMUNICATION_EDGES && edge_bytes <= edge_bytes_left
            {
                relations.push(relation.clone());
                edge_bytes_left -= edge_bytes;
            }
        }
    }

    DeviceInventoryUpliftV2 {
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
        transport: transport.to_owned(),
        relay_rtt_ms: runtime.ipc_state.relay_rtt_ms(),
        full_access_enabled: runtime.guard.is_local_full_access(),
        workspaces,
        runtimes,
        sessions,
    }
}

fn refresh_hc_transitions(runtime: &HostV2Runtime, hc: &HcCliAdapter) -> Vec<Value> {
    use mmmux_proto::orchestration::{TaskChannelKind, TaskExecutionStatus};

    const MAX_ENRICH_PER_TICK: usize = 8;

    let Ok(snap) = hc.ls_json() else {
        return Vec::new();
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let hostname = local_hostname();
    let full_access = runtime.is_full_host_access_active(unix_now());
    let authorized_workspaces = runtime
        .guard
        .authorized_workspaces
        .lock()
        .map(|roots| roots.clone())
        .unwrap_or_default();

    // Peek prior statuses without holding `hc_monitor` lock across subprocess calls.
    let prev_statuses: Vec<Option<TaskExecutionStatus>> = match runtime.hc_monitor.lock() {
        Ok(mon) => snap
            .terminals
            .iter()
            .map(|t| mon.last_status(TaskChannelKind::Hc, &t.address))
            .collect(),
        Err(_) => return Vec::new(),
    };

    let mut emitted = Vec::with_capacity(snap.terminals.len());
    let mut prepared: Vec<(
        HcTerminalInfo,
        TaskExecutionStatus,
        mmmux_proto::orchestration::StatusConfidence,
        String,
    )> = Vec::with_capacity(snap.terminals.len());
    let mut enriched_count = 0usize;

    for (raw_term, prev_status) in snap.terminals.iter().zip(prev_statuses) {
        let mut t = raw_term.clone();
        let (status, confidence) = HcCliAdapter::map_status(t.status.as_deref());
        // Turn zero is the agent's startup handshake. Keep the synthetic
        // dispatch fence active until HC reports the first real turn.
        if t.turn == Some(0)
            && !is_shell_agent(t.agent.as_deref())
            && matches!(
                status,
                TaskExecutionStatus::Working
                    | TaskExecutionStatus::Idle
                    | TaskExecutionStatus::Done
            )
        {
            emitted.push(hc_terminal_public_json(&t));
            continue;
        }
        let is_working_to_idle_done = prev_status == Some(TaskExecutionStatus::Working)
            && status == TaskExecutionStatus::Idle
            && !is_shell_agent(t.agent.as_deref());
        let is_summary_transition = (matches!(
            status,
            TaskExecutionStatus::Blocked | TaskExecutionStatus::Done | TaskExecutionStatus::Failed
        ) && prev_status != Some(status))
            || is_working_to_idle_done;

        let mut tail_snippet: Option<String> = None;
        let mut git_tag: Option<String> = None;

        if is_summary_transition && enriched_count < MAX_ENRICH_PER_TICK {
            enriched_count += 1;
            if let Ok(detail) = hc.get_json(&t.address) {
                t.merge_detail(detail);
            }
            let has_msg = t
                .status_msg
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if status == TaskExecutionStatus::Done && !has_msg {
                let (topology, _) = t.topology_info(&hostname, &snap.machines);
                if topology == "local"
                    && let Some(cwd) = t.cwd.as_deref()
                {
                    git_tag =
                        collect_compact_git_done_tag(cwd, full_access, &authorized_workspaces);
                }
            }
            let need_tail = match status {
                TaskExecutionStatus::Blocked => !has_msg,
                TaskExecutionStatus::Done => !has_msg && git_tag.is_none(),
                TaskExecutionStatus::Failed => !has_msg,
                TaskExecutionStatus::Idle if is_working_to_idle_done => !has_msg,
                _ => false,
            };
            if need_tail && let Ok(raw_tail) = hc.read_tail(&t.address, 120) {
                tail_snippet =
                    mmmux_core::secret_redactor::extract_meaningful_tail_snippet(&raw_tail);
            }
        }

        let summary_status = if is_working_to_idle_done {
            TaskExecutionStatus::Done
        } else {
            status
        };
        let summary = compose_hc_transition_summary(
            summary_status,
            &t,
            tail_snippet.as_deref(),
            git_tag.as_deref(),
        );
        emitted.push(hc_terminal_public_json(&t));
        prepared.push((t, status, confidence, summary));
    }

    if let Ok(mut mon) = runtime.hc_monitor.lock() {
        for (t, status, confidence, summary) in &prepared {
            let sample = mmmux_core::channel_adapter::ChannelSample {
                task_id: format!("hc:{}", t.address),
                parent_session: t.parent.clone(),
                turn_id: t.turn.filter(|n| *n > 0).map(|n| format!("turn_{n}")),
                dispatch_id: None,
                status: *status,
                confidence: *confidence,
                foreground_is_shell: is_shell_agent(t.agent.as_deref()),
                prompt_visible: matches!(t.status.as_deref(), Some("idle" | "done")),
                last_activity_ms: now_ms,
                session_file_mtime_ms: None,
                raw_summary: Some(summary.clone()),
            };
            let event_id = mmmux_core::event_ledger::generate_uuid_v7(now_ms);
            if let Some(ev) =
                mon.observe(TaskChannelKind::Hc, &t.address, &sample, now_ms, event_id)
            {
                let _ = runtime.ipc_state.publish_local_task_event(ev);
            }
        }
    }
    emitted
}

pub(crate) fn spawn_task_transition_sampler(
    rt_hc: Arc<HostV2Runtime>,
    mut hc_alive: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(2),
        );
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                changed = hc_alive.changed() => {
                    if changed.is_err() || !*hc_alive.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    if !*hc_alive.borrow() {
                        break;
                    }
                    if rt_hc.guard.kill_switch.is_engaged() {
                        continue;
                    }
                    if let Ok(hc) = discover_hc_adapter(&rt_hc) {
                        let rt_bg = Arc::clone(&rt_hc);
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = refresh_hc_transitions(&rt_bg, &hc);
                        })
                        .await;
                    }
                    refresh_kernel_transitions(&rt_hc).await;
                }
            }
        }
    })
}

fn execute_mmmux_skill_tool(req_id: Value, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("read")
        .trim();
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let manifest: Value =
        serde_json::from_str(EMBEDDED_SKILL_MANIFEST).unwrap_or_else(|_| json!({}));
    let refs = [
        "references/bootstrap-and-self-optimization.md",
        "references/delegation-policy-templates.md",
        "references/middleware-backends.md",
        "references/orchestration-protocol.md",
        "references/upper-clients-and-mcp.md",
    ];
    if action == "list" || action == "manifest" {
        return json!({
            "content": [{ "type": "text", "text": EMBEDDED_SKILL_MANIFEST }],
            "structuredContent": {
                "skill": "mmmux",
                "manifest": manifest,
                "references": refs,
            }
        });
    }
    let _is_load_or_read = matches!(action, "load" | "read");
    let (file_name, body) = match name {
        None | Some("SKILL.md") | Some("mmmux") => ("SKILL.md", EMBEDDED_SKILL_MD),
        Some("manifest.json") => ("manifest.json", EMBEDDED_SKILL_MANIFEST),
        Some("references/bootstrap-and-self-optimization.md")
        | Some("bootstrap-and-self-optimization") => (
            "references/bootstrap-and-self-optimization.md",
            EMBEDDED_SKILL_REF_BOOTSTRAP,
        ),
        Some("references/middleware-backends.md") | Some("middleware-backends") => (
            "references/middleware-backends.md",
            EMBEDDED_SKILL_REF_BACKENDS,
        ),
        Some("references/orchestration-protocol.md") | Some("orchestration-protocol") => (
            "references/orchestration-protocol.md",
            EMBEDDED_SKILL_REF_PROTOCOL,
        ),
        Some("references/upper-clients-and-mcp.md") | Some("upper-clients-and-mcp") => (
            "references/upper-clients-and-mcp.md",
            EMBEDDED_SKILL_REF_CLIENTS,
        ),
        Some("references/delegation-policy-templates.md") | Some("delegation-policy-templates") => {
            (
                "references/delegation-policy-templates.md",
                EMBEDDED_SKILL_REF_DELEGATION,
            )
        }
        Some(other) => {
            return mcp_tool_error(
                req_id,
                "skill_not_found",
                format!(
                    "unknown mmmux_skill asset '{other}'; available: SKILL.md, manifest.json, {}",
                    refs.join(", ")
                ),
            );
        }
    };
    json!({
        "content": [{ "type": "text", "text": body }],
        "structuredContent": {
            "skill": "mmmux",
            "file": file_name,
            "manifest": manifest,
            "references": refs,
            "content": body,
        }
    })
}

fn execute_mmmux_methods_tool() -> Value {
    let methods = json!([
        { "method": "mmmux.terminals.list", "params": {}, "description": "List live direct and hc_remote terminals and machines (prefer composite mmmux_inspect first)." },
        { "method": "mmmux.terminals.get", "params": { "terminal": "string" }, "description": "Get live status of one hc terminal by address or \"<machine>/<pane>\"." },
        { "method": "mmmux.terminals.read", "params": { "terminal": "string", "lines": "number?" }, "description": "Read ANSI-stripped recent terminal output tail (use \"<machine>/<pane>\" for hc_remote)." },
        { "method": "mmmux.terminals.send", "params": { "terminal": "string", "text": "string" }, "description": "Send prompt/input to a terminal (use \"<machine>/<pane>\" for hc_remote)." },
        { "method": "mmmux.terminals.interrupt", "params": { "terminal": "string" }, "description": "Interrupt active run in a terminal." },
        { "method": "mmmux.agent.task.dispatch", "params": { "target": "string?", "agent": "string?", "instruction": "string" }, "description": "Dispatch task instruction to a local or hc_remote (target=\"<machine>/<pane>\") agent, then wait via task_wait." },
        { "method": "mmmux.agent.task.status", "params": { "task_id": "string?", "terminal": "string?" }, "description": "Inspect task or agent terminal status." },
        { "method": "mmmux.agent.task.reply", "params": { "task_id": "string?", "target": "string?", "message": "string" }, "description": "Reply to a blocked or waiting agent (use target=\"<machine>/<pane>\" for hc_remote)." },
        { "method": mmmux_core::ipc::SESSIONS_TELL_METHOD, "params": { "target": "string", "message": "string", "from_session_id": "string?", "reply_to": "string?", "wait_ms": "number?" }, "description": "Send a structured message to a session in any kernel and optionally wait for its next completion or block." },
        { "method": "mmmux.agent.task.stop", "params": { "task_id": "string?", "target": "string?" }, "description": "Interrupt/stop an agent task." }
    ]);
    json!({
        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&methods).unwrap_or_default() }],
        "structuredContent": { "methods": methods }
    })
}

fn configured_default_spawn_kernel() -> Option<mmmux_core::session_kernel::KernelKind> {
    let dir = default_mmmux_config_dir().ok()?;
    let raw = std::fs::read_to_string(dir.join("config.toml")).ok()?;
    let mut in_runtime = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_runtime = trimmed == "[runtime]";
            continue;
        }
        if !in_runtime {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == "default_spawn_kernel"
        {
            let clean = v.trim().trim_matches('"').trim_matches('\'');
            if clean.eq_ignore_ascii_case("auto") || clean.is_empty() {
                return None;
            }
            return mmmux_core::session_kernel::KernelKind::parse(clean);
        }
    }
    None
}

fn kernel_to_task_channel(
    kernel: mmmux_core::session_kernel::KernelKind,
) -> mmmux_proto::orchestration::TaskChannelKind {
    use mmmux_core::session_kernel::KernelKind;
    use mmmux_proto::orchestration::TaskChannelKind;
    match kernel {
        KernelKind::HerdrCore => TaskChannelKind::Hc,
        KernelKind::Rex => TaskChannelKind::Rex,
        KernelKind::Tmux => TaskChannelKind::Tmux,
        KernelKind::MmNative => TaskChannelKind::MmNative,
    }
}

fn sanitize_caller_node_id(
    raw: Option<&str>,
) -> (String, mmmux_core::event_ledger::SessionNodeKind) {
    use mmmux_core::event_ledger::SessionNodeKind;
    if let Some(caller) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let clean: String = caller
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
            .take(64)
            .collect();
        if !clean.is_empty() {
            return (format!("mcp:{clean}"), SessionNodeKind::OnlineBot);
        }
    }
    ("mcp:local_stdio".to_owned(), SessionNodeKind::LocalBot)
}

fn record_controlled_by_edge(
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
    target_session_id: &str,
) {
    use mmmux_core::event_ledger::{
        SessionEdgeKind, SessionEdgeRecord, SessionNodeKind, generate_uuid_v7,
    };
    let (from_node_id, from_node_kind) = sanitize_caller_node_id(caller_principal);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let edge = SessionEdgeRecord {
        edge_id: generate_uuid_v7(now_ms),
        from_node_id,
        from_node_kind,
        to_node_id: target_session_id.to_owned(),
        to_node_kind: SessionNodeKind::Session,
        edge_kind: SessionEdgeKind::ControlledBy,
        metadata_json: Some(json!({ "source": "mcp" }).to_string()),
        created_at_ms: now_ms,
        last_active_at_ms: now_ms,
    };
    let _ = runtime.ipc_state.upsert_graph_edge(edge);
}

fn record_spawned_by_edge(
    runtime: &HostV2Runtime,
    parent_session_id: &str,
    child_session_id: &str,
    source: &str,
) {
    use mmmux_core::event_ledger::{
        SessionEdgeKind, SessionEdgeRecord, SessionNodeKind, generate_uuid_v7,
    };
    let parent = parent_session_id.trim();
    let child = child_session_id.trim();
    if parent.is_empty() || child.is_empty() || parent == child {
        return;
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let edge = SessionEdgeRecord {
        edge_id: generate_uuid_v7(now_ms),
        from_node_id: parent.to_owned(),
        from_node_kind: SessionNodeKind::Session,
        to_node_id: child.to_owned(),
        to_node_kind: SessionNodeKind::Session,
        edge_kind: SessionEdgeKind::SpawnedBy,
        metadata_json: Some(json!({ "source": source }).to_string()),
        created_at_ms: now_ms,
        last_active_at_ms: now_ms,
    };
    let _ = runtime.ipc_state.upsert_graph_edge(edge);
}

fn sync_snapshot_to_ipc_graph(
    runtime: &HostV2Runtime,
    snap: &mmmux_core::session_kernel::KernelSessionSnapshot,
) {
    let dev_id = runtime.local_device_id.as_deref().unwrap_or("dev_local");
    let node = mmmux_core::session_kernel::snapshot_to_node_record(dev_id, snap);
    let _ = runtime.ipc_state.upsert_graph_node(node);
    if let Some(ref parent) = snap.parent_session_id {
        let source = if snap.provenance == "discovered" {
            "hc_discovered"
        } else {
            "mcp"
        };
        record_spawned_by_edge(runtime, parent.as_str(), snap.session_id.as_str(), source);
    }
}

fn resolve_parent_session_id(
    args: &Value,
) -> Option<mmmux_core::session_kernel::CanonicalSessionId> {
    use mmmux_core::session_kernel::CanonicalSessionId;
    let explicit = args
        .get("parent_session_id")
        .or_else(|| args.get("_caller_parent_session"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(raw) = explicit {
        return CanonicalSessionId::parse(raw).ok();
    }
    for var in [
        mmmux_core::session_kernel::ENV_SESSION_ID,
        mmmux_core::session_kernel::ENV_PARENT_SESSION_ID,
        "HC_TERMINAL",
        "HC_TERMINAL_ID",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("mmmux")
                && let Ok(sid) = CanonicalSessionId::parse(trimmed)
            {
                return Some(sid);
            }
        }
    }
    None
}

fn normalize_agent_kind(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "auto" {
        return None;
    }
    if lower.contains("codex") {
        return Some("codex".to_owned());
    }
    if lower.contains("claude") {
        return Some("claude".to_owned());
    }
    if lower == "agy" || lower.contains("antigravity") {
        return Some("agy".to_owned());
    }
    if lower == "pi" || lower.starts_with("pi-") || lower.ends_with("/pi") {
        return Some("pi".to_owned());
    }
    if lower.contains("opencode") {
        return Some("opencode".to_owned());
    }
    if matches!(
        lower.as_str(),
        "sh" | "/bin/sh" | "bash" | "/bin/bash" | "zsh" | "/bin/zsh" | "fish" | "shell"
    ) {
        return Some("shell".to_owned());
    }
    Some(lower)
}

fn detect_agent_kind(
    explicit_agent: Option<&str>,
    command: &[String],
    title: Option<&str>,
) -> Option<String> {
    if let Some(kind) = explicit_agent.and_then(normalize_agent_kind) {
        return Some(kind);
    }
    if let Some(first) = command.first() {
        let base = Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first);
        if let Some(kind) = normalize_agent_kind(base) {
            return Some(kind);
        }
    }
    title.and_then(normalize_agent_kind)
}

fn resolve_agent_spawn_command(
    agent: &str,
    custom_command: Option<Vec<String>>,
) -> (Vec<String>, Option<String>) {
    if let Some(cmd) = custom_command.filter(|v| !v.is_empty()) {
        let kind = detect_agent_kind(Some(agent), &cmd, None);
        return (cmd, kind);
    }
    let kind = normalize_agent_kind(agent).unwrap_or_else(|| "shell".to_owned());
    let cmd = match kind.as_str() {
        "codex" => vec!["codex".to_owned()],
        "claude" => vec!["claude".to_owned()],
        "agy" => vec!["agy".to_owned()],
        "pi" => vec!["pi".to_owned()],
        "opencode" => vec!["opencode".to_owned()],
        "shell" => vec!["/bin/sh".to_owned()],
        other => vec![other.to_owned()],
    };
    (cmd, Some(kind))
}

const HC_LIST_CACHE_TTL: Duration = Duration::from_secs(2);

fn hc_ls_cached(
    runtime: &HostV2Runtime,
    hc: &HcCliAdapter,
) -> Result<mmmux_core::channel_adapter::HcLsSnapshot, String> {
    if let Ok(g) = runtime.hc_list_cache.lock()
        && let Some((ts, cached)) = g.as_ref()
        && ts.elapsed() < HC_LIST_CACHE_TTL
    {
        return Ok(cached.clone());
    }
    let snap = hc.ls_json()?;
    if let Ok(mut g) = runtime.hc_list_cache.lock() {
        *g = Some((std::time::Instant::now(), snap.clone()));
    }
    Ok(snap)
}

fn looks_like_explicit_hc_terminal_id(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if let Some((machine, pane)) = s.split_once('/') {
        return !machine.trim().is_empty()
            && !pane.trim().is_empty()
            && !machine.contains(char::is_whitespace)
            && !pane.contains(char::is_whitespace);
    }
    let mut chars = s.chars();
    matches!(chars.next(), Some('t'))
        && s.len() >= 2
        && s.len() <= 16
        && chars.all(|c| c.is_ascii_alphanumeric())
}

fn map_kernel_exec_status(
    lifecycle_state: &str,
    exec_status: &str,
) -> mmmux_proto::orchestration::TaskExecutionStatus {
    use mmmux_proto::orchestration::TaskExecutionStatus;
    let converged =
        mmmux_core::session_kernel::converge_ended_exec_status(lifecycle_state, exec_status);
    match converged.as_str() {
        "working" | "running" | "active" => TaskExecutionStatus::Working,
        "blocked" | "needs_input" | "waiting_approval" => TaskExecutionStatus::Blocked,
        "done" | "completed" | "settled" => TaskExecutionStatus::Done,
        "failed" | "error" => TaskExecutionStatus::Failed,
        _ => TaskExecutionStatus::Idle,
    }
}

fn map_kernel_status_confidence(
    conf: mmmux_core::session_kernel::KernelStatusConfidence,
) -> mmmux_proto::orchestration::StatusConfidence {
    use mmmux_core::session_kernel::KernelStatusConfidence;
    use mmmux_proto::orchestration::StatusConfidence;
    match conf {
        KernelStatusConfidence::Native => StatusConfidence::Exact,
        KernelStatusConfidence::Heuristic => StatusConfidence::Inferred,
    }
}

/// Refresh non-`hc` kernel sessions (`tmux`, `rex`, `mm_native`) into
/// `SqliteEventLedger`, `task_wait`, loopback SSE, wake-hook, and cloud uplift.
pub async fn refresh_kernel_transitions(runtime: &HostV2Runtime) {
    use mmmux_core::session_kernel::KernelKind;
    let sessions = runtime.kernel_registry.list_all_sessions().await;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if let Ok(mut mon) = runtime.hc_monitor.lock() {
        for snap in sessions {
            if snap.kernel == KernelKind::HerdrCore {
                continue;
            }
            let channel = kernel_to_task_channel(snap.kernel);
            let status = map_kernel_exec_status(&snap.lifecycle_state, &snap.exec_status);
            let confidence = map_kernel_status_confidence(snap.status_confidence);
            let summary = snap
                .compact_summary
                .as_deref()
                .or(snap.title.as_deref())
                .map(|s| mmmux_core::secret_redactor::redact_and_truncate_summary(s).0)
                .filter(|s| !s.is_empty());
            let sample = mmmux_core::channel_adapter::ChannelSample {
                task_id: snap.session_id.to_string(),
                parent_session: snap.parent_session_id.as_ref().map(|p| p.to_string()),
                turn_id: None,
                dispatch_id: None,
                status,
                confidence,
                foreground_is_shell: is_shell_agent(snap.agent_kind.as_deref()),
                prompt_visible: matches!(
                    status,
                    mmmux_proto::orchestration::TaskExecutionStatus::Idle
                        | mmmux_proto::orchestration::TaskExecutionStatus::Done
                ),
                last_activity_ms: snap.updated_at_ms.max(now_ms),
                session_file_mtime_ms: None,
                raw_summary: summary,
            };
            let event_id = mmmux_core::event_ledger::generate_uuid_v7(now_ms);
            if let Some(ev) =
                mon.observe(channel, snap.session_id.as_str(), &sample, now_ms, event_id)
            {
                let _ = runtime.ipc_state.publish_local_task_event(ev);
            }
        }
    }
}

fn kernel_session_public_json(s: &mmmux_core::session_kernel::KernelSessionSnapshot) -> Value {
    let converged =
        mmmux_core::session_kernel::converge_ended_exec_status(&s.lifecycle_state, &s.exec_status);
    let safe_title = s
        .title
        .as_deref()
        .map(|t| mmmux_core::secret_redactor::redact_and_truncate_summary(t).0);
    let safe_summary = s
        .compact_summary
        .as_deref()
        .map(|m| mmmux_core::secret_redactor::redact_and_truncate_summary(m).0);
    json!({
        "address": s.session_id.as_str(),
        "session_id": s.session_id.as_str(),
        "kernel": s.kernel.as_str(),
        "native_id": s.native_id,
        "name": safe_title,
        "title": safe_title,
        "agent": s.agent_kind,
        "agent_kind": s.agent_kind,
        "cwd": s.cwd,
        "lifecycle_state": s.lifecycle_state,
        "status": converged,
        "exec_status": converged,
        "status_confidence": s.status_confidence.as_str(),
        "compact_summary": safe_summary,
        "enrollment_mode": s.enrollment_mode.as_str(),
        "provenance": s.provenance,
        "parent_session_id": s.parent_session_id.as_ref().map(|p| p.as_str()),
    })
}

fn sync_hc_override_to_kernel(runtime: &HostV2Runtime) {
    if let Ok(g) = runtime.hc_bin_override.read()
        && let Some(ref override_bin) = *g
    {
        let current = runtime.kernel_registry.herdr();
        if current.cli_binary() != Some(override_bin.as_str()) {
            runtime
                .kernel_registry
                .reconfigure_herdr(None, Some(override_bin.clone()));
        }
    }
}

async fn resolve_kernel_session_target(
    runtime: &HostV2Runtime,
    hint: &str,
) -> Result<mmmux_core::session_kernel::CanonicalSessionId, (String, String)> {
    use mmmux_core::session_kernel::{CanonicalSessionId, KernelKind};
    sync_hc_override_to_kernel(runtime);
    let trimmed = hint.trim().strip_prefix("task_").unwrap_or(hint.trim());
    if trimmed.is_empty() {
        return Err(("invalid_params".to_owned(), "empty target".to_owned()));
    }
    // 1. Explicit `<kernel>:<native_id>` addressing: direct single-target fast path.
    //    NEVER run a full `hc ls` / `list_all_sessions()` before trying direct lookup.
    if let Some((prefix, _rest)) = trimmed.split_once(':')
        && let Some(kind) = KernelKind::parse(prefix)
    {
        let sid = CanonicalSessionId::parse(trimmed)
            .map_err(|e| ("invalid_params".to_owned(), e.to_string()))?;
        if let Some(snap) = runtime.kernel_registry.get_session(&sid).await {
            sync_snapshot_to_ipc_graph(runtime, &snap);
            return Ok(sid);
        }
        // Only fall back to cached full list when a fuzzy alias/name was given under `hc:`.
        if kind == KernelKind::HerdrCore
            && !looks_like_explicit_hc_terminal_id(sid.native_id())
            && let Ok(hc) = discover_hc_adapter(runtime)
            && let Ok(snap) = hc_ls_cached(runtime, &hc)
            && let Some(addr) = resolve_hc_terminal_address(&snap.terminals, sid.native_id())
        {
            return CanonicalSessionId::new(KernelKind::HerdrCore, &addr)
                .map_err(|e| ("internal_error".to_owned(), e.to_string()));
        }
        return Err((
            "target_not_found".to_owned(),
            format!("session '{trimmed}' not found"),
        ));
    }

    // 2. Explicit bare hc terminal address (`t2m2`, `macmini/t143`): single-target fast path first.
    if looks_like_explicit_hc_terminal_id(trimmed)
        && let Ok(snap) = runtime
            .kernel_registry
            .herdr()
            .get_session_snapshot(trimmed)
            .await
    {
        sync_snapshot_to_ipc_graph(runtime, &snap);
        return Ok(snap.session_id);
    }

    // 3. Fuzzy name/alias fallback: check cached hc list first, then non-hc sessions.
    if let Ok(hc) = discover_hc_adapter(runtime)
        && let Ok(snap) = hc_ls_cached(runtime, &hc)
        && let Some(addr) = resolve_hc_terminal_address(&snap.terminals, trimmed)
    {
        return CanonicalSessionId::new(KernelKind::HerdrCore, &addr)
            .map_err(|e| ("internal_error".to_owned(), e.to_string()));
    }
    let all = runtime.kernel_registry.list_all_sessions().await;
    if let Some(found) = all.iter().find(|s| {
        !matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
            && (s.session_id.as_str() == trimmed
                || s.native_id == trimmed
                || s.title.as_deref() == Some(trimmed))
    }) {
        return Ok(found.session_id.clone());
    }
    if let Some(found) = all.iter().find(|s| {
        s.session_id.as_str() == trimmed
            || s.native_id == trimmed
            || s.title.as_deref() == Some(trimmed)
    }) {
        return Ok(found.session_id.clone());
    }
    Err((
        "target_not_found".to_owned(),
        format!("terminal '{trimmed}' not found"),
    ))
}

fn emit_working_dispatch_event(
    runtime: &HostV2Runtime,
    channel: mmmux_proto::orchestration::TaskChannelKind,
    target_id: &str,
    prompt: &str,
) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if let Ok(mut mon) = runtime.hc_monitor.lock() {
        let monitor_key = target_id.strip_prefix("hc:").unwrap_or(target_id);
        let (summary, _sha) = mmmux_core::secret_redactor::redact_and_truncate_summary(prompt);
        let sample = mmmux_core::channel_adapter::ChannelSample {
            task_id: target_id.to_owned(),
            parent_session: None,
            turn_id: None,
            dispatch_id: Some(format!("disp_{now_ms}")),
            status: mmmux_proto::orchestration::TaskExecutionStatus::Working,
            confidence: mmmux_proto::orchestration::StatusConfidence::Exact,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: now_ms,
            session_file_mtime_ms: None,
            raw_summary: Some(summary),
        };
        let event_id = mmmux_core::event_ledger::generate_uuid_v7(now_ms);
        if let Some(ev) = mon.observe(channel, monitor_key, &sample, now_ms, event_id) {
            let _ = runtime.ipc_state.publish_local_task_event(ev);
        }
    }
}

async fn execute_mmmux_since_tool(args: &Value, runtime: &HostV2Runtime) -> Value {
    let since = args.get("since").and_then(Value::as_u64).unwrap_or(0);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let agents = discover_hc_adapter(runtime)
        .map(|hc| refresh_hc_transitions(runtime, &hc))
        .unwrap_or_default();
    refresh_kernel_transitions(runtime).await;
    let (cursor, has_more, events) = runtime
        .ipc_state
        .query_local_task_events(since, true, None, limit);
    let payload = json!({
        "cursor": cursor,
        "has_more": has_more,
        "events": events,
        "agents": agents,
    });
    json!({
        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
        "structuredContent": payload,
    })
}

fn dispatch_hc_prompt(
    req_id: Value,
    runtime: &HostV2Runtime,
    hc: &HcCliAdapter,
    target_hint: Option<&str>,
    prompt: &str,
) -> Value {
    let snap = match hc.ls_json() {
        Ok(s) => s,
        Err(e) => return mcp_tool_error(req_id, "backend_unavailable", e),
    };
    let terminal = if let Some(hint) = target_hint.map(str::trim).filter(|s| !s.is_empty()) {
        match resolve_hc_terminal_address(&snap.terminals, hint) {
            Some(addr) => addr,
            None => {
                let choices: Vec<String> = snap
                    .terminals
                    .iter()
                    .map(|t| {
                        format!(
                            "{} ({})",
                            t.address,
                            t.name
                                .as_deref()
                                .unwrap_or(t.agent.as_deref().unwrap_or("unknown"))
                        )
                    })
                    .collect();
                return mcp_tool_error(
                    req_id,
                    "target_not_found",
                    format!(
                        "terminal '{hint}' not found; available hc terminals: {}",
                        if choices.is_empty() {
                            "none".to_owned()
                        } else {
                            choices.join(", ")
                        }
                    ),
                );
            }
        }
    } else {
        let ready: Vec<&HcTerminalInfo> = snap
            .terminals
            .iter()
            .filter(|t| {
                !is_shell_agent(t.agent.as_deref())
                    && matches!(t.status.as_deref(), Some("idle" | "done"))
            })
            .collect();
        if ready.len() == 1 {
            ready[0].address.clone()
        } else {
            let choices: Vec<String> = snap
                .terminals
                .iter()
                .filter(|t| !is_shell_agent(t.agent.as_deref()))
                .map(|t| {
                    format!(
                        "{} [{} / {}]",
                        t.address,
                        t.name.as_deref().unwrap_or("-"),
                        t.status.as_deref().unwrap_or("unknown")
                    )
                })
                .collect();
            return mcp_tool_error(
                req_id,
                "target_ambiguous",
                format!(
                    "specify 'target' (terminal address or agent name); idle/done candidates={} | agents: {}",
                    ready.len(),
                    if choices.is_empty() {
                        "none".to_owned()
                    } else {
                        choices.join(", ")
                    }
                ),
            );
        }
    };

    if let Err(e) = hc.dispatch(&terminal, prompt) {
        return mcp_tool_error(req_id, "dispatch_failed", e);
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if let Ok(mut mon) = runtime.hc_monitor.lock() {
        let (summary, sha) = mmmux_core::secret_redactor::redact_and_truncate_summary(prompt);
        let sample = mmmux_core::channel_adapter::ChannelSample {
            task_id: format!("hc:{terminal}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: Some(format!("disp_{now_ms}")),
            status: mmmux_proto::orchestration::TaskExecutionStatus::Working,
            confidence: mmmux_proto::orchestration::StatusConfidence::Exact,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: now_ms,
            session_file_mtime_ms: None,
            raw_summary: Some(summary),
        };
        let _ = sha;
        let event_id = format!(
            "01944200-0000-7000-8000-{:012x}",
            (now_ms.wrapping_add(1)) & 0xffff_ffff_ffff
        );
        if let Some(ev) = mon.observe(
            mmmux_proto::orchestration::TaskChannelKind::Hc,
            &terminal,
            &sample,
            now_ms,
            event_id,
        ) {
            let _ = runtime.ipc_state.publish_local_task_event(ev);
        }
    }

    let payload = json!({
        "ok": true,
        "terminal": terminal,
        "delivery_state": "submitted",
    });
    json!({
        "content": [{ "type": "text", "text": format!("submitted prompt to {terminal}") }],
        "structuredContent": payload,
    })
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_kernel_prompt(
    req_id: Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
    target_hint: Option<&str>,
    prompt: &str,
    explicit_kernel: Option<mmmux_core::session_kernel::KernelKind>,
    spawn_command: Option<Vec<String>>,
    cwd: Option<PathBuf>,
    title: Option<String>,
    parent_session_id: Option<mmmux_core::session_kernel::CanonicalSessionId>,
    explicit_agent: Option<String>,
) -> Value {
    use mmmux_core::session_kernel::{KernelKind, SpawnSessionRequest};

    // 1. Explicit target routing across all 4 kernels (plus bare hc compatibility).
    //    Uses direct single-target fast path (default.sock OpenRPC for hc) without `hc ls`.
    if let Some(hint) = target_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let sid = match resolve_kernel_session_target(runtime, hint).await {
            Ok(s) => s,
            Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
        };
        if let Err(e) = runtime.kernel_registry.send_text(&sid, prompt, true).await {
            return mcp_tool_error(req_id, "dispatch_failed", e.to_string());
        }
        runtime.invalidate_terminal_list_caches();
        let kernel = sid.kernel().unwrap_or(KernelKind::MmNative);
        let terminal_label = if kernel == KernelKind::HerdrCore {
            sid.native_id().to_owned()
        } else {
            sid.as_str().to_owned()
        };
        emit_working_dispatch_event(
            runtime,
            kernel_to_task_channel(kernel),
            sid.as_str(),
            prompt,
        );
        record_controlled_by_edge(runtime, caller_principal, sid.as_str());
        let payload = json!({
            "ok": true,
            "terminal": terminal_label,
            "session_id": sid.as_str(),
            "task_id": sid.as_str(),
            "kernel": kernel.as_str(),
            "delivery_state": "submitted",
            "workbench_deeplink": format!("mmmux://workbench?session_id={}", sid.as_str()),
        });
        return json!({
            "content": [{ "type": "text", "text": format!("submitted prompt to {}", sid.as_str()) }],
            "structuredContent": payload,
        });
    }

    // 2. Explicit kernel or command spawn when no target session is specified.
    if explicit_kernel.is_some() || spawn_command.is_some() {
        let cmd_supplied = spawn_command.is_some();
        let command = spawn_command.unwrap_or_else(|| vec!["/bin/sh".to_owned()]);
        let agent_kind = detect_agent_kind(explicit_agent.as_deref(), &command, title.as_deref());
        let selected_kernel = explicit_kernel.or_else(configured_default_spawn_kernel);
        let mut extra_env = BTreeMap::new();
        if let Some(ref parent) = parent_session_id {
            extra_env.insert(
                mmmux_core::session_kernel::ENV_PARENT_SESSION_ID.to_owned(),
                parent.to_string(),
            );
        }
        let snap = match runtime
            .kernel_registry
            .spawn(
                selected_kernel,
                SpawnSessionRequest {
                    command,
                    cwd,
                    parent_session_id: parent_session_id.clone(),
                    title,
                    agent_kind: agent_kind.clone(),
                    cols: 100,
                    rows: 30,
                    extra_env,
                },
            )
            .await
        {
            Ok(s) => s,
            Err(e) => return mcp_tool_error(req_id, "dispatch_failed", e.to_string()),
        };
        if !cmd_supplied && !prompt.is_empty() {
            let _ = runtime
                .kernel_registry
                .send_text(&snap.session_id, prompt, true)
                .await;
        }
        runtime.invalidate_terminal_list_caches();
        emit_working_dispatch_event(
            runtime,
            kernel_to_task_channel(snap.kernel),
            snap.session_id.as_str(),
            prompt,
        );
        if let Some(parent) = snap
            .parent_session_id
            .as_ref()
            .or(parent_session_id.as_ref())
        {
            record_spawned_by_edge(runtime, parent.as_str(), snap.session_id.as_str(), "mcp");
        }
        record_controlled_by_edge(runtime, caller_principal, snap.session_id.as_str());
        let payload = json!({
            "ok": true,
            "spawned": true,
            "terminal": snap.session_id.as_str(),
            "session_id": snap.session_id.as_str(),
            "task_id": snap.session_id.as_str(),
            "kernel": snap.kernel.as_str(),
            "agent_kind": snap.agent_kind.as_deref().or(agent_kind.as_deref()),
            "parent_session_id": snap.parent_session_id.as_ref().or(parent_session_id.as_ref()).map(|p| p.as_str()),
            "provenance": "managed",
            "delivery_state": "submitted",
            "workbench_deeplink": format!("mmmux://workbench?session_id={}", snap.session_id.as_str()),
        });
        return json!({
            "content": [{ "type": "text", "text": format!("spawned and dispatched to {}", snap.session_id.as_str()) }],
            "structuredContent": payload,
        });
    }

    // 3. No explicit target: prefer hc when live hc adapter is available.
    if let Ok(hc) = discover_hc_adapter(runtime) {
        let resp = dispatch_hc_prompt(req_id, runtime, &hc, None, prompt);
        if resp.get("isError").and_then(Value::as_bool) != Some(true)
            && let Some(term) = resp
                .pointer("/structuredContent/terminal")
                .and_then(Value::as_str)
        {
            let sid = format!("hc:{term}");
            record_controlled_by_edge(runtime, caller_principal, &sid);
        }
        return resp;
    }

    // 4. Fallback to active non-hc kernel sessions (tmux / rex / mm_native).
    let active: Vec<mmmux_core::session_kernel::KernelSessionSnapshot> = runtime
        .kernel_registry
        .list_all_sessions()
        .await
        .into_iter()
        .filter(|s| {
            s.kernel != KernelKind::HerdrCore
                && !matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
        })
        .collect();
    let ready: Vec<&mmmux_core::session_kernel::KernelSessionSnapshot> = active
        .iter()
        .filter(|s| matches!(s.exec_status.as_str(), "idle" | "done"))
        .collect();
    if ready.len() == 1 {
        let sid = ready[0].session_id.clone();
        let kernel = ready[0].kernel;
        if let Err(e) = runtime.kernel_registry.send_text(&sid, prompt, true).await {
            return mcp_tool_error(req_id, "dispatch_failed", e.to_string());
        }
        emit_working_dispatch_event(
            runtime,
            kernel_to_task_channel(kernel),
            sid.as_str(),
            prompt,
        );
        record_controlled_by_edge(runtime, caller_principal, sid.as_str());
        let payload = json!({
            "ok": true,
            "terminal": sid.as_str(),
            "session_id": sid.as_str(),
            "task_id": sid.as_str(),
            "kernel": kernel.as_str(),
            "delivery_state": "submitted",
        });
        return json!({
            "content": [{ "type": "text", "text": format!("submitted prompt to {}", sid.as_str()) }],
            "structuredContent": payload,
        });
    }
    if !active.is_empty() {
        let choices: Vec<String> = active
            .iter()
            .map(|s| {
                format!(
                    "{} [{} / {}]",
                    s.session_id.as_str(),
                    s.title.as_deref().unwrap_or("-"),
                    s.exec_status
                )
            })
            .collect();
        return mcp_tool_error(
            req_id,
            "target_ambiguous",
            format!(
                "specify 'target' (<kernel>:<native_id>); idle/done candidates={} | sessions: {}",
                ready.len(),
                choices.join(", ")
            ),
        );
    }

    mcp_tool_error(
        req_id,
        "backend_unavailable",
        "no active hc, rex, tmux, or mm_native target session found; pass 'kernel'/'command' to spawn a session",
    )
}

async fn execute_mmmux_prompt_tool(
    req_id: Value,
    args: &Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
) -> Value {
    let Some(prompt) = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_prompt requires non-empty prompt",
        );
    };
    let target_hint = args
        .get("target")
        .or_else(|| args.get("terminal"))
        .and_then(Value::as_str);
    let explicit_kernel = args
        .get("kernel")
        .and_then(Value::as_str)
        .and_then(mmmux_core::session_kernel::KernelKind::parse);
    let spawn_command = args
        .get("command")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());
    let cwd = args
        .get("cwd")
        .or_else(|| args.get("workspace_path"))
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let title = args
        .get("name")
        .or_else(|| args.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let parent_session_id = resolve_parent_session_id(args);
    let explicit_agent = args
        .get("agent")
        .or_else(|| args.get("agent_kind"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    dispatch_kernel_prompt(
        req_id,
        runtime,
        caller_principal,
        target_hint,
        prompt,
        explicit_kernel,
        spawn_command,
        cwd,
        title,
        parent_session_id,
        explicit_agent,
    )
    .await
}

async fn execute_mmmux_spawn_tool(
    req_id: Value,
    args: &Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
) -> Value {
    use mmmux_core::session_kernel::{KernelKind, SpawnSessionRequest};
    let Some(agent) = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_spawn requires non-empty agent (e.g. codex, claude, agy, pi, opencode, shell)",
        );
    };
    let Some(task) = args
        .get("task")
        .or_else(|| args.get("prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_spawn requires non-empty task",
        );
    };
    let explicit_kernel = args
        .get("kernel")
        .and_then(Value::as_str)
        .and_then(KernelKind::parse)
        .or_else(configured_default_spawn_kernel);
    let custom_command = args
        .get("command")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());
    let (command, agent_kind) = resolve_agent_spawn_command(agent, custom_command);
    let cwd = args
        .get("workspace")
        .or_else(|| args.get("cwd"))
        .or_else(|| args.get("workspace_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let title = args
        .get("name")
        .or_else(|| args.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| agent_kind.clone().map(|k| format!("{k}-worker")));
    let parent_session_id = resolve_parent_session_id(args);
    let mut extra_env = BTreeMap::new();
    if let Some(ref parent) = parent_session_id {
        extra_env.insert(
            mmmux_core::session_kernel::ENV_PARENT_SESSION_ID.to_owned(),
            parent.to_string(),
        );
    }
    let snap = match runtime
        .kernel_registry
        .spawn(
            explicit_kernel,
            SpawnSessionRequest {
                command,
                cwd,
                parent_session_id: parent_session_id.clone(),
                title,
                agent_kind: agent_kind.clone(),
                cols: 100,
                rows: 30,
                extra_env,
            },
        )
        .await
    {
        Ok(s) => s,
        Err(e) => return mcp_tool_error(req_id, "dispatch_failed", e.to_string()),
    };
    let effective_task = if matches!(
        agent_kind.as_deref(),
        Some("codex" | "claude" | "agy" | "pi" | "opencode")
    ) {
        format!(
            "{task}\n\n[mmmux worker discipline: honor AGENTS.local.md / user AGENTS.md remote build-host rules when present (otherwise run builds/tests in this workspace); do not leave blocking persistent dev servers running in background.]"
        )
    } else {
        task.to_owned()
    };
    emit_working_dispatch_event(
        runtime,
        kernel_to_task_channel(snap.kernel),
        snap.session_id.as_str(),
        task,
    );
    let send_res = runtime
        .kernel_registry
        .send_text(&snap.session_id, &effective_task, true)
        .await;
    runtime.invalidate_terminal_list_caches();
    sync_snapshot_to_ipc_graph(runtime, &snap);
    let resolved_parent = snap
        .parent_session_id
        .as_ref()
        .or(parent_session_id.as_ref());
    if let Some(parent) = resolved_parent {
        record_spawned_by_edge(
            runtime,
            parent.as_str(),
            snap.session_id.as_str(),
            "mmmux_spawn",
        );
    }
    record_controlled_by_edge(runtime, caller_principal, snap.session_id.as_str());
    let deeplink = format!("mmmux://workbench?session_id={}", snap.session_id.as_str());
    let delivery_state = if send_res.is_ok() {
        "submitted"
    } else {
        "spawned_pending_input"
    };
    let payload = json!({
        "ok": true,
        "spawned": true,
        "session_id": snap.session_id.as_str(),
        "task_id": snap.session_id.as_str(),
        "terminal": snap.session_id.as_str(),
        "kernel": snap.kernel.as_str(),
        "agent_kind": snap.agent_kind.as_deref().or(agent_kind.as_deref()),
        "parent_session_id": resolved_parent.map(|p| p.as_str()),
        "provenance": "managed",
        "delivery_state": delivery_state,
        "workbench_deeplink": deeplink,
    });
    json!({
        "content": [{ "type": "text", "text": format!("spawned {} ({}) — open {}", snap.session_id.as_str(), delivery_state, deeplink) }],
        "structuredContent": payload,
    })
}

fn build_redacted_consult_context(
    args: &Value,
    runtime: &HostV2Runtime,
) -> Result<Vec<Value>, (String, String)> {
    const MAX_FILE_BYTES: usize = 24 * 1024;
    const MAX_TOTAL_BYTES: usize = 64 * 1024;
    let full_access = runtime.guard.is_local_full_access();
    let authorized_workspaces = runtime
        .guard
        .authorized_workspaces
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut total_bytes = 0usize;
    let mut bundle: Vec<Value> = Vec::new();
    if let Some(files) = args.get("context_files").and_then(Value::as_array) {
        for raw_val in files.iter().take(12) {
            let Some(raw_path) = raw_val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let canonical = SensitivePathGuard::check_path(Path::new(raw_path)).map_err(|e| {
                (
                    "sensitive_path_denied".to_owned(),
                    format!("context_files rejected sensitive path '{raw_path}': {e}"),
                )
            })?;
            if !full_access
                && !authorized_workspaces.is_empty()
                && !SensitivePathGuard::is_inside_authorized_roots(
                    &canonical,
                    &authorized_workspaces,
                )
            {
                return Err((
                    "path_outside_workspace".to_owned(),
                    format!("context_files path '{raw_path}' is outside authorized workspaces"),
                ));
            }
            let raw_content = std::fs::read_to_string(&canonical).map_err(|e| {
                (
                    "context_read_failed".to_owned(),
                    format!("failed to read context file '{raw_path}': {e}"),
                )
            })?;
            let remaining = MAX_TOTAL_BYTES.saturating_sub(total_bytes);
            if remaining == 0 {
                break;
            }
            let cap = remaining.min(MAX_FILE_BYTES);
            let redacted =
                mmmux_core::secret_redactor::redact_terminal_tail(&raw_content, 800, cap);
            total_bytes = total_bytes.saturating_add(redacted.len());
            bundle.push(json!({
                "path": shorten_workspace_display(&canonical),
                "content": redacted,
            }));
        }
    }

    if args
        .get("include_git_diff")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && let Some(root) = authorized_workspaces.first()
        && let Ok(out) = std::process::Command::new("git")
            .args(["diff", "--no-color", "--unified=3"])
            .current_dir(root)
            .output()
        && out.status.success()
    {
        let diff_raw = String::from_utf8_lossy(&out.stdout);
        if !diff_raw.trim().is_empty() {
            let remaining = MAX_TOTAL_BYTES
                .saturating_sub(total_bytes)
                .min(MAX_FILE_BYTES);
            if remaining > 0 {
                let redacted_diff =
                    mmmux_core::secret_redactor::redact_terminal_tail(&diff_raw, 600, remaining);
                bundle.push(json!({
                    "path": "git_diff",
                    "content": redacted_diff,
                }));
            }
        }
    }
    Ok(bundle)
}

#[allow(clippy::too_many_arguments)]
fn upsert_sota_consult_graph_node(
    runtime: &HostV2Runtime,
    session_id: &str,
    role: &str,
    tier: &str,
    exec_status: &str,
    summary: &str,
    parent_session_id: Option<&str>,
    caller_principal: Option<&str>,
) {
    use mmmux_core::event_ledger::SessionNodeRecord;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let dev_id = runtime
        .local_device_id
        .as_deref()
        .unwrap_or("dev_local")
        .to_owned();
    let native_id = session_id
        .strip_prefix("cloud:")
        .unwrap_or(session_id)
        .to_owned();
    let (redacted_summary, _) = mmmux_core::secret_redactor::redact_and_truncate_summary(summary);
    let node = SessionNodeRecord {
        session_id: session_id.to_owned(),
        device_id: dev_id,
        kernel: mmmux_proto::orchestration::BackendAdapterKind::DirectModelFuture
            .as_str()
            .to_owned(),
        native_id,
        enrollment_mode: "direct_enrolled".to_owned(),
        provenance: "managed".to_owned(),
        workspace_path_hash: None,
        workspace_label: Some(format!("cloud-sota/{tier}")),
        agent_kind: Some(format!("sota-{role}")),
        title: Some(format!("SOTA {role} ({tier})")),
        lifecycle_state: if exec_status == "done" {
            "completed".to_owned()
        } else if exec_status == "blocked" {
            "blocked".to_owned()
        } else {
            "active".to_owned()
        },
        exec_status: exec_status.to_owned(),
        status_confidence: "native".to_owned(),
        decision_gate_kind: None,
        compact_summary: Some(redacted_summary),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        ended_at_ms: if exec_status == "done" {
            Some(now_ms)
        } else {
            None
        },
    };
    let _ = runtime.ipc_state.upsert_graph_node(node);
    if let Some(parent) = parent_session_id {
        record_spawned_by_edge(runtime, parent, session_id, "mmmux_consult");
    }
    record_controlled_by_edge(runtime, caller_principal, session_id);
}

async fn execute_mmmux_consult_tool(
    req_id: Value,
    args: &Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
) -> Value {
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !matches!(role, "advisor" | "reviewer" | "researcher") {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_consult requires role in {advisor, reviewer, researcher}",
        );
    }
    let question = args
        .get("question")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if question.is_empty() {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_consult requires non-empty question",
        );
    }
    let tier = args
        .get("tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| matches!(*s, "sota_balanced" | "sota_deep" | "sota_fast_research"))
        .unwrap_or("sota_balanced");
    let model_family_hint = args
        .get("model_family_hint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| matches!(*s, "auto" | "claude" | "gpt" | "gemini" | "grok"))
        .unwrap_or("auto");
    let wait_ms = args
        .get("wait_ms")
        .and_then(Value::as_u64)
        .unwrap_or(25_000)
        .clamp(1_000, 45_000);

    let context_bundle = match build_redacted_consult_context(args, runtime) {
        Ok(b) => b,
        Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
    };

    let session_id = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("cloud:sota_"))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            format!(
                "cloud:sota_{}",
                mmmux_core::event_ledger::generate_uuid_v7(now_ms)
                    .chars()
                    .take(12)
                    .collect::<String>()
            )
        });
    let parent_session = resolve_parent_session_id(args).map(|s| s.as_str().to_owned());

    upsert_sota_consult_graph_node(
        runtime,
        &session_id,
        role,
        tier,
        "working",
        question,
        parent_session.as_deref(),
        caller_principal,
    );

    #[cfg(unix)]
    let hub_url_opt = crate::cloud_client::CloudCredentials::path()
        .ok()
        .and_then(|p| {
            crate::cloud_client::CloudCredentials::load(&p)
                .ok()
                .flatten()
        })
        .map(|c| c.hub_url().to_owned());
    #[cfg(not(unix))]
    let hub_url_opt: Option<String> = None;

    let Some(hub_url) = hub_url_opt else {
        upsert_sota_consult_graph_node(
            runtime,
            &session_id,
            role,
            tier,
            "blocked",
            "cloud_hub_unconfigured: run `mm login` to pair with cloud Hub for SOTA consult",
            parent_session.as_deref(),
            caller_principal,
        );
        return mcp_tool_error(
            req_id,
            "cloud_hub_unconfigured",
            "mmmux_consult requires a paired cloud Hub; run `mm login` first",
        );
    };

    let endpoint = format!("{}/api/v2/sota/consult", hub_url.trim_end_matches('/'));
    let mut body = json!({
        "session_id": session_id,
        "role": role,
        "question": mmmux_core::secret_redactor::redact_terminal_tail(question, 400, 16 * 1024),
        "tier": tier,
        "model_family_hint": model_family_hint,
        "wait_ms": wait_ms,
        "context_bundle": context_bundle,
    });
    if let Some(sc) = args.get("settled_constraints").and_then(Value::as_str) {
        body["settled_constraints"] = json!(mmmux_core::secret_redactor::redact_terminal_tail(
            sc,
            200,
            8 * 1024
        ));
    }

    let timeout_secs = (wait_ms.saturating_add(5_000) / 1000).max(5).to_string();
    let payload_str = body.to_string();
    let endpoint_owned = endpoint.clone();
    let curl_bin = if cfg!(unix) { "/usr/bin/curl" } else { "curl" };
    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        let mut child = std::process::Command::new(curl_bin)
            .args([
                "-sS",
                "-w",
                "\n%{http_code}",
                "--max-time",
                &timeout_secs,
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
                &endpoint_owned,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(payload_str.as_bytes());
        }
        child.wait_with_output()
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))
    .and_then(|res| res);

    match out {
        Ok(output) if output.status.success() => {
            let stdout_str = String::from_utf8_lossy(&output.stdout);
            let (resp_body, code_str) = stdout_str
                .rsplit_once('\n')
                .unwrap_or((stdout_str.as_ref(), "502"));
            let status_code: u16 = code_str.trim().parse().unwrap_or(502);
            let parsed: Value = serde_json::from_str(resp_body)
                .unwrap_or_else(|_| json!({ "error": "invalid_hub_response" }));
            if !(200..300).contains(&status_code) {
                let code = parsed
                    .get("code")
                    .or_else(|| parsed.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("sota_consult_failed");
                let msg = parsed
                    .get("message")
                    .or_else(|| parsed.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("cloud SOTA consult failed");
                upsert_sota_consult_graph_node(
                    runtime,
                    &session_id,
                    role,
                    tier,
                    "blocked",
                    msg,
                    parent_session.as_deref(),
                    caller_principal,
                );
                return mcp_tool_error(req_id, code, msg);
            }
            let st_str = parsed
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("done");
            let conclusion = parsed
                .get("conclusion")
                .or_else(|| parsed.get("answer"))
                .and_then(Value::as_str)
                .unwrap_or("SOTA consult running in background");
            upsert_sota_consult_graph_node(
                runtime,
                &session_id,
                role,
                tier,
                if st_str == "working" {
                    "working"
                } else {
                    "done"
                },
                conclusion,
                parent_session.as_deref(),
                caller_principal,
            );
            json!({
                "content": [{ "type": "text", "text": conclusion }],
                "structuredContent": parsed,
            })
        }
        Ok(output) => {
            let err_txt = String::from_utf8_lossy(&output.stderr);
            let msg = format!("cloud SOTA consult request failed: {}", err_txt.trim());
            upsert_sota_consult_graph_node(
                runtime,
                &session_id,
                role,
                tier,
                "blocked",
                &msg,
                parent_session.as_deref(),
                caller_principal,
            );
            mcp_tool_error(req_id, "sota_consult_unreachable", msg)
        }
        Err(e) => {
            let msg = format!("cloud SOTA consult request failed: {e}");
            upsert_sota_consult_graph_node(
                runtime,
                &session_id,
                role,
                tier,
                "blocked",
                &msg,
                parent_session.as_deref(),
                caller_principal,
            );
            mcp_tool_error(req_id, "sota_consult_unreachable", msg)
        }
    }
}

async fn execute_mmmux_stop_tool(
    req_id: Value,
    args: &Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
) -> Value {
    let Some(target) = args
        .get("target")
        .or_else(|| args.get("session_id"))
        .or_else(|| args.get("terminal"))
        .or_else(|| args.get("task_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return mcp_tool_error(
            req_id,
            "invalid_params",
            "mmmux_stop requires non-empty target",
        );
    };
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let sid = match resolve_kernel_session_target(runtime, target).await {
        Ok(s) => s,
        Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
    };
    let res = if force {
        runtime
            .kernel_registry
            .kill(&sid, true)
            .await
            .map_err(|e| e.to_string())
    } else {
        runtime
            .kernel_registry
            .interrupt(&sid)
            .await
            .map_err(|e| e.to_string())
    };
    match res {
        Ok(()) => {
            runtime.invalidate_terminal_list_caches();
            record_controlled_by_edge(runtime, caller_principal, sid.as_str());
            let kernel = sid.kernel().map(|k| k.as_str()).unwrap_or("unknown");
            let payload = json!({
                "ok": true,
                "session_id": sid.as_str(),
                "terminal": sid.as_str(),
                "kernel": kernel,
                "force": force,
                "stopped": true,
            });
            json!({
                "content": [{ "type": "text", "text": format!("stopped {} (force={})", sid.as_str(), force) }],
                "structuredContent": payload,
            })
        }
        Err(e) => mcp_tool_error(req_id, "backend_unavailable", e),
    }
}

async fn execute_mmmux_tell_tool(
    req_id: Value,
    params: Value,
    args: &Value,
    runtime: &HostV2Runtime,
) -> Value {
    let Ok(mut request) = serde_json::from_value::<mmmux_core::ipc::SessionTellRequest>(params)
    else {
        return mcp_tool_error(req_id, "invalid_params", "expected tell target and message");
    };
    if request.from_session_id.is_none() {
        request.from_session_id = args
            .get("_caller_parent_session")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    request.target = request.target.trim().to_owned();
    if let Err(message) = request.validate_fields() {
        return mcp_tool_error(req_id, "invalid_params", message);
    }
    sync_hc_override_to_kernel(runtime);
    let qualified = request
        .target
        .split_once(':')
        .is_some_and(|(prefix, _)| mmmux_core::session_kernel::KernelKind::parse(prefix).is_some());
    if !qualified {
        request.target = match resolve_kernel_session_target(runtime, &request.target).await {
            Ok(session) => session.to_string(),
            Err((code, message)) => return mcp_tool_error(req_id, &code, message),
        };
    }
    match runtime.ipc_state.sessions_tell(request).await {
        Ok(payload) => json!({
            "content": [{ "type": "text", "text": payload.to_string() }],
            "structuredContent": payload,
        }),
        Err(err) => {
            let code = match err.code {
                mmmux_core::ipc::ERR_INVALID_PARAMS => "invalid_params",
                mmmux_core::ipc::ERR_KILL_SWITCH_ENGAGED => "kill_switch_engaged",
                _ => "dispatch_failed",
            };
            mcp_tool_error(req_id, code, err.message)
        }
    }
}

async fn execute_mmmux_call_tool(
    req_id: Value,
    args: &Value,
    runtime: &HostV2Runtime,
    caller_principal: Option<&str>,
) -> Value {
    use mmmux_core::session_kernel::KernelKind;
    let Some(method) = args
        .get("method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return mcp_tool_error(req_id, "invalid_params", "mmmux_call requires method");
    };
    let params = args.get("params").cloned().unwrap_or_else(|| json!({}));

    let resolve_hint = || -> Result<&str, Value> {
        params
            .get("terminal")
            .or_else(|| params.get("target"))
            .or_else(|| params.get("task_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                mcp_tool_error(
                    req_id.clone(),
                    "invalid_params",
                    format!("{method} requires terminal or target"),
                )
            })
    };

    match method {
        mmmux_core::ipc::SESSIONS_TELL_METHOD => {
            execute_mmmux_tell_tool(req_id, params, args, runtime).await
        }
        "mmmux.terminals.list" => {
            let mut machines: Vec<Value> = Vec::new();
            let mut terminals: Vec<Value> = Vec::new();
            let include_ended = params
                .get("include_ended")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Ok(hc) = discover_hc_adapter(runtime)
                && let Ok(snap) = hc_ls_cached(runtime, &hc)
            {
                machines = snap
                    .machines
                    .iter()
                    .map(|m| json!({ "name": m.name, "state": m.state }))
                    .collect();
                terminals.extend(snap.terminals.iter().map(hc_terminal_public_json));
            }
            let non_hc = runtime.kernel_registry.list_all_sessions().await;
            for s in non_hc {
                if s.kernel == KernelKind::HerdrCore {
                    continue;
                }
                if !include_ended && matches!(s.lifecycle_state.as_str(), "ended" | "destroyed") {
                    continue;
                }
                terminals.push(kernel_session_public_json(&s));
            }
            let payload = json!({ "machines": machines, "terminals": terminals });
            json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                "structuredContent": payload,
            })
        }
        "mmmux.terminals.get" | "mmmux.agent.task.status" => {
            if method == "mmmux.agent.task.status"
                && params.get("terminal").and_then(Value::as_str).is_none()
                && params.get("target").and_then(Value::as_str).is_none()
                && params.get("task_id").and_then(Value::as_str).is_none()
            {
                let mut terminals: Vec<Value> = Vec::new();
                if let Ok(hc) = discover_hc_adapter(runtime)
                    && let Ok(snap) = hc_ls_cached(runtime, &hc)
                {
                    terminals.extend(snap.terminals.iter().map(hc_terminal_public_json));
                }
                for s in runtime.kernel_registry.list_all_sessions().await {
                    if s.kernel != KernelKind::HerdrCore
                        && !matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
                    {
                        terminals.push(kernel_session_public_json(&s));
                    }
                }
                let payload = json!({ "terminals": terminals });
                return json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                    "structuredContent": payload,
                });
            }
            let hint = match resolve_hint() {
                Ok(h) => h,
                Err(resp) => return resp,
            };
            let sid = match resolve_kernel_session_target(runtime, hint).await {
                Ok(s) => s,
                Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
            };
            if sid.kernel() == Some(KernelKind::HerdrCore)
                && let Ok(info) = runtime
                    .kernel_registry
                    .herdr()
                    .get_terminal_info(sid.native_id())
                    .await
            {
                let payload = hc_terminal_public_json(&info);
                return json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                    "structuredContent": payload,
                });
            }
            match runtime.kernel_registry.get_session(&sid).await {
                Some(snap) => {
                    let payload = kernel_session_public_json(&snap);
                    json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                        "structuredContent": payload,
                    })
                }
                None => mcp_tool_error(
                    req_id,
                    "target_not_found",
                    format!("session '{}' not found", sid.as_str()),
                ),
            }
        }
        "mmmux.terminals.read" => {
            let hint = match resolve_hint() {
                Ok(h) => h,
                Err(resp) => return resp,
            };
            let sid = match resolve_kernel_session_target(runtime, hint).await {
                Ok(s) => s,
                Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
            };
            let lines = params.get("lines").and_then(Value::as_u64).unwrap_or(80) as usize;
            let raw_res = runtime
                .kernel_registry
                .read_tail(&sid, lines)
                .await
                .map_err(|e| e.to_string());
            match raw_res {
                Ok(output) => {
                    let redacted = mmmux_core::secret_redactor::redact_terminal_tail(
                        &output,
                        lines.clamp(1, 200),
                        8192,
                    );
                    let terminal_label = if sid.kernel() == Some(KernelKind::HerdrCore) {
                        sid.native_id()
                    } else {
                        sid.as_str()
                    };
                    json!({
                        "content": [{ "type": "text", "text": redacted }],
                        "structuredContent": {
                            "terminal": terminal_label,
                            "session_id": sid.as_str(),
                            "output": redacted
                        },
                    })
                }
                Err(e) => mcp_tool_error(req_id, "backend_unavailable", e),
            }
        }
        "mmmux.terminals.send" | "mmmux.agent.task.reply" => {
            let hint = match resolve_hint() {
                Ok(h) => h,
                Err(resp) => return resp,
            };
            let Some(text) = params
                .get("text")
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return mcp_tool_error(
                    req_id,
                    "invalid_params",
                    format!("{method} requires text or message"),
                );
            };
            dispatch_kernel_prompt(
                req_id,
                runtime,
                caller_principal,
                Some(hint),
                text,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
        }
        "mmmux.agent.task.dispatch" => {
            let Some(instr) = params
                .get("instruction")
                .or_else(|| params.get("prompt"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux.agent.task.dispatch requires instruction",
                );
            };
            let target_hint = params
                .get("target")
                .or_else(|| params.get("terminal"))
                .and_then(Value::as_str)
                .or_else(|| {
                    params
                        .get("agent")
                        .and_then(Value::as_str)
                        .filter(|a| *a != "auto")
                });
            let explicit_kernel = params
                .get("kernel")
                .and_then(Value::as_str)
                .and_then(KernelKind::parse);
            let spawn_command = params
                .get("command")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty());
            let cwd = params
                .get("cwd")
                .or_else(|| params.get("workspace_path"))
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let title = params
                .get("name")
                .or_else(|| params.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let parent_session_id = resolve_parent_session_id(&params);
            let explicit_agent = params
                .get("agent")
                .or_else(|| params.get("agent_kind"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            dispatch_kernel_prompt(
                req_id,
                runtime,
                caller_principal,
                target_hint,
                instr,
                explicit_kernel,
                spawn_command,
                cwd,
                title,
                parent_session_id,
                explicit_agent,
            )
            .await
        }
        "mmmux.terminals.interrupt" | "mmmux.agent.task.stop" => {
            let hint = match resolve_hint() {
                Ok(h) => h,
                Err(resp) => return resp,
            };
            let sid = match resolve_kernel_session_target(runtime, hint).await {
                Ok(s) => s,
                Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
            };
            let force = params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let res = if force && method == "mmmux.agent.task.stop" {
                runtime
                    .kernel_registry
                    .kill(&sid, true)
                    .await
                    .map_err(|e| e.to_string())
            } else {
                runtime
                    .kernel_registry
                    .interrupt(&sid)
                    .await
                    .map_err(|e| e.to_string())
            };
            match res {
                Ok(()) => {
                    runtime.invalidate_terminal_list_caches();
                    record_controlled_by_edge(runtime, caller_principal, sid.as_str());
                    let terminal_label = if sid.kernel() == Some(KernelKind::HerdrCore) {
                        sid.native_id()
                    } else {
                        sid.as_str()
                    };
                    json!({
                        "content": [{ "type": "text", "text": format!("interrupted {terminal_label}") }],
                        "structuredContent": {
                            "ok": true,
                            "terminal": terminal_label,
                            "session_id": sid.as_str(),
                            "interrupted": true
                        },
                    })
                }
                Err(e) => mcp_tool_error(req_id, "backend_unavailable", e),
            }
        }
        other => mcp_tool_error(
            req_id,
            "unknown_method",
            format!(
                "unsupported mmmux_call method '{other}'; call mmmux_methods to list supported methods"
            ),
        ),
    }
}

fn real_user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(unix)]
fn augmented_full_access_path() -> std::ffi::OsString {
    let mut entries: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    let mut extras = Vec::new();
    if let Some(home) = real_user_home_dir() {
        extras.push(home.join(".local").join("bin"));
        extras.push(home.join(".cargo").join("bin"));
    }
    extras.push(PathBuf::from("/opt/homebrew/bin"));
    extras.push(PathBuf::from("/usr/local/bin"));
    for dir in extras {
        if dir.is_dir() && !entries.contains(&dir) {
            entries.push(dir);
        }
    }
    std::env::join_paths(entries).unwrap_or_else(|_| std::ffi::OsString::from("/usr/bin:/bin"))
}

fn expand_full_host_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty path".to_owned());
    }
    if trimmed == "~" {
        return real_user_home_dir().ok_or_else(|| "HOME is not set".to_owned());
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = real_user_home_dir().ok_or_else(|| "HOME is not set".to_owned())?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

const MAX_FS_IMAGE_BYTES: usize = 8 * 1024 * 1024;

fn detect_image_mime(path: &Path, bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

fn read_capped_image_path(path: &Path) -> Result<Vec<u8>, (&'static str, String)> {
    use std::io::Read as _;

    let file = std::fs::File::open(path).map_err(|e| ("io_error", format!("open: {e}")))?;
    let meta = file
        .metadata()
        .map_err(|e| ("io_error", format!("metadata: {e}")))?;
    if !meta.is_file() {
        return Err((
            "path_not_file",
            "target path is not a regular file".to_owned(),
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_FS_IMAGE_BYTES));
    file.take((MAX_FS_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| ("io_error", format!("read: {e}")))?;
    Ok(bytes)
}

fn build_fs_image_mcp_result(
    path_display: &str,
    bytes: &[u8],
    path: &Path,
) -> Result<Value, (&'static str, String)> {
    if bytes.is_empty() {
        return Err(("invalid_image", "image file is empty".to_owned()));
    }
    if bytes.len() > MAX_FS_IMAGE_BYTES {
        return Err((
            "image_too_large",
            format!("image exceeds maximum size of {MAX_FS_IMAGE_BYTES} bytes"),
        ));
    }
    let Some(mime) = detect_image_mime(path, bytes) else {
        return Err((
            "unsupported_image_type",
            "unsupported image format (expected PNG, JPEG, GIF, or WebP)".to_owned(),
        ));
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({
        "content": [
            {
                "type": "image",
                "data": encoded,
                "mimeType": mime
            },
            {
                "type": "text",
                "text": format!("Loaded image {} ({} bytes, {})", path_display, bytes.len(), mime)
            }
        ]
    }))
}

async fn execute_full_host_access_tool(
    req_id: Value,
    name: &str,
    args: &Value,
    runtime: &HostV2Runtime,
    cancel_rx: watch::Receiver<bool>,
) -> Option<Value> {
    match name {
        "mmmux_fs_list" => {
            let Some(raw) = args.get("path").and_then(Value::as_str) else {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_list requires path",
                ));
            };
            let target = match expand_full_host_path(raw) {
                Ok(p) => p,
                Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
            };
            let iter = match std::fs::read_dir(&target) {
                Ok(d) => d,
                Err(e) => {
                    return Some(mcp_tool_error(req_id, "io_error", format!("read_dir: {e}")));
                }
            };
            let mut entries = Vec::new();
            for entry in iter.flatten().take(500) {
                let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
                entries.push(json!({
                    "name": entry.file_name().to_string_lossy(),
                    "is_dir": is_dir,
                }));
            }
            Some(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_owned()) }],
                "structuredContent": { "path": target.display().to_string(), "entries": entries }
            }))
        }
        "mmmux_fs_grep" => {
            let (Some(root_raw), Some(pattern)) = (grep_root(args), args["pattern"].as_str())
            else {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_grep requires root or path, and pattern",
                ));
            };
            let target = match expand_full_host_path(root_raw) {
                Ok(p) => p,
                Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
            };
            let iter = match std::fs::read_dir(&target) {
                Ok(d) => d,
                Err(e) => {
                    return Some(mcp_tool_error(req_id, "io_error", format!("read_dir: {e}")));
                }
            };
            let mut matches = Vec::new();
            for entry in iter.flatten() {
                if matches.len() >= 200 {
                    break;
                }
                if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                    continue;
                }
                let p = entry.path();
                if let Ok(text) = std::fs::read_to_string(&p) {
                    for (idx, line) in text.lines().enumerate() {
                        if line.contains(pattern) {
                            matches.push(json!({
                                "path": p.display().to_string(),
                                "line": idx + 1,
                                "text": line,
                            }));
                            if matches.len() >= 200 {
                                break;
                            }
                        }
                    }
                }
            }
            Some(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&matches).unwrap_or_else(|_| "[]".to_owned()) }],
                "structuredContent": { "matches": matches }
            }))
        }
        "mmmux_fs_read" => {
            let reads = match args.get("reads") {
                Some(Value::Array(reads)) => reads.as_slice(),
                None if args.get("path").is_some() => std::slice::from_ref(args),
                _ => {
                    return Some(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_read requires path or reads[]",
                    ));
                }
            };
            let mut out = Vec::new();
            for item in reads.iter().take(32) {
                let Some(raw) = item.get("path").and_then(Value::as_str) else {
                    return Some(mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "read entry missing path",
                    ));
                };
                let target = match expand_full_host_path(raw) {
                    Ok(p) => p,
                    Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
                };
                let text = match std::fs::read_to_string(&target) {
                    Ok(t) => t,
                    Err(e) => {
                        return Some(mcp_tool_error(req_id, "io_error", format!("read: {e}")));
                    }
                };
                let lines: Vec<&str> = text.lines().collect();
                let start = item
                    .get("start_line")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .max(1) as usize;
                let end = item
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(lines.len())
                    .min(lines.len());
                let slice = if start <= end && start >= 1 {
                    lines[start - 1..end].join("\n")
                } else {
                    String::new()
                };
                out.push(json!({
                    "path": target.display().to_string(),
                    "content": slice,
                }));
            }
            Some(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&out).unwrap_or_else(|_| "[]".to_owned()) }],
                "structuredContent": { "files": out }
            }))
        }
        "mmmux_fs_image" => {
            let Some(raw) = args.get("path").and_then(Value::as_str) else {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_image requires path",
                ));
            };
            let target = match expand_full_host_path(raw) {
                Ok(p) => p,
                Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
            };
            let bytes = match read_capped_image_path(&target) {
                Ok(b) => b,
                Err((code, msg)) => return Some(mcp_tool_error(req_id, code, msg)),
            };
            match build_fs_image_mcp_result(&target.display().to_string(), &bytes, &target) {
                Ok(val) => Some(val),
                Err((code, msg)) => Some(mcp_tool_error(req_id, code, msg)),
            }
        }
        "mmmux_fs_write" => {
            let (Some(raw), Some(content)) = (
                args.get("path").and_then(Value::as_str),
                args.get("content").and_then(Value::as_str),
            ) else {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_write requires path and content",
                ));
            };
            let overwrite = args
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let target = match expand_full_host_path(raw) {
                Ok(p) => p,
                Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
            };
            if !overwrite && target.exists() {
                return Some(mcp_tool_error(
                    req_id,
                    "already_exists",
                    "file already exists and overwrite is false",
                ));
            }
            if let Some(parent) = target.parent()
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                return Some(mcp_tool_error(
                    req_id,
                    "io_error",
                    format!("create_dir_all: {e}"),
                ));
            }
            if let Err(e) = std::fs::write(&target, content.as_bytes()) {
                return Some(mcp_tool_error(req_id, "io_error", format!("write: {e}")));
            }
            Some(json!({
                "content": [{ "type": "text", "text": format!("wrote {} bytes to {}", content.len(), target.display()) }],
                "structuredContent": { "ok": true, "path": target.display().to_string(), "bytes": content.len() }
            }))
        }
        "mmmux_fs_edit" => {
            let (Some(raw), Some(old_s), Some(new_s)) = (
                args.get("path").and_then(Value::as_str),
                args.get("old_text")
                    .or_else(|| args.get("old_string"))
                    .and_then(Value::as_str),
                args.get("new_text")
                    .or_else(|| args.get("new_string"))
                    .and_then(Value::as_str),
            ) else {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_edit requires path and an old/new text pair",
                ));
            };
            if old_s.is_empty() {
                return Some(mcp_tool_error(
                    req_id,
                    "invalid_params",
                    "mmmux_fs_edit requires non-empty old_string",
                ));
            }
            let replace_all = args
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let target = match expand_full_host_path(raw) {
                Ok(p) => p,
                Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
            };
            let text = match std::fs::read_to_string(&target) {
                Ok(t) => t,
                Err(e) => return Some(mcp_tool_error(req_id, "io_error", format!("read: {e}"))),
            };
            let count = text.matches(old_s).count();
            if count == 0 {
                return Some(mcp_tool_error(
                    req_id,
                    "edit_no_match",
                    "old_string not found",
                ));
            }
            if !replace_all && count > 1 {
                return Some(mcp_tool_error(
                    req_id,
                    "edit_ambiguous",
                    format!("old_string matched {count} times; pass replace_all=true"),
                ));
            }
            let updated = if replace_all {
                text.replace(old_s, new_s)
            } else {
                text.replacen(old_s, new_s, 1)
            };
            if let Err(e) = std::fs::write(&target, updated.as_bytes()) {
                return Some(mcp_tool_error(req_id, "io_error", format!("write: {e}")));
            }
            Some(json!({
                "content": [{ "type": "text", "text": format!("edited {}", target.display()) }],
                "structuredContent": { "ok": true, "path": target.display().to_string(), "replacements": if replace_all { count } else { 1 } }
            }))
        }
        "mmmux_exec" | "mmmux_exec_start" | "mmmux_git" => {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt as _;

                let background = name == "mmmux_exec_start";
                let git_read_only = name == "mmmux_git";
                let (cwd, command, timeout) = if background {
                    let Some(command) = args["command"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return Some(mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "mmmux_exec_start requires a non-empty command",
                        ));
                    };
                    let cwd = match workspace_command_dir(args, runtime) {
                        Ok(p) => p,
                        Err((code, msg)) => return Some(mcp_tool_error(req_id, code, msg)),
                    };
                    (cwd, Some(command), None)
                } else if git_read_only {
                    let cwd = match workspace_command_dir(args, runtime) {
                        Ok(p) => p,
                        Err((code, msg)) => return Some(mcp_tool_error(req_id, code, msg)),
                    };
                    (cwd, None, Some(Duration::from_secs(30)))
                } else {
                    let cwd = match workspace_command_dir(args, runtime) {
                        Ok(p) => p,
                        Err((code, msg)) => return Some(mcp_tool_error(req_id, code, msg)),
                    };
                    let (command, timeout) = match synchronous_command(args) {
                        Ok(v) => v,
                        Err(msg) => return Some(mcp_tool_error(req_id, "invalid_params", msg)),
                    };
                    (cwd, Some(command), Some(timeout))
                };

                if runtime.guard.kill_switch.is_engaged() || *cancel_rx.borrow() {
                    return Some(mcp_tool_error(
                        req_id,
                        "kill_switch_engaged",
                        "shell execution aborted before spawn",
                    ));
                }

                let mut cmd = if git_read_only {
                    let action = match args["action"].as_str() {
                        Some(a @ ("status" | "diff" | "log")) => a,
                        _ => {
                            return Some(mcp_tool_error(
                                req_id,
                                "invalid_params",
                                "mmmux_git action must be status, diff or log",
                            ));
                        }
                    };
                    let mut c = std::process::Command::new("git");
                    c.args(["-C", ".", "--no-pager", "--literal-pathspecs"]);
                    match action {
                        "status" => {
                            c.args(["status", "--short", "--branch"]);
                        }
                        "diff" => {
                            c.arg("diff");
                            if args["staged"].as_bool().unwrap_or(false) {
                                c.arg("--cached");
                            }
                        }
                        "log" => {
                            let n = args["max_count"].as_u64().unwrap_or(20).clamp(1, 200);
                            c.args(["log", &format!("-n{n}"), "--oneline"]);
                        }
                        _ => {}
                    }
                    if let Some(p) = args
                        .get("path")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        let expanded = match expand_full_host_path(p) {
                            Ok(ep) => ep,
                            Err(e) => return Some(mcp_tool_error(req_id, "invalid_params", e)),
                        };
                        c.arg("--").arg(expanded);
                    }
                    c
                } else {
                    let mut c = std::process::Command::new("/bin/sh");
                    c.args(["-c", command.unwrap_or("")]);
                    c
                };
                cmd.current_dir(&cwd)
                    .env("PATH", augmented_full_access_path())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .process_group(0);
                for (k, _) in std::env::vars_os() {
                    if let Some(env_name) = k.to_str()
                        && env_name.starts_with("MMMUX_")
                    {
                        cmd.env_remove(&k);
                    }
                }

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        return Some(mcp_tool_error(
                            req_id,
                            "exec_spawn_failed",
                            format!("spawn: {e}"),
                        ));
                    }
                };
                let pgid = child.id() as libc::pid_t;
                let output_limit = if background { 256 * 1024 } else { 32 * 1024 };
                let Ok((out_buf, out_handle)) =
                    spawn_nonblocking_pipe_collector(child.stdout.take(), output_limit)
                else {
                    let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                    return Some(mcp_tool_error(
                        req_id,
                        "exec_pipe_init_failed",
                        "stdout pipe init failed",
                    ));
                };
                let Ok((err_buf, err_handle)) =
                    spawn_nonblocking_pipe_collector(child.stderr.take(), output_limit)
                else {
                    let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                    return Some(mcp_tool_error(
                        req_id,
                        "exec_pipe_init_failed",
                        "stderr pipe init failed",
                    ));
                };

                let mut kill_switch_changes = runtime.guard.kill_switch.subscribe();
                let mut cancel_rx = cancel_rx;
                let deadline = timeout.map(|dur| tokio::time::Instant::now() + dur);
                let mut poll_tick = tokio::time::interval(Duration::from_millis(20));
                poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

                let (status_opt, aborted_reason) = loop {
                    if runtime.guard.kill_switch.is_engaged() {
                        let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                        break (None, Some("kill_switch_engaged"));
                    }
                    if *cancel_rx.borrow() {
                        let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                        break (None, Some("exec_cancelled"));
                    }
                    match child.try_wait() {
                        Ok(Some(st)) => break (Some(st), None),
                        Ok(None) => {}
                        Err(_) => break (None, Some("exec_wait_failed")),
                    }
                    tokio::select! {
                        _ = async { if let Some(dl) = deadline { tokio::time::sleep_until(dl).await; } }, if deadline.is_some() => {
                            let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                            break (None, Some("exec_timeout"));
                        }
                        _ = kill_switch_changes.changed() => {
                            if runtime.guard.kill_switch.is_engaged() {
                                let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                break (None, Some("kill_switch_engaged"));
                            }
                        }
                        _ = cancel_rx.changed() => {
                            if *cancel_rx.borrow() {
                                let _ = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                break (None, Some("exec_cancelled"));
                            }
                        }
                        _ = poll_tick.tick() => {}
                    }
                };
                if let Some(h) = out_handle {
                    let _ = tokio::time::timeout(Duration::from_millis(250), h).await;
                }
                if let Some(h) = err_handle {
                    let _ = tokio::time::timeout(Duration::from_millis(250), h).await;
                }
                let stdout_str = out_buf
                    .lock()
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let stderr_str = err_buf
                    .lock()
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                if let Some(reason) = aborted_reason {
                    if reason == "exec_cancelled" {
                        return Some(json!({
                            "content": [{ "type": "text", "text": "command stopped" }],
                            "structuredContent": {
                                "status": "stopped",
                                "code": "command_cancelled",
                                "pgid": pgid,
                                "stdout": stdout_str,
                                "stderr": stderr_str,
                                "full_access": true
                            }
                        }));
                    }
                    let mut text_msg = format!("command aborted: {reason}");
                    if !stdout_str.trim().is_empty() {
                        text_msg.push_str("\n--- stdout ---\n");
                        text_msg.push_str(stdout_str.trim_end());
                    }
                    if !stderr_str.trim().is_empty() {
                        text_msg.push_str("\n--- stderr ---\n");
                        text_msg.push_str(stderr_str.trim_end());
                    }
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": text_msg }],
                            "structuredContent": {
                                "ok": false,
                                "code": reason,
                                "message": format!("command aborted: {reason}"),
                                "status": if reason == "exec_timeout" { "timed_out" } else { "aborted" },
                                "exit_code": -1,
                                "stdout": stdout_str,
                                "stderr": stderr_str,
                                "full_access": true
                            }
                        }
                    }));
                }
                let code = status_opt.and_then(|s| s.code()).unwrap_or(-1);
                Some(json!({
                    "content": [{ "type": "text", "text": if stdout_str.is_empty() { stderr_str.clone() } else { stdout_str.clone() } }],
                    "structuredContent": {
                        "status": "completed",
                        "exit_code": code,
                        "stdout": stdout_str,
                        "stderr": stderr_str,
                        "full_access": true
                    }
                }))
            }
            #[cfg(not(unix))]
            {
                let _ = (runtime, cancel_rx);
                Some(mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "full access shell exec requires Unix",
                ))
            }
        }
        _ => None,
    }
}

/// Descriptor-relative (`openat` + `O_NOFOLLOW`) FS executor + OS-isolated (`sandbox-exec` + PGID)
/// child command executor requiring an explicit Gate 4/5 [`ExecAuthorizationProof`] for shell exec.
pub async fn execute_local_sandboxed_mcp_tool_with_proof(
    compiled: Value,
    runtime: &HostV2Runtime,
    exec_proof: Option<ExecAuthorizationProof>,
    cancel_rx: watch::Receiver<bool>,
) -> Value {
    let req_id = compiled.get("id").cloned().unwrap_or(Value::Null);
    let name = compiled
        .pointer("/params/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let args = compiled
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    #[cfg(not(unix))]
    let _ = (runtime, &args);

    if runtime.is_full_host_access_active(unix_now())
        && let Some(resp) =
            execute_full_host_access_tool(req_id.clone(), name, &args, runtime, cancel_rx.clone())
                .await
    {
        return resp;
    }

    match name {
        "mmmux_fs_list" => {
            #[cfg(unix)]
            {
                use rustix::fs::{AtFlags, Dir, FileType, statat};

                let Some(raw) = args.get("path").and_then(Value::as_str) else {
                    return mcp_tool_error(req_id, "invalid_params", "mmmux_fs_list requires path");
                };
                let (pinned, segs) = match resolve_workspace_root_and_rel_segments(raw, runtime) {
                    Ok(v) => v,
                    Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                };
                let dir_fd = match open_dir_chain_nofollow(&pinned, &segs, false) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let mut dir_iter = match Dir::read_from(&dir_fd) {
                    Ok(d) => d,
                    Err(e) => return mcp_tool_error(req_id, "io_error", format!("read_dir: {e}")),
                };
                let mut entries = Vec::new();
                for entry in dir_iter.by_ref().flatten() {
                    if entries.len() >= 500 {
                        break;
                    }
                    let name_bytes = entry.file_name().to_bytes();
                    if name_bytes == b"." || name_bytes == b".." {
                        continue;
                    }
                    let is_dir = statat(&dir_fd, name_bytes, AtFlags::SYMLINK_NOFOLLOW)
                        .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Directory);
                    entries.push(json!({
                        "name": String::from_utf8_lossy(name_bytes),
                        "is_dir": is_dir,
                    }));
                }
                let shown_path = if segs.is_empty() {
                    pinned.canonical_path.clone()
                } else {
                    segs.iter()
                        .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s))
                };
                json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_owned()) }],
                    "structuredContent": { "path": shown_path.display().to_string(), "entries": entries }
                })
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_list requires Unix",
                )
            }
        }
        "mmmux_fs_grep" => {
            #[cfg(unix)]
            {
                use rustix::fs::{AtFlags, Dir, FileType, statat};
                use std::io::Read as _;

                let (Some(root_raw), Some(pattern)) = (grep_root(&args), args["pattern"].as_str())
                else {
                    return mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_grep requires root or path, and pattern",
                    );
                };
                let (pinned, segs) =
                    match resolve_workspace_root_and_rel_segments(root_raw, runtime) {
                        Ok(v) => v,
                        Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                    };
                let dir_fd = match open_dir_chain_nofollow(&pinned, &segs, false) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let base_display = if segs.is_empty() {
                    pinned.canonical_path.clone()
                } else {
                    segs.iter()
                        .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s))
                };
                let mut dir_iter = match Dir::read_from(&dir_fd) {
                    Ok(d) => d,
                    Err(e) => return mcp_tool_error(req_id, "io_error", format!("read_dir: {e}")),
                };
                let mut matches = Vec::new();
                for entry in dir_iter.by_ref().flatten() {
                    if matches.len() >= 200 {
                        break;
                    }
                    let name_bytes = entry.file_name().to_bytes();
                    if name_bytes == b"." || name_bytes == b".." {
                        continue;
                    }
                    let Ok(st) = statat(&dir_fd, name_bytes, AtFlags::SYMLINK_NOFOLLOW) else {
                        continue;
                    };
                    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                        continue;
                    }
                    let entry_os =
                        std::ffi::OsString::from(String::from_utf8_lossy(name_bytes).into_owned());
                    let entry_path = base_display.join(&entry_os);
                    if SensitivePathGuard::check_path(&entry_path).is_err() {
                        continue;
                    }
                    let Ok((mut file, _)) = open_leaf_file_nofollow(&dir_fd, &entry_os) else {
                        continue;
                    };
                    let mut text = String::new();
                    if file.read_to_string(&mut text).is_ok() {
                        for (idx, line) in text.lines().enumerate() {
                            if line.contains(pattern) {
                                matches.push(json!({
                                    "path": entry_path.display().to_string(),
                                    "line": idx + 1,
                                    "text": line,
                                }));
                                if matches.len() >= 200 {
                                    break;
                                }
                            }
                        }
                    }
                }
                json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&matches).unwrap_or_else(|_| "[]".to_owned()) }],
                    "structuredContent": { "matches": matches }
                })
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_grep requires Unix",
                )
            }
        }
        "mmmux_fs_read" => {
            #[cfg(unix)]
            {
                use std::io::Read as _;

                let reads = match args.get("reads") {
                    Some(Value::Array(reads)) => reads.as_slice(),
                    None if args.get("path").is_some() => std::slice::from_ref(&args),
                    _ => {
                        return mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "mmmux_fs_read requires path or reads[]",
                        );
                    }
                };
                let mut out = Vec::new();
                for item in reads.iter().take(32) {
                    let Some(raw) = item.get("path").and_then(Value::as_str) else {
                        return mcp_tool_error(req_id, "invalid_params", "read entry missing path");
                    };
                    let (pinned, segs) = match resolve_workspace_root_and_rel_segments(raw, runtime)
                    {
                        Ok(v) => v,
                        Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                    };
                    let Some((leaf, parent_segs)) = segs.split_last() else {
                        return mcp_tool_error(
                            req_id,
                            "path_not_file",
                            "cannot read workspace root as file",
                        );
                    };
                    let parent_fd = match open_dir_chain_nofollow(&pinned, parent_segs, false) {
                        Ok(fd) => fd,
                        Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                    };
                    let (mut file, _) = match open_leaf_file_nofollow(&parent_fd, leaf) {
                        Ok(f) => f,
                        Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                    };
                    let mut text = String::new();
                    if let Err(e) = file.read_to_string(&mut text) {
                        return mcp_tool_error(req_id, "io_error", format!("read: {e}"));
                    }
                    let lines: Vec<&str> = text.lines().collect();
                    let start = item
                        .get("start_line")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .max(1) as usize;
                    let end = item
                        .get("end_line")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize)
                        .unwrap_or(lines.len())
                        .min(lines.len());
                    let slice = if start <= end && start >= 1 {
                        lines[start - 1..end].join("\n")
                    } else {
                        String::new()
                    };
                    let display_path = segs
                        .iter()
                        .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s));
                    out.push(json!({
                        "path": display_path.display().to_string(),
                        "content": slice,
                    }));
                }
                json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&out).unwrap_or_else(|_| "[]".to_owned()) }],
                    "structuredContent": { "files": out }
                })
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_read requires Unix",
                )
            }
        }
        "mmmux_fs_image" => {
            #[cfg(unix)]
            {
                use std::io::Read as _;

                let Some(raw) = args.get("path").and_then(Value::as_str) else {
                    return mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_image requires path",
                    );
                };
                let (pinned, segs) = match resolve_workspace_root_and_rel_segments(raw, runtime) {
                    Ok(v) => v,
                    Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                };
                let Some((leaf, parent_segs)) = segs.split_last() else {
                    return mcp_tool_error(
                        req_id,
                        "path_not_file",
                        "cannot read workspace root as file",
                    );
                };
                let parent_fd = match open_dir_chain_nofollow(&pinned, parent_segs, false) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let (file, _) = match open_leaf_file_nofollow(&parent_fd, leaf) {
                    Ok(f) => f,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let mut bytes = Vec::new();
                if let Err(e) = file
                    .take((MAX_FS_IMAGE_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                {
                    return mcp_tool_error(req_id, "io_error", format!("read: {e}"));
                }
                let display_path = segs
                    .iter()
                    .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s));
                match build_fs_image_mcp_result(
                    &display_path.display().to_string(),
                    &bytes,
                    &display_path,
                ) {
                    Ok(val) => val,
                    Err((code, msg)) => mcp_tool_error(req_id, code, msg),
                }
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_image requires Unix",
                )
            }
        }
        "mmmux_fs_write" => {
            #[cfg(unix)]
            {
                use rustix::fs::{Mode, OFlags, openat};
                use std::io::Write as _;
                use std::os::unix::ffi::OsStrExt as _;

                let (Some(raw), Some(content)) = (
                    args.get("path").and_then(Value::as_str),
                    args.get("content").and_then(Value::as_str),
                ) else {
                    return mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_write requires path and content",
                    );
                };
                let overwrite = args
                    .get("overwrite")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (pinned, segs) = match resolve_workspace_root_and_rel_segments(raw, runtime) {
                    Ok(v) => v,
                    Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                };
                let root_lease = match runtime.guard.acquire_root_write_lease_pinned(&pinned) {
                    Ok(l) => l,
                    Err(e) => return mcp_tool_error(req_id, "workspace_root_revoked", e),
                };
                let Some((leaf, parent_segs)) = segs.split_last() else {
                    return mcp_tool_error(
                        req_id,
                        "path_not_file",
                        "cannot write workspace root as file",
                    );
                };
                let parent_fd = match open_dir_chain_nofollow(&pinned, parent_segs, true) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let parent_stat = match rustix::fs::fstat(&parent_fd) {
                    Ok(s) => s,
                    Err(e) => {
                        return mcp_tool_error(req_id, "io_error", format!("fstat parent: {e}"));
                    }
                };
                let dir_lock = runtime
                    .dir_mutation_lock_for(stat_dev_u64(&parent_stat), stat_ino_u64(&parent_stat));
                let lock_guard = dir_lock.lock_owned().await;

                let display_path = segs
                    .iter()
                    .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s));
                let leaf_owned = leaf.clone();
                let content_bytes = content.as_bytes().to_vec();
                let display_for_err = display_path.clone();
                let write_res = tokio::task::spawn_blocking(move || {
                    let _root_lease = root_lease;
                    let _dir_lock_guard = lock_guard;
                    if !overwrite {
                        let mut file: std::fs::File = match openat(
                            &parent_fd,
                            leaf_owned.as_bytes(),
                            OFlags::CREATE
                                | OFlags::EXCL
                                | OFlags::WRONLY
                                | OFlags::NOFOLLOW
                                | OFlags::CLOEXEC,
                            Mode::from_raw_mode(0o644),
                        ) {
                            Ok(fd) => std::fs::File::from(fd),
                            Err(rustix::io::Errno::EXIST) => {
                                return Err((
                                    "already_exists".to_owned(),
                                    format!(
                                        "file '{}' exists and overwrite=false",
                                        display_for_err.display()
                                    ),
                                ));
                            }
                            Err(rustix::io::Errno::LOOP) => {
                                return Err((
                                    "symlink_not_allowed".to_owned(),
                                    "symbolic links are forbidden inside authorized workspace"
                                        .to_owned(),
                                ));
                            }
                            Err(e) => {
                                return Err(("io_error".to_owned(), format!("openat create: {e}")));
                            }
                        };
                        let created_st = rustix::fs::fstat(&file)
                            .map_err(|e| ("io_error".to_owned(), format!("fstat created: {e}")))?;
                        let mut fail_cleanup = TempFileUnlinkGuard::new(
                            &parent_fd,
                            leaf_owned.as_bytes().to_vec(),
                            stat_dev_u64(&created_st),
                            stat_ino_u64(&created_st),
                        );
                        file.write_all(&content_bytes)
                            .and_then(|()| file.sync_all())
                            .map_err(|e| ("io_error".to_owned(), format!("write: {e}")))?;
                        fail_cleanup.disarm();
                        let _ = parent_fd.sync_all();
                        Ok(())
                    } else {
                        commit_atomic_temp_in_dir(
                            &parent_fd,
                            &leaf_owned,
                            &content_bytes,
                            None,
                            false,
                        )
                    }
                })
                .await;

                match write_res {
                    Ok(Ok(())) => {}
                    Ok(Err((code, msg))) => return mcp_tool_error(req_id, &code, msg),
                    Err(e) => {
                        return mcp_tool_error(req_id, "io_error", format!("join write: {e}"));
                    }
                }

                json!({
                    "content": [{ "type": "text", "text": format!("wrote {} bytes to {}", content.len(), display_path.display()) }],
                    "structuredContent": { "ok": true, "path": display_path.display().to_string(), "bytes": content.len() }
                })
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_write requires Unix",
                )
            }
        }
        "mmmux_fs_edit" => {
            #[cfg(unix)]
            {
                use std::io::Read as _;

                let (Some(raw), Some(old_s), Some(new_s)) = (
                    args.get("path").and_then(Value::as_str),
                    args.get("old_text")
                        .or_else(|| args.get("old_string"))
                        .and_then(Value::as_str),
                    args.get("new_text")
                        .or_else(|| args.get("new_string"))
                        .and_then(Value::as_str),
                ) else {
                    return mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_edit requires path and an old/new text pair",
                    );
                };
                if old_s.is_empty() {
                    return mcp_tool_error(
                        req_id,
                        "invalid_params",
                        "mmmux_fs_edit requires non-empty old_string",
                    );
                }
                let replace_all = args
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (pinned, segs) = match resolve_workspace_root_and_rel_segments(raw, runtime) {
                    Ok(v) => v,
                    Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                };
                let root_lease = match runtime.guard.acquire_root_write_lease_pinned(&pinned) {
                    Ok(l) => l,
                    Err(e) => return mcp_tool_error(req_id, "workspace_root_revoked", e),
                };
                let Some((leaf, parent_segs)) = segs.split_last() else {
                    return mcp_tool_error(
                        req_id,
                        "path_not_file",
                        "cannot edit workspace root as file",
                    );
                };
                let parent_fd = match open_dir_chain_nofollow(&pinned, parent_segs, false) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let parent_stat = match rustix::fs::fstat(&parent_fd) {
                    Ok(s) => s,
                    Err(e) => {
                        return mcp_tool_error(req_id, "io_error", format!("fstat parent: {e}"));
                    }
                };
                let dir_lock = runtime
                    .dir_mutation_lock_for(stat_dev_u64(&parent_stat), stat_ino_u64(&parent_stat));
                let lock_guard = dir_lock.lock_owned().await;

                let leaf_owned = leaf.clone();
                let old_owned = old_s.to_owned();
                let new_owned = new_s.to_owned();
                let edit_res = tokio::task::spawn_blocking(move || {
                    let _root_lease = root_lease;
                    let _dir_lock_guard = lock_guard;
                    let (mut file, orig_stat) = open_leaf_file_nofollow(&parent_fd, &leaf_owned)?;
                    let mut text = String::new();
                    file.read_to_string(&mut text)
                        .map_err(|e| ("io_error".to_owned(), format!("read: {e}")))?;
                    drop(file);

                    let match_count = text.matches(&old_owned).count();
                    if match_count == 0 {
                        return Err((
                            "edit_no_match".to_owned(),
                            "old_string not found in file".to_owned(),
                        ));
                    }
                    if match_count > 1 && !replace_all {
                        return Err((
                            "edit_ambiguous_multiple_matches".to_owned(),
                            format!("old_string matched {match_count} times; set replace_all=true"),
                        ));
                    }
                    let updated = if replace_all {
                        text.replace(&old_owned, &new_owned)
                    } else {
                        text.replacen(&old_owned, &new_owned, 1)
                    };
                    commit_atomic_temp_in_dir(
                        &parent_fd,
                        &leaf_owned,
                        updated.as_bytes(),
                        Some(&orig_stat),
                        false,
                    )
                })
                .await;

                match edit_res {
                    Ok(Ok(())) => {}
                    Ok(Err((code, msg))) => return mcp_tool_error(req_id, &code, msg),
                    Err(e) => return mcp_tool_error(req_id, "io_error", format!("join edit: {e}")),
                }
                let display_path = segs
                    .iter()
                    .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s));
                json!({
                    "content": [{ "type": "text", "text": format!("edited {}", display_path.display()) }],
                    "structuredContent": { "ok": true, "path": display_path.display().to_string() }
                })
            }
            #[cfg(not(unix))]
            {
                mcp_tool_error(
                    req_id,
                    "unsupported_platform",
                    "descriptor-relative fs_edit requires Unix",
                )
            }
        }
        "mmmux_inspect" => {
            const MAX_AUTO_ENRICH: usize = 5;
            const MAX_EXPLICIT_ENRICH: usize = 10;

            let authorized_workspaces = match runtime.guard.authorized_workspaces.lock() {
                Ok(roots) => roots.clone(),
                Err(_) => {
                    return mcp_tool_error(req_id, "guard_error", "workspace lock unavailable");
                }
            };
            let now_unix = unix_now();
            let hostname = local_hostname();
            let full_access_enabled = runtime.is_full_host_access_active(now_unix);
            let (guard_mode, kill_switch) =
                derive_guard_mode(runtime, now_unix, &authorized_workspaces);
            #[cfg(unix)]
            let running_exec_commands = match runtime.active_exec_commands.lock() {
                Ok(active) => active.len(),
                Err(_) => {
                    return mcp_tool_error(
                        req_id,
                        "internal_error",
                        "active task count unavailable",
                    );
                }
            };
            #[cfg(not(unix))]
            let running_exec_commands = 0usize;
            let mut working_sessions = 0usize;

            let targets = parse_string_list_arg(&args, "targets");
            let status_filter = parse_string_list_arg(&args, "status_filter");
            let local_only = args
                .get("local_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_tail_lines = args
                .get("include_tail_lines")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(80) as usize;
            let include_git = args
                .get("include_git")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut status = json!({
                "device_id": runtime.local_device_id.as_deref().unwrap_or("dev_local"),
                "hostname": hostname,
                "os_arch": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                "version": mmmux_core::brand::BRAND_VERSION,
                "authorized_workspaces": authorized_workspaces,
                "running_tasks": running_exec_commands,
                "running_exec_commands": running_exec_commands,
                "working_sessions": working_sessions,
                "full_access_enabled": full_access_enabled,
                "guard_mode": guard_mode,
                "kill_switch": kill_switch,
                "relay_rtt_ms": runtime.ipc_state.relay_rtt_ms(),
            });
            let health_matrix = runtime.kernel_registry.kernel_health_matrix().await;
            let mut local_backends: Vec<String> = health_matrix
                .into_iter()
                .filter(|h| h.available)
                .map(|h| h.kernel.as_str().to_owned())
                .collect();
            let hc_snap_opt = discover_hc_adapter(runtime)
                .ok()
                .and_then(|hc| hc.ls_json().ok().map(|snap| (hc, snap)));
            if hc_snap_opt.is_some() && !local_backends.iter().any(|b| b == "hc") {
                local_backends.insert(0, "hc".to_owned());
            }
            if let Some(obj) = status.as_object_mut() {
                obj.insert("local_backends".to_owned(), json!(local_backends));
            }
            if let Some((hc, snap)) = hc_snap_opt
                && let Some(obj) = status.as_object_mut()
            {
                let machines: Vec<Value> = snap
                    .machines
                    .iter()
                    .map(|m| json!({ "name": m.name, "state": m.state }))
                    .collect();
                let total_terminals = snap.terminals.len();
                let selected: Vec<(&HcTerminalInfo, &'static str, String)> = snap
                    .terminals
                    .iter()
                    .filter_map(|t| {
                        let (topology, host_machine) = t.topology_info(&hostname, &snap.machines);
                        if local_only && topology != "local" {
                            return None;
                        }
                        if !terminal_matches_targets(t, &targets) {
                            return None;
                        }
                        if !terminal_matches_status_filter(t, &status_filter) {
                            return None;
                        }
                        Some((t, topology, host_machine))
                    })
                    .collect();
                let filtered_terminals = selected.len();
                let allow_all_enrichment = selected.len() <= MAX_AUTO_ENRICH
                    || (!targets.is_empty() && selected.len() <= MAX_EXPLICIT_ENRICH);
                // Even when > MAX_AUTO_ENRICH terminals exist (e.g. 20 idle zsh panes),
                // always prioritize enriching active working/blocked terminals (up to MAX_AUTO_ENRICH).
                let mut active_enriched_count = 0usize;
                let terminals: Vec<Value> = selected
                    .into_iter()
                    .map(|(raw_t, topology, host_machine)| {
                        let is_active_session = matches!(
                            raw_t.status.as_deref(),
                            Some("working" | "blocked" | "needs_input")
                        );
                        if is_active_session {
                            working_sessions += 1;
                        }
                        let should_enrich = if allow_all_enrichment {
                            true
                        } else if is_active_session && active_enriched_count < MAX_AUTO_ENRICH {
                            active_enriched_count += 1;
                            true
                        } else {
                            false
                        };
                        let mut enriched = raw_t.clone();
                        if should_enrich && let Ok(detail) = hc.get_json(&enriched.address) {
                            enriched.merge_detail(detail);
                        }
                        let mut entry = hc_terminal_public_json(&enriched);
                        if let Some(map) = entry.as_object_mut() {
                            map.insert("topology".to_owned(), json!(topology));
                            map.insert("host_machine".to_owned(), json!(host_machine));
                            if should_enrich && include_tail_lines > 0 {
                                let tail_skip_reason = if full_access_enabled {
                                    None
                                } else if topology != "local" {
                                    Some("remote_terminal")
                                } else if let Some(cwd) = enriched
                                    .cwd
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    match authorize_git_cwd(cwd, false, &authorized_workspaces) {
                                        Ok(_) => None,
                                        Err("unauthorized_workspace") => {
                                            Some("cwd_outside_authorized_workspace")
                                        }
                                        Err(other) => Some(other),
                                    }
                                } else {
                                    Some("missing_cwd")
                                };
                                if let Some(reason) = tail_skip_reason {
                                    map.insert("tail_skipped_reason".to_owned(), json!(reason));
                                } else {
                                    let tail = hc
                                        .read_tail(&enriched.address, include_tail_lines)
                                        .map(|raw| {
                                            mmmux_core::secret_redactor::redact_terminal_tail(
                                                &raw,
                                                include_tail_lines,
                                                8192,
                                            )
                                        })
                                        .unwrap_or_default();
                                    map.insert("tail".to_owned(), json!(tail));
                                }
                            }
                            if should_enrich && include_git {
                                let git_val = if topology != "local" {
                                    json!({ "ok": false, "reason": "remote_terminal_not_local_fs" })
                                } else if let Some(cwd) = enriched.cwd.as_deref() {
                                    collect_bounded_git_snapshot(
                                        cwd,
                                        full_access_enabled,
                                        &authorized_workspaces,
                                    )
                                } else {
                                    json!({ "ok": false, "reason": "missing_cwd" })
                                };
                                map.insert("git".to_owned(), git_val);
                            }
                        }
                        entry
                    })
                    .collect();
                if !allow_all_enrichment && (include_tail_lines > 0 || include_git) {
                    obj.insert(
                        "enrichment_skipped_reason".to_owned(),
                        json!("too_many_terminals"),
                    );
                }
                obj.insert("total_terminals".to_owned(), json!(total_terminals));
                obj.insert("filtered_terminals".to_owned(), json!(filtered_terminals));
                obj.insert("working_sessions".to_owned(), json!(working_sessions));
                obj.insert(
                    "running_tasks".to_owned(),
                    json!(running_exec_commands + working_sessions),
                );
                obj.insert("hc_machines".to_owned(), Value::Array(machines));
                obj.insert("hc_terminals".to_owned(), Value::Array(terminals));
            }
            let include_ended = args
                .get("include_ended")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(obj) = status.as_object_mut() {
                let all_kernel_sessions = runtime.kernel_registry.list_all_sessions().await;
                let filtered_non_hc: Vec<mmmux_core::session_kernel::KernelSessionSnapshot> =
                    all_kernel_sessions
                        .into_iter()
                        .filter(|s| s.kernel != mmmux_core::session_kernel::KernelKind::HerdrCore)
                        .filter(|s| {
                            include_ended
                                || !matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
                        })
                        .filter(|s| {
                            if targets.is_empty() {
                                return true;
                            }
                            targets.iter().any(|raw_t| {
                                let t = raw_t.trim();
                                s.session_id.as_str() == t
                                    || s.native_id == t
                                    || s.title.as_deref() == Some(t)
                            })
                        })
                        .filter(|s| {
                            if status_filter.is_empty() {
                                return true;
                            }
                            status_filter.iter().any(|raw_f| {
                                let f = raw_f.trim().to_ascii_lowercase();
                                s.exec_status.eq_ignore_ascii_case(&f)
                                    || s.lifecycle_state.eq_ignore_ascii_case(&f)
                            })
                        })
                        .collect();
                let allow_kernel_enrich = filtered_non_hc.len() <= MAX_AUTO_ENRICH
                    || (!targets.is_empty() && filtered_non_hc.len() <= MAX_EXPLICIT_ENRICH);
                let mut kernel_sessions_json = Vec::with_capacity(filtered_non_hc.len());
                for s in filtered_non_hc {
                    let safe_title = s
                        .title
                        .as_deref()
                        .map(|t| mmmux_core::secret_redactor::redact_and_truncate_summary(t).0);
                    let safe_summary = s
                        .compact_summary
                        .as_deref()
                        .map(|m| mmmux_core::secret_redactor::redact_and_truncate_summary(m).0);
                    let mut entry = json!({
                        "session_id": s.session_id.as_str(),
                        "kernel": s.kernel.as_str(),
                        "native_id": s.native_id,
                        "title": safe_title,
                        "agent_kind": s.agent_kind,
                        "cwd": s.cwd,
                        "lifecycle_state": s.lifecycle_state,
                        "exec_status": s.exec_status,
                        "status_confidence": s.status_confidence.as_str(),
                        "compact_summary": safe_summary,
                        "enrollment_mode": s.enrollment_mode.as_str(),
                        "parent_session_id": s.parent_session_id.as_ref().map(|p| p.as_str()),
                    });
                    if allow_kernel_enrich
                        && (include_tail_lines > 0 || include_git)
                        && let Some(map) = entry.as_object_mut()
                    {
                        let cwd_auth = if full_access_enabled {
                            Ok(())
                        } else if let Some(cwd) =
                            s.cwd.as_deref().map(str::trim).filter(|v| !v.is_empty())
                        {
                            match authorize_git_cwd(cwd, false, &authorized_workspaces) {
                                Ok(_) => Ok(()),
                                Err("unauthorized_workspace") => {
                                    Err("cwd_outside_authorized_workspace")
                                }
                                Err(other) => Err(other),
                            }
                        } else {
                            Err("missing_cwd")
                        };
                        if include_tail_lines > 0 {
                            match cwd_auth {
                                Err(reason) => {
                                    map.insert("tail_skipped_reason".to_owned(), json!(reason));
                                }
                                Ok(()) => {
                                    let tail = runtime
                                        .kernel_registry
                                        .read_tail(&s.session_id, include_tail_lines)
                                        .await
                                        .map(|raw| {
                                            mmmux_core::secret_redactor::redact_terminal_tail(
                                                &raw,
                                                include_tail_lines,
                                                8192,
                                            )
                                        })
                                        .unwrap_or_default();
                                    map.insert("tail".to_owned(), json!(tail));
                                }
                            }
                        }
                        if include_git {
                            let git_val = if let Some(cwd) = s.cwd.as_deref() {
                                collect_bounded_git_snapshot(
                                    cwd,
                                    full_access_enabled,
                                    &authorized_workspaces,
                                )
                            } else {
                                json!({ "ok": false, "reason": "missing_cwd" })
                            };
                            map.insert("git".to_owned(), git_val);
                        }
                    }
                    kernel_sessions_json.push(entry);
                }
                obj.insert(
                    "kernel_sessions".to_owned(),
                    Value::Array(kernel_sessions_json),
                );
            }
            json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&status).unwrap_or_default() }],
                "structuredContent": status,
            })
        }
        "mmmux_skill" => execute_mmmux_skill_tool(req_id, &args),
        "mmmux_methods" => execute_mmmux_methods_tool(),
        "mmmux_since" => execute_mmmux_since_tool(&args, runtime).await,
        "mmmux_prompt" => {
            let caller = compiled
                .pointer("/params/caller_principal")
                .or_else(|| args.get("caller_principal"))
                .and_then(Value::as_str);
            execute_mmmux_prompt_tool(req_id, &args, runtime, caller).await
        }
        "mmmux_tell" => execute_mmmux_tell_tool(req_id, args.clone(), &args, runtime).await,
        "mmmux_spawn" => {
            let caller = compiled
                .pointer("/params/caller_principal")
                .or_else(|| args.get("caller_principal"))
                .and_then(Value::as_str);
            execute_mmmux_spawn_tool(req_id, &args, runtime, caller).await
        }
        "mmmux_stop" => {
            let caller = compiled
                .pointer("/params/caller_principal")
                .or_else(|| args.get("caller_principal"))
                .and_then(Value::as_str);
            execute_mmmux_stop_tool(req_id, &args, runtime, caller).await
        }
        "mmmux_consult" => {
            let caller = compiled
                .pointer("/params/caller_principal")
                .or_else(|| args.get("caller_principal"))
                .and_then(Value::as_str);
            execute_mmmux_consult_tool(req_id, &args, runtime, caller).await
        }
        "mmmux_call" => {
            let caller = compiled
                .pointer("/params/caller_principal")
                .or_else(|| args.get("caller_principal"))
                .and_then(Value::as_str);
            execute_mmmux_call_tool(req_id, &args, runtime, caller).await
        }
        "mmmux_fs_patch" => {
            #[cfg(unix)]
            {
                match patch::apply(&args, runtime, cancel_rx).await {
                    Ok(files) => json!({
                        "content": [{ "type": "text", "text": format!("Applied patch to {} files", files.len()) }],
                        "structuredContent": { "ok": true, "files": files },
                    }),
                    Err((code, message)) => mcp_tool_error(req_id, code, message),
                }
            }
            #[cfg(not(unix))]
            mcp_tool_error(
                req_id,
                "unsupported_platform",
                "descriptor-relative fs_patch requires Unix",
            )
        }
        "mmmux_exec_start" | "mmmux_exec" | "mmmux_git" => {
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::io::AsRawFd as _;
                use std::os::unix::process::CommandExt as _;

                let background = name == "mmmux_exec_start";
                let git_read_only = name == "mmmux_git";
                let (cwd, shell, timeout) = if background {
                    let Some(command) = args["command"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return mcp_tool_error(
                            req_id,
                            "invalid_params",
                            "mmmux_exec_start requires a non-empty command",
                        );
                    };
                    let cwd = match workspace_command_dir(&args, runtime) {
                        Ok(path) => path,
                        Err((code, message)) => return mcp_tool_error(req_id, code, message),
                    };
                    (cwd, Some(command), None)
                } else {
                    let cwd = match workspace_command_dir(&args, runtime) {
                        Ok(path) => path,
                        Err((code, message)) => return mcp_tool_error(req_id, code, message),
                    };
                    if git_read_only {
                        (cwd, None, Some(Duration::from_secs(30)))
                    } else {
                        let (command, timeout) = match synchronous_command(&args) {
                            Ok(command) => command,
                            Err(message) => {
                                return mcp_tool_error(req_id, "invalid_params", message);
                            }
                        };
                        (cwd, Some(command), Some(timeout))
                    }
                };
                let git = if git_read_only {
                    let git = match GitInspection::parse(&args, &cwd) {
                        Ok(git) => git,
                        Err(message) => return mcp_tool_error(req_id, "invalid_params", message),
                    };
                    if let Some(path) = &git.path
                        && let Err(message) = resolve_workspace_root_and_rel_segments(
                            &path.to_string_lossy(),
                            runtime,
                        )
                    {
                        return mcp_tool_error(req_id, "path_denied", message);
                    }
                    Some(git)
                } else {
                    None
                };
                let (pinned, segs) = match resolve_workspace_root_and_rel_segments(
                    &cwd.to_string_lossy(),
                    runtime,
                ) {
                    Ok(v) => v,
                    Err(e) => return mcp_tool_error(req_id, "path_denied", e),
                };
                let canon_root = if segs.is_empty() {
                    pinned.canonical_path.clone()
                } else {
                    segs.iter()
                        .fold(pinned.canonical_path.clone(), |acc, s| acc.join(s))
                };
                if let Some(command) = shell
                    && !exec_proof.as_ref().is_some_and(|proof| {
                        proof.command == command && proof.canon_root == canon_root
                    })
                {
                    return mcp_tool_error(
                        req_id,
                        "exec_approval_required",
                        "shell execution requires Gate 4 or Gate 5 proof for this command and workspace root",
                    );
                }

                if !Path::new("/usr/bin/sandbox-exec").is_file() {
                    return mcp_tool_error(
                        req_id,
                        "exec_isolation_unavailable",
                        "/usr/bin/sandbox-exec is required for OS filesystem isolation",
                    );
                }

                let cwd_dir_fd = match open_dir_chain_nofollow(&pinned, &segs, false) {
                    Ok(fd) => fd,
                    Err((code, msg)) => return mcp_tool_error(req_id, &code, msg),
                };
                let cwd_stat = match rustix::fs::fstat(&cwd_dir_fd) {
                    Ok(st) => st,
                    Err(e) => {
                        return mcp_tool_error(
                            req_id,
                            "workspace_root_replaced",
                            format!("fstat cwd: {e}"),
                        );
                    }
                };

                let run_tmp = match PerRunTempDir::create() {
                    Ok(t) => t,
                    Err(e) => return mcp_tool_error(req_id, "exec_spawn_failed", e),
                };
                let cargo_home = run_tmp.path.join("cargo");
                let _ = rustix::fs::mkdirat(
                    &run_tmp.dir_fd,
                    &b"cargo"[..],
                    rustix::fs::Mode::from_raw_mode(0o700),
                );
                let git_binary = if git_read_only {
                    let Some(path) = macos_git_binary() else {
                        return mcp_tool_error(
                            req_id,
                            "git_unavailable",
                            "install Xcode or its Command Line Tools to run Git inspection",
                        );
                    };
                    Some(path)
                } else {
                    None
                };
                let (sbpl, sbpl_params) = match build_macos_sandbox_profile(
                    if git_read_only {
                        &pinned.canonical_path
                    } else {
                        &canon_root
                    },
                    &run_tmp.path,
                    git_binary.as_deref(),
                ) {
                    Ok(s) => s,
                    Err(e) => return mcp_tool_error(req_id, "exec_isolation_unavailable", e),
                };

                let mut kill_switch_changes = runtime.guard.kill_switch.subscribe();
                let exec_seq = runtime.next_exec_seq.fetch_add(1, Ordering::Relaxed);
                let (revoke_cancel_tx, mut revoke_cancel_rx) = watch::channel(false);
                let (reaped_tx, _) = watch::channel(false);

                let mut child = {
                    let pinned_guard = match runtime.guard.pinned_workspaces.read() {
                        Ok(g) => g,
                        Err(_) => {
                            return mcp_tool_error(
                                req_id,
                                "exec_spawn_failed",
                                "poisoned pinned_workspaces lock",
                            );
                        }
                    };
                    let still_authorized = pinned_guard
                        .get(&pinned.canonical_path)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &pinned))
                        && exec_proof
                            .as_ref()
                            .is_none_or(|proof| Arc::ptr_eq(&proof.pinned_root, &pinned));
                    if !still_authorized {
                        return mcp_tool_error(
                            req_id,
                            "workspace_root_revoked",
                            "workspace root authorization was revoked or replaced before exec",
                        );
                    }
                    // Re-walk authorized root from `/` with O_NOFOLLOW and verify `(st_dev, st_ino)`
                    // STILL matches the pinned workspace root FD before spawning `/usr/bin/sandbox-exec`.
                    match walk_dir_from_slash_nofollow(&pinned.canonical_path) {
                        Ok((_, _, cur_dev, cur_ino))
                            if cur_dev == pinned.dev && cur_ino == pinned.ino => {}
                        Ok(_) | Err(_) => {
                            return mcp_tool_error(
                                req_id,
                                "workspace_root_replaced",
                                "authorized workspace root changed or replaced with symlink before exec",
                            );
                        }
                    }
                    if !segs.is_empty() {
                        match walk_dir_from_slash_nofollow(&canon_root) {
                            Ok((_, _, sub_dev, sub_ino))
                                if sub_dev == stat_dev_u64(&cwd_stat)
                                    && sub_ino == stat_ino_u64(&cwd_stat) => {}
                            _ => {
                                return mcp_tool_error(
                                    req_id,
                                    "workspace_root_replaced",
                                    "execution subdirectory swapped or inaccessible before exec",
                                );
                            }
                        }
                    }
                    if runtime.guard.kill_switch.is_engaged() || *cancel_rx.borrow() {
                        return mcp_tool_error(
                            req_id,
                            "kill_switch_engaged",
                            "shell execution aborted before spawn",
                        );
                    }

                    let fchdir_fd = match cwd_dir_fd.try_clone() {
                        Ok(fd) => fd,
                        Err(e) => {
                            return mcp_tool_error(
                                req_id,
                                "exec_spawn_failed",
                                format!("dup cwd fd: {e}"),
                            );
                        }
                    };
                    let mut cmd = std::process::Command::new("/usr/bin/sandbox-exec");
                    for (k, v) in &sbpl_params {
                        cmd.arg("-D").arg(format!("{k}={v}"));
                    }
                    cmd.arg("-p").arg(&sbpl).env_clear();
                    if let (Some(git), Some(git_binary)) = (&git, &git_binary) {
                        cmd.arg(git_binary);
                        git.add_command_args(&mut cmd, &cwd);
                        cmd.env("GIT_OPTIONAL_LOCKS", "0")
                            .env("GIT_NO_LAZY_FETCH", "1")
                            .env(
                                "GIT_CEILING_DIRECTORIES",
                                pinned.canonical_path.parent().unwrap_or(Path::new("/")),
                            );
                    } else if let Some(command) = shell {
                        cmd.args(["/bin/sh", "-c", command]);
                    }
                    cmd.env(
                        "PATH",
                        "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
                    )
                    .env("HOME", &run_tmp.path)
                    .env("TMPDIR", &run_tmp.path)
                    .env("CARGO_HOME", &cargo_home)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "credential.helper")
                    .env("GIT_CONFIG_VALUE_0", "")
                    .env("LANG", "en_US.UTF-8")
                    .env("TERM", "dumb")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .process_group(0);
                    unsafe {
                        cmd.pre_exec(move || {
                            if libc::fchdir(fchdir_fd.as_raw_fd()) == -1 {
                                return Err(std::io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }

                    let c = match cmd.spawn() {
                        Ok(c) => c,
                        Err(e) => {
                            return mcp_tool_error(
                                req_id,
                                "exec_spawn_failed",
                                format!("spawn: {e}"),
                            );
                        }
                    };
                    let pgid = c.id() as libc::pid_t;
                    if let Ok(mut active) = runtime.active_exec_commands.lock() {
                        active.insert(
                            exec_seq,
                            ActiveExecHandle {
                                workspace_root: pinned.canonical_path.clone(),
                                pgid: (pgid > 1).then_some(pgid),
                                cancel_tx: revoke_cancel_tx,
                                reaped_tx,
                            },
                        );
                    }
                    drop(pinned_guard);
                    c
                };

                let pgid = child.id() as libc::pid_t;
                if pgid <= 1 {
                    let _ = child.kill();
                    let _ = child.wait();
                    return mcp_tool_error(
                        req_id,
                        "exec_spawn_failed",
                        "invalid child process group id",
                    );
                }
                let output_limit = if background { 256 * 1024 } else { 32 * 1024 };
                let (out_buf, out_handle) =
                    match spawn_nonblocking_pipe_collector(child.stdout.take(), output_limit) {
                        Ok(v) => v,
                        Err(e) => {
                            let confirmed =
                                terminate_and_verify_pgid(pgid, &mut child, false).await;
                            if confirmed
                                && let Ok(mut map) = runtime.active_exec_commands.lock()
                                && let Some(entry) = map.remove(&exec_seq)
                            {
                                let _ = entry.reaped_tx.send(true);
                            }
                            return mcp_tool_error(req_id, "exec_pipe_init_failed", e);
                        }
                    };
                let (err_buf, err_handle) =
                    match spawn_nonblocking_pipe_collector(child.stderr.take(), output_limit) {
                        Ok(v) => v,
                        Err(e) => {
                            if let Some(h) = out_handle {
                                h.abort();
                            }
                            let confirmed =
                                terminate_and_verify_pgid(pgid, &mut child, false).await;
                            if confirmed
                                && let Ok(mut map) = runtime.active_exec_commands.lock()
                                && let Some(entry) = map.remove(&exec_seq)
                            {
                                let _ = entry.reaped_tx.send(true);
                            }
                            return mcp_tool_error(req_id, "exec_pipe_init_failed", e);
                        }
                    };

                // Dedicated supervisor task owns `child`, signals, and reaping so dropping
                // the caller future never emits a false `reaped=true` or leaves a live pgid.
                let active_map = Arc::clone(&runtime.active_exec_commands);
                let (mut res_tx, res_rx) = tokio::sync::oneshot::channel::<Value>();
                let req_id_sup = req_id.clone();
                let mut cancel_rx_sup = cancel_rx.clone();
                let git_action = git.as_ref().map(|git| git.action);
                let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
                tokio::spawn(async move {
                    let _run_tmp = run_tmp;
                    let mut final_res: Option<Value> = None;
                    let mut confirmed_exit = false;

                    loop {
                        let exited_nonblock = {
                            let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
                            let rc = unsafe {
                                libc::waitid(
                                    libc::P_PID,
                                    pgid as libc::id_t,
                                    &mut si,
                                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                                )
                            };
                            rc == 0 && si.si_pid == pgid
                        };

                        if exited_nonblock {
                            match child.try_wait() {
                                Ok(Some(status)) => {
                                    let stdout_s = drain_pipe_collector(
                                        Arc::clone(&out_buf),
                                        out_handle,
                                        Duration::from_millis(250),
                                        output_limit,
                                    )
                                    .await;
                                    let stderr_s = drain_pipe_collector(
                                        Arc::clone(&err_buf),
                                        err_handle,
                                        Duration::from_millis(250),
                                        output_limit,
                                    )
                                    .await;
                                    if pgid_is_alive(pgid)
                                        && !terminate_and_verify_pgid(pgid, &mut child, true).await
                                    {
                                        final_res = Some(json!({
                                            "isError": true,
                                            "content": [{ "type": "text", "text": format!("process group {pgid} survived leader exit") }],
                                            "structuredContent": {
                                                "ok": false,
                                                "status": "stop_unconfirmed",
                                                "code": "stop_unconfirmed",
                                                "pgid": pgid
                                            }
                                        }));
                                        break;
                                    }
                                    confirmed_exit = !pgid_is_alive(pgid);
                                    let code = status.code().unwrap_or(-1);
                                    if !background {
                                        final_res = Some(workspace_process_result(
                                            &canon_root,
                                            "completed",
                                            code,
                                            stdout_s,
                                            stderr_s,
                                            git_action,
                                        ));
                                        break;
                                    }
                                    let (stdout_s, _) = stdout_s;
                                    let (stderr_s, _) = stderr_s;
                                    let combined = if stderr_s.is_empty() {
                                        stdout_s
                                    } else if stdout_s.is_empty() {
                                        stderr_s
                                    } else {
                                        format!("{stdout_s}\n{stderr_s}")
                                    };
                                    final_res = Some(json!({
                                        "content": [{ "type": "text", "text": combined }],
                                        "structuredContent": {
                                            "status": "completed",
                                            "exit_code": code,
                                            "output": combined
                                        }
                                    }));
                                    break;
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    confirmed_exit =
                                        terminate_and_verify_pgid(pgid, &mut child, false).await;
                                    final_res = Some(mcp_tool_error(
                                        req_id_sup.clone(),
                                        "exec_wait_failed",
                                        format!("wait: {e}"),
                                    ));
                                    break;
                                }
                            }
                        }

                        tokio::select! {
                            _ = async { if let Some(deadline) = deadline { tokio::time::sleep_until(deadline).await; } }, if deadline.is_some() => {
                                confirmed_exit = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                let stdout = drain_pipe_collector(out_buf, out_handle, Duration::from_millis(250), output_limit).await;
                                let stderr = drain_pipe_collector(err_buf, err_handle, Duration::from_millis(250), output_limit).await;
                                final_res = Some(if confirmed_exit {
                                    workspace_process_result(&canon_root, "timed_out", -1, stdout, stderr, git_action)
                                } else {
                                    mcp_tool_error(req_id_sup.clone(), "stop_unconfirmed", format!("process group {pgid} exit unconfirmed after timeout"))
                                });
                                break;
                            }
                            _ = async {
                                tokio::select! {
                                    _ = cancel_rx_sup.changed() => {}
                                    _ = kill_switch_changes.changed() => {}
                                }
                            } => {
                                confirmed_exit = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                let _ = drain_pipe_collector(out_buf, out_handle, Duration::from_millis(250), output_limit).await;
                                let _ = drain_pipe_collector(err_buf, err_handle, Duration::from_millis(250), output_limit).await;
                                final_res = Some(if confirmed_exit {
                                    json!({
                                        "content": [{ "type": "text", "text": "command stopped" }],
                                        "structuredContent": {
                                            "status": "stopped",
                                            "code": "command_cancelled",
                                            "pgid": pgid
                                        }
                                    })
                                } else {
                                    json!({
                                        "isError": true,
                                        "content": [{ "type": "text", "text": format!("process group {pgid} exit unconfirmed") }],
                                        "structuredContent": {
                                            "ok": false,
                                            "status": "stop_unconfirmed",
                                            "code": "stop_unconfirmed",
                                            "pgid": pgid
                                        }
                                    })
                                });
                                break;
                            }
                            _ = revoke_cancel_rx.changed() => {
                                confirmed_exit = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                let _ = drain_pipe_collector(out_buf, out_handle, Duration::from_millis(250), output_limit).await;
                                let _ = drain_pipe_collector(err_buf, err_handle, Duration::from_millis(250), output_limit).await;
                                final_res = Some(if confirmed_exit {
                                    mcp_tool_error(
                                        req_id_sup.clone(),
                                        "workspace_root_revoked",
                                        "command terminated because workspace authorization was revoked",
                                    )
                                } else {
                                    mcp_tool_error(
                                        req_id_sup.clone(),
                                        "stop_unconfirmed",
                                        format!("process group {pgid} exit unconfirmed after workspace revocation"),
                                    )
                                });
                                break;
                            }
                            () = res_tx.closed() => {
                                confirmed_exit = terminate_and_verify_pgid(pgid, &mut child, false).await;
                                let _ = drain_pipe_collector(out_buf, out_handle, Duration::from_millis(250), output_limit).await;
                                let _ = drain_pipe_collector(err_buf, err_handle, Duration::from_millis(250), output_limit).await;
                                break;
                            }
                            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
                        }
                    }

                    if confirmed_exit
                        && let Ok(mut map) = active_map.lock()
                        && let Some(entry) = map.remove(&exec_seq)
                    {
                        let _ = entry.reaped_tx.send(true);
                    }
                    if let Some(res) = final_res {
                        let _ = res_tx.send(res);
                    }
                });

                match res_rx.await {
                    Ok(v) => v,
                    Err(_) => mcp_tool_error(req_id, "exec_wait_failed", "exec supervisor dropped"),
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (&cancel_rx, &exec_proof);
                mcp_tool_error(
                    req_id,
                    "exec_isolation_unavailable",
                    "OS-level filesystem isolation for standalone shell exec is only available on macOS sandbox-exec",
                )
            }
        }
        other => mcp_tool_error(
            req_id,
            "backend_unavailable",
            format!("no local backend attached for '{other}' in standalone serve mode"),
        ),
    }
}

/// Configuration for connecting `HostV2Runtime` to `mmmux/mmmux-cloud` `/v2/ws`.
#[allow(dead_code)]
pub struct ManagedCloudV2ClientConfig {
    pub ws_url: String,
    pub device_id: String,
    pub tenant_id: String,
    pub device_signing_key: SigningKey,
    pub keyring: EntitlementKeyring,
    pub os_arch: String,
    pub p2p_peers: PeerKeyring,
    pub peer_directory: Vec<crate::direct_mesh_pool::PeerDirectoryEntry>,
    pub p2p_bind_addr: Option<SocketAddr>,
    pub approval_hold_timeout: Duration,
    pub approval_heartbeat_interval: Duration,
    pub sync_command_budget: Duration,
    pub p2p_heartbeat_interval: Option<Duration>,
    paired: bool,
}

impl fmt::Debug for ManagedCloudV2ClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedCloudV2ClientConfig")
            .field("ws_url", &self.ws_url)
            .field("device_id", &self.device_id)
            .field("tenant_id", &self.tenant_id)
            .field("device_signing_key", &"[REDACTED]")
            .field("os_arch", &self.os_arch)
            .field("p2p_bind_addr", &self.p2p_bind_addr)
            .finish()
    }
}

impl ManagedCloudV2ClientConfig {
    #[allow(dead_code)]
    pub fn new(
        ws_url: String,
        device_id: String,
        tenant_id: String,
        device_signing_key: SigningKey,
        keyring: EntitlementKeyring,
        os_arch: String,
    ) -> Self {
        Self {
            ws_url,
            device_id,
            tenant_id,
            device_signing_key,
            keyring,
            os_arch,
            p2p_peers: PeerKeyring::default(),
            peer_directory: Vec::new(),
            p2p_bind_addr: None,
            approval_hold_timeout: DEFAULT_APPROVAL_HOLD_TIMEOUT,
            approval_heartbeat_interval: Duration::from_secs(5),
            sync_command_budget: DEFAULT_SYNC_COMMAND_BUDGET,
            p2p_heartbeat_interval: Some(Duration::from_millis(500)),
            paired: false,
        }
    }
}

/// Run a real `ManagedCloud` `/v2/ws` session against `mmmux-relayd`:
/// `auth_challenge_v2` -> `Pair-Ed25519` `HelloV2` -> `hello_ack_v2` ->
/// live `EntitlementPushV2` hot-unlock, `P2pSignalV2` tun-less UDP mesh,
/// `ApprovalHoldV2` heartbeats, and `tool_call_v2` execution.
#[allow(dead_code)]
pub async fn run_managed_cloud_v2_session<F, Fut>(
    cfg: &ManagedCloudV2ClientConfig,
    v2_runtime: Arc<HostV2Runtime>,
    stop_rx: watch::Receiver<bool>,
    execute_compiled: F,
) -> Result<(), String>
where
    F: FnMut(Value) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    let exec_mutex = Arc::new(tokio::sync::Mutex::new(execute_compiled));
    run_managed_cloud_v2_session_with_cancel(cfg, v2_runtime, stop_rx, move |compiled, _cancel| {
        let em = Arc::clone(&exec_mutex);
        async move {
            let fut = {
                let mut g = em.lock().await;
                (*g)(compiled)
            };
            fut.await
        }
    })
    .await
}

/// Enforce `wss://` for all remote ManagedCloud hosts; allow `ws://` ONLY for
/// strict loopback (`localhost`, `127.0.0.1`, `::1`, `[::1]`).
pub fn validate_managed_cloud_ws_url(ws_url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(ws_url.trim())
        .map_err(|e| format!("invalid managed cloud ws_url '{ws_url}': {e}"))?;
    match parsed.scheme() {
        "wss" => Ok(()),
        "ws" => {
            let host = parsed.host_str().unwrap_or("");
            if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
                Ok(())
            } else {
                Err(format!(
                    "plaintext ws:// is forbidden for non-loopback host '{host}'; use wss://"
                ))
            }
        }
        other => Err(format!(
            "unsupported websocket scheme '{other}'; expected wss:// (or ws:// on loopback)"
        )),
    }
}

fn format_utc_iso_millis(now: std::time::SystemTime) -> String {
    let dur = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;
    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

pub fn log_daemon_line(config_dir: Option<&Path>, msg: &str) {
    let ts = format_utc_iso_millis(std::time::SystemTime::now());
    let line = format!("{ts} [mmmuxd] {msg}");
    eprintln!("{line}");
    let Some(dir) = config_dir else {
        return;
    };
    let logs_dir = dir.join("logs");
    if std::fs::create_dir_all(&logs_dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&logs_dir, std::fs::Permissions::from_mode(0o700));
    }
    let log_path = logs_dir.join("mmmuxd.log");
    const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
    if let Ok(meta) = std::fs::metadata(&log_path)
        && meta.len() >= MAX_LOG_BYTES
    {
        let backup = logs_dir.join("mmmuxd.log.1");
        let _ = std::fs::rename(&log_path, &backup);
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log_path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Same as [`run_managed_cloud_v2_session`] but passes a per-task cancellation
/// `watch::Receiver<bool>` to the executor so `stop_run_id` / session shutdown
/// can terminate real child processes and await clean exit.
#[allow(dead_code)]
pub async fn run_managed_cloud_v2_session_with_cancel<F, Fut>(
    cfg: &ManagedCloudV2ClientConfig,
    v2_runtime: Arc<HostV2Runtime>,
    stop_rx: watch::Receiver<bool>,
    execute_compiled: F,
) -> Result<(), String>
where
    F: Fn(Value, watch::Receiver<bool>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    run_managed_cloud_v2_session_with_proof(
        cfg,
        v2_runtime,
        stop_rx,
        move |compiled, _proof, cancel_rx| execute_compiled(compiled, cancel_rx),
    )
    .await
}

fn encode_relay_outbound(mut frame: Value, conn_epoch: u64, paired: bool) -> String {
    if frame["kind"] != "tool_result_v2" {
        return frame.to_string();
    }
    frame["conn_epoch"] = json!(conn_epoch);
    let result = &frame["result"];
    // Only result frames preserve the MCP approval record through the Hub.
    if paired
        && result["structuredContent"]["code"] != "approval_pending"
        && (result["isError"] == true || result.get("error").is_some())
    {
        let error = result
            .pointer("/structuredContent/message")
            .and_then(Value::as_str)
            .or_else(|| result.pointer("/error/message").and_then(Value::as_str))
            .or_else(|| result["error"].as_str())
            .or_else(|| result.pointer("/content/0/text").and_then(Value::as_str))
            .filter(|msg| !msg.trim().is_empty())
            .unwrap_or("tool execution failed");
        frame = json!({
            "kind": "tool_result_v2", "conn_epoch": conn_epoch,
            "request_id": frame["request_id"], "error": error,
        });
    }
    let encoded = frame.to_string();
    if encoded.len() <= MAX_FRAME_BYTES {
        encoded
    } else {
        let error = if paired {
            json!("tool result exceeds 1 MiB")
        } else {
            json!({
                "code": "frame_too_large",
                "message": format!("tool_result_v2 exceeded {MAX_FRAME_BYTES} byte budget"),
            })
        };
        json!({
            "kind": "tool_result_v2", "conn_epoch": conn_epoch,
            "request_id": frame["request_id"], "error": error,
        })
        .to_string()
    }
}

/// Full ManagedCloud `/v2/ws` session runner passing both Gate 4/5 [`ExecAuthorizationProof`]
/// and per-task cancellation `watch::Receiver<bool>` to the local tool executor.
#[allow(dead_code)]
pub async fn run_managed_cloud_v2_session_with_proof<F, Fut>(
    cfg: &ManagedCloudV2ClientConfig,
    v2_runtime: Arc<HostV2Runtime>,
    mut stop_rx: watch::Receiver<bool>,
    execute_compiled: F,
) -> Result<(), String>
where
    F: Fn(Value, Option<ExecAuthorizationProof>, watch::Receiver<bool>) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
    const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
    const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(90);
    const MAX_CONCURRENT_TOOL_TASKS: usize = 32;
    const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

    validate_managed_cloud_ws_url(&cfg.ws_url)?;
    if *stop_rx.borrow() {
        return Ok(());
    }
    let limits = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES));

    let _ = rustls::crypto::ring::default_provider().install_default();
    let (ws, _) = tokio::select! {
        changed = stop_rx.changed() => {
            let _ = changed;
            return Ok(());
        }
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async_with_config(&cfg.ws_url, Some(limits), false)) => {
            match res {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => return Err(format!("connect {}: {e}", cfg.ws_url)),
                Err(_) => return Err(format!("connect {} timed out", cfg.ws_url)),
            }
        }
    };
    let (mut tx, mut rx) = ws.split();

    // 1. Receive auth_challenge_v2 (bounded + cancellable by stop_rx)
    let challenge_frame = tokio::select! {
        changed = stop_rx.changed() => {
            let _ = changed;
            return Ok(());
        }
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.next()) => {
            res.map_err(|_| "timed out awaiting auth_challenge_v2".to_owned())?
        }
    };
    let challenge_txt = match challenge_frame {
        Some(Ok(Message::Text(t))) => t,
        Some(Ok(other)) => return Err(format!("unexpected initial ws frame: {other:?}")),
        Some(Err(e)) => return Err(format!("ws read challenge: {e}")),
        None => return Err("ws closed before auth_challenge_v2".to_owned()),
    };
    let challenge: Value = serde_json::from_str(&challenge_txt)
        .map_err(|e| format!("invalid auth_challenge_v2 json: {e}"))?;
    if challenge.get("kind").and_then(Value::as_str) != Some("auth_challenge_v2") {
        return Err("expected auth_challenge_v2".to_owned());
    }
    let nonce_b64 = challenge
        .get("nonce_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing nonce_b64".to_owned())?;
    let nonce_bytes = URL_SAFE_NO_PAD
        .decode(nonce_b64.as_bytes())
        .map_err(|e| format!("decode nonce_b64: {e}"))?;
    let nonce_arr: [u8; 32] = nonce_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "relay challenge nonce must contain 32 bytes".to_owned())?;

    let mut sig_input = Vec::with_capacity(nonce_bytes.len() + cfg.device_id.len());
    sig_input.extend_from_slice(&nonce_bytes);
    sig_input.extend_from_slice(cfg.device_id.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(cfg.device_signing_key.sign(&sig_input).to_bytes());
    let pub_b64 = URL_SAFE_NO_PAD.encode(cfg.device_signing_key.verifying_key().to_bytes());

    let p2p_capabilities = if cfg.paired || !cfg.p2p_peers.is_empty() {
        vec!["udp_ed25519_v1".to_owned()]
    } else {
        Vec::new()
    };
    let hello = HelloV2 {
        protocol_version: PROTOCOL_VERSION_V2,
        device_id: cfg.device_id.clone(),
        pubkey_ed25519: pub_b64.clone(),
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
        os_arch: cfg.os_arch.clone(),
        connect_mode: ConnectMode::ManagedCloud,
        device_rank: 1,
        p2p_capabilities,
        cached_entitlement_jti: None,
    };
    let _ = encode_frame(
        &ControlFrameV2::HelloV2(hello.clone()),
        ConnectMode::ManagedCloud,
    )
    .map_err(|e| e.to_string())?;

    let hello_envelope = json!({ "hello": hello, "signature_b64": sig_b64 }).to_string();
    tokio::select! {
        _ = stop_rx.changed() => return Ok(()),
        sent = tokio::time::timeout(HANDSHAKE_TIMEOUT, tx.send(Message::Text(hello_envelope.into()))) => {
            sent.map_err(|_| "timed out sending hello".to_owned())?
                .map_err(|e| format!("send hello: {e}"))?;
        }
    }

    // 2. Receive hello_ack_v2 and verify initial EntitlementTicket (bounded + cancellable)
    let ack_frame = tokio::select! {
        changed = stop_rx.changed() => {
            let _ = changed;
            return Ok(());
        }
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.next()) => {
            res.map_err(|_| "timed out awaiting hello_ack_v2".to_owned())?
        }
    };
    let ack_txt = match ack_frame {
        Some(Ok(Message::Text(t))) => t,
        Some(Ok(other)) => return Err(format!("unexpected ack frame: {other:?}")),
        Some(Err(e)) => return Err(format!("ws read ack: {e}")),
        None => return Err("ws closed before hello_ack_v2".to_owned()),
    };
    let ack: Value = serde_json::from_str(&ack_txt).map_err(|e| format!("ack json: {e}"))?;
    if ack["kind"] == "hello_error_v2" {
        let code = ack["code"]
            .as_str()
            .filter(|code| {
                !code.is_empty()
                    && code.len() <= 64
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .unwrap_or("unknown_error");
        return Err(format!("relay rejected device authentication: {code}"));
    }
    if ack.get("kind").and_then(Value::as_str) != Some("hello_ack_v2") {
        return Err("expected hello_ack_v2".to_owned());
    }
    let conn_epoch = ack
        .get("conn_epoch")
        .and_then(Value::as_u64)
        .filter(|epoch| *epoch != 0)
        .ok_or("missing or invalid hello_ack_v2 conn_epoch")?;
    if ack
        .get("device_id")
        .is_some_and(|id| id.as_str() != Some(cfg.device_id.as_str()))
    {
        return Err("hello_ack_v2 device mismatch".to_owned());
    }
    let env = ack
        .get("entitlement_envelope")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing entitlement_envelope".to_owned())?;
    let initial_ticket = verify_ticket(env, &cfg.keyring, unix_now(), false)
        .map_err(|e| format!("verify initial ticket: {e}"))?;
    if initial_ticket.tenant_id != cfg.tenant_id {
        return Err("initial ticket tenant mismatch".to_owned());
    }
    v2_runtime.update_ticket(initial_ticket.clone());
    let paired = cfg.paired;
    if paired {
        log_daemon_line(None, &format!("relay connected for {}", cfg.device_id));
    }

    // 3. Dedicated bounded outbound writer task + session epoch + independent P2P heartbeat task
    let last_hb_sent_at: Arc<Mutex<Option<tokio::time::Instant>>> = Arc::new(Mutex::new(None));
    let last_hb_writer = Arc::clone(&last_hb_sent_at);
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(256);
    let mut writer_task = tokio::spawn(async move {
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + HEARTBEAT_INTERVAL,
            HEARTBEAT_INTERVAL,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let encoded = tokio::select! {
                _ = heartbeat.tick() => {
                    if let Ok(mut g) = last_hb_writer.lock() {
                        *g = Some(tokio::time::Instant::now());
                    }
                    json!({ "kind": "heartbeat_v2" }).to_string()
                }
                frame = out_rx.recv() => {
                    let Some(frame) = frame else { return Ok(()) };
                    encode_relay_outbound(frame, conn_epoch, paired)
                }
            };
            tokio::time::timeout(HANDSHAKE_TIMEOUT, tx.send(Message::Text(encoded.into())))
                .await
                .map_err(|_| "relay send timed out".to_owned())?
                .map_err(|e| format!("relay send: {e}"))?;
        }
    });

    let session_epoch = v2_runtime.next_session_epoch();
    let supervisor_session_key = derive_supervisor_session_key(
        &cfg.tenant_id,
        &cfg.device_id,
        conn_epoch,
        &nonce_arr,
        &sig_b64,
        &pub_b64,
    );
    v2_runtime
        .pty_attach
        .set_active_hosted_session_epoch(session_epoch);
    let (session_alive_tx, session_alive_rx) = watch::channel(true);
    let (pty_out_tx, mut pty_out_rx) = mpsc::channel::<ControlFrameV2>(128);
    let out_tx_pty = out_tx.clone();
    let pty_fwd_task = tokio::spawn(async move {
        while let Some(frame) = pty_out_rx.recv().await {
            if frame.validate(ConnectMode::ManagedCloud).is_ok()
                && let Ok(value) = serde_json::to_value(frame)
                && out_tx_pty.send(value).await.is_err()
            {
                break;
            }
        }
    });
    let session_closing = Arc::new(AtomicBool::new(false));
    let uplift_task = {
        let rt_up = Arc::clone(&v2_runtime);
        let out_up = out_tx.clone();
        let mut up_alive = session_alive_rx.clone();
        let dev_up = cfg.device_id.clone();
        tokio::spawn(async move {
            let mut batch_seq: u64 = 1;
            let mut retry_tick = tokio::time::interval(Duration::from_secs(5));
            retry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let (_seq, _more, mut events) = rt_up.ipc_state.query_local_task_events(
                    0,
                    false,
                    None,
                    mmmux_proto::orchestration::MAX_UPLIFT_EVENTS_PER_BATCH,
                );
                if !events.is_empty() {
                    for ev in &mut events {
                        ev.device_id = dev_up.clone();
                        if let Some(ref raw_sum) = ev.summary {
                            let (redacted, sha) =
                                mmmux_core::secret_redactor::redact_and_truncate_summary(raw_sum);
                            ev.summary = Some(redacted);
                            ev.summary_sha256 = Some(sha);
                        }
                    }
                    let batch_id = format!("uplift_{session_epoch}_{batch_seq}");
                    batch_seq = batch_seq.saturating_add(1);
                    let uplift =
                        mmmux_proto::orchestration::TaskEventsUpliftV2 { batch_id, events };
                    if let Ok(mut v) = serde_json::to_value(uplift)
                        && let Some(obj) = v.as_object_mut()
                    {
                        obj.insert("kind".to_owned(), json!("task_events_uplift_v2"));
                        if out_up.send(v).await.is_err() {
                            break;
                        }
                    }
                }
                tokio::select! {
                    changed = up_alive.changed() => {
                        if changed.is_err() || !*up_alive.borrow() {
                            break;
                        }
                    }
                    _ = rt_up.ipc_state.task_event_notify.notified() => {}
                    _ = retry_tick.tick() => {}
                }
            }
        })
    };
    let mut tool_tasks = tokio::task::JoinSet::<()>::new();
    let task_sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_TOOL_TASKS));
    let exec_fn = Arc::new(execute_compiled);
    let hold_timeout = cfg.approval_hold_timeout;
    let hc_sampler_task =
        spawn_task_transition_sampler(Arc::clone(&v2_runtime), session_alive_rx.clone());
    let inventory_task = {
        let rt_inv = Arc::clone(&v2_runtime);
        let out_inv = out_tx.clone();
        let mut inv_alive = session_alive_rx.clone();
        tokio::spawn(async move {
            let mut last_fingerprint: Option<String> = None;
            let mut last_rtt: Option<u32> = None;
            let mut last_sent_at = std::time::Instant::now()
                .checked_sub(Duration::from_secs(60))
                .unwrap_or_else(std::time::Instant::now);
            let mut tick = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(1),
                Duration::from_secs(2),
            );
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    changed = inv_alive.changed() => {
                        if changed.is_err() || !*inv_alive.borrow() {
                            break;
                        }
                    }
                    _ = tick.tick() => {
                        if !*inv_alive.borrow() {
                            break;
                        }
                        let inv = Some(collect_device_inventory_uplift(&rt_inv, "managed_wss").await);
                        if let Some(inv) = inv {
                            let fp = serde_json::json!({
                                "full_access": inv.full_access_enabled,
                                "workspaces": &inv.workspaces,
                                "runtimes": &inv.runtimes,
                                "sessions": inv.sessions.iter().map(|s| (&s.pane_id, &s.state, s.turn, &s.summary, &s.communicates_with)).collect::<Vec<_>>(),
                            })
                            .to_string();
                            let rtt_changed = inv.relay_rtt_ms != last_rtt;
                            let body_changed = last_fingerprint.as_deref() != Some(&fp);
                            let should_send = body_changed
                                || (rtt_changed && last_sent_at.elapsed() >= Duration::from_secs(30));
                            if should_send
                                && let Ok(mut v) = serde_json::to_value(&inv)
                                && let Some(obj) = v.as_object_mut()
                            {
                                obj.insert("kind".to_owned(), json!("device_inventory_uplift_v2"));
                                if out_inv.send(v).await.is_err() {
                                    break;
                                }
                                last_fingerprint = Some(fp);
                                last_rtt = inv.relay_rtt_ms;
                                last_sent_at = std::time::Instant::now();
                            }
                        }
                        let audit_batch = rt_inv.drain_local_audit_events(
                            mmmux_proto::orchestration::MAX_AUDIT_UPLIFT_EVENTS_PER_BATCH,
                        );
                        if !audit_batch.is_empty() {
                            let uplift = mmmux_proto::orchestration::DeviceAuditUpliftV2 {
                                events: audit_batch,
                            };
                            let frame = json!({
                                "kind": "device_audit_uplift_v2",
                                "uplift": uplift,
                            });
                            if out_inv.send(frame).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        })
    };
    let hb_interval = cfg.approval_heartbeat_interval;
    let sync_budget = cfg.sync_command_budget;
    let local_device_id = cfg.device_id.clone();
    let tenant_id = cfg.tenant_id.clone();
    let local_signing_key = cfg.device_signing_key.clone();
    let p2p_peers = cfg.p2p_peers.clone();
    let p2p_bind = cfg.p2p_bind_addr;

    let p2p_hb_task = cfg.p2p_heartbeat_interval.map(|interval| {
        let rt_hb = Arc::clone(&v2_runtime);
        let mut hb_alive = session_alive_rx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                tokio::select! {
                    changed = hb_alive.changed() => {
                        if changed.is_err() || !*hb_alive.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        if !*hb_alive.borrow() {
                            break;
                        }
                        rt_hb
                            .p2p
                            .heartbeat_all_promoted(&rt_hb.ipc_state, rt_hb.pool_adapter.as_ref())
                            .await;
                    }
                }
            }
        })
    });

    let mut session_err: Option<String> = None;
    let mut heartbeat_deadline = tokio::time::Instant::now() + HEARTBEAT_TIMEOUT;
    let mut entitlement_check_ticker = tokio::time::interval(Duration::from_secs(30));
    entitlement_check_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    entitlement_check_ticker.tick().await;

    let mut last_ticket_refresh_req: u64 = 0;

    // 4. Process live frames (`EntitlementPushV2`, `P2pSignalV2`, and `tool_call_v2`)
    loop {
        tokio::select! {
            _ = entitlement_check_ticker.tick(), if tool_tasks.is_empty() => {
                let now_u = unix_now();
                let ticket_exp = v2_runtime.entitlement.read().ok().map(|t| t.exp);
                if let Some(exp) = ticket_exp {
                    if now_u >= exp.saturating_sub(30) {
                        session_err = Some("entitlement ticket expired without push; reconnecting to refresh".to_owned());
                        break;
                    }
                    if now_u >= exp.saturating_sub(300)
                        && now_u.saturating_sub(last_ticket_refresh_req) >= 45
                    {
                        last_ticket_refresh_req = now_u;
                        let _ = out_tx.try_send(json!({
                            "kind": "heartbeat_v2",
                            "conn_epoch": conn_epoch,
                            "refresh_ticket": true,
                        }));
                    }
                }
            }
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
            outcome = &mut writer_task => {
                session_err = Some(match outcome {
                    Ok(Err(e)) => e,
                    _ => "relay writer stopped".to_owned(),
                });
                break;
            }
            _ = tokio::time::sleep_until(heartbeat_deadline), if paired => {
                session_err = Some("relay heartbeat timed out".to_owned());
                break;
            }
            _ = tool_tasks.join_next(), if !tool_tasks.is_empty() => {}
            frame = rx.next() => {
                let Some(frame) = frame else { break };
                let msg = match frame {
                    Ok(m) => m,
                    Err(e) => {
                        session_err = Some(format!("ws recv: {e}"));
                        break;
                    }
                };
                let txt = match msg {
                    Message::Text(txt) => txt,
                    Message::Close(_) => break,
                    _ => continue,
                };
                if txt.len() > MAX_FRAME_BYTES {
                    session_err = Some("inbound ws frame exceeds 1 MiB".to_owned());
                    break;
                }
                let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue };
                heartbeat_deadline = tokio::time::Instant::now() + HEARTBEAT_TIMEOUT;
                if val.get("kind").and_then(Value::as_str) == Some("heartbeat_ack_v2") {
                    if val["conn_epoch"].as_u64() == Some(conn_epoch)
                        && let Some(sent_at) = last_hb_sent_at.lock().ok().and_then(|mut g| g.take())
                    {
                        let rtt = sent_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        v2_runtime.ipc_state.set_relay_rtt_ms(Some(rtt));
                    }
                } else if val.get("kind").and_then(Value::as_str) == Some("task_events_ack_v2") {
                    if let Ok(ack) =
                        serde_json::from_value::<mmmux_proto::orchestration::TaskEventsAckV2>(
                            val.clone(),
                        )
                    {
                        v2_runtime
                            .ipc_state
                            .ack_task_event_ids(&ack.acked_event_ids);
                    }
                } else if val.get("kind").and_then(Value::as_str) == Some("tool_call_v2") {
                    let req_id = val.get("request_id").and_then(Value::as_str).unwrap_or("").to_owned();
                    let client_req_id = val.get("client_request_id").and_then(Value::as_str)
                        .map(str::trim).filter(|id| !id.is_empty()).unwrap_or(&req_id).to_owned();
                    let tool_name = val.get("tool_name").and_then(Value::as_str).unwrap_or("").to_owned();
                    let raw_caller = val
                        .get("caller_principal")
                        .or_else(|| val.get("principal"))
                        .or_else(|| val.get("sub"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let Some(raw_caller) = raw_caller else {
                        let missing_reply = json!({
                            "kind": "tool_result_v2",
                            "request_id": req_id,
                            "result": mcp_tool_error(
                                json!(req_id),
                                "missing_caller_principal",
                                "authenticated caller_principal is required on tool_call_v2",
                            )
                            .get("result")
                            .cloned()
                            .unwrap_or(Value::Null)
                        });
                        let _ = out_tx.try_send(missing_reply);
                        continue;
                    };
                    let caller_principal_owned =
                        format!("tenant:{tenant_id}:caller:{raw_caller}");
                    let mut arguments = val
                        .get("args")
                        .or_else(|| val.get("arguments"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let approval_id = arguments.as_object_mut().and_then(|args| args.remove("approval_id"))
                        .or_else(|| val.get("approval_id").cloned());
                    let profile = if matches!(
                        tool_name.as_str(),
                        "list_computers"
                            | "browse_files"
                            | "read_files"
                            | "write_file"
                            | "run_command"
                            | "dispatch_agent"
                    ) {
                        ToolProfile::Consumer6
                    } else {
                        ToolProfile::Pro18
                    };
                    let mut rpc = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": { "name": tool_name, "arguments": arguments }
                    });
                    if let Some(approval_id) = approval_id {
                        rpc["approval_id"] = approval_id;
                    }

                    let Ok(permit) = Arc::clone(&task_sem).try_acquire_owned() else {
                        let busy_reply = json!({
                            "kind": "tool_result_v2",
                            "request_id": req_id,
                            "result": mcp_tool_error(
                                json!(req_id),
                                "server_busy",
                                "concurrent tool execution queue is saturated",
                            )
                            .get("result")
                            .cloned()
                            .unwrap_or(Value::Null)
                        });
                        let _ = out_tx.try_send(busy_reply);
                        continue;
                    };

                    let rt_clone = Arc::clone(&v2_runtime);
                    let out_tx_task = out_tx.clone();
                    let exec_clone = Arc::clone(&exec_fn);
                    let dev_id_clone = local_device_id.clone();
                    let tenant_clone = tenant_id.clone();
                    let closing_clone = Arc::clone(&session_closing);
                    let mut alive_rx = session_alive_rx.clone();

                    tool_tasks.spawn(async move {
                        let _permit = permit;
                        let caller_principal = caller_principal_owned.as_str();
                        if !*alive_rx.borrow() || closing_clone.load(Ordering::Acquire) {
                            return;
                        }

                        let ingress = IngressAuthority::HostedCloudRelay {
                            tenant_id: tenant_clone.clone(),
                            session_epoch,
                        };
                        let foreign_device_target = arguments
                            .get("device")
                            .or_else(|| arguments.get("target_device"))
                            .or_else(|| arguments.get("target_device_or_alias"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|d| !d.is_empty() && *d != dev_id_clone);
                        if !ingress.allows_secondary_cross_device_hop()
                            && foreign_device_target.is_some()
                        {
                            let _ = out_tx_task
                                .send(
                                    json!({
                                        "kind": "tool_result_v2",
                                        "request_id": req_id,
                                        "result": mcp_tool_error(
                                            json!(req_id),
                                            "hosted_secondary_hop_forbidden",
                                            "secondary cross-device forwarding from HostedCloudRelay is forbidden",
                                        )
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(Value::Null)
                                    }),
                                )
                                .await;
                            return;
                        }

                        let (is_mutating_call, _) =
                            mmmux_core::direct_pool_port::classify_dispatch_mutation(
                                "tools/call",
                                &json!({ "name": &tool_name, "arguments": &arguments }),
                            );
                        if is_mutating_call && req_id.trim().is_empty() {
                            let _ = out_tx_task
                                .send(
                                    json!({
                                        "kind": "tool_result_v2",
                                        "request_id": req_id,
                                        "result": mcp_tool_error(
                                            json!(req_id),
                                            "invalid_params",
                                            "mutating tool_call_v2 requires non-empty request_id",
                                        )
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(Value::Null)
                                    }),
                                )
                                .await;
                            return;
                        }
                        let mut wss_dedupe_guard = if is_mutating_call {
                            let dedupe_key = match SharedDedupeKey::try_new(
                                &tenant_clone,
                                caller_principal,
                                &dev_id_clone,
                                &tool_name,
                                client_req_id.trim(),
                            ) {
                                Ok(k) => k,
                                Err(msg) => {
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "result": mcp_tool_error(
                                                    json!(req_id),
                                                    "invalid_params",
                                                    msg,
                                                )
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                            };
                            let digest = canonical_tool_digest_b64(&tool_name, &arguments);
                            match rt_clone.mutation_dedupe.begin_or_lookup_key(
                                &dedupe_key,
                                &digest,
                                unix_now(),
                            ) {
                                SharedDedupeLookup::Proceed => Some(OwnedInFlightDedupeGuard::new(
                                    Arc::clone(&rt_clone.mutation_dedupe),
                                    dedupe_key,
                                )),
                                SharedDedupeLookup::ReplayCached(cached_res) => {
                                    if rt_clone.guard.kill_switch.is_engaged() {
                                        let _ = out_tx_task
                                            .send(
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": mcp_tool_error(
                                                        json!(req_id),
                                                        "kill_switch_engaged",
                                                        "kill switch engaged before cached replay",
                                                    )
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null)
                                                }),
                                            )
                                            .await;
                                        return;
                                    }
                                    let live_ticket =
                                        rt_clone.entitlement.read().ok().map(|g| g.clone());
                                    if !matches!(
                                        authorize_tool_for_ingress(
                                            &ingress,
                                            live_ticket.as_ref(),
                                            &tool_name,
                                            &arguments,
                                        ),
                                        mmmux_proto::authz::AuthzDecision::Allowed
                                    ) {
                                        let _ = out_tx_task
                                            .send(
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": mcp_tool_error(
                                                        json!(req_id),
                                                        "entitlement_revoked_before_replay",
                                                        "entitlement downgraded before cached replay",
                                                    )
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null)
                                                }),
                                            )
                                            .await;
                                        return;
                                    }
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "dedupe_replayed": true,
                                                "result": cached_res
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                                SharedDedupeLookup::InFlightDuplicate => {
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "result": mcp_tool_error(
                                                    json!(req_id),
                                                    "inflight_duplicate",
                                                    "mutating request already in-flight",
                                                )
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                                SharedDedupeLookup::UnknownPostSend(reason) => {
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "result": mcp_tool_error(
                                                    json!(req_id),
                                                    "post_send_unknown_fail_closed",
                                                    reason,
                                                )
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                                SharedDedupeLookup::Conflict(msg) => {
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "result": mcp_tool_error(
                                                    json!(req_id),
                                                    "dedupe_conflict",
                                                    msg,
                                                )
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                                SharedDedupeLookup::CapacityExhausted => {
                                    let _ = out_tx_task
                                        .send(
                                            json!({
                                                "kind": "tool_result_v2",
                                                "request_id": req_id,
                                                "result": mcp_tool_error(
                                                    json!(req_id),
                                                    "dedupe_capacity_exhausted",
                                                    "mutation dedupe registry full of unexpired entries",
                                                )
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)
                                            }),
                                        )
                                        .await;
                                    return;
                                }
                            }
                        } else {
                            None
                        };

                        if tool_name == "run_command"
                            && let Err(msg) = validate_run_command_mutex(&arguments)
                        {
                            let err_reply = json!({
                                "kind": "tool_result_v2",
                                "request_id": req_id,
                                "result": mcp_tool_error(json!(req_id), "invalid_params", msg)
                                    .get("result")
                                    .cloned()
                                    .unwrap_or(Value::Null)
                            });
                            let _ = out_tx_task.send(err_reply).await;
                            return;
                        }

                        let (hold_cancel_tx, mut hold_cancel_rx) = watch::channel(false);
                        let (hold_reg_tx, hold_reg_rx) = tokio::sync::oneshot::channel::<(String, u64)>();
                        let hold_reg_tx = std::sync::Mutex::new(Some(hold_reg_tx));

                        let hb_out = out_tx_task.clone();
                        let hb_req_id = req_id.clone();
                        let hb_task = tokio::spawn(async move {
                            let Ok((approval_id, expires_in_sec)) = hold_reg_rx.await else {
                                return;
                            };
                            let hold_deadline =
                                tokio::time::Instant::now() + Duration::from_secs(expires_in_sec);
                            let send_hold = |exp: u64| {
                                let frame = ControlFrameV2::ApprovalHoldV2(ApprovalHoldV2 {
                                    protocol_version: PROTOCOL_VERSION_V2,
                                    request_id: hb_req_id.clone(),
                                    approval_id: approval_id.clone(),
                                    expires_in_sec: exp.clamp(1, 3600) as u32,
                                });
                                if frame.validate(ConnectMode::ManagedCloud).is_ok()
                                    && let Ok(value) = serde_json::to_value(frame)
                                {
                                    let _ = hb_out.try_send(value);
                                }
                            };
                            send_hold(expires_in_sec);
                            let mut ticker = tokio::time::interval(hb_interval);
                            ticker.tick().await;
                            loop {
                                tokio::select! {
                                    _ = hold_cancel_rx.changed() => break,
                                    _ = ticker.tick() => {
                                        let rem = hold_deadline
                                            .saturating_duration_since(tokio::time::Instant::now())
                                            .as_secs()
                                            .max(1);
                                        send_hold(rem);
                                    }
                                }
                            }
                        });

                        let guard_fut = rt_clone.guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
                            &ingress,
                            &rpc,
                            Some(profile),
                            caller_principal,
                            &dev_id_clone,
                            Some((&tenant_clone, session_epoch)),
                            hold_timeout,
                            move |approval_id, exp| {
                                if let Ok(mut g) = hold_reg_tx.lock()
                                    && let Some(sender) = g.take()
                                {
                                    let _ = sender.send((approval_id, exp));
                                }
                            },
                        );

                        let guard_res = tokio::select! {
                            b = guard_fut => Ok(b),
                            _ = alive_rx.changed() => Err(()),
                        };
                        let _ = hold_cancel_tx.send(true);
                        let _ = hb_task.await;

                        let Ok((blocked, exec_proof)) = guard_res else {
                            return;
                        };
                        if !*alive_rx.borrow() || closing_clone.load(Ordering::Acquire) {
                            return;
                        };

                        let post_hold_refusal = if blocked.is_none() {
                            if rt_clone.guard.kill_switch.is_engaged() {
                                Some(mcp_tool_error(json!(req_id), "kill_switch_engaged", "AI access paused during approval hold"))
                            } else {
                                let live_ticket = rt_clone.entitlement.read().ok().map(|g| g.clone());
                                match live_ticket {
                                    Some(ref t) => match authorize_tool_for_ingress(
                                        &ingress,
                                        Some(t),
                                        &tool_name,
                                        &arguments,
                                    ) {
                                        mmmux_proto::authz::AuthzDecision::Allowed => None,
                                        _ => Some(mcp_tool_error(json!(req_id), "entitlement_revoked_during_hold", "entitlement downgraded before execution")),
                                    },
                                    None => Some(mcp_tool_error(json!(req_id), "entitlement_unavailable", "entitlement lock poisoned")),
                                }
                            }
                        } else {
                            None
                        };

                        let refused_before_exec = blocked.is_some() || post_hold_refusal.is_some();
                        let reply = if let Some(refused) = blocked.or(post_hold_refusal) {
                            if let Some(g) = wss_dedupe_guard.take() {
                                g.abort_pre_send();
                            }
                            json!({
                                "kind": "tool_result_v2",
                                "request_id": req_id,
                                "result": refused.get("result").cloned().unwrap_or(Value::Null)
                            })
                        } else if matches!(
                            tool_name.as_str(),
                            "run_command" | "mmmux_exec_start" | "mmmux_exec_read" | "mmmux_exec_kill"
                        ) {
                            if let Some(g) = wss_dedupe_guard.as_mut() {
                                g.mark_side_effect_started();
                            }
                            let is_direct_bg_start = tool_name == "mmmux_exec_start";
                            let parsed_mode = match tool_name.as_str() {
                                "run_command" => validate_run_command_mutex(&arguments),
                                "mmmux_exec_start" => arguments
                                    .get("command")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(|c| RunCommandMode::Start {
                                        command: c.to_owned(),
                                        cwd: arguments
                                            .get("cwd")
                                            .or_else(|| arguments.get("root"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_owned(),
                                    })
                                    .ok_or_else(|| "mmmux_exec_start requires a non-empty command".to_owned()),
                                "mmmux_exec_read" => extract_bg_run_id(&arguments)
                                    .map(|run_id| RunCommandMode::Continue { run_id })
                                    .ok_or_else(|| "mmmux_exec_read requires run_id".to_owned()),
                                "mmmux_exec_kill" => extract_bg_run_id(&arguments)
                                    .map(|run_id| RunCommandMode::Stop { run_id })
                                    .ok_or_else(|| "mmmux_exec_kill requires run_id".to_owned()),
                                _ => unreachable!(),
                            };
                            match parsed_mode {
                                Err(msg) => json!({
                                    "kind": "tool_result_v2",
                                    "request_id": req_id,
                                    "result": mcp_tool_error(json!(req_id), "invalid_params", msg)
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(Value::Null)
                                }),
                                Ok(RunCommandMode::Continue { run_id: cont_id }) => {
                                    let entry_info = {
                                        let map = rt_clone.bg_commands.lock().unwrap();
                                        map.get(&cont_id).and_then(|e| {
                                            if e.tenant_id == tenant_clone
                                                && e.session_epoch == session_epoch
                                                && e.caller_principal == caller_principal
                                            {
                                                Some((e.join_handle.is_finished(), Arc::clone(&e.outcome)))
                                            } else {
                                                None
                                            }
                                        })
                                    };
                                    match entry_info {
                                        None => {
                                            if let Some(completed) = rt_clone.lookup_completed_bg(
                                                &cont_id,
                                                &tenant_clone,
                                                Some(session_epoch),
                                                caller_principal,
                                            ) {
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": format_bg_exec_read_result(&cont_id, &completed, &arguments)
                                                })
                                            } else {
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": mcp_tool_error(
                                                        json!(req_id),
                                                        "unknown_run_id",
                                                        format!("unknown or unauthorized continue_run_id '{cont_id}'"),
                                                    )
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null)
                                                })
                                            }
                                        }
                                        Some((true, outcome_arc)) => {
                                            let finished_entry = {
                                                let mut map = rt_clone.bg_commands.lock().unwrap();
                                                map.remove(&cont_id)
                                            };
                                            if let Some(e) = finished_entry {
                                                let _ = e.join_handle.await;
                                            }
                                            if let Some(completed) = rt_clone.lookup_completed_bg(
                                                &cont_id,
                                                &tenant_clone,
                                                Some(session_epoch),
                                                caller_principal,
                                            ) {
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": format_bg_exec_read_result(&cont_id, &completed, &arguments)
                                                })
                                            } else {
                                                let val = outcome_arc
                                                    .lock()
                                                    .ok()
                                                    .and_then(|mut g| g.take())
                                                    .unwrap_or_else(|| json!({"error": "background command produced no result"}));
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": val.get("result").cloned().unwrap_or(val)
                                                })
                                            }
                                        }
                                        Some((false, _)) => json!({
                                            "kind": "tool_result_v2",
                                            "request_id": req_id,
                                            "result": {
                                                "content": [{ "type": "text", "text": "still running" }],
                                                "structuredContent": { "status": "running_in_background", "continue_run_id": cont_id }
                                            }
                                        }),
                                    }
                                }
                                Ok(RunCommandMode::Stop { run_id: stop_id }) => {
                                    let entry_opt = {
                                        let mut map = rt_clone.bg_commands.lock().unwrap();
                                        let authorized = map.get(&stop_id).is_some_and(|e| {
                                            e.tenant_id == tenant_clone
                                                && e.session_epoch == session_epoch
                                                && e.caller_principal == caller_principal
                                        });
                                        if authorized {
                                            map.remove(&stop_id)
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(mut entry) = entry_opt {
                                        let _ = entry.cancel_tx.send(true);
                                        match tokio::time::timeout(Duration::from_secs(2), &mut entry.join_handle).await {
                                            Ok(Ok(())) => {
                                                let exec_val = entry
                                                    .outcome
                                                    .lock()
                                                    .ok()
                                                    .and_then(|mut g| g.take());
                                                if let Some(v) = exec_val {
                                                    let status_s = v
                                                        .pointer("/structuredContent/status")
                                                        .and_then(Value::as_str)
                                                        .unwrap_or("");
                                                    if status_s == "completed" {
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": v.get("result").cloned().unwrap_or(v)
                                                        })
                                                    } else if status_s == "stopped" {
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": {
                                                                "content": [{ "type": "text", "text": "stopped background command" }],
                                                                "structuredContent": { "status": "stopped", "stop_run_id": stop_id }
                                                            }
                                                        })
                                                    } else {
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": mcp_tool_error(
                                                                json!(req_id),
                                                                "stop_unconfirmed",
                                                                format!("background command '{stop_id}' returned unconfirmed status '{status_s}'"),
                                                            )
                                                            .get("result")
                                                            .cloned()
                                                            .unwrap_or(Value::Null)
                                                        })
                                                    }
                                                } else {
                                                    json!({
                                                        "kind": "tool_result_v2",
                                                        "request_id": req_id,
                                                        "result": mcp_tool_error(
                                                            json!(req_id),
                                                            "stop_unconfirmed",
                                                            format!("background command '{stop_id}' exited without stop receipt"),
                                                        )
                                                        .get("result")
                                                        .cloned()
                                                        .unwrap_or(Value::Null)
                                                    })
                                                }
                                            }
                                            _ => {
                                                entry.join_handle.abort();
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": mcp_tool_error(
                                                        json!(req_id),
                                                        "stop_unconfirmed",
                                                        format!("failed to confirm exit of '{stop_id}' within 2s"),
                                                    )
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null)
                                                })
                                            }
                                        }
                                    } else {
                                        json!({
                                            "kind": "tool_result_v2",
                                            "request_id": req_id,
                                            "result": mcp_tool_error(
                                                json!(req_id),
                                                "unknown_run_id",
                                                format!("unknown or unauthorized stop_run_id '{stop_id}'"),
                                            )
                                            .get("result")
                                            .cloned()
                                            .unwrap_or(Value::Null)
                                        })
                                    }
                                }
                                Ok(RunCommandMode::Start { .. }) => {
                                    match compile_consumer_tool_request(&rpc, &rt_clone) {
                                        Ok(ConsumerCompiledAction::DispatchMcp(compiled)) => {
                                            let bg_id = rt_clone.next_bg_run_id(session_epoch);
                                            let cmd_preview = arguments
                                                .get("command")
                                                .and_then(Value::as_str)
                                                .unwrap_or("exec");
                                            rt_clone.publish_exec_job_event(
                                                &bg_id,
                                                mmmux_proto::orchestration::TaskExecutionStatus::Working,
                                                format!("exec started: {cmd_preview}"),
                                            );
                                            let (cancel_tx, cancel_rx) = watch::channel(false);
                                            let outcome_slot = Arc::new(Mutex::new(None::<Value>));
                                            let outcome_slot_cb = Arc::clone(&outcome_slot);
                                            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
                                            let exec_for_cmd = Arc::clone(&exec_clone);
                                            let proof_for_cmd = exec_proof.clone();
                                            let ws_root_for_bg =
                                                exec_proof.as_ref().map(|p| p.canon_root.clone());
                                            let ws_root_for_completed = ws_root_for_bg.clone();
                                            let rt_bg = Arc::clone(&rt_clone);
                                            let bg_id_task = bg_id.clone();
                                            let tenant_bg = tenant_clone.clone();
                                            let caller_bg = caller_principal.to_owned();
                                            // Register foreground command BEFORE spawning so session shutdown
                                            // drains & terminates its PGID even during the sync window (`宿 8`).
                                            let registered = if let Ok(mut map) = rt_clone.bg_commands.lock() {
                                                if closing_clone.load(Ordering::Acquire) {
                                                    false
                                                } else {
                                                    let join_handle = tokio::spawn(async move {
                                                        let started = std::time::Instant::now();
                                                        let res = (*exec_for_cmd)(compiled, proof_for_cmd, cancel_rx).await;
                                                        let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                                                        let (exec_status, status_label, exit_code, output_bytes) =
                                                            extract_exec_job_outcome(&res);
                                                        let res_with_id = inject_run_id_into_tool_result(res, &bg_id_task);
                                                        let bare_cached = normalize_to_bare_tool_result(
                                                            res_with_id.get("result").cloned().unwrap_or_else(|| res_with_id.clone()),
                                                        );
                                                        rt_bg.prune_and_store_completed_bg(
                                                            bg_id_task.clone(),
                                                            CompletedBackgroundCommand {
                                                                tenant_id: tenant_bg,
                                                                session_epoch,
                                                                caller_principal: caller_bg,
                                                                workspace_root: ws_root_for_completed,
                                                                status: status_label.clone(),
                                                                exit_code,
                                                                duration_ms,
                                                                completed_at_unix: unix_now(),
                                                                access_seq: 0,
                                                                output_bytes: output_bytes.clone(),
                                                                raw_result: bare_cached,
                                                            },
                                                        );
                                                        let summary = build_exec_terminal_summary(
                                                            exit_code,
                                                            duration_ms,
                                                            &status_label,
                                                            &output_bytes,
                                                        );
                                                        rt_bg.publish_exec_job_event(&bg_id_task, exec_status, summary);
                                                        if let Ok(mut g) = outcome_slot_cb.lock() {
                                                            *g = Some(res_with_id);
                                                        }
                                                        let _ = done_tx.send(());
                                                    });
                                                    map.insert(
                                                        bg_id.clone(),
                                                        BackgroundCommandEntry {
                                                            tenant_id: tenant_clone.clone(),
                                                            session_epoch,
                                                            caller_principal: caller_principal.to_owned(),
                                                            workspace_root: ws_root_for_bg,
                                                            cancel_tx: cancel_tx.clone(),
                                                            outcome: Arc::clone(&outcome_slot),
                                                            join_handle,
                                                        },
                                                    );
                                                    true
                                                }
                                            } else {
                                                false
                                            };
                                            if !registered {
                                                json!({
                                                    "kind": "tool_result_v2",
                                                    "request_id": req_id,
                                                    "result": mcp_tool_error(
                                                        json!(req_id),
                                                        "session_closing",
                                                        "session closing before command launch",
                                                    )
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null)
                                                })
                                            } else {
                                                let initial_wait = if is_direct_bg_start {
                                                    Duration::from_millis(250)
                                                } else {
                                                    sync_budget
                                                };
                                                let mut pinned_done = Box::pin(done_rx);
                                                let wait_res = tokio::select! {
                                                    r = tokio::time::timeout(initial_wait, &mut pinned_done) => Some(r),
                                                    _ = alive_rx.changed() => None,
                                                };
                                                match wait_res {
                                                    Some(Ok(Ok(()))) => {
                                                        let removed = rt_clone
                                                            .bg_commands
                                                            .lock()
                                                            .ok()
                                                            .and_then(|mut m| m.remove(&bg_id));
                                                        if let Some(e) = removed {
                                                            let _ = e.join_handle.await;
                                                        }
                                                        let res = outcome_slot
                                                            .lock()
                                                            .ok()
                                                            .and_then(|mut g| g.take())
                                                            .unwrap_or(Value::Null);
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": res.get("result").cloned().unwrap_or(res)
                                                        })
                                                    }
                                                    Some(Ok(Err(_))) => {
                                                        if let Ok(mut m) = rt_clone.bg_commands.lock() {
                                                            m.remove(&bg_id);
                                                        }
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "error": "command task terminated unexpectedly"
                                                        })
                                                    }
                                                    Some(Err(_)) => {
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": {
                                                                "content": [{
                                                                    "type": "text",
                                                                    "text": if is_direct_bg_start {
                                                                        format!("background command started (run_id='{bg_id}'); poll with run_command(continue_run_id='{bg_id}') or stop with mmmux_exec_kill(run_id='{bg_id}')")
                                                                    } else {
                                                                        format!("command promoted to background; call run_command(continue_run_id='{bg_id}')")
                                                                    }
                                                                }],
                                                                "structuredContent": {
                                                                    "status": "running_in_background",
                                                                    "run_id": bg_id,
                                                                    "session_id": bg_id,
                                                                    "continue_run_id": bg_id
                                                                }
                                                            }
                                                        })
                                                    }
                                                    None => {
                                                        let _ = cancel_tx.send(true);
                                                        json!({
                                                            "kind": "tool_result_v2",
                                                            "request_id": req_id,
                                                            "result": mcp_tool_error(
                                                                json!(req_id),
                                                                "session_closing",
                                                                "session closing during command execution",
                                                            )
                                                            .get("result")
                                                            .cloned()
                                                            .unwrap_or(Value::Null)
                                                        })
                                                    }
                                                }
                                            }
                                        }
                                        Ok(ConsumerCompiledAction::DirectResponse(direct)) => json!({
                                            "kind": "tool_result_v2",
                                            "request_id": req_id,
                                            "result": direct.get("result").cloned().unwrap_or(Value::Null)
                                        }),
                                        Err(err_resp) => json!({
                                            "kind": "tool_result_v2",
                                            "request_id": req_id,
                                            "result": err_resp.get("result").cloned().unwrap_or(Value::Null)
                                        }),
                                    }
                                }
                            }
                        } else {
                            match compile_consumer_tool_request(&rpc, &rt_clone) {
                                Ok(ConsumerCompiledAction::DirectResponse(direct)) => json!({
                                    "kind": "tool_result_v2",
                                    "request_id": req_id,
                                    "result": direct.get("result").cloned().unwrap_or(Value::Null)
                                }),
                                Ok(ConsumerCompiledAction::DispatchMcp(compiled)) => {
                                    if let Some(g) = wss_dedupe_guard.as_mut() {
                                        g.mark_side_effect_started();
                                    }
                                    let (c_tx, c_rx) = watch::channel(false);
                                    let mut alive_watch = alive_rx.clone();
                                    let fwd = tokio::spawn(async move {
                                        if alive_watch.changed().await.is_ok()
                                            && !*alive_watch.borrow()
                                        {
                                            let _ = c_tx.send(true);
                                        }
                                    });
                                    let res = (*exec_clone)(compiled, exec_proof, c_rx).await;
                                    fwd.abort();
                                    json!({
                                        "kind": "tool_result_v2",
                                        "request_id": req_id,
                                        "result": res.get("result").cloned().unwrap_or(res)
                                    })
                                }
                                Err(err_resp) => {
                                    if let Some(g) = wss_dedupe_guard.take() {
                                        g.abort_pre_send();
                                    }
                                    json!({
                                        "kind": "tool_result_v2",
                                        "request_id": req_id,
                                        "result": err_resp.get("result").cloned().unwrap_or(Value::Null)
                                    })
                                }
                            }
                        };
                        if let Some(g) = wss_dedupe_guard
                            && let Some(result) = reply.get("result")
                        {
                            g.complete(result.clone(), unix_now());
                        }
                        rt_clone
                            .ipc_state
                            .record_mcp_activity(is_mutating_call && !refused_before_exec);
                        let _ = out_tx_task.send(reply).await;
                    });
                } else if let Ok(frame_v2) = decode_frame(&txt, ConnectMode::ManagedCloud) {
                    match frame_v2 {
                        ControlFrameV2::EntitlementPushV2(push) => {
                            if let Ok(next_ticket) =
                                verify_ticket(&push.entitlement_envelope, &cfg.keyring, unix_now(), false)
                                && next_ticket.tenant_id == cfg.tenant_id
                            {
                                let lost_p2p = !next_ticket.has_capability(Capability::P2pMesh);
                                v2_runtime.update_ticket(next_ticket);
                                if lost_p2p {
                                    v2_runtime.p2p.shutdown_all_async(&v2_runtime.ipc_state).await;
                                }
                            }
                        }
                        ControlFrameV2::P2pSignalV2(sig) => {
                            let ticket = v2_runtime
                                .entitlement
                                .read()
                                .map(|g| g.clone())
                                .unwrap_or_else(|_| initial_ticket.clone());
                            let identity = PairEd25519Identity::new(
                                local_device_id.clone(),
                                local_signing_key.clone(),
                            );
                            let _ = v2_runtime
                                .p2p
                                .process_p2p_signal(
                                    &sig,
                                    &ticket,
                                    identity,
                                    p2p_peers.clone(),
                                    p2p_bind,
                                    Duration::from_millis(250),
                                    &v2_runtime.ipc_state,
                                )
                                .await;
                        }
                        ControlFrameV2::PtyAttachV2(pty_frame) => {
                            v2_runtime.pty_attach.handle_inbound_frame(
                                pty_frame,
                                IngressAuthority::HostedCloudRelay {
                                    tenant_id: tenant_id.clone(),
                                    session_epoch,
                                },
                                format!("hosted:{tenant_id}"),
                                pty_out_tx.clone(),
                                session_alive_rx.clone(),
                            );
                        }
                        ControlFrameV2::SupervisorActionDispatchV2(dispatch) => {
                            let rt_sup = Arc::clone(&v2_runtime);
                            let out_tx_sup = out_tx.clone();
                            let sup_key = supervisor_session_key;
                            tool_tasks.spawn(async move {
                                let receipt = rt_sup.handle_supervisor_action_dispatch(
                                    dispatch,
                                    &sup_key,
                                    unix_now(),
                                );
                                if let Ok(frame_val) = serde_json::to_value(
                                    ControlFrameV2::SupervisorActionReceiptV2(receipt),
                                ) {
                                    let _ = out_tx_sup.send(frame_val).await;
                                }
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    session_closing.store(true, Ordering::Release);
    let _ = session_alive_tx.send(false);
    if let Some(hb_task) = p2p_hb_task {
        let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, hb_task).await;
    }
    v2_runtime
        .p2p
        .shutdown_all_async(&v2_runtime.ipc_state)
        .await;
    // Allow foreground tool tasks to observe `session_alive_tx = false` and finish
    // PGID SIGTERM->SIGKILL cleanup BEFORE forcing `abort_all()`.
    if tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while tool_tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tool_tasks.abort_all();
        let _ = tokio::time::timeout(Duration::from_millis(250), async {
            while tool_tasks.join_next().await.is_some() {}
        })
        .await;
    }
    v2_runtime
        .guard
        .clear_hosted_approvals(&tenant_id, session_epoch);
    // Terminate any background commands belonging to this session AFTER session_closing is set
    let session_bgs: Vec<BackgroundCommandEntry> = v2_runtime
        .bg_commands
        .lock()
        .ok()
        .map(|mut map| {
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, e)| e.tenant_id == tenant_id && e.session_epoch == session_epoch)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        })
        .unwrap_or_default();
    for mut entry in session_bgs {
        let _ = entry.cancel_tx.send(true);
        if tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut entry.join_handle)
            .await
            .is_err()
        {
            entry.join_handle.abort();
        }
    }
    drop(pty_out_tx);
    pty_fwd_task.abort();
    let _ = pty_fwd_task.await;
    v2_runtime.ipc_state.set_relay_rtt_ms(None);
    inventory_task.abort();
    let _ = inventory_task.await;
    hc_sampler_task.abort();
    let _ = hc_sampler_task.await;
    uplift_task.abort();
    let _ = uplift_task.await;
    drop(out_tx);
    if !writer_task.is_finished() {
        writer_task.abort();
        let _ = writer_task.await;
    }
    if let Some(err) = session_err {
        return Err(err);
    }
    Ok(())
}

/// Detect explicit `v2` tool profile selection from HTTP headers (`x-mmmux-profile`).
/// Returns `None` for legacy `1.x` callers so existing frozen contracts are preserved.
pub fn requested_tool_profile(headers: &HeaderMap) -> Option<ToolProfile> {
    let raw = headers
        .get("x-mmmux-profile")
        .and_then(|v| v.to_str().ok())?
        .trim()
        .to_ascii_lowercase();
    match raw.as_str() {
        "consumer" | "consumer6" => Some(ToolProfile::Consumer6),
        "pro" | "pro18" => Some(ToolProfile::Pro18),
        _ => None,
    }
}

fn push_non_empty_path(out: &mut Vec<PathBuf>, raw: Option<&str>) {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let pb = PathBuf::from(s);
        if !out.contains(&pb) {
            out.push(pb);
        }
    }
}

fn grep_root(args: &Value) -> Option<&str> {
    ["root", "path"].into_iter().find_map(|key| {
        args[key]
            .as_str()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    })
}

fn extract_all_target_paths(args: &Value) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in [
        "path",
        "folder_or_path",
        "cwd",
        "root",
        "workspace_path",
        "project_root",
    ] {
        push_non_empty_path(&mut out, args.get(key).and_then(Value::as_str));
    }
    if let Some(arr) = args.get("paths").and_then(Value::as_array) {
        for item in arr {
            push_non_empty_path(&mut out, item.as_str());
        }
    }
    for list_key in ["reads", "patches", "edits", "files"] {
        if let Some(arr) = args.get(list_key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_non_empty_path(&mut out, Some(s));
                } else {
                    push_non_empty_path(&mut out, item.get("path").and_then(Value::as_str));
                    push_non_empty_path(&mut out, item.get("file").and_then(Value::as_str));
                }
            }
        }
    }
    out
}

fn extract_all_commands(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["command", "cmd"] {
        if let Some(c) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(c.to_owned());
        }
    }
    if let Some(steps) = args.get("steps").and_then(Value::as_array) {
        for step in steps {
            if let Some(c) = step
                .as_str()
                .or_else(|| step.get("command").and_then(Value::as_str))
                .or_else(|| step.get("cmd").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(c.to_owned());
            }
        }
    }
    out
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Host handler adapter matching `desktop/mmmux-tray`'s `mmmux_ipc_send_line` contract.
#[allow(dead_code)]
pub fn handle_nsh_ipc_send_line(state: &DaemonIpcState, line: &str) -> Result<String, String> {
    core_handle_nsh_ipc_send_line(state, line)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudMode {
    Auto,
    Required,
    LocalOnly,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ServeCliArgs {
    pub socket_dir: PathBuf,
    pub cloud: CloudMode,
    pub allow_exec: bool,
    pub full_access: bool,
    pub accept_full_access_risk: bool,
    pub ws_url: Option<String>,
    pub device_id: String,
    pub tenant_id: String,
    pub device_key_file: Option<PathBuf>,
    pub hub_pubkey_b64: Option<String>,
    pub hub_kid: String,
    pub workspaces: Vec<PathBuf>,
    pub p2p_bind: Option<SocketAddr>,
    pub os_arch: String,
}

impl ServeCliArgs {
    fn validate_allow_exec(&self) -> Result<(), String> {
        if self.full_access && !self.accept_full_access_risk {
            return Err(
                "--full-access requires --i-accept-full-access-risk. Attackers may attempt to steal your data or trick the model into taking unintended actions, including destroying data."
                    .into(),
            );
        }
        if self.allow_exec && (self.cloud != CloudMode::Required || self.workspaces.is_empty()) {
            return Err(
                "--allow-exec requires --cloud and at least one explicit --workspace".into(),
            );
        }
        Ok(())
    }
}

impl fmt::Debug for ServeCliArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeCliArgs")
            .field("socket_dir", &self.socket_dir)
            .field("cloud", &self.cloud)
            .field("allow_exec", &self.allow_exec)
            .field("ws_url", &self.ws_url)
            .field("device_id", &self.device_id)
            .field("tenant_id", &self.tenant_id)
            .field(
                "device_key_file",
                &self.device_key_file.as_ref().map(|_| "[REDACTED_PATH]"),
            )
            .field("hub_kid", &self.hub_kid)
            .field("workspaces", &self.workspaces)
            .field("p2p_bind", &self.p2p_bind)
            .field("os_arch", &self.os_arch)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachCliArgs {
    pub target: String,
    pub device_id: String,
    pub read_only: bool,
    pub socket: PathBuf,
    pub ws_url: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicV2Command {
    Serve(ServeCliArgs),
    Attach(AttachCliArgs),
    Status {
        json: bool,
        socket: PathBuf,
    },
    Computers {
        json: bool,
        socket: PathBuf,
    },
    Pause {
        json: bool,
        socket: PathBuf,
    },
    Resume {
        json: bool,
        socket: PathBuf,
    },
    GuardList {
        json: bool,
        socket: PathBuf,
    },
    GuardApprove {
        approval_id: String,
        trust_folder: Option<PathBuf>,
        json: bool,
        socket: PathBuf,
    },
    GuardDeny {
        approval_id: String,
        json: bool,
        socket: PathBuf,
    },
}

fn is_v2_brand_argv0(argv0: Option<&OsStr>) -> bool {
    let stem = argv0
        .and_then(|raw| Path::new(raw).file_stem())
        .and_then(OsStr::to_str)
        .unwrap_or("");
    stem.eq_ignore_ascii_case(BRAND_CLI_PRIMARY)
        || stem.eq_ignore_ascii_case(BRAND_CLI_ALIAS)
        || stem.eq_ignore_ascii_case(BRAND_DAEMON)
}

pub(crate) fn default_mmmux_config_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| "HOME is not set; pass --socket or --socket-dir explicitly".to_owned())?;
    Ok(Path::new(&home)
        .join(".config")
        .join(mmmux_core::brand::BRAND_CONFIG_DIR_NAME))
}

fn default_mmmux_socket_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| "HOME is not set; pass --socket explicitly".to_owned())?;
    Ok(default_ipc_socket_path(Path::new(&home)))
}

fn parse_common_ipc_flags(
    args: &[String],
    usage: &str,
) -> Result<(bool, Option<PathBuf>, Vec<String>), String> {
    let mut json = false;
    let mut socket: Option<PathBuf> = None;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--socket" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for --socket\n{usage}"))?;
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            arg if arg.starts_with("--socket=") => {
                let val = &arg["--socket=".len()..];
                if val.is_empty() {
                    return Err(format!("empty --socket= value\n{usage}"));
                }
                socket = Some(PathBuf::from(val));
                i += 1;
            }
            arg if arg.starts_with('-') => {
                return Err(format!("unknown flag '{arg}'\n{usage}"));
            }
            arg => {
                positional.push(arg.to_owned());
                i += 1;
            }
        }
    }
    Ok((json, socket, positional))
}

/// Pure parser for `v2` `mm` / `mmmux` / `mmmuxd` CLI subcommands.
/// Returns `Ok(None)` when the invocation belongs to legacy `v1` `cli::parse`.
pub fn parse_public_v2_cli(
    argv0: Option<&OsStr>,
    args: &[String],
) -> Result<Option<PublicV2Command>, String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Ok(None);
    };

    match cmd {
        "serve" => {
            let mut socket_dir = None;
            let mut cloud = CloudMode::Auto;
            let mut allow_exec = false;
            let mut full_access = false;
            let mut accept_full_access_risk = false;
            let mut ws_url = None;
            let mut device_id = "dev_local".to_owned();
            let mut tenant_id = "ten_local".to_owned();
            let mut device_key_file = std::env::var_os("MMMUX_DEVICE_KEY_FILE").map(PathBuf::from);
            let mut hub_pubkey_b64 = None;
            let mut hub_kid = "ed25519:prod_kid_2026_01".to_owned();
            let mut workspaces = Vec::new();
            let mut p2p_bind = None;
            let mut os_arch = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);

            let rest = &args[1..];
            let mut i = 0;
            while i < rest.len() {
                let flag = rest[i].as_str();
                let next = |idx: usize| -> Result<&str, String> {
                    rest.get(idx + 1)
                        .map(String::as_str)
                        .ok_or_else(|| format!("missing value for {flag}"))
                };
                match flag {
                    "--cloud" | "--local-only" => {
                        let mode = if flag == "--cloud" {
                            CloudMode::Required
                        } else {
                            CloudMode::LocalOnly
                        };
                        if cloud != CloudMode::Auto && cloud != mode {
                            return Err("--cloud and --local-only cannot be combined".to_owned());
                        }
                        cloud = mode;
                        i += 1;
                    }
                    "--allow-exec" => {
                        allow_exec = true;
                        i += 1;
                    }
                    "--full-access" => {
                        full_access = true;
                        i += 1;
                    }
                    "--i-accept-full-access-risk" => {
                        accept_full_access_risk = true;
                        i += 1;
                    }
                    "--socket-dir" => {
                        socket_dir = Some(PathBuf::from(next(i)?));
                        i += 2;
                    }
                    "--ws-url" => {
                        ws_url = Some(next(i)?.to_owned());
                        i += 2;
                    }
                    "--device-id" => {
                        device_id = next(i)?.to_owned();
                        i += 2;
                    }
                    "--tenant-id" => {
                        tenant_id = next(i)?.to_owned();
                        i += 2;
                    }
                    "--device-key-file" => {
                        device_key_file = Some(PathBuf::from(next(i)?));
                        i += 2;
                    }
                    "--hub-pubkey-b64" => {
                        hub_pubkey_b64 = Some(next(i)?.to_owned());
                        i += 2;
                    }
                    "--hub-kid" => {
                        hub_kid = next(i)?.to_owned();
                        i += 2;
                    }
                    "--workspace" => {
                        workspaces.push(PathBuf::from(next(i)?));
                        i += 2;
                    }
                    "--p2p-bind" => {
                        let raw = next(i)?;
                        p2p_bind = Some(
                            raw.parse::<SocketAddr>()
                                .map_err(|e| format!("invalid --p2p-bind '{raw}': {e}"))?,
                        );
                        i += 2;
                    }
                    "--os-arch" => {
                        os_arch = next(i)?.to_owned();
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown serve flag '{other}'; see mm --help for serve options"
                        ));
                    }
                }
            }
            if cloud != CloudMode::Auto && ws_url.is_some() {
                return Err("--ws-url cannot be combined with --cloud or --local-only; set the paired relay with mm login --relay-url".to_owned());
            }
            let socket_dir = match socket_dir {
                Some(d) => d,
                None => default_mmmux_config_dir()?,
            };
            let serve = ServeCliArgs {
                socket_dir,
                cloud,
                allow_exec,
                full_access,
                accept_full_access_risk,
                ws_url,
                device_id,
                tenant_id,
                device_key_file,
                hub_pubkey_b64,
                hub_kid,
                workspaces,
                p2p_bind,
                os_arch,
            };
            serve.validate_allow_exec()?;
            Ok(Some(PublicV2Command::Serve(serve)))
        }
        "status" => {
            let has_explicit_socket = args[1..]
                .iter()
                .any(|a| a == "--socket" || a.starts_with("--socket="));
            if !is_v2_brand_argv0(argv0) && !has_explicit_socket {
                return Ok(None);
            }
            if args[1..].iter().any(|a| a == "--verbose" || a == "-v") {
                return Ok(None);
            }
            let (json, socket, pos) =
                parse_common_ipc_flags(&args[1..], "usage: mm status [--json] [--socket <path>]")?;
            if !pos.is_empty() {
                return Err("usage: mm status [--json] [--socket <path>]".to_owned());
            }
            let socket = match socket {
                Some(s) => s,
                None => default_mmmux_socket_path()?,
            };
            Ok(Some(PublicV2Command::Status { json, socket }))
        }
        "computers" => {
            let (json, socket, pos) = parse_common_ipc_flags(
                &args[1..],
                "usage: mm computers [--json] [--socket <path>]",
            )?;
            if !pos.is_empty() {
                return Err("usage: mm computers [--json] [--socket <path>]".to_owned());
            }
            let socket = match socket {
                Some(s) => s,
                None => default_mmmux_socket_path()?,
            };
            Ok(Some(PublicV2Command::Computers { json, socket }))
        }
        "pause" => {
            let (json, socket, pos) =
                parse_common_ipc_flags(&args[1..], "usage: mm pause [--json] [--socket <path>]")?;
            if !pos.is_empty() {
                return Err("usage: mm pause [--json] [--socket <path>]".to_owned());
            }
            let socket = match socket {
                Some(s) => s,
                None => default_mmmux_socket_path()?,
            };
            Ok(Some(PublicV2Command::Pause { json, socket }))
        }
        "resume" => {
            let (json, socket, pos) =
                parse_common_ipc_flags(&args[1..], "usage: mm resume [--json] [--socket <path>]")?;
            if !pos.is_empty() {
                return Err("usage: mm resume [--json] [--socket <path>]".to_owned());
            }
            let socket = match socket {
                Some(s) => s,
                None => default_mmmux_socket_path()?,
            };
            Ok(Some(PublicV2Command::Resume { json, socket }))
        }
        "guard" => {
            let Some(sub) = args.get(1).map(String::as_str) else {
                return Err(
                    "usage: mm guard <list|approve <id>|deny <id>> [--json] [--socket <path>]"
                        .to_owned(),
                );
            };
            match sub {
                "list" => {
                    let (json, socket, pos) = parse_common_ipc_flags(
                        &args[2..],
                        "usage: mm guard list [--json] [--socket <path>]",
                    )?;
                    if !pos.is_empty() {
                        return Err("usage: mm guard list [--json] [--socket <path>]".to_owned());
                    }
                    let socket = match socket {
                        Some(s) => s,
                        None => default_mmmux_socket_path()?,
                    };
                    Ok(Some(PublicV2Command::GuardList { json, socket }))
                }
                "approve" => {
                    let mut json = false;
                    let mut socket: Option<PathBuf> = None;
                    let mut trust_folder: Option<PathBuf> = None;
                    let mut approval_id: Option<String> = None;
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--json" => {
                                json = true;
                                i += 1;
                            }
                            "--socket" => {
                                let val = args
                                    .get(i + 1)
                                    .ok_or_else(|| "missing value for --socket".to_owned())?;
                                socket = Some(PathBuf::from(val));
                                i += 2;
                            }
                            "--trust-folder" => {
                                let val = args
                                    .get(i + 1)
                                    .ok_or_else(|| "missing value for --trust-folder".to_owned())?;
                                trust_folder = Some(PathBuf::from(val));
                                i += 2;
                            }
                            flag if flag.starts_with('-') => {
                                return Err(format!(
                                    "unknown flag '{flag}'; usage: mm guard approve <id> [--trust-folder <path>] [--json] [--socket <path>]"
                                ));
                            }
                            id if approval_id.is_none() => {
                                approval_id = Some(id.to_owned());
                                i += 1;
                            }
                            extra => {
                                return Err(format!(
                                    "unexpected argument '{extra}'; usage: mm guard approve <id> [--trust-folder <path>] [--json] [--socket <path>]"
                                ));
                            }
                        }
                    }
                    let approval_id = approval_id.ok_or_else(|| {
                        "usage: mm guard approve <approval_id> [--trust-folder <path>] [--json] [--socket <path>]"
                            .to_owned()
                    })?;
                    let socket = match socket {
                        Some(s) => s,
                        None => default_mmmux_socket_path()?,
                    };
                    Ok(Some(PublicV2Command::GuardApprove {
                        approval_id,
                        trust_folder,
                        json,
                        socket,
                    }))
                }
                "deny" => {
                    let (json, socket, pos) = parse_common_ipc_flags(
                        &args[2..],
                        "usage: mm guard deny <approval_id> [--json] [--socket <path>]",
                    )?;
                    if pos.len() != 1 {
                        return Err(
                            "usage: mm guard deny <approval_id> [--json] [--socket <path>]"
                                .to_owned(),
                        );
                    }
                    let socket = match socket {
                        Some(s) => s,
                        None => default_mmmux_socket_path()?,
                    };
                    Ok(Some(PublicV2Command::GuardDeny {
                        approval_id: pos.into_iter().next().unwrap_or_default(),
                        json,
                        socket,
                    }))
                }
                other => Err(format!(
                    "unknown guard subcommand '{other}'; usage: mm guard <list|approve <id>|deny <id>> [--json] [--socket <path>]"
                )),
            }
        }
        "attach" => {
            let has_explicit_transport = args[1..].iter().any(|a| {
                a == "--socket"
                    || a.starts_with("--socket=")
                    || a == "--ws-url"
                    || a.starts_with("--ws-url=")
            });
            if !is_v2_brand_argv0(argv0) && !has_explicit_transport {
                return Ok(None);
            }
            const USAGE: &str = "usage: mm attach <terminal_id> [--device <id>|--on <id>] [--read-only|--observe|--write] [--socket <path>] [--ws-url <url>] [--cols <n>] [--rows <n>]";
            let mut target: Option<String> = None;
            let mut device_id = "dev_local".to_owned();
            let mut read_only = false;
            let mut socket: Option<PathBuf> = None;
            let mut ws_url: Option<String> = None;
            let mut cols: Option<u16> = None;
            let mut rows: Option<u16> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--read-only" | "--observe" => {
                        read_only = true;
                        i += 1;
                    }
                    "--write" => {
                        read_only = false;
                        i += 1;
                    }
                    "--device" | "--on" => {
                        let val = args
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for {}\n{USAGE}", args[i]))?;
                        device_id = val.to_owned();
                        i += 2;
                    }
                    "--socket" => {
                        let val = args
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for --socket\n{USAGE}"))?;
                        socket = Some(PathBuf::from(val));
                        i += 2;
                    }
                    arg if arg.starts_with("--socket=") => {
                        let val = &arg["--socket=".len()..];
                        if val.is_empty() {
                            return Err(format!("empty --socket= value\n{USAGE}"));
                        }
                        socket = Some(PathBuf::from(val));
                        i += 1;
                    }
                    "--ws-url" => {
                        let val = args
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for --ws-url\n{USAGE}"))?;
                        validate_managed_cloud_ws_url(val)?;
                        ws_url = Some(val.to_owned());
                        i += 2;
                    }
                    "--cols" => {
                        let val = args
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for --cols\n{USAGE}"))?;
                        let parsed = val
                            .parse::<u16>()
                            .map_err(|e| format!("invalid --cols '{val}': {e}"))?;
                        if parsed == 0 || parsed > PTY_MAX_RESIZE_DIM {
                            return Err(format!("--cols must be within 1..={PTY_MAX_RESIZE_DIM}"));
                        }
                        cols = Some(parsed);
                        i += 2;
                    }
                    "--rows" => {
                        let val = args
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for --rows\n{USAGE}"))?;
                        let parsed = val
                            .parse::<u16>()
                            .map_err(|e| format!("invalid --rows '{val}': {e}"))?;
                        if parsed == 0 || parsed > PTY_MAX_RESIZE_DIM {
                            return Err(format!("--rows must be within 1..={PTY_MAX_RESIZE_DIM}"));
                        }
                        rows = Some(parsed);
                        i += 2;
                    }
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown flag '{flag}'\n{USAGE}"));
                    }
                    pos if target.is_none() => {
                        if pos.trim().is_empty() {
                            return Err(format!("terminal_id must not be empty\n{USAGE}"));
                        }
                        target = Some(pos.to_owned());
                        i += 1;
                    }
                    extra => {
                        return Err(format!("unexpected argument '{extra}'\n{USAGE}"));
                    }
                }
            }
            let target = target.ok_or_else(|| USAGE.to_owned())?;
            let socket = match socket {
                Some(s) => s,
                None => default_mmmux_socket_path()?,
            };
            Ok(Some(PublicV2Command::Attach(AttachCliArgs {
                target,
                device_id,
                read_only,
                socket,
                ws_url,
                cols,
                rows,
            })))
        }
        _ => Ok(None),
    }
}

#[cfg(unix)]
fn decode_ed25519_32(b64: &str, label: &str) -> Result<[u8; 32], String> {
    let raw = URL_SAFE_NO_PAD
        .decode(b64.trim().as_bytes())
        .map_err(|e| format!("invalid base64url {label}: {e}"))?;
    raw.try_into()
        .map_err(|_| format!("{label} must decode to exactly 32 bytes"))
}

#[cfg(unix)]
fn load_device_signing_key_file(path: &Path) -> Result<SigningKey, String> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::io::Read as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let fd = openat(
        rustix::fs::CWD,
        path.as_os_str().as_bytes(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| format!("open device key file {}: {e}", path.display()))?;
    let file = std::fs::File::from(fd);
    let meta = file
        .metadata()
        .map_err(|e| format!("fstat device key file {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "refusing non-regular device key file {}",
            path.display()
        ));
    }
    let current_uid = rustix::process::geteuid().as_raw();
    if meta.uid() != current_uid {
        return Err(format!(
            "refusing device key file {} not owned by current user",
            path.display()
        ));
    }
    if meta.permissions().mode() & 0o777 != 0o600 {
        return Err(format!(
            "refusing device key file {} with permissions != 0600",
            path.display()
        ));
    }
    if meta.len() > 64 * 1024 {
        return Err(format!(
            "refusing oversized device key file {} (> 64 KiB)",
            path.display()
        ));
    }
    let mut raw = String::new();
    file.take(64 * 1024 + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("read device key file {}: {e}", path.display()))?;
    if raw.len() > 64 * 1024 {
        return Err(format!(
            "refusing oversized device key file {} (> 64 KiB)",
            path.display()
        ));
    }
    let bytes = decode_ed25519_32(&raw, "--device-key-file")?;
    Ok(SigningKey::from_bytes(&bytes))
}

#[cfg(unix)]
fn prepare_managed_cloud(
    args: &ServeCliArgs,
) -> Result<Option<ManagedCloudV2ClientConfig>, String> {
    if args.cloud == CloudMode::LocalOnly {
        return Ok(None);
    }
    let credentials = if args.ws_url.is_none()
        && (args.cloud == CloudMode::Required || std::env::var_os("HOME").is_some())
    {
        CloudCredentials::load(&CloudCredentials::path()?)?
    } else {
        None
    };
    if args.cloud == CloudMode::Required && credentials.is_none() {
        return Err("cloud credentials are missing; run mm login first".to_owned());
    }

    let paired = credentials.is_some();
    let (ws_url, device_id, tenant_id, device_signing_key) = if let Some(credentials) = credentials
    {
        let key = credentials.signing_key()?;
        (
            credentials.relay_ws_url,
            credentials.device_id,
            credentials.tenant_id,
            key,
        )
    } else if let Some(ws_url) = args.ws_url.clone() {
        validate_managed_cloud_ws_url(&ws_url)?;
        let key = match args.device_key_file.as_deref() {
            Some(path) => load_device_signing_key_file(path)?,
            None => generate_ephemeral_signing_key().map_err(|e| e.to_string())?,
        };
        (ws_url, args.device_id.clone(), args.tenant_id.clone(), key)
    } else {
        return Ok(None);
    };

    let mut keyring = EntitlementKeyring::default();
    let mut add_key = |kid: &str, public_key: &str| -> Result<(), String> {
        let bytes = decode_ed25519_32(public_key, "entitlement public key")?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .map_err(|e| format!("invalid entitlement public key: {e}"))?;
        keyring.insert(kid, key).map_err(|e| e.to_string())
    };
    if let Some(key) = &args.hub_pubkey_b64 {
        add_key(&args.hub_kid, key)?;
    } else if paired {
        for entry in mmmux_core::brand::BRAND_ENTITLEMENT_PUBKEYS_V1 {
            let (kid, key) = entry
                .rsplit_once(':')
                .ok_or("invalid branded entitlement key")?;
            add_key(kid, key)?;
        }
    }
    let mut cfg = ManagedCloudV2ClientConfig::new(
        ws_url,
        device_id.clone(),
        tenant_id,
        device_signing_key.clone(),
        keyring,
        args.os_arch.clone(),
    );
    cfg.paired = paired;
    cfg.p2p_bind_addr = args.p2p_bind.or_else(|| {
        if paired {
            "0.0.0.0:0".parse().ok()
        } else {
            None
        }
    });
    if paired
        && let Some(hub_url) = crate::cloud_client::CloudCredentials::path()
            .ok()
            .and_then(|p| {
                crate::cloud_client::CloudCredentials::load(&p)
                    .ok()
                    .flatten()
            })
            .map(|c| c.hub_url().to_owned())
    {
        let (peer_keyring, peer_entries) = fetch_tenant_peer_directory_with_endpoints(
            &hub_url,
            &device_id,
            &device_signing_key,
            &[],
            None,
        );
        cfg.p2p_peers = peer_keyring;
        cfg.peer_directory = peer_entries;
    }
    Ok(Some(cfg))
}

/// Best-effort fetch of same-tenant peer Ed25519 public keys, online status, and
/// advertised LAN/Tailnet endpoints from `GET {hub_url}/api/v2/devices/peers`.
/// Also advertises the caller's own LAN/Tailnet direct listener endpoints in headers.
#[cfg(unix)]
fn fetch_tenant_peer_directory_with_endpoints(
    hub_url: &str,
    device_id: &str,
    signing_key: &SigningKey,
    local_lan_addrs: &[SocketAddr],
    local_tailnet_addr: Option<SocketAddr>,
) -> (
    PeerKeyring,
    Vec<crate::direct_mesh_pool::PeerDirectoryEntry>,
) {
    let mut keyring = PeerKeyring::default();
    let mut entries = Vec::new();
    let url = format!("{}/api/v2/devices/peers", hub_url.trim_end_matches('/'));
    let ts = unix_now();
    let msg = format!("{ts}:{device_id}");
    let sig_b64 = URL_SAFE_NO_PAD.encode(signing_key.sign(msg.as_bytes()).to_bytes());
    let mut cmd = std::process::Command::new("/usr/bin/curl");
    cmd.args([
        "-fsS",
        "--max-time",
        "3",
        "-H",
        &format!("X-MMMUX-Device-Id: {device_id}"),
        "-H",
        &format!("X-MMMUX-Timestamp: {ts}"),
        "-H",
        &format!("X-MMMUX-Signature: {sig_b64}"),
    ]);
    if !local_lan_addrs.is_empty() {
        let csv = local_lan_addrs
            .iter()
            .map(SocketAddr::to_string)
            .collect::<Vec<_>>()
            .join(",");
        cmd.args(["-H", &format!("X-MMMUX-Lan-Addrs: {csv}")]);
    }
    if let Some(ts_addr) = local_tailnet_addr {
        cmd.args(["-H", &format!("X-MMMUX-Tailnet-Addr: {ts_addr}")]);
    }
    cmd.arg(&url);
    let Ok(out) = cmd.output() else {
        return (keyring, entries);
    };
    if !out.status.success() {
        return (keyring, entries);
    }
    let Ok(body) = serde_json::from_slice::<Value>(&out.stdout) else {
        return (keyring, entries);
    };
    let Some(peers) = body.get("peers").and_then(Value::as_array) else {
        return (keyring, entries);
    };
    for item in peers {
        let Some(pid) = item.get("device_id").and_then(Value::as_str) else {
            continue;
        };
        let pub_b64 = item
            .get("pubkey_ed25519")
            .and_then(Value::as_str)
            .unwrap_or("");
        if pid != device_id
            && let Ok(bytes) = decode_ed25519_32(pub_b64, "peer ed25519 pubkey")
            && let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&bytes)
        {
            let _ = keyring.pin_peer(pid.to_owned(), vk);
        }
        let lan_addrs: Vec<SocketAddr> = item
            .get("lan_addrs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|s| s.parse::<SocketAddr>().ok())
                    .collect()
            })
            .unwrap_or_default();
        let tailnet_parsed: Option<SocketAddr> = item
            .get("tailnet_addr")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<SocketAddr>().ok());
        let (tailnet_ipv4, tailnet_port) = match tailnet_parsed {
            Some(SocketAddr::V4(v4)) if crate::direct_mesh_pool::is_tailnet_ipv4(*v4.ip()) => {
                (Some(*v4.ip()), Some(v4.port()))
            }
            _ => (None, None),
        };
        entries.push(crate::direct_mesh_pool::PeerDirectoryEntry {
            device_id: pid.to_owned(),
            device_name: item
                .get("device_name")
                .and_then(Value::as_str)
                .unwrap_or(pid)
                .to_owned(),
            os_platform: item
                .get("os_platform")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            pubkey_ed25519: pub_b64.to_owned(),
            online: item.get("online").and_then(Value::as_bool).unwrap_or(false),
            enrollment_mode: item
                .get("enrollment_mode")
                .and_then(Value::as_str)
                .unwrap_or("direct_enrolled")
                .to_owned(),
            lan_addrs,
            tailnet_ipv4,
            tailnet_port,
            udp_p2p_addr: None,
        });
    }
    (keyring, entries)
}

/// Spawn the Ed25519 mutually-authenticated LAN/Tailnet direct TCP RPC server.
/// Rejects any unsigned, replayed, mismatched-target, or out-of-tenant request.
#[cfg(unix)]
async fn spawn_direct_mesh_tcp_server(
    runtime: Arc<HostV2Runtime>,
    local_device_id: String,
    peer_keyring: Arc<RwLock<PeerKeyring>>,
    mut stop_rx: watch::Receiver<bool>,
) -> Option<(u16, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.ok()?;
    let port = listener.local_addr().ok()?.port();
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    let Ok((stream, _peer_addr)) = accept_res else {
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let rt = Arc::clone(&runtime);
                    let dev_id = local_device_id.clone();
                    let kr = Arc::clone(&peer_keyring);
                    tokio::spawn(async move {
                        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
                        let (rh, mut wh) = tokio::io::split(stream);
                        let mut reader = BufReader::new(
                            rh.take(crate::direct_mesh_pool::DIRECT_MESH_MAX_FRAME_BYTES as u64),
                        );
                        let mut line = String::new();
                        let Ok(Ok(n)) = tokio::time::timeout(
                            Duration::from_secs(5),
                            reader.read_line(&mut line),
                        )
                        .await
                        else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req: crate::direct_mesh_pool::SignedDirectMeshRequest =
                            match serde_json::from_str(line.trim()) {
                                Ok(v) => v,
                                Err(_) => {
                                    let _ = wh
                                        .write_all(b"{\"ok\":false,\"delivery_state\":\"not_delivered\",\"code\":\"invalid_frame\"}\n")
                                        .await;
                                    return;
                                }
                            };
                        let verified = kr.read().ok().map(|guard| {
                            crate::direct_mesh_pool::verify_direct_mesh_request(
                                &req, &dev_id, &guard,
                            )
                        });
                        if !matches!(verified, Some(Ok(()))) {
                            let reason = match verified {
                                Some(Err(e)) => e,
                                _ => "peer keyring unavailable".to_owned(),
                            };
                            let err_json = json!({
                                "ok": false,
                                "delivery_state": "not_delivered",
                                "code": "direct_auth_failed",
                                "message": reason,
                            });
                            let _ = wh
                                .write_all(format!("{err_json}\n").as_bytes())
                                .await;
                            return;
                        }

                        if req.rpc.get("method").and_then(Value::as_str) == Some("mesh.ping") {
                            let pong = json!({
                                "ok": true,
                                "responder_device_id": dev_id,
                                "result": { "pong": true, "device_id": dev_id },
                            });
                            let _ = wh.write_all(format!("{pong}\n").as_bytes()).await;
                            let _ = wh.flush().await;
                            return;
                        }

                        let mut clean_rpc = req.rpc;
                        if let Some(args_obj) = clean_rpc
                            .pointer_mut("/params/arguments")
                            .and_then(Value::as_object_mut)
                        {
                            args_obj.remove("computer");
                        }
                        let caller = format!("peer_direct:{}", req.caller_device_id);
                        let inner = crate::mcp_stdio::handle_jsonrpc_request_with_caller(
                            &rt,
                            &dev_id,
                            Some(ToolProfile::Pro18),
                            &caller,
                            clean_rpc,
                        )
                        .await;
                        let result_payload = inner
                            .as_ref()
                            .and_then(|v| v.get("result").cloned())
                            .unwrap_or_else(|| {
                                json!({
                                    "isError": true,
                                    "content": [{ "type": "text", "text": "empty peer response" }]
                                })
                            });
                        let resp = json!({
                            "ok": true,
                            "responder_device_id": dev_id,
                            "result": result_payload,
                        });
                        let _ = wh.write_all(format!("{resp}\n").as_bytes()).await;
                        let _ = wh.flush().await;
                    });
                }
            }
        }
    });
    Some((port, handle))
}

/// Run `mmmuxd serve`: starts `HostV2Runtime`, binds `mmmuxd.sock`, and optionally
/// maintains a `/v2/ws` session until `stop_rx` is signaled.
#[cfg(unix)]
pub async fn run_serve_command(
    args: ServeCliArgs,
    stop_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    args.validate_allow_exec()?;
    let prepared_ws_cfg = prepare_managed_cloud(&args)?;
    run_prepared_serve(args, prepared_ws_cfg, stop_rx).await
}

#[cfg(unix)]
fn configure_serve_workspaces(runtime: &HostV2Runtime, args: &ServeCliArgs) -> Result<(), String> {
    if args.workspaces.is_empty() && args.cloud == CloudMode::Required {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.parent().is_some())
            .ok_or("cloud mode requires an absolute HOME directory or explicit --workspace")?;
        runtime.authorize_workspace(&home)?;
        return Ok(());
    }

    let mut rules = Vec::new();
    for ws in &args.workspaces {
        let root = runtime.authorize_workspace(ws)?;
        if args.allow_exec {
            rules.push(mmmux_core::guard::ScopedAutomationRule {
                rule_id: "--allow-exec".into(),
                path_prefix: root.canonical_path.clone(),
                allowed_tools: vec!["mmmux_exec".into()],
                // Gate 4 still filters destructive commands and checks the hosted ticket.
                command_prefixes: vec![String::new()],
                expires_at_unix: u64::MAX,
                remaining_uses: u32::MAX,
            });
        }
    }
    if !rules.is_empty() {
        runtime
            .guard
            .automation_rules
            .lock()
            .map_err(|_| "workspace automation rules unavailable")?
            .extend(rules);
    }
    Ok(())
}

#[cfg(unix)]
async fn run_prepared_serve(
    args: ServeCliArgs,
    prepared_ws_cfg: Option<ManagedCloudV2ClientConfig>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let device_id = prepared_ws_cfg
        .as_ref()
        .map_or(&args.device_id, |cfg| &cfg.device_id);

    std::fs::create_dir_all(&args.socket_dir)
        .map_err(|e| format!("create socket dir {}: {e}", args.socket_dir.display()))?;
    let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
    let runtime = Arc::new(HostV2Runtime::new(slot, Some(device_id.clone())));
    if args.full_access && args.accept_full_access_risk {
        runtime.guard.set_local_full_access(true);
        runtime.ipc_state.set_full_access_enabled(true);
    }
    configure_serve_workspaces(&runtime, &args)?;
    runtime.install_resident_direct_mesh_pool();
    runtime.install_default_udp_data_handler();
    runtime.install_workspace_revocation_handler();
    runtime.install_local_mcp_handler();
    {
        let pool_obs = Arc::clone(&runtime.direct_mesh_pool);
        runtime
            .ipc_state
            .set_mesh_observability_provider(Some(Arc::new(move || {
                crate::direct_mesh_pool::format_mesh_observability_json(&pool_obs)
            })));
    }
    let live_peer_keyring = Arc::new(RwLock::new(
        prepared_ws_cfg
            .as_ref()
            .map(|c| c.p2p_peers.clone())
            .unwrap_or_default(),
    ));
    let mut direct_mesh_server_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut peer_sync_task: Option<tokio::task::JoinHandle<()>> = None;
    if let Some(ref cfg) = prepared_ws_cfg {
        if !cfg.peer_directory.is_empty() {
            runtime
                .direct_mesh_pool
                .update_peer_directory(cfg.peer_directory.clone());
            let computers: Vec<ComputerStatus> = cfg
                .peer_directory
                .iter()
                .map(|p| ComputerStatus {
                    device_id: p.device_id.clone(),
                    name: p.device_name.clone(),
                    os: p.os_platform.clone(),
                    online: p.online,
                    route: mmmux_core::direct_pool_port::DirectRoute::ManagedCloudRelay,
                    rtt_ms: None,
                    authorized_folders: Vec::new(),
                })
                .collect();
            runtime.ipc_state.set_computers(computers);
        }
        let hub_url_opt = crate::cloud_client::CloudCredentials::path()
            .ok()
            .and_then(|p| {
                crate::cloud_client::CloudCredentials::load(&p)
                    .ok()
                    .flatten()
            })
            .map(|c| c.hub_url().to_owned());
        runtime.direct_mesh_pool.set_dispatcher(Some(
            crate::direct_mesh_pool::build_live_mesh_dispatcher(
                cfg.device_id.clone(),
                cfg.device_signing_key.clone(),
                hub_url_opt.clone(),
            ),
        ));
        if cfg.paired {
            let mut advertised_lan: Vec<SocketAddr> = Vec::new();
            let mut advertised_tailnet: Option<SocketAddr> = None;
            if let Some((mesh_port, srv_handle)) = spawn_direct_mesh_tcp_server(
                Arc::clone(&runtime),
                cfg.device_id.clone(),
                Arc::clone(&live_peer_keyring),
                stop_rx.clone(),
            )
            .await
            {
                direct_mesh_server_task = Some(srv_handle);
                for ip in crate::direct_mesh_pool::discover_local_lan_ipv4s() {
                    advertised_lan.push(SocketAddr::new(std::net::IpAddr::V4(ip), mesh_port));
                }
                let ts_status = runtime.direct_mesh_pool.tailscale_status_cached();
                if ts_status.running
                    && let Some(ts_ip) = ts_status.self_tailnet_ipv4s.first().copied()
                {
                    advertised_tailnet =
                        Some(SocketAddr::new(std::net::IpAddr::V4(ts_ip), mesh_port));
                }
                log_daemon_line(
                    Some(&args.socket_dir),
                    &format!(
                        "direct mesh TCP listener bound on port {mesh_port} (lan={:?}, tailnet={:?})",
                        advertised_lan, advertised_tailnet
                    ),
                );
            }
            if let Some(hub_url) = hub_url_opt {
                let rt_sync = Arc::clone(&runtime);
                let kr_sync = Arc::clone(&live_peer_keyring);
                let dev_sync = cfg.device_id.clone();
                let key_sync = cfg.device_signing_key.clone();
                let mut stop_peer = stop_rx.clone();
                peer_sync_task = Some(tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(Duration::from_secs(20));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        tokio::select! {
                            _ = stop_peer.changed() => {
                                if *stop_peer.borrow() {
                                    break;
                                }
                            }
                            _ = ticker.tick() => {
                                let url_c = hub_url.clone();
                                let dev_c = dev_sync.clone();
                                let key_c = key_sync.clone();
                                let lan_c = advertised_lan.clone();
                                let ts_c = advertised_tailnet;
                                let fetched = tokio::task::spawn_blocking(move || {
                                    fetch_tenant_peer_directory_with_endpoints(
                                        &url_c, &dev_c, &key_c, &lan_c, ts_c,
                                    )
                                })
                                .await;
                                let Ok((fresh_kr, fresh_peers)) = fetched else {
                                    continue;
                                };
                                if fresh_peers.is_empty() {
                                    continue;
                                }
                                if let Ok(mut g) = kr_sync.write() {
                                    *g = fresh_kr;
                                }
                                rt_sync
                                    .direct_mesh_pool
                                    .update_peer_directory(fresh_peers.clone());

                                let mut min_direct_rtt: Option<u32> = None;
                                for peer in &fresh_peers {
                                    if peer.device_id == dev_sync || !peer.online {
                                        continue;
                                    }
                                    if peer.lan_addrs.is_empty() && peer.tailnet_ipv4.is_none() {
                                        continue;
                                    }
                                    let p_clone = peer.clone();
                                    let dev_p = dev_sync.clone();
                                    let key_p = key_sync.clone();
                                    if let Ok(Some((tier, rtt_ms))) =
                                        tokio::task::spawn_blocking(move || {
                                            crate::direct_mesh_pool::probe_peer_direct_rtt_signed(
                                                &p_clone, &dev_p, &key_p,
                                            )
                                        })
                                        .await
                                    {
                                        rt_sync.direct_mesh_pool.record_rtt_sample(
                                            &peer.device_id,
                                            tier,
                                            rtt_ms,
                                            true,
                                        );
                                        min_direct_rtt = Some(match min_direct_rtt {
                                            Some(cur) => cur.min(rtt_ms),
                                            None => rtt_ms,
                                        });
                                    }
                                }
                                if let Some(rtt) = min_direct_rtt {
                                    rt_sync.ipc_state.set_p2p_status(
                                        mmmux_core::p2p_mesh::P2pMeshState::DirectP2PPromoted,
                                        Some(rtt as f64),
                                    );
                                }

                                let diags = rt_sync.direct_mesh_pool.peer_route_diagnostics();
                                let diag_map: BTreeMap<
                                    String,
                                    crate::direct_mesh_pool::PeerRouteDiagnostic,
                                > = diags
                                    .into_iter()
                                    .map(|d| (d.device_id.clone(), d))
                                    .collect();
                                let computers: Vec<ComputerStatus> = fresh_peers
                                    .iter()
                                    .map(|p| {
                                        let d_opt = diag_map.get(&p.device_id);
                                        let (route, rtt_ms) = match d_opt {
                                            Some(d) => {
                                                let r = match d.active_tier {
                                                    crate::direct_mesh_pool::TransportPriorityTier::P1EstablishedHealthyDirect
                                                    | crate::direct_mesh_pool::TransportPriorityTier::P2LanDirect
                                                    | crate::direct_mesh_pool::TransportPriorityTier::P4NativeUdpP2p => {
                                                        mmmux_core::direct_pool_port::DirectRoute::UserSpaceEasyTier
                                                    }
                                                    crate::direct_mesh_pool::TransportPriorityTier::P3TailscaleDirect => {
                                                        mmmux_core::direct_pool_port::DirectRoute::TailnetDirect
                                                    }
                                                    _ => mmmux_core::direct_pool_port::DirectRoute::ManagedCloudRelay,
                                                };
                                                (r, d.rtt_ms)
                                            }
                                            None => (
                                                mmmux_core::direct_pool_port::DirectRoute::ManagedCloudRelay,
                                                None,
                                            ),
                                        };
                                        ComputerStatus {
                                            device_id: p.device_id.clone(),
                                            name: p.device_name.clone(),
                                            os: p.os_platform.clone(),
                                            online: p.online,
                                            route,
                                            rtt_ms,
                                            authorized_folders: Vec::new(),
                                        }
                                    })
                                    .collect();
                                rt_sync.ipc_state.set_computers(computers);
                            }
                        }
                    }
                }));
            }
        }
    }
    let _ = (&direct_mesh_server_task, &peer_sync_task);
    runtime
        .ipc_state
        .set_event_ledger_path(&args.socket_dir.join("events.db"))?;
    if let Ok(mut mon) = runtime.hc_monitor.lock() {
        mon.sync_min_local_seq(runtime.ipc_state.max_local_task_seq().saturating_add(1));
    }

    let sock_path = args.socket_dir.join(BRAND_IPC_SOCKET_NAME);
    runtime
        .kernel_registry
        .mm_native()
        .set_socket_path(sock_path.clone());
    runtime
        .kernel_registry
        .mm_native()
        .set_tmp_root(args.socket_dir.join("native-tmp"));
    let server = IpcServer::bind_unix(&sock_path, Arc::clone(&runtime.ipc_state)).await?;
    let ipc_handle = server.spawn();

    // Start authenticated loopback SSE (`/v2/events/stream`) + `[[wake_hooks]]` bridge.
    let (events_info, events_task) = crate::local_events::start_local_events_server(
        &args.socket_dir,
        Arc::clone(&runtime.ipc_state),
        &args.socket_dir,
        stop_rx.clone(),
    )
    .await?;
    log_daemon_line(
        Some(&args.socket_dir),
        &format!("local events SSE listening on {}", events_info.events_url),
    );

    let standalone_sampler = if prepared_ws_cfg.is_none() {
        let (alive_tx, alive_rx) = watch::channel(!*stop_rx.borrow());
        Some((
            alive_tx,
            spawn_task_transition_sampler(Arc::clone(&runtime), alive_rx),
        ))
    } else {
        None
    };

    // Periodically sync discovered kernel sessions into SQLite SessionGraph.
    let ipc_sync = Arc::clone(&runtime.ipc_state);
    let mut stop_sync = stop_rx.clone();
    let sync_task = tokio::spawn(async move {
        let _ = ipc_sync.sync_session_registry_to_graph().await;
        let mut ticker = tokio::time::interval(Duration::from_secs(10));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        while !*stop_sync.borrow() {
            tokio::select! {
                changed = stop_sync.changed() => {
                    if changed.is_err() || *stop_sync.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if *stop_sync.borrow() {
                        break;
                    }
                    let _ = ipc_sync.sync_session_registry_to_graph().await;
                }
            }
        }
    });

    let ipc_maint = Arc::clone(&runtime.ipc_state);
    let mut stop_maint = stop_rx.clone();
    let maint_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        while !*stop_maint.borrow() {
            tokio::select! {
                changed = stop_maint.changed() => {
                    if changed.is_err() || *stop_maint.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if *stop_maint.borrow() {
                        break;
                    }
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let ipc_bg = Arc::clone(&ipc_maint);
                    if let Ok(Err(err)) = tokio::task::spawn_blocking(move || {
                        ipc_bg.run_event_ledger_maintenance(now_ms)
                    })
                    .await
                    {
                        eprintln!("warn: event ledger maintenance failed: {err}");
                    }
                }
            }
        }
    });

    let session_res = if let Some(cfg) = prepared_ws_cfg {
        let mut retry_delay = Duration::from_secs(1);
        loop {
            if *stop_rx.borrow() {
                break Ok(());
            }
            let started = tokio::time::Instant::now();
            let rt_exec = Arc::clone(&runtime);
            let result = run_managed_cloud_v2_session_with_proof(
                &cfg,
                Arc::clone(&runtime),
                stop_rx.clone(),
                move |compiled, exec_proof, cancel_rx| {
                    let rt_inner = Arc::clone(&rt_exec);
                    async move {
                        execute_local_sandboxed_mcp_tool_with_proof(
                            compiled, &rt_inner, exec_proof, cancel_rx,
                        )
                        .await
                    }
                },
            )
            .await;
            if !cfg.paired {
                break result;
            }
            if *stop_rx.borrow() || stop_rx.has_changed().is_err() {
                break Ok(());
            }
            if started.elapsed() >= Duration::from_secs(60) {
                retry_delay = Duration::from_secs(1);
            }
            let reason = result
                .as_ref()
                .err()
                .map_or("connection closed", String::as_str);
            if reason.contains("backend_unavailable") && retry_delay > Duration::from_secs(2) {
                retry_delay = Duration::from_secs(2);
            }
            log_daemon_line(
                Some(&args.socket_dir),
                &format!("{reason}; retrying in {}s", retry_delay.as_secs()),
            );
            tokio::select! {
                _ = stop_rx.changed() => break Ok(()),
                _ = tokio::time::sleep(retry_delay) => {}
            }
            retry_delay = (retry_delay * 2).min(Duration::from_secs(60));
            if reason.contains("backend_unavailable") && retry_delay > Duration::from_secs(2) {
                retry_delay = Duration::from_secs(2);
            }
        }
    } else {
        while !*stop_rx.borrow() {
            if stop_rx.changed().await.is_err() {
                break;
            }
        }
        Ok(())
    };

    if let Some((alive_tx, sampler)) = standalone_sampler {
        let _ = alive_tx.send(false);
        sampler.abort();
        let _ = sampler.await;
    }
    sync_task.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), sync_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), events_task).await;
    maint_task.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), maint_task).await;
    runtime.ipc_state.checkpoint_event_ledger_wal();
    ipc_handle.shutdown().await;
    session_res
}

#[cfg(not(unix))]
pub async fn run_serve_command(
    _args: ServeCliArgs,
    _stop_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    Err("mmmuxd serve Unix domain socket IPC is only supported on Unix targets".to_owned())
}

#[cfg(unix)]
fn format_cli_output(json_mode: bool, value: &Value, human: String) -> Result<String, String> {
    if json_mode {
        serde_json::to_string_pretty(value).map_err(|e| format!("serialize cli output: {e}"))
    } else {
        Ok(human)
    }
}

/// Execute a client `mm` / `mmmux` IPC command over `IpcClient::connect_unix`.
#[cfg(unix)]
pub async fn execute_public_v2_cli_command(cmd: PublicV2Command) -> Result<String, String> {
    match cmd {
        PublicV2Command::Serve(_) => Err("serve must be started via run_serve_command".to_owned()),
        PublicV2Command::Attach(_) => {
            Err("attach must be started via run_v2_attach_command".to_owned())
        }
        PublicV2Command::Status { json, socket } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let val = client
                .daemon_status()
                .await
                .map_err(|e| format!("daemon.status failed ({}): {}", e.code, e.message))?;
            let p2p_state = val["active_p2p_state"].as_str().unwrap_or("?");
            let p2p_rtt = val["p2p_rtt_ms"].as_f64();
            let peer_class = val["p2p_peer_class"].as_str();
            let path_label =
                crate::cli_fallback::classify_transport_path(p2p_state, p2p_rtt, peer_class)
                    .as_str();
            let rtt_str = match path_label {
                "LAN Direct" | "P2P UDP" => p2p_rtt
                    .map(|ms| format!("{}", ms.round().max(0.0) as u64))
                    .or_else(|| val["relay_rtt_ms"].as_u64().map(|ms| ms.to_string()))
                    .unwrap_or_else(|| "--".to_owned()),
                _ => val["relay_rtt_ms"]
                    .as_u64()
                    .map_or_else(|| "--".to_owned(), |ms| ms.to_string()),
            };
            let ver = val["version"].as_str().unwrap_or("?");
            let date_suffix = mmmux_core::brand::parse_calver_date(ver)
                .map_or_else(String::new, |(y, m, d)| format!(" ({y:04}-{m:02}-{d:02})"));
            let human = format!(
                "{} v{}{} | path={} | p2p={} | rtt={}ms | full_access={} | kill_switch={} | region={} | pending={} | workspaces={}",
                val["daemon_name"].as_str().unwrap_or(BRAND_DAEMON),
                ver,
                date_suffix,
                path_label,
                p2p_state,
                rtt_str,
                val["full_access_enabled"].as_bool().unwrap_or(false),
                val["kill_switch_engaged"].as_bool().unwrap_or(false),
                val["active_region"].as_str().unwrap_or("none"),
                val["pending_approvals_count"].as_u64().unwrap_or(0),
                val["authorized_workspaces_count"].as_u64().unwrap_or(0),
            );
            format_cli_output(json, &val, human)
        }
        PublicV2Command::Computers { json, socket } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let val = client
                .computers_list()
                .await
                .map_err(|e| format!("computers.list failed ({}): {}", e.code, e.message))?;
            let online_count = val["computers"].as_array().map_or(0, |arr| {
                arr.iter()
                    .filter(|c| c["online"].as_bool() == Some(true))
                    .count()
            });
            let human = format!("{online_count} computer(s) online");
            format_cli_output(json, &val, human)
        }
        PublicV2Command::Pause { json, socket } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let res = client.guard_set_kill_switch(true).await;
            let val = match res {
                Ok(v) if v.get("engaged").and_then(Value::as_bool) == Some(true) => v,
                Ok(v) => {
                    return Err(format!(
                        "kill switch pause conflict: daemon reported engaged={:?}",
                        v.get("engaged")
                    ));
                }
                Err(e) => {
                    let readback = client.daemon_status().await.ok();
                    return Err(format!(
                        "guard.set_kill_switch(true) failed ({}): {}; live_engaged={:?}",
                        e.code,
                        e.message,
                        readback.and_then(|s| s.get("kill_switch_engaged").cloned())
                    ));
                }
            };
            format_cli_output(
                json,
                &val,
                "mmmux kill switch ENGAGED (AI paused)".to_owned(),
            )
        }
        PublicV2Command::Resume { json, socket } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let res = client.guard_set_kill_switch(false).await;
            let val = match res {
                Ok(v) if v.get("engaged").and_then(Value::as_bool) == Some(false) => v,
                Ok(v) => {
                    return Err(format!(
                        "kill switch resume conflict: daemon reported engaged={:?}",
                        v.get("engaged")
                    ));
                }
                Err(e) => {
                    let readback = client.daemon_status().await.ok();
                    return Err(format!(
                        "guard.set_kill_switch(false) failed ({}): {}; live_engaged={:?}",
                        e.code,
                        e.message,
                        readback.and_then(|s| s.get("kill_switch_engaged").cloned())
                    ));
                }
            };
            format_cli_output(json, &val, "mmmux kill switch RESUMED".to_owned())
        }
        PublicV2Command::GuardList { json, socket } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let val = client
                .guard_list_pending(None)
                .await
                .map_err(|e| format!("guard.list_pending failed ({}): {}", e.code, e.message))?;
            let items = val["pending"].as_array().cloned().unwrap_or_default();
            let human = if items.is_empty() {
                "0 pending guard approval(s)".to_owned()
            } else {
                let mut lines = vec![format!("{} pending guard approval(s):", items.len())];
                for item in &items {
                    lines.push(format!(
                        "- {} | {} | {}",
                        item["approval_id"].as_str().unwrap_or("?"),
                        item["tool"].as_str().unwrap_or("?"),
                        item["target"].as_str().unwrap_or("?"),
                    ));
                }
                lines.join("\n")
            };
            format_cli_output(json, &val, human)
        }
        PublicV2Command::GuardApprove {
            approval_id,
            trust_folder,
            json,
            socket,
        } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let decision = if trust_folder.is_some() {
                ApprovalDecision::TrustFolderSession
            } else {
                ApprovalDecision::AllowOnce
            };
            let expected_decision = serde_json::to_value(decision)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let folder_str = trust_folder
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned());
            let val = client
                .guard_submit_decision(&approval_id, decision, None, folder_str.as_deref())
                .await
                .map_err(|e| format!("guard.submit_decision failed ({}): {}", e.code, e.message))?;
            if val.get("accepted").and_then(Value::as_bool) != Some(true)
                || val.get("approval_id").and_then(Value::as_str) != Some(approval_id.as_str())
                || val.get("decision").and_then(Value::as_str) != Some(expected_decision.as_str())
            {
                return Err(format!(
                    "guard approve receipt mismatch for '{approval_id}': {val}"
                ));
            }
            format_cli_output(json, &val, format!("approved {approval_id}"))
        }
        PublicV2Command::GuardDeny {
            approval_id,
            json,
            socket,
        } => {
            let mut client = IpcClient::connect_unix(&socket).await?;
            let val = client
                .guard_submit_decision(&approval_id, ApprovalDecision::Deny, None, None)
                .await
                .map_err(|e| format!("guard.submit_decision failed ({}): {}", e.code, e.message))?;
            if val.get("accepted").and_then(Value::as_bool) != Some(true)
                || val.get("approval_id").and_then(Value::as_str) != Some(approval_id.as_str())
                || val.get("decision").and_then(Value::as_str) != Some("Deny")
            {
                return Err(format!(
                    "guard deny receipt mismatch for '{approval_id}': {val}"
                ));
            }
            format_cli_output(json, &val, format!("denied {approval_id}"))
        }
    }
}

#[cfg(unix)]
async fn read_ndjson_line<R: tokio::io::AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Option<String>, String> {
    let mut buf = Vec::with_capacity(256);
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("read attach stream: {e}"))?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("utf8 attach stream: {e}"));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos + 1 > MAX_FRAME_BYTES {
                return Err(format!("attach frame exceeds {MAX_FRAME_BYTES} bytes"));
            }
            buf.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            return String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("utf8 attach stream: {e}"));
        }
        if buf.len() + available.len() > MAX_FRAME_BYTES {
            return Err(format!("attach frame exceeds {MAX_FRAME_BYTES} bytes"));
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

#[cfg(unix)]
async fn send_pty_frame_ndjson<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    mode: ConnectMode,
    frame: PtyAttachFrameV2,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt as _;
    let encoded =
        encode_frame(&ControlFrameV2::PtyAttachV2(frame), mode).map_err(|e| e.to_string())?;
    let mut line = encoded.into_bytes();
    line.push(b'\n');
    writer
        .write_all(&line)
        .await
        .map_err(|e| format!("write attach stream: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("flush attach stream: {e}"))?;
    Ok(())
}

/// Interactive `mm attach` protocol consumer over any NDJSON stream (Unix
/// `mmmuxd.sock` or test duplex), enforcing ordered `CreditWindow` flow control,
/// `Credit(Output)` return after stdout flush, and `Ctrl-\` (`0x1c`) `Detach`.
#[cfg(unix)]
pub async fn run_v2_attach_over_stream<S, R, W>(
    stream: S,
    input_reader: R,
    output_writer: W,
    args: &AttachCliArgs,
    initial_cols: u16,
    initial_rows: u16,
    resize_rx: Option<mpsc::Receiver<(u16, u16)>>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    R: tokio::io::AsyncRead + Unpin + Send,
    W: tokio::io::AsyncWrite + Unpin + Send,
{
    run_v2_attach_over_stream_with_quit(
        stream,
        input_reader,
        output_writer,
        args,
        initial_cols,
        initial_rows,
        resize_rx,
        None,
    )
    .await
}

/// Interactive `mm attach` protocol consumer with an out-of-band `quit_notify`
/// so `Ctrl-\` (`0x1c`) detaches immediately even under 0 credit or `ReadOnly`.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub async fn run_v2_attach_over_stream_with_quit<S, R, W>(
    stream: S,
    mut input_reader: R,
    mut output_writer: W,
    args: &AttachCliArgs,
    initial_cols: u16,
    initial_rows: u16,
    mut resize_rx: Option<mpsc::Receiver<(u16, u16)>>,
    quit_notify: Option<Arc<tokio::sync::Notify>>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    R: tokio::io::AsyncRead + Unpin + Send,
    W: tokio::io::AsyncWrite + Unpin + Send,
{
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufReader};

    static ATTACH_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = ATTACH_SEQ.fetch_add(1, Ordering::Relaxed);
    let attach_id = format!("att_cli_{seq}");
    let request_id = format!("ptyreq_cli_{seq}");
    let mode = if args.ws_url.is_some() {
        ConnectMode::ManagedCloud
    } else {
        ConnectMode::DiyCloudflare
    };

    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut stream_reader = BufReader::new(read_half);

    let rw_mode = if args.read_only {
        PtyAttachMode::ReadOnly
    } else {
        PtyAttachMode::ReadWrite
    };
    send_pty_frame_ndjson(
        &mut write_half,
        mode,
        PtyAttachFrameV2::Open {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: attach_id.clone(),
            request_id,
            device_id: args.device_id.clone(),
            terminal_id: args.target.clone(),
            rw_mode,
            cols: args
                .cols
                .unwrap_or(initial_cols)
                .clamp(1, PTY_MAX_RESIZE_DIM),
            rows: args
                .rows
                .unwrap_or(initial_rows)
                .clamp(1, PTY_MAX_RESIZE_DIM),
            output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            caller_principal: format!("local_uid:{}", unsafe { libc::geteuid() }),
        },
    )
    .await?;

    let mut opened = false;
    let mut stdin_eof = false;
    let mut output_consumed: u64 = 0;
    let mut input_window = CreditWindow::new(PTY_INPUT_WINDOW_BYTES, PTY_INPUT_MAX_FRAME_BYTES)
        .map_err(|e| e.to_string())?;
    let mut in_buf = vec![0u8; PTY_INPUT_MAX_FRAME_BYTES];

    loop {
        let can_read_input =
            opened && !stdin_eof && !args.read_only && input_window.available_bytes() > 0;
        let max_in_chunk = (input_window.available_bytes() as usize).min(PTY_INPUT_MAX_FRAME_BYTES);

        tokio::select! {
            () = async {
                match quit_notify.as_ref() {
                    Some(n) => n.notified().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let _ = send_pty_frame_ndjson(
                    &mut write_half,
                    mode,
                    PtyAttachFrameV2::Detach {
                        protocol_version: PROTOCOL_VERSION_V2,
                        attach_id: attach_id.clone(),
                    },
                )
                .await;
                return Ok(());
            }
            line_res = read_ndjson_line(&mut stream_reader) => {
                let Some(raw_line) = line_res? else {
                    return Err("daemon closed attach stream unexpectedly".to_owned());
                };
                let trimmed = raw_line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let frame = decode_frame(trimmed, mode).map_err(|e| e.to_string())?;
                match frame {
                    ControlFrameV2::ApprovalHoldV2(hold) => {
                        eprintln!(
                            "[mmmux] waiting for Tier-3 approval {} ({}s)",
                            hold.approval_id, hold.expires_in_sec
                        );
                    }
                    ControlFrameV2::PtyAttachV2(pty) if pty.attach_id() == attach_id => {
                        match pty {
                            PtyAttachFrameV2::Opened { input_window_bytes, .. } => {
                                opened = true;
                                input_window = CreditWindow::new(
                                    input_window_bytes.clamp(1, PTY_INPUT_WINDOW_BYTES),
                                    PTY_INPUT_MAX_FRAME_BYTES,
                                )
                                .map_err(|e| e.to_string())?;
                            }
                            PtyAttachFrameV2::Data {
                                direction: PtyStreamDirection::Output,
                                offset,
                                ..
                            } => {
                                if offset != output_consumed {
                                    return Err(format!(
                                        "pty output offset mismatch: expected {output_consumed}, got {offset}"
                                    ));
                                }
                                let bytes = pty.decode_data_bytes().map_err(|e| e.to_string())?;
                                output_writer
                                    .write_all(&bytes)
                                    .await
                                    .map_err(|e| format!("stdout write failed: {e}"))?;
                                output_writer
                                    .flush()
                                    .await
                                    .map_err(|e| format!("stdout flush failed: {e}"))?;
                                output_consumed = output_consumed
                                    .checked_add(bytes.len() as u64)
                                    .ok_or_else(|| "output credit counter overflow".to_owned())?;
                                send_pty_frame_ndjson(
                                    &mut write_half,
                                    mode,
                                    PtyAttachFrameV2::Credit {
                                        protocol_version: PROTOCOL_VERSION_V2,
                                        attach_id: attach_id.clone(),
                                        direction: PtyStreamDirection::Output,
                                        consumed_bytes: output_consumed,
                                    },
                                )
                                .await?;
                            }
                            PtyAttachFrameV2::Credit {
                                direction: PtyStreamDirection::Input,
                                consumed_bytes,
                                ..
                            } => {
                                input_window
                                    .advance_credit(consumed_bytes)
                                    .map_err(|e| e.to_string())?;
                            }
                            PtyAttachFrameV2::Eof {
                                direction: PtyStreamDirection::Output,
                                ..
                            } => {
                                return Ok(());
                            }
                            PtyAttachFrameV2::Closed { code, reason, .. } => {
                                if code == "detached" || code == "terminal_eof" {
                                    return Ok(());
                                }
                                return Err(format!("pty attach closed ({code}): {reason}"));
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            read_res = input_reader.read(&mut in_buf[..max_in_chunk]), if can_read_input => {
                let n = read_res.map_err(|e| format!("stdin read failed: {e}"))?;
                if n == 0 {
                    stdin_eof = true;
                    send_pty_frame_ndjson(
                        &mut write_half,
                        mode,
                        PtyAttachFrameV2::Eof {
                            protocol_version: PROTOCOL_VERSION_V2,
                            attach_id: attach_id.clone(),
                            direction: PtyStreamDirection::Input,
                        },
                    )
                    .await?;
                    continue;
                }
                let slice = &in_buf[..n];
                if let Some(esc_pos) = slice.iter().position(|&b| b == crate::raw_tty::DETACH_KEY) {
                    if esc_pos > 0 {
                        let offset = input_window.sent_bytes();
                        input_window
                            .record_send(offset, esc_pos)
                            .map_err(|e| e.to_string())?;
                        send_pty_frame_ndjson(
                            &mut write_half,
                            mode,
                            PtyAttachFrameV2::Data {
                                protocol_version: PROTOCOL_VERSION_V2,
                                attach_id: attach_id.clone(),
                                direction: PtyStreamDirection::Input,
                                offset,
                                data_b64: STANDARD.encode(&slice[..esc_pos]),
                            },
                        )
                        .await?;
                    }
                    send_pty_frame_ndjson(
                        &mut write_half,
                        mode,
                        PtyAttachFrameV2::Detach {
                            protocol_version: PROTOCOL_VERSION_V2,
                            attach_id: attach_id.clone(),
                        },
                    )
                    .await?;
                    let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
                    while let Ok(Ok(Some(raw_line))) =
                        tokio::time::timeout_at(drain_deadline, read_ndjson_line(&mut stream_reader)).await
                    {
                        let trimmed = raw_line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { .. })) =
                            decode_frame(trimmed, mode)
                        {
                            break;
                        }
                    }
                    return Ok(());
                }
                let offset = input_window.sent_bytes();
                input_window
                    .record_send(offset, slice.len())
                    .map_err(|e| e.to_string())?;
                send_pty_frame_ndjson(
                    &mut write_half,
                    mode,
                    PtyAttachFrameV2::Data {
                        protocol_version: PROTOCOL_VERSION_V2,
                        attach_id: attach_id.clone(),
                        direction: PtyStreamDirection::Input,
                        offset,
                        data_b64: STANDARD.encode(slice),
                    },
                )
                .await?;
            }
            Some((cols, rows)) = async {
                match resize_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            }, if opened && !args.read_only => {
                send_pty_frame_ndjson(
                    &mut write_half,
                    mode,
                    PtyAttachFrameV2::Resize {
                        protocol_version: PROTOCOL_VERSION_V2,
                        attach_id: attach_id.clone(),
                        cols: cols.clamp(1, PTY_MAX_RESIZE_DIM),
                        rows: rows.clamp(1, PTY_MAX_RESIZE_DIM),
                    },
                )
                .await?;
            }
        }
    }
}

#[cfg(unix)]
fn query_tty_size(fd: std::os::fd::RawFd) -> (u16, u16) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0
    {
        (ws.ws_col, ws.ws_row)
    } else {
        (80, 24)
    }
}

/// Run `mm attach` against `mmmuxd.sock` with RAII TTY raw mode and `SIGWINCH` forwarding.
#[cfg(unix)]
pub async fn run_v2_attach_command(args: AttachCliArgs) -> Result<(), String> {
    if let Some(ref ws_url) = args.ws_url {
        validate_managed_cloud_ws_url(ws_url)?;
        return Err(
            "direct CLI attach over --ws-url requires mmmuxd relay session; omit --ws-url to attach via mmmuxd.sock"
                .to_owned(),
        );
    }
    if !args.device_id.is_empty() && args.device_id != "local" {
        let mut status_client = IpcClient::connect_unix(&args.socket).await.map_err(|e| {
            format!(
                "remote attach target '--device {}' requires running mmmuxd: {e}",
                args.device_id
            )
        })?;
        let status = status_client
            .daemon_status()
            .await
            .map_err(|e| format!("daemon.status failed ({}): {}", e.code, e.message))?;
        let local_id = status
            .get("device_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !local_id.is_empty() && local_id != args.device_id {
            return Err(format!(
                "remote attach to device '{}' is not connected on local mmmuxd (local device is '{}')",
                args.device_id, local_id
            ));
        }
    }
    let stream = tokio::net::UnixStream::connect(&args.socket)
        .await
        .map_err(|e| format!("connect {}: {e}", args.socket.display()))?;
    let (init_cols, init_rows) = query_tty_size(libc::STDIN_FILENO);
    let mut raw_guard = crate::raw_tty::RawTtyGuard::enter(libc::STDIN_FILENO)?;

    let (resize_tx, resize_rx) = mpsc::channel::<(u16, u16)>(16);
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut winch) = signal(SignalKind::window_change()) {
            while winch.recv().await.is_some() {
                let (c, r) = query_tty_size(libc::STDIN_FILENO);
                if resize_tx.send((c, r)).await.is_err() {
                    break;
                }
            }
        }
    });

    let rt_handle = tokio::runtime::Handle::current();
    let quit_notify = Arc::new(tokio::sync::Notify::new());
    let quit_notify_in = Arc::clone(&quit_notify);
    let (mut stdin_tx, stdin_rx) = tokio::io::duplex(8192);
    let rt_in = rt_handle.clone();
    std::thread::spawn(move || {
        use std::io::Read as _;
        use tokio::io::AsyncWriteExt as _;
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Some(esc_pos) = buf[..n]
                .iter()
                .position(|&b| b == crate::raw_tty::DETACH_KEY)
            {
                if esc_pos > 0 {
                    let _ = rt_in.block_on(stdin_tx.write_all(&buf[..esc_pos]));
                }
                quit_notify_in.notify_one();
                break;
            }
            if rt_in.block_on(stdin_tx.write_all(&buf[..n])).is_err() {
                break;
            }
        }
    });

    let (stdout_tx, mut stdout_rx) = tokio::io::duplex(8192);
    let rt_out = rt_handle;
    let stdout_pump = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        use tokio::io::AsyncReadExt as _;
        let mut stdout = std::io::stdout();
        let mut buf = [0u8; 8192];
        while let Ok(n) = rt_out.block_on(stdout_rx.read(&mut buf)) {
            if n == 0 {
                break;
            }
            if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
                break;
            }
        }
    });

    let res = run_v2_attach_over_stream_with_quit(
        stream,
        stdin_rx,
        stdout_tx,
        &args,
        init_cols,
        init_rows,
        Some(resize_rx),
        Some(quit_notify),
    )
    .await;
    if let Some(ref mut g) = raw_guard
        && let Err(e) = g.restore_with_result()
    {
        eprintln!("mmmux attach: failed to restore terminal mode: {e}");
    }
    let _ = stdout_pump.await;
    res
}

#[cfg(not(unix))]
pub async fn run_v2_attach_command(_args: AttachCliArgs) -> Result<(), String> {
    Err("mm attach is only supported on Unix targets".to_owned())
}

#[cfg(not(unix))]
pub async fn execute_public_v2_cli_command(_cmd: PublicV2Command) -> Result<String, String> {
    Err("mm IPC commands over Unix domain socket are only supported on Unix targets".to_owned())
}

/// Async top-level `PublicV2Command` dispatcher used by `main.rs` inside the
/// active Tokio runtime, wiring `mmmuxd serve` and `mm attach` to real handlers.
pub async fn run_public_v2_command(cmd: PublicV2Command) -> Result<String, String> {
    match cmd {
        PublicV2Command::Serve(serve_args) => {
            let (stop_tx, stop_rx) = watch::channel(false);
            tokio::spawn(async move {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{SignalKind, signal};
                    if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => {}
                            _ = sigterm.recv() => {}
                        }
                    } else {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                }
                let _ = stop_tx.send(true);
            });
            run_serve_command(serve_args, stop_rx).await?;
            Ok(String::new())
        }
        PublicV2Command::Attach(attach_args) => {
            run_v2_attach_command(attach_args).await?;
            Ok(String::new())
        }
        other => execute_public_v2_cli_command(other).await,
    }
}

/// Top-level `BinaryDispatch::Public` hook for `v2` `mm` / `mmmux` / `mmmuxd` commands.
pub fn try_run_public_v2_cli(
    argv0: Option<&OsStr>,
    args: &[String],
) -> Result<Option<std::process::ExitCode>, String> {
    let Some(cmd) = parse_public_v2_cli(argv0, args)? else {
        return Ok(None);
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start tokio runtime: {e}"))?;

    match cmd {
        PublicV2Command::Serve(serve_args) => {
            rt.block_on(async move {
                let (stop_tx, stop_rx) = watch::channel(false);
                tokio::spawn(async move {
                    #[cfg(unix)]
                    {
                        use tokio::signal::unix::{SignalKind, signal};
                        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
                            tokio::select! {
                                _ = tokio::signal::ctrl_c() => {}
                                _ = sigterm.recv() => {}
                            }
                        } else {
                            let _ = tokio::signal::ctrl_c().await;
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                    let _ = stop_tx.send(true);
                });
                run_serve_command(serve_args, stop_rx).await
            })?;
            Ok(Some(std::process::ExitCode::SUCCESS))
        }
        PublicV2Command::Attach(attach_args) => {
            rt.block_on(run_v2_attach_command(attach_args))?;
            Ok(Some(std::process::ExitCode::SUCCESS))
        }
        other => {
            let output = rt.block_on(execute_public_v2_cli_command(other))?;
            println!("{output}");
            Ok(Some(std::process::ExitCode::SUCCESS))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use mmmux_core::ipc::IpcClient;
    use mmmux_proto::authz::UpgradeRequiredPayload;

    #[test]
    fn argv0_dispatch_routes_mm_mmmux_mmmuxd() {
        let daemon_bare = resolve_binary_dispatch(Some(OsStr::new("/usr/local/bin/mmmuxd")), &[]);
        assert_eq!(
            daemon_bare.dispatch,
            BinaryDispatch::Public(vec!["host".to_owned(), "run".to_owned()])
        );

        let mm_doctor = resolve_binary_dispatch(Some(OsStr::new("mm")), &["doctor".to_owned()]);
        assert_eq!(
            mm_doctor.dispatch,
            BinaryDispatch::Public(vec!["doctor".to_owned()])
        );

        let mm_on = resolve_binary_dispatch(
            Some(OsStr::new("mmmux")),
            &["--on".to_owned(), "studio".to_owned(), "ls".to_owned()],
        );
        assert_eq!(
            mm_on.dispatch,
            BinaryDispatch::Public(vec![
                "--on".to_owned(),
                "studio".to_owned(),
                "ls".to_owned()
            ])
        );
    }

    #[tokio::test]
    async fn host_v2_runtime_enforces_free_readonly_kill_switch_and_pool_adapter() {
        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = HostV2Runtime::new(Arc::clone(&slot), Some("dev_test".to_owned()));

        // Empty slot yields no routes and NotDelivered without panicking.
        assert!(runtime.pool_adapter.candidate_routes("mac-2").is_empty());
        let outcome = runtime.pool_adapter.dispatch_on_route(
            DirectRoute::TailnetDirect,
            &CrossDeviceDispatchRequest {
                target_device_or_alias: "mac-2".to_owned(),
                client_request_id: "req_1".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({}),
            },
        );
        assert!(matches!(outcome, CrossDeviceOutcome::NotDelivered { .. }));

        // Consumer6 catalog contains 6 tools with inputSchema & readOnlyHint.
        let catalog = runtime.consumer_tool_catalog();
        assert_eq!(catalog.len(), 6);

        // FreeStarter blocks write_file with UpgradeRequiredPayload.
        let blocked = runtime
            .guard_mcp_tool_call(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "tools/call",
                    "params": { "name": "write_file", "arguments": { "path": "/tmp/a.txt", "mode": "overwrite", "content": "x" } }
                }),
                Some(ToolProfile::Consumer6),
                "claude-web",
                "dev_test",
            )
            .await
            .expect("free write must be blocked");
        let parsed_payload: UpgradeRequiredPayload =
            serde_json::from_value(blocked["result"]["structuredContent"].clone()).unwrap();
        assert_eq!(
            parsed_payload.error_code,
            "upgrade_required_for_write_and_exec"
        );

        // Kill switch blocks even read_files.
        runtime.guard.kill_switch.engage();
        let killed = runtime
            .guard_mcp_tool_call(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 8,
                    "method": "tools/call",
                    "params": { "name": "read_files", "arguments": { "paths": ["/tmp/a.txt"] } }
                }),
                Some(ToolProfile::Consumer6),
                "claude-web",
                "dev_test",
            )
            .await
            .expect("kill switch must block");
        assert_eq!(
            killed["result"]["structuredContent"]["code"],
            "kill_switch_engaged"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_v2_runtime_serves_mmmuxd_sock_ipc() {
        let dir = PathBuf::from(format!("/tmp/mmx_ipc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = HostV2Runtime::new(slot, Some("dev_ipc".to_owned()));
        let handle = runtime
            .spawn_ipc_server(&dir)
            .await
            .expect("bind ok")
            .expect("socket spawned");

        let mut client = IpcClient::connect_unix(dir.join(BRAND_IPC_SOCKET_NAME))
            .await
            .expect("connect ok");
        let status = client.daemon_status().await.expect("status ok");
        assert_eq!(status["daemon_name"], BRAND_DAEMON);

        handle.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn consumer_six_tools_compile_deterministically_onto_real_mcp_primitives() {
        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = HostV2Runtime::new(slot, Some("dev_comp".to_owned()));

        // 1. list_computers -> DirectResponse
        let list_res = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "list_computers", "arguments": {} } }),
            &runtime,
        )
        .unwrap();
        assert!(matches!(
            list_res,
            ConsumerCompiledAction::DirectResponse(_)
        ));

        // 2. browse_files -> mmmux_fs_list / mmmux_fs_grep
        let browse = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "browse_files", "arguments": { "folder_or_path": "/tmp/ws" } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(browse_rpc) = browse else {
            panic!()
        };
        assert_eq!(browse_rpc["params"]["name"], "mmmux_fs_list");

        // 3. read_files -> mmmux_fs_read.reads[]
        let reads = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "read_files", "arguments": { "paths": ["/tmp/a.rs"], "line_range": [1, 20] } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(reads_rpc) = reads else {
            panic!()
        };
        assert_eq!(reads_rpc["params"]["name"], "mmmux_fs_read");
        assert_eq!(
            reads_rpc["params"]["arguments"]["reads"][0]["start_line"],
            1
        );

        // 4. write_file -> mmmux_fs_write / mmmux_fs_edit
        let edit = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "write_file", "arguments": { "path": "/tmp/a.rs", "mode": "replace_text", "old_text": "a", "new_text": "b" } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(edit_rpc) = edit else {
            panic!()
        };
        assert_eq!(edit_rpc["params"]["name"], "mmmux_fs_edit");

        // 5. run_command -> mmmux_exec_start / mmmux_exec_read / mmmux_exec_kill
        let run_cmd = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "run_command", "arguments": { "cwd": "/tmp", "command": "cargo test" } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(run_rpc) = run_cmd else {
            panic!()
        };
        assert_eq!(run_rpc["params"]["name"], "mmmux_exec_start");

        // 6. dispatch_agent -> mmmux_call or unsupported_action for reply/stop
        let start_agent = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "dispatch_agent", "arguments": { "action": "start", "instruction": "hi" } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(agent_rpc) = start_agent else {
            panic!()
        };
        assert_eq!(agent_rpc["params"]["name"], "mmmux_call");
        assert_eq!(
            agent_rpc["params"]["arguments"]["method"],
            "mmmux.agent.task.dispatch"
        );

        let stop_compiled = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "dispatch_agent", "arguments": { "action": "stop", "target": "t1" } } }),
            &runtime,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(stop_rpc) = stop_compiled else {
            panic!("expected DispatchMcp for dispatch_agent stop");
        };
        assert_eq!(
            stop_rpc["params"]["arguments"]["method"],
            "mmmux.agent.task.stop"
        );

        let unsupported = compile_consumer_tool_request(
            &json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "dispatch_agent", "arguments": { "action": "invalid_action" } } }),
            &runtime,
        );
        assert!(unsupported.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn paired_daemon_handles_tools_and_heartbeats_after_reconnecting() {
        use ed25519_dalek::Signature;
        use mmmux_proto::entitlement::sign_ticket;

        let hub_key = SigningKey::from_bytes(&[91; 32]);
        let device_key = SigningKey::from_bytes(&[92; 32]);
        let device_public_key = device_key.verifying_key();
        let mut keyring = EntitlementKeyring::default();
        keyring.insert("test-hub", hub_key.verifying_key()).unwrap();
        let ticket = sign_ticket(
            &EntitlementTicket {
                v: 1,
                kid: "test-hub".into(),
                jti: "test-paired-ticket".into(),
                iss: mmmux_core::brand::BRAND_CONSOLE_ORIGIN.into(),
                tenant_id: "ten_pair".into(),
                tier: PlanTier::Pro,
                max_devices: 1,
                device_rank: 1,
                capabilities: EntitlementTicket::pro_capabilities(),
                iat: unix_now(),
                exp: unix_now() + 3600,
                offline_grace_until: unix_now() + 86400,
            },
            &hub_key,
        )
        .unwrap();

        let root = std::env::temp_dir().join(format!("mm_pair_{}", std::process::id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = std::fs::canonicalize(workspace).unwrap();
        let file = workspace.join("test.txt");
        std::fs::write(&file, "paired relay fixture\n").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = parse_public_v2_cli(
            None,
            &[
                "serve".into(),
                "--cloud".into(),
                "--allow-exec".into(),
                "--socket-dir".into(),
                root.display().to_string(),
                "--workspace".into(),
                workspace.display().to_string(),
            ],
        )
        .unwrap()
        .unwrap();
        let PublicV2Command::Serve(args) = serve else {
            panic!("expected serve")
        };
        assert_eq!(args.cloud, CloudMode::Required);
        assert!(args.allow_exec);
        let mut cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{addr}/v2/ws"),
            "dev_pair".into(),
            "ten_pair".into(),
            device_key,
            keyring,
            args.os_arch.clone(),
        );
        cfg.paired = true;
        cfg.approval_hold_timeout = Duration::from_millis(50);
        let (stop, stop_rx) = watch::channel(false);
        let daemon = tokio::spawn(run_prepared_serve(args, Some(cfg), stop_rx));
        tokio::time::timeout(Duration::from_secs(35), async {
            let text = |frame: Value| Message::Text(frame.to_string().into());
            for epoch in [17u64, 18] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let nonce = [epoch as u8; 32];
                ws.send(text(json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode(nonce)}))).await.unwrap();
                let hello: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                let identity: HelloV2 = serde_json::from_value(hello["hello"].clone()).unwrap();
                assert_eq!(identity.device_id, "dev_pair");
                assert_eq!(identity.pubkey_ed25519, URL_SAFE_NO_PAD.encode(device_public_key.to_bytes()));
                assert_eq!(identity.connect_mode, ConnectMode::ManagedCloud);
                assert_eq!(identity.protocol_version, PROTOCOL_VERSION_V2);
                let signature = URL_SAFE_NO_PAD.decode(hello["signature_b64"].as_str().unwrap()).unwrap();
                let mut message = nonce.to_vec();
                message.extend_from_slice(identity.device_id.as_bytes());
                device_public_key.verify_strict(&message, &Signature::from_slice(&signature).unwrap()).unwrap();
                ws.send(text(json!({"kind": "hello_ack_v2", "device_id": "dev_pair", "conn_epoch": epoch, "entitlement_envelope": ticket}))).await.unwrap();

                ws.send(text(json!({
                    "kind": "tool_call_v2", "request_id": "read", "caller_principal": "user_test",
                    "tool_name": "mmmux_fs_read", "arguments": { "path": file, "start_line": 1 },
                }))).await.unwrap();
                let read: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                assert_eq!(read["kind"], "tool_result_v2");
                assert_eq!(read["conn_epoch"], epoch);
                assert_eq!(read["request_id"], "read");
                assert!(read["result"].to_string().contains("paired relay fixture"), "{read}");
                assert!(read.get("error").is_none());

                if epoch == 17 {
                    let output = workspace.join("approval.txt");
                    let mut write = json!({
                        "kind": "tool_call_v2", "request_id": "write", "caller_principal": "user_test",
                        "tool_name": "mmmux_fs_write", "arguments": { "path": output, "content": "approved" },
                    });
                    ws.send(text(write.clone())).await.unwrap();
                    let hold: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(hold["kind"], "approval_hold_v2");
                    let pending: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(pending["conn_epoch"], epoch);
                    let details = &pending["result"]["structuredContent"];
                    assert_eq!(details["code"], "approval_pending", "{pending}");
                    assert_eq!(details["approval_id"], hold["approval_id"]);
                    assert_eq!(details["operation_summary"], "Modify files");
                    assert!(details["expires_in_seconds"].as_u64().unwrap() > 0);
                    assert!(!output.exists());
                    let mut ipc = IpcClient::connect_unix(&root.join(BRAND_IPC_SOCKET_NAME)).await.unwrap();
                    ipc.guard_submit_decision(details["approval_id"].as_str().unwrap(), ApprovalDecision::AllowOnce, None, None).await.unwrap();
                    write["arguments"]["approval_id"] = details["approval_id"].clone();
                    ws.send(text(write)).await.unwrap();
                    let written: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(written["result"]["structuredContent"]["ok"], true, "{written}");
                    assert_eq!(std::fs::read_to_string(output).unwrap(), "approved");

                    #[cfg(target_os = "macos")]
                    {
                        ws.send(text(json!({
                            "kind": "tool_call_v2", "request_id": "exec", "caller_principal": "user_test",
                            "tool_name": "mmmux_exec", "arguments": { "command": "printf paired" },
                        }))).await.unwrap();
                        let exec: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                        assert_eq!(exec["conn_epoch"], epoch);
                        assert_eq!(exec["result"]["structuredContent"]["exit_code"], 0, "{exec}");
                        assert_eq!(exec["result"]["structuredContent"]["stdout"], "paired", "{exec}");
                    }
                    ws.send(text(json!({"kind": "tool_call_v2", "request_id": "denied", "tool_name": "list_computers", "arguments": {}}))).await.unwrap();
                    let denied: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(denied, json!({
                        "kind": "tool_result_v2", "conn_epoch": epoch, "request_id": "denied",
                        "error": "authenticated caller_principal is required on tool_call_v2",
                    }));
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(20)).await;
                    tokio::time::resume();
                    let heartbeat: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
                    assert_eq!(heartbeat, json!({"kind": "heartbeat_v2"}));
                    ws.send(text(json!({"kind": "heartbeat_ack_v2", "conn_epoch": epoch}))).await.unwrap();
                    ws.close(None).await.unwrap();
                }
            }
        }).await.expect("paired relay should complete both sessions");
        stop.send(true).unwrap();
        daemon.await.unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn managed_cloud_v2_ws_handshake_free_readonly_and_live_entitlement_hot_unlock() {
        use mmmux_proto::entitlement::sign_ticket;
        use mmmux_proto::frames::EntitlementPushV2;
        use tokio_tungstenite::accept_async;

        let hub_sk = SigningKey::from_bytes(&[91u8; 32]);
        let dev_sk = SigningKey::from_bytes(&[92u8; 32]);
        let mut keyring = EntitlementKeyring::default();
        keyring
            .insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let ws_root = std::env::temp_dir().join(format!("mmx_ws_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws_root);
        std::fs::create_dir_all(&ws_root).unwrap();
        let ws_canon = std::fs::canonicalize(&ws_root).unwrap();

        let free_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_free_1".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_ws".to_owned(),
            tier: PlanTier::FreeStarter,
            max_devices: 1,
            device_rank: 1,
            capabilities: EntitlementTicket::free_starter_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let free_env = sign_ticket(&free_ticket, &hub_sk).unwrap();
        let personal_ticket = EntitlementTicket {
            tier: PlanTier::Personal,
            jti: "ent_paid_2".to_owned(),
            max_devices: 2,
            capabilities: EntitlementTicket::personal_capabilities(),
            ..free_ticket.clone()
        };
        let personal_env = sign_ticket(&personal_ticket, &hub_sk).unwrap();

        let target_file = ws_canon.join("demo.txt");
        let target_file_srv = target_file.to_string_lossy().into_owned();
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            tx.send(Message::Text(json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([7u8; 32])}).to_string().into())).await.unwrap();
            let hello_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let hello_v: Value = serde_json::from_str(&hello_raw).unwrap();
            assert_eq!(hello_v["hello"]["device_id"], "dev_ws");

            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": free_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            // 1. Free write_file must be blocked at Point-B
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "r1",
                    "caller_principal": "user_ws",
                    "tool_name": "write_file",
                    "arguments": { "path": target_file_srv, "mode": "overwrite", "content": "ok" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let r1_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let r1: Value = serde_json::from_str(&r1_raw).unwrap();
            assert_eq!(
                r1["result"]["structuredContent"]["error_code"],
                "upgrade_required_for_write_and_exec"
            );

            // 2. Push EntitlementPushV2 hot-unlock
            let push = ControlFrameV2::EntitlementPushV2(EntitlementPushV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                tenant_id: "ten_ws".to_owned(),
                entitlement_envelope: personal_env,
                issued_at_unix: unix_now(),
            });
            tx.send(Message::Text(
                encode_frame(&push, ConnectMode::ManagedCloud)
                    .unwrap()
                    .into(),
            ))
            .await
            .unwrap();

            // 3. Retry write_file on same socket using relayd's canonical `"args"` field!
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "r2",
                    "caller_principal": "user_ws",
                    "tool_name": "write_file",
                    "args": { "path": target_file_srv, "mode": "overwrite", "content": "ok" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let r2_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let r2: Value = serde_json::from_str(&r2_raw).unwrap();
            assert_eq!(r2["result"]["compiled_tool"], "mmmux_fs_write");

            // 4. Pro18 native tool (`mmmux_fs_read`) over `/v2/ws` with `"args"` also succeeds
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "r3",
                    "caller_principal": "user_ws",
                    "tool_name": "mmmux_fs_read",
                    "args": { "reads": [{ "path": target_file_srv }] }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let r3_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let r3: Value = serde_json::from_str(&r3_raw).unwrap();
            assert_eq!(r3["result"]["compiled_tool"], "mmmux_fs_read");
            let _ = tx.send(Message::Close(None)).await;
        });

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = Arc::new(HostV2Runtime::new(slot, Some("dev_ws".to_owned())));
        runtime.guard.authorize_workspace(&ws_canon).unwrap();
        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{addr}/v2/ws"),
            "dev_ws".to_owned(),
            "ten_ws".to_owned(),
            dev_sk,
            keyring,
            "macos-aarch64".to_owned(),
        );

        let client_fut = run_managed_cloud_v2_session(
            &cfg,
            Arc::clone(&runtime),
            stop_rx,
            |compiled| async move { json!({ "compiled_tool": compiled["params"]["name"], "ok": true }) },
        );

        tokio::select! {
            res = client_fut => res.unwrap(),
            _ = srv => { let _ = stop_tx.send(true); }
        }
        let _ = std::fs::remove_dir_all(&ws_root);
    }

    #[tokio::test]
    async fn multi_path_read_files_and_steps_exec_cannot_bypass_sensitive_or_privileged_gates() {
        let ws_root = std::env::temp_dir().join(format!("mmmux_mp_{}", unix_now()));
        std::fs::create_dir_all(&ws_root).unwrap();
        let ws_canon = std::fs::canonicalize(&ws_root).unwrap();
        let ok_file = ws_canon.join("ok.txt").display().to_string();
        let env_secret = ws_canon.join(".env.production").display().to_string();

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = HostV2Runtime::new(slot, Some("dev_mp".to_owned()));
        runtime.guard.authorize_workspace(&ws_canon).unwrap();
        let now = unix_now();
        runtime.update_ticket(EntitlementTicket {
            v: 1,
            kid: "ed25519:test".to_owned(),
            jti: "ent_mp".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_mp".to_owned(),
            tier: PlanTier::Personal,
            max_devices: 2,
            device_rank: 1,
            capabilities: EntitlementTicket::personal_capabilities(),
            iat: now,
            exp: now + 3600,
            offline_grace_until: now + 7200,
        });

        // Smuggling `.env.production` in `paths[1]` behind a safe `paths[0]` MUST be blocked by Gate 2!
        let smuggled_read = json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "read_files",
                "arguments": {
                    "paths": [ok_file, env_secret]
                }
            }
        });
        let blocked = runtime
            .guard_mcp_tool_call(
                &smuggled_read,
                Some(ToolProfile::Consumer6),
                "test",
                "dev_mp",
            )
            .await
            .expect("must block smuggled sensitive path in paths[1]");
        assert_eq!(
            blocked["result"]["structuredContent"]["code"],
            "sensitive_path_blocked"
        );

        // Smuggling `~/.ssh/id_ed25519` inside `mmmux_fs_read` `reads[]` without top-level `path` MUST be blocked!
        let smuggled_pro_read = json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": {
                "name": "mmmux_fs_read",
                "arguments": {
                    "reads": [
                        { "path": ok_file },
                        { "path": "/Users/nobody/.ssh/id_ed25519" }
                    ]
                }
            }
        });
        let blocked_pro = runtime
            .guard_mcp_tool_call(
                &smuggled_pro_read,
                Some(ToolProfile::Pro18),
                "test",
                "dev_mp",
            )
            .await
            .expect("must block smuggled .ssh path in reads[1]");
        assert_eq!(
            blocked_pro["result"]["structuredContent"]["code"],
            "sensitive_path_blocked"
        );

        let _ = std::fs::remove_dir_all(&ws_root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn p2p_signal_v2_promotes_real_udp_p2p_and_1500ms_failover_preserves_fail_closed() {
        use mmmux_core::ipc::IpcClient;
        use mmmux_core::p2p_mesh::InFlightDeliveryPhase;
        use mmmux_proto::entitlement::sign_ticket;
        use tokio_tungstenite::accept_async;

        let hub_sk = SigningKey::from_bytes(&[71u8; 32]);
        let dev_a_sk = SigningKey::from_bytes(&[72u8; 32]);
        let dev_b_sk = SigningKey::from_bytes(&[73u8; 32]);

        let mut keyring = EntitlementKeyring::default();
        keyring
            .insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();

        let mut peers_a = PeerKeyring::default();
        peers_a
            .pin_peer("dev_peer_b", dev_b_sk.verifying_key())
            .unwrap();
        let mut peers_b = PeerKeyring::default();
        peers_b
            .pin_peer("dev_local_a", dev_a_sk.verifying_key())
            .unwrap();

        // Bind unprivileged peer B UDP responder
        let peer_b_node = Arc::new(
            UserSpaceUdpMeshNode::bind_unprivileged(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                p2p_session_id("ten_p2p", "dev_local_a", "dev_peer_b"),
                PairEd25519Identity::new("dev_peer_b", dev_b_sk.clone()),
                peers_b,
            )
            .await
            .unwrap(),
        );
        let peer_b_addr = peer_b_node.local_addr().unwrap();
        let (b_stop_tx, b_stop_rx) = watch::channel(false);
        let b_loop = Arc::clone(&peer_b_node).serve_until_shutdown(b_stop_rx);

        let pro_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p2p_pro".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_p2p".to_owned(),
            tier: PlanTier::Pro,
            max_devices: 10,
            device_rank: 1,
            capabilities: EntitlementTicket::pro_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let pro_env = sign_ticket(&pro_ticket, &hub_sk).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = listener.local_addr().unwrap();
        let peer_b_endpoint = peer_b_addr.to_string();

        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([9u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let hello_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let hello_v: Value = serde_json::from_str(&hello_raw).unwrap();
            assert_eq!(hello_v["hello"]["p2p_capabilities"][0], "udp_ed25519_v1");

            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": pro_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            let sig_frame = ControlFrameV2::P2pSignalV2(P2pSignalV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                tenant_id: "ten_p2p".to_owned(),
                from_device_id: "dev_peer_b".to_owned(),
                to_device_id: "dev_local_a".to_owned(),
                candidate_endpoints: vec![peer_b_endpoint],
                noise_pubkey: URL_SAFE_NO_PAD.encode(dev_b_sk.verifying_key().to_bytes()),
                derp_region: Some("ap-1".to_owned()),
            });
            tx.send(Message::Text(
                encode_frame(&sig_frame, ConnectMode::ManagedCloud)
                    .unwrap()
                    .into(),
            ))
            .await
            .unwrap();
            while let Some(Ok(_)) = rx.next().await {}
        });

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = Arc::new(HostV2Runtime::new(slot, Some("dev_local_a".to_owned())));
        let sock_dir = PathBuf::from(format!("/tmp/mmx_p2p_ipc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sock_dir);
        std::fs::create_dir_all(&sock_dir).unwrap();
        let ipc_handle = runtime
            .spawn_ipc_server(&sock_dir)
            .await
            .unwrap()
            .expect("ipc spawned");

        let (stop_tx, stop_rx) = watch::channel(false);
        let mut cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{ws_addr}/v2/ws"),
            "dev_local_a".to_owned(),
            "ten_p2p".to_owned(),
            dev_a_sk,
            keyring,
            "macos-aarch64".to_owned(),
        );
        cfg.p2p_peers = peers_a;
        cfg.p2p_bind_addr = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
        cfg.p2p_heartbeat_interval = None;

        let rt_for_session = Arc::clone(&runtime);
        let client_task = tokio::spawn(async move {
            run_managed_cloud_v2_session(&cfg, rt_for_session, stop_rx, |c| async move { c }).await
        });

        // Wait briefly for P2pSignalV2 UDP probe promotion
        for _ in 0..30 {
            if runtime.p2p.promoted_route_for("dev_peer_b").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            runtime.p2p.promoted_route_for("dev_peer_b"),
            Some(DirectRoute::UserSpaceEasyTier)
        );
        assert_eq!(
            runtime.pool_adapter.candidate_routes("dev_peer_b"),
            vec![DirectRoute::UserSpaceEasyTier]
        );

        let mut ipc_client = IpcClient::connect_unix(sock_dir.join(BRAND_IPC_SOCKET_NAME))
            .await
            .unwrap();
        let status = ipc_client.daemon_status().await.unwrap();
        assert_eq!(
            status["active_p2p_state"],
            serde_json::to_value(P2pMeshState::DirectP2PPromoted).unwrap()
        );
        assert_eq!(status["active_region"], "ap-1");

        // Now kill peer B responder, track a SentAwaitingAck mutating frame + NotDelivered read,
        // and drive 3 missed 500ms heartbeats (1.5s failover) -> PostSendUnknownFailClosed + WSS retry!
        let _ = b_stop_tx.send(true);
        let _ = b_loop.await;

        runtime.p2p.track_inflight(
            "dev_peer_b",
            TrackedInFlightFrame {
                request: CrossDeviceDispatchRequest {
                    target_device_or_alias: "dev_peer_b".to_owned(),
                    client_request_id: "req_mut_sent".to_owned(),
                    is_mutating: true,
                    required_dedupe_kind: "client_request_id".to_owned(),
                    method: "tools/call".to_owned(),
                    payload: json!({}),
                },
                phase: InFlightDeliveryPhase::SentAwaitingAck,
            },
        );
        runtime.p2p.track_inflight(
            "dev_peer_b",
            TrackedInFlightFrame {
                request: CrossDeviceDispatchRequest {
                    target_device_or_alias: "dev_peer_b".to_owned(),
                    client_request_id: "req_read_unsent".to_owned(),
                    is_mutating: false,
                    required_dedupe_kind: "none".to_owned(),
                    method: "tools/call".to_owned(),
                    payload: json!({ "name": "read_files" }),
                },
                phase: InFlightDeliveryPhase::NotDelivered,
            },
        );

        struct MockWssFallback;
        impl ResidentDirectPoolPort for MockWssFallback {
            fn candidate_routes(&self, _t: &str) -> Vec<DirectRoute> {
                vec![DirectRoute::ManagedCloudRelay]
            }
            fn dispatch_on_route(
                &self,
                route: DirectRoute,
                req: &CrossDeviceDispatchRequest,
            ) -> CrossDeviceOutcome {
                assert_ne!(
                    req.client_request_id, "req_mut_sent",
                    "mutating sent frame must NEVER fall back to WSS"
                );
                CrossDeviceOutcome::Delivered {
                    route,
                    result: json!({ "ok": true }),
                }
            }
        }

        let mut failover_outcomes = None;
        for _ in 0..3 {
            failover_outcomes = runtime
                .p2p
                .heartbeat_peer_once("dev_peer_b", &runtime.ipc_state, &MockWssFallback)
                .await
                .unwrap();
        }
        let outcomes = failover_outcomes.expect("3 missed heartbeats trigger 1.5s failover");
        assert!(matches!(
            outcomes[0],
            CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
        ));
        assert!(matches!(
            outcomes[1],
            CrossDeviceOutcome::Delivered {
                route: DirectRoute::ManagedCloudRelay,
                ..
            }
        ));

        let status_after = ipc_client.daemon_status().await.unwrap();
        assert_eq!(status_after["active_p2p_state"], "relay_wss_active");

        let _ = stop_tx.send(true);
        let _ = srv.await;
        let _ = client_task.await;
        ipc_handle.shutdown().await;
        let _ = std::fs::remove_dir_all(&sock_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn approval_hold_v2_heartbeat_over_ws_resolved_live_via_mmmuxd_sock_and_12s_command_promotion()
     {
        use mmmux_core::guard::ApprovalDecision;
        use mmmux_core::ipc::IpcClient;
        use mmmux_proto::entitlement::sign_ticket;
        use tokio_tungstenite::accept_async;

        let hub_sk = SigningKey::from_bytes(&[81u8; 32]);
        let dev_sk = SigningKey::from_bytes(&[82u8; 32]);
        let mut keyring = EntitlementKeyring::default();
        keyring
            .insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();

        let personal_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_hold_personal".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_hold".to_owned(),
            tier: PlanTier::Personal,
            max_devices: 2,
            device_rank: 1,
            capabilities: EntitlementTicket::personal_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let personal_env = sign_ticket(&personal_ticket, &hub_sk).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = listener.local_addr().unwrap();
        let outside_dir = std::env::temp_dir().join(format!("mmx_hold_out_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside_dir);
        std::fs::create_dir_all(&outside_dir).unwrap();
        let target_path = outside_dir
            .join("outside.txt")
            .to_string_lossy()
            .into_owned();

        let sock_dir = PathBuf::from(format!("/tmp/mmx_hold_ipc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sock_dir);
        std::fs::create_dir_all(&sock_dir).unwrap();
        let sock_path = sock_dir.join(BRAND_IPC_SOCKET_NAME);

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime = Arc::new(HostV2Runtime::new(slot, Some("dev_hold".to_owned())));
        let ipc_handle = runtime
            .spawn_ipc_server(&sock_dir)
            .await
            .unwrap()
            .expect("ipc spawned");

        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([5u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _hello = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": personal_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            // Send out-of-workspace write_file -> triggers Gate 5 Tier 3 hold + ApprovalHoldV2!
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_hold_1",
                    "caller_principal": "user_hold",
                    "tool_name": "write_file",
                    "args": { "path": target_path, "mode": "overwrite", "content": "approved!" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            // Expect ApprovalHoldV2 frame first
            let hold_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let hold_frame = decode_frame(&hold_raw, ConnectMode::ManagedCloud).unwrap();
            let approval_id = match hold_frame {
                ControlFrameV2::ApprovalHoldV2(h) => {
                    assert_eq!(h.request_id, "req_hold_1");
                    h.approval_id
                }
                other => panic!("expected ApprovalHoldV2, got {other:?}"),
            };

            // Approve live via real mmmuxd.sock IPC client!
            let mut ipc = IpcClient::connect_unix(&sock_path).await.unwrap();
            let pending = ipc.guard_list_pending(None).await.unwrap();
            assert_eq!(pending["pending"][0]["approval_id"], approval_id);
            ipc.guard_submit_decision(&approval_id, ApprovalDecision::AllowOnce, None, None)
                .await
                .unwrap();

            // Held write_file wakes immediately and executes compiled mmmux_fs_write!
            let res_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let res_v: Value = serde_json::from_str(&res_raw).unwrap();
            assert_eq!(res_v["request_id"], "req_hold_1");
            assert_eq!(res_v["result"]["compiled_tool"], "mmmux_fs_write");
            let _ = tx.send(Message::Close(None)).await;
        });

        let (stop_tx, stop_rx) = watch::channel(false);
        let mut cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{ws_addr}/v2/ws"),
            "dev_hold".to_owned(),
            "ten_hold".to_owned(),
            dev_sk,
            keyring,
            "macos-aarch64".to_owned(),
        );
        cfg.approval_hold_timeout = Duration::from_secs(5);
        cfg.approval_heartbeat_interval = Duration::from_millis(200);

        let rt_for_client = Arc::clone(&runtime);
        let client_task = tokio::spawn(async move {
            let cfg = cfg;
            run_managed_cloud_v2_session(&cfg, rt_for_client, stop_rx, |compiled| async move {
                json!({ "compiled_tool": compiled["params"]["name"], "ok": true })
            })
            .await
        });

        srv.await
            .expect("server assertions must pass without panic");
        let _ = stop_tx.send(true);
        client_task.await.unwrap().unwrap();
        ipc_handle.shutdown().await;
        let _ = std::fs::remove_dir_all(&sock_dir);
        let _ = std::fs::remove_dir_all(&outside_dir);

        // Verify 12s Consumer run_command adaptive promotion helper (fast sync vs background promotion)
        let (fast_res, fast_bg) = execute_consumer_run_command_adaptive(
            "run_fast".to_owned(),
            Duration::from_millis(200),
            async { (0, "ok".to_owned()) },
            String::new(),
        )
        .await;
        assert!(fast_bg.is_none());
        assert_eq!(fast_res["structuredContent"]["status"], "completed");

        let (slow_res, slow_bg) = execute_consumer_run_command_adaptive(
            "run_slow".to_owned(),
            Duration::from_millis(15),
            async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                (0, "done".to_owned())
            },
            "compiling...".to_owned(),
        )
        .await;
        assert_eq!(
            slow_res["structuredContent"]["status"],
            "running_in_background"
        );
        assert_eq!(slow_res["structuredContent"]["continue_run_id"], "run_slow");
        if let Some(h) = slow_bg {
            let (code, _) = h.await.unwrap();
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn public_v2_cli_parser_and_legacy_v1_fallback() {
        // mmmuxd serve ...
        let serve = parse_public_v2_cli(
            Some(OsStr::new("mmmuxd")),
            &[
                "serve".to_owned(),
                "--socket-dir".to_owned(),
                "/tmp/mmx_srv".to_owned(),
                "--device-id".to_owned(),
                "dev_srv".to_owned(),
                "--tenant-id".to_owned(),
                "ten_srv".to_owned(),
                "--workspace".to_owned(),
                "/tmp/ws_srv".to_owned(),
            ],
        )
        .unwrap()
        .expect("serve parsed");
        assert!(matches!(
            serve,
            PublicV2Command::Serve(ServeCliArgs {
                ref socket_dir,
                ref device_id,
                ref tenant_id,
                ..
            }) if socket_dir == Path::new("/tmp/mmx_srv") && device_id == "dev_srv" && tenant_id == "ten_srv"
        ));

        // mm status --json --socket /tmp/a.sock
        let st = parse_public_v2_cli(
            Some(OsStr::new("mm")),
            &[
                "status".to_owned(),
                "--json".to_owned(),
                "--socket".to_owned(),
                "/tmp/a.sock".to_owned(),
            ],
        )
        .unwrap()
        .expect("mm status parsed");
        assert_eq!(
            st,
            PublicV2Command::Status {
                json: true,
                socket: PathBuf::from("/tmp/a.sock"),
            }
        );

        // mm computers / pause / resume / guard list|approve|deny
        assert!(matches!(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "computers".to_owned(),
                    "--socket".to_owned(),
                    "/tmp/a.sock".to_owned()
                ]
            )
            .unwrap(),
            Some(PublicV2Command::Computers { json: false, .. })
        ));
        assert!(matches!(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "pause".to_owned(),
                    "--socket".to_owned(),
                    "/tmp/a.sock".to_owned()
                ]
            )
            .unwrap(),
            Some(PublicV2Command::Pause { .. })
        ));
        assert!(matches!(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "resume".to_owned(),
                    "--socket".to_owned(),
                    "/tmp/a.sock".to_owned()
                ]
            )
            .unwrap(),
            Some(PublicV2Command::Resume { .. })
        ));
        assert!(matches!(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "guard".to_owned(),
                    "approve".to_owned(),
                    "apr_1".to_owned(),
                    "--trust-folder".to_owned(),
                    "/tmp/ws".to_owned(),
                    "--socket".to_owned(),
                    "/tmp/a.sock".to_owned(),
                ]
            )
            .unwrap(),
            Some(PublicV2Command::GuardApprove {
                ref approval_id,
                trust_folder: Some(_),
                ..
            }) if approval_id == "apr_1"
        ));
        assert!(matches!(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "guard".to_owned(),
                    "deny".to_owned(),
                    "apr_2".to_owned(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    "/tmp/a.sock".to_owned(),
                ]
            )
            .unwrap(),
            Some(PublicV2Command::GuardDeny {
                ref approval_id,
                json: true,
                ..
            }) if approval_id == "apr_2"
        ));

        // Unrecognized subcommands return Ok(None).
        for other in [
            vec!["service".to_owned(), "status".to_owned()],
            vec!["link".to_owned(), "status".to_owned()],
            vec![
                "connector".to_owned(),
                "approve".to_owned(),
                "req_1".to_owned(),
            ],
            vec!["doctor".to_owned()],
        ] {
            let disp = resolve_binary_dispatch(Some(OsStr::new("mm")), &other);
            assert!(matches!(disp.dispatch, BinaryDispatch::Public(_)));
            assert_eq!(
                parse_public_v2_cli(Some(OsStr::new("mm")), &other).unwrap(),
                None
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dual_daemon_cli_udp_p2p_dispatch_1500ms_failover_and_background_command_e2e() {
        use mmmux_core::ipc::{ERR_KILL_SWITCH_ENGAGED, IpcClient};
        use mmmux_core::p2p_mesh::InFlightDeliveryPhase;
        use mmmux_proto::entitlement::sign_ticket;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_tungstenite::accept_async;

        let hub_sk = SigningKey::from_bytes(&[61u8; 32]);
        let dev_a_sk = SigningKey::from_bytes(&[62u8; 32]);
        let dev_b_sk = SigningKey::from_bytes(&[63u8; 32]);

        let mut keyring = EntitlementKeyring::default();
        keyring
            .insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();

        let mut peers_a = PeerKeyring::default();
        peers_a
            .pin_peer("dev_daemon_b", dev_b_sk.verifying_key())
            .unwrap();
        let mut peers_b = PeerKeyring::default();
        peers_b
            .pin_peer("dev_daemon_a", dev_a_sk.verifying_key())
            .unwrap();

        // 1. Start Daemon B (peer) + mmmuxd.sock + UDP P2P responder with write counter
        let pid = std::process::id();
        let sock_dir_a = PathBuf::from(format!("/tmp/mmx_p4w2_{pid}_a"));
        let sock_dir_b = PathBuf::from(format!("/tmp/mmx_p4w2_{pid}_b"));
        let _ = std::fs::remove_dir_all(&sock_dir_a);
        let _ = std::fs::remove_dir_all(&sock_dir_b);
        std::fs::create_dir_all(&sock_dir_a).unwrap();
        std::fs::create_dir_all(&sock_dir_b).unwrap();
        let sock_a = sock_dir_a.join(BRAND_IPC_SOCKET_NAME);

        let slot_b: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime_b = Arc::new(HostV2Runtime::new(slot_b, Some("dev_daemon_b".to_owned())));
        let ipc_b = runtime_b
            .spawn_ipc_server(&sock_dir_b)
            .await
            .unwrap()
            .expect("ipc b spawned");

        let peer_b_writes = Arc::new(AtomicUsize::new(0));
        let peer_b_writes_cb = Arc::clone(&peer_b_writes);
        runtime_b.p2p.set_data_handler(Some(Arc::new(
            move |_from, req_id, is_mutating, payload| {
                if is_mutating {
                    peer_b_writes_cb.fetch_add(1, Ordering::SeqCst);
                }
                json!({
                    "executed_on": "dev_daemon_b",
                    "request_id": req_id,
                    "method": payload["method"],
                })
            },
        )));
        let peer_b_addr = runtime_b
            .p2p
            .start_peer_listener(
                "dev_daemon_a",
                "ten_p4w2",
                PairEd25519Identity::new("dev_daemon_b", dev_b_sk.clone()),
                peers_b,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            )
            .await
            .unwrap();

        // 2. Start Daemon A + mmmuxd.sock + WSS fallback tracker
        let slot_a: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let runtime_a = Arc::new(HostV2Runtime::new(slot_a, Some("dev_daemon_a".to_owned())));
        let ws_canon_a = std::fs::canonicalize(&sock_dir_a).unwrap();
        runtime_a.guard.authorize_workspace(&ws_canon_a).unwrap();
        runtime_a.guard.automation_rules.lock().unwrap().push(
            mmmux_core::guard::ScopedAutomationRule {
                rule_id: "rule_p4w2_long_job".to_owned(),
                path_prefix: ws_canon_a.clone(),
                allowed_tools: vec!["run_command".to_owned()],
                command_prefixes: vec!["long_job".to_owned()],
                expires_at_unix: unix_now() + 3600,
                remaining_uses: 10,
            },
        );
        let ipc_a = runtime_a
            .spawn_ipc_server(&sock_dir_a)
            .await
            .unwrap()
            .expect("ipc a spawned");

        let wss_fallback_reads = Arc::new(AtomicUsize::new(0));
        let wss_fallback_writes = Arc::new(AtomicUsize::new(0));
        struct CountingWssFallback {
            reads: Arc<AtomicUsize>,
            writes: Arc<AtomicUsize>,
        }
        impl ResidentDirectPoolPort for CountingWssFallback {
            fn candidate_routes(&self, _t: &str) -> Vec<DirectRoute> {
                vec![DirectRoute::ManagedCloudRelay]
            }
            fn dispatch_on_route(
                &self,
                route: DirectRoute,
                req: &CrossDeviceDispatchRequest,
            ) -> CrossDeviceOutcome {
                if req.is_mutating {
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    panic!(
                        "mutating request '{}' MUST NEVER replay onto WSS fallback",
                        req.client_request_id
                    );
                } else {
                    self.reads.fetch_add(1, Ordering::SeqCst);
                }
                CrossDeviceOutcome::Delivered {
                    route,
                    result: json!({ "fallback": "managed_cloud_relay", "id": req.client_request_id }),
                }
            }
        }
        let wss_fb = Arc::new(CountingWssFallback {
            reads: Arc::clone(&wss_fallback_reads),
            writes: Arc::clone(&wss_fallback_writes),
        });
        runtime_a.pool_adapter.set_wss_fallback(Some(
            Arc::clone(&wss_fb) as Arc<dyn ResidentDirectPoolPort + Send + Sync>
        ));

        // 3. Spawn mock /v2/ws relay driving P2pSignalV2 + 12s run_command promotion & continue_run_id
        let pro_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p4w2".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_p4w2".to_owned(),
            tier: PlanTier::Pro,
            max_devices: 10,
            device_rank: 1,
            capabilities: EntitlementTicket::pro_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let pro_env = sign_ticket(&pro_ticket, &hub_sk).unwrap();
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let peer_b_endpoint = peer_b_addr.to_string();

        let (cmd_done_tx, cmd_done_rx) = tokio::sync::oneshot::channel::<()>();
        let srv = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([11u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _hello = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": pro_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            let sig = ControlFrameV2::P2pSignalV2(P2pSignalV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                tenant_id: "ten_p4w2".to_owned(),
                from_device_id: "dev_daemon_b".to_owned(),
                to_device_id: "dev_daemon_a".to_owned(),
                candidate_endpoints: vec![peer_b_endpoint],
                noise_pubkey: URL_SAFE_NO_PAD.encode(dev_b_sk.verifying_key().to_bytes()),
                derp_region: Some("ap-1".to_owned()),
            });
            tx.send(Message::Text(
                encode_frame(&sig, ConnectMode::ManagedCloud)
                    .unwrap()
                    .into(),
            ))
            .await
            .unwrap();

            // Send a slow Consumer run_command -> promotes to background, then poll continue_run_id
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_cmd_bg_1",
                    "caller_principal": "user_bg",
                    "tool_name": "run_command",
                    "args": { "cwd": ws_canon_a, "command": "long_job" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            let bg_res: Value = loop {
                let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                let v: Value = serde_json::from_str(&raw).unwrap();
                if v.get("kind").and_then(Value::as_str) == Some("tool_result_v2") {
                    break v;
                }
            };
            assert_eq!(
                bg_res["result"]["structuredContent"]["status"],
                "running_in_background"
            );
            let cont_id = bg_res["result"]["structuredContent"]["continue_run_id"]
                .as_str()
                .unwrap()
                .to_owned();

            tokio::time::sleep(Duration::from_millis(120)).await;
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_cmd_bg_poll",
                    "caller_principal": "user_bg",
                    "tool_name": "run_command",
                    "args": { "continue_run_id": cont_id }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let done_v: Value = loop {
                let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                let v: Value = serde_json::from_str(&raw).unwrap();
                if v.get("kind").and_then(Value::as_str) == Some("tool_result_v2") {
                    break v;
                }
            };
            assert_eq!(done_v["request_id"], "req_cmd_bg_poll");
            assert_eq!(done_v["result"]["exit_code"], 0);
            let _ = cmd_done_tx.send(());

            while let Some(Ok(_)) = rx.next().await {}
        });

        assert_eq!(DEFAULT_SYNC_COMMAND_BUDGET, Duration::from_secs(12));
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{ws_addr}/v2/ws"),
            "dev_daemon_a".to_owned(),
            "ten_p4w2".to_owned(),
            dev_a_sk,
            keyring,
            "macos-aarch64".to_owned(),
        );
        cfg.p2p_peers = peers_a;
        cfg.p2p_bind_addr = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
        cfg.p2p_heartbeat_interval = None;
        cfg.sync_command_budget = Duration::from_millis(35);

        let rt_a_sess = Arc::clone(&runtime_a);
        let client_task = tokio::spawn(async move {
            run_managed_cloud_v2_session(&cfg, rt_a_sess, stop_rx, |_compiled| async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                json!({ "exit_code": 0, "output": "background ok" })
            })
            .await
        });

        cmd_done_rx.await.unwrap();
        for _ in 0..30 {
            if runtime_a.p2p.promoted_route_for("dev_daemon_b").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            runtime_a.p2p.promoted_route_for("dev_daemon_b"),
            Some(DirectRoute::UserSpaceEasyTier)
        );

        // 4. Verify live mm status --json, mm computers --json, mm pause, mm resume, mm guard, & NSH IPC
        let status_json = execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "status".to_owned(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();
        let status_v: Value = serde_json::from_str(&status_json).unwrap();
        assert_eq!(status_v["active_p2p_state"], "direct_p2_p_promoted");
        assert_eq!(status_v["active_region"], "ap-1");

        let computers_json = execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "computers".to_owned(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();
        let comp_v: Value = serde_json::from_str(&computers_json).unwrap();
        assert_eq!(comp_v["computers"][0]["device_id"], "dev_daemon_b");
        assert_eq!(comp_v["computers"][0]["route"], "user_space_easy_tier");

        // mm pause engages kill switch & blocks pool.dispatch + MCP tool calls
        execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "pause".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();

        let mut ipc_client = IpcClient::connect_unix(&sock_a).await.unwrap();
        let pool_blocked = ipc_client
            .pool_dispatch(&CrossDeviceDispatchRequest {
                target_device_or_alias: "dev_daemon_b".to_owned(),
                client_request_id: "req_blocked_by_pause".to_owned(),
                is_mutating: false,
                required_dedupe_kind: "none".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({}),
            })
            .await
            .unwrap_err();
        assert_eq!(pool_blocked.code, ERR_KILL_SWITCH_ENGAGED);

        execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "resume".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();

        // mm guard list / approve / deny + handle_nsh_ipc_send_line
        let pending_g = runtime_a
            .guard
            .tier3
            .request_approval(
                "claude-web",
                "dev_daemon_a",
                "write_file",
                &json!({"path": "/tmp/outside_cli.txt"}),
                unix_now(),
                Duration::from_millis(5),
            )
            .await
            .unwrap();
        let GuardOutcome::ApprovalPending { approval_id, .. } = pending_g else {
            panic!("expected pending approval");
        };
        let guard_list_raw = execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "guard".to_owned(),
                    "list".to_owned(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();
        let guard_list_v: Value = serde_json::from_str(&guard_list_raw).unwrap();
        assert_eq!(guard_list_v["pending"][0]["approval_id"], approval_id);

        execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "guard".to_owned(),
                    "approve".to_owned(),
                    approval_id.clone(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();

        let nsh_line = handle_nsh_ipc_send_line(
            &runtime_a.ipc_state,
            r#"{"jsonrpc":"2.0","id":77,"method":"daemon.status","params":{}}"#,
        )
        .unwrap();
        let nsh_v: Value = serde_json::from_str(nsh_line.trim()).unwrap();
        assert_eq!(nsh_v["result"]["active_region"], "ap-1");

        // 5. Real UDP P2P Data-Plane dispatch (read + mutating write) from Daemon A -> Daemon B
        let p2p_read = runtime_a
            .pool_adapter
            .dispatch_async(&CrossDeviceDispatchRequest {
                target_device_or_alias: "dev_daemon_b".to_owned(),
                client_request_id: "req_p4w2_read".to_owned(),
                is_mutating: false,
                required_dedupe_kind: "none".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({ "name": "read_files" }),
            })
            .await;
        assert!(matches!(
            p2p_read,
            CrossDeviceOutcome::Delivered {
                route: DirectRoute::UserSpaceEasyTier,
                ..
            }
        ));
        assert_eq!(peer_b_writes.load(Ordering::SeqCst), 0);

        let p2p_write = runtime_a
            .pool_adapter
            .dispatch_async(&CrossDeviceDispatchRequest {
                target_device_or_alias: "dev_daemon_b".to_owned(),
                client_request_id: "req_p4w2_write_1".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({ "name": "write_file" }),
            })
            .await;
        assert!(matches!(
            p2p_write,
            CrossDeviceOutcome::Delivered {
                route: DirectRoute::UserSpaceEasyTier,
                ..
            }
        ));
        assert_eq!(peer_b_writes.load(Ordering::SeqCst), 1);

        // Also exercise IPC pool.dispatch over real UDP P2P
        let ipc_pool_res = ipc_client
            .pool_dispatch(&CrossDeviceDispatchRequest {
                target_device_or_alias: "dev_daemon_b".to_owned(),
                client_request_id: "req_p4w2_write_ipc".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({ "name": "write_file" }),
            })
            .await
            .unwrap();
        assert_eq!(
            ipc_pool_res["outcome"]["Delivered"]["route"],
            "user_space_easy_tier"
        );
        assert_eq!(peer_b_writes.load(Ordering::SeqCst), 2);

        // 6. Drop Daemon B's UDP listener -> mutating write MUST fail closed (0 replays!),
        //    and 3 missed 500ms heartbeats (1.5s) fail over in-flight read to WSS without write replay.
        runtime_b.p2p.shutdown_all(&runtime_b.ipc_state);

        let dropped_write = runtime_a
            .pool_adapter
            .dispatch_async(&CrossDeviceDispatchRequest {
                target_device_or_alias: "dev_daemon_b".to_owned(),
                client_request_id: "req_p4w2_write_drop".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({ "name": "write_file" }),
            })
            .await;
        assert!(matches!(
            dropped_write,
            CrossDeviceOutcome::PostSendUnknownFailClosed {
                route: DirectRoute::UserSpaceEasyTier,
                ..
            }
        ));
        assert_eq!(wss_fallback_writes.load(Ordering::SeqCst), 0);
        assert_eq!(peer_b_writes.load(Ordering::SeqCst), 2);

        runtime_a.p2p.track_inflight(
            "dev_daemon_b",
            TrackedInFlightFrame {
                request: CrossDeviceDispatchRequest {
                    target_device_or_alias: "dev_daemon_b".to_owned(),
                    client_request_id: "req_inflight_mut".to_owned(),
                    is_mutating: true,
                    required_dedupe_kind: "client_request_id".to_owned(),
                    method: "tools/call".to_owned(),
                    payload: json!({}),
                },
                phase: InFlightDeliveryPhase::SentAwaitingAck,
            },
        );
        runtime_a.p2p.track_inflight(
            "dev_daemon_b",
            TrackedInFlightFrame {
                request: CrossDeviceDispatchRequest {
                    target_device_or_alias: "dev_daemon_b".to_owned(),
                    client_request_id: "req_inflight_read".to_owned(),
                    is_mutating: false,
                    required_dedupe_kind: "none".to_owned(),
                    method: "tools/call".to_owned(),
                    payload: json!({ "name": "read_files" }),
                },
                phase: InFlightDeliveryPhase::NotDelivered,
            },
        );

        let mut failover_outcomes = None;
        for _ in 0..3 {
            failover_outcomes = runtime_a
                .p2p
                .heartbeat_peer_once(
                    "dev_daemon_b",
                    &runtime_a.ipc_state,
                    runtime_a.pool_adapter.as_ref(),
                )
                .await
                .unwrap();
        }
        let outcomes = failover_outcomes.expect("3 missed 500ms heartbeats trigger 1.5s failover");
        assert!(matches!(
            outcomes[0],
            CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
        ));
        assert!(matches!(
            outcomes[1],
            CrossDeviceOutcome::Delivered {
                route: DirectRoute::ManagedCloudRelay,
                ..
            }
        ));
        assert_eq!(wss_fallback_reads.load(Ordering::SeqCst), 1);
        assert_eq!(wss_fallback_writes.load(Ordering::SeqCst), 0);

        let status_after = execute_public_v2_cli_command(
            parse_public_v2_cli(
                Some(OsStr::new("mm")),
                &[
                    "status".to_owned(),
                    "--json".to_owned(),
                    "--socket".to_owned(),
                    sock_a.to_string_lossy().into_owned(),
                ],
            )
            .unwrap()
            .unwrap(),
        )
        .await
        .unwrap();
        let status_after_v: Value = serde_json::from_str(&status_after).unwrap();
        assert_eq!(status_after_v["active_p2p_state"], "relay_wss_active");

        let _ = stop_tx.send(true);
        let _ = client_task.await;
        let _ = srv.await;
        ipc_a.shutdown().await;
        ipc_b.shutdown().await;
        let _ = std::fs::remove_dir_all(&sock_dir_a);
        let _ = std::fs::remove_dir_all(&sock_dir_b);
    }

    #[test]
    fn value_flag_precedence_and_status_brand_gate() {
        let on_agent = resolve_binary_dispatch(
            Some(OsStr::new("mm")),
            &["--on".to_owned(), "agent".to_owned(), "ls".to_owned()],
        );
        assert_eq!(
            on_agent.dispatch,
            BinaryDispatch::Public(vec!["--on".to_owned(), "agent".to_owned(), "ls".to_owned()])
        );

        // Explicit loopback local_bind must NEVER be widened to 0.0.0.0.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt.block_on(async {
            let p2p = HostP2pMeshController::new();
            let ipc = DaemonIpcState::new(
                Arc::new(LocalGuardPipeline::new(vec![], vec![])),
                Arc::new(HostCrossDevicePoolAdapter::new(
                    Arc::new(RwLock::new(None)),
                    Arc::new(HostP2pMeshController::new()),
                )),
                EntitlementTicket {
                    v: 1,
                    kid: "k".to_owned(),
                    jti: "j".to_owned(),
                    iss: "https://app.mmmux.com".to_owned(),
                    tenant_id: "t1".to_owned(),
                    tier: PlanTier::Pro,
                    max_devices: 10,
                    device_rank: 1,
                    capabilities: EntitlementTicket::pro_capabilities(),
                    iat: 0,
                    exp: u64::MAX,
                    offline_grace_until: u64::MAX,
                },
                vec![],
                ConnectMode::ManagedCloud,
            );
            p2p.process_p2p_signal(
                &P2pSignalV2 {
                    protocol_version: PROTOCOL_VERSION_V2,
                    tenant_id: "t1".to_owned(),
                    from_device_id: "dev_remote".to_owned(),
                    to_device_id: "dev_local".to_owned(),
                    candidate_endpoints: vec!["198.51.100.10:50000".to_owned()],
                    noise_pubkey: "x".to_owned(),
                    derp_region: None,
                },
                &EntitlementTicket {
                    v: 1,
                    kid: "k".to_owned(),
                    jti: "j".to_owned(),
                    iss: "https://app.mmmux.com".to_owned(),
                    tenant_id: "t1".to_owned(),
                    tier: PlanTier::Pro,
                    max_devices: 10,
                    device_rank: 1,
                    capabilities: EntitlementTicket::pro_capabilities(),
                    iat: 0,
                    exp: u64::MAX,
                    offline_grace_until: u64::MAX,
                },
                PairEd25519Identity::new("dev_local", SigningKey::from_bytes(&[1u8; 32])),
                PeerKeyring::default(),
                Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
                Duration::from_millis(50),
                &ipc,
            )
            .await
        });
        assert!(err.is_err());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn serve_command_real_sandboxed_executor_write_read_bg_stop_e2e() {
        use mmmux_proto::entitlement::sign_ticket;
        use std::os::unix::fs::PermissionsExt as _;
        use tokio_tungstenite::accept_async;

        let pid = std::process::id();
        let root_dir = PathBuf::from(format!("/tmp/mmx_p5w2_srv_{pid}"));
        let _ = std::fs::remove_dir_all(&root_dir);
        let ws_dir = root_dir.join("ws");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let ws_canon = std::fs::canonicalize(&ws_dir).unwrap();

        let hub_sk = SigningKey::from_bytes(&[51u8; 32]);
        let dev_sk = SigningKey::from_bytes(&[52u8; 32]);
        let key_file = root_dir.join("dev.key");
        std::fs::write(&key_file, URL_SAFE_NO_PAD.encode(dev_sk.to_bytes())).unwrap();
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let personal_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p5w2_srv".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_srv".to_owned(),
            tier: PlanTier::Personal,
            max_devices: 2,
            device_rank: 1,
            capabilities: EntitlementTicket::personal_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let personal_env = sign_ticket(&personal_ticket, &hub_sk).unwrap();
        let hub_pub_b64 = URL_SAFE_NO_PAD.encode(hub_sk.verifying_key().to_bytes());

        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let target_file = ws_canon.join("real_write.txt");
        let target_file_str = target_file.to_string_lossy().into_owned();
        let ws_canon_str = ws_canon.to_string_lossy().into_owned();
        let sock_path = root_dir.join(BRAND_IPC_SOCKET_NAME);
        let sock_path_srv = sock_path.clone();

        let srv = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([13u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _hello = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": personal_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            // 1. Real sandboxed write_file
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_real_w",
                    "caller_principal": "user_srv",
                    "tool_name": "write_file",
                    "args": { "path": target_file_str, "mode": "overwrite", "content": "real-disk-bytes" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let hold_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let ControlFrameV2::ApprovalHoldV2(hold) =
                decode_frame(&hold_raw, ConnectMode::ManagedCloud).unwrap()
            else {
                panic!("write must require approval: {hold_raw}");
            };
            assert!(!Path::new(&target_file_str).exists());
            let mut ipc = IpcClient::connect_unix(&sock_path_srv).await.unwrap();
            ipc.guard_submit_decision(&hold.approval_id, ApprovalDecision::AllowOnce, None, None)
                .await
                .unwrap();
            let w_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let w_v: Value = serde_json::from_str(&w_raw).unwrap();
            assert_eq!(w_v["result"]["structuredContent"]["ok"], true);
            assert_eq!(
                std::fs::read_to_string(&target_file_str).unwrap(),
                "real-disk-bytes"
            );

            // 2. Real sandboxed read_files
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_real_r",
                    "caller_principal": "user_srv",
                    "tool_name": "read_files",
                    "args": { "paths": [target_file_str] }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let r_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let r_v: Value = serde_json::from_str(&r_raw).unwrap();
            assert_eq!(
                r_v["result"]["structuredContent"]["files"][0]["content"],
                "real-disk-bytes"
            );

            // 3. Verify CLI pause / resume / status against live mmmuxd.sock
            execute_public_v2_cli_command(
                parse_public_v2_cli(
                    Some(OsStr::new("mm")),
                    &[
                        "pause".to_owned(),
                        "--socket".to_owned(),
                        sock_path_srv.to_string_lossy().into_owned(),
                    ],
                )
                .unwrap()
                .unwrap(),
            )
            .await
            .unwrap();
            let st_paused: Value = serde_json::from_str(
                &execute_public_v2_cli_command(
                    parse_public_v2_cli(
                        Some(OsStr::new("mm")),
                        &[
                            "status".to_owned(),
                            "--json".to_owned(),
                            "--socket".to_owned(),
                            sock_path_srv.to_string_lossy().into_owned(),
                        ],
                    )
                    .unwrap()
                    .unwrap(),
                )
                .await
                .unwrap(),
            )
            .unwrap();
            assert_eq!(st_paused["kill_switch_engaged"], true);
            execute_public_v2_cli_command(
                parse_public_v2_cli(
                    Some(OsStr::new("mm")),
                    &[
                        "resume".to_owned(),
                        "--socket".to_owned(),
                        sock_path_srv.to_string_lossy().into_owned(),
                    ],
                )
                .unwrap()
                .unwrap(),
            )
            .await
            .unwrap();

            // 4. Real child process run_command (triggers Tier 3 ApprovalHoldV2 -> approved via `mm guard approve`)
            #[cfg(target_os = "macos")]
            {
                tx.send(Message::Text(
                    json!({
                        "kind": "tool_call_v2",
                        "request_id": "req_real_exec",
                        "caller_principal": "user_srv",
                        "tool_name": "run_command",
                        "args": { "cwd": ws_canon_str, "command": "echo hello_sandbox" }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
                let ex_raw = loop {
                    let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                    let v: Value = serde_json::from_str(&raw).unwrap();
                    if v.get("kind").and_then(Value::as_str) == Some("approval_hold_v2") {
                        let hold_frame = decode_frame(&raw, ConnectMode::ManagedCloud).unwrap();
                        let ControlFrameV2::ApprovalHoldV2(h) = hold_frame else {
                            unreachable!();
                        };
                        let list_out = execute_public_v2_cli_command(
                            parse_public_v2_cli(
                                Some(OsStr::new("mm")),
                                &[
                                    "guard".to_owned(),
                                    "list".to_owned(),
                                    "--socket".to_owned(),
                                    sock_path_srv.to_string_lossy().into_owned(),
                                ],
                            )
                            .unwrap()
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                        assert!(list_out.contains(&h.approval_id));
                        execute_public_v2_cli_command(
                            parse_public_v2_cli(
                                Some(OsStr::new("mm")),
                                &[
                                    "guard".to_owned(),
                                    "approve".to_owned(),
                                    h.approval_id,
                                    "--socket".to_owned(),
                                    sock_path_srv.to_string_lossy().into_owned(),
                                ],
                            )
                            .unwrap()
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                        continue;
                    }
                    if v.get("kind").and_then(Value::as_str) == Some("tool_result_v2") {
                        break v;
                    }
                };
                assert_eq!(ex_raw["result"]["structuredContent"]["exit_code"], 0);
                assert!(
                    ex_raw["result"]["structuredContent"]["output"]
                        .as_str()
                        .unwrap()
                        .contains("hello_sandbox")
                );
            }

            // 5. Unsupported TUI-only tool (`dispatch_agent`) MUST return explicit backend_unavailable (never ok: true)
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_tui_unavail",
                    "caller_principal": "user_srv",
                    "tool_name": "dispatch_agent",
                    "args": { "action": "start", "workspace_path": ws_canon_str, "instruction": "hi" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let hold_raw = loop {
                let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                let v: Value = serde_json::from_str(&raw).unwrap();
                if v.get("kind").and_then(Value::as_str) == Some("task_events_uplift_v2") {
                    continue;
                }
                break raw;
            };
            let ControlFrameV2::ApprovalHoldV2(hold) =
                decode_frame(&hold_raw, ConnectMode::ManagedCloud).unwrap()
            else {
                panic!("agent dispatch must require approval: {hold_raw}");
            };
            ipc.guard_submit_decision(&hold.approval_id, ApprovalDecision::AllowOnce, None, None)
                .await
                .unwrap();
            let tui_v: Value = loop {
                let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                let v: Value = serde_json::from_str(&raw).unwrap();
                if v.get("result").is_none() {
                    continue;
                }
                break v;
            };
            assert_eq!(
                tui_v["result"]["structuredContent"]["code"],
                "backend_unavailable"
            );
            let _ = tx.send(Message::Close(None)).await;
        });

        let (stop_tx, stop_rx) = watch::channel(false);
        let serve_args = ServeCliArgs {
            cloud: CloudMode::Auto,
            allow_exec: false,
            full_access: false,
            accept_full_access_risk: false,
            socket_dir: root_dir.clone(),
            ws_url: Some(format!("ws://{ws_addr}/v2/ws")),
            device_id: "dev_srv".to_owned(),
            tenant_id: "ten_srv".to_owned(),
            device_key_file: Some(key_file),
            hub_pubkey_b64: Some(hub_pub_b64),
            hub_kid: "ed25519:prod_kid_2026_01".to_owned(),
            workspaces: vec![ws_canon.clone()],
            p2p_bind: None,
            os_arch: "macos-aarch64".to_owned(),
        };
        let serve_task = tokio::spawn(async move { run_serve_command(serve_args, stop_rx).await });

        srv.await.unwrap();
        let _ = stop_tx.send(true);
        serve_task.await.unwrap().unwrap();

        // 6. Verify real OS child process (`sleep 10`) promotion to background and immediate termination via stop_run_id
        #[cfg(target_os = "macos")]
        {
            let (bg_stop_tx, bg_stop_rx) = watch::channel(false);
            let bg_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bg_addr = bg_listener.local_addr().unwrap();
            let ws_canon_bg = ws_canon.to_string_lossy().into_owned();
            let personal_env_bg = sign_ticket(&personal_ticket, &hub_sk).unwrap();
            let rt_bg = Arc::new(HostV2Runtime::new(
                Arc::new(RwLock::new(None)),
                Some("dev_srv".to_owned()),
            ));
            let rt_bg_for_srv = Arc::clone(&rt_bg);
            let bg_srv = tokio::spawn(async move {
                let (stream, _) = bg_listener.accept().await.unwrap();
                let ws = accept_async(stream).await.unwrap();
                let (mut tx, mut rx) = ws.split();
                tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([14u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
                let _hello = rx.next().await.unwrap().unwrap();
                tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": personal_env_bg})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

                tx.send(Message::Text(
                    json!({
                        "kind": "tool_call_v2",
                        "request_id": "req_sleep_bg",
                        "caller_principal": "user_srv_bg",
                        "tool_name": "run_command",
                        "args": { "cwd": ws_canon_bg, "command": "sleep 10" }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();

                let bg_res: Value = loop {
                    let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                    let v: Value = serde_json::from_str(&raw).unwrap();
                    if v.get("kind").and_then(Value::as_str) == Some("approval_hold_v2") {
                        if let Ok(ControlFrameV2::ApprovalHoldV2(h)) =
                            decode_frame(&raw, ConnectMode::ManagedCloud)
                        {
                            let _ = rt_bg_for_srv.guard.tier3.submit_decision(
                                &h.approval_id,
                                ApprovalDecision::AllowOnce,
                                unix_now(),
                            );
                        }
                        continue;
                    }
                    if v.get("kind").and_then(Value::as_str) == Some("tool_result_v2") {
                        break v;
                    }
                };
                assert_eq!(
                    bg_res["result"]["structuredContent"]["status"],
                    "running_in_background"
                );
                let run_id = bg_res["result"]["structuredContent"]["continue_run_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();

                let stop_started = std::time::Instant::now();
                tx.send(Message::Text(
                    json!({
                        "kind": "tool_call_v2",
                        "request_id": "req_sleep_stop",
                        "caller_principal": "user_srv_bg",
                        "tool_name": "run_command",
                        "args": { "stop_run_id": run_id }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
                let stop_res: Value = loop {
                    let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                    let v: Value = serde_json::from_str(&raw).unwrap();
                    if v.get("kind").and_then(Value::as_str) == Some("approval_hold_v2") {
                        if let Ok(ControlFrameV2::ApprovalHoldV2(h)) =
                            decode_frame(&raw, ConnectMode::ManagedCloud)
                        {
                            let _ = rt_bg_for_srv.guard.tier3.submit_decision(
                                &h.approval_id,
                                ApprovalDecision::AllowOnce,
                                unix_now(),
                            );
                        }
                        continue;
                    }
                    if v.get("kind").and_then(Value::as_str) == Some("tool_result_v2") {
                        break v;
                    }
                };
                assert_eq!(stop_res["result"]["structuredContent"]["status"], "stopped");
                assert!(stop_started.elapsed() < Duration::from_secs(2));
                let _ = tx.send(Message::Close(None)).await;
            });

            let mut kr_bg = EntitlementKeyring::default();
            kr_bg
                .insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
                .unwrap();
            let mut cfg_bg = ManagedCloudV2ClientConfig::new(
                format!("ws://{bg_addr}/v2/ws"),
                "dev_srv".to_owned(),
                "ten_srv".to_owned(),
                dev_sk,
                kr_bg,
                "macos-aarch64".to_owned(),
            );
            cfg_bg.sync_command_budget = Duration::from_millis(40);
            rt_bg.guard.authorize_workspace(&ws_canon).unwrap();
            rt_bg.guard.automation_rules.lock().unwrap().push(
                mmmux_core::guard::ScopedAutomationRule {
                    rule_id: "rule_sleep_bg".to_owned(),
                    path_prefix: ws_canon.clone(),
                    allowed_tools: vec!["run_command".to_owned()],
                    command_prefixes: vec!["sleep".to_owned()],
                    expires_at_unix: unix_now() + 3600,
                    remaining_uses: 10,
                },
            );
            let rt_bg_exec = Arc::clone(&rt_bg);
            let bg_client = tokio::spawn(async move {
                run_managed_cloud_v2_session_with_proof(
                    &cfg_bg,
                    Arc::clone(&rt_bg),
                    bg_stop_rx,
                    move |compiled, proof, cancel_rx| {
                        let rt_i = Arc::clone(&rt_bg_exec);
                        async move {
                            execute_local_sandboxed_mcp_tool_with_proof(
                                compiled, &rt_i, proof, cancel_rx,
                            )
                            .await
                        }
                    },
                )
                .await
            });

            bg_srv.await.unwrap();
            let _ = bg_stop_tx.send(true);
            bg_client.await.unwrap().unwrap();
        }
        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn p6_w2_fs_openat_symlink_escape_write_excl_and_edit_safety() {
        let root = std::env::temp_dir().join(format!("p6w2_fs_{}", std::process::id()));
        let ws = root.join("ws");
        let outside = root.join("outside_secret.txt");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(&outside, "TOP_SECRET_VALUE\n").unwrap();
        let ws_canon = std::fs::canonicalize(&ws).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws_canon.join("escape.txt")).unwrap();
        std::fs::write(ws_canon.join("notes.txt"), "dup\ndup\n").unwrap();

        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_p6w2_fs".to_owned()),
        ));
        rt.guard.authorize_workspace(&ws_canon).unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(false);

        #[cfg(unix)]
        for (tool, args, expected_codes) in [
            (
                "mmmux_fs_read",
                json!({"reads": [{"path": ws_canon.join("escape.txt").display().to_string()}]}),
                &["symlink_not_allowed", "path_denied"][..],
            ),
            (
                "mmmux_fs_write",
                json!({"path": ws_canon.join("escape.txt").display().to_string(), "content": "pwned", "overwrite": true}),
                &["symlink_not_allowed", "path_denied"][..],
            ),
            (
                "mmmux_fs_edit",
                json!({"path": ws_canon.join("escape.txt").display().to_string(), "old_string": "TOP_SECRET", "new_string": "PWNED"}),
                &["symlink_not_allowed", "path_denied"][..],
            ),
        ] {
            let compiled = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": tool, "arguments": args }
            });
            let out = execute_local_sandboxed_mcp_tool(compiled, &rt, rx.clone()).await;
            assert_eq!(
                out["result"]["isError"], true,
                "{tool} must reject symlink target: {out:?}"
            );
            let code = out["result"]["structuredContent"]["code"]
                .as_str()
                .unwrap_or("");
            assert!(
                expected_codes.contains(&code),
                "{tool} returned unexpected code '{code}': {out:?}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "TOP_SECRET_VALUE\n"
        );

        // Positive control: mmmux_fs_grep succeeds on workspace with valid `root` param & ignores symlink
        let grep_out = execute_local_sandboxed_mcp_tool(
            json!({
                "jsonrpc": "2.0",
                "id": 101,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_fs_grep",
                    "arguments": { "root": ws_canon.display().to_string(), "pattern": "dup" }
                }
            }),
            &rt,
            rx.clone(),
        )
        .await;
        assert!(grep_out["result"]["isError"].is_null());
        assert_eq!(
            grep_out["structuredContent"]["matches"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let grep_secret_out = execute_local_sandboxed_mcp_tool(
            json!({
                "jsonrpc": "2.0",
                "id": 102,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_fs_grep",
                    "arguments": { "root": ws_canon.display().to_string(), "pattern": "TOP_SECRET_VALUE" }
                }
            }),
            &rt,
            rx.clone(),
        )
        .await;
        assert_eq!(
            grep_secret_out["structuredContent"]["matches"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // Positive control: mmmux_fs_read with valid `reads` schema succeeds on notes.txt
        let read_ok = execute_local_sandboxed_mcp_tool(
            json!({
                "jsonrpc": "2.0",
                "id": 103,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_fs_read",
                    "arguments": { "reads": [{ "path": ws_canon.join("notes.txt").display().to_string() }] }
                }
            }),
            &rt,
            rx.clone(),
        )
        .await;
        assert_eq!(
            read_ok["structuredContent"]["files"][0]["content"],
            "dup\ndup"
        );

        // overwrite=false O_EXCL fails with already_exists on existing file
        let compiled_excl = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "mmmux_fs_write",
                "arguments": {
                    "path": ws_canon.join("notes.txt").display().to_string(),
                    "content": "new",
                    "overwrite": false
                }
            }
        });
        let excl_out = execute_local_sandboxed_mcp_tool(compiled_excl, &rt, rx.clone()).await;
        assert_eq!(excl_out["result"]["isError"], true);
        assert_eq!(
            excl_out["result"]["structuredContent"]["code"],
            "already_exists"
        );

        // ambiguous multiple matches fail with edit_ambiguous_multiple_matches without modifying file
        let compiled_edit = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "mmmux_fs_edit",
                "arguments": {
                    "path": ws_canon.join("notes.txt").display().to_string(),
                    "old_string": "dup",
                    "new_string": "one"
                }
            }
        });
        let edit_out = execute_local_sandboxed_mcp_tool(compiled_edit, &rt, rx.clone()).await;
        assert_eq!(edit_out["result"]["isError"], true);
        assert_eq!(
            edit_out["result"]["structuredContent"]["code"],
            "edit_ambiguous_multiple_matches"
        );
        assert_eq!(
            std::fs::read_to_string(ws_canon.join("notes.txt")).unwrap(),
            "dup\ndup\n"
        );

        // P1.4: mmmux_fs_edit preserves 0o600 and 0o755 permissions on replaced files
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for mode in [0o600u32, 0o755u32] {
                let p = ws_canon.join(format!("mode_{mode:o}.txt"));
                std::fs::write(&p, "alpha\nbeta\n").unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
                let ok_edit = execute_local_sandboxed_mcp_tool(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 104,
                        "method": "tools/call",
                        "params": {
                            "name": "mmmux_fs_edit",
                            "arguments": {
                                "path": p.display().to_string(),
                                "old_string": "alpha",
                                "new_string": "omega"
                            }
                        }
                    }),
                    &rt,
                    rx.clone(),
                )
                .await;
                assert!(ok_edit["result"]["isError"].is_null());
                let after_mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                assert_eq!(after_mode, mode, "edit must preserve mode {mode:o}");
            }
        }

        // P0.1: replacing authorized workspace root with symlink after pinning CANNOT escape to evil dir
        #[cfg(unix)]
        {
            let ws_old = root.join("ws_moved");
            let ws_evil = root.join("ws_evil");
            std::fs::create_dir_all(&ws_evil).unwrap();
            std::fs::write(ws_evil.join("evil.txt"), "EVIL_DATA\n").unwrap();
            std::fs::rename(&ws_canon, &ws_old).unwrap();
            std::os::unix::fs::symlink(&ws_evil, &ws_canon).unwrap();

            let evil_read = execute_local_sandboxed_mcp_tool(
                json!({
                    "jsonrpc": "2.0",
                    "id": 105,
                    "method": "tools/call",
                    "params": {
                        "name": "mmmux_fs_read",
                        "arguments": { "reads": [{ "path": ws_canon.join("evil.txt").display().to_string() }] }
                    }
                }),
                &rt,
                rx,
            )
            .await;
            assert_eq!(
                evil_read["result"]["isError"], true,
                "swapped workspace symlink must never read ws_evil/evil.txt: {evil_read:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn p6_w2_exec_authorization_sandbox_env_clear_and_guards() {
        let root = std::env::temp_dir().join(format!("p6w2_exec_{}", std::process::id()));
        let ws = root.join("ws");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&ws).unwrap();
        let ws_canon = std::fs::canonicalize(&ws).unwrap();

        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_p6w2_exec".to_owned()),
        ));
        rt.guard.authorize_workspace(&ws_canon).unwrap();
        *rt.entitlement.write().unwrap() = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p6w2".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_p6w2".to_owned(),
            tier: PlanTier::Pro,
            max_devices: 2,
            device_rank: 1,
            capabilities: EntitlementTicket::pro_capabilities(),
            iat: unix_now().saturating_sub(60),
            exp: unix_now().saturating_add(3600),
            offline_grace_until: unix_now().saturating_add(86400),
        };
        let (_tx, rx) = tokio::sync::watch::channel(false);

        // 1. mmmux_exec_start without Gate 4/5 ExecAuthorizationProof MUST fail closed
        let unauth = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "mmmux_exec_start",
                "arguments": {"command": "echo nope", "root": ws_canon.display().to_string()}
            }
        });
        let unauth_out = execute_local_sandboxed_mcp_tool(unauth, &rt, rx.clone()).await;
        assert_eq!(unauth_out["result"]["isError"], true);
        #[cfg(target_os = "macos")]
        assert_eq!(
            unauth_out["result"]["structuredContent"]["code"],
            "exec_approval_required"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            unauth_out["result"]["structuredContent"]["code"],
            "exec_isolation_unavailable"
        );

        // 2. Mint ExecAuthorizationProof via Gate 4 rule & verify env_clear + sandbox-exec
        rt.guard
            .automation_rules
            .lock()
            .unwrap()
            .push(mmmux_core::guard::ScopedAutomationRule {
                rule_id: "rule_p6w2_exec".to_owned(),
                path_prefix: ws_canon.clone(),
                allowed_tools: vec!["mmmux_exec_start".to_owned()],
                command_prefixes: vec![
                    "echo".to_owned(),
                    "printenv".to_owned(),
                    "touch".to_owned(),
                    "cat".to_owned(),
                    "sh".to_owned(),
                ],
                expires_at_unix: unix_now() + 3600,
                remaining_uses: 10,
            });
        let auth_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "mmmux_exec_start",
                "arguments": {"command": "echo hello_p6w2", "root": ws_canon.display().to_string()}
            }
        });
        let (blocked, proof) = rt
            .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                &auth_req,
                Some(ToolProfile::Pro18),
                "claude-web",
                "dev_p6w2_exec",
                None,
                Duration::from_millis(50),
                |_, _| {},
            )
            .await;
        assert!(blocked.is_none(), "expected Gate 4 to allow: {blocked:?}");
        assert!(proof.is_some());
        #[cfg(not(target_os = "macos"))]
        {
            let non_macos_out = execute_local_sandboxed_mcp_tool_with_proof(
                auth_req,
                &rt,
                proof.clone(),
                rx.clone(),
            )
            .await;
            assert_eq!(
                non_macos_out["result"]["structuredContent"]["code"],
                "exec_isolation_unavailable"
            );
        }
        #[cfg(target_os = "macos")]
        {
            let echo_out = execute_local_sandboxed_mcp_tool_with_proof(
                auth_req,
                &rt,
                proof.clone(),
                rx.clone(),
            )
            .await;
            assert_eq!(
                echo_out["structuredContent"]["status"], "completed",
                "unexpected echo_out: {echo_out:?}"
            );
            assert!(
                echo_out["structuredContent"]["output"]
                    .as_str()
                    .unwrap()
                    .contains("hello_p6w2")
            );

            // Verify env_clear() strips parent environment variables
            let env_req = json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": {"command": "printenv", "root": ws_canon.display().to_string()}
                }
            });
            let (_b2, env_proof) = rt
                .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                    &env_req,
                    Some(ToolProfile::Pro18),
                    "claude-web",
                    "dev_p6w2_exec",
                    None,
                    Duration::from_millis(50),
                    |_, _| {},
                )
                .await;
            let env_out =
                execute_local_sandboxed_mcp_tool_with_proof(env_req, &rt, env_proof, rx.clone())
                    .await;
            let env_stdout = env_out["structuredContent"]["output"]
                .as_str()
                .unwrap_or("");
            assert!(!env_stdout.contains("SSH_AUTH_SOCK"));
            assert!(!env_stdout.contains("HOME=/Users"));

            // On macOS, /usr/bin/sandbox-exec blocks writing outside workspace AND blocks reading .env
            let outside_blocked = root.join("outside_sandbox_blocked.txt");
            let touch_req = json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": {
                        "command": format!("touch {}", outside_blocked.display()),
                        "root": ws_canon.display().to_string()
                    }
                }
            });
            let (_b3, touch_proof) = rt
                .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                    &touch_req,
                    Some(ToolProfile::Pro18),
                    "claude-web",
                    "dev_p6w2_exec",
                    None,
                    Duration::from_millis(50),
                    |_, _| {},
                )
                .await;
            let _touch_out = execute_local_sandboxed_mcp_tool_with_proof(
                touch_req,
                &rt,
                touch_proof,
                rx.clone(),
            )
            .await;
            assert!(
                !outside_blocked.exists(),
                "macOS sandbox-exec must prevent writes outside workspace"
            );

            // SBPL regex denies reading .env inside authorized workspace
            std::fs::write(ws_canon.join(".env"), "API_KEY=super_secret_p8\n").unwrap();
            let dotenv_req = json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": {
                        "command": "cat .env",
                        "root": ws_canon.display().to_string()
                    }
                }
            });
            let (_b4, dotenv_proof) = rt
                .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                    &dotenv_req,
                    Some(ToolProfile::Pro18),
                    "claude-web",
                    "dev_p6w2_exec",
                    None,
                    Duration::from_millis(50),
                    |_, _| {},
                )
                .await;
            let dotenv_out = execute_local_sandboxed_mcp_tool_with_proof(
                dotenv_req,
                &rt,
                dotenv_proof,
                rx.clone(),
            )
            .await;
            assert_ne!(dotenv_out["structuredContent"]["exit_code"], 0);
            assert!(
                !dotenv_out["structuredContent"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("super_secret_p8")
            );

            // P1.5: grandchild holding stdout pipe open while leader exits drains within ~250ms
            let pipe_started = std::time::Instant::now();
            let pipe_req = json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": {
                        "command": "sh -c '(sleep 5) & echo leader_done'",
                        "root": ws_canon.display().to_string()
                    }
                }
            });
            let (_b5, pipe_proof) = rt
                .guard_mcp_tool_call_with_hold_hook_and_exec_proof(
                    &pipe_req,
                    Some(ToolProfile::Pro18),
                    "claude-web",
                    "dev_p6w2_exec",
                    None,
                    Duration::from_millis(50),
                    |_, _| {},
                )
                .await;
            let pipe_out =
                execute_local_sandboxed_mcp_tool_with_proof(pipe_req, &rt, pipe_proof, rx.clone())
                    .await;
            assert_eq!(pipe_out["structuredContent"]["status"], "completed");
            assert!(
                pipe_started.elapsed() < Duration::from_secs(2),
                "non-blocking pipe drain must not block waiting on grandchild"
            );

            // P0.2: workspace root replaced with symlink before spawn -> workspace_root_replaced
            let ws_moved = root.join("ws_moved_exec");
            let ws_evil = root.join("ws_evil_exec");
            std::fs::create_dir_all(&ws_evil).unwrap();
            std::fs::rename(&ws_canon, &ws_moved).unwrap();
            std::os::unix::fs::symlink(&ws_evil, &ws_canon).unwrap();
            let swapped_out = execute_local_sandboxed_mcp_tool_with_proof(
                json!({
                    "jsonrpc": "2.0",
                    "id": 16,
                    "method": "tools/call",
                    "params": {
                        "name": "mmmux_exec_start",
                        "arguments": {"command": "echo hello_p6w2", "root": ws_canon.display().to_string()}
                    }
                }),
                &rt,
                proof,
                rx,
            )
            .await;
            assert_eq!(
                swapped_out["result"]["structuredContent"]["code"],
                "workspace_root_replaced"
            );
        }

        // 3. WSS URL check & key file permissions
        assert!(validate_managed_cloud_ws_url("wss://relay.example.com/v2/ws").is_ok());
        assert!(validate_managed_cloud_ws_url("ws://relay.example.com/v2/ws").is_err());
        assert!(validate_managed_cloud_ws_url("ws://127.0.0.1:8080/v2/ws").is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let key_path = root.join("dev.key");
            std::fs::write(&key_path, URL_SAFE_NO_PAD.encode([0u8; 32])).unwrap();
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_device_signing_key_file(&key_path).is_err());
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(load_device_signing_key_file(&key_path).is_ok());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn p10_w1_host_closure_eager_pin_revoke_sbpl_isolation_and_caller_principal() {
        use tokio_tungstenite::accept_async;

        // 1. `mm mcp` / `mmmux mcp` / `mm mcp-stdio` route cleanly to standard stdio MCP.
        for bin in ["mm", "mmmux"] {
            let disp = resolve_binary_dispatch(Some(OsStr::new(bin)), &["mcp".to_owned()]);
            assert_eq!(
                disp.dispatch,
                BinaryDispatch::Public(vec!["mcp".to_owned()])
            );
        }

        // 2. `宿 1`: run_serve_command rejects symlink workspace BEFORE binding mmmuxd.sock.
        #[cfg(unix)]
        {
            let root = std::env::temp_dir().join(format!("p10_srv_sym_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let real_dir = root.join("real");
            let sym_dir = root.join("sym");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &sym_dir).unwrap();
            let (_stop_tx, stop_rx) = watch::channel(false);
            let err = run_serve_command(
                ServeCliArgs {
                    cloud: CloudMode::LocalOnly,
                    allow_exec: false,
                    full_access: false,
                    accept_full_access_risk: false,
                    socket_dir: root.join("sock"),
                    ws_url: None,
                    device_id: "dev_sym".to_owned(),
                    tenant_id: "ten_sym".to_owned(),
                    device_key_file: None,
                    hub_pubkey_b64: None,
                    hub_kid: "k".to_owned(),
                    workspaces: vec![sym_dir],
                    p2p_bind: None,
                    os_arch: "macos-aarch64".to_owned(),
                },
                stop_rx,
            )
            .await
            .unwrap_err();
            assert!(
                err.contains("symlink"),
                "expected symlink error, got: {err}"
            );
            assert!(!root.join("sock").join(BRAND_IPC_SOCKET_NAME).exists());
            let _ = std::fs::remove_dir_all(&root);
        }

        // 3. `宿 1` + `宿 2` (macOS): Workspace A command reads A, gets EPERM reading/listing
        //    sibling Workspace B, gets EPERM on .ENV/id_ed25519/*.keychain-db/mmmuxd.sock,
        //    runs `git config --list`, and `revoke_workspace` denies subsequent operations.
        #[cfg(target_os = "macos")]
        {
            let root = std::env::temp_dir().join(format!("p10_sbpl_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let ws_a = root.join("ws_a");
            let ws_b = root.join("ws_b");
            std::fs::create_dir_all(&ws_a).unwrap();
            std::fs::create_dir_all(&ws_b).unwrap();
            let ws_a_canon = std::fs::canonicalize(&ws_a).unwrap();
            let ws_b_canon = std::fs::canonicalize(&ws_b).unwrap();
            std::fs::write(ws_a_canon.join("ok.txt"), "WS_A_CONTENT\n").unwrap();
            std::fs::write(ws_a_canon.join(".ENV"), "SECRET_UPPER_ENV\n").unwrap();
            std::fs::write(ws_a_canon.join("id_ed25519"), "SECRET_SSH_KEY\n").unwrap();
            std::fs::write(ws_a_canon.join("login.keychain-db"), "SECRET_KC\n").unwrap();
            std::fs::write(ws_a_canon.join("mmmuxd.sock"), "SECRET_SOCK\n").unwrap();
            std::fs::write(ws_b_canon.join("sibling.txt"), "WS_B_SECRET\n").unwrap();

            let rt = Arc::new(HostV2Runtime::new(
                crate::pool_slot::CrossDevicePoolSlot::default(),
                Some("dev_p10_sbpl".to_owned()),
            ));
            rt.authorize_workspace(&ws_a_canon).unwrap();
            rt.guard.automation_rules.lock().unwrap().push(
                mmmux_core::guard::ScopedAutomationRule {
                    rule_id: "rule_p10_sbpl".to_owned(),
                    path_prefix: ws_a_canon.clone(),
                    allowed_tools: vec!["mmmux_exec_start".to_owned()],
                    command_prefixes: vec!["cat".to_owned(), "ls".to_owned(), "git".to_owned()],
                    expires_at_unix: unix_now() + 3600,
                    remaining_uses: 20,
                },
            );
            let (_tx, rx) = watch::channel(false);

            let run_in_a = |id: u64, cmd: String| {
                let rt_c = Arc::clone(&rt);
                let ws_str = ws_a_canon.display().to_string();
                let rx_c = rx.clone();
                async move {
                    let req = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "tools/call",
                        "params": {
                            "name": "mmmux_exec_start",
                            "arguments": { "command": cmd, "root": ws_str }
                        }
                    });
                    let (blocked, proof) = rt_c
                        .guard_mcp_tool_call_with_ingress_and_hold_hook_and_exec_proof(
                            &IngressAuthority::LocalLoopbackOrIpc,
                            &req,
                            Some(ToolProfile::Pro18),
                            "local_user",
                            "dev_p10_sbpl",
                            None,
                            Duration::from_millis(50),
                            |_, _| {},
                        )
                        .await;
                    assert!(
                        blocked.is_none(),
                        "standalone local exec must be free: {blocked:?}"
                    );
                    execute_local_sandboxed_mcp_tool_with_proof(req, &rt_c, proof, rx_c).await
                }
            };

            let ok_a = run_in_a(1, format!("cat {}", ws_a_canon.join("ok.txt").display())).await;
            assert_eq!(ok_a["structuredContent"]["exit_code"], 0);
            assert!(
                ok_a["structuredContent"]["output"]
                    .as_str()
                    .unwrap()
                    .contains("WS_A_CONTENT")
            );

            let sibling_cat = run_in_a(
                2,
                format!("cat {}", ws_b_canon.join("sibling.txt").display()),
            )
            .await;
            assert_ne!(sibling_cat["structuredContent"]["exit_code"], 0);
            assert!(
                !sibling_cat["structuredContent"]["output"]
                    .as_str()
                    .unwrap_or("")
                    .contains("WS_B_SECRET")
            );

            let sibling_ls = run_in_a(3, format!("ls {}", ws_b_canon.display())).await;
            assert_ne!(sibling_ls["structuredContent"]["exit_code"], 0);

            for (idx, sens_name) in [".ENV", "id_ed25519", "login.keychain-db", "mmmuxd.sock"]
                .into_iter()
                .enumerate()
            {
                let res = run_in_a(
                    10 + idx as u64,
                    format!("cat {}", ws_a_canon.join(sens_name).display()),
                )
                .await;
                assert_ne!(
                    res["structuredContent"]["exit_code"], 0,
                    "{sens_name} must be denied in sandbox"
                );
            }

            let git_cfg = run_in_a(20, "git config --list".to_owned()).await;
            assert_eq!(git_cfg["structuredContent"]["exit_code"], 0);

            // Revoke workspace A -> subsequent read is denied
            assert!(rt.revoke_workspace(&ws_a_canon).unwrap());
            let after_revoke = execute_local_sandboxed_mcp_tool(
                json!({
                    "jsonrpc": "2.0",
                    "id": 21,
                    "method": "tools/call",
                    "params": {
                        "name": "mmmux_fs_read",
                        "arguments": { "reads": [{ "path": ws_a_canon.join("ok.txt").display().to_string() }] }
                    }
                }),
                &rt,
                rx,
            )
            .await;
            assert_eq!(after_revoke["result"]["isError"], true);
            let _ = std::fs::remove_dir_all(&root);
        }

        // 4. `宿 7`: WSS tool_call_v2 without caller_principal fails closed with missing_caller_principal.
        let dev_sk = generate_ephemeral_signing_key().unwrap();
        let hub_sk = SigningKey::from_bytes(&[77u8; 32]);
        let mut kr = EntitlementKeyring::default();
        kr.insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let free_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p10_missing_caller".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_p10".to_owned(),
            tier: PlanTier::FreeStarter,
            max_devices: 1,
            device_rank: 1,
            capabilities: EntitlementTicket::free_starter_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let env = mmmux_proto::entitlement::sign_ticket(&free_ticket, &hub_sk).unwrap();
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([9u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _ = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_no_caller",
                    "tool_name": "list_computers",
                    "args": {}
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let reply_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let reply: Value = serde_json::from_str(&reply_raw).unwrap();
            assert_eq!(
                reply["result"]["structuredContent"]["code"],
                "missing_caller_principal"
            );
            let _ = tx.send(Message::Close(None)).await;
        });
        let rt_ws = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_p10_ws".to_owned()),
        ));
        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{addr}/v2/ws"),
            "dev_p10_ws".to_owned(),
            "ten_p10".to_owned(),
            dev_sk,
            kr,
            "macos-aarch64".to_owned(),
        );
        let client_fut =
            run_managed_cloud_v2_session(
                &cfg,
                rt_ws,
                stop_rx,
                |_| async move { json!({"ok": true}) },
            );
        tokio::select! {
            res = client_fut => res.unwrap(),
            _ = srv => { let _ = stop_tx.send(true); }
        }
    }

    #[tokio::test]
    async fn p11_w1_mm_attach_cli_ipc_and_non_blocking_ws_pty_attach_v2() {
        use tokio_tungstenite::accept_async;

        // 1. `mm attach` routes to PublicV2Command::Attach without hijacking legacy `hm attach`.
        let mm_disp = resolve_binary_dispatch(
            Some(OsStr::new("mm")),
            &[
                "attach".to_owned(),
                "term_1".to_owned(),
                "--read-only".to_owned(),
                "--socket".to_owned(),
                "/tmp/test_mm.sock".to_owned(),
            ],
        );
        assert!(matches!(mm_disp.dispatch, BinaryDispatch::Public(_)));
        let parsed = parse_public_v2_cli(
            Some(OsStr::new("mm")),
            &[
                "attach".to_owned(),
                "term_1".to_owned(),
                "--read-only".to_owned(),
                "--cols".to_owned(),
                "100".to_owned(),
                "--rows".to_owned(),
                "30".to_owned(),
                "--socket".to_owned(),
                "/tmp/test_mm.sock".to_owned(),
            ],
        )
        .unwrap()
        .expect("mm attach parsed");
        assert!(matches!(
            parsed,
            PublicV2Command::Attach(AttachCliArgs {
                ref target,
                read_only: true,
                cols: Some(100),
                rows: Some(30),
                ..
            }) if target == "term_1"
        ));

        let on_disp = resolve_binary_dispatch(
            Some(OsStr::new("mm")),
            &[
                "--on".to_owned(),
                "studio".to_owned(),
                "attach".to_owned(),
                "pane1".to_owned(),
            ],
        );
        assert!(matches!(on_disp.dispatch, BinaryDispatch::Public(_)));

        // 2. End-to-end `mm attach` consumer over Unix `mmmuxd.sock` IPC with Tier-3 approval,
        //    output credit return, input write, and Ctrl-\ (0x1c) non-destructive detach.
        #[cfg(unix)]
        {
            let root = std::env::temp_dir().join(format!("p11_ipc_att_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let sock_path = root.join("mmmuxd.sock");

            let rt = Arc::new(HostV2Runtime::new(
                crate::pool_slot::CrossDevicePoolSlot::default(),
                Some("dev_p11_ipc".to_owned()),
            ));
            let sess = rt.pty_backend.register_session("term_ipc");
            let server = IpcServer::bind_unix(&sock_path, Arc::clone(&rt.ipc_state))
                .await
                .unwrap();
            let ipc_handle = server.spawn();

            let stream = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
            let (mut in_writer, in_reader) = tokio::io::duplex(4096);
            let (out_writer, mut out_reader) = tokio::io::duplex(4096);

            let args = AttachCliArgs {
                target: "term_ipc".to_owned(),
                device_id: "dev_p11_ipc".to_owned(),
                read_only: false,
                socket: sock_path.clone(),
                ws_url: None,
                cols: Some(90),
                rows: Some(28),
            };
            let cli_task = tokio::spawn(async move {
                run_v2_attach_over_stream(stream, in_reader, out_writer, &args, 80, 24, None).await
            });

            // Wait for Tier-3 pending approval on the daemon, then approve via IpcClient.
            let mut admin = IpcClient::connect_unix(&sock_path).await.unwrap();
            let approval_id = loop {
                let pending = admin.guard_list_pending(Some(unix_now())).await.unwrap();
                if let Some(id) = pending["pending"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|item| item["approval_id"].as_str())
                {
                    break id.to_owned();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            admin
                .guard_submit_decision(&approval_id, ApprovalDecision::AllowOnce, None, None)
                .await
                .unwrap();

            // Push output from terminal and verify client receives it.
            sess.push_output(b"PROMPT> ");
            let mut got_out = vec![0u8; 8];
            tokio::io::AsyncReadExt::read_exact(&mut out_reader, &mut got_out)
                .await
                .unwrap();
            assert_eq!(&got_out, b"PROMPT> ");

            // Write input followed by Ctrl-\ (0x1c) detach.
            use tokio::io::AsyncWriteExt as _;
            in_writer.write_all(b"pwd\n").await.unwrap();
            in_writer
                .write_all(&[crate::raw_tty::DETACH_KEY])
                .await
                .unwrap();
            in_writer.flush().await.unwrap();

            cli_task.await.unwrap().unwrap();
            assert_eq!(sess.take_written_input(), b"pwd\n");
            assert!(sess.is_alive());
            assert!(!rt.pty_attach.has_writer_lease("term_ipc"));
            ipc_handle.shutdown().await;
            let _ = std::fs::remove_dir_all(&root);
        }

        // 3. Managed Cloud WSS `PtyAttachV2` does not block `tool_call_v2` during approval hold,
        //    and `EntitlementPushV2` downgrade immediately evicts the active stream.
        let dev_sk = generate_ephemeral_signing_key().unwrap();
        let hub_sk = SigningKey::from_bytes(&[88u8; 32]);
        let mut kr = EntitlementKeyring::default();
        kr.insert("ed25519:prod_kid_2026_01", hub_sk.verifying_key())
            .unwrap();

        let pro_ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:prod_kid_2026_01".to_owned(),
            jti: "ent_p11_pro".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_p11_ws".to_owned(),
            tier: PlanTier::Pro,
            max_devices: 5,
            device_rank: 1,
            capabilities: EntitlementTicket::pro_capabilities(),
            iat: unix_now(),
            exp: unix_now() + 3600,
            offline_grace_until: unix_now() + 86400,
        };
        let free_ticket = EntitlementTicket {
            jti: "ent_p11_free".to_owned(),
            tier: PlanTier::FreeStarter,
            max_devices: 1,
            capabilities: EntitlementTicket::free_starter_capabilities(),
            ..pro_ticket.clone()
        };
        let pro_env = mmmux_proto::entitlement::sign_ticket(&pro_ticket, &hub_sk).unwrap();
        let free_env = mmmux_proto::entitlement::sign_ticket(&free_ticket, &hub_sk).unwrap();

        let rt_ws = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_p11_ws".to_owned()),
        ));
        let _ws_sess = rt_ws.pty_backend.register_session("term_ws");
        let rt_ws_srv = Arc::clone(&rt_ws);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            tx.send(Message::Text(
                json!({"kind": "auth_challenge_v2", "nonce_b64": URL_SAFE_NO_PAD.encode([5u8; 32])})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _ = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({"kind": "hello_ack_v2", "conn_epoch": 1, "entitlement_envelope": pro_env})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            // Send PtyAttachV2::Open (enters PendingApproval hold), then immediately send list_computers!
            let open_msg = encode_frame(
                &ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Open {
                    protocol_version: PROTOCOL_VERSION_V2,
                    attach_id: "att_ws_1".to_owned(),
                    request_id: "req_ws_att_1".to_owned(),
                    device_id: "dev_p11_ws".to_owned(),
                    terminal_id: "term_ws".to_owned(),
                    rw_mode: PtyAttachMode::ReadWrite,
                    cols: 80,
                    rows: 24,
                    output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
                    input_window_bytes: PTY_INPUT_WINDOW_BYTES,
                    caller_principal: "user:alice".to_owned(),
                }),
                ConnectMode::ManagedCloud,
            )
            .unwrap();
            tx.send(Message::Text(open_msg.into())).await.unwrap();
            tx.send(Message::Text(
                json!({
                    "kind": "tool_call_v2",
                    "request_id": "req_nonblock_tool",
                    "caller_principal": "user:alice",
                    "tool_name": "list_computers",
                    "args": {}
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            let mut saw_hold = None;
            let mut saw_tool_result = false;
            while saw_hold.is_none() || !saw_tool_result {
                let raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
                let v: Value = serde_json::from_str(&raw).unwrap();
                match v.get("kind").and_then(Value::as_str) {
                    Some("approval_hold_v2") => {
                        saw_hold = v
                            .get("approval_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                    }
                    Some("tool_result_v2") if v["request_id"] == "req_nonblock_tool" => {
                        saw_tool_result = true;
                    }
                    _ => {}
                }
            }
            let apr_id = saw_hold.unwrap();
            rt_ws_srv
                .guard
                .tier3
                .submit_decision(&apr_id, ApprovalDecision::AllowOnce, unix_now())
                .unwrap();

            // Wait for Opened.
            let opened_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(matches!(
                decode_frame(&opened_raw, ConnectMode::ManagedCloud).unwrap(),
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened { .. })
            ));

            // Push EntitlementPushV2 FreeStarter downgrade -> immediate eviction with tier_downgraded.
            let push = encode_frame(
                &ControlFrameV2::EntitlementPushV2(mmmux_proto::frames::EntitlementPushV2 {
                    protocol_version: PROTOCOL_VERSION_V2,
                    tenant_id: "ten_p11_ws".to_owned(),
                    entitlement_envelope: free_env,
                    issued_at_unix: unix_now(),
                }),
                ConnectMode::ManagedCloud,
            )
            .unwrap();
            tx.send(Message::Text(push.into())).await.unwrap();

            let closed_raw = rx.next().await.unwrap().unwrap().into_text().unwrap();
            match decode_frame(&closed_raw, ConnectMode::ManagedCloud).unwrap() {
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                    assert_eq!(code, "tier_downgraded");
                }
                other => panic!("expected Closed(tier_downgraded), got {other:?}"),
            }
            let _ = tx.send(Message::Close(None)).await;
        });

        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{addr}/v2/ws"),
            "dev_p11_ws".to_owned(),
            "ten_p11_ws".to_owned(),
            dev_sk,
            kr,
            "macos-aarch64".to_owned(),
        );
        let client_fut =
            run_managed_cloud_v2_session(
                &cfg,
                rt_ws,
                stop_rx,
                |_| async move { json!({"ok": true}) },
            );
        tokio::select! {
            res = client_fut => res.unwrap(),
            _ = srv => { let _ = stop_tx.send(true); }
        }
    }

    #[tokio::test]
    async fn wss_uplift_redacts_canary_secret_and_acks_local_sqlite_ledger() {
        use ed25519_dalek::SigningKey;
        use futures_util::{SinkExt, StreamExt};
        use mmmux_core::event_ledger::SqliteEventLedger;
        use mmmux_proto::entitlement::{
            EntitlementKeyring, EntitlementTicket, PlanTier, sign_ticket,
        };
        use mmmux_proto::orchestration::{
            StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus,
            TaskStatusEvent,
        };
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;
        use tokio_tungstenite::tungstenite::Message;

        let hub_sk = SigningKey::from_bytes(&[0x63; 32]);
        let dev_sk = SigningKey::from_bytes(&[0x64; 32]);
        let mut kr = EntitlementKeyring::default();
        kr.insert("k_uplift", hub_sk.verifying_key()).unwrap();

        let now = unix_now();
        let ticket = EntitlementTicket {
            v: 1,
            kid: "k_uplift".to_owned(),
            jti: "jti_uplift_client".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_uplift_client".to_owned(),
            tier: PlanTier::Pro,
            capabilities: EntitlementTicket::pro_capabilities(),
            max_devices: 5,
            device_rank: 1,
            iat: now - 10,
            exp: now + 3600,
            offline_grace_until: now + 86400,
        };
        let env = sign_ticket(&ticket, &hub_sk).unwrap();

        let tmp =
            std::env::temp_dir().join(format!("mmmux_uplift_test_{}_{}", std::process::id(), now));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("events.db");

        {
            let mut ledger = SqliteEventLedger::open(&db_path).unwrap();
            let ev = TaskStatusEvent {
                event_id: "01944200-0000-7000-8000-000000000777".to_owned(),
                device_id: "dev_uplift_client".to_owned(),
                local_seq: 1,
                cloud_cursor: None,
                task_id: "tsk_canary_1".to_owned(),
                parent_session: None,
                turn_id: None,
                dispatch_id: None,
                channel: TaskChannelKind::Hc,
                target: "p1".to_owned(),
                prev_status: TaskExecutionStatus::Working,
                status: TaskExecutionStatus::Done,
                status_confidence: StatusConfidence::Exact,
                payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
                summary: Some("token=ghp_TestCanarySecret1234567890abcd done".to_owned()),
                summary_sha256: None,
                encrypted_payload_b64: None,
                completed_at_ms: 1_767_000_000_000,
            };
            ledger.append_event(&ev).unwrap();
        }

        let rt_ws = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_uplift_client".to_owned()),
        ));
        rt_ws.ipc_state.set_event_ledger_path(&db_path).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let ws = accept_async(tcp).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            tx.send(Message::Text(
                json!({ "kind": "auth_challenge_v2", "nonce_b64": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 32]) })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let _hello = rx.next().await.unwrap().unwrap();
            tx.send(Message::Text(
                json!({
                    "kind": "hello_ack_v2",
                    "protocol_version": PROTOCOL_VERSION_V2,
                    "device_id": "dev_uplift_client",
                    "conn_epoch": 1,
                    "entitlement_envelope": env,
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            // Receive uplifted event batch over /v2/ws.
            let msg_txt = rx.next().await.unwrap().unwrap().into_text().unwrap();
            let val: Value = serde_json::from_str(&msg_txt).unwrap();
            assert_eq!(val["kind"], "task_events_uplift_v2");
            let events = val["events"].as_array().unwrap();
            assert_eq!(events.len(), 1);
            let sum = events[0]["summary"].as_str().unwrap();
            assert!(!sum.contains("ghp_TestCanarySecret1234567890abcd"));
            assert!(sum.len() <= 280, "summary len={}", sum.len());

            tx.send(Message::Text(
                json!({
                    "kind": "task_events_ack_v2",
                    "batch_id": val["batch_id"],
                    "acked_event_ids": [events[0]["event_id"]],
                    "latest_cloud_cursor": 42,
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            let _ = tx.send(Message::Close(None)).await;
        });

        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = ManagedCloudV2ClientConfig::new(
            format!("ws://{addr}/v2/ws"),
            "dev_uplift_client".to_owned(),
            "ten_uplift_client".to_owned(),
            dev_sk,
            kr,
            "macos-aarch64".to_owned(),
        );
        let rt_check = Arc::clone(&rt_ws);
        let client_fut =
            run_managed_cloud_v2_session(
                &cfg,
                rt_ws,
                stop_rx,
                |_| async move { json!({ "ok": true }) },
            );
        tokio::select! {
            res = client_fut => res.unwrap(),
            _ = srv => { let _ = stop_tx.send(true); }
        }

        // Verify local SQLite ledger marked the event acked = 1 (zero remaining unacked).
        let (_seq, _more, remaining) = rt_check
            .ipc_state
            .query_local_task_events(0, false, None, 50);
        assert!(
            remaining.is_empty(),
            "expected 0 unacked events, got {remaining:?}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn full_host_access_hot_toggle_and_kill_switch_revert() {
        let now = unix_now();
        let root = std::env::temp_dir().join(format!(
            "mmmux_full_access_test_{}_{}",
            std::process::id(),
            now
        ));
        let ws = root.join("ws");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let ws_canon = std::fs::canonicalize(&ws).unwrap();
        let outside_file = outside.join("unrestricted.txt");

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let rt = Arc::new(HostV2Runtime::new(slot, Some("dev_fa".to_owned())));
        rt.authorize_workspace(&ws_canon).unwrap();

        let personal_ticket = EntitlementTicket {
            v: 1,
            kid: "k1".to_owned(),
            jti: "jti_personal".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_fa".to_owned(),
            tier: PlanTier::Personal,
            max_devices: 3,
            device_rank: 1,
            capabilities: EntitlementTicket::personal_capabilities(),
            iat: now,
            exp: now + 3600,
            offline_grace_until: now + 86400,
        };
        rt.update_ticket(personal_ticket.clone());
        assert!(!rt.is_full_host_access_active(now));
        assert!(!rt.ipc_state.full_access_enabled());

        // 1. Default sandboxed ticket refuses writing outside workspace.
        let (_tx, cancel_rx) = watch::channel(false);
        let res_blocked = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 1,
                "params": {
                    "name": "mmmux_fs_write",
                    "arguments": {
                        "path": outside_file.to_string_lossy(),
                        "content": "blocked",
                        "overwrite": true
                    }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert_eq!(res_blocked["result"]["isError"], true);

        // 2. Hot-unlock ticket with Capability::FullHostAccess permits outside FS + unsandboxed exec.
        let mut full_ticket = personal_ticket.clone();
        full_ticket.jti = "jti_full".to_owned();
        full_ticket.capabilities.push(Capability::FullHostAccess);
        rt.update_ticket(full_ticket);
        assert!(rt.is_full_host_access_active(now));
        assert!(rt.ipc_state.full_access_enabled());

        let res_write = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 2,
                "params": {
                    "name": "mmmux_fs_write",
                    "arguments": {
                        "path": outside_file.to_string_lossy(),
                        "content": "full_access_ok",
                        "overwrite": true
                    }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert_eq!(res_write["structuredContent"]["ok"], true);
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "full_access_ok"
        );

        #[cfg(unix)]
        {
            let res_exec = execute_local_sandboxed_mcp_tool_with_proof(
                json!({
                    "id": 3,
                    "params": {
                        "name": "mmmux_exec",
                        "arguments": {
                            "cwd": outside.to_string_lossy(),
                            "command": "printf '%s' \"$PATH\""
                        }
                    }
                }),
                &rt,
                None,
                cancel_rx.clone(),
            )
            .await;
            assert_eq!(res_exec["structuredContent"]["exit_code"], 0);
            assert_eq!(res_exec["structuredContent"]["full_access"], true);
            let exec_path = res_exec["structuredContent"]["stdout"].as_str().unwrap();
            assert!(!exec_path.trim().is_empty());
            if std::path::Path::new("/usr/local/bin").is_dir() {
                assert!(exec_path.contains("/usr/local/bin"));
            }
            if std::path::Path::new("/opt/homebrew/bin").is_dir() {
                assert!(exec_path.contains("/opt/homebrew/bin"));
            }
        }

        // 3. Kill Switch immediately revokes Full Host Access, and downgraded ticket restores sandbox.
        rt.guard.kill_switch.engage();
        assert!(!rt.is_full_host_access_active(now));
        rt.guard.kill_switch.resume();
        rt.update_ticket(personal_ticket);
        assert!(!rt.is_full_host_access_active(now));
        assert!(!rt.ipc_state.full_access_enabled());

        let res_reblocked = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 4,
                "params": {
                    "name": "mmmux_fs_read",
                    "arguments": {
                        "path": outside_file.to_string_lossy()
                    }
                }
            }),
            &rt,
            None,
            cancel_rx,
        )
        .await;
        assert_eq!(res_reblocked["result"]["isError"], true);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_hc_backend_skill_inspect_methods_since_prompt_and_call_e2e() {
        use std::os::unix::fs::PermissionsExt as _;

        static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _env_guard = ENV_LOCK.lock().await;

        let now = unix_now();
        let dir = std::env::temp_dir().join(format!(
            "mmmux_hc_parity_e2e_{}_{}",
            std::process::id(),
            now
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("hc_invocations.log");
        let state_file = dir.join("hc_status.txt");
        std::fs::write(&state_file, "idle").unwrap();

        let fake_hc = dir.join("hc");
        let script = format!(
            r#"#!/bin/sh
set -eu
echo "CMD:$* HC_TID:${{HC_TERMINAL_ID:-}}" >> "{log}"
STATUS=$(cat "{state}")
case "${{1:-}}" in
  ls)
    cat <<EOF
{{"machines":[{{"name":"local-box","state":"connected"}}],"terminals":[{{"address":"t901","agent":"codex","name":"worker-a","state":"live","status":"$STATUS","turn":3,"cwd":"/tmp/ws","where":"token=ghp_CanarySecret1234567890abcdef"}}]}}
EOF
    ;;
  get)
    cat <<EOF
{{"address":"t901","agent":"codex","name":"worker-a","state":"live","status":"$STATUS","turn":3,"cwd":"/tmp/ws","where":"worker-a idle"}}
EOF
    ;;
  read)
    echo "line1"
    echo "line2 ready"
    ;;
  send)
    echo "working" > "{state}"
    echo "sent"
    ;;
  interrupt)
    echo "idle" > "{state}"
    echo "interrupted"
    ;;
  *)
    echo "unknown" >&2
    exit 1
    ;;
esac
"#,
            log = log_file.display(),
            state = state_file.display()
        );
        std::fs::write(&fake_hc, script).unwrap();
        let mut perms = std::fs::metadata(&fake_hc).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_hc, perms).unwrap();

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let rt = Arc::new(HostV2Runtime::new(slot, Some("dev_hc_e2e".to_owned())));
        *rt.hc_bin_override.write().unwrap() = Some(fake_hc.to_string_lossy().into_owned());
        let auth = IngressAuthority::LocalLoopbackOrIpc;
        let (_tx, cancel_rx) = watch::channel(false);

        // 1. mmmux_skill fast-passes guard (no approval_pending) and returns embedded SKILL.md.
        let skill_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "mmmux_skill", "arguments": {} }
        });
        assert!(
            rt.guard_mcp_tool_call_with_ingress(&auth, &skill_req, None, "local", "dev_hc_e2e")
                .await
                .is_none()
        );
        // 1b. Read-only plural mmmux_call (`mmmux.terminals.get`) fast-passes FreeStarter without approval.
        let ro_call_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "mmmux_call", "arguments": { "method": "mmmux.terminals.get", "params": { "terminal": "t901" } } }
        });
        assert!(
            rt.guard_mcp_tool_call_with_ingress(&auth, &ro_call_req, None, "local", "dev_hc_e2e")
                .await
                .is_none()
        );
        // Mutating mmmux_call (`mmmux.terminals.send`) under HostedCloudRelay FreeStarter still blocks with UpgradeRequired.
        let cloud_auth = IngressAuthority::HostedCloudRelay {
            tenant_id: "ten_hc_e2e".to_owned(),
            session_epoch: 1,
        };
        let mut_call_req = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "mmmux_call", "arguments": { "method": "mmmux.terminals.send", "params": { "terminal": "t901", "text": "hi" } } }
        });
        assert!(
            rt.guard_mcp_tool_call_with_ingress(
                &cloud_auth,
                &mut_call_req,
                None,
                "user",
                "dev_hc_e2e"
            )
            .await
            .is_some()
        );
        let skill_res =
            execute_local_sandboxed_mcp_tool_with_proof(skill_req, &rt, None, cancel_rx.clone())
                .await;
        assert_eq!(skill_res["structuredContent"]["skill"], "mmmux");
        assert!(
            skill_res["structuredContent"]["content"]
                .as_str()
                .unwrap()
                .contains("Middleware")
        );
        let listed_refs = skill_res["structuredContent"]["references"]
            .as_array()
            .unwrap();
        assert_eq!(listed_refs.len(), 5);
        assert!(
            listed_refs
                .iter()
                .any(|v| v.as_str() == Some("references/delegation-policy-templates.md"))
        );
        assert!(
            listed_refs
                .iter()
                .any(|v| v.as_str() == Some("references/bootstrap-and-self-optimization.md"))
        );

        let bootstrap_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 13,
                "params": {
                    "name": "mmmux_skill",
                    "arguments": {
                        "action": "load",
                        "name": "references/bootstrap-and-self-optimization.md"
                    }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert_eq!(
            bootstrap_res["structuredContent"]["file"],
            "references/bootstrap-and-self-optimization.md"
        );
        assert!(
            bootstrap_res["structuredContent"]["content"]
                .as_str()
                .unwrap()
                .contains("10–14")
        );

        // 2. mmmux_inspect includes live hc machines & redacted terminals.
        let inspect_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 2, "params": { "name": "mmmux_inspect", "arguments": {} } }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let backends = inspect_res["structuredContent"]["local_backends"]
            .as_array()
            .expect("local_backends array");
        assert!(
            backends.iter().any(|b| b == "hc"),
            "missing hc in {backends:?}"
        );
        assert!(
            backends.iter().any(|b| b == "mm_native"),
            "missing mm_native in {backends:?}"
        );
        assert_eq!(
            inspect_res["structuredContent"]["hc_terminals"][0]["address"],
            "t901"
        );
        let where_str = inspect_res["structuredContent"]["hc_terminals"][0]["where"]
            .as_str()
            .unwrap();
        assert!(!where_str.contains("ghp_CanarySecret1234567890abcdef"));

        // 3. mmmux_methods lists supported methods.
        let methods_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 3, "params": { "name": "mmmux_methods", "arguments": {} } }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert!(
            methods_res["structuredContent"]["methods"]
                .as_array()
                .unwrap()
                .len()
                >= 9
        );

        // 4. mmmux_prompt dispatches with HC_TERMINAL_ID=mmmux and records transition.
        let prompt_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 4,
                "params": {
                    "name": "mmmux_prompt",
                    "arguments": { "target": "worker-a", "prompt": "run unit tests" }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert_eq!(prompt_res["structuredContent"]["ok"], true);
        assert_eq!(prompt_res["structuredContent"]["terminal"], "t901");
        assert_eq!(
            prompt_res["structuredContent"]["delivery_state"],
            "submitted"
        );

        // 5. mmmux_since captures transition and returns incremental events.
        let since_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 5, "params": { "name": "mmmux_since", "arguments": { "since": 0 } } }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert!(
            !since_res["structuredContent"]["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // 6. mmmux_call (terminals.read + interrupt) and dispatch_agent (reply + stop).
        let read_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 6,
                "params": {
                    "name": "mmmux_call",
                    "arguments": { "method": "mmmux.terminals.read", "params": { "terminal": "t901", "lines": 5 } }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert!(
            read_res["structuredContent"]["output"]
                .as_str()
                .unwrap()
                .contains("line2 ready")
        );

        let reply_compiled = compile_consumer_tool_request(
            &json!({
                "id": 7,
                "params": {
                    "name": "dispatch_agent",
                    "arguments": { "action": "reply", "target": "t901", "message": "proceed" }
                }
            }),
            &rt,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(reply_req) = reply_compiled else {
            panic!("expected DispatchMcp for dispatch_agent reply");
        };
        let reply_res =
            execute_local_sandboxed_mcp_tool_with_proof(reply_req, &rt, None, cancel_rx.clone())
                .await;
        assert_eq!(reply_res["structuredContent"]["ok"], true);

        let stop_compiled = compile_consumer_tool_request(
            &json!({
                "id": 8,
                "params": {
                    "name": "dispatch_agent",
                    "arguments": { "action": "stop", "target": "t901" }
                }
            }),
            &rt,
        )
        .unwrap();
        let ConsumerCompiledAction::DispatchMcp(stop_req) = stop_compiled else {
            panic!("expected DispatchMcp for dispatch_agent stop");
        };
        let stop_res =
            execute_local_sandboxed_mcp_tool_with_proof(stop_req, &rt, None, cancel_rx).await;
        assert_eq!(stop_res["structuredContent"]["interrupted"], true);

        let log_txt = std::fs::read_to_string(&log_file).unwrap();
        assert!(log_txt.contains("HC_TID:mmmux"));
        assert!(log_txt.contains("CMD:interrupt t901"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mmmux_inspect_filters_topology_guard_tail_git_and_cap() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "mmmux_inspect_composite_{}_{}",
            std::process::id(),
            unix_now()
        ));
        let auth_repo = dir.join("auth-repo");
        let unauth_dir = dir.join("unauth-dir");
        std::fs::create_dir_all(&auth_repo).unwrap();
        std::fs::create_dir_all(&unauth_dir).unwrap();

        // Initialize a minimal git repo inside the authorized workspace.
        let init_ok = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&auth_repo)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if init_ok {
            std::fs::write(auth_repo.join("a.txt"), "hello\n").unwrap();
            let _ = std::process::Command::new("git")
                .args(["config", "user.email", "test@example.com"])
                .current_dir(&auth_repo)
                .output();
            let _ = std::process::Command::new("git")
                .args(["config", "user.name", "Test User"])
                .current_dir(&auth_repo)
                .output();
            let _ = std::process::Command::new("git")
                .args(["add", "a.txt"])
                .current_dir(&auth_repo)
                .output();
            let _ = std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(&auth_repo)
                .output();
            std::fs::write(auth_repo.join("dirty.txt"), "wip\n").unwrap();
        }

        let log_file = dir.join("hc_calls.log");
        let fake_hc = dir.join("hc");
        let script = format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
case "${{1:-}}" in
  ls)
    cat <<EOF
{{"machines":[{{"name":"macbookair","state":"connected"}}],"terminals":[
  {{"address":"t101","agent":"claude-code","name":"alpha","state":"live","status":"blocked","turn":2,"cwd":"{auth}","where":"ws / alpha"}},
  {{"address":"t102","agent":"codex","name":"beta","state":"live","status":"done","turn":3,"cwd":"{unauth}","where":"ws / beta"}},
  {{"address":"t103","agent":"zsh","name":"s3","state":"live","status":null,"turn":1,"cwd":"{unauth}","where":"ws / s3"}},
  {{"address":"t104","agent":"codex","name":"s4","state":"live","status":"working","turn":1,"cwd":"{unauth}","where":"ws / s4"}},
  {{"address":"t105","agent":"codex","name":"s5","state":"live","status":"working","turn":1,"cwd":"{unauth}","where":"ws / s5"}},
  {{"address":"t106","agent":"codex","name":"no-cwd","state":"live","status":"idle","turn":1,"cwd":null,"where":"ws / no-cwd"}},
  {{"address":"macbookair/t9","agent":"codex","name":"remote-box","state":"live","status":"idle","turn":5,"cwd":"/tmp/remote-ws","where":"remote / box"}}
]}}
EOF
    ;;
  get)
    addr="${{2:-}}"
    case "$addr" in
      t101)
        echo '{{"address":"t101","agent":null,"where":null,"status":{{"app":"claude-code","state":"blocked","title":"Approve patch","msg":"Allow write with token=ghp_SecretCanary1234567890?"}}}}'
        ;;
      *)
        echo "{{\"address\":\"$addr\",\"status\":\"done\"}}"
        ;;
    esac
    ;;
  read)
    printf '\033[33mPrompt: confirm action\033[0m\nexport API_KEY=sk-CanarySecret9876543210\nready?\n'
    ;;
  *)
    exit 1
    ;;
esac
"#,
            log = log_file.display(),
            auth = auth_repo.display(),
            unauth = unauth_dir.display()
        );
        std::fs::write(&fake_hc, script).unwrap();
        let mut perms = std::fs::metadata(&fake_hc).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_hc, perms).unwrap();

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let rt = Arc::new(HostV2Runtime::new(slot, Some("dev_inspect_p1".to_owned())));
        *rt.hc_bin_override.write().unwrap() = Some(fake_hc.to_string_lossy().into_owned());
        let (_tx, cancel_rx) = watch::channel(false);

        // read_only when no authorized workspaces and not full_access.
        let ro_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 1, "params": { "name": "mmmux_inspect", "arguments": { "include_tail_lines": 5, "include_git": true } } }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let ro = &ro_res["structuredContent"];
        assert_eq!(ro["guard_mode"], "read_only");
        assert_eq!(ro["kill_switch"], false);
        assert_eq!(ro["total_terminals"], 7);
        assert_eq!(ro["filtered_terminals"], 7);
        assert_eq!(ro["enrichment_skipped_reason"], "too_many_terminals");
        let calls_after_capped = std::fs::read_to_string(&log_file).unwrap_or_default();
        // M7b: active working/blocked terminals are prioritized for `get` metadata enrichment
        // even when > MAX_AUTO_ENRICH total terminals exist, while read_only still blocks tail reads.
        assert!(calls_after_capped.contains("get "));
        assert!(!calls_after_capped.contains("read "));
        assert!(ro["working_sessions"].as_u64().unwrap_or(0) >= 1);
        assert_eq!(ro["running_tasks"], ro["working_sessions"]);

        // Authorize workspace -> sandbox mode; target t101 gets status_msg + tail + git.
        rt.guard.authorize_workspace(&auth_repo).unwrap();
        let target_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 2,
                "params": {
                    "name": "mmmux_inspect",
                    "arguments": {
                        "targets": ["alpha"],
                        "status_filter": ["blocked"],
                        "local_only": true,
                        "include_tail_lines": 10,
                        "include_git": true
                    }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let tr = &target_res["structuredContent"];
        assert_eq!(tr["guard_mode"], "sandbox");
        assert_eq!(tr["filtered_terminals"], 1);
        let t0 = &tr["hc_terminals"][0];
        assert_eq!(t0["topology"], "local");
        assert_eq!(t0["where"], "ws / alpha");
        let msg = t0["status_msg"].as_str().unwrap();
        assert!(msg.contains("Allow write"));
        assert!(!msg.contains("ghp_SecretCanary1234567890"));
        let tail = t0["tail"].as_str().unwrap();
        assert!(!tail.contains('\x1b'));
        assert!(!tail.contains("sk-CanarySecret9876543210"));
        assert!(tail.contains("Prompt: confirm action"));
        if init_ok {
            assert_eq!(t0["git"]["ok"], true);
            assert_eq!(t0["git"]["dirty_count"], 1);
            assert!(!t0["git"]["head"].as_str().unwrap_or("").is_empty());
        }

        // Unauthorized cwd refuses both git and tail inspection without calling hc read.
        let unauth_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 3,
                "params": {
                    "name": "mmmux_inspect",
                    "arguments": { "targets": ["t102"], "include_tail_lines": 10, "include_git": true }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let ut0 = &unauth_res["structuredContent"]["hc_terminals"][0];
        assert_eq!(ut0["git"]["reason"], "unauthorized_workspace");
        assert!(ut0.get("tail").is_none());
        assert_eq!(
            ut0["tail_skipped_reason"],
            "cwd_outside_authorized_workspace"
        );

        // Local terminal without cwd refuses tail inspection with missing_cwd.
        let nocwd_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 31,
                "params": {
                    "name": "mmmux_inspect",
                    "arguments": { "targets": ["t106"], "include_tail_lines": 10 }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let nt0 = &nocwd_res["structuredContent"]["hc_terminals"][0];
        assert!(nt0.get("tail").is_none());
        assert_eq!(nt0["tail_skipped_reason"], "missing_cwd");

        // local_only excludes remote terminals; without local_only remote is tagged hc_remote and skips tail/git.
        let remote_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 4,
                "params": {
                    "name": "mmmux_inspect",
                    "arguments": { "targets": ["t9"], "include_tail_lines": 10, "include_git": true }
                }
            }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        let rt0 = &remote_res["structuredContent"]["hc_terminals"][0];
        assert_eq!(rt0["topology"], "hc_remote");
        assert_eq!(rt0["host_machine"], "macbookair");
        assert_eq!(rt0["git"]["reason"], "remote_terminal_not_local_fs");
        assert!(rt0.get("tail").is_none());
        assert_eq!(rt0["tail_skipped_reason"], "remote_terminal");
        let calls_before_fa = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(!calls_before_fa.contains("read t102"));
        assert!(!calls_before_fa.contains("read t106"));
        assert!(!calls_before_fa.contains("read macbookair/t9"));

        // full_access + kill_switch reflected.
        rt.guard.set_local_full_access(true);
        let fa_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 5, "params": { "name": "mmmux_inspect", "arguments": { "local_only": true } } }),
            &rt,
            None,
            cancel_rx.clone(),
        )
        .await;
        assert_eq!(fa_res["structuredContent"]["guard_mode"], "full_access");
        assert_eq!(fa_res["structuredContent"]["filtered_terminals"], 6);

        rt.guard.kill_switch.engage();
        let ks_res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({ "id": 6, "params": { "name": "mmmux_inspect", "arguments": {} } }),
            &rt,
            None,
            cancel_rx,
        )
        .await;
        assert_eq!(ks_res["structuredContent"]["kill_switch"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn task_wait_wakes_for_long_hc_turn_beyond_both_cursor_windows() {
        use mmmux_core::channel_adapter::ChannelSample;
        use mmmux_core::event_ledger::generate_uuid_v7;
        use mmmux_proto::orchestration::{StatusConfidence, TaskChannelKind, TaskExecutionStatus};
        use std::future::{Future, poll_fn};
        use std::task::Poll;

        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("task-wait-cursor-test".to_owned()),
        ));
        let dir = std::env::temp_dir().join(generate_uuid_v7(1));
        std::fs::create_dir(&dir).unwrap();
        rt.ipc_state
            .set_event_ledger_path(&dir.join("events.db"))
            .unwrap();
        let mut sample = ChannelSample {
            task_id: "hc:t701".to_owned(),
            parent_session: None,
            turn_id: Some("turn_1".to_owned()),
            dispatch_id: None,
            status: TaskExecutionStatus::Working,
            confidence: StatusConfidence::Exact,
            foreground_is_shell: false,
            prompt_visible: false,
            last_activity_ms: 1,
            session_file_mtime_ms: None,
            raw_summary: None,
        };
        let working = rt
            .hc_monitor
            .lock()
            .unwrap()
            .observe(TaskChannelKind::Hc, "t701", &sample, 1, generate_uuid_v7(1))
            .unwrap();
        assert!(
            rt.ipc_state
                .publish_local_task_event(working.clone())
                .unwrap()
        );
        for seq in 2..=556 {
            let matching = seq <= 56;
            let mut filler = working.clone();
            filler.event_id = generate_uuid_v7(seq);
            filler.local_seq = seq;
            filler.task_id = if matching { "hc:t701" } else { "hc:t999" }.to_owned();
            filler.target = if matching { "t701" } else { "t999" }.to_owned();
            assert!(rt.ipc_state.publish_local_task_event(filler).unwrap());
        }
        let wait = |id, cursor| {
            crate::mcp_stdio::handle_jsonrpc_request(
                &rt,
                "task-wait-cursor-test",
                Some(ToolProfile::Pro18),
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
                    "name": "task_wait",
                    "arguments": {"task_ids": ["task_t701"], "since_cursor": cursor, "timeout_ms": 45000}
                }}),
            )
        };
        let wait_started = tokio::time::Instant::now();
        let mut in_flight = std::pin::pin!(wait(1, 1));
        assert!(poll_fn(|cx| Poll::Ready(in_flight.as_mut().poll(cx).is_pending())).await);

        sample.turn_id = Some("turn_2".to_owned());
        sample.status = TaskExecutionStatus::Idle;
        sample.prompt_visible = true;
        sample.raw_summary =
            Some("Worker finished key=ghp_LongWorkerSecret123456789abcd".to_owned());
        let completed_at = 16 * 60 * 1000;
        let completed = {
            let mut monitor = rt.hc_monitor.lock().unwrap();
            monitor.sync_min_local_seq(557);
            monitor
                .observe(
                    TaskChannelKind::Hc,
                    "t701",
                    &sample,
                    completed_at,
                    generate_uuid_v7(completed_at),
                )
                .unwrap()
        };
        assert_eq!(completed.status, TaskExecutionStatus::Done);
        assert!(rt.ipc_state.publish_local_task_event(completed).unwrap());

        for response in [in_flight.await.unwrap(), wait(2, 1).await.unwrap()] {
            let receipt = &response["result"]["structuredContent"];
            assert_eq!(receipt["outcome"], "terminal");
            assert_eq!(receipt["cloud_cursor"], 557);
            let event = &receipt["events"][0];
            assert_eq!(event["turn_id"], "turn_2");
            let summary = event["summary"].as_str().unwrap();
            assert!(summary.contains("Worker finished"));
            assert!(!summary.contains("ghp_LongWorkerSecret123456789abcd"));
        }
        assert_eq!(wait_started.elapsed(), Duration::ZERO);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refresh_hc_transitions_enriches_blocked_and_done_and_skips_unchanged_ticks() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "mmmux_hc_summary_p1_{}_{}",
            std::process::id(),
            unix_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("hc_calls.log");
        let state_file = dir.join("state.txt");
        let turn_file = dir.join("turn.txt");
        std::fs::write(&state_file, "working").unwrap();
        std::fs::write(&turn_file, "1").unwrap();

        let fake_hc = dir.join("hc");
        let script = format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
ST=$(cat "{state}")
TN=$(cat "{turn}")
case "${{1:-}}" in
  ls)
    cat <<EOF
{{"machines":[],"terminals":[{{"address":"t701","agent":"claude-code","name":"w1","state":"live","status":"$ST","turn":$TN,"cwd":"/tmp/no-git","where":"proj / task"}}]}}
EOF
    ;;
  get)
    if [ "$ST" = "blocked" ]; then
      echo '{{"address":"t701","status":{{"app":"claude-code","state":"blocked","title":"Confirm deploy","msg":"Need approval for key=sk-TopSecret1234567890abcd"}}}}'
    else
      printf '{{"address":"t701","turn":%s,"status":{{"app":"claude-code","state":"%s"}}}}\n' "$TN" "$ST"
    fi
    ;;
  send)
    printf 5 > "{turn}"
    printf idle > "{state}"
    ;;
  read)
    printf '\033[32mAll 14 checks passed\033[0m\nsecret=ghp_TailSecret1234567890abcd\n'
    i=0
    while [ "$i" -lt 75 ]; do
      printf '\n'
      i=$((i + 1))
    done
    printf 'gpt-5.2 · 100%% context left\n? for shortcuts\n'
    ;;
  *)
    exit 1
    ;;
esac
"#,
            log = log_file.display(),
            state = state_file.display(),
            turn = turn_file.display()
        );
        std::fs::write(&fake_hc, script).unwrap();
        let mut perms = std::fs::metadata(&fake_hc).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_hc, perms).unwrap();

        let slot: crate::pool_slot::CrossDevicePoolSlot = Arc::new(RwLock::new(None));
        let rt = Arc::new(HostV2Runtime::new(slot, Some("dev_summary_p1".to_owned())));
        *rt.hc_bin_override.write().unwrap() = Some(fake_hc.to_string_lossy().into_owned());
        let hc = discover_hc_adapter(&rt).unwrap();

        // Reproduce the startup handshake after a synthetic spawn dispatch.
        use mmmux_proto::orchestration::{TaskChannelKind, TaskExecutionStatus};
        emit_working_dispatch_event(&rt, TaskChannelKind::Hc, "hc:t701", "start task");
        std::fs::write(&turn_file, "0").unwrap();
        for status in ["working", "idle", "done"] {
            std::fs::write(&state_file, status).unwrap();
            refresh_hc_transitions(&rt, &hc);
        }
        let (startup_cursor, _, startup_events) =
            rt.ipc_state.query_local_task_events(0, true, None, 20);
        assert_eq!(startup_events.len(), 1);
        assert_eq!(startup_events[0].status, TaskExecutionStatus::Working);

        // The first real turn can complete before the sampler sees it working.
        std::fs::write(&turn_file, "1").unwrap();
        std::fs::write(&state_file, "idle").unwrap();
        refresh_hc_transitions(&rt, &hc);
        let (_, _, events) = rt
            .ipc_state
            .query_local_task_events(startup_cursor, true, None, 20);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, TaskExecutionStatus::Done);
        assert_eq!(events[0].turn_id.as_deref(), Some("turn_1"));
        assert!(
            events[0]
                .summary
                .as_deref()
                .unwrap()
                .contains("All 14 checks passed")
        );
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&turn_file, "2").unwrap();
        std::fs::write(&state_file, "working").unwrap();

        // Tick 1: working -> no hc get/read calls.
        let _ = refresh_hc_transitions(&rt, &hc);
        // Tick 2: still working -> still no hc get/read calls.
        let _ = refresh_hc_transitions(&rt, &hc);
        let calls_working = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(!calls_working.contains("get "));
        assert!(!calls_working.contains("read "));

        // Tick 3: working -> blocked -> fetches hc get, redacts secret, <= 280B.
        std::fs::write(&state_file, "blocked").unwrap();
        let _ = refresh_hc_transitions(&rt, &hc);
        let calls_after_blocked = std::fs::read_to_string(&log_file).unwrap_or_default();
        let blocked_get_count = calls_after_blocked.matches("get t701").count();
        assert_eq!(blocked_get_count, 1);

        // Tick 4: remains blocked -> ZERO extra get/read calls.
        let _ = refresh_hc_transitions(&rt, &hc);
        let calls_still_blocked = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert_eq!(calls_still_blocked.matches("get t701").count(), 1);

        // Tick 5: turn advances to 3 and completes as done (no status_msg) -> fetches hc read tail snippet.
        std::fs::write(&turn_file, "3").unwrap();
        std::fs::write(&state_file, "done").unwrap();
        let _ = refresh_hc_transitions(&rt, &hc);

        let (_cursor, _has_more, events) = rt.ipc_state.query_local_task_events(0, true, None, 20);
        let blocked_ev = events
            .iter()
            .find(|e| e.status == mmmux_proto::orchestration::TaskExecutionStatus::Blocked)
            .expect("blocked event");
        let b_sum = blocked_ev.summary.as_deref().unwrap_or("");
        assert!(b_sum.contains("Confirm deploy"));
        assert!(b_sum.contains("Need approval"));
        assert!(!b_sum.contains("sk-TopSecret1234567890abcd"));
        assert!(b_sum.len() <= 280);
        assert!(blocked_ev.validate().is_ok());

        let done_ev = events
            .iter()
            .find(|e| {
                e.status == TaskExecutionStatus::Done && e.turn_id.as_deref() == Some("turn_3")
            })
            .expect("done event");
        let d_sum = done_ev.summary.as_deref().unwrap_or("");
        assert!(d_sum.contains("All 14 checks passed"));
        assert!(!d_sum.contains('\x1b'));
        assert!(!d_sum.contains("ghp_TailSecret1234567890abcd"));
        assert!(d_sum.len() <= 280);
        assert!(done_ev.validate().is_ok());

        rt.kernel_registry.reconfigure_herdr(
            Some(dir.join("test-hc.sock")),
            Some(fake_hc.to_string_lossy().into_owned()),
        );
        let (_cancel, cancel_rx) = watch::channel(false);
        let tell = execute_local_sandboxed_mcp_tool_with_proof(
            json!({"id": 1, "params": { "name": "mmmux_tell", "arguments": {
                "target": "hc:t701", "from_session_id": "rex:reviewer", "reply_to": "review-1",
                "message": "private handoff", "wait_ms": 1000
            }}}),
            &rt,
            None,
            cancel_rx,
        )
        .await;
        let receipt = &tell["structuredContent"];
        assert_eq!(receipt["wait"]["state"], "idle", "{tell}");
        assert_eq!(receipt["wait"]["timed_out"], false);
        let summary = receipt["wait"]["summary"].as_str().unwrap();
        assert!(summary.contains("All 14 checks passed"));
        assert!(!summary.contains("ghp_TailSecret1234567890abcd"));
        assert!(
            std::fs::read_to_string(&log_file)
                .unwrap()
                .contains("<mmmux from=\"rex:reviewer\" reply_to=\"review-1\">")
        );
        assert!(
            !rt.ipc_state
                .graph_snapshot_payload()
                .unwrap()
                .to_string()
                .contains("private handoff")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completed_bg_cache_enforces_lru_ttl_cap_and_utf8_slicing() {
        let rt = HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_bg_cache".to_owned()),
        );
        let now = unix_now();
        // Expired TTL entry is evicted on store and lookup.
        rt.prune_and_store_completed_bg(
            "bg_expired".to_owned(),
            CompletedBackgroundCommand {
                tenant_id: "ten".to_owned(),
                session_epoch: 1,
                caller_principal: "alice".to_owned(),
                workspace_root: None,
                status: "completed".to_owned(),
                exit_code: Some(0),
                duration_ms: 10,
                completed_at_unix: now.saturating_sub(COMPLETED_BG_COMMAND_TTL_SEC + 10),
                access_seq: 0,
                output_bytes: "old".to_owned(),
                raw_result: json!({"content": [], "structuredContent": {"status": "completed"}}),
            },
        );
        assert!(
            rt.lookup_completed_bg("bg_expired", "ten", Some(1), "alice")
                .is_none()
        );

        // Insert 33 fresh entries -> max 32 retained (LRU evicted).
        for i in 0..=MAX_COMPLETED_BG_COMMANDS {
            let id = format!("bg_{i}");
            rt.prune_and_store_completed_bg(
                id,
                CompletedBackgroundCommand {
                    tenant_id: "ten".to_owned(),
                    session_epoch: 1,
                    caller_principal: "alice".to_owned(),
                    workspace_root: None,
                    status: "completed".to_owned(),
                    exit_code: Some(0),
                    duration_ms: i as u64,
                    completed_at_unix: now,
                    access_seq: 0,
                    output_bytes: format!("line-{i}"),
                    raw_result: json!({"content": [], "structuredContent": {"status": "completed"}}),
                },
            );
            if i == 5 {
                // Touch bg_0 after bg_1..=bg_5 so bg_1 becomes LRU instead of bg_0.
                let _ = rt.lookup_completed_bg("bg_0", "ten", Some(1), "alice");
            }
        }
        assert_eq!(
            rt.completed_bg_commands.lock().unwrap().len(),
            MAX_COMPLETED_BG_COMMANDS
        );
        assert!(
            rt.lookup_completed_bg("bg_0", "ten", Some(1), "alice")
                .is_some()
        );
        assert!(
            rt.lookup_completed_bg("bg_1", "ten", Some(1), "alice")
                .is_none()
        );

        // UTF-8 safe head cap and offset/max_bytes slice pagination.
        let utf8_text = "你好世界-ABC-测试输出";
        let capped = cap_utf8_bytes_head(utf8_text, 7);
        assert!(capped.len() <= 7);
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());

        let completed = CompletedBackgroundCommand {
            tenant_id: "ten".to_owned(),
            session_epoch: 1,
            caller_principal: "alice".to_owned(),
            workspace_root: None,
            status: "completed".to_owned(),
            exit_code: Some(0),
            duration_ms: 42,
            completed_at_unix: now,
            access_seq: 0,
            output_bytes: utf8_text.to_owned(),
            raw_result: json!({"content": [{"type":"text","text":utf8_text}], "structuredContent": {"status":"completed","exit_code":0,"output":utf8_text}}),
        };
        let mut offset = 0usize;
        let mut reassembled = String::new();
        for _ in 0..10 {
            let page = format_bg_exec_read_result(
                "bg_utf8",
                &completed,
                &json!({ "offset": offset, "max_bytes": 5 }),
            );
            let sc = &page["structuredContent"];
            reassembled.push_str(sc["output"].as_str().unwrap());
            offset = sc["next_offset"].as_u64().unwrap() as usize;
            if sc["has_more"] == false {
                break;
            }
        }
        assert_eq!(reassembled, utf8_text);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stdio_exec_start_emits_exec_task_events_and_supports_read_slicing() {
        let root = std::env::temp_dir().join(format!(
            "mmmux_exec_events_p2a_{}_{}",
            std::process::id(),
            unix_now()
        ));
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_canon = std::fs::canonicalize(&ws).unwrap();
        let db_path = root.join("events.db");

        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_exec_p2a".to_owned()),
        ));
        rt.ipc_state.set_event_ledger_path(&db_path).unwrap();
        rt.authorize_workspace(&ws_canon).unwrap();
        rt.guard
            .automation_rules
            .lock()
            .unwrap()
            .push(mmmux_core::guard::ScopedAutomationRule {
                rule_id: "rule_exec_p2a".to_owned(),
                path_prefix: ws_canon.clone(),
                allowed_tools: vec!["mmmux_exec_start".to_owned()],
                command_prefixes: vec!["sh".to_owned()],
                expires_at_unix: unix_now() + 3600,
                remaining_uses: 10,
            });

        // 1. Passing command with ANSI + secret token -> Done event + paginated exec_read.
        let ok_cmd = "sh -c 'printf \"\\033[32mhello-slice-0123456789\\033[0m token=ghp_CanarySecret9876543210\\nfinal-ok\\n\"'";
        let start_resp = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": { "command": ok_cmd, "root": ws_canon.display().to_string() }
                }
            }),
        )
        .await
        .unwrap();
        let run_id = start_resp["result"]["structuredContent"]["run_id"]
            .as_str()
            .expect("run_id present")
            .to_owned();

        let wait_resp = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "task_wait",
                    "arguments": { "task_ids": [run_id], "since_cursor": 0, "timeout_ms": 5000 }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            wait_resp["result"]["structuredContent"]["outcome"],
            "terminal"
        );
        let term_ev = &wait_resp["result"]["structuredContent"]["events"][0];
        assert_eq!(term_ev["channel"], "exec");
        assert_eq!(term_ev["status"], "done");
        let sum = term_ev["summary"].as_str().unwrap();
        assert!(sum.contains("exit=0"));
        assert!(sum.contains("ms"));
        assert!(!sum.contains('\x1b'));
        assert!(!sum.contains("ghp_CanarySecret9876543210"));
        assert!(sum.len() <= 280);

        // Verify both Working and Done events persisted in SQLite.
        let evs_resp = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "task_events",
                    "arguments": { "task_ids": [run_id], "since_cursor": 0 }
                }
            }),
        )
        .await
        .unwrap();
        let evs = evs_resp["result"]["structuredContent"]["events"]
            .as_array()
            .unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0]["status"], "working");
        assert_eq!(evs[1]["status"], "done");

        // Paginate output with offset + max_bytes on completed cache.
        let p1 = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_read",
                    "arguments": { "run_id": run_id, "offset": 0, "max_bytes": 12 }
                }
            }),
        )
        .await
        .unwrap();
        let p1_sc = &p1["result"]["structuredContent"];
        assert_eq!(p1_sc["has_more"], true);
        assert_eq!(p1_sc["offset"], 0);
        assert_eq!(p1_sc["returned_bytes"], 12);
        let next_off = p1_sc["next_offset"].as_u64().unwrap();
        let p2 = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_read",
                    "arguments": { "run_id": run_id, "offset": next_off, "max_bytes": 512 }
                }
            }),
        )
        .await
        .unwrap();
        let combined = format!(
            "{}{}",
            p1_sc["output"].as_str().unwrap(),
            p2["result"]["structuredContent"]["output"]
                .as_str()
                .unwrap()
        );
        assert!(combined.contains("hello-slice-0123456789"));
        assert!(combined.contains("final-ok"));
        assert_eq!(p2["result"]["structuredContent"]["has_more"], false);

        // 2. Failing command (exit 7) -> Failed event in task_wait.
        let fail_start = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_start",
                    "arguments": { "command": "sh -c 'echo boom; exit 7'", "root": ws_canon.display().to_string() }
                }
            }),
        )
        .await
        .unwrap();
        let fail_id = fail_start["result"]["structuredContent"]["run_id"]
            .as_str()
            .expect("fail run_id")
            .to_owned();
        let fail_wait = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "task_wait",
                    "arguments": { "task_ids": [fail_id], "since_cursor": 0, "timeout_ms": 5000 }
                }
            }),
        )
        .await
        .unwrap();
        let fail_ev = &fail_wait["result"]["structuredContent"]["events"][0];
        assert_eq!(fail_ev["channel"], "exec");
        assert_eq!(fail_ev["status"], "failed");
        assert!(fail_ev["summary"].as_str().unwrap().contains("exit=7"));

        // 3. Revoking workspace purges completed_bg_commands for that workspace and blocks mmmux_exec_read.
        let other_ws = root.join("other_ws");
        std::fs::create_dir_all(&other_ws).unwrap();
        let other_ws_canon = std::fs::canonicalize(&other_ws).unwrap();
        rt.authorize_workspace(&other_ws_canon).unwrap();
        rt.prune_and_store_completed_bg(
            "bg_other_ws".to_owned(),
            CompletedBackgroundCommand {
                tenant_id: "local_standalone".to_owned(),
                session_epoch: 0,
                caller_principal: "local_stdio".to_owned(),
                workspace_root: Some(other_ws_canon.clone()),
                status: "completed".to_owned(),
                exit_code: Some(0),
                duration_ms: 5,
                completed_at_unix: unix_now(),
                access_seq: 0,
                output_bytes: "other-ws-ok".to_owned(),
                raw_result: json!({"content": [{"type":"text","text":"other-ws-ok"}], "structuredContent": {"status":"completed","exit_code":0,"output":"other-ws-ok"}}),
            },
        );
        assert!(rt.revoke_workspace(&ws_canon).unwrap());
        let after_revoke_read = crate::mcp_stdio::handle_jsonrpc_request(
            &rt,
            "dev_exec_p2a",
            Some(ToolProfile::Pro18),
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_exec_read",
                    "arguments": { "run_id": run_id }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(after_revoke_read["result"]["isError"], true);
        assert_eq!(
            after_revoke_read["result"]["structuredContent"]["code"],
            "unknown_run_id"
        );
        // Unrelated workspace entry survives revocation.
        assert!(
            rt.lookup_completed_bg("bg_other_ws", "local_standalone", Some(0), "local_stdio")
                .is_some()
        );
        // Async revocation also purges completed entries under the revoked workspace.
        assert!(
            rt.revoke_workspace_async(&other_ws_canon, Duration::from_secs(2))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            rt.lookup_completed_bg("bg_other_ws", "local_standalone", Some(0), "local_stdio")
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn supervisor_action_dispatch_handles_ttl_kill_switch_dedupe_redaction_and_all_kinds() {
        let rt = HostV2Runtime::new(
            Arc::new(RwLock::new(None)),
            Some("dev_sup_local".to_owned()),
        );
        let pty = rt.pty_backend.register_session("pty_sup_1");
        let now = unix_now();
        let key = derive_supervisor_session_key(
            "ten_sup",
            "dev_sup_local",
            7,
            &[0x55; 32],
            "sig_abc",
            "pk_xyz",
        );

        let make_dispatch = |id: &str,
                             idem: &str,
                             target: &str,
                             kind: SupervisorActionKind,
                             ks_hint: u64,
                             exp: u64,
                             sha: String| {
            SupervisorActionDispatchV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                action_id: id.to_owned(),
                idempotency_key: idem.to_owned(),
                tenant_id: "ten_sup".to_owned(),
                device_id: "dev_sup_local".to_owned(),
                target_session_id: target.to_owned(),
                action_kind: kind,
                kill_switch_epoch_hint: ks_hint,
                option_index: None,
                approval_id: None,
                auto_continue: None,
                encrypted_instruction_b64: None,
                instruction_sha256: sha,
                expires_at_unix: exp,
            }
        };

        // 1. Steer with session-key seal/unseal + sha256 verification.
        let secret_note = "focus on tests sk-1234567890abcdef1234567890";
        let sha = sha256_lower_hex(secret_note.as_bytes());
        let mut steer = make_dispatch(
            "act_1",
            "idem_1",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Steer,
            0,
            now + 30,
            sha,
        );
        steer.encrypted_instruction_b64 = Some(
            seal_supervisor_steer_instruction(
                &key,
                &steer.action_id,
                &steer.idempotency_key,
                &steer.target_session_id,
                secret_note.as_bytes(),
            )
            .unwrap(),
        );
        let r1 = rt.handle_supervisor_action_dispatch(steer.clone(), &key, now);
        assert!(r1.validate().is_ok());
        assert_eq!(r1.outcome, SupervisorActionOutcome::Executed);
        assert_eq!(
            String::from_utf8(pty.take_written_input()).unwrap(),
            format!("{secret_note}\n")
        );

        // 2. Duplicate idempotency_key returns DuplicateIgnored without re-writing PTY.
        let r1_dup = rt.handle_supervisor_action_dispatch(steer, &key, now);
        assert!(r1_dup.validate().is_ok());
        assert_eq!(r1_dup.outcome, SupervisorActionOutcome::DuplicateIgnored);
        assert!(pty.take_written_input().is_empty());

        // 3. Expired TTL rejected.
        let expired = make_dispatch(
            "act_exp",
            "idem_exp",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Interrupt,
            0,
            now.saturating_sub(1),
            sha256_lower_hex(b"exp"),
        );
        let rexp = rt.handle_supervisor_action_dispatch(expired, &key, now);
        assert!(rexp.validate().is_ok());
        assert_eq!(rexp.outcome, SupervisorActionOutcome::RejectedExpired);

        // 4. SelectOption, Interrupt, SetAutoContinue succeed while KS is off.
        let mut sel = make_dispatch(
            "act_sel",
            "idem_sel",
            "mm_native:pty_sup_1",
            SupervisorActionKind::SelectOption,
            0,
            now + 30,
            sha256_lower_hex(b"sel"),
        );
        sel.option_index = Some(3);
        let rsel = rt.handle_supervisor_action_dispatch(sel, &key, now);
        assert_eq!(rsel.outcome, SupervisorActionOutcome::Executed);
        assert_eq!(pty.take_written_input(), b"3\n");

        let intr = make_dispatch(
            "act_int",
            "idem_int",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Interrupt,
            0,
            now + 30,
            sha256_lower_hex(b"int"),
        );
        assert_eq!(
            rt.handle_supervisor_action_dispatch(intr, &key, now)
                .outcome,
            SupervisorActionOutcome::Executed
        );
        assert_eq!(pty.take_written_input(), b"\x03");

        let mut auto = make_dispatch(
            "act_auto",
            "idem_auto",
            "mm_native:pty_sup_1",
            SupervisorActionKind::SetAutoContinue,
            0,
            now + 30,
            sha256_lower_hex(b"auto"),
        );
        auto.auto_continue = Some(true);
        assert_eq!(
            rt.handle_supervisor_action_dispatch(auto, &key, now)
                .outcome,
            SupervisorActionOutcome::Executed
        );
        assert_eq!(
            rt.supervisor_auto_continue
                .lock()
                .unwrap()
                .get("mm_native:pty_sup_1")
                .copied(),
            Some(true)
        );

        // 5. Local Kill Switch blocks Interrupt/Steer/SelectOption/SetAutoContinue/Approve
        //    but permits Stop and Deny.
        let (_engaged, ks_epoch) = rt.guard.kill_switch.set(true);
        let blocked_int = make_dispatch(
            "act_ks_blk",
            "idem_ks_blk",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Interrupt,
            ks_epoch,
            now + 30,
            sha256_lower_hex(b"blk"),
        );
        let rblk = rt.handle_supervisor_action_dispatch(blocked_int, &key, now);
        assert_eq!(rblk.outcome, SupervisorActionOutcome::RejectedKillSwitch);

        let mut deny_missing = make_dispatch(
            "act_deny",
            "idem_deny",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Deny,
            ks_epoch,
            now + 30,
            sha256_lower_hex(b"deny"),
        );
        deny_missing.approval_id = Some("apr_missing".to_owned());
        // Not blocked by kill switch — reaches approval resolver and reports not found.
        let rdeny = rt.handle_supervisor_action_dispatch(deny_missing, &key, now);
        assert_eq!(
            rdeny.outcome,
            SupervisorActionOutcome::RejectedSessionNotFound
        );

        let stop = make_dispatch(
            "act_stop",
            "idem_stop",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Stop,
            ks_epoch,
            now + 30,
            sha256_lower_hex(b"stop"),
        );
        let rstop = rt.handle_supervisor_action_dispatch(stop, &key, now);
        assert!(rstop.validate().is_ok());
        assert_eq!(rstop.outcome, SupervisorActionOutcome::Executed);
        assert!(!pty.is_alive());

        // 6. Stale kill_switch_epoch_hint rejected even after resume.
        rt.guard.kill_switch.resume();
        let stale = make_dispatch(
            "act_stale",
            "idem_stale",
            "mm_native:pty_sup_1",
            SupervisorActionKind::Interrupt,
            0,
            now + 30,
            sha256_lower_hex(b"stale"),
        );
        assert_eq!(
            rt.handle_supervisor_action_dispatch(stale, &key, now)
                .outcome,
            SupervisorActionOutcome::RejectedKillSwitch
        );

        // 7. Summary redaction & <= 280B guarantee.
        let long_secret = format!("error Bearer supersecretvalue123456 {}", "x".repeat(400));
        let clean = sanitize_supervisor_summary(&long_secret).unwrap();
        assert!(clean.len() <= MAX_SUPERVISOR_SUMMARY_BYTES);
        assert!(!clean.contains("supersecretvalue123456"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_action_dispatch_routes_all_four_kernels_steer_and_interrupt() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = std::env::temp_dir().join(format!(
            "mmmux_sup_4kernel_{}_{}",
            std::process::id(),
            unix_now()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let write_fake_bin = |name: &str, log_path: &std::path::Path| -> String {
            let bin_path = root.join(name);
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexit 0\n",
                log_path.display()
            );
            std::fs::write(&bin_path, script).unwrap();
            std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin_path.display().to_string()
        };

        let hc_log = root.join("hc.log");
        let tmux_log = root.join("tmux.log");
        let rex_log = root.join("rex.log");
        let fake_hc = write_fake_bin("fake-hc", &hc_log);
        let fake_tmux = write_fake_bin("fake-tmux", &tmux_log);
        let fake_rex = write_fake_bin("fake-rex", &rex_log);

        let rt = HostV2Runtime::new(Arc::new(RwLock::new(None)), Some("dev_sup_4k".to_owned()));
        *rt.hc_bin_override.write().unwrap() = Some(fake_hc);
        rt.kernel_registry.reconfigure_tmux(Some(fake_tmux), None);
        rt.kernel_registry.reconfigure_rex(None, Some(fake_rex));
        let pty = rt.pty_backend.register_session("pty_k4");

        let now = unix_now();
        let key = derive_supervisor_session_key(
            "ten_sup",
            "dev_sup_4k",
            1,
            &[0x44; 32],
            "sig_4k",
            "pk_4k",
        );

        let make_steer = |id: &str, target: &str, msg: &str| {
            let mut d = SupervisorActionDispatchV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                action_id: id.to_owned(),
                idempotency_key: format!("idem_{id}"),
                tenant_id: "ten_sup".to_owned(),
                device_id: "dev_sup_4k".to_owned(),
                target_session_id: target.to_owned(),
                action_kind: SupervisorActionKind::Steer,
                kill_switch_epoch_hint: 0,
                option_index: None,
                approval_id: None,
                auto_continue: None,
                encrypted_instruction_b64: None,
                instruction_sha256: sha256_lower_hex(msg.as_bytes()),
                expires_at_unix: now + 60,
            };
            d.encrypted_instruction_b64 = Some(
                seal_supervisor_steer_instruction(
                    &key,
                    &d.action_id,
                    &d.idempotency_key,
                    &d.target_session_id,
                    msg.as_bytes(),
                )
                .unwrap(),
            );
            d
        };

        let make_interrupt = |id: &str, target: &str| SupervisorActionDispatchV2 {
            protocol_version: PROTOCOL_VERSION_V2,
            action_id: id.to_owned(),
            idempotency_key: format!("idem_{id}"),
            tenant_id: "ten_sup".to_owned(),
            device_id: "dev_sup_4k".to_owned(),
            target_session_id: target.to_owned(),
            action_kind: SupervisorActionKind::Interrupt,
            kill_switch_epoch_hint: 0,
            option_index: None,
            approval_id: None,
            auto_continue: None,
            encrypted_instruction_b64: None,
            instruction_sha256: sha256_lower_hex(b"interrupt"),
            expires_at_unix: now + 60,
        };

        // 1. tmux:%0 -> TmuxControlKernel via kernel_registry
        let r_tmux_steer = rt.handle_supervisor_action_dispatch(
            make_steer("act_ts", "tmux:%0", "run tests"),
            &key,
            now,
        );
        assert_eq!(r_tmux_steer.outcome, SupervisorActionOutcome::Executed);
        let r_tmux_int =
            rt.handle_supervisor_action_dispatch(make_interrupt("act_ti", "tmux:%0"), &key, now);
        assert_eq!(r_tmux_int.outcome, SupervisorActionOutcome::Executed);
        let tmux_calls = std::fs::read_to_string(&tmux_log).unwrap();
        assert!(
            tmux_calls.contains("send-keys -t %0 -l -- run tests"),
            "tmux calls: {tmux_calls}"
        );
        assert!(
            tmux_calls.contains("send-keys -t %0 Enter"),
            "tmux calls: {tmux_calls}"
        );
        assert!(
            tmux_calls.contains("send-keys -t %0 C-c"),
            "tmux calls: {tmux_calls}"
        );

        // 2. rex:r1 -> RexKernel via kernel_registry
        let r_rex_steer = rt.handle_supervisor_action_dispatch(
            make_steer("act_rs", "rex:r1", "check build"),
            &key,
            now,
        );
        assert_eq!(r_rex_steer.outcome, SupervisorActionOutcome::Executed);
        let r_rex_int =
            rt.handle_supervisor_action_dispatch(make_interrupt("act_ri", "rex:r1"), &key, now);
        assert_eq!(r_rex_int.outcome, SupervisorActionOutcome::Executed);
        let rex_calls = std::fs::read_to_string(&rex_log).unwrap();
        assert!(
            rex_calls.contains("send r1 check build"),
            "rex calls: {rex_calls}"
        );
        assert!(rex_calls.contains("interrupt r1"), "rex calls: {rex_calls}");

        // 3. hc:macmini/t143 -> HcCliAdapter (and NOT invoked for tmux/rex above)
        assert!(
            !hc_log.exists(),
            "hc must not be invoked for tmux/rex sessions"
        );
        let r_hc_steer = rt.handle_supervisor_action_dispatch(
            make_steer("act_hs", "hc:macmini/t143", "continue"),
            &key,
            now,
        );
        assert_eq!(r_hc_steer.outcome, SupervisorActionOutcome::Executed);
        let r_hc_int = rt.handle_supervisor_action_dispatch(
            make_interrupt("act_hi", "hc:macmini/t143"),
            &key,
            now,
        );
        assert_eq!(r_hc_int.outcome, SupervisorActionOutcome::Executed);
        let hc_calls = std::fs::read_to_string(&hc_log).unwrap();
        assert!(hc_calls.contains("macmini/t143"), "hc calls: {hc_calls}");
        assert!(hc_calls.contains("continue"), "hc calls: {hc_calls}");
        assert!(hc_calls.contains("interrupt"), "hc calls: {hc_calls}");

        // 4. mm_native:pty_k4 -> PTY / MmNative
        let r_mm_steer = rt.handle_supervisor_action_dispatch(
            make_steer("act_ms", "mm_native:pty_k4", "echo ok"),
            &key,
            now,
        );
        assert_eq!(r_mm_steer.outcome, SupervisorActionOutcome::Executed);
        assert_eq!(
            String::from_utf8(pty.take_written_input()).unwrap(),
            "echo ok\n"
        );
        let r_mm_int = rt.handle_supervisor_action_dispatch(
            make_interrupt("act_mi", "mm_native:pty_k4"),
            &key,
            now,
        );
        assert_eq!(r_mm_int.outcome, SupervisorActionOutcome::Executed);
        assert_eq!(pty.take_written_input(), b"\x03");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn wss_loop_receives_supervisor_dispatch_and_emits_validated_receipt() {
        let rt = Arc::new(HostV2Runtime::new(
            Arc::new(RwLock::new(None)),
            Some("dev_ws_sup".to_owned()),
        ));
        let _pty = rt.pty_backend.register_session("pane_ws_sup");
        let hub_sk = SigningKey::from_bytes(&[0x77; 32]);
        let dev_sk = SigningKey::from_bytes(&[0x66; 32]);
        let mut keyring = EntitlementKeyring::default();
        keyring
            .insert("ed25519:sup_test".to_owned(), hub_sk.verifying_key())
            .unwrap();
        let now = unix_now();
        let ticket = EntitlementTicket {
            v: 1,
            kid: "ed25519:sup_test".to_owned(),
            jti: "ent_ws_sup".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_ws_sup".to_owned(),
            tier: PlanTier::Pro,
            max_devices: 5,
            device_rank: 1,
            capabilities: EntitlementTicket::pro_capabilities(),
            iat: now,
            exp: now + 3600,
            offline_grace_until: now + 3600,
        };
        let env = mmmux_proto::entitlement::sign_ticket(&ticket, &hub_sk).unwrap();

        let (app_tx, mut app_rx) = mpsc::channel::<Value>(4);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/v2/ws");
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut sock = tokio_tungstenite::accept_async(stream).await.unwrap();
            let nonce = [0x99u8; 32];
            let nonce_b64 = URL_SAFE_NO_PAD.encode(nonce);
            sock.send(Message::Text(
                json!({"kind":"auth_challenge_v2","nonce_b64":nonce_b64})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let hello_raw = match sock.next().await.unwrap().unwrap() {
                Message::Text(t) => t,
                other => panic!("unexpected {other:?}"),
            };
            let hello_v: Value = serde_json::from_str(&hello_raw).unwrap();
            let sig_b64 = hello_v["signature_b64"].as_str().unwrap();
            let pk_b64 = hello_v["hello"]["pubkey_ed25519"].as_str().unwrap();
            sock.send(Message::Text(
                json!({
                    "kind": "hello_ack_v2",
                    "protocol_version": 2,
                    "tenant_id": "ten_ws_sup",
                    "device_id": "dev_ws_sup",
                    "conn_epoch": 1,
                    "entitlement_envelope": env
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            let key = derive_supervisor_session_key(
                "ten_ws_sup",
                "dev_ws_sup",
                1,
                &nonce,
                sig_b64,
                pk_b64,
            );
            let msg = "live wss steer";
            let sealed = seal_supervisor_steer_instruction(
                &key,
                "act_live_1",
                "idem_live_1",
                "mm_native:pane_ws_sup",
                msg.as_bytes(),
            )
            .unwrap();
            let frame = ControlFrameV2::SupervisorActionDispatchV2(SupervisorActionDispatchV2 {
                protocol_version: PROTOCOL_VERSION_V2,
                action_id: "act_live_1".to_owned(),
                idempotency_key: "idem_live_1".to_owned(),
                tenant_id: "ten_ws_sup".to_owned(),
                device_id: "dev_ws_sup".to_owned(),
                target_session_id: "mm_native:pane_ws_sup".to_owned(),
                action_kind: SupervisorActionKind::Steer,
                kill_switch_epoch_hint: 0,
                option_index: None,
                approval_id: None,
                auto_continue: None,
                encrypted_instruction_b64: Some(sealed),
                instruction_sha256: sha256_lower_hex(msg.as_bytes()),
                expires_at_unix: unix_now() + 30,
            });
            let enc = encode_frame(&frame, ConnectMode::ManagedCloud).unwrap();
            sock.send(Message::Text(enc.into())).await.unwrap();

            while let Some(Ok(Message::Text(t))) = sock.next().await {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["kind"] == "supervisor_action_receipt_v2" {
                    let _ = app_tx.send(v).await;
                    break;
                }
            }
        });

        let (stop_tx, stop_rx) = watch::channel(false);
        let mut cfg = ManagedCloudV2ClientConfig::new(
            ws_url,
            "dev_ws_sup".to_owned(),
            "ten_ws_sup".to_owned(),
            dev_sk,
            keyring,
            "macos-arm64".to_owned(),
        );
        cfg.paired = true;
        cfg.approval_hold_timeout = Duration::from_millis(50);
        let rt_c = Arc::clone(&rt);
        let client_task = tokio::spawn(async move {
            let _ =
                run_managed_cloud_v2_session(&cfg, rt_c, stop_rx, |_| async { json!({}) }).await;
        });

        let receipt_val = tokio::time::timeout(Duration::from_secs(5), app_rx.recv())
            .await
            .expect("receipt timeout")
            .expect("receipt dropped");
        assert_eq!(receipt_val["outcome"], "executed");
        assert_eq!(receipt_val["action_id"], "act_live_1");

        let _ = stop_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), client_task).await;
        srv.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn m2c_composite_pty_backend_bridges_all_four_kernels_and_detaches_cleanly() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = std::env::temp_dir().join(format!(
            "m2c_pty_bridge_{}_{}",
            std::process::id(),
            unix_now()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let marker_dir = tmp.join("markers");
        std::fs::create_dir_all(&marker_dir).unwrap();

        let mk_script = |name: &str, body: &str| {
            let p = tmp.join(name);
            std::fs::write(&p, body).unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
            p.to_string_lossy().into_owned()
        };

        let hc_bin = mk_script(
            "fake_hc.sh",
            &format!(
                r#"#!/bin/sh
if [ "$1" = "ls" ]; then
  echo '{{"terminals":[{{"address":"t77","status":"working","name":"hc-live"}}]}}'
  exit 0
fi
if [ "$1" = "attach" ]; then
  echo "HC_BRIDGE_READY:$2"
  echo "alive" > "{}/hc_attached"
  trap 'echo "clean" > "{}/hc_detached"; exit 0' TERM
  while true; do sleep 0.1; done
fi
exit 1
"#,
                marker_dir.display(),
                marker_dir.display()
            ),
        );
        let tmux_bin = mk_script(
            "fake_tmux.sh",
            &format!(
                r#"#!/bin/sh
case "$1" in
  list-panes) echo "%9"; exit 0 ;;
  select-pane) exit 0 ;;
  display-message) echo "m2c_sess"; exit 0 ;;
  attach-session)
    echo "TMUX_BRIDGE_READY:$3"
    echo "alive" > "{}/tmux_attached"
    trap 'echo "clean" > "{}/tmux_detached"; exit 0' TERM
    while true; do sleep 0.1; done
    ;;
  *) exit 0 ;;
esac
"#,
                marker_dir.display(),
                marker_dir.display()
            ),
        );
        let rex_bin = mk_script(
            "fake_rex.sh",
            &format!(
                r#"#!/bin/sh
case "$1" in
  ls) echo '[{{"id":"blk_8","status":"idle"}}]' ; exit 0 ;;
  attach)
    echo "REX_BRIDGE_READY:$2"
    echo "alive" > "{}/rex_attached"
    trap 'echo "clean" > "{}/rex_detached"; exit 0' TERM
    while true; do sleep 0.1; done
    ;;
  *) exit 0 ;;
esac
"#,
                marker_dir.display(),
                marker_dir.display()
            ),
        );

        let reg = Arc::new(mmmux_core::session_kernel::SessionKernelRegistry::new(
            "dev_m2c",
            tmp.join("mmmuxd.sock"),
            tmp.join("pty-tmp"),
            Some(tmp.join("no_hc.sock")),
            Some(hc_bin),
            None,
        ));
        reg.reconfigure_rex(Some(tmp.join("no_rex.sock")), Some(rex_bin));
        reg.reconfigure_tmux(Some(tmux_bin), None);

        let backend = CompositePtyBackend {
            legacy: Arc::new(LocalPtySessionRegistry::new()),
            kernel_registry: Arc::clone(&reg),
            tmp_root: tmp.join("attach-tmp"),
        };

        for (tid, expect_marker) in [
            ("hc:t77", "HC_BRIDGE_READY:t77"),
            ("tmux:%9", "TMUX_BRIDGE_READY:m2c_sess"),
            ("rex:blk_8", "REX_BRIDGE_READY:blk_8"),
        ] {
            let gen_id = backend.terminal_generation(tid).expect("target generation");
            assert_eq!(gen_id, 1);
            let handle = backend
                .open_session(PtyOpenSpec {
                    terminal_id: tid.to_owned(),
                    cols: 80,
                    rows: 24,
                    rw_mode: mmmux_proto::pty_attach::PtyAttachMode::ReadWrite,
                })
                .expect("open external attach handle");
            let mut seen = String::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline && !seen.contains(expect_marker) {
                match tokio::time::timeout(Duration::from_millis(500), handle.read_output(4096))
                    .await
                {
                    Ok(Ok(PtyReadOutcome::Data(bytes))) => {
                        seen.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    _ => break,
                }
            }
            assert!(
                seen.contains(expect_marker),
                "tid={tid} expected {expect_marker}, got {seen:?}"
            );
            handle.resize(100, 30).expect("resize");
            handle.detach();
        }

        // mm_native continues routing directly to the in-process kernel.
        let spawned = reg
            .spawn(
                Some(mmmux_core::session_kernel::KernelKind::MmNative),
                mmmux_core::session_kernel::SpawnSessionRequest {
                    command: vec![
                        "/bin/sh".to_owned(),
                        "-c".to_owned(),
                        "echo NATIVE_OK; sleep 5".to_owned(),
                    ],
                    cwd: None,
                    parent_session_id: None,
                    title: Some("m2c-native".to_owned()),
                    agent_kind: None,
                    cols: 80,
                    rows: 24,
                    extra_env: BTreeMap::new(),
                },
            )
            .await
            .expect("spawn mm_native");
        let n_gen = backend
            .terminal_generation(spawned.session_id.as_str())
            .expect("mm_native generation");
        assert!(n_gen >= 1);
        let n_handle = backend
            .open_session(PtyOpenSpec {
                terminal_id: spawned.session_id.to_string(),
                cols: 80,
                rows: 24,
                rw_mode: mmmux_proto::pty_attach::PtyAttachMode::ReadOnly,
            })
            .expect("open mm_native");
        n_handle.detach();
        let _ = reg.kill(&spawned.session_id, true).await;

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn m2c_mmmux_inspect_exposes_dynamic_local_backends_and_kernel_sessions_safely() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = std::env::temp_dir().join(format!(
            "m2c_inspect_kernels_{}_{}",
            std::process::id(),
            unix_now()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let auth_dir = tmp.join("allowed");
        std::fs::create_dir_all(&auth_dir).unwrap();
        let fake_tmux = tmp.join("fake_tmux.sh");
        std::fs::write(
            &fake_tmux,
            r#"#!/bin/sh
case "$1" in
  -V) echo "tmux 3.6b" ;;
  list-panes) printf "%%5\tsess\twin\t/nonexistent_outside\tcodex\t0\ttok=ghp_CanarySecret1234567890abcdef\n" ;;
  capture-pane) printf "SECRET_SHOULD_NOT_LEAK\n" ;;
  *) exit 0 ;;
esac
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fake_tmux).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux, perms).unwrap();

        let rt = Arc::new(HostV2Runtime::new(
            crate::pool_slot::CrossDevicePoolSlot::default(),
            Some("dev_m2c_insp".to_owned()),
        ));
        let auth_canon = auth_dir.canonicalize().unwrap();
        rt.guard.authorize_workspace(&auth_canon).unwrap();
        rt.kernel_registry
            .reconfigure_tmux(Some(fake_tmux.to_string_lossy().into_owned()), None);

        let (_tx, cancel_rx) = watch::channel(false);
        let res = execute_local_sandboxed_mcp_tool_with_proof(
            json!({
                "id": 99,
                "params": {
                    "name": "mmmux_inspect",
                    "arguments": { "include_tail_lines": 10 }
                }
            }),
            &rt,
            None,
            cancel_rx,
        )
        .await;
        let sc = &res["structuredContent"];
        let backends = sc["local_backends"].as_array().expect("local_backends");
        assert!(
            backends.iter().any(|b| b == "tmux"),
            "backends={backends:?}"
        );
        assert!(
            backends.iter().any(|b| b == "mm_native"),
            "backends={backends:?}"
        );
        let ksessions = sc["kernel_sessions"].as_array().expect("kernel_sessions");
        let tmux_entry = ksessions
            .iter()
            .find(|s| s["session_id"] == "tmux:%5")
            .expect("tmux session present");
        let title = tmux_entry["title"].as_str().unwrap_or("");
        assert!(!title.contains("ghp_CanarySecret1234567890abcdef"));
        assert_eq!(
            tmux_entry["tail_skipped_reason"],
            "cwd_outside_authorized_workspace"
        );
        assert!(tmux_entry.get("tail").is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
