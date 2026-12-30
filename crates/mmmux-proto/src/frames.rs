//! Protocol v2 control frames (`hello_v2`, `entitlement_push_v2`,
//! `p2p_signal_v2`, `approval_hold_v2`, `pty_attach_v2`,
//! `supervisor_action_dispatch_v2`, `supervisor_action_receipt_v2`)
//! and strict DIY single-tenant guards.

use crate::pty_attach::PtyAttachFrameV2;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Protocol version spoken by v2-capable clients and `mmmux-cloud`.
pub const PROTOCOL_VERSION_V2: u16 = 2;

/// Canonical 1 MiB single-frame wire budget inherited from Relay v1.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Hard cap on `SupervisorActionReceiptV2::compact_summary` (UTF-8 bytes).
pub const MAX_SUPERVISOR_SUMMARY_BYTES: usize = 280;

/// Hard cap on base64-encoded encrypted instruction payload in `SupervisorActionDispatchV2`.
pub const MAX_SUPERVISOR_ENCRYPTED_INSTRUCTION_B64_BYTES: usize = 64 * 1024;

/// Hard cap on identifier fields in supervisor action frames (UTF-8 bytes).
pub const MAX_SUPERVISOR_ID_BYTES: usize = 128;

/// Hard cap on `SupervisorActionReceiptV2::error_code` (ASCII bytes).
pub const MAX_SUPERVISOR_ERROR_CODE_BYTES: usize = 64;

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

/// Real-time supervisor intervention kinds dispatched from Hub to local `mmmuxd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionKind {
    Steer,
    Approve,
    Deny,
    SelectOption,
    Interrupt,
    Stop,
    SetAutoContinue,
}

impl SupervisorActionKind {
    /// Only `Steer` carries freeform instruction text sealed with an ephemeral E2E blob;
    /// body-less enum actions traverse authenticated WSS/TLS guarded by `instruction_sha256`
    /// and `kill_switch_epoch_hint`.
    pub const fn requires_encrypted_instruction(self) -> bool {
        matches!(self, Self::Steer)
    }

    /// Actions permitted even while the Kill Switch is engaged.
    pub const fn allowed_under_kill_switch(self) -> bool {
        matches!(self, Self::Stop | Self::Deny)
    }
}

/// Hub -> Relay -> Local `mmmuxd` real-time intervention dispatch frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorActionDispatchV2 {
    pub protocol_version: u16,
    pub action_id: String,
    pub idempotency_key: String,
    pub tenant_id: String,
    pub device_id: String,
    pub target_session_id: String,
    pub action_kind: SupervisorActionKind,
    pub kill_switch_epoch_hint: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_continue: Option<bool>,
    /// Ephemeral E2E-encrypted instruction blob (base64); Hub never persists plaintext
    /// and discards immediately after WSS enqueue. Required iff `action_kind == Steer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_instruction_b64: Option<String>,
    /// Lowercase 64-hex SHA-256 digest (optionally prefixed with `sha256:`) matching audit metadata.
    pub instruction_sha256: String,
    /// Non-zero Unix timestamp (seconds) after which the dispatch must be rejected.
    pub expires_at_unix: u64,
}

