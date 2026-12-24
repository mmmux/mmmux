//! Protocol v2 control frames (`hello_v2`, `entitlement_push_v2`,
//! `p2p_signal_v2`, `approval_hold_v2`) and strict DIY single-tenant guards.

use crate::pty_attach::PtyAttachFrameV2;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Protocol version spoken by v2-capable clients and `mmmux-cloud`.
pub const PROTOCOL_VERSION_V2: u16 = 2;

/// Canonical 1 MiB single-frame wire budget inherited from Relay v1.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Connection mode selected by the workstation runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectMode {
    ManagedCloud,
    DiyCloudflare,
}

/// Machine-readable protocol and validation error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtoErrorCode {
    DiySingleDeviceOnly,
    FrameTooLarge,
    InvalidField,
    UnsupportedProtocolVersion,
    SignatureInvalid,
    UnknownKeyId,
    TicketExpired,
    InvalidEnvelope,
    CreditExceeded,
}

impl ProtoErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DiySingleDeviceOnly => "diy_single_device_only",
            Self::FrameTooLarge => "frame_too_large",
            Self::InvalidField => "invalid_field",
            Self::UnsupportedProtocolVersion => "unsupported_protocol_version",
            Self::SignatureInvalid => "signature_invalid",
            Self::UnknownKeyId => "unknown_key_id",
            Self::TicketExpired => "ticket_expired",
            Self::InvalidEnvelope => "invalid_envelope",
            Self::CreditExceeded => "credit_exceeded",
        }
    }
}

/// Structured error returned by v2 frame and entitlement validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoError {
    pub code: ProtoErrorCode,
    pub message: String,
}

impl ProtoError {
    pub fn new(code: ProtoErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ProtoError {}

/// Bidirectional v2 session handshake payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloV2 {
    pub protocol_version: u16,
    pub device_id: String,
    pub pubkey_ed25519: String,
    pub client_version: String,
    pub os_arch: String,
    pub connect_mode: ConnectMode,
    pub device_rank: u32,
    #[serde(default)]
    pub p2p_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_entitlement_jti: Option<String>,
}

/// Real-time server-to-client entitlement hot-unlock frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntitlementPushV2 {
    pub protocol_version: u16,
    pub tenant_id: String,
    pub entitlement_envelope: String,
    pub issued_at_unix: u64,
}

/// Peer-to-peer NAT traversal / mesh signaling frame (managed Pro only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct P2pSignalV2 {
    pub protocol_version: u16,
    pub tenant_id: String,
    pub from_device_id: String,
    pub to_device_id: String,
    pub candidate_endpoints: Vec<String>,
    pub noise_pubkey: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derp_region: Option<String>,
}

/// Client-to-caller asynchronous approval hold heartbeat frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalHoldV2 {
    pub protocol_version: u16,
    pub request_id: String,
    pub approval_id: String,
    pub expires_in_sec: u32,
}

/// Top-level tagged v2 control frame envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlFrameV2 {
    HelloV2(HelloV2),
    EntitlementPushV2(EntitlementPushV2),
    P2pSignalV2(P2pSignalV2),
    ApprovalHoldV2(ApprovalHoldV2),
    PtyAttachV2(PtyAttachFrameV2),
}

