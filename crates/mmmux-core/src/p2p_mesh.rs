//! Tun-less user-space UDP P2P mesh (`Spec §5.1–5.2`).
//!
//! - Strictly zero `utun` / `WinTun` virtual NICs and zero `sudo` / privileged ports.
//! - Mutual `Pair-Ed25519` challenge-response signature pinning (`verify_strict`) over
//!   ephemeral 32-byte session nonces so hijacked signaling cannot spoof peers.
//! - Read-only `Tailscale` (`100.64.0.0/10` CGNAT) peer address classifier.
//! - Exact failover state machine:
//!   `RelayWssActive` -> `ParallelDirectProbe` -> `DirectP2PPromoted` (2 consecutive
//!   probes `< 50ms` RTT) -> `ZeroDropWssFailover` (3 missed `500ms` heartbeats = `1.5s`)
//!   -> `RelayWssActive`, enforcing `PostSendUnknownFailClosed` on in-flight mutating
//!   frames and seamless retry on `NotDelivered` / read-only frames.

use crate::direct_pool_port::{
    CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, OwnedInFlightDedupeGuard,
    ResidentDirectPoolPort, SharedDedupeKey, SharedDedupeLookup, SharedMutationDedupeRegistry,
    canonicalize_dispatch_safety, dispatch_request_digest_b64, dispatch_with_fail_closed_fallback,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use mmmux_relay::canonical_json::canonical_bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Maximum RTT for a direct UDP probe to count toward promotion (`< 50ms`).
pub const PROMOTE_RTT_THRESHOLD: Duration = Duration::from_millis(50);
/// Consecutive fast probes required to promote `ParallelDirectProbe -> DirectP2PPromoted`.
pub const PROMOTE_CONSECUTIVE_PROBES: u32 = 2;
/// Heartbeat cadence while in `DirectP2PPromoted`.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);
/// Consecutive missed `500ms` heartbeats before failover (`3 * 500ms = 1.5s`).
pub const FAILOVER_MISSED_HEARTBEATS: u32 = 3;
/// Conservative single UDP datagram ceiling below IPv4/IPv6 max payload.
pub const MAX_UDP_PACKET_BYTES: usize = 60_000;

/// Read-only classification of a candidate peer socket address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerAddressClass {
    Loopback,
    LanPrivate,
    TailscaleCgnat,
    PublicDirect,
}

/// Return `true` if `ip` lies in Tailscale's CGNAT IPv4 range (`100.64.0.0/10`)
/// or Tailscale's ULA IPv6 prefix (`fd7a:115c:a1e0::/48`).
pub fn is_tailscale_cgnat_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 100 && (64..=127).contains(&octets[1])
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0
        }
    }
}

/// Classify a peer [`SocketAddr`] without mutating any OS network interface or route.
pub fn classify_peer_addr(addr: SocketAddr) -> PeerAddressClass {
    let ip = addr.ip();
    if ip.is_loopback() {
        return PeerAddressClass::Loopback;
    }
    if is_tailscale_cgnat_ip(ip) {
        return PeerAddressClass::TailscaleCgnat;
    }
    match ip {
        IpAddr::V4(v4) if v4.is_private() || v4.is_link_local() => PeerAddressClass::LanPrivate,
        IpAddr::V6(v6) if v6.is_unique_local() || v6.is_unicast_link_local() => {
            PeerAddressClass::LanPrivate
        }
        _ => PeerAddressClass::PublicDirect,
    }
}

/// Select the preferred [`DirectRoute`] for a peer address.
pub fn preferred_route_for_addr(addr: SocketAddr) -> DirectRoute {
    match classify_peer_addr(addr) {
        PeerAddressClass::TailscaleCgnat => DirectRoute::TailnetDirect,
        PeerAddressClass::Loopback
        | PeerAddressClass::LanPrivate
        | PeerAddressClass::PublicDirect => DirectRoute::UserSpaceEasyTier,
    }
}

/// Errors returned by the tun-less UDP P2P mesh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P2pError {
    InvalidBindPort(u16),
    Io(String),
    PacketTooLarge(usize),
    MalformedPacket(String),
    UnknownPeer(String),
    WeakKey,
    SignatureInvalid(String),
    NonceMismatch,
    ConfidentialityRequired,
    Timeout,
}

impl fmt::Display for P2pError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBindPort(port) => {
                write!(f, "privileged UDP port {port} is forbidden without sudo")
            }
            Self::Io(msg) => write!(f, "udp io error: {msg}"),
            Self::PacketTooLarge(sz) => write!(f, "udp packet size {sz} exceeds limit"),
            Self::MalformedPacket(msg) => write!(f, "malformed udp packet: {msg}"),
            Self::UnknownPeer(id) => write!(f, "unknown unpinned peer '{id}'"),
            Self::WeakKey => write!(f, "rejected weak Ed25519 verifying key"),
            Self::SignatureInvalid(msg) => write!(f, "ed25519 signature invalid: {msg}"),
            Self::NonceMismatch => write!(f, "ephemeral session nonce mismatch"),
            Self::ConfidentialityRequired => {
                write!(
                    f,
                    "non-loopback udp data channel requires payload encryption key"
                )
            }
            Self::Timeout => write!(f, "udp probe or heartbeat timed out"),
        }
    }
}

impl std::error::Error for P2pError {}

/// Local device `Pair-Ed25519` identity used to sign probes, heartbeats, and data frames.
#[derive(Clone)]
pub struct PairEd25519Identity {
    pub device_id: String,
    signing_key: SigningKey,
}

impl PairEd25519Identity {
    pub fn new(device_id: impl Into<String>, signing_key: SigningKey) -> Self {
        Self {
            device_id: device_id.into(),
            signing_key,
        }
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    pub fn pubkey_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.verifying_key().to_bytes())
    }

    fn sign_transcript(&self, transcript: &[u8]) -> String {
        let sig = self.signing_key.sign(transcript);
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    }
}

/// Pinned peer `Pair-Ed25519` public keys indexed by `device_id`.
#[derive(Debug, Clone, Default)]
pub struct PeerKeyring {
    peers: BTreeMap<String, VerifyingKey>,
}

impl PeerKeyring {
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    pub fn key_for(&self, device_id: &str) -> Option<&VerifyingKey> {
        self.peers.get(device_id)
    }

    pub fn pin_peer(
        &mut self,
        device_id: impl Into<String>,
        key: VerifyingKey,
    ) -> Result<(), P2pError> {
        if key.is_weak() {
            return Err(P2pError::WeakKey);
        }
        self.peers.insert(device_id.into(), key);
        Ok(())
    }

    pub fn verify_peer_signature(
        &self,
        device_id: &str,
        transcript: &[u8],
        signature_b64: &str,
    ) -> Result<(), P2pError> {
        let key = self
            .peers
            .get(device_id)
            .ok_or_else(|| P2pError::UnknownPeer(device_id.to_owned()))?;
        if key.is_weak() {
            return Err(P2pError::WeakKey);
        }
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(signature_b64.as_bytes())
            .map_err(|_| P2pError::SignatureInvalid("invalid base64url signature".to_owned()))?;
        let sig_raw: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| P2pError::SignatureInvalid("invalid Ed25519 signature len".to_owned()))?;
        let sig = Signature::from_bytes(&sig_raw);
        key.verify_strict(transcript, &sig)
            .map_err(|_| P2pError::SignatureInvalid("verify_strict failed".to_owned()))
    }
}