impl SupervisorActionDispatchV2 {
    /// Validate protocol version, bounded IDs, SHA-256 digest, TTL, and action-kind payload rules.
    pub fn validate(&self) -> Result<(), ProtoError> {
        check_v2(self.protocol_version)?;
        require_bounded_id(&self.action_id, "action_id")?;
        require_bounded_id(&self.idempotency_key, "idempotency_key")?;
        require_bounded_id(&self.tenant_id, "tenant_id")?;
        require_bounded_id(&self.device_id, "device_id")?;
        require_bounded_id(&self.target_session_id, "target_session_id")?;
        validate_sha256_digest(&self.instruction_sha256, "instruction_sha256")?;

        if self.expires_at_unix == 0 {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                "expires_at_unix must be > 0",
            ));
        }

        match self.action_kind {
            SupervisorActionKind::Steer => {
                let raw_b64 = self.encrypted_instruction_b64.as_deref().ok_or_else(|| {
                    ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "steer requires encrypted_instruction_b64",
                    )
                })?;
                if raw_b64.trim().is_empty() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "encrypted_instruction_b64 must not be empty",
                    ));
                }
                if raw_b64.len() > MAX_SUPERVISOR_ENCRYPTED_INSTRUCTION_B64_BYTES {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!(
                            "encrypted_instruction_b64 exceeds {MAX_SUPERVISOR_ENCRYPTED_INSTRUCTION_B64_BYTES} bytes"
                        ),
                    ));
                }
                let decoded = BASE64_STANDARD.decode(raw_b64).map_err(|err| {
                    ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!("invalid encrypted_instruction_b64: {err}"),
                    )
                })?;
                if decoded.is_empty() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "encrypted_instruction_b64 must decode to non-empty bytes",
                    ));
                }
                if self.option_index.is_some()
                    || self.approval_id.is_some()
                    || self.auto_continue.is_some()
                {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "steer must not include option_index, approval_id, or auto_continue",
                    ));
                }
            }
            SupervisorActionKind::Approve | SupervisorActionKind::Deny => {
                forbid_encrypted_instruction(self)?;
                let approval_id = self.approval_id.as_deref().ok_or_else(|| {
                    ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "approve/deny requires approval_id",
                    )
                })?;
                require_bounded_id(approval_id, "approval_id")?;
                if self.option_index.is_some() || self.auto_continue.is_some() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "approve/deny must not include option_index or auto_continue",
                    ));
                }
            }
            SupervisorActionKind::SelectOption => {
                forbid_encrypted_instruction(self)?;
                if self.option_index.is_none() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "select_option requires option_index",
                    ));
                }
                if self.approval_id.is_some() || self.auto_continue.is_some() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "select_option must not include approval_id or auto_continue",
                    ));
                }
            }
            SupervisorActionKind::SetAutoContinue => {
                forbid_encrypted_instruction(self)?;
                if self.auto_continue.is_none() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "set_auto_continue requires auto_continue",
                    ));
                }
                if self.option_index.is_some() || self.approval_id.is_some() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "set_auto_continue must not include option_index or approval_id",
                    ));
                }
            }
            SupervisorActionKind::Interrupt | SupervisorActionKind::Stop => {
                forbid_encrypted_instruction(self)?;
                if self.option_index.is_some()
                    || self.approval_id.is_some()
                    || self.auto_continue.is_some()
                {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "interrupt/stop must not include option_index, approval_id, or auto_continue",
                    ));
                }
            }
        }

        Ok(())
    }

    /// Returns true once `now_unix` strictly exceeds `expires_at_unix`.
    pub const fn is_expired_at(&self, now_unix: u64) -> bool {
        now_unix > self.expires_at_unix
    }

    /// Returns true when the action kind may execute while the Kill Switch is engaged.
    pub const fn is_allowed_under_kill_switch(&self) -> bool {
        self.action_kind.allowed_under_kill_switch()
    }

    /// Returns true when the sender's kill-switch epoch hint lags behind the daemon's epoch.
    pub const fn is_stale_kill_switch_epoch(&self, local_kill_switch_epoch: u64) -> bool {
        self.kill_switch_epoch_hint < local_kill_switch_epoch
    }
}

/// Execution outcome emitted by local `mmmuxd` for a dispatched supervisor action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionOutcome {
    Executed,
    DuplicateIgnored,
    RejectedKillSwitch,
    RejectedExpired,
    RejectedSessionNotFound,
    RejectedLeaseConflict,
    ExecutionFailed,
}

/// Local `mmmuxd` -> Relay -> Hub execution receipt frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorActionReceiptV2 {
    pub protocol_version: u16,
    pub action_id: String,
    pub idempotency_key: String,
    pub device_id: String,
    pub target_session_id: String,
    pub outcome: SupervisorActionOutcome,
    pub executed_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// SecretRedactor-sanitized `<= 280` UTF-8 byte summary (never raw terminal output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_summary: Option<String>,
}

