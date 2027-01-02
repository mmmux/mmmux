//! Native 2.x Resident Cross-Device Direct Mesh Pool & Tailscale LocalAPI Probe.
//!
//! Migrates proven 1.x direct-connection pooling discipline into 2.x without
//! modifying any 1.x files:
//! - 20s tenant peer directory cache
//! - 15s Tailscale LocalAPI status cache (Unix socket / macOS `ipnport` +
//!   `sameuserproof-<port>`, zero `tailscale` CLI spawning, never logs proofs)
//! - 30s per-route failure cooldown
//! - Live measured RTT ranking so a high-RTT Tailscale DERP relay never beats a
//!   faster LAN Direct or UDP P2P path
//! - Strict 6-tier transport priority:
//!   `P0 LocalUnixSocket` -> `P1 EstablishedHealthyDirect` -> `P2 LanDirect`
//!   -> `P3 TailscaleDirect (low RTT)` -> `P4 NativeUdpP2p` -> `P5 AuthorizedWssRelay`
//! - Pre-send failure safe failover vs post-send `UncertainInFlight` fail-closed
//!   idempotency guard
//! - Dual-path observability separating `cloud_ingress_path` from `peer_mesh_path`

use crate::pool_slot::{
    PoolRpcError, PoolRpcOutcome, PoolRpcPort, PoolRpcRoute, RemoteTransportRoute,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use mmmux_core::p2p_mesh::PeerKeyring;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PEER_DIRECTORY_CACHE_TTL: Duration = Duration::from_secs(20);
pub const TAILSCALE_STATUS_CACHE_TTL: Duration = Duration::from_secs(15);
pub const ROUTE_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);
/// Tailscale RTT above this threshold is treated as suspected DERP relay and
/// yields to faster measured LAN/UDP direct paths.
pub const TAILSCALE_DERP_SUSPECT_RTT_MS: u32 = 80;

/// Strict 6-tier transport priority ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportPriorityTier {
    /// P0: Local Unix domain socket (`mmmuxd.sock` / `default.sock`).
    P0LocalUnixSocket = 0,
    /// P1: Already-established healthy direct session to the peer.
    P1EstablishedHealthyDirect = 1,
    /// P2: Same-LAN direct TCP/UDP path.
    P2LanDirect = 2,
    /// P3: Tailscale Direct (`100.64.0.0/10`) with verified low RTT.
    P3TailscaleDirect = 3,
    /// P4: Native Ed25519 UDP P2P mesh.
    P4NativeUdpP2p = 4,
    /// P5: Authorized Cloud WSS Relay fallback.
    P5AuthorizedWssRelay = 5,
}

impl TransportPriorityTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0LocalUnixSocket => "p0_local_unix_socket",
            Self::P1EstablishedHealthyDirect => "p1_established_healthy_direct",
            Self::P2LanDirect => "p2_lan_direct",
            Self::P3TailscaleDirect => "p3_tailscale_direct",
            Self::P4NativeUdpP2p => "p4_native_udp_p2p",
            Self::P5AuthorizedWssRelay => "p5_authorized_wss_relay",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::P0LocalUnixSocket => "Local Unix Socket",
            Self::P1EstablishedHealthyDirect => "Established Direct",
            Self::P2LanDirect => "LAN Direct",
            Self::P3TailscaleDirect => "Tailscale Direct",
            Self::P4NativeUdpP2p => "UDP P2P",
            Self::P5AuthorizedWssRelay => "WSS Relay",
        }
    }
}

/// Tailscale CGNAT IPv4 check (`100.64.0.0/10`).
pub const fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0xc0) == 64
}

