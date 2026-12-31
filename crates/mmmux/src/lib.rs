//! `mmmux` (`MM MUX`) — Standalone v2.0 library & multi-call runtime.

pub mod cli_fallback;
#[cfg(unix)]
pub mod cloud_client;
pub mod direct_mesh_pool;
pub mod host;
pub mod local_events;
pub mod mcp_http;
pub mod mcp_stdio;
pub mod native_host;
pub mod native_host_install;
pub mod pool_slot;
pub mod raw_tty;
#[cfg(target_os = "macos")]
pub mod tray_bridge;
