//! Clean-room offline MCP verification: zero TUI, zero Cloudflare Edge.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use mmmux::host::HostV2Runtime;
use mmmux::mcp_http::{HttpMcpState, build_router};
use mmmux::mcp_stdio::{ensure_local_device_id, handle_jsonrpc_request};
use mmmux::pool_slot;
use mmmux_core::consumer_facade::ToolProfile;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mmmux_offline_e2e_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn offline_stdio_mcp_initializes_lists_and_reads_without_tui_or_edge() {
    let root = temp_dir("stdio");
    let cfg_dir = root.join("cfg");
    let ws = root.join("ws");
    let outside = root.join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(ws.join("hello.txt"), "hello mmmux v2\n").unwrap();
    fs::write(outside.join("secret.txt"), "denied\n").unwrap();

    let device_id = ensure_local_device_id(&cfg_dir);
    assert!(device_id.starts_with("dev_local_"));
    assert!(cfg_dir.join("local-device-id").exists());

    let runtime = Arc::new(HostV2Runtime::new(
        pool_slot::CrossDevicePoolSlot::default(),
        Some(device_id.clone()),
    ));
    runtime.authorize_workspace(&ws).unwrap();

    let init = handle_jsonrpc_request(
        &runtime,
        &device_id,
        Some(ToolProfile::Pro18),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    )
    .await
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "mmmux");

    let list = handle_jsonrpc_request(
        &runtime,
        &device_id,
        Some(ToolProfile::Pro18),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await
    .unwrap();
    assert!(list["result"]["tools"].as_array().unwrap().len() >= 6);

    let read_ok = handle_jsonrpc_request(
        &runtime,
        &device_id,
        Some(ToolProfile::Pro18),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "read_files",
                "arguments": { "paths": [ws.join("hello.txt").display().to_string()] }
            }
        }),
    )
    .await
    .unwrap();
    assert_ne!(read_ok["result"]["isError"], json!(true));

    let read_denied = handle_jsonrpc_request(
        &runtime,
        &device_id,
        Some(ToolProfile::Pro18),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "read_files",
                "arguments": { "paths": [outside.join("secret.txt").display().to_string()] }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(read_denied["result"]["isError"], json!(true));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn offline_http_mcp_shares_same_guarded_runtime() {
    let root = temp_dir("http");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "ok\n").unwrap();

    let runtime = Arc::new(HostV2Runtime::new(
        pool_slot::CrossDevicePoolSlot::default(),
        Some("dev_local_http".to_owned()),
    ));
    runtime.authorize_workspace(&ws).unwrap();

    let app = build_router(HttpMcpState {
        runtime: Arc::clone(&runtime),
        device_id: "dev_local_http".to_owned(),
        default_profile: Some(ToolProfile::Consumer6),
        auth_token: Some("tok_http_local".to_owned()),
        caller_principal: None,
    });

    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer tok_http_local")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 10,
                        "method": "tools/call",
                        "params": { "name": "list_computers", "arguments": {} }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024 * 64)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        parsed["result"]["structuredContent"]["devices"][0]["device_id"],
        "dev_local_http"
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p14_http_security_gates_single_envelope_and_stdio_cli_hardening() {
    use mmmux::mcp_stdio::{ensure_local_device_id, parse_stdio_args};
    use tower::ServiceExt as _;

    let root = temp_dir("p14_gates");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();

    let runtime = Arc::new(HostV2Runtime::new(
        pool_slot::CrossDevicePoolSlot::default(),
        Some("dev_p14_http".to_owned()),
    ));
    runtime.authorize_workspace(&ws).unwrap();

    // C1: auth_token: None MUST fail closed with 401 Unauthorized on /mcp
    let unconfigured_app = build_router(HttpMcpState {
        runtime: Arc::clone(&runtime),
        device_id: "dev_p14_http".to_owned(),
        default_profile: None,
        auth_token: None,
        caller_principal: None,
    });
    let no_cfg_auth = unconfigured_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_cfg_auth.status(), StatusCode::UNAUTHORIZED);

    let app = build_router(HttpMcpState {
        runtime: Arc::clone(&runtime),
        device_id: "dev_p14_http".to_owned(),
        default_profile: None,
        auth_token: Some("secret_tok_123".to_owned()),
        caller_principal: Some("owner_http_user".to_owned()),
    });

    // 1. /health hides device_id
    let health_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_res.status(), StatusCode::OK);
    let health_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(health_res.into_body(), 1024 * 16)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(health_json.get("device_id").is_none());

    // 2. Non-POST /mcp -> 405
    let get_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/mcp")
                .header("host", "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_res.status(), StatusCode::METHOD_NOT_ALLOWED);

    // 3. Non-loopback Host -> 403, Origin -> 403, missing/wrong Bearer -> 401, bad protocol -> 400
    let bad_host = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "evil.example:8080")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

    let with_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("origin", "https://evil.example")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(with_origin.status(), StatusCode::FORBIDDEN);

    let no_auth = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);

    let bad_proto = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .header("mcp-protocol-version", "1999-01-01")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_proto.status(), StatusCode::BAD_REQUEST);

    // 4. Batch array rejected -> 400; notification -> 202 empty
    let batch_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from("[]"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(batch_res.status(), StatusCode::BAD_REQUEST);

    let notif_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(notif_res.status(), StatusCode::ACCEPTED);
    assert!(
        axum::body::to_bytes(notif_res.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );

    // 5. Dedupe replay keeps single JSON-RPC envelope (H3/H5) with valid mode + distinct RPC IDs
    let target_file = ws.join("single.txt");
    let first_body = json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "tools/call",
        "params": {
            "name": "write_file",
            "arguments": {
                "path": target_file.to_string_lossy(),
                "content": "hello\n",
                "mode": "overwrite",
                "client_request_id": "cid_single_env"
            }
        }
    })
    .to_string();
    let replay_body = json!({
        "jsonrpc": "2.0",
        "id": 43,
        "method": "tools/call",
        "params": {
            "name": "write_file",
            "arguments": {
                "path": target_file.to_string_lossy(),
                "content": "hello\n",
                "mode": "overwrite",
                "client_request_id": "cid_single_env"
            }
        }
    })
    .to_string();
    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from(first_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(first.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_ne!(first_json["result"]["isError"], json!(true));
    assert_eq!(fs::read_to_string(&target_file).unwrap(), "hello\n");

    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from(replay_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    let replay_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(replay.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_json["jsonrpc"], "2.0");
    assert_eq!(replay_json["id"], 43);
    assert_ne!(replay_json["result"]["isError"], json!(true));
    assert!(replay_json["result"].get("jsonrpc").is_none());

    // H3: error path returns single JSON-RPC envelope with result.isError == true
    let bad_err = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 44,
                        "method": "tools/call",
                        "params": { "name": "write_file", "arguments": { "path": target_file.to_string_lossy() } }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bad_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(bad_err.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bad_json["result"]["isError"], json!(true));
    assert!(bad_json["result"].get("jsonrpc").is_none());

    // H4/C2: kill-switch blocks list_computers and cached dedupe hits even with default_profile: None
    runtime.guard.kill_switch.engage();
    let killed_list = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer secret_tok_123")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 45,
                        "method": "tools/call",
                        "params": { "name": "list_computers", "arguments": {} }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let killed_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(killed_list.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(killed_json["result"]["isError"], json!(true));
    assert_eq!(
        killed_json["result"]["structuredContent"]["code"],
        "kill_switch_engaged"
    );

    // 6. C4/C5: stdio args + CSPRNG device id
    let opts = parse_stdio_args(&[
        "--offline".to_owned(),
        format!("--workspace={}", ws.display()),
        format!("--config-dir={}", root.join("cfg").display()),
        "--profile=pro".to_owned(),
    ])
    .unwrap();
    assert!(opts.offline);
    assert_eq!(opts.workspaces.len(), 1);
    let dev_id = ensure_local_device_id(&root.join("cfg"));
    assert!(dev_id.starts_with("dev_local_") && dev_id.len() == 42);

    let _ = fs::remove_dir_all(&root);
}