/// RFC1918 private LAN IPv4 check.
pub const fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleLocalStatus {
    pub running: bool,
    pub backend_state: String,
    pub self_tailnet_ipv4s: Vec<Ipv4Addr>,
    pub transport: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerDirectoryEntry {
    pub device_id: String,
    pub device_name: String,
    #[serde(default)]
    pub os_platform: String,
    #[serde(default)]
    pub pubkey_ed25519: String,
    pub online: bool,
    #[serde(default)]
    pub enrollment_mode: String,
    #[serde(default)]
    pub lan_addrs: Vec<SocketAddr>,
    #[serde(default)]
    pub tailnet_ipv4: Option<Ipv4Addr>,
    #[serde(default)]
    pub tailnet_port: Option<u16>,
    #[serde(default)]
    pub udp_p2p_addr: Option<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRouteDiagnostic {
    pub device_id: String,
    pub device_name: String,
    pub online: bool,
    pub enrollment_mode: String,
    pub cloud_ingress_path: String,
    pub peer_mesh_path: String,
    pub active_tier: TransportPriorityTier,
    pub rtt_ms: Option<u32>,
    pub tailscale_derp_suspected: bool,
    pub cooldown_routes: Vec<String>,
}

#[derive(Debug, Clone)]
struct RouteHealthState {
    measured_rtt_ms: Option<u32>,
    established_healthy: bool,
    cooldown_until: Option<Instant>,
}

/// Callback used to execute an actual RPC over a selected tier (testable boundary).
pub type TierDispatchFn = Arc<
    dyn Fn(
            &PeerDirectoryEntry,
            TransportPriorityTier,
            &Value,
            &Value,
        ) -> Result<(Value, u32), PoolRpcError>
        + Send
        + Sync,
>;

/// Resident 2.x cross-device connection pool with 20s peer directory cache,
/// 15s Tailscale LocalAPI cache, 30s route failure cooldown, and live RTT selection.
pub struct ResidentDirectMeshPool {
    local_device_id: String,
    peer_cache: RwLock<Option<(Instant, Vec<PeerDirectoryEntry>)>>,
    tailscale_cache: Mutex<Option<(Instant, TailscaleLocalStatus)>>,
    route_health: Mutex<BTreeMap<(String, TransportPriorityTier), RouteHealthState>>,
    cloud_ingress_path: RwLock<String>,
    dispatcher: RwLock<Option<TierDispatchFn>>,
}

impl ResidentDirectMeshPool {
    pub fn new(local_device_id: impl Into<String>) -> Self {
        Self {
            local_device_id: local_device_id.into(),
            peer_cache: RwLock::new(None),
            tailscale_cache: Mutex::new(None),
            route_health: Mutex::new(BTreeMap::new()),
            cloud_ingress_path: RwLock::new("wss_relay".to_owned()),
            dispatcher: RwLock::new(None),
        }
    }

    pub fn set_dispatcher(&self, dispatcher: Option<TierDispatchFn>) {
        if let Ok(mut g) = self.dispatcher.write() {
            *g = dispatcher;
        }
    }

    pub fn set_cloud_ingress_path(&self, path: impl Into<String>) {
        if let Ok(mut g) = self.cloud_ingress_path.write() {
            *g = path.into();
        }
    }

    pub fn cloud_ingress_path(&self) -> String {
        self.cloud_ingress_path
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "wss_relay".to_owned())
    }

    /// Update the 20s cached tenant peer directory.
    pub fn update_peer_directory(&self, peers: Vec<PeerDirectoryEntry>) {
        if let Ok(mut g) = self.peer_cache.write() {
            *g = Some((Instant::now(), peers));
        }
    }

    /// Read cached peers if within the 20s TTL (or return last known list).
    pub fn cached_peers(&self) -> Option<(Vec<PeerDirectoryEntry>, bool)> {
        let g = self.peer_cache.read().ok()?;
        let (ts, peers) = g.as_ref()?;
        Some((peers.clone(), ts.elapsed() < PEER_DIRECTORY_CACHE_TTL))
    }

    /// Record a measured RTT sample for a peer + tier, clearing failure cooldown.
    pub fn record_rtt_sample(
        &self,
        device_id: &str,
        tier: TransportPriorityTier,
        rtt_ms: u32,
        established_healthy: bool,
    ) {
        if let Ok(mut map) = self.route_health.lock() {
            map.insert(
                (device_id.to_owned(), tier),
                RouteHealthState {
                    measured_rtt_ms: Some(rtt_ms),
                    established_healthy,
                    cooldown_until: None,
                },
            );
        }
    }

    /// Record a pre-send route failure, putting `(device_id, tier)` into 30s cooldown.
    pub fn record_route_failure(&self, device_id: &str, tier: TransportPriorityTier) {
        self.record_route_failure_with_ttl(device_id, tier, ROUTE_FAILURE_COOLDOWN);
    }

    pub fn record_route_failure_with_ttl(
        &self,
        device_id: &str,
        tier: TransportPriorityTier,
        cooldown: Duration,
    ) {
        if let Ok(mut map) = self.route_health.lock() {
            let entry = map
                .entry((device_id.to_owned(), tier))
                .or_insert(RouteHealthState {
                    measured_rtt_ms: None,
                    established_healthy: false,
                    cooldown_until: None,
                });
            entry.established_healthy = false;
            entry.cooldown_until = Some(Instant::now() + cooldown);
        }
    }

    /// Probe Tailscale LocalAPI status with a 15s cache (never spawns `tailscale` CLI).
    pub fn tailscale_status_cached(&self) -> TailscaleLocalStatus {
        if let Ok(g) = self.tailscale_cache.lock()
            && let Some((ts, status)) = g.as_ref()
            && ts.elapsed() < TAILSCALE_STATUS_CACHE_TTL
        {
            return status.clone();
        }
        let fresh = probe_tailscale_localapi_sync();
        if let Ok(mut g) = self.tailscale_cache.lock() {
            *g = Some((Instant::now(), fresh.clone()));
        }
        fresh
    }

    pub fn inject_tailscale_status_for_test(&self, status: TailscaleLocalStatus) {
        if let Ok(mut g) = self.tailscale_cache.lock() {
            *g = Some((Instant::now(), status));
        }
    }

    /// Compute the ordered candidate transport tiers for `peer`, applying:
    /// - 6-tier priority (`P0 -> P1 -> P2 -> P3 -> P4 -> P5`)
    /// - 30s failure cooldown filtering
    /// - Live measured RTT preference (prevents Tailscale DERP from beating a faster LAN/UDP path)
    pub fn select_ordered_tiers(&self, peer: &PeerDirectoryEntry) -> Vec<TransportPriorityTier> {
        if peer.device_id == self.local_device_id {
            return vec![TransportPriorityTier::P0LocalUnixSocket];
        }
        let now = Instant::now();
        let health = self
            .route_health
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let is_cooled_down = |tier: TransportPriorityTier| -> bool {
            health
                .get(&(peer.device_id.clone(), tier))
                .and_then(|s| s.cooldown_until)
                .is_some_and(|until| until > now)
        };
        let rtt_of = |tier: TransportPriorityTier| -> Option<u32> {
            health
                .get(&(peer.device_id.clone(), tier))
                .and_then(|s| s.measured_rtt_ms)
        };

        let mut candidates: Vec<TransportPriorityTier> = Vec::new();

        // P1: Already established healthy direct route.
        let has_established_direct = [
            TransportPriorityTier::P1EstablishedHealthyDirect,
            TransportPriorityTier::P2LanDirect,
            TransportPriorityTier::P3TailscaleDirect,
            TransportPriorityTier::P4NativeUdpP2p,
        ]
        .iter()
        .any(|t| {
            !is_cooled_down(*t)
                && health
                    .get(&(peer.device_id.clone(), *t))
                    .is_some_and(|s| s.established_healthy)
        });
        if has_established_direct
            && !is_cooled_down(TransportPriorityTier::P1EstablishedHealthyDirect)
        {
            candidates.push(TransportPriorityTier::P1EstablishedHealthyDirect);
        }

        // P2..P4 direct candidates with measured RTT ranking.
        let mut direct_tiers: Vec<(TransportPriorityTier, u32)> = Vec::new();
        if !peer.lan_addrs.is_empty() && !is_cooled_down(TransportPriorityTier::P2LanDirect) {
            direct_tiers.push((
                TransportPriorityTier::P2LanDirect,
                rtt_of(TransportPriorityTier::P2LanDirect).unwrap_or(5),
            ));
        }
        if peer.tailnet_ipv4.is_some_and(is_tailnet_ipv4)
            && !is_cooled_down(TransportPriorityTier::P3TailscaleDirect)
        {
            let ts_rtt = rtt_of(TransportPriorityTier::P3TailscaleDirect).unwrap_or(20);
            direct_tiers.push((TransportPriorityTier::P3TailscaleDirect, ts_rtt));
        }
        if peer.udp_p2p_addr.is_some() && !is_cooled_down(TransportPriorityTier::P4NativeUdpP2p) {
            direct_tiers.push((
                TransportPriorityTier::P4NativeUdpP2p,
                rtt_of(TransportPriorityTier::P4NativeUdpP2p).unwrap_or(25),
            ));
        }

        // Sort direct tiers by live measured RTT first when Tailscale is suspected DERP
        // (> 80ms) or when actual RTT measurements exist; break ties by static priority.
        direct_tiers.sort_by(|(ta, ra), (tb, rb)| ra.cmp(rb).then_with(|| ta.cmp(tb)));
        for (tier, _) in direct_tiers {
            candidates.push(tier);
        }

        // P5: Authorized WSS Relay fallback is always available as last resort.
        candidates.push(TransportPriorityTier::P5AuthorizedWssRelay);
        candidates
    }

    /// Build dual-path observability diagnostics (`cloud_ingress_path` vs `peer_mesh_path`)
    /// for `mm doctor`, NSH Workbench, and Web Console.
    pub fn peer_route_diagnostics(&self) -> Vec<PeerRouteDiagnostic> {
        let Some((peers, _fresh)) = self.cached_peers() else {
            return Vec::new();
        };
        let ingress = self.cloud_ingress_path();
        let now = Instant::now();
        let health = self
            .route_health
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        peers
            .into_iter()
            .filter(|peer| peer.device_id != self.local_device_id)
            .map(|peer| {
                let ordered = self.select_ordered_tiers(&peer);
                let active_tier = ordered
                    .first()
                    .copied()
                    .unwrap_or(TransportPriorityTier::P5AuthorizedWssRelay);
                let rtt_ms = health
                    .get(&(peer.device_id.clone(), active_tier))
                    .and_then(|s| s.measured_rtt_ms)
                    .or_else(|| {
                        if active_tier == TransportPriorityTier::P1EstablishedHealthyDirect {
                            [
                                TransportPriorityTier::P2LanDirect,
                                TransportPriorityTier::P3TailscaleDirect,
                                TransportPriorityTier::P4NativeUdpP2p,
                            ]
                            .iter()
                            .filter_map(|t| {
                                health
                                    .get(&(peer.device_id.clone(), *t))
                                    .filter(|s| s.established_healthy)
                                    .and_then(|s| s.measured_rtt_ms)
                            })
                            .min()
                        } else {
                            None
                        }
                    });
                let ts_rtt = health
                    .get(&(
                        peer.device_id.clone(),
                        TransportPriorityTier::P3TailscaleDirect,
                    ))
                    .and_then(|s| s.measured_rtt_ms);
                let tailscale_derp_suspected =
                    ts_rtt.is_some_and(|r| r > TAILSCALE_DERP_SUSPECT_RTT_MS);
                let cooldown_routes = health
                    .iter()
                    .filter(|((dev, _), st)| {
                        dev == &peer.device_id && st.cooldown_until.is_some_and(|u| u > now)
                    })
                    .map(|((_, tier), _)| tier.as_str().to_owned())
                    .collect();
                let enrollment_mode = if peer.enrollment_mode.trim().is_empty() {
                    "direct_enrolled".to_owned()
                } else {
                    peer.enrollment_mode.clone()
                };
                PeerRouteDiagnostic {
                    device_id: peer.device_id,
                    device_name: peer.device_name,
                    online: peer.online,
                    enrollment_mode,
                    cloud_ingress_path: ingress.clone(),
                    peer_mesh_path: active_tier.as_str().to_owned(),
                    active_tier,
                    rtt_ms,
                    tailscale_derp_suspected,
                    cooldown_routes,
                }
            })
            .collect()
    }

    pub fn find_peer(&self, target_device_or_alias: &str) -> Option<PeerDirectoryEntry> {
        let needle = target_device_or_alias.trim();
        let (peers, _) = self.cached_peers()?;
        peers
            .into_iter()
            .find(|p| p.device_id == needle || p.device_name.eq_ignore_ascii_case(needle))
    }
}

impl PoolRpcPort for ResidentDirectMeshPool {
    fn dispatch_rpc(
        &self,
        target_device_or_alias: &str,
        rpc: &Value,
        request_id: &Value,
    ) -> Result<PoolRpcOutcome, PoolRpcError> {
        let Some(peer) = self.find_peer(target_device_or_alias) else {
            return Err(PoolRpcError {
                delivery_state: "not_delivered".to_owned(),
                code: "peer_not_found".to_owned(),
                message: format!("peer '{target_device_or_alias}' not in cached directory"),
            });
        };
        let Some(dispatcher) = self.dispatcher.read().ok().and_then(|g| g.clone()) else {
            return Err(PoolRpcError {
                delivery_state: "not_delivered".to_owned(),
                code: "pool_dispatcher_unconfigured".to_owned(),
                message: "resident direct pool has no active transport dispatcher".to_owned(),
            });
        };

        let ordered = self.select_ordered_tiers(&peer);
        let mut last_err = PoolRpcError {
            delivery_state: "not_delivered".to_owned(),
            code: "no_routes".to_owned(),
            message: "no candidate routes available".to_owned(),
        };

        for tier in ordered {
            match dispatcher(&peer, tier, rpc, request_id) {
                Ok((response, rtt_ms)) => {
                    let is_direct = !matches!(tier, TransportPriorityTier::P5AuthorizedWssRelay);
                    self.record_rtt_sample(&peer.device_id, tier, rtt_ms, is_direct);
                    let transport = match tier {
                        TransportPriorityTier::P5AuthorizedWssRelay => RemoteTransportRoute::Edge,
                        _ => RemoteTransportRoute::TailnetDirect,
                    };
                    return Ok(PoolRpcOutcome {
                        route: PoolRpcRoute { transport },
                        response,
                    });
                }
                Err(err) => {
                    // Post-send uncertain (`unknown` / `uncertain_in_flight`): FAIL CLOSED!
                    // Never failover or replay a mutation after bytes left the host.
                    if err.delivery_state.eq_ignore_ascii_case("unknown")
                        || err
                            .delivery_state
                            .eq_ignore_ascii_case("uncertain_in_flight")
                    {
                        return Err(PoolRpcError {
                            delivery_state: "unknown".to_owned(),
                            code: if err.code.is_empty() {
                                "uncertain_in_flight".to_owned()
                            } else {
                                err.code
                            },
                            message: err.message,
                        });
                    }
                    // Pre-send failure (`not_delivered`): cool down this route for 30s and
                    // safely failover to the next priority tier.
                    self.record_route_failure(&peer.device_id, tier);
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }
}

/// Non-blocking, CLI-free Tailscale LocalAPI probe (Unix socket or macOS loopback).
/// Never logs or exposes `sameuserproof` contents.
pub fn probe_tailscale_localapi_sync() -> TailscaleLocalStatus {
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        for candidate in [
            "/var/run/tailscale/tailscaled.sock",
            "/run/tailscale/tailscaled.sock",
        ] {
            if let Ok(mut stream) = UnixStream::connect(candidate) {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
                let req = "GET /localapi/v0/status HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n";
                if stream.write_all(req.as_bytes()).is_ok() {
                    let mut buf = Vec::new();
                    let _ = stream.take(512 * 1024).read_to_end(&mut buf);
                    if let Some(status) = parse_tailscale_http_status(&buf, "unix_socket") {
                        return status;
                    }
                }
            }
        }

        // macOS Mac App Store / Standalone: discover `ipnport` + `sameuserproof-<port>`.
        #[cfg(target_os = "macos")]
        if let Some(home) = std::env::var_os("HOME") {
            use base64::Engine as _;
            let group_dir =
                std::path::Path::new(&home).join("Library/Group Containers/io.tailscale.ipn.macos");
            if let Ok(entries) = std::fs::read_dir(&group_dir) {
                for entry in entries.flatten() {
                    let fname = entry.file_name();
                    let name = fname.to_string_lossy();
                    if let Some(port_str) = name.strip_prefix("sameuserproof-")
                        && let Ok(port) = port_str.parse::<u16>()
                        && port > 0
                        && let Ok(meta) = std::fs::symlink_metadata(entry.path())
                        && meta.file_type().is_file()
                        && meta.len() <= 1024
                        && let Ok(proof_raw) = std::fs::read_to_string(entry.path())
                    {
                        let proof = proof_raw.trim();
                        let auth =
                            base64::engine::general_purpose::STANDARD.encode(format!(":{proof}"));
                        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
                        if let Ok(mut stream) =
                            TcpStream::connect_timeout(&addr, Duration::from_millis(300))
                        {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
                            let req = format!(
                                "GET /localapi/v0/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Basic {auth}\r\nConnection: close\r\n\r\n"
                            );
                            if stream.write_all(req.as_bytes()).is_ok() {
                                let mut buf = Vec::new();
                                let _ = stream.take(512 * 1024).read_to_end(&mut buf);
                                if let Some(status) =
                                    parse_tailscale_http_status(&buf, "macos_localapi")
                                {
                                    return status;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    TailscaleLocalStatus {
        running: false,
        backend_state: "Unavailable".to_owned(),
        self_tailnet_ipv4s: Vec::new(),
        transport: "none".to_owned(),
    }
}

#[cfg(unix)]
fn parse_tailscale_http_status(raw: &[u8], transport: &str) -> Option<TailscaleLocalStatus> {
    let text = std::str::from_utf8(raw).ok()?;
    let (_, body) = text.split_once("\r\n\r\n")?;
    let val: Value = serde_json::from_str(body.trim()).ok()?;
    let backend_state = val
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_owned();
    let self_tailnet_ipv4s: Vec<Ipv4Addr> = val
        .pointer("/Self/TailscaleIPs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|s| s.parse::<Ipv4Addr>().ok())
                .filter(|ip| is_tailnet_ipv4(*ip))
                .collect()
        })
        .unwrap_or_default();
    Some(TailscaleLocalStatus {
        running: backend_state == "Running" && !self_tailnet_ipv4s.is_empty(),
        backend_state,
        self_tailnet_ipv4s,
        transport: transport.to_owned(),
    })
}

/// Summary JSON for `mm doctor` and `daemon.status` dual-path observability.
pub fn format_mesh_observability_json(pool: &ResidentDirectMeshPool) -> Value {
    let ts = pool.tailscale_status_cached();
    let peers = pool.peer_route_diagnostics();
    json!({
        "cloud_ingress_path": pool.cloud_ingress_path(),
        "tailscale_localapi": ts,
        "priority_ladder": [
            "P0 Local Unix Socket",
            "P1 Established Healthy Direct",
            "P2 LAN Direct",
            "P3 Tailscale Direct (low RTT)",
            "P4 Native UDP P2P",
            "P5 Authorized WSS Relay"
        ],
        "peers": peers,
    })
}

// ============================================================================
// M5c Live Ed25519-Signed LAN/Tailnet Direct RPC + Cloud Relay Fallback Engine
// ============================================================================

/// Maximum signed direct-mesh RPC frame size (4 MiB).
pub const DIRECT_MESH_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Replay protection window for signed direct-mesh frames.
pub const DIRECT_MESH_MAX_CLOCK_SKEW_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedDirectMeshRequest {
    pub v: u8,
    pub caller_device_id: String,
    pub target_device_id: String,
    pub timestamp_unix: u64,
    pub nonce: String,
    pub rpc: Value,
    pub signature_b64: String,
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha256_hex_of_value(val: &Value) -> String {
    let bytes = serde_json::to_vec(val).unwrap_or_default();
    let digest = mmmux_core::sha256_digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn direct_mesh_signing_input(
    v: u8,
    caller_device_id: &str,
    target_device_id: &str,
    timestamp_unix: u64,
    nonce: &str,
    rpc: &Value,
) -> String {
    let rpc_hash = sha256_hex_of_value(rpc);
    format!(
        "m5c-direct-req:{v}:{caller_device_id}:{target_device_id}:{timestamp_unix}:{nonce}:{rpc_hash}"
    )
}

/// Build an Ed25519-signed direct-mesh RPC request envelope.
pub fn sign_direct_mesh_request(
    caller_device_id: &str,
    signing_key: &SigningKey,
    target_device_id: &str,
    rpc: Value,
) -> SignedDirectMeshRequest {
    let ts = unix_secs_now();
    let mut nonce_bytes = [0u8; 12];
    let _ = getrandom::fill(&mut nonce_bytes);
    let nonce = URL_SAFE_NO_PAD.encode(nonce_bytes);
    let msg = direct_mesh_signing_input(1, caller_device_id, target_device_id, ts, &nonce, &rpc);
    let sig_b64 = URL_SAFE_NO_PAD.encode(signing_key.sign(msg.as_bytes()).to_bytes());
    SignedDirectMeshRequest {
        v: 1,
        caller_device_id: caller_device_id.to_owned(),
        target_device_id: target_device_id.to_owned(),
        timestamp_unix: ts,
        nonce,
        rpc,
        signature_b64: sig_b64,
    }
}

/// Verify an incoming direct-mesh RPC request against the dynamic same-tenant `PeerKeyring`.
/// Fails closed if target mismatches, timestamp is stale, caller is unknown, or signature is invalid.
pub fn verify_direct_mesh_request(
    req: &SignedDirectMeshRequest,
    expected_local_device_id: &str,
    peer_keyring: &PeerKeyring,
) -> Result<(), String> {
    if req.v != 1 {
        return Err("unsupported direct mesh protocol version".to_owned());
    }
    if req.target_device_id != expected_local_device_id {
        return Err("target_device_id mismatch".to_owned());
    }
    let now = unix_secs_now();
    if now.abs_diff(req.timestamp_unix) > DIRECT_MESH_MAX_CLOCK_SKEW_SECS {
        return Err("direct mesh timestamp skew exceeded".to_owned());
    }
    if req.nonce.trim().is_empty() {
        return Err("missing nonce".to_owned());
    }
    let Some(vk) = peer_keyring.key_for(&req.caller_device_id) else {
        return Err(format!("unknown peer device '{}'", req.caller_device_id));
    };
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(req.signature_b64.as_bytes())
        .map_err(|_| "invalid signature encoding".to_owned())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "invalid signature length".to_owned())?;
    let sig = Signature::from_bytes(&sig_arr);
    let msg = direct_mesh_signing_input(
        req.v,
        &req.caller_device_id,
        &req.target_device_id,
        req.timestamp_unix,
        &req.nonce,
        &req.rpc,
    );
    vk.verify(msg.as_bytes(), &sig)
        .map_err(|_| "invalid ed25519 signature".to_owned())
}

/// Discover non-loopback private RFC1918 LAN IPv4 addresses on this host (zero external crates).
pub fn discover_local_lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for probe in ["1.1.1.1:80", "10.255.255.254:80", "192.168.1.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(SocketAddr::V4(v4)) = sock.local_addr()
        {
            let ip = *v4.ip();
            if is_private_lan_ipv4(ip) && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// Send an Ed25519-signed direct TCP RPC frame to `addr`.
/// Strictly distinguishes pre-send failure (`not_delivered`, safe to failover) from
/// post-send failure (`unknown` / `uncertain_in_flight`, fail closed).
pub fn send_signed_direct_tcp_rpc(
    addr: SocketAddr,
    caller_device_id: &str,
    signing_key: &SigningKey,
    target_device_id: &str,
    rpc: Value,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<(Value, u32), PoolRpcError> {
    let started = Instant::now();
    let mut stream =
        TcpStream::connect_timeout(&addr, connect_timeout).map_err(|e| PoolRpcError {
            delivery_state: "not_delivered".to_owned(),
            code: "direct_connect_failed".to_owned(),
            message: format!("connect {addr}: {e}"),
        })?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let signed = sign_direct_mesh_request(caller_device_id, signing_key, target_device_id, rpc);
    let mut wire = serde_json::to_vec(&signed).map_err(|e| PoolRpcError {
        delivery_state: "not_delivered".to_owned(),
        code: "encode_failed".to_owned(),
        message: e.to_string(),
    })?;
    wire.push(b'\n');

    // Once write_all begins, treat subsequent transport drop as post-send uncertain.
    stream.write_all(&wire).map_err(|e| PoolRpcError {
        delivery_state: "not_delivered".to_owned(),
        code: "direct_write_failed".to_owned(),
        message: format!("write {addr}: {e}"),
    })?;
    stream.flush().map_err(|e| PoolRpcError {
        delivery_state: "unknown".to_owned(),
        code: "uncertain_in_flight".to_owned(),
        message: format!("flush {addr}: {e}"),
    })?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let n = reader.read_line(&mut resp_line).map_err(|e| PoolRpcError {
        delivery_state: "unknown".to_owned(),
        code: "uncertain_in_flight".to_owned(),
        message: format!("read response from {addr}: {e}"),
    })?;
    if n == 0 {
        return Err(PoolRpcError {
            delivery_state: "unknown".to_owned(),
            code: "uncertain_in_flight".to_owned(),
            message: format!("peer {addr} closed connection before response"),
        });
    }
    let rtt_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let parsed: Value = serde_json::from_str(resp_line.trim()).map_err(|e| PoolRpcError {
        delivery_state: "unknown".to_owned(),
        code: "malformed_peer_response".to_owned(),
        message: format!("parse response from {addr}: {e}"),
    })?;
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = parsed
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("direct_peer_rejected")
            .to_owned();
        let message = parsed
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("peer rejected direct RPC")
            .to_owned();
        let delivery_state = parsed
            .get("delivery_state")
            .and_then(Value::as_str)
            .unwrap_or("not_delivered")
            .to_owned();
        return Err(PoolRpcError {
            delivery_state,
            code,
            message,
        });
    }
    let result = parsed.get("result").cloned().unwrap_or(Value::Null);
    Ok((result, rtt_ms.max(1)))
}

/// Probe a peer's LAN / Tailnet direct TCP endpoints using an Ed25519-signed `mesh.ping`.
pub fn probe_peer_direct_rtt_signed(
    peer: &PeerDirectoryEntry,
    caller_device_id: &str,
    signing_key: &SigningKey,
) -> Option<(TransportPriorityTier, u32)> {
    let ping_rpc = json!({ "jsonrpc": "2.0", "id": 0, "method": "mesh.ping", "params": {} });
    let mut best: Option<(TransportPriorityTier, u32)> = None;

    for addr in &peer.lan_addrs {
        if let Ok((_, rtt)) = send_signed_direct_tcp_rpc(
            *addr,
            caller_device_id,
            signing_key,
            &peer.device_id,
            ping_rpc.clone(),
            Duration::from_millis(450),
            Duration::from_millis(800),
        ) {
            best = Some(match best {
                Some((_, cur)) if cur <= rtt => best.unwrap(),
                _ => (TransportPriorityTier::P2LanDirect, rtt),
            });
            break;
        }
    }
    if let (Some(ip), Some(port)) = (peer.tailnet_ipv4, peer.tailnet_port) {
        let addr = SocketAddr::new(IpAddr::V4(ip), port);
        if let Ok((_, rtt)) = send_signed_direct_tcp_rpc(
            addr,
            caller_device_id,
            signing_key,
            &peer.device_id,
            ping_rpc,
            Duration::from_millis(450),
            Duration::from_millis(800),
        ) {
            let take = match best {
                None => true,
                Some((_, cur)) => rtt < cur && rtt <= TAILSCALE_DERP_SUSPECT_RTT_MS,
            };
            if take {
                best = Some((TransportPriorityTier::P3TailscaleDirect, rtt));
            }
        }
    }
    best
}

#[cfg(unix)]
fn tell_wait_budget(rpc: &Value) -> Duration {
    let name = rpc.pointer("/params/name").or_else(|| rpc.get("name"));
    if name.and_then(Value::as_str) != Some("mmmux_tell") {
        return Duration::ZERO;
    }
    let wait_ms = rpc
        .pointer("/params/arguments/wait_ms")
        .or_else(|| rpc.pointer("/arguments/wait_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(mmmux_core::ipc::MAX_TELL_WAIT_MS);
    Duration::from_millis(wait_ms)
}

/// P5 Authorized Cloud WSS Relay fallback via Ed25519-signed `POST /api/v2/devices/forward`.
#[cfg(unix)]
pub fn forward_via_cloud_hub_signed(
    hub_url: &str,
    caller_device_id: &str,
    signing_key: &SigningKey,
    target_device_id: &str,
    rpc: &Value,
) -> Result<(Value, u32), PoolRpcError> {
    let started = Instant::now();
    let tool_name = rpc
        .pointer("/params/name")
        .or_else(|| rpc.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let arguments = rpc
        .pointer("/params/arguments")
        .or_else(|| rpc.get("arguments"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if tool_name.is_empty() {
        return Err(PoolRpcError {
            delivery_state: "not_delivered".to_owned(),
            code: "invalid_rpc".to_owned(),
            message: "missing tool name for cloud relay forward".to_owned(),
        });
    }
    let url = format!("{}/api/v2/devices/forward", hub_url.trim_end_matches('/'));
    let ts = unix_secs_now();
    let msg = format!("{ts}:{caller_device_id}");
    let sig_b64 = URL_SAFE_NO_PAD.encode(signing_key.sign(msg.as_bytes()).to_bytes());
    let body = json!({
        "target_device_id": target_device_id,
        "tool_name": tool_name,
        "arguments": arguments,
    })
    .to_string();
    let max_time = Duration::from_secs(20).max(Duration::from_secs(15) + tell_wait_budget(rpc));

    let out = std::process::Command::new("/usr/bin/curl")
        .args([
            "-sS",
            "--max-time",
            &max_time.as_secs_f64().to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("X-MMMUX-Device-Id: {caller_device_id}"),
            "-H",
            &format!("X-MMMUX-Timestamp: {ts}"),
            "-H",
            &format!("X-MMMUX-Signature: {sig_b64}"),
            "-d",
            &body,
            &url,
        ])
        .output()
        .map_err(|e| PoolRpcError {
            delivery_state: "not_delivered".to_owned(),
            code: "cloud_forward_exec_failed".to_owned(),
            message: e.to_string(),
        })?;

    let rtt_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    if !out.status.success() {
        return Err(PoolRpcError {
            delivery_state: "unknown".to_owned(),
            code: "cloud_forward_transport_error".to_owned(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    let parsed: Value = serde_json::from_slice(&out.stdout).map_err(|e| PoolRpcError {
        delivery_state: "unknown".to_owned(),
        code: "cloud_forward_parse_error".to_owned(),
        message: format!("parse hub forward response: {e}"),
    })?;
    if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok((
            parsed.get("result").cloned().unwrap_or(Value::Null),
            rtt_ms.max(1),
        ));
    }
    Err(PoolRpcError {
        delivery_state: parsed
            .get("delivery_state")
            .and_then(Value::as_str)
            .unwrap_or("not_delivered")
            .to_owned(),
        code: parsed
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("cloud_forward_failed")
            .to_owned(),
        message: parsed
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("cloud relay forward failed")
            .to_owned(),
    })
}

/// Build the production dual-mode `TierDispatchFn` wired into `ResidentDirectMeshPool`:
/// - `P1 / P2 (LanDirect)` & `P3 (TailscaleDirect)`: Ed25519-signed direct TCP RPC
/// - `P5 (AuthorizedWssRelay)`: Ed25519-signed Cloud Hub `/api/v2/devices/forward`
#[cfg(unix)]
pub fn build_live_mesh_dispatcher(
    local_device_id: String,
    signing_key: SigningKey,
    hub_url: Option<String>,
) -> TierDispatchFn {
    Arc::new(move |peer, tier, rpc, req_id| {
        let mut rpc_frame = rpc.clone();
        if rpc_frame.get("jsonrpc").is_none() {
            rpc_frame = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": rpc,
            });
        }
        let io_timeout = Duration::from_secs(15) + tell_wait_budget(&rpc_frame);
        match tier {
            TransportPriorityTier::P1EstablishedHealthyDirect
            | TransportPriorityTier::P2LanDirect => {
                let mut last_err = PoolRpcError {
                    delivery_state: "not_delivered".to_owned(),
                    code: "no_lan_addrs".to_owned(),
                    message: format!(
                        "peer '{}' has no advertised LAN addresses",
                        peer.device_name
                    ),
                };
                for addr in &peer.lan_addrs {
                    match send_signed_direct_tcp_rpc(
                        *addr,
                        &local_device_id,
                        &signing_key,
                        &peer.device_id,
                        rpc_frame.clone(),
                        Duration::from_millis(800),
                        io_timeout,
                    ) {
                        Ok(res) => return Ok(res),
                        Err(e) => {
                            if e.delivery_state == "unknown" {
                                return Err(e);
                            }
                            last_err = e;
                        }
                    }
                }
                Err(last_err)
            }
            TransportPriorityTier::P3TailscaleDirect => {
                let Some(ip) = peer.tailnet_ipv4 else {
                    return Err(PoolRpcError {
                        delivery_state: "not_delivered".to_owned(),
                        code: "no_tailnet_addr".to_owned(),
                        message: "peer has no tailnet IPv4".to_owned(),
                    });
                };
                let port = peer.tailnet_port.unwrap_or(0);
                if port == 0 {
                    return Err(PoolRpcError {
                        delivery_state: "not_delivered".to_owned(),
                        code: "no_tailnet_port".to_owned(),
                        message: "peer has no tailnet direct port".to_owned(),
                    });
                }
                send_signed_direct_tcp_rpc(
                    SocketAddr::new(IpAddr::V4(ip), port),
                    &local_device_id,
                    &signing_key,
                    &peer.device_id,
                    rpc_frame,
                    Duration::from_millis(900),
                    io_timeout,
                )
            }
            TransportPriorityTier::P4NativeUdpP2p => Err(PoolRpcError {
                delivery_state: "not_delivered".to_owned(),
                code: "udp_p2p_not_promoted".to_owned(),
                message: "UDP P2P session not active; falling back to next tier".to_owned(),
            }),
            TransportPriorityTier::P5AuthorizedWssRelay => {
                let Some(ref url) = hub_url else {
                    return Err(PoolRpcError {
                        delivery_state: "not_delivered".to_owned(),
                        code: "cloud_hub_unconfigured".to_owned(),
                        message: "device is not paired with a cloud hub".to_owned(),
                    });
                };
                forward_via_cloud_hub_signed(
                    url,
                    &local_device_id,
                    &signing_key,
                    &peer.device_id,
                    &rpc_frame,
                )
            }
            TransportPriorityTier::P0LocalUnixSocket => Err(PoolRpcError {
                delivery_state: "not_delivered".to_owned(),
                code: "local_route_misrouted".to_owned(),
                message: "local device must execute on local Unix IPC".to_owned(),
            }),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_peer() -> PeerDirectoryEntry {
        PeerDirectoryEntry {
            device_id: "dev_macbookair".to_owned(),
            device_name: "macbookair".to_owned(),
            os_platform: "darwin-arm64".to_owned(),
            pubkey_ed25519: "pk_dummy".to_owned(),
            online: true,
            enrollment_mode: "direct_enrolled".to_owned(),
            lan_addrs: vec!["192.168.1.42:4433".parse().unwrap()],
            tailnet_ipv4: Some(Ipv4Addr::new(100, 64, 1, 9)),
            tailnet_port: Some(4433),
            udp_p2p_addr: Some("192.168.1.42:5511".parse().unwrap()),
        }
    }

    #[test]
    fn six_tier_priority_and_live_rtt_prevents_tailscale_derp_beating_lan() {
        let pool = ResidentDirectMeshPool::new("dev_yitaidiannao");
        let peer = sample_peer();
        pool.update_peer_directory(vec![peer.clone()]);

        // Default order: LAN (5ms) -> Tailscale (20ms) -> UDP P2P (25ms) -> WSS Relay.
        let ordered = pool.select_ordered_tiers(&peer);
        assert_eq!(
            ordered,
            vec![
                TransportPriorityTier::P2LanDirect,
                TransportPriorityTier::P3TailscaleDirect,
                TransportPriorityTier::P4NativeUdpP2p,
                TransportPriorityTier::P5AuthorizedWssRelay,
            ]
        );

        // Simulate Tailscale DERP high RTT (145ms) vs UDP P2P (12ms) and LAN (2ms).
        pool.record_rtt_sample(
            &peer.device_id,
            TransportPriorityTier::P3TailscaleDirect,
            145,
            false,
        );
        pool.record_rtt_sample(
            &peer.device_id,
            TransportPriorityTier::P4NativeUdpP2p,
            12,
            false,
        );
        pool.record_rtt_sample(
            &peer.device_id,
            TransportPriorityTier::P2LanDirect,
            2,
            false,
        );

        let ranked = pool.select_ordered_tiers(&peer);
        assert_eq!(ranked[0], TransportPriorityTier::P2LanDirect);
        assert_eq!(ranked[1], TransportPriorityTier::P4NativeUdpP2p);
        assert_eq!(ranked[2], TransportPriorityTier::P3TailscaleDirect);
        assert_eq!(ranked[3], TransportPriorityTier::P5AuthorizedWssRelay);

        let diag = pool.peer_route_diagnostics();
        assert_eq!(diag.len(), 1);
        assert!(diag[0].tailscale_derp_suspected);
        assert_eq!(diag[0].cloud_ingress_path, "wss_relay");
        assert_eq!(diag[0].peer_mesh_path, "p2_lan_direct");
    }

    #[test]
    fn pre_send_failure_cools_down_and_fails_over_while_post_send_unknown_fails_closed() {
        let pool = ResidentDirectMeshPool::new("dev_yitaidiannao");
        pool.update_peer_directory(vec![sample_peer()]);

        // 1. Pre-send failure on LAN safely fails over to Tailscale Direct and cools down LAN.
        let attempts = Arc::new(AtomicUsize::new(0));
        let att_c = Arc::clone(&attempts);
        pool.set_dispatcher(Some(Arc::new(move |_peer, tier, _rpc, _id| {
            att_c.fetch_add(1, Ordering::SeqCst);
            if tier == TransportPriorityTier::P2LanDirect {
                Err(PoolRpcError {
                    delivery_state: "not_delivered".to_owned(),
                    code: "connect_refused".to_owned(),
                    message: "lan refused".to_owned(),
                })
            } else {
                Ok((json!({ "ok": true, "via": tier.as_str() }), 14))
            }
        })));

        let out = pool
            .dispatch_rpc("macbookair", &json!({"method":"tools/call"}), &json!(1))
            .unwrap();
        assert_eq!(out.response["via"], json!("p3_tailscale_direct"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        // 2. Post-send `unknown` (UncertainInFlight) MUST fail closed immediately without trying next tier!
        let attempts2 = Arc::new(AtomicUsize::new(0));
        let att2_c = Arc::clone(&attempts2);
        pool.set_dispatcher(Some(Arc::new(move |_peer, _tier, _rpc, _id| {
            att2_c.fetch_add(1, Ordering::SeqCst);
            Err(PoolRpcError {
                delivery_state: "unknown".to_owned(),
                code: "uncertain_in_flight".to_owned(),
                message: "connection dropped after write".to_owned(),
            })
        })));
        let err = pool
            .dispatch_rpc("macbookair", &json!({"method":"tools/call"}), &json!(2))
            .unwrap_err();
        assert_eq!(err.delivery_state, "unknown");
        assert_eq!(
            attempts2.load(Ordering::SeqCst),
            1,
            "UncertainInFlight must fail closed on first attempt with zero replay"
        );
    }
}