/// Generate a fresh 32-byte cryptographically random ephemeral session nonce.
pub fn generate_ephemeral_nonce_b64() -> Result<String, P2pError> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|e| P2pError::Io(format!("getrandom: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// Generate a fresh ephemeral Ed25519 [`SigningKey`] using OS randomness.
pub fn generate_ephemeral_signing_key() -> Result<SigningKey, P2pError> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| P2pError::Io(format!("getrandom: {e}")))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Derive a per-handshake `session_generation` bound to both `client_nonce_b64`
/// and `server_nonce_b64` negotiated during `Pair-Ed25519` challenge-response.
pub fn derive_session_generation(
    session_id: &str,
    client_nonce_b64: &str,
    server_nonce_b64: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"mmmux-p2p-v2:gen\0");
    hasher.update(session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(client_nonce_b64.as_bytes());
    hasher.update(b"\0");
    hasher.update(server_nonce_b64.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

fn payload_digest_b64(payload: &Value) -> Result<String, P2pError> {
    let canon =
        canonical_bytes(payload, 16).map_err(|e| P2pError::MalformedPacket(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(&canon)))
}

fn sha256_ctr_xor(key: &[u8; 32], session_generation: &str, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter: u64 = 0;
    for chunk in data.chunks(32) {
        let mut hasher = Sha256::new();
        hasher.update(b"mmmux-p2p-v2:ctr\0");
        hasher.update(key);
        hasher.update(session_generation.as_bytes());
        hasher.update(iv);
        hasher.update(counter.to_be_bytes());
        let mask = hasher.finalize();
        for (i, b) in chunk.iter().enumerate() {
            out.push(b ^ mask[i]);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn encrypt_udp_payload(
    key: &[u8; 32],
    session_generation: &str,
    plaintext: &Value,
) -> Result<Value, P2pError> {
    let mut iv = [0u8; 16];
    getrandom::getrandom(&mut iv).map_err(|e| P2pError::Io(format!("getrandom: {e}")))?;
    let bytes =
        serde_json::to_vec(plaintext).map_err(|e| P2pError::MalformedPacket(e.to_string()))?;
    let ct = sha256_ctr_xor(key, session_generation, &iv, &bytes);
    Ok(json!({
        "__mmmux_enc_v1": true,
        "iv_b64": URL_SAFE_NO_PAD.encode(iv),
        "ct_b64": URL_SAFE_NO_PAD.encode(ct),
    }))
}

fn decrypt_udp_payload(
    key: Option<&[u8; 32]>,
    session_generation: &str,
    wire: &Value,
) -> Result<Value, P2pError> {
    let is_enc = wire
        .get("__mmmux_enc_v1")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match (key, is_enc) {
        (Some(k), true) => {
            let iv_b64 = wire
                .get("iv_b64")
                .and_then(Value::as_str)
                .ok_or_else(|| P2pError::MalformedPacket("missing iv_b64".to_owned()))?;
            let ct_b64 = wire
                .get("ct_b64")
                .and_then(Value::as_str)
                .ok_or_else(|| P2pError::MalformedPacket("missing ct_b64".to_owned()))?;
            let iv_vec = URL_SAFE_NO_PAD
                .decode(iv_b64.as_bytes())
                .map_err(|_| P2pError::MalformedPacket("invalid iv_b64".to_owned()))?;
            let iv: [u8; 16] = iv_vec
                .try_into()
                .map_err(|_| P2pError::MalformedPacket("invalid iv length".to_owned()))?;
            let ct = URL_SAFE_NO_PAD
                .decode(ct_b64.as_bytes())
                .map_err(|_| P2pError::MalformedPacket("invalid ct_b64".to_owned()))?;
            let pt = sha256_ctr_xor(k, session_generation, &iv, &ct);
            serde_json::from_slice(&pt).map_err(|e| P2pError::MalformedPacket(e.to_string()))
        }
        (Some(_), false) => Err(P2pError::ConfidentialityRequired),
        (None, true) => Err(P2pError::ConfidentialityRequired),
        (None, false) => Ok(wire.clone()),
    }
}

fn ensure_udp_confidentiality_allowed(
    local_addr: SocketAddr,
    peer_addr: SocketAddr,
    has_key: bool,
) -> Result<(), P2pError> {
    if has_key || (local_addr.ip().is_loopback() && peer_addr.ip().is_loopback()) {
        Ok(())
    } else {
        Err(P2pError::ConfidentialityRequired)
    }
}

/// Authenticated UDP wire packets for user-space P2P probing, heartbeats, and data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UdpMeshPacket {
    ProbeChallenge {
        session_id: String,
        seq: u64,
        from_device_id: String,
        to_device_id: String,
        client_nonce_b64: String,
        sent_at_ms: u64,
        signature_b64: String,
    },
    ProbeResponse {
        session_id: String,
        seq: u64,
        from_device_id: String,
        to_device_id: String,
        client_nonce_b64: String,
        server_nonce_b64: String,
        echo_sent_at_ms: u64,
        signature_b64: String,
    },
    ProbeAck {
        session_id: String,
        seq: u64,
        from_device_id: String,
        to_device_id: String,
        client_nonce_b64: String,
        server_nonce_b64: String,
        signature_b64: String,
    },
    HeartbeatPing {
        session_id: String,
        seq: u64,
        from_device_id: String,
        to_device_id: String,
        nonce_b64: String,
        signature_b64: String,
    },
    HeartbeatPong {
        session_id: String,
        seq: u64,
        from_device_id: String,
        to_device_id: String,
        nonce_b64: String,
        signature_b64: String,
    },
    DataFrame {
        session_id: String,
        #[serde(default)]
        session_generation: String,
        request_id: String,
        #[serde(default)]
        attempt_token: String,
        #[serde(default)]
        request_digest: String,
        is_mutating: bool,
        from_device_id: String,
        to_device_id: String,
        payload: Value,
        signature_b64: String,
    },
    DataAck {
        session_id: String,
        #[serde(default)]
        session_generation: String,
        request_id: String,
        #[serde(default)]
        attempt_token: String,
        #[serde(default)]
        request_digest: String,
        from_device_id: String,
        to_device_id: String,
        result: Value,
        signature_b64: String,
    },
}

impl UdpMeshPacket {
    fn sender_device_id(&self) -> &str {
        match self {
            Self::ProbeChallenge { from_device_id, .. }
            | Self::ProbeResponse { from_device_id, .. }
            | Self::ProbeAck { from_device_id, .. }
            | Self::HeartbeatPing { from_device_id, .. }
            | Self::HeartbeatPong { from_device_id, .. }
            | Self::DataFrame { from_device_id, .. }
            | Self::DataAck { from_device_id, .. } => from_device_id,
        }
    }

    fn signature_b64(&self) -> &str {
        match self {
            Self::ProbeChallenge { signature_b64, .. }
            | Self::ProbeResponse { signature_b64, .. }
            | Self::ProbeAck { signature_b64, .. }
            | Self::HeartbeatPing { signature_b64, .. }
            | Self::HeartbeatPong { signature_b64, .. }
            | Self::DataFrame { signature_b64, .. }
            | Self::DataAck { signature_b64, .. } => signature_b64,
        }
    }

    fn signing_transcript(&self) -> Result<Vec<u8>, P2pError> {
        let mut buf = Vec::with_capacity(192);
        match self {
            Self::ProbeChallenge {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                client_nonce_b64,
                ..
            } => {
                buf.extend_from_slice(b"mmmux-p2p-v2:challenge\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        &seq.to_be_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        client_nonce_b64.as_bytes(),
                    ],
                );
            }
            Self::ProbeResponse {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                client_nonce_b64,
                server_nonce_b64,
                ..
            } => {
                buf.extend_from_slice(b"mmmux-p2p-v2:response\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        &seq.to_be_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        client_nonce_b64.as_bytes(),
                        server_nonce_b64.as_bytes(),
                    ],
                );
            }
            Self::ProbeAck {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                client_nonce_b64,
                server_nonce_b64,
                ..
            } => {
                buf.extend_from_slice(b"mmmux-p2p-v2:ack\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        &seq.to_be_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        client_nonce_b64.as_bytes(),
                        server_nonce_b64.as_bytes(),
                    ],
                );
            }
            Self::HeartbeatPing {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                nonce_b64,
                ..
            } => {
                buf.extend_from_slice(b"mmmux-p2p-v2:hb_ping\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        &seq.to_be_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        nonce_b64.as_bytes(),
                    ],
                );
            }
            Self::HeartbeatPong {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                nonce_b64,
                ..
            } => {
                buf.extend_from_slice(b"mmmux-p2p-v2:hb_pong\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        &seq.to_be_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        nonce_b64.as_bytes(),
                    ],
                );
            }
            Self::DataFrame {
                session_id,
                session_generation,
                request_id,
                attempt_token,
                request_digest,
                is_mutating,
                from_device_id,
                to_device_id,
                payload,
                ..
            } => {
                let canon = canonical_bytes(payload, 16)
                    .map_err(|e| P2pError::MalformedPacket(e.to_string()))?;
                buf.extend_from_slice(b"mmmux-p2p-v2:data\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        session_generation.as_bytes(),
                        request_id.as_bytes(),
                        attempt_token.as_bytes(),
                        request_digest.as_bytes(),
                        &[u8::from(*is_mutating)],
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        &canon,
                    ],
                );
            }
            Self::DataAck {
                session_id,
                session_generation,
                request_id,
                attempt_token,
                request_digest,
                from_device_id,
                to_device_id,
                result,
                ..
            } => {
                let canon = canonical_bytes(result, 16)
                    .map_err(|e| P2pError::MalformedPacket(e.to_string()))?;
                buf.extend_from_slice(b"mmmux-p2p-v2:data_ack\0");
                push_parts(
                    &mut buf,
                    &[
                        session_id.as_bytes(),
                        session_generation.as_bytes(),
                        request_id.as_bytes(),
                        attempt_token.as_bytes(),
                        request_digest.as_bytes(),
                        from_device_id.as_bytes(),
                        to_device_id.as_bytes(),
                        &canon,
                    ],
                );
            }
        }
        Ok(buf)
    }

    pub fn verify(&self, keyring: &PeerKeyring) -> Result<(), P2pError> {
        let transcript = self.signing_transcript()?;
        keyring.verify_peer_signature(self.sender_device_id(), &transcript, self.signature_b64())
    }

    pub fn encode(&self) -> Result<Vec<u8>, P2pError> {
        let bytes =
            serde_json::to_vec(self).map_err(|e| P2pError::MalformedPacket(e.to_string()))?;
        if bytes.len() > MAX_UDP_PACKET_BYTES {
            return Err(P2pError::PacketTooLarge(bytes.len()));
        }
        Ok(bytes)
    }

    pub fn decode(raw: &[u8]) -> Result<Self, P2pError> {
        if raw.len() > MAX_UDP_PACKET_BYTES {
            return Err(P2pError::PacketTooLarge(raw.len()));
        }
        serde_json::from_slice(raw).map_err(|e| P2pError::MalformedPacket(e.to_string()))
    }
}

