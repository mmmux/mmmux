//! `mmmux-proto` — Wire protocol v2 frames, Ed25519 entitlement tickets,
//! orchestration contracts, and dual-point tool authorization on `mmmux-relay`.

pub use mmmux_relay::{
    attach_stream, canonical_json, contract, errors, protocol, validation, wire,
};

pub mod authz;
pub mod entitlement;
pub mod frames;
pub mod orchestration;
pub mod pty_attach;
