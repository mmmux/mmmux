use mmmux_core::brand::{BRAND_CLI_PRIMARY, BinaryRole};
use mmmux_core::consumer_facade::{
    AdaptiveCommandOutcome, ToolProfile, WriteFileMode, apply_write_file,
    consumer_tool_definitions, detect_tool_profile, execute_adaptive_command,
};
use mmmux_core::direct_pool_port::{
    CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, ResidentDirectPoolPort,
    dispatch_with_fail_closed_fallback,
};
use mmmux_core::guard::{ApprovalDecision, GuardOutcome, LocalGuardPipeline, ScopedAutomationRule};
use mmmux_proto::entitlement::{EntitlementTicket, PlanTier};
use serde_json::json;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mm_ct_{label}_{}_{}",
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

fn paid_ticket() -> EntitlementTicket {
    EntitlementTicket {
        v: 1,
        kid: "ed25519:prod_kid_2026_01".to_owned(),
        jti: "ent_test".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_1".to_owned(),
        tier: PlanTier::Personal,
        max_devices: 2,
        device_rank: 1,
        capabilities: EntitlementTicket::personal_capabilities(),
        iat: 1_700_000_000,
        exp: 1_700_003_600,
        offline_grace_until: 1_700_086_400,
    }
}

#[test]
fn brand_manifest_and_argv0_role_dispatch() {
    assert_eq!(BRAND_CLI_PRIMARY, "mm");
    assert_eq!(
        BinaryRole::from_argv0(OsStr::new("/usr/local/bin/mm")),
        BinaryRole::CliPrimary
    );
    assert_eq!(
        BinaryRole::from_argv0(OsStr::new("mmmux")),
        BinaryRole::CliAlias
    );
    assert_eq!(
        BinaryRole::from_argv0(OsStr::new("mmmuxd")),
        BinaryRole::Daemon
    );

    assert!(
        !mmmux_core::brand::BRAND_ENTITLEMENT_PUBKEYS_V1.is_empty(),
        "BRAND_ENTITLEMENT_PUBKEYS_V1 must contain at least one production key"
    );
    for entry in mmmux_core::brand::BRAND_ENTITLEMENT_PUBKEYS_V1 {
        let mut parts = entry.split(':');
        assert_eq!(parts.next(), Some("ed25519"));
        let kid = parts.next().unwrap();
        assert!(!kid.is_empty());
        let b64 = parts.next().unwrap();
        assert!(parts.next().is_none());
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(b64.as_bytes())
            .expect("entitlement pubkey must decode as base64url no-pad");
        let bytes: [u8; 32] = raw.try_into().expect("entitlement pubkey must be 32 bytes");
        assert_ne!(
            bytes, [0u8; 32],
            "entitlement pubkey must not be zero placeholder"
        );
        ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .expect("entitlement pubkey must be a valid Ed25519 verifying key");
    }
}

#[tokio::test(start_paused = true)]
async fn consumer_facade_write_uniqueness_and_12s_command_promotion() {
    assert_eq!(
        detect_tool_profile(Some("claude-web"), None),
        ToolProfile::Consumer6
    );
    assert_eq!(
        detect_tool_profile(Some("cursor"), None),
        ToolProfile::Pro18
    );
    assert_eq!(
        detect_tool_profile(Some("chatgpt"), Some("pro")),
        ToolProfile::Pro18
    );
    assert_eq!(consumer_tool_definitions().len(), 6);

    let dir = temp_dir("facade");
    let file = dir.join("note.txt");
    apply_write_file(
        &file,
        WriteFileMode::Create {
            content: "alpha\nbeta\nalpha\n",
        },
    )
    .unwrap();

    // Ambiguous replace_text fails with line numbers and leaves file untouched.
    let err = apply_write_file(
        &file,
        WriteFileMode::ReplaceText {
            old_text: "alpha",
            new_text: "gamma",
        },
    )
    .unwrap_err();
    assert!(err.contains("2 occurrences"));
    assert!(err.contains("1, 3"));

    // Unique replace_text succeeds atomically.
    apply_write_file(
        &file,
        WriteFileMode::ReplaceText {
            old_text: "beta",
            new_text: "BETA",
        },
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "alpha\nBETA\nalpha\n");

    // Fast command finishes synchronously within 12s.
    let (fast_out, fast_handle) = execute_adaptive_command(
        "run_fast".to_owned(),
        Duration::from_secs(12),
        async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            (0, "ok".to_owned())
        },
        String::new(),
    )
    .await;
    assert_eq!(
        fast_out,
        AdaptiveCommandOutcome::SyncCompleted {
            exit_code: 0,
            output: "ok".to_owned(),
        }
    );
    assert!(fast_handle.is_none());

    // Long command promotes to background at 12s without aborting the task.
    let (slow_out, slow_handle) = execute_adaptive_command(
        "run_slow".to_owned(),
        Duration::from_secs(12),
        async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            (0, "finished_bg".to_owned())
        },
        "step 1...".to_owned(),
    )
    .await;
    assert_eq!(
        slow_out,
        AdaptiveCommandOutcome::PromotedToBackground {
            continue_run_id: "run_slow".to_owned(),
            tail_preview: "step 1...".to_owned(),
        }
    );
    let bg_res = slow_handle.expect("still running").await.unwrap();
    assert_eq!(bg_res, (0, "finished_bg".to_owned()));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test(start_paused = true)]
