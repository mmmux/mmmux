//! Relay Protocol v1 — provider-independent pure foundation.
//!
//! This is the deterministic, provider-independent core of the Relay Protocol
//! v1 wire contract shared by the Cloudflare edge, workstation `mmmuxd` /
//! `mmmux`, and any self-hosted or managed relay node, preserving the wire ABI
//! exactly.
//!
//! Modules:
//!   attach_stream  — Edge `attach_stream_v1` schema, capability negotiation,
//!                    error/close table, and strict frame encode/decode.
//!   canonical_json — deterministic canonical JSON (contract-hash input).
//!   contract       — contract manifest normalization, SHA-256 hash, shape check.
//!   errors         — delivery-state & retryability taxonomy + error codes.
//!   protocol       — canonical constants + typed Relay v1 wire message model.
//!   validation     — strict per-kind frame validation (unknown-field + bounds),
//!                    including the raw byte gate and canonical payload budgets.
//!   wire           — validated typed frame encode/decode + pure message builders.
//!
//! # Scoping note
//!
//! This is a PURE protocol/validation/contract/error foundation. It deliberately
//! owns no WebSocket client, daemon, launchd, keychain, runtime generation
//! manager, updater, native-host, extension, or Edge Worker code, and performs no
//! production mutation. It lives in its own workspace crate, `mmmux-relay`, so
//! the wire foundation can be built and tested cleanly without daemon binaries.

pub mod attach_stream;
pub mod canonical_json;
pub mod contract;
pub mod errors;
pub mod protocol;
pub mod validation;
pub mod wire;