impl ControlFrameV2 {
    /// Validate protocol version, field bounds, and DIY single-tenant invariants.
    pub fn validate(&self, session_mode: ConnectMode) -> Result<(), ProtoError> {
        match self {
            Self::HelloV2(h) => {
                check_v2(h.protocol_version)?;
                require_non_empty(&h.device_id, "device_id")?;
                require_non_empty(&h.pubkey_ed25519, "pubkey_ed25519")?;
                require_non_empty(&h.client_version, "client_version")?;
                require_non_empty(&h.os_arch, "os_arch")?;
                if h.device_rank == 0 {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "device_rank must be >= 1",
                    ));
                }
                if h.connect_mode == ConnectMode::DiyCloudflare {
                    if h.device_rank > 1 {
                        return Err(ProtoError::new(
                            ProtoErrorCode::DiySingleDeviceOnly,
                            "diy_cloudflare mode restricts device_rank to 1",
                        ));
                    }
                    if !h.p2p_capabilities.is_empty() {
                        return Err(ProtoError::new(
                            ProtoErrorCode::DiySingleDeviceOnly,
                            "diy_cloudflare mode forbids p2p_capabilities",
                        ));
                    }
                }
                Ok(())
            }
            Self::EntitlementPushV2(p) => {
                check_v2(p.protocol_version)?;
                require_non_empty(&p.tenant_id, "tenant_id")?;
                require_non_empty(&p.entitlement_envelope, "entitlement_envelope")?;
                Ok(())
            }
            Self::P2pSignalV2(sig) => {
                check_v2(sig.protocol_version)?;
                if session_mode == ConnectMode::DiyCloudflare {
                    return Err(ProtoError::new(
                        ProtoErrorCode::DiySingleDeviceOnly,
                        "p2p_signal_v2 is forbidden in diy_cloudflare mode",
                    ));
                }
                require_non_empty(&sig.tenant_id, "tenant_id")?;
                require_non_empty(&sig.from_device_id, "from_device_id")?;
                require_non_empty(&sig.to_device_id, "to_device_id")?;
                require_non_empty(&sig.noise_pubkey, "noise_pubkey")?;
                if sig.candidate_endpoints.is_empty() || sig.candidate_endpoints.len() > 32 {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "candidate_endpoints must contain 1..=32 entries",
                    ));
                }
                Ok(())
            }
            Self::ApprovalHoldV2(hold) => {
                check_v2(hold.protocol_version)?;
                require_non_empty(&hold.request_id, "request_id")?;
                require_non_empty(&hold.approval_id, "approval_id")?;
                if hold.expires_in_sec == 0 || hold.expires_in_sec > 3600 {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "expires_in_sec must be within 1..=3600",
                    ));
                }
                Ok(())
            }
            Self::PtyAttachV2(pty) => pty.validate(),
        }
    }
}

/// Validate and serialize a v2 control frame within the 1 MiB wire budget.
pub fn encode_frame(
    frame: &ControlFrameV2,
    session_mode: ConnectMode,
) -> Result<String, ProtoError> {
    frame.validate(session_mode)?;
    let encoded = serde_json::to_string(frame)
        .map_err(|err| ProtoError::new(ProtoErrorCode::InvalidField, err.to_string()))?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(ProtoError::new(
            ProtoErrorCode::FrameTooLarge,
            format!(
                "frame size {} exceeds {} bytes",
                encoded.len(),
                MAX_FRAME_BYTES
            ),
        ));
    }
    Ok(encoded)
}

/// Decode and validate a v2 control frame within the 1 MiB wire budget.
pub fn decode_frame(raw: &str, session_mode: ConnectMode) -> Result<ControlFrameV2, ProtoError> {
    if raw.len() > MAX_FRAME_BYTES {
        return Err(ProtoError::new(
            ProtoErrorCode::FrameTooLarge,
            format!("frame size {} exceeds {} bytes", raw.len(), MAX_FRAME_BYTES),
        ));
    }
    let frame: ControlFrameV2 = serde_json::from_str(raw)
        .map_err(|err| ProtoError::new(ProtoErrorCode::InvalidField, err.to_string()))?;
    frame.validate(session_mode)?;
    Ok(frame)
}

fn check_v2(version: u16) -> Result<(), ProtoError> {
    if version != PROTOCOL_VERSION_V2 {
        return Err(ProtoError::new(
            ProtoErrorCode::UnsupportedProtocolVersion,
            format!("expected protocol_version {PROTOCOL_VERSION_V2}, got {version}"),
        ));
    }
    Ok(())
}

fn require_non_empty(value: &str, field: &str) -> Result<(), ProtoError> {
    if value.trim().is_empty() {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("{field} must not be empty"),
        ));
    }
    Ok(())
}
