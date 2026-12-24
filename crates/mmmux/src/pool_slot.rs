//! Minimal resident direct-pool slot and remote transport route types.

use serde_json::Value;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteTransportRoute {
    TailnetDirect,
    Edge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolRpcRoute {
    pub transport: RemoteTransportRoute,
}

#[derive(Debug, Clone)]
pub struct PoolRpcOutcome {
    pub route: PoolRpcRoute,
    pub response: Value,
}

#[derive(Debug, Clone)]
pub struct PoolRpcError {
    pub delivery_state: String,
    pub code: String,
    pub message: String,
}

pub trait PoolRpcPort {
    fn dispatch_rpc(
        &self,
        target_device_or_alias: &str,
        rpc: &Value,
        request_id: &Value,
    ) -> Result<PoolRpcOutcome, PoolRpcError>;
}

pub type CrossDevicePoolSlot = Arc<RwLock<Option<Arc<dyn PoolRpcPort + Send + Sync>>>>;