async fn guard_pipeline_symlink_escape_tier2_rules_and_tier3_20s_async_hold() {
    let root = temp_dir("guard");
    let ws = root.join("workspace");
    let outside = root.join("outside");
    let ssh_dir = root.join(".ssh");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&ssh_dir).unwrap();
    fs::write(outside.join("secret.txt"), "x").unwrap();
    fs::write(ssh_dir.join("id_ed25519"), "priv").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("escape_link")).unwrap();
    }

    let ws_canon = fs::canonicalize(&ws).unwrap();
    let outside_canon = fs::canonicalize(&outside).unwrap();

    let pipeline = LocalGuardPipeline::new(
        vec![ws_canon.clone()],
        vec![ScopedAutomationRule {
            rule_id: "rule_ci".to_owned(),
            path_prefix: outside_canon.clone(),
            allowed_tools: vec!["run_command".to_owned()],
            command_prefixes: vec!["cargo test".to_owned()],
            expires_at_unix: 2_000_000_000,
            remaining_uses: 1,
        }],
    );

    let ticket = EntitlementTicket {
        v: 1,
        kid: "ed25519:prod_kid_2026_01".to_owned(),
        jti: "ent_test_pro".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_1".to_owned(),
        tier: PlanTier::Pro,
        max_devices: 10,
        device_rank: 1,
        capabilities: EntitlementTicket::pro_capabilities(),
        iat: 1_700_000_000,
        exp: 1_700_003_600,
        offline_grace_until: 1_700_086_400,
    };
    let now = 1_700_000_100;

    // Gate 2 blocks ~/.ssh/id_*
    let ssh_res = pipeline
        .evaluate(
            &ticket,
            "claude",
            "dev_1",
            "read_files",
            &json!({}),
            &ssh_dir.join("id_ed25519"),
            None,
            now,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert!(matches!(ssh_res, GuardOutcome::RejectedSensitivePath(_)));

    // Gate 3 allows reads inside the workspace; writes and escaped paths require approval.
    fs::write(ws.join("main.rs"), "fn main(){}").unwrap();
    let ok_res = pipeline
        .evaluate(
            &ticket,
            "claude",
            "dev_1",
            "read_files",
            &json!({"path": "main.rs"}),
            &ws.join("main.rs"),
            None,
            now,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert_eq!(ok_res, GuardOutcome::AllowedTier1Workspace);

    // Gate 4 matches Tier 2 automation rule once, then decrements remaining_uses to 0.
    let rule_res = pipeline
        .evaluate(
            &ticket,
            "webhook",
            "dev_1",
            "run_command",
            &json!({"cmd": "cargo test"}),
            &outside.join("secret.txt"),
            Some("cargo test --all"),
            now,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert_eq!(
        rule_res,
        GuardOutcome::AllowedTier2Automation {
            rule_id: "rule_ci".to_owned()
        }
    );

    // Gate 5: symlink escape or out-of-workspace triggers Tier 3 20s async hold.
    let hold_args = json!({"path": "escape_link"});
    #[cfg(unix)]
    let esc_path = ws.join("escape_link");
    #[cfg(not(unix))]
    let esc_path = outside.join("secret.txt");

    let pending = pipeline
        .evaluate(
            &ticket,
            "claude-web",
            "dev_1",
            "write_file",
            &hold_args,
            &esc_path,
            None,
            now,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    let approval_id = match pending {
        GuardOutcome::ApprovalPending {
            approval_id,
            expires_in_sec,
        } => {
            assert_eq!(expires_in_sec, 300);
            approval_id
        }
        other => panic!("expected ApprovalPending, got {other:?}"),
    };

    // User approves after 20s timeout -> mints 5-min single-use canonical-args grant.
    pipeline
        .tier3
        .submit_decision(&approval_id, ApprovalDecision::AllowOnce, now + 25)
        .unwrap();

    // Fresh Web AI retry with same canonical args consumes single-use grant without re-prompting!
    let retry_ok = pipeline
        .evaluate(
            &ticket,
            "claude-web",
            "dev_1",
            "write_file",
            &hold_args,
            &esc_path,
            None,
            now + 26,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert_eq!(retry_ok, GuardOutcome::AllowedViaSingleUseGrant);

    // Kill Switch blocks everything immediately.
    pipeline.kill_switch.engage();
    let killed = pipeline
        .evaluate(
            &ticket,
            "claude",
            "dev_1",
            "read_files",
            &json!({}),
            &ws.join("main.rs"),
            None,
            now + 27,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert_eq!(killed, GuardOutcome::RejectedKillSwitch);

    let _ = fs::remove_dir_all(&root);
}

struct MockPool {
    mode: &'static str,
}

impl ResidentDirectPoolPort for MockPool {
    fn candidate_routes(&self, _target: &str) -> Vec<DirectRoute> {
        vec![
            DirectRoute::UserSpaceEasyTier,
            DirectRoute::TailnetDirect,
            DirectRoute::ManagedCloudRelay,
        ]
    }

    fn dispatch_on_route(
        &self,
        route: DirectRoute,
        _req: &CrossDeviceDispatchRequest,
    ) -> CrossDeviceOutcome {
        match (self.mode, route) {
            ("fallback_ok", DirectRoute::UserSpaceEasyTier) => CrossDeviceOutcome::NotDelivered {
                route,
                reason: "udp timeout pre-send".to_owned(),
            },
            ("fallback_ok", DirectRoute::TailnetDirect) => CrossDeviceOutcome::Delivered {
                route,
                result: json!({"ok": true}),
            },
            ("post_send_unknown", DirectRoute::UserSpaceEasyTier) => {
                CrossDeviceOutcome::PostSendUnknownFailClosed {
                    route,
                    reason: "socket dropped after write".to_owned(),
                }
            }
            ("post_send_unknown", _) => panic!("must NEVER fall back after PostSendUnknown"),
            _ => CrossDeviceOutcome::NotDelivered {
                route,
                reason: "unreachable".to_owned(),
            },
        }
    }
}

#[test]
fn direct_pool_port_enforces_pre_send_fallback_and_post_send_unknown_fail_closed() {
    let req = CrossDeviceDispatchRequest {
        target_device_or_alias: "studio-pc".to_owned(),
        client_request_id: "req_123".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "client_request_id".to_owned(),
        method: "write_file".to_owned(),
        payload: json!({"path": "a.txt"}),
    };

    let ok = dispatch_with_fail_closed_fallback(
        &MockPool {
            mode: "fallback_ok",
        },
        &req,
    );
    assert!(matches!(
        ok,
        CrossDeviceOutcome::Delivered {
            route: DirectRoute::TailnetDirect,
            ..
        }
    ));

    let fail_closed = dispatch_with_fail_closed_fallback(
        &MockPool {
            mode: "post_send_unknown",
        },
        &req,
    );
    assert!(matches!(
        fail_closed,
        CrossDeviceOutcome::PostSendUnknownFailClosed {
            route: DirectRoute::UserSpaceEasyTier,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn guard_blocks_dotenv_parent_traversal_and_escalates_destructive_commands() {
    use mmmux_core::guard::{GuardOutcome, LocalGuardPipeline};
    let root = temp_dir("guard_hardening");
    let ws = root.join("workspace");
    fs::create_dir_all(&ws).unwrap();
    let pipeline = LocalGuardPipeline::new(vec![ws.clone()], vec![]);
    let ticket = EntitlementTicket {
        v: 1,
        kid: "ed25519:prod_kid_2026_01".to_owned(),
        jti: "ent_test_pro".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_1".to_owned(),
        tier: PlanTier::Pro,
        max_devices: 10,
        device_rank: 1,
        capabilities: EntitlementTicket::pro_capabilities(),
        iat: 1_700_000_000,
        exp: 1_700_003_600,
        offline_grace_until: 1_700_086_400,
    };

    let env_res = pipeline
        .evaluate(
            &ticket,
            "user_1",
            "dev_1",
            "read_files",
            &json!({"paths": [ws.join(".env")]}),
            &ws.join(".env"),
            None,
            1_700_000_100,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert!(matches!(env_res, GuardOutcome::RejectedSensitivePath(_)));

    let trav = ws
        .join("nonexistent_sub")
        .join("..")
        .join("..")
        .join("escape.txt");
    let trav_res = pipeline
        .evaluate(
            &ticket,
            "user_1",
            "dev_1",
            "write_file",
            &json!({"path": trav}),
            &trav,
            None,
            1_700_000_100,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert!(matches!(trav_res, GuardOutcome::RejectedSensitivePath(_)));

    let outcome = pipeline
        .evaluate(
            &ticket,
            "user_1",
            "dev_1",
            "run_command",
            &json!({"cwd": ws, "command": "sudo rm -rf /tmp/foo"}),
            &ws,
            Some("sudo rm -rf /tmp/foo"),
            1_700_000_100,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, GuardOutcome::ApprovalPending { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn ipc_unix_socket_roundtrips_all_methods_and_sub_millisecond_pool_dispatch() {
    use mmmux_core::ipc::{
        ComputerStatus, DaemonIpcState, ERR_INVALID_PARAMS, ERR_KILL_SWITCH_ENGAGED, IpcClient,
        IpcServer, default_ipc_socket_path,
    };
    use mmmux_core::p2p_mesh::P2pMeshState;
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;

    // Verify canonical ~/.config/mmmux/mmmuxd.sock path helper
    assert!(
        default_ipc_socket_path(&PathBuf::from("/Users/alice"))
            .ends_with(".config/mmmux/mmmuxd.sock")
    );

    let root = temp_dir("ipc_unix");
    let ws = root.join("ws_initial");
    let ws_new = root.join("ws_added");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&ws_new).unwrap();

    // Short /tmp socket path to stay well below macOS 104-byte sun_path limit.
    let sock_path = PathBuf::from(format!(
        "/tmp/mm_ipc_{}_{}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let pipeline = Arc::new(LocalGuardPipeline::new(vec![ws.clone()], vec![]));
    let pool = Arc::new(MockPool {
        mode: "fallback_ok",
    });
    let state = Arc::new(DaemonIpcState::new(
        Arc::clone(&pipeline),
        pool,
        paid_ticket(),
        vec![ComputerStatus {
            device_id: "dev_gpu".to_owned(),
            name: "Ubuntu-GPU".to_owned(),
            os: "linux".to_owned(),
            online: true,
            route: DirectRoute::TailnetDirect,
            rtt_ms: Some(18),
            authorized_folders: vec![ws.to_string_lossy().into_owned()],
        }],
        ConnectMode::ManagedCloud,
    ));
    state.set_p2p_status(P2pMeshState::DirectP2PPromoted, Some(4.8));

    let server = IpcServer::bind_unix(&sock_path, Arc::clone(&state))
        .await
        .expect("bind unix sock")
        .spawn();

    let mut client = IpcClient::connect_unix(&sock_path)
        .await
        .expect("connect unix sock");

    // 1. daemon.status
    let status = client.daemon_status().await.unwrap();
    assert_eq!(status["daemon_name"], "mmmuxd");
    assert_eq!(status["protocol_version"], 2);
    assert_eq!(status["kill_switch_engaged"], false);
    assert_eq!(status["active_p2p_state"], "direct_p2_p_promoted");
    assert_eq!(status["p2p_rtt_ms"], 4.8);

    // 2. computers.list
    let computers = client.computers_list().await.unwrap();
    assert_eq!(computers["computers"].as_array().unwrap().len(), 1);
    assert_eq!(computers["computers"][0]["device_id"], "dev_gpu");

    // 3. workspaces.add (valid + sensitive rejection)
    let added = client
        .workspaces_add(&ws_new.to_string_lossy())
        .await
        .unwrap();
    assert_eq!(added["added"], true);

    let bad_env = client
        .workspaces_add(&ws_new.join(".env").to_string_lossy())
        .await
        .unwrap_err();
    assert_eq!(bad_env.code, ERR_INVALID_PARAMS);

    // 4. entitlement.status
    let ent = client.entitlement_status().await.unwrap();
    assert_eq!(ent["tier"], "personal");
    assert_eq!(ent["max_devices"], 2);

    // 5. guard.list_pending + guard.submit_decision (AllowOnce / TrustFolderSession / Deny)
    let now = 1_700_000_500;
    let apr_allow = pipeline
        .tier3
        .register_pending(
            "claude-web",
            "dev_local",
            "write_file",
            "/tmp/out.md",
            &json!({"path": "/tmp/out.md"}),
            now,
            20,
        )
        .unwrap();
    let apr_deny = pipeline
        .tier3
        .register_pending(
            "chatgpt-web",
            "dev_local",
            "run_command",
            "/tmp",
            &json!({"cwd": "/tmp"}),
            now,
            20,
        )
        .unwrap();

    let pending = client.guard_list_pending(Some(now + 1)).await.unwrap();
    assert_eq!(pending["pending"].as_array().unwrap().len(), 2);

    let dec1 = client
        .guard_submit_decision(&apr_allow, ApprovalDecision::AllowOnce, Some(now + 2), None)
        .await
        .unwrap();
    assert_eq!(dec1["accepted"], true);

    let dec2 = client
        .guard_submit_decision(&apr_deny, ApprovalDecision::Deny, Some(now + 2), None)
        .await
        .unwrap();
    assert_eq!(dec2["accepted"], true);

    let pending_after = client.guard_list_pending(Some(now + 3)).await.unwrap();
    assert_eq!(pending_after["pending"].as_array().unwrap().len(), 0);
    assert!(matches!(
        pipeline.tier3.resume_pending(&apr_allow, now + 4).unwrap(),
        GuardOutcome::ApprovedInTurn { .. }
    ));
    assert_eq!(
        pipeline.tier3.resume_pending(&apr_deny, now + 4).unwrap(),
        GuardOutcome::DeniedByUser
    );

    // 6. pool.dispatch (sub-ms delegation to ResidentDirectPoolPort)
    let dispatch_req = CrossDeviceDispatchRequest {
        target_device_or_alias: "dev_gpu".to_owned(),
        client_request_id: "req_ipc_1".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "client_request_id".to_owned(),
        method: "write_file".to_owned(),
        payload: json!({"path": "a.txt"}),
    };
    let dispatch_res = client.pool_dispatch(&dispatch_req).await.unwrap();
    assert_eq!(
        dispatch_res["outcome"]["Delivered"]["route"],
        "tailnet_direct"
    );
    assert!(dispatch_res["elapsed_us"].as_u64().unwrap() < 10_000);

    // 7. guard.set_kill_switch blocks pool.dispatch until resumed
    let ks_on = client.guard_set_kill_switch(true).await.unwrap();
    assert_eq!(ks_on["engaged"], true);
    let blocked = client.pool_dispatch(&dispatch_req).await.unwrap_err();
    assert_eq!(blocked.code, ERR_KILL_SWITCH_ENGAGED);

    let ks_off = client.guard_set_kill_switch(false).await.unwrap();
    assert_eq!(ks_off["engaged"], false);
    let resumed = client.pool_dispatch(&dispatch_req).await.unwrap();
    assert_eq!(resumed["outcome"]["Delivered"]["route"], "tailnet_direct");

    drop(client);
    server.shutdown().await;
    assert!(!sock_path.exists());
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ipc_loopback_tcp_allows_ndjson_and_rejects_browser_origin_header() {
    use mmmux_core::ipc::{DaemonIpcState, ERR_ORIGIN_FORBIDDEN, IpcClient, IpcServer};
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let root = temp_dir("ipc_tcp");
    let pipeline = Arc::new(LocalGuardPipeline::new(vec![root.clone()], vec![]));
    let pool = Arc::new(MockPool {
        mode: "post_send_unknown",
    });
    let state = Arc::new(DaemonIpcState::new(
        pipeline,
        pool,
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    ));

    // Non-loopback bind must be rejected
    let non_loopback =
        IpcServer::bind_loopback_tcp("0.0.0.0:0".parse().unwrap(), Arc::clone(&state)).await;
    assert!(non_loopback.is_err());

    let handle = IpcServer::bind_loopback_tcp("127.0.0.1:0".parse().unwrap(), Arc::clone(&state))
        .await
        .expect("bind loopback")
        .spawn();
    let addr = handle.tcp_addr().expect("tcp addr");

    // Valid NDJSON client roundtrip
    let mut client = IpcClient::connect_tcp(addr).await.expect("connect tcp");
    let status = client.daemon_status().await.unwrap();
    assert_eq!(status["daemon_name"], "mmmuxd");
    let dispatch = client
        .pool_dispatch(&CrossDeviceDispatchRequest {
            target_device_or_alias: "dev_win".to_owned(),
            client_request_id: "req_tcp_unknown".to_owned(),
            is_mutating: true,
            required_dedupe_kind: "client_request_id".to_owned(),
            method: "write_file".to_owned(),
            payload: json!({}),
        })
        .await
        .unwrap();
    assert!(
        dispatch["outcome"]
            .get("PostSendUnknownFailClosed")
            .is_some()
    );

    // Browser HTTP request carrying Origin header must be rejected with 403 Forbidden
    let mut raw = TcpStream::connect(addr).await.unwrap();
    raw.write_all(
        b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\n\r\n{}",
    )
    .await
    .unwrap();
    let mut http_buf = Vec::new();
    raw.read_to_end(&mut http_buf).await.unwrap();
    let http_resp = String::from_utf8_lossy(&http_buf);
    assert!(http_resp.starts_with("HTTP/1.1 403 Forbidden"));
    assert!(http_resp.contains("Origin"));

    // NDJSON frame with explicit "origin" field must also be rejected
    let mut raw_ndjson = TcpStream::connect(addr).await.unwrap();
    raw_ndjson
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"daemon.status\",\"params\":{},\"origin\":\"https://evil.example\"}\n",
        )
        .await
        .unwrap();
    raw_ndjson.shutdown().await.unwrap();
    let mut ndjson_buf = Vec::new();
    raw_ndjson.read_to_end(&mut ndjson_buf).await.unwrap();
    let ndjson_resp: serde_json::Value = serde_json::from_slice(&ndjson_buf).unwrap();
    assert_eq!(ndjson_resp["error"]["code"], ERR_ORIGIN_FORBIDDEN);

    // Wake Router IPC: wake.publish (with idempotent dedupe), wake.list, wake.ack
    let wake_payload = json!({
        "event_id": "wk_ipc_01",
        "run_id": "run_1",
        "task_id": "task_1",
        "dispatch_id": "disp_1",
        "pane_id": "pane_hc_01",
        "device_id": "dev_local",
        "outcome": "blocked",
        "artifact_head_sha": "24eda63",
        "compact_summary": "Awaiting folder trust",
        "decision_gate": "folder_trust",
        "created_at_ms": 1700000000000u64
    });
    let pub1 = client
        .call("wake.publish", wake_payload.clone())
        .await
        .unwrap();
    assert_eq!(pub1["accepted"], true);
    assert_eq!(pub1["deduped"], false);
    assert!(
        pub1["compact_receipt"]
            .as_str()
            .unwrap()
            .starts_with("[mmmux wake]")
    );
    let pub2 = client.call("wake.publish", wake_payload).await.unwrap();
    assert_eq!(pub2["deduped"], true);
    let listed = client.call("wake.list", json!({})).await.unwrap();
    assert_eq!(listed["events"].as_array().unwrap().len(), 1);
    let acked = client
        .call("wake.ack", json!({ "event_id": "wk_ipc_01" }))
        .await
        .unwrap();
    assert_eq!(acked["ok"], true);
    assert_eq!(acked["deduped"], false);
    let listed_after = client.call("wake.list", json!({})).await.unwrap();
    assert_eq!(listed_after["events"].as_array().unwrap().len(), 0);

    drop(client);
    handle.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p2p_mesh_tailscale_classifier_and_real_udp_ed25519_promotion_and_1500ms_failover() {
    use ed25519_dalek::SigningKey;
    use mmmux_core::p2p_mesh::{
        InFlightDeliveryPhase, P2pError, P2pMeshState, PairEd25519Identity, PeerAddressClass,
        PeerKeyring, TrackedInFlightFrame, UserSpaceUdpMeshNode, classify_peer_addr,
        preferred_route_for_addr, reconcile_with_wss_fallback,
    };
    use std::sync::Arc;
    use tokio::sync::watch;

    // 1. Read-only Tailscale CGNAT classifier checks
    assert_eq!(
        classify_peer_addr("100.64.0.1:41641".parse().unwrap()),
        PeerAddressClass::TailscaleCgnat
    );
    assert_eq!(
        classify_peer_addr("100.127.255.254:41641".parse().unwrap()),
        PeerAddressClass::TailscaleCgnat
    );
    assert_eq!(
        preferred_route_for_addr("100.100.100.100:41641".parse().unwrap()),
        DirectRoute::TailnetDirect
    );
    assert_eq!(
        classify_peer_addr("[fd7a:115c:a1e0::1]:41641".parse().unwrap()),
        PeerAddressClass::TailscaleCgnat
    );
    assert_eq!(
        classify_peer_addr("100.63.255.255:41641".parse().unwrap()),
        PeerAddressClass::PublicDirect
    );
    assert_eq!(
        classify_peer_addr("192.168.1.42:9000".parse().unwrap()),
        PeerAddressClass::LanPrivate
    );
    assert_eq!(
        classify_peer_addr("127.0.0.1:9000".parse().unwrap()),
        PeerAddressClass::Loopback
    );

    // 2. Privileged UDP ports (<1024) rejected without sudo
    let sk_a = SigningKey::from_bytes(&[11u8; 32]);
    let sk_b = SigningKey::from_bytes(&[22u8; 32]);
    let sk_mallory = SigningKey::from_bytes(&[99u8; 32]);

    let priv_res = UserSpaceUdpMeshNode::bind_unprivileged(
        "127.0.0.1:80".parse().unwrap(),
        "sess_1",
        PairEd25519Identity::new("peer_a", sk_a.clone()),
        PeerKeyring::default(),
    )
    .await;
    assert!(matches!(priv_res, Err(P2pError::InvalidBindPort(80))));

    // 3. Mutual Pair-Ed25519 key pinning + rogue signaling spoof rejection
    let mut ring_a = PeerKeyring::default();
    ring_a.pin_peer("peer_b", sk_b.verifying_key()).unwrap();

    let mut ring_b = PeerKeyring::default();
    ring_b.pin_peer("peer_a", sk_a.verifying_key()).unwrap();

    let mut ring_mallory = PeerKeyring::default();
    ring_mallory
        .pin_peer("peer_a", sk_a.verifying_key())
        .unwrap();

    let node_a = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            "127.0.0.1:0".parse().unwrap(),
            "sess_mesh_1",
            PairEd25519Identity::new("peer_a", sk_a),
            ring_a,
        )
        .await
        .unwrap(),
    );
    let node_b = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            "127.0.0.1:0".parse().unwrap(),
            "sess_mesh_1",
            PairEd25519Identity::new("peer_b", sk_b),
            ring_b,
        )
        .await
        .unwrap(),
    );
    // Mallory claims device_id "peer_b" but signs with wrong Ed25519 key!
    let node_mallory = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            "127.0.0.1:0".parse().unwrap(),
            "sess_mesh_1",
            PairEd25519Identity::new("peer_b", sk_mallory),
            ring_mallory,
        )
        .await
        .unwrap(),
    );

    let (mal_stop_tx, mal_stop_rx) = watch::channel(false);
    let mal_task = Arc::clone(&node_mallory).serve_until_shutdown(mal_stop_rx);
    let mal_addr = node_mallory.local_addr().unwrap();

    let spoof_err = node_a
        .probe_peer_once(
            "peer_b",
            mal_addr,
            Duration::from_millis(200),
            Some(Duration::from_millis(80)),
        )
        .await
        .unwrap_err();
    assert!(matches!(spoof_err, P2pError::SignatureInvalid(_)));
    assert_eq!(node_a.state(), P2pMeshState::ParallelDirectProbe);
    assert!(!node_a.is_peer_mutually_verified("peer_b"));
    let _ = mal_stop_tx.send(true);
    let _ = mal_task.await;

    // 4. Real dual-UdpSocket mutual Ed25519 probe -> 2 probes < 50ms -> DirectP2PPromoted
    let (b_stop_tx, b_stop_rx) = watch::channel(false);
    let b_task = Arc::clone(&node_b).serve_until_shutdown(b_stop_rx);
    let b_addr = node_b.local_addr().unwrap();

    for _ in 0..2 {
        let rtt = node_a
            .probe_peer_once(
                "peer_b",
                b_addr,
                Duration::from_millis(200),
                Some(Duration::from_millis(80)),
            )
            .await
            .unwrap();
        assert!(rtt < Duration::from_millis(50));
    }
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);
    assert!(node_a.is_peer_mutually_verified("peer_b"));
    // Give node_b's loop a moment to process the final ProbeAck
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(node_b.is_peer_mutually_verified("peer_a"));

    // Healthy heartbeat keeps DirectP2PPromoted
    let hb_ok = node_a.run_heartbeat_once("peer_b", b_addr).await.unwrap();
    assert!(hb_ok.is_none());
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);

    // 5. Track 2 in-flight frames, drop peer_b, switch to virtual clock, verify 1.5s failover
    node_a.track_inflight(TrackedInFlightFrame {
        request: CrossDeviceDispatchRequest {
            target_device_or_alias: "peer_b".to_owned(),
            client_request_id: "req_mut_sent".to_owned(),
            is_mutating: true,
            required_dedupe_kind: "client_request_id".to_owned(),
            method: "write_file".to_owned(),
            payload: json!({"path": "danger.txt"}),
        },
        phase: InFlightDeliveryPhase::SentAwaitingAck,
    });
    node_a.track_inflight(TrackedInFlightFrame {
        request: CrossDeviceDispatchRequest {
            target_device_or_alias: "peer_b".to_owned(),
            client_request_id: "req_unsent".to_owned(),
            is_mutating: true,
            required_dedupe_kind: "client_request_id".to_owned(),
            method: "write_file".to_owned(),
            payload: json!({"path": "safe.txt"}),
        },
        phase: InFlightDeliveryPhase::NotDelivered,
    });

    let _ = b_stop_tx.send(true);
    let _ = b_task.await;

    tokio::time::pause();
    let failover_start = tokio::time::Instant::now();

    assert!(
        node_a
            .run_heartbeat_once("peer_b", b_addr)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);

    assert!(
        node_a
            .run_heartbeat_once("peer_b", b_addr)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);

    let reconciliation = node_a
        .run_heartbeat_once("peer_b", b_addr)
        .await
        .unwrap()
        .expect("3rd missed 500ms heartbeat (1.5s) triggers zero-drop failover");

    assert!(failover_start.elapsed() >= Duration::from_millis(1500));
    assert_eq!(node_a.state(), P2pMeshState::RelayWssActive);
    assert_eq!(reconciliation.fail_closed_mutating.len(), 1);
    assert!(matches!(
        &reconciliation.fail_closed_mutating[0],
        CrossDeviceOutcome::PostSendUnknownFailClosed {
            route: DirectRoute::UserSpaceEasyTier,
            reason,
        } if reason.contains("req_mut_sent")
    ));
    assert_eq!(reconciliation.requeue_on_wss.len(), 1);
    assert_eq!(
        reconciliation.requeue_on_wss[0].client_request_id,
        "req_unsent"
    );

    // Reconcile over WSS: unsent frame delivers via ManagedCloudRelay; sent mutating stays fail-closed
    struct WssOnlyPool;
    impl ResidentDirectPoolPort for WssOnlyPool {
        fn candidate_routes(&self, _target: &str) -> Vec<DirectRoute> {
            vec![DirectRoute::ManagedCloudRelay]
        }
        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            req: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            assert_eq!(route, DirectRoute::ManagedCloudRelay);
            assert_eq!(req.client_request_id, "req_unsent");
            CrossDeviceOutcome::Delivered {
                route,
                result: json!({"ok": true}),
            }
        }
    }

    let outcomes = reconcile_with_wss_fallback(reconciliation, &WssOnlyPool);
    assert_eq!(outcomes.len(), 2);
    assert!(matches!(
        outcomes[0],
        CrossDeviceOutcome::PostSendUnknownFailClosed { .. }
    ));
    assert!(matches!(
        outcomes[1],
        CrossDeviceOutcome::Delivered {
            route: DirectRoute::ManagedCloudRelay,
            ..
        }
    ));

    let transitions = node_a.transitions();
    let states: Vec<(P2pMeshState, P2pMeshState)> =
        transitions.iter().map(|t| (t.from, t.to)).collect();
    assert_eq!(
        states,
        vec![
            (
                P2pMeshState::RelayWssActive,
                P2pMeshState::ParallelDirectProbe
            ),
            (
                P2pMeshState::ParallelDirectProbe,
                P2pMeshState::DirectP2PPromoted
            ),
            (
                P2pMeshState::DirectP2PPromoted,
                P2pMeshState::ZeroDropWssFailover
            ),
            (
                P2pMeshState::ZeroDropWssFailover,
                P2pMeshState::RelayWssActive
            ),
        ]
    );
}

#[tokio::test]
async fn tier3_approval_cannot_double_spend_and_ipc_rejects_bad_trust_path_atomically() {
    use mmmux_core::guard::{ApprovalDecision, GuardOutcome, LocalGuardPipeline};
    use mmmux_core::ipc::{DaemonIpcState, JsonRpcRequest};
    use mmmux_proto::entitlement::{EntitlementTicket, PlanTier};
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;
    use std::time::Duration;

    let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let args = json!({"path": "/tmp/one_shot_doc.txt", "content": "secret"});

    let pending = guard
        .tier3
        .request_approval(
            "user_1",
            "dev_1",
            "write_file",
            &args,
            1_000,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
    let GuardOutcome::ApprovalPending { approval_id, .. } = pending else {
        panic!("expected ApprovalPending");
    };
    guard
        .tier3
        .submit_decision(&approval_id, ApprovalDecision::AllowOnce, 1_005)
        .unwrap();
    // Duplicate decision submission must be rejected
    assert!(
        guard
            .tier3
            .submit_decision(&approval_id, ApprovalDecision::Deny, 1_006)
            .is_err()
    );

    let first_use = guard
        .tier3
        .request_approval(
            "user_1",
            "dev_1",
            "write_file",
            &args,
            1_010,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
    assert_eq!(first_use, GuardOutcome::AllowedViaSingleUseGrant);

    // Attempting resume_pending after single-use grant was already consumed MUST fail!
    assert!(guard.tier3.resume_pending(&approval_id, 1_011).is_err());

    // 2. IPC guard.submit_decision with sensitive trust_folder_path (~/.ssh) MUST fail WITHOUT approving the pending entry!
    let pending2 = guard
        .tier3
        .request_approval(
            "user_1",
            "dev_1",
            "write_file",
            &args,
            2_000,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
    let GuardOutcome::ApprovalPending {
        approval_id: apr2, ..
    } = pending2
    else {
        panic!("expected ApprovalPending");
    };

    struct NoopPool;
    impl mmmux_core::direct_pool_port::ResidentDirectPoolPort for NoopPool {
        fn candidate_routes(
            &self,
            _device_id: &str,
        ) -> Vec<mmmux_core::direct_pool_port::DirectRoute> {
            vec![]
        }
        fn dispatch_on_route(
            &self,
            route: mmmux_core::direct_pool_port::DirectRoute,
            _req: &mmmux_core::direct_pool_port::CrossDeviceDispatchRequest,
        ) -> mmmux_core::direct_pool_port::CrossDeviceOutcome {
            mmmux_core::direct_pool_port::CrossDeviceOutcome::Delivered {
                route,
                result: json!({"ok": true}),
            }
        }
    }

    let ticket = EntitlementTicket {
        v: 1,
        kid: "ed25519:test".to_owned(),
        jti: "jti_1".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_1".to_owned(),
        tier: PlanTier::Personal,
        max_devices: 2,
        device_rank: 1,
        capabilities: EntitlementTicket::personal_capabilities(),
        iat: 1_000,
        exp: 9_999,
        offline_grace_until: 19_999,
    };
    let ipc_state = DaemonIpcState::new(
        Arc::clone(&guard),
        Arc::new(NoopPool),
        ticket,
        vec![],
        ConnectMode::ManagedCloud,
    );
    let bad_req: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "guard.submit_decision",
        "params": {
            "approval_id": apr2,
            "decision": "TrustFolderSession",
            "now_unix": 2_005,
            "trust_folder_path": "/Users/test/.ssh"
        }
    }))
    .unwrap();
    let resp = ipc_state.handle_request(bad_req);
    assert!(resp.error.is_some(), "expected error for sensitive path");

    let still_pending = guard.tier3.list_pending(2_006).unwrap();
    assert!(still_pending.iter().any(|p| p.approval_id == apr2));
}

#[tokio::test]
async fn personal_ticket_denied_automation_rule_and_unknown_tool_rejected() {
    let root = temp_dir("guard_pro_unknown");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_canon = fs::canonicalize(&outside).unwrap();

    let pipeline = LocalGuardPipeline::new(
        vec![],
        vec![ScopedAutomationRule {
            rule_id: "rule_ci".to_owned(),
            path_prefix: outside_canon,
            allowed_tools: vec!["run_command".to_owned()],
            command_prefixes: vec!["cargo test".to_owned()],
            expires_at_unix: 2_000_000_000,
            remaining_uses: 1,
        }],
    );

    let personal = paid_ticket();
    // Personal lacks AutomationRules, so Gate 4 does not match and Gate 5 holds/times out.
    let out = pipeline
        .evaluate(
            &personal,
            "webhook",
            "dev_1",
            "run_command",
            &json!({"cmd": "cargo test"}),
            &outside.join("x.txt"),
            Some("cargo test"),
            1_700_000_100,
            Duration::from_millis(5),
        )
        .await
        .unwrap();
    assert!(matches!(out, GuardOutcome::ApprovalPending { .. }));

    // Unknown tool fails closed with RejectedUnknownTool even on Personal/Pro.
    let unk = pipeline
        .evaluate(
            &personal,
            "claude",
            "dev_1",
            "nonexistent_tool",
            &json!({}),
            &outside.join("x.txt"),
            None,
            1_700_000_100,
            Duration::from_millis(5),
        )
        .await
        .unwrap();
    assert_eq!(
        unk,
        GuardOutcome::RejectedUnknownTool("nonexistent_tool".to_owned())
    );

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ipc_bind_unix_refuses_non_socket_and_live_socket() {
    use mmmux_core::ipc::{DaemonIpcState, IpcServer};
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;

    let root = std::path::PathBuf::from(format!("/tmp/m_sock_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let regular_file = root.join("not_a_socket");
    fs::write(&regular_file, "important").unwrap();

    struct NoopPool;
    impl mmmux_core::direct_pool_port::ResidentDirectPoolPort for NoopPool {
        fn candidate_routes(
            &self,
            _device_id: &str,
        ) -> Vec<mmmux_core::direct_pool_port::DirectRoute> {
            vec![]
        }
        fn dispatch_on_route(
            &self,
            route: mmmux_core::direct_pool_port::DirectRoute,
            _req: &mmmux_core::direct_pool_port::CrossDeviceDispatchRequest,
        ) -> mmmux_core::direct_pool_port::CrossDeviceOutcome {
            mmmux_core::direct_pool_port::CrossDeviceOutcome::Delivered {
                route,
                result: json!({}),
            }
        }
    }

    let state = Arc::new(DaemonIpcState::new(
        Arc::new(LocalGuardPipeline::new(vec![], vec![])),
        Arc::new(NoopPool),
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    ));

    // Must refuse to unlink a non-socket regular file.
    assert!(
        IpcServer::bind_unix(&regular_file, Arc::clone(&state))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&regular_file).unwrap(), "important");

    // Must refuse to clobber an active Unix socket listener.
    let sock_path = root.join("mmmuxd.sock");
    let srv = IpcServer::bind_unix(&sock_path, Arc::clone(&state))
        .await
        .expect("initial bind");
    let handle = srv.spawn();
    assert!(
        IpcServer::bind_unix(&sock_path, Arc::clone(&state))
            .await
            .is_err()
    );
    handle.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn evaluate_multi_with_hold_hook_and_ipc_active_region_projection() {
    use mmmux_core::ipc::DaemonIpcState;
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;

    let root = temp_dir("hold_hook_region");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let pipeline = Arc::new(LocalGuardPipeline::new(vec![], vec![]));

    let captured_hold = Arc::new(std::sync::Mutex::new(None::<(String, u64)>));
    let captured_clone = Arc::clone(&captured_hold);
    let out = pipeline
        .evaluate_multi_with_hold_hook(
            &paid_ticket(),
            "claude-web",
            "dev_1",
            "write_file",
            &json!({"path": outside.join("a.txt")}),
            &[outside.join("a.txt")],
            &[],
            1_700_000_200,
            Duration::from_millis(10),
            move |id, exp| {
                *captured_clone.lock().unwrap() = Some((id, exp));
            },
        )
        .await
        .unwrap();
    assert!(matches!(out, GuardOutcome::ApprovalPending { .. }));
    let (hook_id, hook_exp) = captured_hold.lock().unwrap().clone().expect("hook fired");
    assert!(hook_id.starts_with("apr_"));
    assert_eq!(hook_exp, 300);

    struct NoopPool;
    impl ResidentDirectPoolPort for NoopPool {
        fn candidate_routes(&self, _target: &str) -> Vec<DirectRoute> {
            vec![]
        }
        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            _req: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            CrossDeviceOutcome::Delivered {
                route,
                result: json!({}),
            }
        }
    }

    let ipc_state = DaemonIpcState::new(
        Arc::clone(&pipeline),
        Arc::new(NoopPool),
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    );
    ipc_state.set_active_region(Some("ap-1".to_owned()));
    let resp = ipc_state.handle_request(
        serde_json::from_value(
            json!({"jsonrpc":"2.0","id":1,"method":"daemon.status","params":{}}),
        )
        .unwrap(),
    );
    assert_eq!(resp.result.unwrap()["active_region"], "ap-1");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn handle_nsh_ipc_send_line_covers_status_kill_switch_guard_and_origin_fencing() {
    use mmmux_core::guard::ApprovalDecision;
    use mmmux_core::ipc::{
        DaemonIpcState, ERR_ORIGIN_FORBIDDEN, ERR_PARSE, MAX_IPC_LINE_BYTES,
        handle_nsh_ipc_send_line,
    };
    use mmmux_proto::frames::ConnectMode;
    use serde_json::Value;
    use std::sync::Arc;

    struct NoopPool;
    impl ResidentDirectPoolPort for NoopPool {
        fn candidate_routes(&self, _target: &str) -> Vec<DirectRoute> {
            vec![]
        }
        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            _req: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            CrossDeviceOutcome::Delivered {
                route,
                result: json!({}),
            }
        }
    }

    let pipeline = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let pending = pipeline
        .tier3
        .request_approval(
            "claude-web",
            "dev_1",
            "write_file",
            &json!({"path": "/tmp/nsh_test.txt"}),
            1_700_000_000,
            Duration::from_millis(5),
        )
        .await
        .unwrap();
    let GuardOutcome::ApprovalPending { approval_id, .. } = pending else {
        panic!("expected pending");
    };

    let state = DaemonIpcState::new(
        Arc::clone(&pipeline),
        Arc::new(NoopPool),
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    );
    state.set_active_region(Some("us-west-1".to_owned()));

    let status_raw = handle_nsh_ipc_send_line(
        &state,
        r#"{"jsonrpc":"2.0","id":1,"method":"daemon.status","params":{}}"#,
    )
    .unwrap();
    assert!(status_raw.ends_with('\n'));
    let status_v: Value = serde_json::from_str(status_raw.trim()).unwrap();
    assert_eq!(status_v["result"]["active_region"], "us-west-1");

    let computers_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(
            &state,
            r#"{"jsonrpc":"2.0","id":2,"method":"computers.list","params":{}}"#,
        )
        .unwrap()
        .trim(),
    )
    .unwrap();
    assert!(computers_v["result"]["computers"].is_array());

    let ks_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(
            &state,
            r#"{"jsonrpc":"2.0","id":3,"method":"guard.set_kill_switch","params":{"engaged":true}}"#,
        )
        .unwrap()
        .trim(),
    )
    .unwrap();
    assert_eq!(ks_v["result"]["engaged"], true);

    let list_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(
            &state,
            r#"{"jsonrpc":"2.0","id":4,"method":"guard.list_pending","params":{"now_unix":1700000005}}"#,
        )
        .unwrap()
        .trim(),
    )
    .unwrap();
    assert_eq!(list_v["result"]["pending"][0]["approval_id"], approval_id);

    let approve_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "guard.submit_decision",
        "params": {
            "approval_id": approval_id,
            "decision": ApprovalDecision::AllowOnce,
            "now_unix": 1_700_000_010u64,
        }
    })
    .to_string();
    let approve_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(&state, &approve_req)
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(approve_v["result"]["accepted"], true);

    let ent_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(
            &state,
            r#"{"jsonrpc":"2.0","id":6,"method":"entitlement.status","params":{}}"#,
        )
        .unwrap()
        .trim(),
    )
    .unwrap();
    assert_eq!(ent_v["result"]["tier"], "personal");

    let origin_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(
            &state,
            r#"{"jsonrpc":"2.0","id":7,"method":"daemon.status","params":{},"origin":"https://evil.example"}"#,
        )
        .unwrap()
        .trim(),
    )
    .unwrap();
    assert_eq!(origin_v["error"]["code"], ERR_ORIGIN_FORBIDDEN);

    let parse_v: Value = serde_json::from_str(
        handle_nsh_ipc_send_line(&state, "{not json")
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(parse_v["error"]["code"], ERR_PARSE);

    assert!(handle_nsh_ipc_send_line(&state, "   \n").is_err());
    let oversized = "x".repeat(MAX_IPC_LINE_BYTES + 1);
    assert!(handle_nsh_ipc_send_line(&state, &oversized).is_err());
}

#[tokio::test]
async fn udp_p2p_data_plane_roundtrip_and_post_send_unknown_fail_closed_with_active_responders() {
    use ed25519_dalek::SigningKey;
    use mmmux_core::p2p_mesh::{
        P2pMeshState, PairEd25519Identity, PeerKeyring, UserSpaceUdpMeshNode,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::watch;

    let sk_a = SigningKey::from_bytes(&[31u8; 32]);
    let sk_b = SigningKey::from_bytes(&[32u8; 32]);

    let mut peers_a = PeerKeyring::default();
    peers_a.pin_peer("peer_b", sk_b.verifying_key()).unwrap();
    let mut peers_b = PeerKeyring::default();
    peers_b.pin_peer("peer_a", sk_a.verifying_key()).unwrap();

    let node_a = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            "sess_data_ab",
            PairEd25519Identity::new("peer_a", sk_a),
            peers_a,
        )
        .await
        .unwrap(),
    );
    let node_b = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            "sess_data_ab",
            PairEd25519Identity::new("peer_b", sk_b),
            peers_b,
        )
        .await
        .unwrap(),
    );
    let addr_b = node_b.local_addr().unwrap();

    let write_count = Arc::new(AtomicUsize::new(0));
    let write_count_cb = Arc::clone(&write_count);
    node_b.set_data_handler(Some(Arc::new(
        move |_from, req_id, is_mutating, payload| {
            if is_mutating {
                write_count_cb.fetch_add(1, Ordering::SeqCst);
            }
            json!({
                "handled_req": req_id,
                "is_mutating": is_mutating,
                "method": payload["method"],
            })
        },
    )));

    let (b_stop_tx, b_stop_rx) = watch::channel(false);
    let b_task = Arc::clone(&node_b).serve_until_shutdown(b_stop_rx);

    // Promote node_a -> node_b via 2 probes before starting node_a's background responder.
    for _ in 0..2 {
        node_a
            .probe_peer_once("peer_b", addr_b, Duration::from_millis(250), None)
            .await
            .unwrap();
    }
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);

    // Start node_a's background responder too, proving zero recv_from race with heartbeats & data RPCs!
    let (a_stop_tx, a_stop_rx) = watch::channel(false);
    let a_task = Arc::clone(&node_a).serve_until_shutdown(a_stop_rx);

    assert!(
        node_a
            .run_heartbeat_once("peer_b", addr_b)
            .await
            .unwrap()
            .is_none()
    );

    let read_out = node_a
        .dispatch_data_rpc(
            "peer_b",
            addr_b,
            &CrossDeviceDispatchRequest {
                target_device_or_alias: "peer_b".to_owned(),
                client_request_id: "req_read_udp_1".to_owned(),
                is_mutating: false,
                required_dedupe_kind: "none".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({"name": "read_files"}),
            },
            Duration::from_millis(300),
        )
        .await;
    assert!(matches!(
        read_out,
        CrossDeviceOutcome::Delivered {
            route: DirectRoute::UserSpaceEasyTier,
            ..
        }
    ));
    assert_eq!(write_count.load(Ordering::SeqCst), 0);

    let write_out = node_a
        .dispatch_data_rpc(
            "peer_b",
            addr_b,
            &CrossDeviceDispatchRequest {
                target_device_or_alias: "peer_b".to_owned(),
                client_request_id: "req_write_udp_1".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({"name": "write_file"}),
            },
            Duration::from_millis(300),
        )
        .await;
    assert!(matches!(
        write_out,
        CrossDeviceOutcome::Delivered {
            route: DirectRoute::UserSpaceEasyTier,
            ..
        }
    ));
    assert_eq!(write_count.load(Ordering::SeqCst), 1);

    // Drop peer B and verify post-send timeout semantics:
    // - mutating request -> PostSendUnknownFailClosed
    // - read-only request -> NotDelivered (eligible for fallback)
    let _ = b_stop_tx.send(true);
    let _ = b_task.await;

    let dropped_write = node_a
        .dispatch_data_rpc(
            "peer_b",
            addr_b,
            &CrossDeviceDispatchRequest {
                target_device_or_alias: "peer_b".to_owned(),
                client_request_id: "req_write_udp_dropped".to_owned(),
                is_mutating: true,
                required_dedupe_kind: "client_request_id".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({"name": "write_file"}),
            },
            Duration::from_millis(40),
        )
        .await;
    assert!(matches!(
        dropped_write,
        CrossDeviceOutcome::PostSendUnknownFailClosed {
            route: DirectRoute::UserSpaceEasyTier,
            ..
        }
    ));
    assert_eq!(write_count.load(Ordering::SeqCst), 1);

    let dropped_read = node_a
        .dispatch_data_rpc(
            "peer_b",
            addr_b,
            &CrossDeviceDispatchRequest {
                target_device_or_alias: "peer_b".to_owned(),
                client_request_id: "req_read_udp_dropped".to_owned(),
                is_mutating: false,
                required_dedupe_kind: "none".to_owned(),
                method: "tools/call".to_owned(),
                payload: json!({"name": "read_files"}),
            },
            Duration::from_millis(40),
        )
        .await;
    assert!(matches!(
        dropped_read,
        CrossDeviceOutcome::NotDelivered {
            route: DirectRoute::UserSpaceEasyTier,
            ..
        }
    ));

    let _ = a_stop_tx.send(true);
    let _ = a_task.await;
}