fn push_parts(buf: &mut Vec<u8>, parts: &[&[u8]]) {
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            buf.push(0);
        }
        buf.extend_from_slice(part);
    }
}

/// Exact P2P mesh transport states (`Spec §5.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P2pMeshState {
    RelayWssActive,
    ParallelDirectProbe,
    DirectP2PPromoted,
    ZeroDropWssFailover,
}

/// Delivery phase of an in-flight frame when a P2P failover occurs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InFlightDeliveryPhase {
    NotDelivered,
    SentAwaitingAck,
}

/// In-flight cross-device frame tracked for zero-drop WSS failover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedInFlightFrame {
    pub request: CrossDeviceDispatchRequest,
    pub phase: InFlightDeliveryPhase,
}

/// Recorded state transition in [`P2pFailoverMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pTransitionRecord {
    pub from: P2pMeshState,
    pub to: P2pMeshState,
    pub reason: String,
}

/// Split reconciliation produced when `DirectP2PPromoted` fails over to WSS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverReconciliation {
    pub requeue_on_wss: Vec<CrossDeviceDispatchRequest>,
    pub fail_closed_mutating: Vec<CrossDeviceOutcome>,
}

/// Deterministic state machine driving `RelayWssActive -> ParallelDirectProbe ->
/// DirectP2PPromoted -> ZeroDropWssFailover -> RelayWssActive`.
#[derive(Debug)]
pub struct P2pFailoverMachine {
    state: P2pMeshState,
    consecutive_fast_probes: u32,
    consecutive_missed_heartbeats: u32,
    last_rtt_ms: Option<f64>,
    inflight: Vec<TrackedInFlightFrame>,
    transitions: Vec<P2pTransitionRecord>,
}

impl Default for P2pFailoverMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl P2pFailoverMachine {
    pub fn new() -> Self {
        Self {
            state: P2pMeshState::RelayWssActive,
            consecutive_fast_probes: 0,
            consecutive_missed_heartbeats: 0,
            last_rtt_ms: None,
            inflight: Vec::new(),
            transitions: Vec::new(),
        }
    }

    pub fn state(&self) -> P2pMeshState {
        self.state
    }

    pub fn last_rtt_ms(&self) -> Option<f64> {
        self.last_rtt_ms
    }

    pub fn transitions(&self) -> &[P2pTransitionRecord] {
        &self.transitions
    }

    fn transition(&mut self, to: P2pMeshState, reason: impl Into<String>) {
        if self.state != to {
            self.transitions.push(P2pTransitionRecord {
                from: self.state,
                to,
                reason: reason.into(),
            });
            self.state = to;
        }
    }

    /// Enter background UDP probing while WSS remains active.
    pub fn begin_parallel_probe(&mut self) {
        if self.state == P2pMeshState::RelayWssActive {
            self.consecutive_fast_probes = 0;
            self.transition(
                P2pMeshState::ParallelDirectProbe,
                "started background UDP probe",
            );
        }
    }

    /// Record a direct probe RTT (`None` on timeout) against an optional relay baseline.
    pub fn record_probe_result(
        &mut self,
        rtt: Option<Duration>,
        relay_rtt: Option<Duration>,
    ) -> P2pMeshState {
        if self.state == P2pMeshState::RelayWssActive {
            self.begin_parallel_probe();
        }
        match rtt {
            Some(measured)
                if measured < PROMOTE_RTT_THRESHOLD
                    && relay_rtt.is_none_or(|relay| measured < relay) =>
            {
                self.last_rtt_ms = Some(measured.as_secs_f64() * 1000.0);
                self.consecutive_fast_probes += 1;
                if self.state == P2pMeshState::ParallelDirectProbe
                    && self.consecutive_fast_probes >= PROMOTE_CONSECUTIVE_PROBES
                {
                    self.consecutive_missed_heartbeats = 0;
                    self.transition(
                        P2pMeshState::DirectP2PPromoted,
                        format!(
                            "promoted after {} consecutive probes < 50ms",
                            self.consecutive_fast_probes
                        ),
                    );
                }
            }
            _ => {
                self.consecutive_fast_probes = 0;
            }
        }
        self.state
    }

    pub fn track_inflight(&mut self, frame: TrackedInFlightFrame) {
        self.inflight.push(frame);
    }

    pub fn complete_inflight(&mut self, request_id: &str) {
        self.inflight
            .retain(|f| f.request.client_request_id != request_id);
    }

    pub fn record_heartbeat_ack(&mut self, rtt: Duration) {
        self.consecutive_missed_heartbeats = 0;
        self.last_rtt_ms = Some(rtt.as_secs_f64() * 1000.0);
    }

    /// Record a missed `500ms` heartbeat; after 3 consecutive misses (`1.5s`),
    /// fail over cleanly to `RelayWssActive` with `PostSendUnknownFailClosed`
    /// protection on mutating in-flight frames.
    pub fn record_heartbeat_miss(&mut self) -> Option<FailoverReconciliation> {
        if self.state != P2pMeshState::DirectP2PPromoted {
            return None;
        }
        self.consecutive_missed_heartbeats += 1;
        if self.consecutive_missed_heartbeats < FAILOVER_MISSED_HEARTBEATS {
            return None;
        }

        self.transition(
            P2pMeshState::ZeroDropWssFailover,
            format!(
                "missed {} consecutive {}ms heartbeats (1.5s)",
                self.consecutive_missed_heartbeats,
                HEARTBEAT_INTERVAL.as_millis()
            ),
        );

        let mut requeue_on_wss = Vec::new();
        let mut fail_closed_mutating = Vec::new();
        for frame in self.inflight.drain(..) {
            match (frame.phase, frame.request.is_mutating) {
                (InFlightDeliveryPhase::SentAwaitingAck, true) => {
                    fail_closed_mutating.push(CrossDeviceOutcome::PostSendUnknownFailClosed {
                        route: DirectRoute::UserSpaceEasyTier,
                        reason: format!(
                            "mutating frame '{}' sent before 1.5s P2P drop; fail-closed without replay",
                            frame.request.client_request_id
                        ),
                    });
                }
                (InFlightDeliveryPhase::NotDelivered, _)
                | (InFlightDeliveryPhase::SentAwaitingAck, false) => {
                    requeue_on_wss.push(frame.request);
                }
            }
        }

        self.consecutive_fast_probes = 0;
        self.consecutive_missed_heartbeats = 0;
        self.last_rtt_ms = None;
        self.transition(
            P2pMeshState::RelayWssActive,
            "zero-drop failover completed onto resident WSS",
        );

        Some(FailoverReconciliation {
            requeue_on_wss,
            fail_closed_mutating,
        })
    }
}

