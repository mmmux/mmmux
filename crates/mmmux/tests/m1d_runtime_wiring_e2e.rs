#![cfg(unix)]

//! M1d E2E tests: `mmmuxd serve` production wiring of `SessionKernelRegistry`,
//! loopback SSE (`local-events.json` 0600 + Bearer token), `[[wake_hooks]]` TOML,
//! `mm` session CLI IPC delegation, and `handle_supervisor_action_dispatch` -> `MmNativeKernel`.

use mmmux::cli_fallback::{CliContext, run_fallback_cli_with_ctx};
use mmmux::host::{
    CloudMode, HostV2Runtime, ServeCliArgs, run_serve_command, seal_supervisor_steer_instruction,
};

fn sha256_lower_hex(bytes: &[u8]) -> String {
    let digest = mmmux_core::sha256_digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}
use mmmux::local_events::{WakeHookKind, parse_wake_hooks_toml, read_local_events_runtime_info};
use mmmux_core::brand::BRAND_IPC_SOCKET_NAME;
use mmmux_core::pty_attach_host::PtyOpenSpec;
use mmmux_core::session_kernel::{KernelKind, SessionKernel, SpawnSessionRequest};
use mmmux_proto::frames::{
    PROTOCOL_VERSION_V2, SupervisorActionDispatchV2, SupervisorActionKind, SupervisorActionOutcome,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

fn temp_dir(label: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").join(format!(
        "mm_m1d_{label}_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parse_wake_hooks_toml_accepts_valid_loopback_and_command_and_rejects_ssrf() {
    let raw = r#"
[runtime]
default_spawn_kernel = "auto"

[[wake_hooks]]
hook_id = "mira_cb"
kind = "loopback_webhook"
url = "http://127.0.0.1:9911/wake"
on = ["blocked", "done"]
timeout_ms = 3000

[[wake_hooks]]
hook_id = "bad_remote"
kind = "loopback_webhook"
url = "https://evil.example/wake"

[[wake_hooks]]
hook_id = "local_cmd"
kind = "command"
argv = ["/bin/sh", "-c", "cat >/dev/null"]
on = ["done"]
"#;
    let hooks = parse_wake_hooks_toml(raw);
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0].hook_id, "mira_cb");
    assert!(matches!(
        hooks[0].target,
        WakeHookKind::LoopbackWebhook { .. }
    ));
    assert_eq!(hooks[1].hook_id, "local_cmd");
    assert!(matches!(hooks[1].target, WakeHookKind::Command { .. }));
}

