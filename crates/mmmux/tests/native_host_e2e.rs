#![cfg(unix)]

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use mmmux::host::HostV2Runtime;
use mmmux::native_host::{
    NativeHostContext, dispatch_native_message, poll_and_emit_sse_transitions, read_native_frame,
    write_native_frame,
};
use mmmux::native_host_install::{
    NATIVE_HOST_NAME, NativeHostInstallOptions, chromium_unpacked_extension_id,
    discover_browser_base_dirs, install_with_paths, status_with_paths, uninstall_with_paths,
};
use mmmux::pool_slot::CrossDevicePoolSlot;
use mmmux_core::ipc::IpcServer;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = PathBuf::from(format!("/tmp/{prefix}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn unpacked_extension_id_derives_deterministic_a_to_p_and_matches_repo_extension() {
    let dir = temp_dir("mm_nh_id");
    let ext = dir.join("extension");
    fs::create_dir_all(&ext).unwrap();
    let id1 = chromium_unpacked_extension_id(&ext).unwrap();
    assert_eq!(id1.len(), 32);
    assert!(id1.bytes().all(|b| (b'a'..=b'p').contains(&b)));
    assert_eq!(chromium_unpacked_extension_id(&ext).unwrap(), id1);

    let fixed_dir = PathBuf::from("/tmp/mmmux_deterministic_unpacked_ext_test");
    let _ = fs::remove_dir_all(&fixed_dir);
    fs::create_dir_all(&fixed_dir).unwrap();
    let canonical_str = fs::canonicalize(&fixed_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let digest = mmmux_core::sha256_digest(canonical_str.as_bytes());
    let expected: String = digest[..16]
        .iter()
        .flat_map(|b| [(b'a' + (b >> 4)) as char, (b'a' + (b & 0x0f)) as char])
        .collect();
    assert_eq!(
        chromium_unpacked_extension_id(&fixed_dir).unwrap(),
        expected
    );
    let _ = fs::remove_dir_all(&fixed_dir);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn native_host_install_scans_ego_lite_and_excludes_herdr_1x() {
    let home = temp_dir("mm_nh_home");
    let config_dir = home.join(".config").join("mmmux");

    #[cfg(target_os = "macos")]
    let browser_dir = home
        .join("Library")
        .join("Application Support")
        .join("Citro Labs")
        .join("ego lite");
    #[cfg(target_os = "linux")]
    let browser_dir = home.join(".config").join("ego-lite");
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let browser_dir = home.join(".config").join("ego-lite");

    let profile_default = browser_dir.join("Default");
    fs::create_dir_all(&profile_default).unwrap();

    // Pre-existing 1.x herdr-mcp manifest must remain untouched.
    let hosts_dir = browser_dir.join("NativeMessagingHosts");
    fs::create_dir_all(&hosts_dir).unwrap();
    let legacy_manifest = hosts_dir.join("dev.herdr.mcp.json");
    fs::write(&legacy_manifest, "{\"name\":\"dev.herdr.mcp\"}\n").unwrap();

    let mmmux_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let herdr_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let secure_prefs = json!({
        "extensions": {
            "settings": {
                (mmmux_id): {
                    "path": "/Users/test/mmmux/extension",
                    "manifest": { "name": "mmmux - Dual-Engine AI Connector", "short_name": "mmmux" }
                },
                (herdr_id): {
                    "path": "/Users/test/Documents/herdr-mcp/extension",
                    "manifest": { "name": "Herdr Browser Bridge", "short_name": "Herdr" }
                }
            }
        }
    });
    fs::write(
        profile_default.join("Secure Preferences"),
        secure_prefs.to_string(),
    )
    .unwrap();

    let discovered = discover_browser_base_dirs(&home, &[]);
    assert!(discovered.contains(&browser_dir));

    let report = install_with_paths(
        &home,
        &config_dir,
        &NativeHostInstallOptions {
            replace_origins: true,
            ..NativeHostInstallOptions::default()
        },
    )
    .unwrap();
    assert!(report.ok);
    assert_eq!(report.host_name, NATIVE_HOST_NAME);
    assert!(
        report
            .allowed_origins
            .contains(&format!("chrome-extension://{mmmux_id}/"))
    );
    assert!(
        !report
            .allowed_origins
            .contains(&format!("chrome-extension://{herdr_id}/"))
    );

    let manifest_path = hosts_dir.join(format!("{NATIVE_HOST_NAME}.json"));
    assert!(manifest_path.is_file());
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["name"], NATIVE_HOST_NAME);
    assert_eq!(manifest["type"], "stdio");

    let status = status_with_paths(&home, &config_dir);
    assert!(status.wrapper_exists);
    assert!(status.origins_exists);
    assert!(status.browsers.iter().any(|b| b.installed));

    let _ = uninstall_with_paths(&home, &config_dir).unwrap();
    assert!(!manifest_path.exists());
    assert!(legacy_manifest.is_file());

    let _ = fs::remove_dir_all(&home);
}

#[tokio::test]
async fn extension_host_native_messaging_round_trip_and_sse_stream() {
    let dir = temp_dir("mm_nh_rt");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");

    // Fake `hc` binary returning JSON for `ls --json` (including machines) and tail for `read`.
    let fake_hc = dir.join("hc");
    let state_flag = dir.join("hc_state");
    fs::write(&state_flag, "working").unwrap();
    fs::write(
        &fake_hc,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  ST=$(cat \"{}\" 2>/dev/null || echo working)\n  echo '{{\"machines\":[{{\"name\":\"macmini\",\"state\":\"connected\"}},{{\"name\":\"r5c\",\"state\":\"disconnected\"}}],\"terminals\":[{{\"address\":\"t2c9\",\"agent\":\"codex\",\"status\":\"'\"$ST\"'\",\"where\":\"implementing\",\"cwd\":\"/tmp/ws_demo\"}}]}}'\n  exit 0\nfi\nif [ \"$1\" = \"read\" ]; then\n  echo 'tail line 1'\n  exit 0\nfi\nexit 0\n",
            state_flag.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let daemon_rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_test1".to_owned()),
    ));
    let ipc_handle = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt.ipc_state))
        .await
        .unwrap()
        .spawn();
    fs::write(config_dir.join("local-device-id"), "dev_test1\n").unwrap();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let ctx = Arc::new(NativeHostContext {
        config_dir,
        socket_path: sock_path,
        caller_origin: Some(origin.clone()),
        allowed_origins: vec![origin.clone()],
        hc_binary: Some(fake_hc.display().to_string()),
    });
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    // 1. Frame codec round-trip check
    let mut buf = Vec::new();
    let probe = json!({ "type": "identity", "request_id": "req_1" });
    write_native_frame(&mut buf, &probe).unwrap();
    let mut cursor = Cursor::new(buf);
    assert_eq!(read_native_frame(&mut cursor).unwrap().unwrap(), probe);
    assert!(read_native_frame(&mut cursor).unwrap().is_none());

    // 2. identity + capabilities
    dispatch_native_message(&ctx, &streams, &out_tx, probe).await;
    let id_resp = out_rx.recv().await.unwrap();
    assert_eq!(id_resp["active"], true);
    assert_eq!(id_resp["active_extension_origin"], origin);
    assert_eq!(id_resp["request_id"], "req_1");

    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "native_host_capabilities", "request_id": "req_2" }),
    )
    .await;
    let cap_resp = out_rx.recv().await.unwrap();
    assert_eq!(cap_resp["ok"], true);
    assert_eq!(cap_resp["capabilities"]["mmmux_v2_ipc"], true);

    // 3. GET /push/state (verifies pane, workspace, boot_id, endpoint_registered)
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "request", "request_id": "req_3", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let state_resp = out_rx.recv().await.unwrap();
    assert_eq!(state_resp["status"], 200);
    let state_body: Value = serde_json::from_str(state_resp["body"].as_str().unwrap()).unwrap();
    assert_eq!(state_body["ok"], true);
    assert_eq!(state_body["daemon_online"], true);
    assert_eq!(state_body["endpoint_registered"], true);
    assert!(
        state_body["boot_id"]
            .as_str()
            .is_some_and(|s| s.starts_with("boot_"))
    );
    assert_eq!(state_body["agents"][0]["id"], "t2c9");
    assert_eq!(state_body["agents"][0]["pane"], "t2c9");
    assert_eq!(
        state_body["agents"][0]["workspace"],
        state_body["agents"][0]["workspace_id"]
    );

    // 4. GET /extension/fleet (verifies local, observed_at_ms, authorization/connection/health, machines merge)
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "request", "request_id": "req_4", "method": "GET", "path": "/extension/fleet" }),
    )
    .await;
    let fleet_resp = out_rx.recv().await.unwrap();
    let fleet_body: Value = serde_json::from_str(fleet_resp["body"].as_str().unwrap()).unwrap();
    assert!(fleet_body["observed_at_ms"].as_u64().is_some());
    assert_eq!(fleet_body["local"]["device_id"], "dev_test1");
    assert_eq!(fleet_body["local"]["link_generation_stale"], false);
    assert_eq!(fleet_body["devices"][0]["device_id"], "dev_test1");
    assert_eq!(fleet_body["devices"][0]["this_device"], true);
    assert_eq!(fleet_body["devices"][0]["authorization"], "active");
    assert_eq!(fleet_body["devices"][0]["connection"], "online");
    assert_eq!(fleet_body["devices"][0]["health"], "ok");
    assert_eq!(fleet_body["devices"][0]["last_seen_ago_ms"], 0);
    assert_ne!(fleet_body["devices"][0]["name"], "local-workstation");
    let devices_arr = fleet_body["devices"].as_array().unwrap();
    let macmini = devices_arr
        .iter()
        .find(|d| d["device_id"] == "macmini")
        .expect("macmini machine merged");
    assert_eq!(macmini["connection"], "online");
    assert_eq!(macmini["health"], "ok");
    let r5c = devices_arr
        .iter()
        .find(|d| d["device_id"] == "r5c")
        .expect("r5c machine merged");
    assert_eq!(r5c["connection"], "offline");

    // 4b. POST /extension/browser/registry (endpoint.register, resource.observe, source_turn.observe)
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({
            "type": "request",
            "request_id": "req_reg1",
            "method": "POST",
            "path": "/extension/browser/registry",
            "body": json!({
                "operation": "endpoint.register",
                "profile_seed": "seed_demo_profile"
            }).to_string()
        }),
    )
    .await;
    let reg1_resp = out_rx.recv().await.unwrap();
    let reg1_body: Value = serde_json::from_str(reg1_resp["body"].as_str().unwrap()).unwrap();
    assert_eq!(reg1_body["ok"], true);
    let ep_ref = reg1_body["endpoint"]["endpoint_ref"].as_str().unwrap();
    assert!(ep_ref.starts_with("be_") && ep_ref.len() == 67);
    assert_eq!(reg1_body["endpoint"]["consent"]["webchat_control"], true);

    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({
            "type": "request",
            "request_id": "req_reg2",
            "method": "POST",
            "path": "/extension/browser/registry",
            "body": json!({
                "operation": "resource.observe",
                "kind": "account",
                "provider": "gemini",
                "native_identity": "google-account-sha256:abcd",
                "observation_generation": 3
            }).to_string()
        }),
    )
    .await;
    let reg2_resp = out_rx.recv().await.unwrap();
    let reg2_body: Value = serde_json::from_str(reg2_resp["body"].as_str().unwrap()).unwrap();
    assert_eq!(reg2_body["ok"], true);
    let res_ref = reg2_body["resource"]["resource_ref"].as_str().unwrap();
    assert!(res_ref.starts_with("br_") && res_ref.len() == 67);
    assert_eq!(reg2_body["observation_generation"], 3);

    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({
            "type": "request",
            "request_id": "req_reg3",
            "method": "POST",
            "path": "/extension/browser/registry",
            "body": json!({ "operation": "source_turn.observe" }).to_string()
        }),
    )
    .await;
    let reg3_resp = out_rx.recv().await.unwrap();
    let reg3_body: Value = serde_json::from_str(reg3_resp["body"].as_str().unwrap()).unwrap();
    assert_eq!(reg3_body["ok"], true);

    // 5. POST /mcp (mmmux_call pane.read)
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({
            "type": "request",
            "request_id": "req_5",
            "method": "POST",
            "path": "/mcp",
            "body": json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "mmmux_call",
                    "arguments": {
                        "method": "pane.read",
                        "params": { "target": "t2c9", "lines": 20 }
                    }
                }
            }).to_string()
        }),
    )
    .await;
    let mcp_resp = out_rx.recv().await.unwrap();
    let mcp_body: Value = serde_json::from_str(mcp_resp["body"].as_str().unwrap()).unwrap();
    let text = mcp_body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("tail line 1"));

    // 6. stream_open /push/events + stream_close
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "stream_open", "stream_id": "s_1", "path": "/push/events" }),
    )
    .await;
    let open_msg = out_rx.recv().await.unwrap();
    assert_eq!(open_msg["type"], "stream_open");
    assert_eq!(open_msg["status"], 200);
    let chunk_msg = out_rx.recv().await.unwrap();
    assert_eq!(chunk_msg["type"], "stream_chunk");
    let sse_bytes = BASE64_STANDARD
        .decode(chunk_msg["chunk_b64"].as_str().unwrap())
        .unwrap();
    assert!(
        String::from_utf8(sse_bytes)
            .unwrap()
            .contains("event: hello")
    );

    // 6b. SSE incremental transition: working -> done emits agent_output + agent_settled
    let mut prev_panes = HashMap::new();
    let ws_id = state_body["agents"][0]["workspace"]
        .as_str()
        .unwrap()
        .to_owned();
    prev_panes.insert(
        "t2c9".to_owned(),
        (ws_id.clone(), "codex".to_owned(), "working".to_owned()),
    );
    let mut prev_ws = std::collections::HashSet::new();
    let mut seq = 0u64;
    fs::write(&state_flag, "done").unwrap();
    assert!(
        poll_and_emit_sse_transitions(
            &ctx,
            "s_1",
            &out_tx,
            &mut prev_panes,
            &mut prev_ws,
            &mut seq
        )
        .await
    );
    let mut emitted_sse = String::new();
    while let Ok(frame) = out_rx.try_recv() {
        if frame["type"] == "stream_chunk" {
            let decoded = BASE64_STANDARD
                .decode(frame["chunk_b64"].as_str().unwrap())
                .unwrap();
            emitted_sse.push_str(&String::from_utf8(decoded).unwrap());
        }
    }
    assert!(emitted_sse.contains("event: workspace_upsert"));
    assert!(emitted_sse.contains("event: agent_output"));
    assert!(emitted_sse.contains("tail line 1"));
    assert!(emitted_sse.contains("event: agent_settled"));
    assert_eq!(seq, 1);

    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "stream_close", "stream_id": "s_1" }),
    )
    .await;
    let end_msg = out_rx.recv().await.unwrap();
    assert_eq!(end_msg["type"], "stream_end");

    ipc_handle.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn extension_host_stream_wire_message_matches_local_auth_handshake() {
    let dir = temp_dir("mm_nh_stream_wire");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");

    let fake_hc = dir.join("hc");
    let state_flag = dir.join("hc_state");
    fs::write(&state_flag, "idle").unwrap();
    fs::write(
        &fake_hc,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  ST=$(cat \"{}\" 2>/dev/null || echo idle)\n  echo '{{\"machines\":[],\"terminals\":[{{\"address\":\"t2m2\",\"agent\":\"codex\",\"status\":\"'\"$ST\"'\",\"where\":\"running\",\"cwd\":\"/tmp/ws_wire\"}}]}}'\n  exit 0\nfi\nif [ \"$1\" = \"read\" ]; then\n  echo 'wire tail output'\n  exit 0\nfi\nexit 0\n",
            state_flag.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let daemon_rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_wire".to_owned()),
    ));
    let ipc_handle = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt.ipc_state))
        .await
        .unwrap()
        .spawn();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let ctx = Arc::new(NativeHostContext {
        config_dir,
        socket_path: sock_path,
        caller_origin: Some(origin.clone()),
        allowed_origins: vec![origin],
        hc_binary: Some(fake_hc.display().to_string()),
    });
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    // Exact wire shape emitted by extension/local-auth.js openLocalHerdrStream (no stream_id).
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({
            "type": "stream",
            "base_url": "http://127.0.0.1:8772",
            "path": "/push/events?browser_endpoint_ref=be_test",
            "timeout_ms": 10000
        }),
    )
    .await;

    let open_msg = out_rx.recv().await.unwrap();
    assert_eq!(open_msg["type"], "stream_open");
    assert_eq!(open_msg["status"], 200);
    assert_eq!(open_msg["transport"], "native");
    assert_eq!(open_msg["stream_id"], "stream_1");

    let hello_msg = out_rx.recv().await.unwrap();
    assert_eq!(hello_msg["type"], "stream_chunk");
    assert_eq!(hello_msg["stream_id"], "stream_1");
    let hello_bytes = BASE64_STANDARD
        .decode(hello_msg["chunk_b64"].as_str().unwrap())
        .unwrap();
    let hello_text = String::from_utf8(hello_bytes).unwrap();
    assert!(hello_text.contains("event: hello"));

    let mut prev_panes = HashMap::new();
    let mut prev_ws = std::collections::HashSet::new();
    let mut seq = 0u64;

    // Seed baseline from idle state, then transition idle -> working -> done.
    assert!(
        poll_and_emit_sse_transitions(
            &ctx,
            "stream_1",
            &out_tx,
            &mut prev_panes,
            &mut prev_ws,
            &mut seq
        )
        .await
    );
    while out_rx.try_recv().is_ok() {}

    fs::write(&state_flag, "working").unwrap();
    assert!(
        poll_and_emit_sse_transitions(
            &ctx,
            "stream_1",
            &out_tx,
            &mut prev_panes,
            &mut prev_ws,
            &mut seq
        )
        .await
    );
    let mut working_sse = String::new();
    while let Ok(frame) = out_rx.try_recv() {
        if frame["type"] == "stream_chunk" {
            let decoded = BASE64_STANDARD
                .decode(frame["chunk_b64"].as_str().unwrap())
                .unwrap();
            working_sse.push_str(&String::from_utf8(decoded).unwrap());
        }
    }
    assert!(working_sse.contains("event: agent_working"));

    fs::write(&state_flag, "done").unwrap();
    assert!(
        poll_and_emit_sse_transitions(
            &ctx,
            "stream_1",
            &out_tx,
            &mut prev_panes,
            &mut prev_ws,
            &mut seq
        )
        .await
    );
    let mut settled_sse = String::new();
    while let Ok(frame) = out_rx.try_recv() {
        if frame["type"] == "stream_chunk" {
            let decoded = BASE64_STANDARD
                .decode(frame["chunk_b64"].as_str().unwrap())
                .unwrap();
            settled_sse.push_str(&String::from_utf8(decoded).unwrap());
        }
    }
    assert!(settled_sse.contains("event: agent_output"));
    assert!(settled_sse.contains("wire tail output"));
    assert!(settled_sse.contains("event: agent_settled"));
    assert_eq!(seq, 1);

    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "stream_close", "stream_id": "stream_1" }),
    )
    .await;
    let end_msg = out_rx.recv().await.unwrap();
    assert_eq!(end_msg["type"], "stream_end");

    ipc_handle.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn extension_host_boot_id_is_stable_across_contexts_and_advances_on_socket_rebuild() {
    let dir = temp_dir("mm_nh_boot_id");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");

    let fake_hc = dir.join("hc");
    fs::write(
        &fake_hc,
        "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  echo '{\"machines\":[],\"terminals\":[]}'\n  exit 0\nfi\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let make_ctx = |sp: PathBuf| {
        Arc::new(NativeHostContext {
            config_dir: config_dir.clone(),
            socket_path: sp,
            caller_origin: Some(origin.clone()),
            allowed_origins: vec![origin.clone()],
            hc_binary: Some(fake_hc.display().to_string()),
        })
    };

    // Part A: Live daemon IPC returns identical boot_id across two independent contexts
    // (short /push/state host vs long /push/events stream host) and advances on restart.
    let daemon_rt_1 = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_boot1".to_owned()),
    ));
    let ipc_1 = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt_1.ipc_state))
        .await
        .unwrap()
        .spawn();

    let ctx_state = make_ctx(sock_path.clone());
    let ctx_stream = make_ctx(sock_path.clone());
    let streams_a = Arc::new(Mutex::new(HashMap::new()));
    let streams_b = Arc::new(Mutex::new(HashMap::new()));
    let (tx_a, mut rx_a) = mpsc::unbounded_channel::<Value>();
    let (tx_b, mut rx_b) = mpsc::unbounded_channel::<Value>();

    dispatch_native_message(
        &ctx_state,
        &streams_a,
        &tx_a,
        json!({ "type": "request", "request_id": "boot_state_1", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let state_resp_1 = rx_a.recv().await.unwrap();
    let state_body_1: Value = serde_json::from_str(state_resp_1["body"].as_str().unwrap()).unwrap();
    let boot_id_state = state_body_1["boot_id"].as_str().unwrap().to_owned();
    assert!(boot_id_state.starts_with("boot_") && boot_id_state.len() == 21);

    dispatch_native_message(
        &ctx_stream,
        &streams_b,
        &tx_b,
        json!({
            "type": "stream",
            "base_url": "http://127.0.0.1:8772",
            "path": "/push/events?browser_endpoint_ref=be_boot",
            "timeout_ms": 10000
        }),
    )
    .await;
    let _open = rx_b.recv().await.unwrap();
    let hello_chunk = rx_b.recv().await.unwrap();
    let hello_bytes = BASE64_STANDARD
        .decode(hello_chunk["chunk_b64"].as_str().unwrap())
        .unwrap();
    let hello_text = String::from_utf8(hello_bytes).unwrap();
    let hello_data = hello_text
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    let hello_json: Value = serde_json::from_str(hello_data).unwrap();
    assert_eq!(hello_json["boot_id"].as_str().unwrap(), boot_id_state);

    dispatch_native_message(
        &ctx_stream,
        &streams_b,
        &tx_b,
        json!({ "type": "stream_close", "stream_id": "stream_1" }),
    )
    .await;
    let _ = rx_b.recv().await.unwrap();
    ipc_1.shutdown().await;
    let _ = fs::remove_file(&sock_path);

    let daemon_rt_2 = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_boot1".to_owned()),
    ));
    let ipc_2 = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt_2.ipc_state))
        .await
        .unwrap()
        .spawn();
    dispatch_native_message(
        &ctx_state,
        &streams_a,
        &tx_a,
        json!({ "type": "request", "request_id": "boot_state_2", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let state_resp_2 = rx_a.recv().await.unwrap();
    let state_body_2: Value = serde_json::from_str(state_resp_2["body"].as_str().unwrap()).unwrap();
    let boot_id_restarted = state_body_2["boot_id"].as_str().unwrap().to_owned();
    assert_ne!(boot_id_restarted, boot_id_state);
    ipc_2.shutdown().await;

    // Part B: Offline socket inode fallback stays stable across contexts and changes when recreated.
    let offline_sock = dir.join("offline_mmmuxd.sock");
    fs::write(&offline_sock, b"sock_v1").unwrap();
    let ctx_off_1 = make_ctx(offline_sock.clone());
    let ctx_off_2 = make_ctx(offline_sock.clone());
    dispatch_native_message(
        &ctx_off_1,
        &streams_a,
        &tx_a,
        json!({ "type": "request", "request_id": "off_1", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let off_body_1: Value =
        serde_json::from_str(rx_a.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    dispatch_native_message(
        &ctx_off_2,
        &streams_b,
        &tx_b,
        json!({ "type": "request", "request_id": "off_2", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let off_body_2: Value =
        serde_json::from_str(rx_b.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(off_body_1["boot_id"], off_body_2["boot_id"]);

    // Create a replacement file before renaming so APFS assigns a distinct inode.
    let offline_sock_next = dir.join("offline_mmmuxd.sock.new");
    fs::write(&offline_sock_next, b"sock_v2").unwrap();
    fs::rename(&offline_sock_next, &offline_sock).unwrap();
    dispatch_native_message(
        &ctx_off_1,
        &streams_a,
        &tx_a,
        json!({ "type": "request", "request_id": "off_3", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let off_body_3: Value =
        serde_json::from_str(rx_a.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_ne!(off_body_3["boot_id"], off_body_1["boot_id"]);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn push_mcp_activity_tracks_real_call_and_mutation_counters() {
    let dir = temp_dir("mm_nh_mcp_activity");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");

    let fake_hc = dir.join("hc");
    fs::write(
        &fake_hc,
        "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  echo '{\"machines\":[],\"terminals\":[]}'\n  exit 0\nfi\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let daemon_rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_act1".to_owned()),
    ));
    let ipc_handle = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt.ipc_state))
        .await
        .unwrap()
        .spawn();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let ctx = Arc::new(NativeHostContext {
        config_dir: config_dir.clone(),
        socket_path: sock_path.clone(),
        caller_origin: Some(origin.clone()),
        allowed_origins: vec![origin],
        hc_binary: Some(fake_hc.display().to_string()),
    });
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = mpsc::unbounded_channel();

    dispatch_native_message(
        &ctx,
        &streams,
        &tx,
        json!({ "type": "request", "request_id": "st_1", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let state_body: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    let expected_boot_id = state_body["boot_id"].as_str().unwrap().to_owned();

    let fetch_act = || {
        let ctx = Arc::clone(&ctx);
        let streams = Arc::clone(&streams);
        let tx = tx.clone();
        async move {
            dispatch_native_message(
                &ctx,
                &streams,
                &tx,
                json!({
                    "type": "request",
                    "request_id": "act_req",
                    "method": "GET",
                    "path": "/push/mcp-activity",
                }),
            )
            .await;
        }
    };

    fetch_act().await;
    let act0: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(act0["ok"], true);
    assert_eq!(act0["boot_id"].as_str().unwrap(), expected_boot_id);
    assert_eq!(act0["mcp_call_seq"], 0);
    assert_eq!(act0["mcp_mutation_seq"], 0);
    assert!(act0["last_mcp_call_at_ms"].is_null());
    assert!(act0["last_mcp_mutation_at_ms"].is_null());

    let mk_ev =
        |id: &str, tool: &str, outcome: &str| mmmux_proto::orchestration::LocalAuditEventV2 {
            event_id: id.to_owned(),
            created_at_unix: 1_700_000_000,
            tool_name: tool.to_owned(),
            sub_action: None,
            route: "direct".to_owned(),
            caller: "ext".to_owned(),
            outcome: outcome.to_owned(),
            latency_ms: 5,
            path_hash: "deadbeef".to_owned(),
            bytes_meta: 12,
            error_code: None,
            error_detail: None,
        };

    daemon_rt
        .ipc_state
        .push_local_audit_event(mk_ev("e1", "mmmux_fs_read", "ok"));
    fetch_act().await;
    let act1: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(act1["mcp_call_seq"], 1);
    assert_eq!(act1["mcp_mutation_seq"], 0);
    assert!(act1["last_mcp_call_at_ms"].as_u64().is_some());
    assert!(act1["last_mcp_mutation_at_ms"].is_null());

    daemon_rt
        .ipc_state
        .push_local_audit_event(mk_ev("e2", "mmmux_exec", "ok"));
    fetch_act().await;
    let act2: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(act2["mcp_call_seq"], 2);
    assert_eq!(act2["mcp_mutation_seq"], 1);
    assert!(act2["last_mcp_mutation_at_ms"].as_u64().is_some());

    daemon_rt
        .ipc_state
        .push_local_audit_event(mk_ev("e3", "mmmux_exec", "denied"));
    fetch_act().await;
    let act3: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(act3["mcp_call_seq"], 3);
    assert_eq!(act3["mcp_mutation_seq"], 1);

    daemon_rt.ipc_state.record_mcp_activity(false);
    daemon_rt.ipc_state.record_mcp_activity(true);
    fetch_act().await;
    let act4: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    assert_eq!(act4["mcp_call_seq"], 5);
    assert_eq!(act4["mcp_mutation_seq"], 2);
    assert_eq!(daemon_rt.ipc_state.drain_local_audit_events(16).len(), 3);

    ipc_handle.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bare_shell_terminal_with_null_status_normalizes_to_idle() {
    let dir = temp_dir("mm_nh_bare_shell");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");

    let fake_hc = dir.join("hc");
    fs::write(
        &fake_hc,
        r#"#!/bin/sh
if [ "$1" = "ls" ]; then
  echo '{"machines":[],"terminals":[{"address":"t2sh","agent":"zsh","cwd":"/work/shell-only","status":null,"where":"tab1"},{"address":"t2ag","agent":"codex","cwd":"/work/agent-run","status":null,"where":"tab2"}]}'
  exit 0
fi
exit 0
"#,
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let ctx = Arc::new(NativeHostContext {
        config_dir,
        socket_path: sock_path,
        caller_origin: Some(origin.clone()),
        allowed_origins: vec![origin],
        hc_binary: Some(fake_hc.display().to_string()),
    });
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = mpsc::unbounded_channel();

    dispatch_native_message(
        &ctx,
        &streams,
        &tx,
        json!({ "type": "request", "request_id": "sh_1", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let body: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    let agents = body["agents"].as_array().unwrap();
    let zsh_agent = agents.iter().find(|a| a["pane"] == "t2sh").unwrap();
    let codex_agent = agents.iter().find(|a| a["pane"] == "t2ag").unwrap();
    assert_eq!(zsh_agent["status"], "idle");
    assert_eq!(codex_agent["status"], "working");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn push_state_and_sse_preserve_parent_and_terminal_name() {
    let dir = temp_dir("mm_nh_parent_meta");
    let config_dir = dir.join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let sock_path = dir.join("mmmuxd.sock");
    let state_flag = dir.join("child_status");
    fs::write(&state_flag, "working").unwrap();

    let fake_hc = dir.join("hc");
    fs::write(
        &fake_hc,
        format!(
            r#"#!/bin/sh
if [ "$1" = "ls" ]; then
  ST=$(cat "{}")
  printf '{{"machines":[],"terminals":[{{"address":"t2m2","agent":"codex","name":"lead","cwd":"/work/repo","status":"idle","where":"tab1"}},{{"address":"t2m9","agent":"codex","name":"worker-sub","parent":"t2m2","cwd":"/work/repo","status":"%s","where":"tab2"}}]}}\n' "$ST"
  exit 0
fi
if [ "$1" = "read" ]; then
  echo "sub output"
  exit 0
fi
exit 0
"#,
            state_flag.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();

    let origin = "chrome-extension://knpdclpdbbikgedpcclpmegmhgkifpgo/".to_owned();
    let ctx = Arc::new(NativeHostContext {
        config_dir,
        socket_path: sock_path,
        caller_origin: Some(origin.clone()),
        allowed_origins: vec![origin],
        hc_binary: Some(fake_hc.display().to_string()),
    });
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = mpsc::unbounded_channel();

    dispatch_native_message(
        &ctx,
        &streams,
        &tx,
        json!({ "type": "request", "request_id": "pm_1", "method": "GET", "path": "/push/state" }),
    )
    .await;
    let body: Value =
        serde_json::from_str(rx.recv().await.unwrap()["body"].as_str().unwrap()).unwrap();
    let agents = body["agents"].as_array().unwrap();
    let lead = agents.iter().find(|a| a["pane"] == "t2m2").unwrap();
    let child = agents.iter().find(|a| a["pane"] == "t2m9").unwrap();
    assert!(lead["parent"].is_null());
    assert_eq!(lead["terminal_name"], "lead");
    assert_eq!(child["parent"], "t2m2");
    assert_eq!(child["terminal_name"], "worker-sub");

    let ws_panes = body["workspaces"][0]["panes"].as_array().unwrap();
    let ws_child = ws_panes.iter().find(|p| p["pane"] == "t2m9").unwrap();
    assert_eq!(ws_child["parent"], "t2m2");
    assert_eq!(ws_child["terminal_name"], "worker-sub");

    let mut prev_panes = HashMap::new();
    let mut prev_ws = std::collections::HashSet::new();
    let mut seq = 0u64;
    assert!(
        poll_and_emit_sse_transitions(&ctx, "s_pm", &tx, &mut prev_panes, &mut prev_ws, &mut seq)
            .await
    );
    let mut working_sse = String::new();
    while let Ok(frame) = rx.try_recv() {
        if frame["type"] == "stream_chunk" {
            let decoded = BASE64_STANDARD
                .decode(frame["chunk_b64"].as_str().unwrap())
                .unwrap();
            working_sse.push_str(&String::from_utf8(decoded).unwrap());
        }
    }
    assert!(working_sse.contains("event: agent_working"));
    assert!(working_sse.contains("\"parent\":\"t2m2\""));
    assert!(working_sse.contains("\"terminal_name\":\"worker-sub\""));

    fs::write(&state_flag, "done").unwrap();
    assert!(
        poll_and_emit_sse_transitions(&ctx, "s_pm", &tx, &mut prev_panes, &mut prev_ws, &mut seq)
            .await
    );
    let mut settled_sse = String::new();
    while let Ok(frame) = rx.try_recv() {
        if frame["type"] == "stream_chunk" {
            let decoded = BASE64_STANDARD
                .decode(frame["chunk_b64"].as_str().unwrap())
                .unwrap();
            settled_sse.push_str(&String::from_utf8(decoded).unwrap());
        }
    }
    assert!(settled_sse.contains("event: agent_settled"));
    assert!(settled_sse.contains("\"parent\":\"t2m2\""));
    assert!(settled_sse.contains("\"terminal_name\":\"worker-sub\""));

    let _ = fs::remove_dir_all(&dir);
}