#[tokio::test]
async fn mutation_safety_classifier_and_case_insensitive_origin_and_response_cap() {
    use mmmux_core::direct_pool_port::{
        classify_dispatch_mutation, validate_dispatch_request_safety,
    };
    use mmmux_core::ipc::{DaemonIpcState, ERR_ORIGIN_FORBIDDEN, handle_nsh_ipc_send_line};
    use mmmux_proto::frames::ConnectMode;
    use serde_json::Value;
    use std::sync::Arc;

    // Unknown or mutating tools cannot claim is_mutating = false.
    assert_eq!(
        classify_dispatch_mutation("tools/call", &json!({"name": "read_files"})),
        (false, "none")
    );
    assert_eq!(
        classify_dispatch_mutation("tools/call", &json!({"name": "write_file"})),
        (true, "client_request_id")
    );
    assert_eq!(
        classify_dispatch_mutation("unknown.rpc", &json!({})),
        (true, "client_request_id")
    );

    let bad_downgrade = CrossDeviceDispatchRequest {
        target_device_or_alias: "peer_b".to_owned(),
        client_request_id: "req_bad_1".to_owned(),
        is_mutating: false,
        required_dedupe_kind: "none".to_owned(),
        method: "tools/call".to_owned(),
        payload: json!({"name": "write_file"}),
    };
    assert!(validate_dispatch_request_safety(&bad_downgrade).is_err());

    struct NoopPool;
    impl ResidentDirectPoolPort for NoopPool {
        fn candidate_routes(&self, _target: &str) -> Vec<DirectRoute> {
            vec![]
        }
        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            _req: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            CrossDeviceOutcome::Delivered {
                route,
                result: json!({}),
            }
        }
    }

    let pipeline = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let state = DaemonIpcState::new(
        pipeline,
        Arc::new(NoopPool),
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    );

    // Case-insensitive "Origin": null must STILL be rejected with ERR_ORIGIN_FORBIDDEN (-32003)!
    let origin_null_raw = handle_nsh_ipc_send_line(
        &state,
        r#"{"jsonrpc":"2.0","id":9,"method":"daemon.status","params":{},"Origin":null}"#,
    )
    .unwrap();
    let origin_null_v: Value = serde_json::from_str(origin_null_raw.trim()).unwrap();
    assert_eq!(origin_null_v["error"]["code"], ERR_ORIGIN_FORBIDDEN);

    // Downgraded mutating pool.dispatch must be rejected at IPC gate!
    let pool_bad_raw = handle_nsh_ipc_send_line(
        &state,
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "pool.dispatch",
            "params": bad_downgrade,
        }))
        .unwrap(),
    )
    .unwrap();
    let pool_bad_v: Value = serde_json::from_str(pool_bad_raw.trim()).unwrap();
    assert_eq!(pool_bad_v["error"]["code"], -32602);
}