/// Reconcile a [`FailoverReconciliation`] against a WSS [`ResidentDirectPoolPort`].
/// `fail_closed_mutating` outcomes are preserved verbatim; `requeue_on_wss`
/// requests are dispatched seamlessly over WSS.
pub fn reconcile_with_wss_fallback(
    reconciliation: FailoverReconciliation,
    wss_port: &dyn ResidentDirectPoolPort,
) -> Vec<CrossDeviceOutcome> {
    let mut outcomes = reconciliation.fail_closed_mutating;
    for req in reconciliation.requeue_on_wss {
        outcomes.push(dispatch_with_fail_closed_fallback(wss_port, &req));
    }
    outcomes
}

/// Event emitted when a [`UserSpaceUdpMeshNode`] processes an inbound datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingMeshEvent {
    ProbeResponded {
        peer_device_id: String,
        seq: u64,
    },
    PeerMutuallyVerified {
        peer_device_id: String,
        seq: u64,
    },
    HeartbeatPongSent {
        peer_device_id: String,
        seq: u64,
    },
    DataFrameReceived {
        peer_device_id: String,
        request_id: String,
    },
    OtherPacket {
        peer_device_id: String,
    },
}

/// Handler invoked on inbound authenticated [`UdpMeshPacket::DataFrame`] packets.
/// Arguments: `(from_device_id, request_id, is_mutating, payload) -> result`.
pub type UdpDataHandler = Arc<dyn Fn(&str, &str, bool, &Value) -> Value + Send + Sync>;

const MAX_RECEIVER_DEDUPE_ENTRIES: usize = 2048;
const DEFAULT_DEDUPE_TTL_SECS: u64 = 300;

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct PendingDataAckWaiter {
    attempt_token: String,
    session_generation: String,
    request_digest: String,
    tx: oneshot::Sender<Value>,
}

struct DedupeEntry {
    request_digest: String,
    result: Option<Value>,
    expires_at_unix: u64,
}

/// Non-privileged user-space UDP node implementing mutual `Pair-Ed25519`
/// challenge-response authentication, RTT probing, and `500ms`/`1.5s` heartbeats.
pub struct UserSpaceUdpMeshNode {
    socket: UdpSocket,
    session_id: String,
    identity: PairEd25519Identity,
    pinned_peers: PeerKeyring,
    seq: AtomicU64,
    responder_gen: AtomicU64,
    next_responder_gen: AtomicU64,
    pending_challenges: Mutex<HashMap<(String, u64), (String, String)>>,
    pending_pongs: Mutex<HashMap<(String, u64, String), oneshot::Sender<()>>>,
    pending_data_acks: Mutex<HashMap<(String, String), PendingDataAckWaiter>>,
    data_handler: RwLock<Option<UdpDataHandler>>,
    confidential_key: RwLock<Option<[u8; 32]>>,
    verified_peers: Mutex<BTreeSet<String>>,
    verified_peer_sessions: Mutex<HashMap<String, String>>,
    receiver_dedupe: Mutex<HashMap<(String, String), DedupeEntry>>,
    shared_dedupe: RwLock<Option<Arc<SharedMutationDedupeRegistry>>>,
    machine: Mutex<P2pFailoverMachine>,
}