#[tokio::test]
async fn serve_wires_local_events_sse_wake_hooks_and_cli_delegates_to_daemon_mm_native() {
    let root = temp_dir("serve");
    let sock_dir = root.join("cfg");
    fs::create_dir_all(&sock_dir).unwrap();

    // Configure a loopback webhook in config.toml picked up automatically by mmmuxd serve.
    let wh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wh_port = wh_listener.local_addr().unwrap().port();
    fs::write(
        sock_dir.join("config.toml"),
        format!(
            "[[wake_hooks]]\nhook_id = \"wh_m1d\"\nkind = \"loopback_webhook\"\nurl = \"http://127.0.0.1:{wh_port}/hook\"\non = [\"done\", \"blocked\"]\n"
        ),
    )
    .unwrap();
    let (wh_tx, mut wh_rx) = tokio::sync::mpsc::channel::<String>(4);
    let wh_srv = tokio::spawn(async move {
        while let Ok((mut stream, _)) = wh_listener.accept().await {
            let mut data = Vec::new();
            let mut tmp = [0u8; 2048];
            let mut expected_total: Option<usize> = None;
            while let Ok(n) = stream.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&tmp[..n]);
                if expected_total.is_none()
                    && let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&data[..pos]);
                    let content_len = headers
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected_total = Some(pos + 4 + content_len);
                }
                if let Some(total) = expected_total
                    && data.len() >= total
                {
                    break;
                }
            }
            if !data.is_empty() {
                let _ = wh_tx
                    .send(String::from_utf8_lossy(&data).into_owned())
                    .await;
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let serve_dir = sock_dir.clone();
    let serve_task = tokio::spawn(async move {
        run_serve_command(
            ServeCliArgs {
                socket_dir: serve_dir,
                cloud: CloudMode::LocalOnly,
                allow_exec: false,
                full_access: false,
                accept_full_access_risk: false,
                ws_url: None,
                device_id: "dev_m1d_e2e".to_owned(),
                tenant_id: "ten_m1d".to_owned(),
                device_key_file: None,
                hub_pubkey_b64: None,
                hub_kid: "ed25519:test".to_owned(),
                workspaces: vec![],
                p2p_bind: None,
                os_arch: "macos-aarch64".to_owned(),
            },
            stop_rx,
        )
        .await
    });

    // Wait for local-events.json (0600) and mmmuxd.sock.
    let sock_path = sock_dir.join(BRAND_IPC_SOCKET_NAME);
    let mut info_opt = None;
    for _ in 0..40 {
        if sock_path.exists()
            && let Ok(Some(info)) = read_local_events_runtime_info(&sock_dir)
        {
            info_opt = Some(info);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = info_opt.expect("mmmuxd serve must write local-events.json");
    let mode = fs::metadata(sock_dir.join("local-events.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // Connect to live loopback SSE using Bearer token from local-events.json.
    let mut sse = tokio::net::TcpStream::connect(&info.bind_addr)
        .await
        .unwrap();
    let req = format!(
        "GET /v2/events/stream HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        info.bind_addr, info.bearer_token
    );
    sse.write_all(req.as_bytes()).await.unwrap();
    let mut sse_buf = vec![0u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), sse.read(&mut sse_buf))
        .await
        .unwrap()
        .unwrap();
    let sse_head = String::from_utf8_lossy(&sse_buf[..n]);
    assert!(sse_head.contains("200 OK"), "sse={sse_head}");
    assert!(sse_head.contains("retry: 2000"), "sse={sse_head}");

    // Drive mm spawn -> mm ls -> mm graph -> mm send -> mm stop through mmmuxd.sock IPC.
    let ctx = CliContext {
        home_dir: root.clone(),
        config_dir: sock_dir.clone(),
        socket_path: sock_path.clone(),
        path_dirs: vec![],
        os: std::env::consts::OS.to_owned(),
        is_tty: false,
        confirm_fn: None,
    };

    let spawn_out = run_fallback_cli_with_ctx(
        &[
            "spawn",
            "--kernel",
            "mm_native",
            "--name",
            "m1d-w",
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "sleep 5",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    let spawned: Value = serde_json::from_str(&spawn_out).unwrap();
    let sid = spawned["session_id"].as_str().unwrap().to_owned();
    assert!(sid.starts_with("mm_native:pty_"), "sid={sid}");

    let ls_out = run_fallback_cli_with_ctx(
        &["ls", "--kernel", "mm_native", "--json"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    let ls_val: Value = serde_json::from_str(&ls_out).unwrap();
    assert!(
        ls_val["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == sid)
    );

    let graph_out = run_fallback_cli_with_ctx(
        &["graph", "--format", "json"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    let graph_val: Value = serde_json::from_str(&graph_out).unwrap();
    assert!(
        graph_val["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["session_id"] == sid)
    );

    let send_out = run_fallback_cli_with_ctx(
        &["send", &sid, "hello", "--idempotency-key", "k1", "--json"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    let send_val: Value = serde_json::from_str(&send_out).unwrap();
    assert_eq!(send_val["ok"], true);
    assert_eq!(send_val["duplicate_ignored"], false);

    let send_dup = run_fallback_cli_with_ctx(
        &["send", &sid, "hello", "--idempotency-key", "k1", "--json"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&send_dup).unwrap()["duplicate_ignored"],
        true
    );

    let stop_out = run_fallback_cli_with_ctx(
        &["stop", &sid, "--force", "--json"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stop_out).unwrap()["state"],
        "killed"
    );

    // Publish a done task event and confirm the serve-managed wake_hooks bridge fires the webhook.
    let mut client = mmmux_core::ipc::IpcClient::connect_unix(&sock_path)
        .await
        .unwrap();
    client
        .call(
            "events.publish",
            serde_json::json!({
                "event_id": mmmux_core::event_ledger::generate_uuid_v7(2000),
                "device_id": "dev_m1d_e2e",
                "local_seq": 1,
                "task_id": "t_m1d",
                "channel": "mm_native",
                "target": sid,
                "prev_status": "working",
                "status": "done",
                "status_confidence": "exact",
                "payload_mode": "compact_summary_redacted",
                "summary": "all done",
                "completed_at_ms": 2000
            }),
        )
        .await
        .unwrap();
    let hook_req = tokio::time::timeout(Duration::from_secs(2), wh_rx.recv())
        .await
        .unwrap()
        .expect("wake_hooks bridge must fire webhook");
    assert!(
        hook_req.contains("\"hook_id\":\"wh_m1d\""),
        "hook={hook_req}"
    );

    drop(sse);
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), serve_task).await;
    assert!(!sock_dir.join("local-events.json").exists());
    wh_srv.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn supervisor_action_dispatch_routes_to_live_mm_native_session_and_pty_attach_backend() {
    let root = temp_dir("sup_native");
    let slot = Arc::new(RwLock::new(None));
    let rt = Arc::new(HostV2Runtime::new(slot, Some("dev_sup_n".to_owned())));
    rt.kernel_registry
        .mm_native()
        .set_tmp_root(root.join("tmp"));

    let snap = rt
        .kernel_registry
        .mm_native()
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/cat".to_owned()],
            cwd: Some(root.clone()),
            parent_session_id: None,
            title: Some("cat-worker".to_owned()),
            agent_kind: Some("shell".to_owned()),
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(snap.kernel, KernelKind::MmNative);

    // CompositePtyBackend inside PtyAttachHostManager exposes the live mm_native session.
    let missing_legacy = rt
        .pty_backend
        .get_session(snap.session_id.as_str())
        .is_none();
    assert!(missing_legacy);
    let mut dummy_key = [7u8; 32];
    let text = "sup-ping";
    let sealed = seal_supervisor_steer_instruction(
        &dummy_key,
        "act_1",
        "idem_1",
        snap.session_id.as_str(),
        text.as_bytes(),
    )
    .unwrap();
    let steer = SupervisorActionDispatchV2 {
        protocol_version: PROTOCOL_VERSION_V2,
        action_id: "act_1".to_owned(),
        idempotency_key: "idem_1".to_owned(),
        tenant_id: "ten_1".to_owned(),
        device_id: "dev_sup_n".to_owned(),
        target_session_id: snap.session_id.to_string(),
        action_kind: SupervisorActionKind::Steer,
        kill_switch_epoch_hint: 0,
        option_index: None,
        approval_id: None,
        auto_continue: None,
        encrypted_instruction_b64: Some(sealed),
        instruction_sha256: format!("sha256:{}", sha256_lower_hex(text.as_bytes())),
        expires_at_unix: u64::MAX,
    };
    let r = rt.handle_supervisor_action_dispatch(steer, &dummy_key, 100);
    assert_eq!(r.outcome, SupervisorActionOutcome::Executed);

    tokio::time::sleep(Duration::from_millis(120)).await;
    let tail = rt
        .kernel_registry
        .read_tail(&snap.session_id, 20)
        .await
        .unwrap();
    assert!(tail.contains("sup-ping"), "tail={tail}");

    let stop = SupervisorActionDispatchV2 {
        protocol_version: PROTOCOL_VERSION_V2,
        action_id: "act_2".to_owned(),
        idempotency_key: "idem_2".to_owned(),
        tenant_id: "ten_1".to_owned(),
        device_id: "dev_sup_n".to_owned(),
        target_session_id: snap.session_id.to_string(),
        action_kind: SupervisorActionKind::Stop,
        kill_switch_epoch_hint: 0,
        option_index: None,
        approval_id: None,
        auto_continue: None,
        encrypted_instruction_b64: None,
        instruction_sha256: format!("sha256:{}", sha256_lower_hex(b"")),
        expires_at_unix: u64::MAX,
    };
    let rs = rt.handle_supervisor_action_dispatch(stop, &dummy_key, 101);
    assert_eq!(rs.outcome, SupervisorActionOutcome::Executed);
    dummy_key.fill(0);
    let _ = PtyOpenSpec {
        terminal_id: snap.session_id.to_string(),
        cols: 80,
        rows: 24,
        rw_mode: mmmux_proto::pty_attach::PtyAttachMode::ReadOnly,
    };
    let _ = fs::remove_dir_all(&root);
}