#[tokio::test]
async fn udp_p2p_receiver_dedupe_payload_encryption_and_session_generation_fencing() {
    use ed25519_dalek::SigningKey;
    use mmmux_core::p2p_mesh::{
        P2pMeshState, PairEd25519Identity, PeerKeyring, UserSpaceUdpMeshNode,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::watch;

    let sk_a = SigningKey::from_bytes(&[41u8; 32]);
    let sk_b = SigningKey::from_bytes(&[42u8; 32]);
    let mut peers_a = PeerKeyring::default();
    peers_a.pin_peer("peer_b", sk_b.verifying_key()).unwrap();
    let mut peers_b = PeerKeyring::default();
    peers_b.pin_peer("peer_a", sk_a.verifying_key()).unwrap();

    let node_a = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            "sess_dedupe_ab",
            PairEd25519Identity::new("peer_a", sk_a),
            peers_a,
        )
        .await
        .unwrap(),
    );
    let node_b = Arc::new(
        UserSpaceUdpMeshNode::bind_unprivileged(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            "sess_dedupe_ab",
            PairEd25519Identity::new("peer_b", sk_b),
            peers_b,
        )
        .await
        .unwrap(),
    );
    let enc_key = [77u8; 32];
    node_a.set_confidential_key(Some(enc_key));
    node_b.set_confidential_key(Some(enc_key));

    let addr_b = node_b.local_addr().unwrap();
    let exec_count = Arc::new(AtomicUsize::new(0));
    let exec_cb = Arc::clone(&exec_count);
    node_b.set_data_handler(Some(Arc::new(move |_from, req_id, _mut, payload| {
        let n = exec_cb.fetch_add(1, Ordering::SeqCst) + 1;
        serde_json::json!({ "ok": true, "req": req_id, "count": n, "payload": payload })
    })));

    let (b_stop_tx, b_stop_rx) = watch::channel(false);
    let b_task = Arc::clone(&node_b).serve_until_shutdown(b_stop_rx);
    for _ in 0..2 {
        node_a
            .probe_peer_once("peer_b", addr_b, Duration::from_millis(250), None)
            .await
            .unwrap();
    }
    assert_eq!(node_a.state(), P2pMeshState::DirectP2PPromoted);
    assert!(node_a.active_session_generation("peer_b").is_some());

    let (a_stop_tx, a_stop_rx) = watch::channel(false);
    let a_task = Arc::clone(&node_a).serve_until_shutdown(a_stop_rx);

    let req1 = CrossDeviceDispatchRequest {
        target_device_or_alias: "peer_b".to_owned(),
        client_request_id: "req_dedupe_1".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "client_request_id".to_owned(),
        method: "tools/call".to_owned(),
        payload: json!({"name": "write_file", "val": 1}),
    };
    let out1 = node_a
        .dispatch_data_rpc("peer_b", addr_b, &req1, Duration::from_millis(300))
        .await;
    assert!(matches!(out1, CrossDeviceOutcome::Delivered { .. }));
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);

    // Exact duplicate request_id + payload MUST replay cached receipt without re-executing handler!
    let out2 = node_a
        .dispatch_data_rpc("peer_b", addr_b, &req1, Duration::from_millis(300))
        .await;
    assert_eq!(out1, out2);
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);

    // Conflicting payload for the same request_id MUST return dedupe_conflict without executing handler!
    let mut req_conflict = req1.clone();
    req_conflict.payload = json!({"name": "write_file", "val": 2});
    let out_conflict = node_a
        .dispatch_data_rpc("peer_b", addr_b, &req_conflict, Duration::from_millis(300))
        .await;
    match out_conflict {
        CrossDeviceOutcome::Delivered { result, .. } => {
            assert_eq!(result["code"], "dedupe_conflict");
        }
        other => panic!("expected dedupe_conflict ack, got {other:?}"),
    }
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);

    let _ = a_stop_tx.send(true);
    let _ = b_stop_tx.send(true);
    let _ = a_task.await;
    let _ = b_task.await;
}

