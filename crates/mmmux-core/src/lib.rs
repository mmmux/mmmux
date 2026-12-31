//! `mmmux-core` — Brand manifest constants, Consumer 6-Tool facade, 3-tier
//! deterministic local guard, IPC server, P2P mesh, and PtyAttachV2 host.

pub mod acp_tap;
pub mod brand;
pub mod channel_adapter;
pub mod consumer_facade;
pub mod direct_pool_port;
pub mod event_ledger;
pub mod guard;
pub mod ipc;
pub mod p2p_mesh;
pub mod pty_attach_host;
pub mod screen_rules;
pub mod secret_redactor;
pub mod session_kernel;
pub mod vt_grid;

/// Raw SHA-256 digest of `bytes`.
pub fn sha256_digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(bytes).into()
}

/// The RFC 7636 S256 challenge for a native OAuth client's random verifier.
pub fn oauth_pkce_s256(verifier: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest as _, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}
