//! Native loopback Streamable HTTP `/mcp` router wired directly to
//! [`HostV2Runtime`] (zero legacy `mcp.rs` fallback).

use crate::host::HostV2Runtime;
use crate::mcp_stdio::{SUPPORTED_MCP_PROTOCOL_VERSIONS, handle_jsonrpc_request_with_caller};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use mmmux_core::brand::BRAND_VERSION;
use mmmux_core::consumer_facade::ToolProfile;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub struct HttpMcpState {
    pub runtime: Arc<HostV2Runtime>,
    pub device_id: String,
    pub default_profile: Option<ToolProfile>,
    pub auth_token: Option<String>,
    pub caller_principal: Option<String>,
}

pub fn build_router(state: HttpMcpState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/mcp", any(mcp_handler))
        .with_state(state)
}

async fn health_handler() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "mmmux",
        "version": BRAND_VERSION
    }))
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        let addr = &rest[..end];
        let after = &rest[end + 1..];
        let port_ok = after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        return addr == "::1" && port_ok;
    }
    let host_only = match trimmed.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => trimmed,
    };
    host_only.eq_ignore_ascii_case("localhost") || host_only == "127.0.0.1"
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn mcp_handler(
    State(state): State<HttpMcpState>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if method != axum::http::Method::POST {
        let mut resp = (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "Method Not Allowed: use POST /mcp" }
            })),
        )
            .into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return resp;
    }

    let host_ok = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_loopback_host);
    if !host_ok {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32003, "message": "Forbidden: non-loopback Host header" }
            })),
        )
            .into_response();
    }

    if headers.contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32003, "message": "Forbidden: browser Origin header is rejected" }
            })),
        )
            .into_response();
    }

    let expected_token = match state
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(tok) => tok,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32001, "message": "Unauthorized: server auth_token is required" }
                })),
            )
                .into_response();
        }
    };
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    if !provided.is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected_token.as_bytes())) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32001, "message": "Unauthorized: invalid or missing Bearer token" }
            })),
        )
            .into_response();
    }

    if let Some(proto_hdr) = headers.get("mcp-protocol-version") {
        let Ok(proto_str) = proto_hdr.to_str() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": "Invalid MCP-Protocol-Version header" }
                })),
            )
                .into_response();
        };
        if !SUPPORTED_MCP_PROTOCOL_VERSIONS.contains(&proto_str.trim()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": format!("Unsupported MCP-Protocol-Version: {}", proto_str.trim()) }
                })),
            )
                .into_response();
        }
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                })),
            )
                .into_response();
        }
    };

    if payload.is_array() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "Invalid Request: JSON-RPC batching is not supported" }
            })),
        )
            .into_response();
    }

    let caller = state
        .caller_principal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http_bearer_owner");
    match handle_jsonrpc_request_with_caller(
        &state.runtime,
        &state.device_id,
        state.default_profile,
        caller,
        payload,
    )
    .await
    {
        Some(resp) => (StatusCode::OK, Json(resp)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}