impl UserSpaceUdpMeshNode {
    /// Bind an unprivileged [`UdpSocket`] (ports `1..1024` are rejected).
    pub async fn bind_unprivileged(
        bind_addr: SocketAddr,
        session_id: impl Into<String>,
        identity: PairEd25519Identity,
        pinned_peers: PeerKeyring,
    ) -> Result<Self, P2pError> {
        let port = bind_addr.port();
        if port != 0 && port < 1024 {
            return Err(P2pError::InvalidBindPort(port));
        }
        let socket = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| P2pError::Io(e.to_string()))?;
        Ok(Self {
            socket,
            session_id: session_id.into(),
            identity,
            pinned_peers,
            seq: AtomicU64::new(0),
            responder_gen: AtomicU64::new(0),
            next_responder_gen: AtomicU64::new(1),
            pending_challenges: Mutex::new(HashMap::new()),
            pending_pongs: Mutex::new(HashMap::new()),
            pending_data_acks: Mutex::new(HashMap::new()),
            data_handler: RwLock::new(None),
            confidential_key: RwLock::new(None),
            verified_peers: Mutex::new(BTreeSet::new()),
            verified_peer_sessions: Mutex::new(HashMap::new()),
            receiver_dedupe: Mutex::new(HashMap::new()),
            shared_dedupe: RwLock::new(None),
            machine: Mutex::new(P2pFailoverMachine::new()),
        })
    }

    pub fn set_shared_dedupe(&self, dedupe: Option<Arc<SharedMutationDedupeRegistry>>) {
        if let Ok(mut g) = self.shared_dedupe.write() {
            *g = dedupe;
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn set_data_handler(&self, handler: Option<UdpDataHandler>) {
        if let Ok(mut g) = self.data_handler.write() {
            *g = handler;
        }
    }

    pub fn set_confidential_key(&self, key: Option<[u8; 32]>) {
        if let Ok(mut g) = self.confidential_key.write() {
            *g = key;
        }
    }

    pub fn active_session_generation(&self, peer_device_id: &str) -> Option<String> {
        self.verified_peer_sessions
            .lock()
            .ok()
            .and_then(|g| g.get(peer_device_id).cloned())
    }

    pub fn local_addr(&self) -> Result<SocketAddr, P2pError> {
        self.socket
            .local_addr()
            .map_err(|e| P2pError::Io(e.to_string()))
    }

    pub fn is_peer_mutually_verified(&self, peer_device_id: &str) -> bool {
        self.verified_peers
            .lock()
            .map(|g| g.contains(peer_device_id))
            .unwrap_or(false)
    }

    pub fn state(&self) -> P2pMeshState {
        self.machine
            .lock()
            .map(|m| m.state())
            .unwrap_or(P2pMeshState::RelayWssActive)
    }

    pub fn last_rtt_ms(&self) -> Option<f64> {
        self.machine.lock().ok().and_then(|m| m.last_rtt_ms())
    }

    pub fn transitions(&self) -> Vec<P2pTransitionRecord> {
        self.machine
            .lock()
            .map(|m| m.transitions().to_vec())
            .unwrap_or_default()
    }

    pub fn track_inflight(&self, frame: TrackedInFlightFrame) {
        if let Ok(mut m) = self.machine.lock() {
            m.track_inflight(frame);
        }
    }

    /// Perform one authenticated `ProbeChallenge -> ProbeResponse -> ProbeAck`
    /// exchange over UDP and feed the measured RTT into [`P2pFailoverMachine`].
    pub async fn probe_peer_once(
        &self,
        peer_device_id: &str,
        peer_addr: SocketAddr,
        probe_timeout: Duration,
        relay_rtt: Option<Duration>,
    ) -> Result<Duration, P2pError> {
        if let Ok(mut m) = self.machine.lock() {
            m.begin_parallel_probe();
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let client_nonce_b64 = generate_ephemeral_nonce_b64()?;

        let mut challenge = UdpMeshPacket::ProbeChallenge {
            session_id: self.session_id.clone(),
            seq,
            from_device_id: self.identity.device_id.clone(),
            to_device_id: peer_device_id.to_owned(),
            client_nonce_b64: client_nonce_b64.clone(),
            sent_at_ms: 0,
            signature_b64: String::new(),
        };
        let transcript = challenge.signing_transcript()?;
        let sig = self.identity.sign_transcript(&transcript);
        if let UdpMeshPacket::ProbeChallenge { signature_b64, .. } = &mut challenge {
            *signature_b64 = sig;
        }

        let encoded = challenge.encode()?;
        let started = tokio::time::Instant::now();
        self.socket
            .send_to(&encoded, peer_addr)
            .await
            .map_err(|e| P2pError::Io(e.to_string()))?;

        let mut buf = vec![0u8; MAX_UDP_PACKET_BYTES];
        let (len, _from) = tokio::time::timeout(probe_timeout, self.socket.recv_from(&mut buf))
            .await
            .map_err(|_| {
                if let Ok(mut m) = self.machine.lock() {
                    m.record_probe_result(None, relay_rtt);
                }
                P2pError::Timeout
            })?
            .map_err(|e| P2pError::Io(e.to_string()))?;

        let measured = started.elapsed();
        let reply = UdpMeshPacket::decode(&buf[..len])?;
        reply.verify(&self.pinned_peers)?;

        let server_nonce_b64 = match &reply {
            UdpMeshPacket::ProbeResponse {
                session_id,
                seq: r_seq,
                from_device_id,
                to_device_id,
                client_nonce_b64: r_cnonce,
                server_nonce_b64,
                ..
            } => {
                if session_id != &self.session_id
                    || *r_seq != seq
                    || from_device_id != peer_device_id
                    || to_device_id != &self.identity.device_id
                    || r_cnonce != &client_nonce_b64
                {
                    return Err(P2pError::NonceMismatch);
                }
                server_nonce_b64.clone()
            }
            _ => {
                return Err(P2pError::MalformedPacket(
                    "expected ProbeResponse".to_owned(),
                ));
            }
        };

        let session_gen =
            derive_session_generation(&self.session_id, &client_nonce_b64, &server_nonce_b64);
        let mut ack = UdpMeshPacket::ProbeAck {
            session_id: self.session_id.clone(),
            seq,
            from_device_id: self.identity.device_id.clone(),
            to_device_id: peer_device_id.to_owned(),
            client_nonce_b64,
            server_nonce_b64,
            signature_b64: String::new(),
        };
        let ack_transcript = ack.signing_transcript()?;
        let ack_sig = self.identity.sign_transcript(&ack_transcript);
        if let UdpMeshPacket::ProbeAck { signature_b64, .. } = &mut ack {
            *signature_b64 = ack_sig;
        }
        self.socket
            .send_to(&ack.encode()?, peer_addr)
            .await
            .map_err(|e| P2pError::Io(e.to_string()))?;

        if let Ok(mut verified) = self.verified_peers.lock() {
            verified.insert(peer_device_id.to_owned());
        }
        if let Ok(mut sessions) = self.verified_peer_sessions.lock() {
            sessions.insert(peer_device_id.to_owned(), session_gen);
        }
        if let Ok(mut m) = self.machine.lock() {
            m.record_probe_result(Some(measured), relay_rtt);
        }
        Ok(measured)
    }

    /// Receive and authenticate one inbound UDP packet, replying when valid.
    pub async fn handle_next_datagram(&self) -> Result<IncomingMeshEvent, P2pError> {
        let mut buf = vec![0u8; MAX_UDP_PACKET_BYTES];
        let (len, src_addr) = self
            .socket
            .recv_from(&mut buf)
            .await
            .map_err(|e| P2pError::Io(e.to_string()))?;
        let pkt = UdpMeshPacket::decode(&buf[..len])?;
        pkt.verify(&self.pinned_peers)?;

        match pkt {
            UdpMeshPacket::ProbeChallenge {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                client_nonce_b64,
                sent_at_ms,
                ..
            } => {
                if session_id != self.session_id || to_device_id != self.identity.device_id {
                    return Err(P2pError::NonceMismatch);
                }
                let server_nonce_b64 = generate_ephemeral_nonce_b64()?;
                if let Ok(mut pending) = self.pending_challenges.lock() {
                    pending.insert(
                        (from_device_id.clone(), seq),
                        (client_nonce_b64.clone(), server_nonce_b64.clone()),
                    );
                }
                let mut resp = UdpMeshPacket::ProbeResponse {
                    session_id,
                    seq,
                    from_device_id: self.identity.device_id.clone(),
                    to_device_id: from_device_id.clone(),
                    client_nonce_b64,
                    server_nonce_b64,
                    echo_sent_at_ms: sent_at_ms,
                    signature_b64: String::new(),
                };
                let transcript = resp.signing_transcript()?;
                let sig = self.identity.sign_transcript(&transcript);
                if let UdpMeshPacket::ProbeResponse { signature_b64, .. } = &mut resp {
                    *signature_b64 = sig;
                }
                self.socket
                    .send_to(&resp.encode()?, src_addr)
                    .await
                    .map_err(|e| P2pError::Io(e.to_string()))?;
                Ok(IncomingMeshEvent::ProbeResponded {
                    peer_device_id: from_device_id,
                    seq,
                })
            }
            UdpMeshPacket::ProbeAck {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                client_nonce_b64,
                server_nonce_b64,
                ..
            } => {
                if session_id != self.session_id || to_device_id != self.identity.device_id {
                    return Err(P2pError::NonceMismatch);
                }
                let expected = self
                    .pending_challenges
                    .lock()
                    .ok()
                    .and_then(|mut g| g.remove(&(from_device_id.clone(), seq)));
                if expected.as_ref() != Some(&(client_nonce_b64.clone(), server_nonce_b64.clone()))
                {
                    return Err(P2pError::NonceMismatch);
                }
                let session_gen = derive_session_generation(
                    &self.session_id,
                    &client_nonce_b64,
                    &server_nonce_b64,
                );
                if let Ok(mut verified) = self.verified_peers.lock() {
                    verified.insert(from_device_id.clone());
                }
                if let Ok(mut sessions) = self.verified_peer_sessions.lock() {
                    sessions.insert(from_device_id.clone(), session_gen);
                }
                Ok(IncomingMeshEvent::PeerMutuallyVerified {
                    peer_device_id: from_device_id,
                    seq,
                })
            }
            UdpMeshPacket::HeartbeatPing {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                nonce_b64,
                ..
            } => {
                if session_id != self.session_id || to_device_id != self.identity.device_id {
                    return Err(P2pError::NonceMismatch);
                }
                let mut pong = UdpMeshPacket::HeartbeatPong {
                    session_id,
                    seq,
                    from_device_id: self.identity.device_id.clone(),
                    to_device_id: from_device_id.clone(),
                    nonce_b64,
                    signature_b64: String::new(),
                };
                let transcript = pong.signing_transcript()?;
                let sig = self.identity.sign_transcript(&transcript);
                if let UdpMeshPacket::HeartbeatPong { signature_b64, .. } = &mut pong {
                    *signature_b64 = sig;
                }
                self.socket
                    .send_to(&pong.encode()?, src_addr)
                    .await
                    .map_err(|e| P2pError::Io(e.to_string()))?;
                Ok(IncomingMeshEvent::HeartbeatPongSent {
                    peer_device_id: from_device_id,
                    seq,
                })
            }
            UdpMeshPacket::HeartbeatPong {
                session_id,
                seq,
                from_device_id,
                to_device_id,
                nonce_b64,
                ..
            } => {
                if session_id == self.session_id
                    && to_device_id == self.identity.device_id
                    && let Ok(mut pending) = self.pending_pongs.lock()
                    && let Some(tx) = pending.remove(&(from_device_id.clone(), seq, nonce_b64))
                {
                    let _ = tx.send(());
                }
                Ok(IncomingMeshEvent::OtherPacket {
                    peer_device_id: from_device_id,
                })
            }
            UdpMeshPacket::DataFrame {
                session_id,
                session_generation,
                request_id,
                attempt_token,
                request_digest,
                is_mutating,
                from_device_id,
                to_device_id,
                payload,
                ..
            } => {
                if session_id != self.session_id || to_device_id != self.identity.device_id {
                    return Err(P2pError::NonceMismatch);
                }
                let expected_gen = self
                    .verified_peer_sessions
                    .lock()
                    .ok()
                    .and_then(|g| g.get(&from_device_id).cloned());
                if expected_gen.as_deref() != Some(session_generation.as_str())
                    || session_generation.is_empty()
                {
                    return Err(P2pError::NonceMismatch);
                }

                let conf_key = self.confidential_key.read().ok().and_then(|g| *g);
                let local_addr = self.local_addr()?;
                ensure_udp_confidentiality_allowed(local_addr, src_addr, conf_key.is_some())?;
                let plaintext_payload =
                    decrypt_udp_payload(conf_key.as_ref(), &session_generation, &payload)?;
                let computed_digest = payload_digest_b64(&plaintext_payload)?;
                if computed_digest != request_digest {
                    return Err(P2pError::MalformedPacket(
                        "data frame request_digest mismatch".to_owned(),
                    ));
                }
                if plaintext_payload
                    .get("origin_taint")
                    .and_then(Value::as_str)
                    == Some("hosted_cloud_relay")
                {
                    return Err(P2pError::MalformedPacket(
                        "hosted_secondary_hop_forbidden".to_owned(),
                    ));
                }
                let plain_cid = plaintext_payload
                    .get("client_request_id")
                    .and_then(Value::as_str)
                    .map(str::trim);
                if let Some(p_cid) = plain_cid
                    && p_cid != request_id.trim()
                {
                    return Err(P2pError::MalformedPacket(
                        "outer request_id mismatches plaintext client_request_id".to_owned(),
                    ));
                }
                let inner_method = plaintext_payload
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let inner_payload = plaintext_payload.get("payload").unwrap_or(&Value::Null);
                let declared_dedupe_kind = plaintext_payload
                    .get("required_dedupe_kind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let wire_req_check = CrossDeviceDispatchRequest {
                    target_device_or_alias: self.identity.device_id.clone(),
                    client_request_id: request_id.clone(),
                    is_mutating,
                    required_dedupe_kind: declared_dedupe_kind.to_owned(),
                    method: inner_method.to_owned(),
                    payload: inner_payload.clone(),
                };
                let safety = crate::direct_pool_port::canonicalize_dispatch_safety(&wire_req_check)
                    .map_err(P2pError::MalformedPacket)?;
                let derived_mutating = safety.is_mutating;
                if derived_mutating
                    && (request_id.trim().is_empty()
                        || !plain_cid.is_some_and(|p| !p.is_empty() && p == request_id.trim()))
                {
                    return Err(P2pError::MalformedPacket(
                        "mutating UDP frame requires matching non-empty plaintext client_request_id"
                            .to_owned(),
                    ));
                }

                let handler = self.data_handler.read().ok().and_then(|g| g.clone());
                if let Some(cb) = handler {
                    let now_unix = current_unix_secs();
                    let shared_reg = self.shared_dedupe.read().ok().and_then(|g| g.clone());
                    let canonical_req_id = safety
                        .business_id
                        .clone()
                        .unwrap_or_else(|| request_id.trim().to_owned());
                    let reply_plain_opt = if derived_mutating && let Some(reg) = shared_reg {
                        let dedupe_key = SharedDedupeKey::try_new(
                            "local",
                            format!("p2p_peer:{from_device_id}"),
                            &self.identity.device_id,
                            &safety.canonical_tool_name,
                            &canonical_req_id,
                        )
                        .map_err(P2pError::MalformedPacket)?;
                        let canonical_digest =
                            dispatch_request_digest_b64(inner_method, inner_payload);
                        match reg.begin_or_lookup_key(&dedupe_key, &canonical_digest, now_unix) {
                            SharedDedupeLookup::Proceed => {
                                let mut guard = OwnedInFlightDedupeGuard::new(reg, dedupe_key);
                                guard.mark_side_effect_started();
                                let res = cb(
                                    &from_device_id,
                                    &request_id,
                                    derived_mutating,
                                    &plaintext_payload,
                                );
                                guard.complete(res.clone(), current_unix_secs());
                                Some(res)
                            }
                            SharedDedupeLookup::InFlightDuplicate => None,
                            SharedDedupeLookup::ReplayCached(cached) => Some(cached),
                            SharedDedupeLookup::Conflict(msg) => Some(json!({
                                "ok": false,
                                "code": "dedupe_conflict",
                                "message": msg
                            })),
                            SharedDedupeLookup::UnknownPostSend(reason) => Some(json!({
                                "ok": false,
                                "code": "post_send_unknown_fail_closed",
                                "message": reason
                            })),
                            SharedDedupeLookup::CapacityExhausted => Some(json!({
                                "ok": false,
                                "code": "dedupe_capacity_exhausted",
                                "message": "receiver dedupe cache full of unexpired entries"
                            })),
                        }
                    } else {
                        enum DedupeAction {
                            ExecuteNew,
                            ReplayCached(Value),
                            Conflict,
                            CapacityExhausted,
                            InFlightIgnore,
                        }
                        let dedupe_key = (session_generation.clone(), canonical_req_id);
                        let action = {
                            let mut dedupe = self.receiver_dedupe.lock().map_err(|_| {
                                P2pError::Io("poisoned receiver_dedupe lock".to_owned())
                            })?;
                            let mut allow_insert = true;
                            if let Some(existing) = dedupe.get(&dedupe_key) {
                                let expired_completed = existing.result.is_some()
                                    && now_unix >= existing.expires_at_unix;
                                if !expired_completed {
                                    allow_insert = false;
                                } else {
                                    dedupe.remove(&dedupe_key);
                                }
                            }
                            if !allow_insert {
                                let existing = dedupe.get(&dedupe_key).unwrap();
                                if existing.request_digest != request_digest {
                                    DedupeAction::Conflict
                                } else if let Some(cached) = &existing.result {
                                    DedupeAction::ReplayCached(cached.clone())
                                } else {
                                    DedupeAction::InFlightIgnore
                                }
                            } else {
                                if dedupe.len() >= MAX_RECEIVER_DEDUPE_ENTRIES {
                                    dedupe.retain(|_, v| {
                                        v.result.is_none() || now_unix < v.expires_at_unix
                                    });
                                }
                                if dedupe.len() >= MAX_RECEIVER_DEDUPE_ENTRIES {
                                    DedupeAction::CapacityExhausted
                                } else {
                                    dedupe.insert(
                                        dedupe_key.clone(),
                                        DedupeEntry {
                                            request_digest: request_digest.clone(),
                                            result: None,
                                            expires_at_unix: now_unix + DEFAULT_DEDUPE_TTL_SECS,
                                        },
                                    );
                                    DedupeAction::ExecuteNew
                                }
                            }
                        };

                        match action {
                            DedupeAction::InFlightIgnore => None,
                            DedupeAction::ReplayCached(cached) => Some(cached),
                            DedupeAction::Conflict => Some(json!({
                                "ok": false,
                                "code": "dedupe_conflict",
                                "message": "conflicting payload for existing request_id"
                            })),
                            DedupeAction::CapacityExhausted => Some(json!({
                                "ok": false,
                                "code": "dedupe_capacity_exhausted",
                                "message": "receiver dedupe cache full of unexpired entries"
                            })),
                            DedupeAction::ExecuteNew => {
                                let res = cb(
                                    &from_device_id,
                                    &request_id,
                                    derived_mutating,
                                    &plaintext_payload,
                                );
                                if let Ok(mut dedupe) = self.receiver_dedupe.lock()
                                    && let Some(entry) = dedupe.get_mut(&dedupe_key)
                                {
                                    entry.result = Some(res.clone());
                                    entry.expires_at_unix =
                                        current_unix_secs() + DEFAULT_DEDUPE_TTL_SECS;
                                }
                                Some(res)
                            }
                        }
                    };

                    if let Some(reply_plain) = reply_plain_opt {
                        let wire_result = match conf_key.as_ref() {
                            Some(k) => encrypt_udp_payload(k, &session_generation, &reply_plain)?,
                            None => reply_plain,
                        };
                        let mut ack = UdpMeshPacket::DataAck {
                            session_id,
                            session_generation,
                            request_id: request_id.clone(),
                            attempt_token,
                            request_digest,
                            from_device_id: self.identity.device_id.clone(),
                            to_device_id: from_device_id.clone(),
                            result: wire_result,
                            signature_b64: String::new(),
                        };
                        let transcript = ack.signing_transcript()?;
                        let sig = self.identity.sign_transcript(&transcript);
                        if let UdpMeshPacket::DataAck { signature_b64, .. } = &mut ack {
                            *signature_b64 = sig;
                        }
                        self.socket
                            .send_to(&ack.encode()?, src_addr)
                            .await
                            .map_err(|e| P2pError::Io(e.to_string()))?;
                    }
                }
                Ok(IncomingMeshEvent::DataFrameReceived {
                    peer_device_id: from_device_id,
                    request_id,
                })
            }
            UdpMeshPacket::DataAck {
                session_id,
                session_generation,
                request_id,
                attempt_token,
                request_digest,
                from_device_id,
                to_device_id,
                result,
                ..
            } => {
                if session_id == self.session_id && to_device_id == self.identity.device_id {
                    let conf_key = self.confidential_key.read().ok().and_then(|g| *g);
                    let local_addr = self.local_addr()?;
                    if ensure_udp_confidentiality_allowed(local_addr, src_addr, conf_key.is_some())
                        .is_ok()
                        && let Ok(plain_result) =
                            decrypt_udp_payload(conf_key.as_ref(), &session_generation, &result)
                        && let Ok(mut pending) = self.pending_data_acks.lock()
                    {
                        let key = (from_device_id.clone(), request_id);
                        let matched = pending.get(&key).is_some_and(|w| {
                            w.session_generation == session_generation
                                && w.attempt_token == attempt_token
                                && w.request_digest == request_digest
                        });
                        if matched && let Some(waiter) = pending.remove(&key) {
                            let _ = waiter.tx.send(plain_result);
                        }
                    }
                }
                Ok(IncomingMeshEvent::OtherPacket {
                    peer_device_id: from_device_id,
                })
            }
            other => Ok(IncomingMeshEvent::OtherPacket {
                peer_device_id: other.sender_device_id().to_owned(),
            }),
        }
    }

    /// Spawn a background responder loop until `shutdown_rx` becomes `true`.
    pub fn serve_until_shutdown(
        self: Arc<Self>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        struct ResponderGuard {
            node: Arc<UserSpaceUdpMeshNode>,
            gen_id: u64,
        }
        impl Drop for ResponderGuard {
            fn drop(&mut self) {
                if self
                    .node
                    .responder_gen
                    .compare_exchange(self.gen_id, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    if let Ok(mut g) = self.node.pending_pongs.lock() {
                        g.clear();
                    }
                    if let Ok(mut g) = self.node.pending_data_acks.lock() {
                        g.clear();
                    }
                }
            }
        }

        let gen_id = self.next_responder_gen.fetch_add(1, Ordering::Relaxed);
        self.responder_gen.store(gen_id, Ordering::Release);
        let guard = ResponderGuard {
            node: Arc::clone(&self),
            gen_id,
        };
        tokio::spawn(async move {
            let _guard = guard;
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = self.handle_next_datagram() => {}
                }
            }
        })
    }

    /// Send one `500ms` heartbeat ping and await pong; on 3 consecutive misses
    /// (`1.5s`), demote cleanly to `RelayWssActive` and return [`FailoverReconciliation`].
    pub async fn run_heartbeat_once(
        &self,
        peer_device_id: &str,
        peer_addr: SocketAddr,
    ) -> Result<Option<FailoverReconciliation>, P2pError> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let nonce_b64 = generate_ephemeral_nonce_b64()?;

        let mut ping = UdpMeshPacket::HeartbeatPing {
            session_id: self.session_id.clone(),
            seq,
            from_device_id: self.identity.device_id.clone(),
            to_device_id: peer_device_id.to_owned(),
            nonce_b64: nonce_b64.clone(),
            signature_b64: String::new(),
        };
        let transcript = ping.signing_transcript()?;
        let sig = self.identity.sign_transcript(&transcript);
        if let UdpMeshPacket::HeartbeatPing { signature_b64, .. } = &mut ping {
            *signature_b64 = sig;
        }
        let encoded = ping.encode()?;
        let started = tokio::time::Instant::now();

        if self.responder_gen.load(Ordering::Acquire) != 0 {
            let (tx, rx) = oneshot::channel();
            let key = (peer_device_id.to_owned(), seq, nonce_b64);
            if let Ok(mut pending) = self.pending_pongs.lock() {
                pending.insert(key.clone(), tx);
            }
            if let Err(e) = self.socket.send_to(&encoded, peer_addr).await {
                if let Ok(mut pending) = self.pending_pongs.lock() {
                    pending.remove(&key);
                }
                return Err(P2pError::Io(e.to_string()));
            }
            match tokio::time::timeout(HEARTBEAT_INTERVAL, rx).await {
                Ok(Ok(())) => {
                    let rtt = started.elapsed();
                    if let Ok(mut m) = self.machine.lock() {
                        m.record_heartbeat_ack(rtt);
                    }
                    return Ok(None);
                }
                _ => {
                    if let Ok(mut pending) = self.pending_pongs.lock() {
                        pending.remove(&key);
                    }
                    let reconciliation = self
                        .machine
                        .lock()
                        .map_err(|_| P2pError::Io("poisoned machine lock".to_owned()))?
                        .record_heartbeat_miss();
                    return Ok(reconciliation);
                }
            }
        }

        self.socket
            .send_to(&encoded, peer_addr)
            .await
            .map_err(|e| P2pError::Io(e.to_string()))?;

        let deadline = tokio::time::Instant::now() + HEARTBEAT_INTERVAL;
        let mut buf = vec![0u8; MAX_UDP_PACKET_BYTES];
        loop {
            let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                let reconciliation = self
                    .machine
                    .lock()
                    .map_err(|_| P2pError::Io("poisoned machine lock".to_owned()))?
                    .record_heartbeat_miss();
                return Ok(reconciliation);
            };
            match tokio::time::timeout(remaining, self.socket.recv_from(&mut buf)).await {
                Ok(Ok((len, _))) => {
                    let rtt = started.elapsed();
                    let pkt = UdpMeshPacket::decode(&buf[..len])?;
                    pkt.verify(&self.pinned_peers)?;
                    if let UdpMeshPacket::HeartbeatPong {
                        session_id,
                        seq: r_seq,
                        from_device_id,
                        nonce_b64: r_nonce,
                        ..
                    } = pkt
                        && session_id == self.session_id
                        && r_seq == seq
                        && from_device_id == peer_device_id
                        && r_nonce == nonce_b64
                    {
                        if let Ok(mut m) = self.machine.lock() {
                            m.record_heartbeat_ack(rtt);
                        }
                        return Ok(None);
                    }
                }
                Ok(Err(e)) => return Err(P2pError::Io(e.to_string())),
                Err(_) => {
                    let reconciliation = self
                        .machine
                        .lock()
                        .map_err(|_| P2pError::Io("poisoned machine lock".to_owned()))?
                        .record_heartbeat_miss();
                    return Ok(reconciliation);
                }
            }
        }
    }

    /// Dispatch a signed `Pair-Ed25519` [`UdpMeshPacket::DataFrame`] over UDP to a
    /// promoted peer while enforcing [`IngressAuthority::allows_secondary_cross_device_hop`].
    pub async fn dispatch_data_rpc_with_authority(
        &self,
        peer_device_id: &str,
        peer_addr: SocketAddr,
        req: &CrossDeviceDispatchRequest,
        ack_timeout: Duration,
        authority: &mmmux_proto::authz::IngressAuthority,
    ) -> CrossDeviceOutcome {
        let route = preferred_route_for_addr(peer_addr);
        if !authority.allows_secondary_cross_device_hop() {
            return CrossDeviceOutcome::NotDelivered {
                route,
                reason: "hosted_secondary_hop_forbidden: secondary cross-device forwarding from HostedCloudRelay is forbidden".to_owned(),
            };
        }
        self.dispatch_data_rpc(peer_device_id, peer_addr, req, ack_timeout)
            .await
    }

    /// Dispatch a signed `Pair-Ed25519` [`UdpMeshPacket::DataFrame`] over UDP to a
    /// promoted peer and await its [`UdpMeshPacket::DataAck`].
    ///
    /// - Pre-send checks or `send_to` errors return `NotDelivered` (safe to fall back).
    /// - Post-send timeout on a mutating request returns `PostSendUnknownFailClosed`
    ///   (NEVER replayed onto Tailnet/Edge/WSS).
    pub async fn dispatch_data_rpc(
        &self,
        peer_device_id: &str,
        peer_addr: SocketAddr,
        req: &CrossDeviceDispatchRequest,
        ack_timeout: Duration,
    ) -> CrossDeviceOutcome {
        let route = preferred_route_for_addr(peer_addr);
        let safety = match canonicalize_dispatch_safety(req) {
            Ok(s) => s,
            Err(reason) => return CrossDeviceOutcome::NotDelivered { route, reason },
        };
        if self.state() != P2pMeshState::DirectP2PPromoted
            || !self.is_peer_mutually_verified(peer_device_id)
        {
            return CrossDeviceOutcome::NotDelivered {
                route,
                reason: "peer not promoted to DirectP2PPromoted".to_owned(),
            };
        }
        let Some(session_generation) = self.active_session_generation(peer_device_id) else {
            return CrossDeviceOutcome::NotDelivered {
                route,
                reason: "peer has no active negotiated session_generation".to_owned(),
            };
        };

        let conf_key = self.confidential_key.read().ok().and_then(|g| *g);
        let local_addr = match self.local_addr() {
            Ok(a) => a,
            Err(e) => {
                return CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: format!("udp local_addr: {e}"),
                };
            }
        };
        if let Err(e) =
            ensure_udp_confidentiality_allowed(local_addr, peer_addr, conf_key.is_some())
        {
            return CrossDeviceOutcome::NotDelivered {
                route,
                reason: e.to_string(),
            };
        }

        let attempt_token = match generate_ephemeral_nonce_b64() {
            Ok(tok) => tok,
            Err(e) => {
                return CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: format!("attempt token: {e}"),
                };
            }
        };

        let plain_payload = json!({
            "method": req.method,
            "client_request_id": req.client_request_id,
            "required_dedupe_kind": safety.required_dedupe_kind,
            "payload": req.payload,
        });
        let request_digest = match payload_digest_b64(&plain_payload) {
            Ok(d) => d,
            Err(e) => {
                return CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: format!("digest udp payload: {e}"),
                };
            }
        };
        let wire_payload = match conf_key.as_ref() {
            Some(k) => match encrypt_udp_payload(k, &session_generation, &plain_payload) {
                Ok(w) => w,
                Err(e) => {
                    return CrossDeviceOutcome::NotDelivered {
                        route,
                        reason: format!("encrypt udp payload: {e}"),
                    };
                }
            },
            None => plain_payload,
        };

        let mut frame = UdpMeshPacket::DataFrame {
            session_id: self.session_id.clone(),
            session_generation: session_generation.clone(),
            request_id: req.client_request_id.clone(),
            attempt_token: attempt_token.clone(),
            request_digest: request_digest.clone(),
            is_mutating: req.is_mutating,
            from_device_id: self.identity.device_id.clone(),
            to_device_id: peer_device_id.to_owned(),
            payload: wire_payload,
            signature_b64: String::new(),
        };
        let encoded = match frame.signing_transcript().and_then(|t| {
            let sig = self.identity.sign_transcript(&t);
            if let UdpMeshPacket::DataFrame { signature_b64, .. } = &mut frame {
                *signature_b64 = sig;
            }
            frame.encode()
        }) {
            Ok(bytes) => bytes,
            Err(e) => {
                return CrossDeviceOutcome::NotDelivered {
                    route,
                    reason: format!("encode udp data frame: {e}"),
                };
            }
        };

        let waiter_key = (peer_device_id.to_owned(), req.client_request_id.clone());
        let rx_opt = if self.responder_gen.load(Ordering::Acquire) != 0 {
            let (tx, rx) = oneshot::channel();
            let mut pending = match self.pending_data_acks.lock() {
                Ok(g) => g,
                Err(_) => {
                    return CrossDeviceOutcome::NotDelivered {
                        route,
                        reason: "poisoned pending_data_acks lock".to_owned(),
                    };
                }
            };
            if pending.contains_key(&waiter_key) {
                return CrossDeviceOutcome::InFlightDuplicate {
                    route,
                    reason: format!(
                        "concurrent duplicate request_id '{}' already awaiting DataAck",
                        req.client_request_id
                    ),
                };
            }
            pending.insert(
                waiter_key.clone(),
                PendingDataAckWaiter {
                    attempt_token: attempt_token.clone(),
                    session_generation: session_generation.clone(),
                    request_digest: request_digest.clone(),
                    tx,
                },
            );
            Some(rx)
        } else {
            None
        };

        if let Err(e) = self.socket.send_to(&encoded, peer_addr).await {
            if rx_opt.is_some()
                && let Ok(mut pending) = self.pending_data_acks.lock()
                && pending
                    .get(&waiter_key)
                    .is_some_and(|w| w.attempt_token == attempt_token)
            {
                pending.remove(&waiter_key);
            }
            return CrossDeviceOutcome::NotDelivered {
                route,
                reason: format!("udp send_to failed before delivery: {e}"),
            };
        }

        if let Ok(mut m) = self.machine.lock() {
            m.track_inflight(TrackedInFlightFrame {
                request: req.clone(),
                phase: InFlightDeliveryPhase::SentAwaitingAck,
            });
        }

        let ack_res: Option<Value> = if let Some(rx) = rx_opt {
            match tokio::time::timeout(ack_timeout, rx).await {
                Ok(Ok(val)) => Some(val),
                _ => {
                    if let Ok(mut pending) = self.pending_data_acks.lock()
                        && pending
                            .get(&waiter_key)
                            .is_some_and(|w| w.attempt_token == attempt_token)
                    {
                        pending.remove(&waiter_key);
                    }
                    None
                }
            }
        } else {
            let deadline = tokio::time::Instant::now() + ack_timeout;
            let mut buf = vec![0u8; MAX_UDP_PACKET_BYTES];
            loop {
                let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
                    break None;
                };
                match tokio::time::timeout(rem, self.socket.recv_from(&mut buf)).await {
                    Ok(Ok((len, src_addr))) => {
                        let Ok(pkt) = UdpMeshPacket::decode(&buf[..len]) else {
                            continue;
                        };
                        if pkt.verify(&self.pinned_peers).is_err() {
                            continue;
                        }
                        if let UdpMeshPacket::DataAck {
                            session_id,
                            session_generation: ack_gen,
                            request_id,
                            attempt_token: ack_tok,
                            request_digest: ack_dig,
                            from_device_id,
                            to_device_id,
                            result,
                            ..
                        } = pkt
                            && session_id == self.session_id
                            && ack_gen == session_generation
                            && request_id == req.client_request_id
                            && ack_tok == attempt_token
                            && ack_dig == request_digest
                            && from_device_id == peer_device_id
                            && to_device_id == self.identity.device_id
                            && ensure_udp_confidentiality_allowed(
                                local_addr,
                                src_addr,
                                conf_key.is_some(),
                            )
                            .is_ok()
                            && let Ok(plain) =
                                decrypt_udp_payload(conf_key.as_ref(), &ack_gen, &result)
                        {
                            break Some(plain);
                        }
                    }
                    _ => break None,
                }
            }
        };

        if let Ok(mut m) = self.machine.lock() {
            m.complete_inflight(&req.client_request_id);
        }

        match ack_res {
            Some(result) => CrossDeviceOutcome::Delivered { route, result },
            None if req.is_mutating => CrossDeviceOutcome::PostSendUnknownFailClosed {
                route,
                reason: format!(
                    "mutating udp p2p request '{}' timed out awaiting DataAck after send; fail-closed without replay",
                    req.client_request_id
                ),
            },
            None => CrossDeviceOutcome::NotDelivered {
                route,
                reason: format!(
                    "read-only udp p2p request '{}' timed out awaiting DataAck; eligible for fallback",
                    req.client_request_id
                ),
            },
        }
    }
}
