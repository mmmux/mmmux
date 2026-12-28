use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use mmmux::host::HostV2Runtime;
use mmmux::native_host::{
    NativeHostContext, dispatch_native_message, read_native_frame, write_native_frame,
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

    // Fake `hc` binary returning JSON for `ls --json` and tail for `read`.
    let fake_hc = dir.join("hc");
    fs::write(
        &fake_hc,
        "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  echo '{\"terminals\":[{\"address\":\"t2c9\",\"agent\":\"codex\",\"status\":\"working\",\"where\":\"implementing\",\"cwd\":\"/tmp/ws_demo\"}]}'\n  exit 0\nfi\nif [ \"$1\" = \"read\" ]; then\n  echo 'tail line 1'\n  exit 0\nfi\nexit 0\n",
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

    // 3. GET /push/state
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
    assert_eq!(state_body["agents"][0]["id"], "t2c9");

    // 4. GET /extension/fleet
    dispatch_native_message(
        &ctx,
        &streams,
        &out_tx,
        json!({ "type": "request", "request_id": "req_4", "method": "GET", "path": "/extension/fleet" }),
    )
    .await;
    let fleet_resp = out_rx.recv().await.unwrap();
    let fleet_body: Value = serde_json::from_str(fleet_resp["body"].as_str().unwrap()).unwrap();
    assert_eq!(fleet_body["devices"][0]["device_id"], "dev_test1");
    assert_eq!(fleet_body["devices"][0]["this_device"], true);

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