impl SupervisorActionReceiptV2 {
    /// Validate protocol version, bounded IDs, execution timestamp, error_code, and `<= 280B` summary.
    pub fn validate(&self) -> Result<(), ProtoError> {
        check_v2(self.protocol_version)?;
        require_bounded_id(&self.action_id, "action_id")?;
        require_bounded_id(&self.idempotency_key, "idempotency_key")?;
        require_bounded_id(&self.device_id, "device_id")?;
        require_bounded_id(&self.target_session_id, "target_session_id")?;

        if self.executed_at_unix == 0 {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                "executed_at_unix must be > 0",
            ));
        }

        if let Some(code) = self.error_code.as_deref() {
            if code.is_empty() || code.len() > MAX_SUPERVISOR_ERROR_CODE_BYTES {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    format!("error_code must be 1..={MAX_SUPERVISOR_ERROR_CODE_BYTES} bytes"),
                ));
            }
            if !code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    "error_code must contain only ASCII [a-z0-9_-]",
                ));
            }
        }

        match self.outcome {
            SupervisorActionOutcome::Executed if self.error_code.is_some() => {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    "executed outcome must not carry error_code",
                ));
            }
            SupervisorActionOutcome::ExecutionFailed if self.error_code.is_none() => {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    "execution_failed outcome requires error_code",
                ));
            }
            _ => {}
        }

        if let Some(summary) = self.compact_summary.as_deref() {
            if summary.trim().is_empty() {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    "compact_summary must not be empty",
                ));
            }
            if summary.len() > MAX_SUPERVISOR_SUMMARY_BYTES {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    format!("compact_summary must be <= {MAX_SUPERVISOR_SUMMARY_BYTES} bytes"),
                ));
            }
            if summary.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(ProtoError::new(
                    ProtoErrorCode::InvalidField,
                    "compact_summary must not contain ANSI or control characters",
                ));
            }
        }

        Ok(())
    }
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
    SupervisorActionDispatchV2(SupervisorActionDispatchV2),
    SupervisorActionReceiptV2(SupervisorActionReceiptV2),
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
            Self::SupervisorActionDispatchV2(dispatch) => dispatch.validate(),
            Self::SupervisorActionReceiptV2(receipt) => receipt.validate(),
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

fn require_bounded_id(value: &str, field: &str) -> Result<(), ProtoError> {
    if value.is_empty() || value.trim() != value || value.len() > MAX_SUPERVISOR_ID_BYTES {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("{field} must be trimmed and 1..={MAX_SUPERVISOR_ID_BYTES} bytes"),
        ));
    }
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("{field} must not contain control characters"),
        ));
    }
    Ok(())
}

fn validate_sha256_digest(value: &str, field: &str) -> Result<(), ProtoError> {
    let hex = value.strip_prefix("sha256:").unwrap_or(value);
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("{field} must be 64 lowercase hex chars (optionally prefixed with sha256:)"),
        ));
    }
    Ok(())
}