#[tokio::test]
async fn p6_w2_guard_rejects_shell_tools_from_gate3_and_dedupe_is_non_evicting() {
    use mmmux_core::direct_pool_port::{
        SharedDedupeLookup, SharedMutationDedupeRegistry, canonicalize_dispatch_safety,
        dispatch_request_digest_b64,
    };

    // 1. Gate 3 workspace fast-pass MUST NOT allow shell execution tools without Gate 4/5.
    let ws = temp_dir("guard_shell_gate3");
    let ws_canon = fs::canonicalize(&ws).unwrap();
    let target = ws_canon.join("script.sh");
    fs::write(&target, "echo hi\n").unwrap();

    let pipeline = LocalGuardPipeline::new(vec![ws_canon], vec![]);
    let ticket = paid_ticket();

    for shell_tool in [
        "run_command",
        "mmmux_exec",
        "mmmux_exec_start",
        "mmmux_exec_kill",
    ] {
        let out = pipeline
            .evaluate_multi_with_hold_hook(
                &ticket,
                "claude-web",
                "dev_1",
                shell_tool,
                &json!({"command": "echo hi"}),
                std::slice::from_ref(&target),
                &["echo hi".to_owned()],
                1_700_000_000,
                Duration::from_millis(50),
                |approval_id, _| {
                    let _ = pipeline.tier3.submit_decision(
                        &approval_id,
                        ApprovalDecision::Deny,
                        1_700_000_000,
                    );
                },
            )
            .await
            .unwrap();
        assert!(
            !matches!(out, GuardOutcome::AllowedTier1Workspace),
            "{shell_tool} must never pass Gate 3 AllowedTier1Workspace"
        );
        assert!(
            matches!(out, GuardOutcome::DeniedByUser),
            "{shell_tool} without Gate 4/5 must reach Tier 3 and fail closed on Deny, got {out:?}"
        );
    }

    // 2. SharedMutationDedupeRegistry: InFlightDuplicate, UnknownPostSend, and non-evicting capacity.
    let reg = SharedMutationDedupeRegistry::new(2, 60);
    let d1 = dispatch_request_digest_b64("tools/call", &json!({"name": "write_file", "n": 1}));
    let d2 = dispatch_request_digest_b64("tools/call", &json!({"name": "write_file", "n": 2}));
    let d3 = dispatch_request_digest_b64("tools/call", &json!({"name": "write_file", "n": 3}));

    assert_eq!(
        reg.begin_or_lookup("caller", "dev_1", "req_1", &d1, 100),
        SharedDedupeLookup::Proceed
    );
    assert_eq!(
        reg.begin_or_lookup("caller", "dev_1", "req_1", &d1, 101),
        SharedDedupeLookup::InFlightDuplicate
    );
    reg.complete("caller", "dev_1", "req_1", json!({"ok": true}), 102);
    assert!(matches!(
        reg.begin_or_lookup("caller", "dev_1", "req_1", &d1, 103),
        SharedDedupeLookup::ReplayCached(_)
    ));

    assert_eq!(
        reg.begin_or_lookup("caller", "dev_1", "req_2", &d2, 104),
        SharedDedupeLookup::Proceed
    );
    reg.mark_post_send_unknown(
        "caller",
        "dev_1",
        "req_2",
        "post_send_timeout".to_owned(),
        105,
    );
    assert!(matches!(
        reg.begin_or_lookup("caller", "dev_1", "req_2", &d2, 106),
        SharedDedupeLookup::UnknownPostSend(_)
    ));

    // Capacity=2 is full with unexpired terminal entries -> MUST NOT evict!
    assert_eq!(
        reg.begin_or_lookup("caller", "dev_1", "req_3", &d3, 107),
        SharedDedupeLookup::CapacityExhausted
    );

    // After TTL (102+60=162, 105+60=165) expires, req_3 can proceed.
    assert_eq!(
        reg.begin_or_lookup("caller", "dev_1", "req_3", &d3, 200),
        SharedDedupeLookup::Proceed
    );

    // 3. canonicalize_dispatch_safety rejects mutating method with required_dedupe_kind="none".
    let bad_req = CrossDeviceDispatchRequest {
        target_device_or_alias: "dev_1".to_owned(),
        client_request_id: "req_bad".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "none".to_owned(),
        method: "tools/call".to_owned(),
        payload: json!({"name": "write_file"}),
    };
    assert!(canonicalize_dispatch_safety(&bad_req).is_err());

    let _ = fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn p6_w2_fail_closed_fallback_does_not_replay_on_inflight_duplicate() {
    struct InFlightDirectPort {
        relay_called: RefCell<bool>,
    }
    impl ResidentDirectPoolPort for InFlightDirectPort {
        fn candidate_routes(&self, _target_device_or_alias: &str) -> Vec<DirectRoute> {
            vec![
                DirectRoute::UserSpaceEasyTier,
                DirectRoute::ManagedCloudRelay,
            ]
        }

        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            _req: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            if route == DirectRoute::ManagedCloudRelay {
                *self.relay_called.borrow_mut() = true;
                return CrossDeviceOutcome::Delivered {
                    route,
                    result: json!({"ok": true}),
                };
            }
            CrossDeviceOutcome::InFlightDuplicate {
                route,
                reason: "in_flight".to_owned(),
            }
        }
    }

    let port = InFlightDirectPort {
        relay_called: RefCell::new(false),
    };
    let req = CrossDeviceDispatchRequest {
        target_device_or_alias: "dev_2".to_owned(),
        client_request_id: "req_inflight".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "client_request_id".to_owned(),
        method: "tools/call".to_owned(),
        payload: json!({"name": "write_file"}),
    };
    let out = dispatch_with_fail_closed_fallback(&port, &req);
    assert!(
        !*port.relay_called.borrow(),
        "InFlightDuplicate must never fall back to relay"
    );
    assert!(matches!(out, CrossDeviceOutcome::InFlightDuplicate { .. }));
}

#[tokio::test]
async fn p10_w1_standalone_ingress_sensitive_parity_and_hosted_cross_hop_block() {
    use mmmux_core::direct_pool_port::{
        CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, ResidentDirectPoolPort,
        SharedDedupeKey, SharedDedupeLookup, SharedMutationDedupeRegistry, dispatch_with_authority,
    };
    use mmmux_core::guard::{SensitivePathGuard, is_sensitive_normalized_path_str};
    use mmmux_proto::authz::IngressAuthority;

    // 1. Standalone LocalLoopbackOrIpc executes write_file & run_command (via Tier 2/3)
    //    100% free offline without an EntitlementTicket while still enforcing KillSwitch
    //    and SensitivePathGuard.
    let ws = temp_dir("p10_standalone");
    let ws_canon = fs::canonicalize(&ws).unwrap();
    let target = ws_canon.join("ok.txt");
    fs::write(&target, "hi").unwrap();
    let pipeline = LocalGuardPipeline::new(vec![ws_canon.clone()], vec![]);

    let out = pipeline
        .evaluate_with_ingress(
            &IngressAuthority::LocalLoopbackOrIpc,
            None,
            "local_uid:501",
            "dev_local",
            "write_file",
            &json!({"path": target}),
            &target,
            None,
            1_700_000_000,
            Duration::from_millis(50),
        )
        .await
        .unwrap();
    assert_eq!(out, GuardOutcome::AllowedTier1Workspace);

    // Unknown tool fails closed even on standalone.
    let unknown_out = pipeline
        .evaluate_with_ingress(
            &IngressAuthority::OwnerPairedDirectPeer,
            None,
            "peer_1",
            "dev_local",
            "not_a_real_tool",
            &json!({}),
            &target,
            None,
            1_700_000_000,
            Duration::from_millis(50),
        )
        .await
        .unwrap();
    assert_eq!(
        unknown_out,
        GuardOutcome::RejectedUnknownTool("not_a_real_tool".to_owned())
    );

    // 2. Unified SensitivePathGuard parity (case-insensitive, id_*, .pem, .keychain-db, mmmuxd.sock).
    for sensitive in [
        "/tmp/ws/.ENV",
        "/tmp/ws/.env.local",
        "/tmp/ws/id_ed25519",
        "/tmp/ws/cert.PEM",
        "/tmp/ws/login.KEYCHAIN-DB",
        "/tmp/ws/mmmuxd.sock",
    ] {
        assert!(
            is_sensitive_normalized_path_str(sensitive),
            "expected sensitive path rejection for {sensitive}"
        );
    }
    assert!(SensitivePathGuard::check_path(&ws_canon.join(".ENV")).is_err());

    // 3. HostedCloudRelay secondary cross-device forwarding is rejected fail-closed.
    struct DummyPort;
    impl ResidentDirectPoolPort for DummyPort {
        fn candidate_routes(&self, _: &str) -> Vec<DirectRoute> {
            vec![DirectRoute::TailnetDirect]
        }
        fn dispatch_on_route(
            &self,
            route: DirectRoute,
            _: &CrossDeviceDispatchRequest,
        ) -> CrossDeviceOutcome {
            CrossDeviceOutcome::Delivered {
                route,
                result: json!({"ok": true}),
            }
        }
    }
    let req = CrossDeviceDispatchRequest {
        target_device_or_alias: "dev_b".to_owned(),
        client_request_id: "req_hop_1".to_owned(),
        is_mutating: true,
        required_dedupe_kind: "client_request_id".to_owned(),
        method: "tools/call".to_owned(),
        payload: json!({"name": "write_file"}),
    };
    let hosted_hop = dispatch_with_authority(
        &DummyPort,
        &req,
        &IngressAuthority::HostedCloudRelay {
            tenant_id: "ten_1".to_owned(),
            session_epoch: 1,
        },
    );
    match hosted_hop {
        CrossDeviceOutcome::NotDelivered { reason, .. } => {
            assert!(reason.contains("hosted_secondary_hop_forbidden"));
        }
        other => panic!("expected hosted_secondary_hop_forbidden, got {other:?}"),
    }
    assert!(matches!(
        dispatch_with_authority(&DummyPort, &req, &IngressAuthority::OwnerPairedDirectPeer),
        CrossDeviceOutcome::Delivered { .. }
    ));

    // 4. SharedMutationDedupeRegistry rejects empty key components.
    assert!(SharedDedupeKey::try_new("t", "c", "d", "tool", "").is_err());
    let reg = SharedMutationDedupeRegistry::default();
    assert!(matches!(
        reg.begin_or_lookup_key(&SharedDedupeKey::new("t", "", "d", "tool", "r1"), "d1", 10),
        SharedDedupeLookup::Conflict(_)
    ));

    let _ = fs::remove_dir_all(&ws);
}

mod pty_attach_host_tests {
    use super::*;
    use mmmux_core::guard::ApprovalDecision;
    use mmmux_core::pty_attach_host::{
        PtyAttachHostManager, PtyOpenSpec, PtyReadOutcome, PtyTerminalBackend, PtyTerminalHandle,
    };
    use mmmux_proto::authz::IngressAuthority;
    use mmmux_proto::entitlement::{Capability, EntitlementTicket, PlanTier};
    use mmmux_proto::frames::{ControlFrameV2, PROTOCOL_VERSION_V2};
    use mmmux_proto::pty_attach::{
        PTY_INPUT_WINDOW_BYTES, PTY_OUTPUT_DEFAULT_WINDOW_BYTES, PtyAttachFrameV2, PtyAttachMode,
        PtyStreamDirection,
    };
    use std::collections::{HashMap, VecDeque};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use tokio::sync::{Notify, mpsc, watch};

