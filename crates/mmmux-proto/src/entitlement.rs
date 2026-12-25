//! Short-lived Ed25519-signed capability entitlement tickets.

use crate::frames::{ProtoError, ProtoErrorCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use mmmux_relay::canonical_json::canonical_bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CANONICAL_MAX_DEPTH: usize = 16;
pub const MAX_FUTURE_IAT_SKEW_SECS: u64 = 60;

/// Subscription plan tier encoded inside an [`EntitlementTicket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanTier {
    FreeStarter,
    Personal,
    Pro,
}

/// Fine-grained capabilities carried by an [`EntitlementTicket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadFs,
    ReadGit,
    InspectDevices,
    WriteFs,
    ExecCmd,
    DispatchAgent,
    BrowserActuate,
    FleetParallel,
    P2pMesh,
    AutomationRules,
    Webhooks,
    FullHostAccess,
}

/// Cryptographically signed entitlement ticket issued by `mmmux-hub`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntitlementTicket {
    pub v: u8,
    pub kid: String,
    pub jti: String,
    pub iss: String,
    pub tenant_id: String,
    pub tier: PlanTier,
    pub max_devices: u32,
    pub device_rank: u32,
    pub capabilities: Vec<Capability>,
    pub iat: u64,
    pub exp: u64,
    pub offline_grace_until: u64,
}

impl EntitlementTicket {
    /// Check whether this ticket grants the specified capability.
    pub fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Returns `true` when `now_unix_sec` falls inside `[iat - 60s, exp)`.
    pub fn is_active_at(&self, now_unix_sec: u64) -> bool {
        now_unix_sec < self.exp && self.iat <= now_unix_sec.saturating_add(MAX_FUTURE_IAT_SKEW_SECS)
    }

    /// Standard capability bundle for `FreeStarter`.
    pub fn free_starter_capabilities() -> Vec<Capability> {
        vec![
            Capability::ReadFs,
            Capability::ReadGit,
            Capability::InspectDevices,
        ]
    }

    /// Standard capability bundle for `Personal`.
    pub fn personal_capabilities() -> Vec<Capability> {
        vec![
            Capability::ReadFs,
            Capability::ReadGit,
            Capability::InspectDevices,
            Capability::WriteFs,
            Capability::ExecCmd,
            Capability::DispatchAgent,
            Capability::BrowserActuate,
        ]
    }

    /// Standard capability bundle for `Pro`.
    pub fn pro_capabilities() -> Vec<Capability> {
        vec![
            Capability::ReadFs,
            Capability::ReadGit,
            Capability::InspectDevices,
            Capability::WriteFs,
            Capability::ExecCmd,
            Capability::DispatchAgent,
            Capability::BrowserActuate,
            Capability::FleetParallel,
            Capability::P2pMesh,
            Capability::AutomationRules,
            Capability::Webhooks,
        ]
    }
}

/// Trusted public key ring indexed by `kid`.
#[derive(Debug, Clone, Default)]
pub struct EntitlementKeyring {
    keys: BTreeMap<String, VerifyingKey>,
}

impl EntitlementKeyring {
    /// Insert a trusted Ed25519 verifying key under `kid`.
    pub fn insert(&mut self, kid: impl Into<String>, key: VerifyingKey) -> Result<(), ProtoError> {
        if key.is_weak() {
            return Err(ProtoError::new(
                ProtoErrorCode::SignatureInvalid,
                "rejected weak Ed25519 verifying key",
            ));
        }
        self.keys.insert(kid.into(), key);
        Ok(())
    }

    /// Look up a verifying key by `kid`.
    pub fn get(&self, kid: &str) -> Option<&VerifyingKey> {
        self.keys.get(kid)
    }
}

/// Sign an [`EntitlementTicket`] into `<payload_b64url>.<sig_b64url>`.
pub fn sign_ticket(
    ticket: &EntitlementTicket,
    signing_key: &SigningKey,
) -> Result<String, ProtoError> {
    if ticket.v != 1 {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("unsupported entitlement ticket version {}", ticket.v),
        ));
    }
    let val = serde_json::to_value(ticket)
        .map_err(|err| ProtoError::new(ProtoErrorCode::InvalidField, err.to_string()))?;
    let payload_bytes = canonical_bytes(&val, CANONICAL_MAX_DEPTH)
        .map_err(|err| ProtoError::new(ProtoErrorCode::InvalidField, err.to_string()))?;
    let signature = signing_key.sign(&payload_bytes);
    Ok(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&payload_bytes),
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    ))
}

/// Verify an `<payload_b64url>.<sig_b64url>` entitlement envelope strictly.
pub fn verify_ticket(
    envelope: &str,
    keyring: &EntitlementKeyring,
    now_unix: u64,
    allow_offline_grace: bool,
) -> Result<EntitlementTicket, ProtoError> {
    let Some((payload_b64, sig_b64)) = envelope.split_once('.') else {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidEnvelope,
            "entitlement envelope must be '<payload>.<sig>'",
        ));
    };
    if sig_b64.contains('.') || payload_b64.is_empty() || sig_b64.is_empty() {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidEnvelope,
            "malformed entitlement envelope segments",
        ));
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| {
            ProtoError::new(ProtoErrorCode::InvalidEnvelope, "invalid payload base64url")
        })?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|_| ProtoError::new(ProtoErrorCode::InvalidEnvelope, "invalid sig base64url"))?;
    let sig_raw: [u8; 64] = sig_bytes.try_into().map_err(|_| {
        ProtoError::new(ProtoErrorCode::SignatureInvalid, "invalid Ed25519 sig len")
    })?;
    let signature = Signature::from_bytes(&sig_raw);

    let ticket: EntitlementTicket = serde_json::from_slice(&payload_bytes)
        .map_err(|err| ProtoError::new(ProtoErrorCode::InvalidEnvelope, err.to_string()))?;
    if ticket.v != 1 {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidEnvelope,
            format!("unsupported entitlement ticket version {}", ticket.v),
        ));
    }

    let verifying_key = keyring.get(&ticket.kid).ok_or_else(|| {
        ProtoError::new(
            ProtoErrorCode::UnknownKeyId,
            format!("unknown entitlement key id '{}'", ticket.kid),
        )
    })?;
    if verifying_key.is_weak() {
        return Err(ProtoError::new(
            ProtoErrorCode::SignatureInvalid,
            "weak Ed25519 verifying key",
        ));
    }

    verifying_key
        .verify_strict(&payload_bytes, &signature)
        .map_err(|_| {
            ProtoError::new(
                ProtoErrorCode::SignatureInvalid,
                "Ed25519 strict signature verification failed",
            )
        })?;

    if ticket.iat > now_unix.saturating_add(MAX_FUTURE_IAT_SKEW_SECS) {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!(
                "ticket iat {} is >{}s in the future (now={now_unix})",
                ticket.iat, MAX_FUTURE_IAT_SKEW_SECS
            ),
        ));
    }

    let effective_exp = if allow_offline_grace {
        ticket.exp.max(ticket.offline_grace_until)
    } else {
        ticket.exp
    };
    if now_unix >= effective_exp {
        return Err(ProtoError::new(
            ProtoErrorCode::TicketExpired,
            format!("ticket expired at {effective_exp}, now is {now_unix}"),
        ));
    }

    Ok(ticket)
}