fn forbid_encrypted_instruction(dispatch: &SupervisorActionDispatchV2) -> Result<(), ProtoError> {
    if dispatch.encrypted_instruction_b64.is_some() {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            "body-less supervisor action must not include encrypted_instruction_b64",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn base_dispatch(kind: SupervisorActionKind) -> SupervisorActionDispatchV2 {
        SupervisorActionDispatchV2 {
            protocol_version: PROTOCOL_VERSION_V2,
            action_id: "01944200-0000-7000-8000-000000000001".to_owned(),
            idempotency_key: "idem_01".to_owned(),
            tenant_id: "ten_01".to_owned(),
            device_id: "dev_01".to_owned(),
            target_session_id: "hc:t2m2".to_owned(),
            action_kind: kind,
            kill_switch_epoch_hint: 3,
            option_index: None,
            approval_id: None,
            auto_continue: None,
            encrypted_instruction_b64: None,
            instruction_sha256: VALID_SHA256.to_owned(),
            expires_at_unix: 1_750_000_030,
        }
    }

    fn base_receipt(outcome: SupervisorActionOutcome) -> SupervisorActionReceiptV2 {
        SupervisorActionReceiptV2 {
            protocol_version: PROTOCOL_VERSION_V2,
            action_id: "01944200-0000-7000-8000-000000000001".to_owned(),
            idempotency_key: "idem_01".to_owned(),
            device_id: "dev_01".to_owned(),
            target_session_id: "hc:t2m2".to_owned(),
            outcome,
            executed_at_unix: 1_750_000_005,
            error_code: None,
            compact_summary: None,
        }
    }

    #[test]
    fn supervisor_dispatch_roundtrips_all_seven_kinds_in_both_modes() {
        let mut steer = base_dispatch(SupervisorActionKind::Steer);
        steer.encrypted_instruction_b64 = Some(BASE64_STANDARD.encode(b"ciphertext-blob"));
        assert!(steer.action_kind.requires_encrypted_instruction());
        assert!(!steer.is_allowed_under_kill_switch());

        let mut approve = base_dispatch(SupervisorActionKind::Approve);
        approve.approval_id = Some("apr_42".to_owned());
        approve.instruction_sha256 = format!("sha256:{VALID_SHA256}");
        assert!(!approve.is_allowed_under_kill_switch());

        let mut deny = base_dispatch(SupervisorActionKind::Deny);
        deny.approval_id = Some("apr_42".to_owned());
        assert!(deny.is_allowed_under_kill_switch());

        let mut select = base_dispatch(SupervisorActionKind::SelectOption);
        select.option_index = Some(2);
        assert!(!select.is_allowed_under_kill_switch());

        let interrupt = base_dispatch(SupervisorActionKind::Interrupt);
        assert!(!interrupt.is_allowed_under_kill_switch());

        let stop = base_dispatch(SupervisorActionKind::Stop);
        assert!(stop.is_allowed_under_kill_switch());

        let mut auto_cont = base_dispatch(SupervisorActionKind::SetAutoContinue);
        auto_cont.auto_continue = Some(true);
        assert!(!auto_cont.is_allowed_under_kill_switch());

        for dispatch in [steer, approve, deny, select, interrupt, stop, auto_cont] {
            let frame = ControlFrameV2::SupervisorActionDispatchV2(dispatch.clone());
            for mode in [ConnectMode::ManagedCloud, ConnectMode::DiyCloudflare] {
                let raw = encode_frame(&frame, mode).expect("encode ok");
                assert!(raw.contains("\"kind\":\"supervisor_action_dispatch_v2\""));
                let decoded = decode_frame(&raw, mode).expect("decode ok");
                assert_eq!(decoded, frame);
            }
            if dispatch.option_index.is_none() {
                let raw = encode_frame(&frame, ConnectMode::ManagedCloud).unwrap();
                assert!(!raw.contains("\"option_index\""));
            }
            if dispatch.encrypted_instruction_b64.is_none() {
                let raw = encode_frame(&frame, ConnectMode::ManagedCloud).unwrap();
                assert!(!raw.contains("\"encrypted_instruction_b64\""));
            }
        }
    }

    #[test]
    fn supervisor_dispatch_validates_steer_encryption_and_field_isolation() {
        let missing = base_dispatch(SupervisorActionKind::Steer);
        assert_eq!(
            missing.validate().unwrap_err().code,
            ProtoErrorCode::InvalidField
        );

        let mut empty = base_dispatch(SupervisorActionKind::Steer);
        empty.encrypted_instruction_b64 = Some("   ".to_owned());
        assert!(empty.validate().is_err());

        let mut bad_b64 = base_dispatch(SupervisorActionKind::Steer);
        bad_b64.encrypted_instruction_b64 = Some("not-valid-base64!!!".to_owned());
        assert!(bad_b64.validate().is_err());

        let mut too_large = base_dispatch(SupervisorActionKind::Steer);
        too_large.encrypted_instruction_b64 =
            Some("A".repeat(MAX_SUPERVISOR_ENCRYPTED_INSTRUCTION_B64_BYTES + 1));
        assert!(too_large.validate().is_err());

        let mut polluted = base_dispatch(SupervisorActionKind::Steer);
        polluted.encrypted_instruction_b64 = Some(BASE64_STANDARD.encode(b"ok"));
        polluted.option_index = Some(0);
        assert!(polluted.validate().is_err());
    }

    #[test]
    fn supervisor_dispatch_validates_bodyless_actions_sha256_ttl_and_epoch() {
        let mut approve_with_blob = base_dispatch(SupervisorActionKind::Approve);
        approve_with_blob.approval_id = Some("apr_1".to_owned());
        approve_with_blob.encrypted_instruction_b64 = Some(BASE64_STANDARD.encode(b"x"));
        assert!(approve_with_blob.validate().is_err());

        assert!(
            base_dispatch(SupervisorActionKind::Approve)
                .validate()
                .is_err()
        );
        assert!(
            base_dispatch(SupervisorActionKind::Deny)
                .validate()
                .is_err()
        );
        assert!(
            base_dispatch(SupervisorActionKind::SelectOption)
                .validate()
                .is_err()
        );
        assert!(
            base_dispatch(SupervisorActionKind::SetAutoContinue)
                .validate()
                .is_err()
        );

        let mut stop_polluted = base_dispatch(SupervisorActionKind::Stop);
        stop_polluted.auto_continue = Some(false);
        assert!(stop_polluted.validate().is_err());

        let mut select_polluted = base_dispatch(SupervisorActionKind::SelectOption);
        select_polluted.option_index = Some(1);
        select_polluted.approval_id = Some("apr_1".to_owned());
        assert!(select_polluted.validate().is_err());

        let mut auto_polluted = base_dispatch(SupervisorActionKind::SetAutoContinue);
        auto_polluted.auto_continue = Some(true);
        auto_polluted.option_index = Some(0);
        assert!(auto_polluted.validate().is_err());

        let mut bad_sha_len = base_dispatch(SupervisorActionKind::Stop);
        bad_sha_len.instruction_sha256 = "abcd1234".to_owned();
        assert!(bad_sha_len.validate().is_err());

        let mut bad_sha_upper = base_dispatch(SupervisorActionKind::Stop);
        bad_sha_upper.instruction_sha256 = VALID_SHA256.to_ascii_uppercase();
        assert!(bad_sha_upper.validate().is_err());

        let mut zero_ttl = base_dispatch(SupervisorActionKind::Stop);
        zero_ttl.expires_at_unix = 0;
        assert!(zero_ttl.validate().is_err());

        let mut wrong_ver = base_dispatch(SupervisorActionKind::Stop);
        wrong_ver.protocol_version = 1;
        assert_eq!(
            wrong_ver.validate().unwrap_err().code,
            ProtoErrorCode::UnsupportedProtocolVersion
        );

        let mut padded_id = base_dispatch(SupervisorActionKind::Stop);
        padded_id.target_session_id = " hc:t2m2".to_owned();
        assert!(padded_id.validate().is_err());

        let valid = base_dispatch(SupervisorActionKind::Stop);
        assert!(!valid.is_expired_at(1_750_000_030));
        assert!(valid.is_expired_at(1_750_000_031));
        assert!(!valid.is_stale_kill_switch_epoch(3));
        assert!(valid.is_stale_kill_switch_epoch(4));
        assert!(valid.validate().is_ok());

        let raw_with_unknown = encode_frame(
            &ControlFrameV2::SupervisorActionDispatchV2(valid),
            ConnectMode::ManagedCloud,
        )
        .unwrap()
        .replace("}", ",\"unexpected\":true}");
        assert!(decode_frame(&raw_with_unknown, ConnectMode::ManagedCloud).is_err());
    }

    #[test]
    fn supervisor_receipt_validates_outcomes_summary_bytes_and_error_codes() {
        for outcome in [
            SupervisorActionOutcome::Executed,
            SupervisorActionOutcome::DuplicateIgnored,
            SupervisorActionOutcome::RejectedKillSwitch,
            SupervisorActionOutcome::RejectedExpired,
            SupervisorActionOutcome::RejectedSessionNotFound,
            SupervisorActionOutcome::RejectedLeaseConflict,
            SupervisorActionOutcome::ExecutionFailed,
        ] {
            let mut receipt = base_receipt(outcome);
            if outcome == SupervisorActionOutcome::ExecutionFailed {
                assert!(receipt.validate().is_err());
                receipt.error_code = Some("kernel_send_failed".to_owned());
            }
            if outcome == SupervisorActionOutcome::Executed {
                receipt.compact_summary = Some("sent input to hc:t2m2".to_owned());
            }
            let frame = ControlFrameV2::SupervisorActionReceiptV2(receipt);
            let raw = encode_frame(&frame, ConnectMode::ManagedCloud).expect("encode receipt");
            assert!(raw.contains("\"kind\":\"supervisor_action_receipt_v2\""));
            let decoded = decode_frame(&raw, ConnectMode::ManagedCloud).expect("decode receipt");
            assert_eq!(decoded, frame);
        }

        let mut executed_with_err = base_receipt(SupervisorActionOutcome::Executed);
        executed_with_err.error_code = Some("should_fail".to_owned());
        assert!(executed_with_err.validate().is_err());

        let mut bad_err_code = base_receipt(SupervisorActionOutcome::ExecutionFailed);
        bad_err_code.error_code = Some("Bad Error!".to_owned());
        assert!(bad_err_code.validate().is_err());

        let mut zero_ts = base_receipt(SupervisorActionOutcome::Executed);
        zero_ts.executed_at_unix = 0;
        assert!(zero_ts.validate().is_err());

        let mut exact_280 = base_receipt(SupervisorActionOutcome::Executed);
        exact_280.compact_summary = Some("a".repeat(MAX_SUPERVISOR_SUMMARY_BYTES));
        assert!(exact_280.validate().is_ok());

        let mut over_280 = base_receipt(SupervisorActionOutcome::Executed);
        over_280.compact_summary = Some("a".repeat(MAX_SUPERVISOR_SUMMARY_BYTES + 1));
        assert!(over_280.validate().is_err());

        // 70 CJK chars × 4 bytes? No, CJK is 3 UTF-8 bytes; use 4-byte emoji (70 * 4 = 280 bytes).
        let mut utf8_280 = base_receipt(SupervisorActionOutcome::Executed);
        utf8_280.compact_summary = Some("🙂".repeat(70));
        assert_eq!(utf8_280.compact_summary.as_ref().unwrap().len(), 280);
        assert!(utf8_280.validate().is_ok());

        let mut utf8_281 = base_receipt(SupervisorActionOutcome::Executed);
        utf8_281.compact_summary = Some(format!("{}x", "🙂".repeat(70)));
        assert_eq!(utf8_281.compact_summary.as_ref().unwrap().len(), 281);
        assert!(utf8_281.validate().is_err());

        let mut ansi = base_receipt(SupervisorActionOutcome::Executed);
        ansi.compact_summary = Some("\x1b[32mok\x1b[0m".to_owned());
        assert!(ansi.validate().is_err());

        let mut newline = base_receipt(SupervisorActionOutcome::Executed);
        newline.compact_summary = Some("line1\nline2".to_owned());
        assert!(newline.validate().is_err());

        let mut blank = base_receipt(SupervisorActionOutcome::Executed);
        blank.compact_summary = Some("   ".to_owned());
        assert!(blank.validate().is_err());

        let mut wrong_ver = base_receipt(SupervisorActionOutcome::Executed);
        wrong_ver.protocol_version = 9;
        assert_eq!(
            wrong_ver.validate().unwrap_err().code,
            ProtoErrorCode::UnsupportedProtocolVersion
        );
    }
}