    struct TestPtySession {
        generation: AtomicU64,
        alive: AtomicBool,
        input_eof_closed: AtomicBool,
        output_buf: Mutex<VecDeque<u8>>,
        output_notify: Notify,
        written_input: Mutex<Vec<u8>>,
        resizes: Mutex<Vec<(u16, u16)>>,
    }

    impl TestPtySession {
        fn new() -> Self {
            Self {
                generation: AtomicU64::new(1),
                alive: AtomicBool::new(true),
                input_eof_closed: AtomicBool::new(false),
                output_buf: Mutex::new(VecDeque::new()),
                output_notify: Notify::new(),
                written_input: Mutex::new(Vec::new()),
                resizes: Mutex::new(Vec::new()),
            }
        }

        fn push_output(&self, data: &[u8]) {
            self.output_buf.lock().unwrap().extend(data);
            self.output_notify.notify_waiters();
        }

        fn unread_len(&self) -> usize {
            self.output_buf.lock().unwrap().len()
        }

        fn written(&self) -> Vec<u8> {
            self.written_input.lock().unwrap().clone()
        }

        fn resizes(&self) -> Vec<(u16, u16)> {
            self.resizes.lock().unwrap().clone()
        }

        fn is_input_eof_closed(&self) -> bool {
            self.input_eof_closed.load(Ordering::Acquire)
        }
    }

    struct TestPtyHandle {
        session: Arc<TestPtySession>,
    }

    impl PtyTerminalHandle for TestPtyHandle {
        fn terminal_generation(&self) -> u64 {
            self.session.generation.load(Ordering::Acquire)
        }

        fn read_output(
            &self,
            max_bytes: usize,
        ) -> Pin<Box<dyn Future<Output = Result<PtyReadOutcome, String>> + Send + '_>> {
            Box::pin(async move {
                loop {
                    let notified = self.session.output_notify.notified();
                    {
                        let mut buf = self.session.output_buf.lock().unwrap();
                        if !buf.is_empty() {
                            let take = buf.len().min(max_bytes.max(1));
                            let out: Vec<u8> = buf.drain(..take).collect();
                            return Ok(PtyReadOutcome::Data(out));
                        }
                    }
                    notified.await;
                }
            })
        }

        fn write_input(&self, data: &[u8]) -> Result<(), String> {
            self.session
                .written_input
                .lock()
                .unwrap()
                .extend_from_slice(data);
            Ok(())
        }

        fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
            self.session.resizes.lock().unwrap().push((cols, rows));
            Ok(())
        }

        fn close_input_eof(&self) -> Result<(), String> {
            self.session.input_eof_closed.store(true, Ordering::Release);
            Ok(())
        }

        fn detach(&self) {}
    }

    #[derive(Default)]
    struct TestPtyBackend {
        sessions: Mutex<HashMap<String, Arc<TestPtySession>>>,
    }

    impl TestPtyBackend {
        fn add_session(&self, terminal_id: &str) -> Arc<TestPtySession> {
            let s = Arc::new(TestPtySession::new());
            self.sessions
                .lock()
                .unwrap()
                .insert(terminal_id.to_owned(), Arc::clone(&s));
            s
        }
    }

    impl PtyTerminalBackend for TestPtyBackend {
        fn terminal_generation(&self, terminal_id: &str) -> Result<u64, String> {
            self.sessions
                .lock()
                .unwrap()
                .get(terminal_id)
                .map(|s| s.generation.load(Ordering::Acquire))
                .ok_or_else(|| format!("unknown terminal {terminal_id}"))
        }

        fn open_session(&self, spec: PtyOpenSpec) -> Result<Arc<dyn PtyTerminalHandle>, String> {
            let s = self
                .sessions
                .lock()
                .unwrap()
                .get(&spec.terminal_id)
                .cloned()
                .ok_or_else(|| format!("unknown terminal {}", spec.terminal_id))?;
            Ok(Arc::new(TestPtyHandle { session: s }))
        }
    }

    fn ticket_with_tier(
        tier: PlanTier,
        caps: Vec<Capability>,
        tenant_id: &str,
    ) -> EntitlementTicket {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        EntitlementTicket {
            v: 1,
            kid: "ed25519:test".to_owned(),
            jti: "jti_pty_test".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: tenant_id.to_owned(),
            tier,
            max_devices: 10,
            device_rank: 1,
            capabilities: caps,
            iat: now.saturating_sub(60),
            exp: now + 3600,
            offline_grace_until: now + 86400,
        }
    }

    fn open_frame(
        attach_id: &str,
        device_id: &str,
        terminal_id: &str,
        rw_mode: PtyAttachMode,
    ) -> PtyAttachFrameV2 {
        PtyAttachFrameV2::Open {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: attach_id.to_owned(),
            request_id: format!("req_{attach_id}"),
            device_id: device_id.to_owned(),
            terminal_id: terminal_id.to_owned(),
            rw_mode,
            cols: 80,
            rows: 24,
            output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            caller_principal: "caller".to_owned(),
        }
    }

    async fn recv_frame(rx: &mut mpsc::Receiver<ControlFrameV2>) -> ControlFrameV2 {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for ControlFrameV2")
            .expect("out channel closed")
    }

    #[tokio::test]
    async fn pty_attach_local_and_owner_paired_direct_peer_run_free_with_tier3_approval() {
        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let free = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::FreeStarter,
            EntitlementTicket::free_starter_capabilities(),
            "ten_free",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let sess = backend.add_session("term_1");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            free,
            "dev_local".to_owned(),
            backend,
        ));

        for (idx, auth) in [
            IngressAuthority::LocalLoopbackOrIpc,
            IngressAuthority::OwnerPairedDirectPeer,
        ]
        .into_iter()
        .enumerate()
        {
            let attach_id = format!("att_free_{idx}");
            let (out_tx, mut out_rx) = mpsc::channel(32);
            let (_alive_tx, alive_rx) = watch::channel(true);
            mgr.handle_inbound_frame(
                open_frame(&attach_id, "dev_local", "term_1", PtyAttachMode::ReadWrite),
                auth.clone(),
                "local_owner".to_owned(),
                out_tx.clone(),
                alive_rx.clone(),
            );

            let hold = match recv_frame(&mut out_rx).await {
                ControlFrameV2::ApprovalHoldV2(h) => h,
                other => panic!("expected ApprovalHoldV2, got {other:?}"),
            };
            assert!(
                !mgr.has_writer_lease("term_1"),
                "writer lease must NOT be held during PendingApproval"
            );

            guard
                .tier3
                .submit_decision(
                    &hold.approval_id,
                    ApprovalDecision::AllowOnce,
                    1_700_000_000,
                )
                .unwrap();

            match recv_frame(&mut out_rx).await {
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened {
                    writer_lease_granted,
                    ..
                }) => {
                    assert!(writer_lease_granted);
                }
                other => panic!("expected Opened, got {other:?}"),
            }
            assert!(mgr.has_writer_lease("term_1"));

            sess.push_output(b"ok");
            match recv_frame(&mut out_rx).await {
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                    direction: PtyStreamDirection::Output,
                    ..
                }) => {}
                other => panic!("expected Output Data, got {other:?}"),
            }

            mgr.handle_inbound_frame(
                PtyAttachFrameV2::Detach {
                    protocol_version: PROTOCOL_VERSION_V2,
                    attach_id: attach_id.clone(),
                },
                auth,
                "local_owner".to_owned(),
                out_tx,
                alive_rx,
            );
            match recv_frame(&mut out_rx).await {
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                    assert_eq!(code, "detached");
                }
                other => panic!("expected Closed(detached), got {other:?}"),
            }
            assert!(!mgr.has_writer_lease("term_1"));
        }
    }

    #[tokio::test]
    async fn pty_attach_hosted_cloud_enforces_entitlement_and_forbids_secondary_hop() {
        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let free = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::FreeStarter,
            EntitlementTicket::free_starter_capabilities(),
            "ten_hosted",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let _sess = backend.add_session("term_1");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            Arc::clone(&free),
            "dev_local".to_owned(),
            backend,
        ));
        mgr.set_active_hosted_session_epoch(5);

        let hosted = IngressAuthority::HostedCloudRelay {
            tenant_id: "ten_hosted".to_owned(),
            session_epoch: 5,
        };
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (_alive_tx, alive_rx) = watch::channel(true);

        // FreeStarter on HostedCloudRelay -> upgrade_required_for_write_and_exec without pending approval.
        mgr.handle_inbound_frame(
            open_frame(
                "att_free_hosted",
                "dev_local",
                "term_1",
                PtyAttachMode::ReadOnly,
            ),
            hosted.clone(),
            "hosted:ten_hosted".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "upgrade_required_for_write_and_exec");
            }
            other => panic!("expected Closed(upgrade_required), got {other:?}"),
        }
        assert!(guard.tier3.list_pending(1_700_000_000).unwrap().is_empty());

        // Upgrade to Pro, but target a secondary device -> hosted_secondary_hop_forbidden.
        *free.write().unwrap() = ticket_with_tier(
            PlanTier::Pro,
            EntitlementTicket::pro_capabilities(),
            "ten_hosted",
        );
        mgr.handle_inbound_frame(
            open_frame("att_hop", "dev_other", "term_1", PtyAttachMode::ReadWrite),
            hosted,
            "hosted:ten_hosted".to_owned(),
            out_tx,
            alive_rx,
        );
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "hosted_secondary_hop_forbidden");
            }
            other => panic!("expected hosted_secondary_hop_forbidden, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn pty_attach_mid_hold_kill_switch_and_tier_downgrade_abort_without_writer_lease() {
        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let ticket = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::Pro,
            EntitlementTicket::pro_capabilities(),
            "ten_hold",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let _sess = backend.add_session("term_1");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            Arc::clone(&ticket),
            "dev_local".to_owned(),
            backend,
        ));
        mgr.set_active_hosted_session_epoch(1);

        let hosted = IngressAuthority::HostedCloudRelay {
            tenant_id: "ten_hold".to_owned(),
            session_epoch: 1,
        };

        // Case A: KillSwitch engaged mid-ApprovalHoldV2.
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (_alive_tx, alive_rx) = watch::channel(true);
        mgr.handle_inbound_frame(
            open_frame("att_ks", "dev_local", "term_1", PtyAttachMode::ReadWrite),
            hosted.clone(),
            "hosted:ten_hold".to_owned(),
            out_tx,
            alive_rx,
        );
        assert!(matches!(
            recv_frame(&mut out_rx).await,
            ControlFrameV2::ApprovalHoldV2(_)
        ));
        assert!(!mgr.has_writer_lease("term_1"));
        guard.kill_switch.engage();
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "kill_switch_engaged");
            }
            other => panic!("expected kill_switch_engaged, got {other:?}"),
        }
        assert!(!mgr.has_writer_lease("term_1"));
        guard.kill_switch.resume();

        // Case B: EntitlementTicket downgraded mid-ApprovalHoldV2.
        let (out_tx2, mut out_rx2) = mpsc::channel(16);
        let (_alive_tx2, alive_rx2) = watch::channel(true);
        mgr.handle_inbound_frame(
            open_frame("att_down", "dev_local", "term_1", PtyAttachMode::ReadWrite),
            hosted,
            "hosted:ten_hold".to_owned(),
            out_tx2,
            alive_rx2,
        );
        assert!(matches!(
            recv_frame(&mut out_rx2).await,
            ControlFrameV2::ApprovalHoldV2(_)
        ));
        assert!(!mgr.has_writer_lease("term_1"));
        *ticket.write().unwrap() = ticket_with_tier(
            PlanTier::FreeStarter,
            EntitlementTicket::free_starter_capabilities(),
            "ten_hold",
        );
        mgr.notify_policy_change();
        match recv_frame(&mut out_rx2).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "tier_downgraded");
            }
            other => panic!("expected tier_downgraded, got {other:?}"),
        }
        assert!(!mgr.has_writer_lease("term_1"));
    }

    #[tokio::test]
    async fn pty_attach_zero_output_credit_pauses_reads_and_resumes_on_credit() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let ticket = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::FreeStarter,
            EntitlementTicket::free_starter_capabilities(),
            "ten_local",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let sess = backend.add_session("term_credit");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            ticket,
            "dev_local".to_owned(),
            backend,
        ));

        let (out_tx, mut out_rx) = mpsc::channel(32);
        let (_alive_tx, alive_rx) = watch::channel(true);
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Open {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_win".to_owned(),
                request_id: "req_win".to_owned(),
                device_id: "dev_local".to_owned(),
                terminal_id: "term_credit".to_owned(),
                rw_mode: PtyAttachMode::ReadWrite,
                cols: 80,
                rows: 24,
                output_window_bytes: 16,
                input_window_bytes: PTY_INPUT_WINDOW_BYTES,
                caller_principal: "local".to_owned(),
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local_uid:1".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        let hold = match recv_frame(&mut out_rx).await {
            ControlFrameV2::ApprovalHoldV2(h) => h,
            other => panic!("expected ApprovalHoldV2, got {other:?}"),
        };
        guard
            .tier3
            .submit_decision(
                &hold.approval_id,
                ApprovalDecision::AllowOnce,
                1_700_000_000,
            )
            .unwrap();
        assert!(matches!(
            recv_frame(&mut out_rx).await,
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened { .. })
        ));

        // Push 40 bytes into backend while output window is only 16 bytes.
        sess.push_output(b"0123456789abcdef0123456789abcdef01234567");
        let first = match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                offset, data_b64, ..
            }) => {
                assert_eq!(offset, 0);
                STANDARD.decode(data_b64).unwrap()
            }
            other => panic!("expected first Output Data, got {other:?}"),
        };
        assert_eq!(first, b"0123456789abcdef");

        // Zero output credit: remaining 24 bytes stay unread in backend and no Data arrives.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), out_rx.recv())
                .await
                .is_err(),
            "host must pause output reads when available_credit == 0"
        );
        assert_eq!(sess.unread_len(), 24);

        // Control frames (Resize) remain responsive while output is paused.
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Resize {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_win".to_owned(),
                cols: 120,
                rows: 40,
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local_uid:1".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(sess.resizes(), vec![(120, 40)]);

        // Return Credit(Output, 16) -> host immediately emits next 16 bytes.
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Credit {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_win".to_owned(),
                direction: PtyStreamDirection::Output,
                consumed_bytes: 16,
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local_uid:1".to_owned(),
            out_tx,
            alive_rx,
        );
        let second = match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                offset, data_b64, ..
            }) => {
                assert_eq!(offset, 16);
                STANDARD.decode(data_b64).unwrap()
            }
            other => panic!("expected second Output Data, got {other:?}"),
        };
        assert_eq!(second, b"0123456789abcdef");
        assert_eq!(sess.unread_len(), 8);
    }

    #[tokio::test]
    async fn pty_attach_eof_input_no_ctrl_d_and_non_destructive_detach_releases_lease() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let ticket = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::Pro,
            EntitlementTicket::pro_capabilities(),
            "ten_rw",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let sess = backend.add_session("term_rw");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            Arc::clone(&ticket),
            "dev_local".to_owned(),
            backend,
        ));

        let (out_tx, mut out_rx) = mpsc::channel(32);
        let (_alive_tx, alive_rx) = watch::channel(true);
        mgr.handle_inbound_frame(
            open_frame("att_rw_1", "dev_local", "term_rw", PtyAttachMode::ReadWrite),
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        let hold1 = match recv_frame(&mut out_rx).await {
            ControlFrameV2::ApprovalHoldV2(h) => h,
            other => panic!("expected ApprovalHoldV2, got {other:?}"),
        };
        guard
            .tier3
            .submit_decision(
                &hold1.approval_id,
                ApprovalDecision::AllowOnce,
                1_700_000_000,
            )
            .unwrap();
        assert!(matches!(
            recv_frame(&mut out_rx).await,
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened {
                writer_lease_granted: true,
                ..
            })
        ));

        // Second concurrent ReadWrite attach fails with attach_writer_busy after approval.
        let (out_tx_b, mut out_rx_b) = mpsc::channel(16);
        mgr.handle_inbound_frame(
            open_frame("att_rw_2", "dev_local", "term_rw", PtyAttachMode::ReadWrite),
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx_b,
            alive_rx.clone(),
        );
        let hold2 = match recv_frame(&mut out_rx_b).await {
            ControlFrameV2::ApprovalHoldV2(h) => h,
            other => panic!("expected ApprovalHoldV2, got {other:?}"),
        };
        guard
            .tier3
            .submit_decision(
                &hold2.approval_id,
                ApprovalDecision::AllowOnce,
                1_700_000_000,
            )
            .unwrap();
        match recv_frame(&mut out_rx_b).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "attach_writer_busy");
            }
            other => panic!("expected attach_writer_busy, got {other:?}"),
        }

        // Send Input Data -> Credit(Input) returned.
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Data {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_rw_1".to_owned(),
                direction: PtyStreamDirection::Input,
                offset: 0,
                data_b64: STANDARD.encode(b"ls -la\n"),
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Credit {
                direction: PtyStreamDirection::Input,
                consumed_bytes: 7,
                ..
            }) => {}
            other => panic!("expected Credit(Input, 7), got {other:?}"),
        }

        // Send Eof(Input) -> closes logical input without synthesizing 0x04 Ctrl-D.
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Eof {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_rw_1".to_owned(),
                direction: PtyStreamDirection::Input,
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        for _ in 0..50 {
            if sess.is_input_eof_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(sess.is_input_eof_closed());
        // Detach -> leaves underlying terminal alive and releases writer lease.
        mgr.handle_inbound_frame(
            PtyAttachFrameV2::Detach {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: "att_rw_1".to_owned(),
            },
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx.clone(),
            alive_rx.clone(),
        );
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "detached");
            }
            other => panic!("expected Closed(detached), got {other:?}"),
        }
        assert!(sess.is_input_eof_closed());
        assert_eq!(sess.written(), b"ls -la\n");
        assert!(!sess.written().contains(&0x04));
        assert!(sess.alive.load(Ordering::Acquire));
        assert!(!mgr.has_writer_lease("term_rw"));

        // Next ReadWrite attach succeeds on the still-alive terminal.
        let (out_tx_c, mut out_rx_c) = mpsc::channel(16);
        mgr.handle_inbound_frame(
            open_frame("att_rw_3", "dev_local", "term_rw", PtyAttachMode::ReadWrite),
            IngressAuthority::LocalLoopbackOrIpc,
            "local".to_owned(),
            out_tx_c,
            alive_rx,
        );
        let hold3 = match recv_frame(&mut out_rx_c).await {
            ControlFrameV2::ApprovalHoldV2(h) => h,
            other => panic!("expected ApprovalHoldV2, got {other:?}"),
        };
        guard
            .tier3
            .submit_decision(
                &hold3.approval_id,
                ApprovalDecision::AllowOnce,
                1_700_000_000,
            )
            .unwrap();
        assert!(matches!(
            recv_frame(&mut out_rx_c).await,
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened {
                writer_lease_granted: true,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn pty_attach_active_hosted_stream_evicted_on_tier_downgrade() {
        let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let ticket = Arc::new(RwLock::new(ticket_with_tier(
            PlanTier::Pro,
            EntitlementTicket::pro_capabilities(),
            "ten_evict",
        )));
        let backend = Arc::new(TestPtyBackend::default());
        let sess = backend.add_session("term_evict");
        let mgr = Arc::new(PtyAttachHostManager::new(
            Arc::clone(&guard),
            Arc::clone(&ticket),
            "dev_local".to_owned(),
            backend,
        ));
        mgr.set_active_hosted_session_epoch(9);

        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (_alive_tx, alive_rx) = watch::channel(true);
        mgr.handle_inbound_frame(
            open_frame(
                "att_evict",
                "dev_local",
                "term_evict",
                PtyAttachMode::ReadWrite,
            ),
            IngressAuthority::HostedCloudRelay {
                tenant_id: "ten_evict".to_owned(),
                session_epoch: 9,
            },
            "hosted:ten_evict".to_owned(),
            out_tx,
            alive_rx,
        );
        let hold = match recv_frame(&mut out_rx).await {
            ControlFrameV2::ApprovalHoldV2(h) => h,
            other => panic!("expected ApprovalHoldV2, got {other:?}"),
        };
        guard
            .tier3
            .submit_decision(
                &hold.approval_id,
                ApprovalDecision::AllowOnce,
                1_700_000_000,
            )
            .unwrap();
        assert!(matches!(
            recv_frame(&mut out_rx).await,
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened { .. })
        ));
        assert!(mgr.has_writer_lease("term_evict"));

        // Downgrade active ticket & notify -> active stream evicted immediately with tier_downgraded.
        *ticket.write().unwrap() = ticket_with_tier(
            PlanTier::FreeStarter,
            EntitlementTicket::free_starter_capabilities(),
            "ten_evict",
        );
        mgr.notify_policy_change();
        match recv_frame(&mut out_rx).await {
            ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, .. }) => {
                assert_eq!(code, "tier_downgraded");
            }
            other => panic!("expected Closed(tier_downgraded), got {other:?}"),
        }
        assert!(!mgr.has_writer_lease("term_evict"));
        assert!(sess.alive.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn p14_core_n1_n2_g1_w1_and_h5_regressions() {
        use mmmux_core::direct_pool_port::canonical_compiled_digest_b64;
        use mmmux_core::guard::is_sensitive_normalized_path_str;

        // N1: .netrc and .git-credentials are sensitive paths
        assert!(is_sensitive_normalized_path_str("/home/user/.netrc"));
        assert!(is_sensitive_normalized_path_str(
            "/home/user/.git-credentials"
        ));

        // H5: canonical_compiled_digest_b64 normalizes aliases and strips transport keys
        let d1 = canonical_compiled_digest_b64(
            "fs_write",
            &json!({"path": "/a/b", "content": "x", "client_request_id": "1"}),
        );
        let d2 = canonical_compiled_digest_b64(
            "mmmux_fs_write",
            &json!({"path": "/a/b", "content": "x", "client_request_id": "2", "_meta": {"trace": 1}}),
        );
        assert_eq!(d1, d2);

        // N2: root write lease blocks/drains revoke_workspace_and_drain
        let tmp = std::env::temp_dir().join(format!("p14_n2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let pipe = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let canon = pipe.authorize_workspace(&tmp).unwrap();
        let lease = pipe.acquire_root_write_lease(&canon).unwrap();
        let timeout_res = pipe
            .begin_revoke_workspace_and_drain(&canon, Duration::from_millis(40))
            .await;
        assert!(timeout_res.is_err());
        drop(lease);
        // N2: coordinator drain clears revoking and allows re-authorize after drain
        assert!(
            pipe.drain_revoking_workspace(&canon, 1, Duration::from_millis(40))
                .await
                .is_ok()
        );

        // G1: missing target_folder or mismatched client trust_folder_path does NOT release approval
        let apr_missing = pipe
            .tier3
            .register_pending("u1", "d1", "run_command", "", &json!({}), 10_000, 20)
            .unwrap();
        assert!(
            pipe.submit_decision_with_trust_folder(
                &apr_missing,
                ApprovalDecision::TrustFolderSession,
                Some(&canon.to_string_lossy()),
                10_005,
            )
            .is_err()
        );
        assert!(
            pipe.tier3
                .list_pending(10_006)
                .unwrap()
                .iter()
                .any(|p| p.approval_id == apr_missing)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[test]
fn w2_secret_redactor_transition_monitor_and_sqlite_ledger_e2e() {
    use mmmux_core::channel_adapter::{ChannelSample, TransitionMonitor};
    use mmmux_core::event_ledger::{SqliteEventLedger, generate_uuid_v7};
    use mmmux_core::ipc::{DaemonIpcState, handle_nsh_ipc_send_line};
    use mmmux_core::secret_redactor::redact_and_truncate_summary;
    use mmmux_proto::orchestration::{
        MAX_EXTERNAL_AI_SUMMARY_BYTES, StatusConfidence, TaskChannelKind, TaskEventPayloadMode,
        TaskExecutionStatus,
    };
    use serde_json::Value;
    use std::sync::Arc;

    // 1. Secret Redactor strips ANSI, tokens, URL credentials, and truncates UTF-8 <= 280B.
    let synthetic_tok = ["sk", "live", "1234567890abcd"].join("_");
    let raw = format!(
        "\x1b[32mOK\x1b[0m Bearer supersecret123456 token={synthetic_tok} https://user:pass@example.com/hook "
    );
    let padded = format!("{raw}{}", "测试字符".repeat(80));
    let (redacted, sha) = redact_and_truncate_summary(&padded);
    assert!(!redacted.contains('\x1b'));
    assert!(!redacted.contains("supersecret123456"));
    assert!(!redacted.contains(&synthetic_tok));
    assert!(!redacted.contains("user:pass"));
    assert!(redacted.contains("[REDACTED]"));
    assert!(redacted.len() <= MAX_EXTERNAL_AI_SUMMARY_BYTES);
    assert_eq!(sha.len(), 64);

    // 2. TransitionMonitor: emits only on transitions, enforces tmux quiescence debounce & turn fence.
    let mut monitor = TransitionMonitor::new(
        "dev_local",
        2_000, // clamped to >= 5_000
        15_000,
        TaskEventPayloadMode::CompactSummaryRedacted,
        1,
    );
    assert_eq!(monitor.poll_interval_ms(), 5_000);

    let working = ChannelSample {
        task_id: "task_w2".to_owned(),
        parent_session: Some("run_w2".to_owned()),
        turn_id: Some("turn_1".to_owned()),
        dispatch_id: Some("disp_1".to_owned()),
        status: TaskExecutionStatus::Working,
        confidence: StatusConfidence::Inferred,
        foreground_is_shell: false,
        prompt_visible: false,
        last_activity_ms: 1000,
        session_file_mtime_ms: Some(1000),
        raw_summary: Some("building".to_owned()),
    };
    let ev1 = monitor
        .observe(
            TaskChannelKind::Tmux,
            "s:0.0",
            &working,
            1_000,
            generate_uuid_v7(1_000),
        )
        .expect("idle -> working emits");
    assert_eq!(ev1.status, TaskExecutionStatus::Working);
    assert!(
        monitor
            .observe(
                TaskChannelKind::Tmux,
                "s:0.0",
                &working,
                5_000,
                generate_uuid_v7(5_000)
            )
            .is_none(),
        "steady working state must not emit"
    );

    // tmux Done sample with recent session mtime stays Working during quiescence window.
    let done_early = ChannelSample {
        status: TaskExecutionStatus::Done,
        foreground_is_shell: true,
        prompt_visible: true,
        session_file_mtime_ms: Some(8_000),
        raw_summary: Some("tests passed".to_owned()),
        ..working.clone()
    };
    assert!(
        monitor
            .observe(
                TaskChannelKind::Tmux,
                "s:0.0",
                &done_early,
                10_000,
                generate_uuid_v7(10_000)
            )
            .is_none()
    );
    // Quiescent for >= 15s -> emits Done!
    let done_old_mtime = ChannelSample {
        session_file_mtime_ms: Some(10_000),
        ..done_early.clone()
    };
    assert!(
        monitor
            .observe(
                TaskChannelKind::Tmux,
                "s:0.0",
                &done_old_mtime,
                26_000,
                generate_uuid_v7(26_000)
            )
            .is_none(),
        "first quiescent sample starts debounce window"
    );
    let ev_done = monitor
        .observe(
            TaskChannelKind::Tmux,
            "s:0.0",
            &done_old_mtime,
            42_000,
            generate_uuid_v7(42_000),
        )
        .expect("quiescence debounce elapsed emits Done");
    assert_eq!(ev_done.status, TaskExecutionStatus::Done);
    assert_eq!(ev_done.status_confidence, StatusConfidence::Inferred);

    // Stale/duplicate turn fence blocks re-emitting terminal completion for same dispatch_id.
    assert!(
        monitor
            .observe(
                TaskChannelKind::Tmux,
                "s:0.0",
                &done_old_mtime,
                45_000,
                generate_uuid_v7(45_000)
            )
            .is_none()
    );

    // 3. Real disk SQLite WAL ledger persistence + at-least-once replay + ack.
    let tmp_dir = std::env::temp_dir().join(format!("mmmux_w2_ledger_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("events.db");
    {
        let mut ledger = SqliteEventLedger::open(&db_path).expect("open ledger");
        assert!(ledger.append_event(&ev1).expect("append ev1"));
        assert!(
            !ledger
                .append_event(&ev1)
                .expect("duplicate event_id ignored")
        );
        assert!(ledger.append_event(&ev_done).expect("append ev_done"));
        assert_eq!(ledger.max_local_seq().unwrap(), 2);
        assert_eq!(ledger.unacked_events(10).unwrap().len(), 2);
        let exec_ev = mmmux_proto::orchestration::TaskStatusEvent {
            event_id: generate_uuid_v7(46_000),
            device_id: "dev_local".to_owned(),
            local_seq: 3,
            cloud_cursor: None,
            task_id: "bg_1_1".to_owned(),
            parent_session: None,
            turn_id: None,
            dispatch_id: Some("bg_1_1".to_owned()),
            channel: TaskChannelKind::Exec,
            target: "bg_1_1".to_owned(),
            prev_status: TaskExecutionStatus::Working,
            status: TaskExecutionStatus::Done,
            status_confidence: StatusConfidence::Exact,
            payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
            summary: Some("exit=0 (12ms)".to_owned()),
            summary_sha256: Some("abc".to_owned()),
            encrypted_payload_b64: None,
            completed_at_ms: 46_000,
        };
        assert!(ledger.append_event(&exec_ev).expect("append exec_ev"));
        let exec_loaded = ledger.query_since(2, 5).expect("query exec_ev");
        assert_eq!(exec_loaded.len(), 1);
        assert_eq!(exec_loaded[0].channel, TaskChannelKind::Exec);
    }
    // Re-open after simulated restart: unacked events replay in order, then ack_up_to clears.
    {
        let mut ledger = SqliteEventLedger::open(&db_path).expect("reopen ledger");
        let unacked = ledger.unacked_events(10).unwrap();
        assert_eq!(unacked.len(), 3);
        assert_eq!(unacked[0].event_id, ev1.event_id);
        assert_eq!(unacked[1].event_id, ev_done.event_id);
        assert_eq!(unacked[2].channel, TaskChannelKind::Exec);
        ledger.ack_up_to(ev_done.local_seq).unwrap();
        assert_eq!(ledger.unacked_events(10).unwrap().len(), 1);
        assert_eq!(ledger.query_since(1, 10).unwrap().len(), 2);
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // 4. Local IPC events.publish / events.list / events.ack.
    let pipe = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let pool = Arc::new(MockPool {
        mode: "post_send_unknown",
    });
    let state = Arc::new(DaemonIpcState::new(
        pipe,
        pool,
        paid_ticket(),
        vec![],
        mmmux_proto::frames::ConnectMode::ManagedCloud,
    ));
    let pub_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "events.publish",
        "params": ev_done
    });
    let pub_resp: Value =
        serde_json::from_str(&handle_nsh_ipc_send_line(&state, &pub_req.to_string()).unwrap())
            .unwrap();
    assert_eq!(pub_resp["result"]["accepted"], true);

    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "events.list",
        "params": { "since_seq": 0 }
    });
    let list_resp: Value =
        serde_json::from_str(&handle_nsh_ipc_send_line(&state, &list_req.to_string()).unwrap())
            .unwrap();
    assert_eq!(list_resp["result"]["events"].as_array().unwrap().len(), 1);

    let ack_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "events.ack",
        "params": { "event_id": ev_done.event_id }
    });
    let ack_resp: Value =
        serde_json::from_str(&handle_nsh_ipc_send_line(&state, &ack_req.to_string()).unwrap())
            .unwrap();
    assert_eq!(ack_resp["result"]["acked"], true);
}

#[test]
fn ipc_events_publish_redacts_at_boundary_persists_wal_and_acks() {
    use mmmux_core::ipc::{DaemonIpcState, handle_nsh_ipc_send_line};
    use mmmux_proto::orchestration::{
        StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus,
        TaskStatusEvent,
    };
    use serde_json::{Value, json};
    use std::sync::Arc;

    let tmp_dir =
        std::env::temp_dir().join(format!("mmmux_ipc_ledger_reopen_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("events.db");

    let long_tail = "x".repeat(320);
    let fake_sk = concat!("sk_live", "_1234567890abcd");
    let raw_summary = format!(
        "Authorization: Bearer supersecret123456 token={fake_sk} \x1b[31mANSI\x1b[0m {long_tail}"
    );
    let ev = TaskStatusEvent {
        event_id: "evt_ipc_redact_1".to_owned(),
        device_id: "dev_test".to_owned(),
        local_seq: 1,
        cloud_cursor: None,
        task_id: "tsk_ipc_1".to_owned(),
        parent_session: None,
        turn_id: None,
        dispatch_id: None,
        channel: TaskChannelKind::Hc,
        target: "p1".to_owned(),
        prev_status: TaskExecutionStatus::Working,
        status: TaskExecutionStatus::Done,
        status_confidence: StatusConfidence::Exact,
        payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
        summary: Some(raw_summary),
        summary_sha256: None,
        encrypted_payload_b64: None,
        completed_at_ms: 1_700_000_000_123,
    };

    let make_state = || {
        let pipe = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
        let pool = Arc::new(MockPool {
            mode: "post_send_unknown",
        });
        let st = Arc::new(DaemonIpcState::new(
            pipe,
            pool,
            paid_ticket(),
            vec![],
            mmmux_proto::frames::ConnectMode::ManagedCloud,
        ));
        st.set_event_ledger_path(&db_path).unwrap();
        st
    };

    {
        let st1 = make_state();
        let pub_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.publish",
            "params": ev
        });
        let pub_resp: Value =
            serde_json::from_str(&handle_nsh_ipc_send_line(&st1, &pub_req.to_string()).unwrap())
                .unwrap();
        assert_eq!(pub_resp["result"]["accepted"], true);
        assert_eq!(pub_resp["result"]["deduped"], false);

        // Replay of same event_id dedupes cleanly.
        let dup_resp: Value =
            serde_json::from_str(&handle_nsh_ipc_send_line(&st1, &pub_req.to_string()).unwrap())
                .unwrap();
        assert_eq!(dup_resp["result"]["deduped"], true);
    }

    // Reopen ledger (simulates daemon restart) and verify redacted, <=280B persisted row + ack.
    {
        let st2 = make_state();
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "events.list",
            "params": { "since_seq": 0 }
        });
        let list_resp: Value =
            serde_json::from_str(&handle_nsh_ipc_send_line(&st2, &list_req.to_string()).unwrap())
                .unwrap();
        let events = list_resp["result"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        let summary = events[0]["summary"].as_str().unwrap();
        assert!(!summary.contains("supersecret123456"));
        assert!(!summary.contains(fake_sk));
        assert!(!summary.contains('\x1b'));
        assert!(summary.len() <= 280);
        assert_eq!(events[0]["summary_sha256"].as_str().unwrap().len(), 64);

        let ack_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "events.ack",
            "params": { "event_id": "evt_ipc_redact_1" }
        });
        let ack_resp: Value =
            serde_json::from_str(&handle_nsh_ipc_send_line(&st2, &ack_req.to_string()).unwrap())
                .unwrap();
        assert_eq!(ack_resp["result"]["acked"], true);

        let list_after: Value =
            serde_json::from_str(&handle_nsh_ipc_send_line(&st2, &list_req.to_string()).unwrap())
                .unwrap();
        assert!(
            list_after["result"]["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[cfg(unix)]
#[test]
fn sqlite_event_ledger_enables_incremental_auto_vacuum_and_daily_maintenance() {
    use mmmux_core::event_ledger::SqliteEventLedger;
    use mmmux_proto::orchestration::{
        StatusConfidence, TASK_EVENT_RETENTION_MS, TaskChannelKind, TaskEventPayloadMode,
        TaskExecutionStatus, TaskStatusEvent,
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "mmmux-ledger-hygiene-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let fresh_path = tmp_dir.join("fresh_events.db");

    {
        let ledger = SqliteEventLedger::open(&fresh_path).expect("open fresh ledger");
        let (auto_vacuum, cache_size, wal_autocheckpoint) =
            ledger.storage_pragmas().expect("read pragmas");
        assert_eq!(auto_vacuum, 2);
        assert_eq!(cache_size, -2000);
        assert_eq!(wal_autocheckpoint, 250);
    }

    // Create a legacy auto_vacuum=0 DB via sqlite3 CLI or raw FFI? Use a fresh DB that we verify
    // maintenance prunes expired acked events while preserving unacked events and throttling 24h.
    let maint_path = tmp_dir.join("maint_events.db");
    {
        let mut ledger = SqliteEventLedger::open(&maint_path).expect("open maint ledger");
        let now_ms = 2_000_000_000_000_u64;
        let old_ts = now_ms - TASK_EVENT_RETENTION_MS - 1_000;
        let recent_ts = now_ms - 60_000;

        let make_ev = |id: &str, seq: u64, ts: u64| TaskStatusEvent {
            event_id: id.to_owned(),
            device_id: "dev_hygiene".to_owned(),
            local_seq: seq,
            cloud_cursor: None,
            task_id: format!("tsk_{seq}"),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            channel: TaskChannelKind::Hc,
            target: "p1".to_owned(),
            prev_status: TaskExecutionStatus::Working,
            status: TaskExecutionStatus::Done,
            status_confidence: StatusConfidence::Exact,
            payload_mode: TaskEventPayloadMode::MetadataOnly,
            summary: None,
            summary_sha256: None,
            encrypted_payload_b64: None,
            completed_at_ms: ts,
        };

        assert!(
            ledger
                .append_event(&make_ev("evt_old_acked", 1, old_ts))
                .unwrap()
        );
        assert!(
            ledger
                .append_event(&make_ev("evt_old_unacked", 2, old_ts))
                .unwrap()
        );
        assert!(
            ledger
                .append_event(&make_ev("evt_recent_acked", 3, recent_ts))
                .unwrap()
        );
        assert!(ledger.ack_event("evt_old_acked").unwrap());
        assert!(ledger.ack_event("evt_recent_acked").unwrap());

        assert!(ledger.run_storage_maintenance(now_ms).unwrap());
        // Within 24h interval must throttle cleanly.
        assert!(!ledger.run_storage_maintenance(now_ms + 60_000).unwrap());

        let remaining = ledger.query_since(0, 50).unwrap();
        let ids: Vec<&str> = remaining.iter().map(|e| e.event_id.as_str()).collect();
        assert_eq!(ids, vec!["evt_old_unacked", "evt_recent_acked"]);

        // After 24h interval, maintenance runs again.
        assert!(
            ledger
                .run_storage_maintenance(now_ms + 24 * 60 * 60 * 1000)
                .unwrap()
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[cfg(unix)]
#[tokio::test]
async fn tray_subscription_shows_reversible_setup_trust_without_idle_frames() {
    use mmmux_core::ipc::{DaemonIpcState, IpcClient, IpcServer};
    use mmmux_proto::frames::ConnectMode;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    async fn snapshot(stream: &mut BufReader<UnixStream>) -> serde_json::Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["result"].clone()
    }

    let folder = temp_dir("tray_trust");
    let canonical = folder.canonicalize().unwrap();
    let socket = folder.join("tray.sock");
    let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let state = Arc::new(DaemonIpcState::new(
        Arc::clone(&guard),
        Arc::new(MockPool {
            mode: "fallback_ok",
        }),
        paid_ticket(),
        vec![],
        ConnectMode::ManagedCloud,
    ));
    let server = IpcServer::bind_unix(&socket, Arc::clone(&state))
        .await
        .unwrap()
        .spawn();
    let mut stream = BufReader::new(UnixStream::connect(&socket).await.unwrap());
    stream
        .get_mut()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tray.subscribe\"}\n")
        .await
        .unwrap();
    assert_eq!(snapshot(&mut stream).await["trusted_folders"], json!([]));
    assert!(
        tokio::time::timeout(Duration::from_millis(40), stream.fill_buf())
            .await
            .is_err()
    );

    let mut client = IpcClient::connect_unix(&socket).await.unwrap();
    client
        .call("tray.trust_folder", json!({"path": canonical}))
        .await
        .unwrap();
    let granted = snapshot(&mut stream).await;
    assert_eq!(granted["trusted_folders"], json!([canonical]));
    assert_eq!(granted["authorized_folders"], json!([]));
    client
        .call("guard.set_kill_switch", json!({"engaged": true}))
        .await
        .unwrap();
    let paused = snapshot(&mut stream).await;
    assert_eq!(paused["status"]["kill_switch_engaged"], true);
    assert_eq!(paused["trusted_folders"], json!([]));
    assert!(
        client
            .call("tray.trust_folder", json!({"path": canonical}))
            .await
            .is_err()
    );
    client
        .call("guard.set_kill_switch", json!({"engaged": false}))
        .await
        .unwrap();
    assert_eq!(snapshot(&mut stream).await["trusted_folders"], json!([]));
    client
        .call("tray.trust_folder", json!({"path": canonical}))
        .await
        .unwrap();
    assert_eq!(
        snapshot(&mut stream).await["trusted_folders"],
        json!([canonical])
    );
    client
        .call("guard.revoke_all_trust", json!({}))
        .await
        .unwrap();
    assert_eq!(snapshot(&mut stream).await["trusted_folders"], json!([]));
    assert!(
        !guard
            .pinned_workspaces
            .read()
            .unwrap()
            .contains_key(&canonical)
    );
    drop(stream);
    drop(client);
    server.shutdown().await;
    fs::remove_dir_all(folder).unwrap();
}
