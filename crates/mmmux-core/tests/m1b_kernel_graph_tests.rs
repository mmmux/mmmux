#![cfg(unix)]

//! Phase 1 M1b integration tests: SessionKernel trait, dual kernels (`HerdrCoreKernel`
//! & `MmNativeKernel`), env-var parent/child ancestry, SQLite SessionGraph WAL migration,
//! `redact_and_truncate_summary` enforcement, and `mmmuxd.sock` graph/session RPCs.

use mmmux_core::channel_adapter::{kernel_to_task_channel, task_channel_to_kernel};
use mmmux_core::direct_pool_port::{DirectRoute, ResidentDirectPoolPort};
use mmmux_core::event_ledger::{
    SessionCommRecord, SessionEdgeKind, SessionEdgeRecord, SessionNodeKind, SessionNodeRecord,
    SqliteEventLedger, generate_uuid_v7,
};
use mmmux_core::guard::LocalGuardPipeline;
use mmmux_core::ipc::{
    ComputerStatus, DaemonIpcState, ERR_KILL_SWITCH_ENGAGED, IpcClient, IpcServer,
    SessionActReceipt, SessionActRequest,
};
use mmmux_core::pty_attach_host::{PtyOpenSpec, PtyReadOutcome, PtyTerminalBackend};
use mmmux_core::session_kernel::{
    CanonicalSessionId, ENV_PARENT_SESSION_ID, ENV_SESSION_ID, ENV_SOCKET, EnrollmentMode,
    HerdrCoreKernel, KernelCapabilities, KernelKind, KernelStatusConfidence, MmNativeKernel,
    SessionKernel, SpawnSessionRequest, SplitDirection, SplitSessionRequest, parse_osc7501_events,
};
use mmmux_proto::entitlement::{EntitlementTicket, PlanTier};
use mmmux_proto::frames::ConnectMode;
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus, TaskStatusEvent,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

struct NoopPool;
impl ResidentDirectPoolPort for NoopPool {
    fn candidate_routes(
        &self,
        _target_device_id: &str,
    ) -> Vec<mmmux_core::direct_pool_port::DirectRoute> {
        vec![DirectRoute::ManagedCloudRelay]
    }

    fn dispatch_on_route(
        &self,
        route: DirectRoute,
        _req: &mmmux_core::direct_pool_port::CrossDeviceDispatchRequest,
    ) -> mmmux_core::direct_pool_port::CrossDeviceOutcome {
        mmmux_core::direct_pool_port::CrossDeviceOutcome::NotDelivered {
            route,
            reason: "noop".to_owned(),
        }
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").join(format!(
        "mm_m1b_{label}_{}_{}",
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

fn test_ticket() -> EntitlementTicket {
    EntitlementTicket {
        v: 1,
        kid: "ed25519:test_kid".to_owned(),
        jti: "ent_m1b".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_m1b".to_owned(),
        tier: PlanTier::Personal,
        max_devices: 5,
        device_rank: 1,
        capabilities: EntitlementTicket::personal_capabilities(),
        iat: 1_700_000_000,
        exp: u64::MAX,
        offline_grace_until: u64::MAX,
    }
}

fn make_ipc_state() -> Arc<DaemonIpcState> {
    let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    Arc::new(DaemonIpcState::new(
        guard,
        Arc::new(NoopPool),
        test_ticket(),
        vec![ComputerStatus {
            device_id: "dev_m1b".to_owned(),
            name: "workstation".to_owned(),
            os: "macos".to_owned(),
            online: true,
            route: DirectRoute::ManagedCloudRelay,
            rtt_ms: Some(12),
            authorized_folders: vec![],
        }],
        ConnectMode::ManagedCloud,
    ))
}

#[test]
fn canonical_session_id_and_channel_mappings_cover_bare_hc_and_all_kernels() {
    let bare_local = CanonicalSessionId::parse("t2m2").unwrap();
    assert_eq!(bare_local.as_str(), "hc:t2m2");
    assert_eq!(bare_local.kernel(), Some(KernelKind::HerdrCore));
    assert_eq!(bare_local.native_id(), "t2m2");
    assert_eq!(
        bare_local.enrollment_mode(),
        (EnrollmentMode::DirectEnrolled, None)
    );

    let bare_remote = CanonicalSessionId::parse("macmini/t143").unwrap();
    assert_eq!(bare_remote.as_str(), "hc:macmini/t143");
    assert_eq!(
        bare_remote.enrollment_mode(),
        (EnrollmentMode::BridgedViaHc, Some("macmini".to_owned()))
    );

    let native = CanonicalSessionId::parse("mm_native:pty_0195abcd").unwrap();
    assert_eq!(native.kernel(), Some(KernelKind::MmNative));
    assert_eq!(native.native_id(), "pty_0195abcd");

    let tmux = CanonicalSessionId::parse("tmux:%14").unwrap();
    assert_eq!(tmux.kernel(), Some(KernelKind::Tmux));
    assert_eq!(tmux.native_id(), "%14");

    assert!(CanonicalSessionId::parse("").is_err());
    assert!(CanonicalSessionId::parse("unknown:1").is_err());
    assert!(CanonicalSessionId::parse("macmini/").is_err());

    assert_eq!(
        kernel_to_task_channel(KernelKind::MmNative),
        TaskChannelKind::MmNative
    );
    assert_eq!(
        task_channel_to_kernel(TaskChannelKind::MmNative),
        Some(KernelKind::MmNative)
    );
    assert_eq!(
        task_channel_to_kernel(TaskChannelKind::Herdr),
        Some(KernelKind::HerdrCore)
    );
    assert_eq!(task_channel_to_kernel(TaskChannelKind::Exec), None);

    let osc = parse_osc7501_events(
        "hi\x1b]7501;{\"state\":\"blocked\",\"msg\":\"Approve api_key=sk-secret1234567890\"}\x07\x1b]7501;state=done;msg=tests ok\x1b\\",
    );
    assert_eq!(osc.len(), 2);
    assert_eq!(osc[0].status, "blocked");
    let msg0 = osc[0].summary.as_deref().unwrap_or("");
    assert!(!msg0.contains("sk-secret1234567890"));
    assert_eq!(osc[1].status, "done");
    assert_eq!(osc[1].summary.as_deref(), Some("tests ok"));
}

#[tokio::test]
async fn herdr_core_kernel_prefers_unix_socket_and_falls_back_to_cli_with_topology() {
    let root = temp_dir("hc");
    let db_path = root.join("ledger.db");
    let ledger = Arc::new(Mutex::new(SqliteEventLedger::open(&db_path).unwrap()));

    // 1. Live mock Unix socket RPC server returning one local & one hc_remote terminal.
    let sock_path = root.join("hc.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let (r, mut w) = tokio::io::split(stream);
            let mut reader = BufReader::new(r);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            let resp = match req["method"].as_str() {
                Some("health") => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": { "version": "0.1.30" }
                }),
                Some("terminals.list") => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": {
                        "terminals": [
                            { "address": "t2m2", "agent": "codex", "status": "working", "name": "coord" },
                            { "address": "macmini/t143", "agent": "claude", "status": "done", "parent": "t2m2" }
                        ]
                    }
                }),
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "error": { "code": -32601, "message": "unknown" }
                }),
            };
            let mut out = serde_json::to_vec(&resp).unwrap();
            out.push(b'\n');
            w.write_all(&out).await.unwrap();
        }
    });

    let hc_sock = HerdrCoreKernel::new(
        "dev_m1b",
        Some(sock_path.clone()),
        None,
        Some(Arc::clone(&ledger)),
    );
    assert!(
        hc_sock
            .capabilities()
            .contains(KernelCapabilities::NATIVE_SOCKET_API)
    );
    assert!(
        hc_sock
            .capabilities()
            .contains(KernelCapabilities::PERSIST_ACROSS_EXIT)
    );

    let health = hc_sock.health_check().await.unwrap();
    assert!(health.available);
    assert_eq!(health.transport, "unix_socket");
    assert_eq!(health.version.as_deref(), Some("0.1.30"));

    let sessions = hc_sock.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].session_id.as_str(), "hc:t2m2");
    assert_eq!(sessions[0].enrollment_mode, EnrollmentMode::DirectEnrolled);
    assert_eq!(sessions[1].session_id.as_str(), "hc:macmini/t143");
    assert_eq!(sessions[1].enrollment_mode, EnrollmentMode::BridgedViaHc);
    assert_eq!(sessions[1].remote_machine.as_deref(), Some("macmini"));
    let _ = srv.await;

    // Verify `spawned_by` edge was persisted automatically into SQLite SessionGraph.
    let snap = ledger.lock().unwrap().graph_snapshot().unwrap();
    assert_eq!(snap.nodes.len(), 2);
    assert!(snap.edges.iter().any(|e| {
        e.from_node_id == "hc:t2m2"
            && e.to_node_id == "hc:macmini/t143"
            && e.edge_kind == SessionEdgeKind::SpawnedBy
    }));

    // 2. Smooth fallback to hc CLI when socket is missing.
    let fake_hc = root.join("fake_hc");
    fs::write(
        &fake_hc,
        "#!/bin/sh\nif [ \"$1\" = \"ls\" ]; then\n  printf '%s\\n' '{\"machines\":[],\"terminals\":[{\"address\":\"t99\",\"agent\":\"pi\",\"status\":\"idle\"}]}'\nfi\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_hc).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_hc, perms).unwrap();

    let hc_cli = HerdrCoreKernel::new(
        "dev_m1b",
        Some(root.join("missing.sock")),
        Some(fake_hc.to_string_lossy().into_owned()),
        Some(Arc::clone(&ledger)),
    );
    let cli_health = hc_cli.health_check().await.unwrap();
    assert!(cli_health.available);
    assert_eq!(cli_health.transport, "cli_fallback");

    let cli_sessions = hc_cli.list_sessions().await.unwrap();
    assert_eq!(cli_sessions.len(), 1);
    assert_eq!(cli_sessions[0].session_id.as_str(), "hc:t99");
    assert_eq!(
        cli_sessions[0].enrollment_mode,
        EnrollmentMode::DirectEnrolled
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn mm_native_kernel_injects_sanitized_env_parses_osc7501_and_tracks_parent_edge() {
    let root = temp_dir("native");
    let db_path = root.join("ledger.db");
    let sock_path = root.join("mmmuxd.sock");
    let tmp_root = root.join("tmp");
    let ledger = Arc::new(Mutex::new(SqliteEventLedger::open(&db_path).unwrap()));

    let kernel = MmNativeKernel::new(
        "dev_m1b",
        sock_path.clone(),
        tmp_root.clone(),
        Some(Arc::clone(&ledger)),
    );
    let mut rx = kernel.subscribe_events().await.unwrap();

    let parent_id = CanonicalSessionId::parse("hc:t2m2").unwrap();
    let mut extra_env = BTreeMap::new();
    extra_env.insert("MMMUX_SESSION_ID".to_owned(), "spoofed".to_owned());

    let spawned = kernel
        .spawn(SpawnSessionRequest {
            command: vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                format!(
                    "printf 'SID=%s\\nPID=%s\\nSOCK=%s\\nTMP=%s\\n' \"${ENV_SESSION_ID}\" \"${ENV_PARENT_SESSION_ID}\" \"${ENV_SOCKET}\" \"$TMPDIR\"; \
                     printf '\\033]7501;{{\"state\":\"blocked\",\"msg\":\"Need ok\"}}\\007'; \
                     sleep 2"
                ),
            ],
            cwd: Some(root.clone()),
            parent_session_id: Some(parent_id.clone()),
            title: Some("worker".to_owned()),
            agent_kind: Some("shell".to_owned()),
            cols: 80,
            rows: 24,
            extra_env,
        })
        .await
        .unwrap();

    assert_eq!(spawned.kernel, KernelKind::MmNative);
    assert_eq!(spawned.enrollment_mode, EnrollmentMode::DirectEnrolled);

    // Verify isolated temp dir is 0700.
    let tmp_dir = kernel.session_tmp_dir(&spawned.session_id).unwrap();
    let mode = fs::metadata(&tmp_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);

    // Verify PTY backend bridge works directly.
    assert_eq!(
        kernel
            .terminal_generation(spawned.session_id.as_str())
            .unwrap(),
        1
    );
    let handle = kernel
        .open_session(PtyOpenSpec {
            terminal_id: spawned.session_id.to_string(),
            cols: 100,
            rows: 30,
            rw_mode: mmmux_proto::pty_attach::PtyAttachMode::ReadWrite,
        })
        .unwrap();
    let out = tokio::time::timeout(Duration::from_secs(2), handle.read_output(4096))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(out, PtyReadOutcome::Data(ref b) if !b.is_empty()));

    // Wait briefly for tail & OSC 7501 transition.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let tail = kernel.read_tail(&spawned.session_id, 50).await.unwrap();
    assert!(
        tail.contains(&format!("SID={}", spawned.session_id)),
        "tail={tail}"
    );
    assert!(tail.contains(&format!("PID={parent_id}")), "tail={tail}");
    assert!(
        tail.contains(&format!("SOCK={}", sock_path.display())),
        "tail={tail}"
    );
    assert!(
        tail.contains(&format!("TMP={}", tmp_dir.display())),
        "tail={tail}"
    );
    assert!(!tail.contains("spoofed"));

    // Confirm OSC 7501 status event reached broadcast & SQLite.
    let mut saw_blocked = false;
    while let Ok(ev) = rx.try_recv() {
        if let mmmux_core::session_kernel::KernelEvent::SessionStatusChanged {
            status,
            status_confidence,
            ..
        } = ev
            && status == "blocked"
            && status_confidence == KernelStatusConfidence::Native
        {
            saw_blocked = true;
        }
    }
    assert!(saw_blocked, "expected native OSC 7501 blocked transition");

    let snap = ledger.lock().unwrap().graph_snapshot().unwrap();
    assert!(snap.edges.iter().any(|e| {
        e.from_node_id == parent_id.as_str()
            && e.to_node_id == spawned.session_id.as_str()
            && e.edge_kind == SessionEdgeKind::SpawnedBy
    }));

    kernel.kill(&spawned.session_id, true).await.unwrap();
    let split_child = kernel
        .split(
            &spawned.session_id,
            SplitSessionRequest {
                direction: SplitDirection::Horizontal,
                command: vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    "echo child".to_owned(),
                ],
                cwd: Some(root.clone()),
                title: Some("split-child".to_owned()),
                agent_kind: Some("shell".to_owned()),
                cols: 80,
                rows: 24,
            },
        )
        .await
        .unwrap();
    let snap2 = ledger.lock().unwrap().graph_snapshot().unwrap();
    assert!(snap2.edges.iter().any(|e| {
        e.from_node_id == spawned.session_id.as_str()
            && e.to_node_id == split_child.session_id.as_str()
            && e.edge_kind == SessionEdgeKind::SpawnedBy
    }));
    kernel.kill(&split_child.session_id, true).await.unwrap();

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sqlite_session_graph_migrates_legacy_db_and_redacts_summaries() {
    let root = temp_dir("sqlite");
    let db_path = root.join("legacy.db");
    // Open once & seed a legacy task event.
    let mut ledger = SqliteEventLedger::open(&db_path).unwrap();
    assert_eq!(ledger.session_graph_schema_version().unwrap(), Some(2));
    ledger
        .append_event(&TaskStatusEvent {
            event_id: generate_uuid_v7(1000),
            device_id: "dev_1".to_owned(),
            local_seq: 1,
            cloud_cursor: None,
            task_id: "task_1".to_owned(),
            parent_session: None,
            turn_id: None,
            dispatch_id: None,
            channel: TaskChannelKind::MmNative,
            target: "mm_native:pty_1".to_owned(),
            prev_status: TaskExecutionStatus::Idle,
            status: TaskExecutionStatus::Working,
            status_confidence: StatusConfidence::Exact,
            payload_mode: TaskEventPayloadMode::MetadataOnly,
            summary: None,
            summary_sha256: None,
            encrypted_payload_b64: None,
            completed_at_ms: 1000,
        })
        .unwrap();

    let long_secret = format!("token=sk-live999999999999999 {}", "a".repeat(400));
    let node = SessionNodeRecord {
        session_id: "mm_native:pty_1".to_owned(),
        device_id: "dev_1".to_owned(),
        kernel: "mm_native".to_owned(),
        native_id: "pty_1".to_owned(),
        enrollment_mode: "direct_enrolled".to_owned(),
        provenance: "managed".to_owned(),
        workspace_path_hash: Some("sha256:abc".to_owned()),
        workspace_label: Some("repo".to_owned()),
        agent_kind: Some("codex".to_owned()),
        title: Some("coder".to_owned()),
        lifecycle_state: "active".to_owned(),
        exec_status: "working".to_owned(),
        status_confidence: "native".to_owned(),
        decision_gate_kind: None,
        compact_summary: Some(long_secret.clone()),
        created_at_ms: 1000,
        updated_at_ms: 1001,
        ended_at_ms: None,
    };
    ledger
        .record_spawned_session(&node, Some("bot:mira"), 1001)
        .unwrap();
    ledger
        .append_session_comm(&SessionCommRecord {
            comm_id: generate_uuid_v7(1002),
            local_seq: 2,
            from_node_id: "bot:mira".to_owned(),
            to_session_id: "mm_native:pty_1".to_owned(),
            reply_to_comm_id: None,
            delivery_status: "delivered".to_owned(),
            excerpt_redacted: Some(long_secret),
            payload_sha256: "sha256:deadbeef".to_owned(),
            created_at_ms: 1002,
        })
        .unwrap();

    drop(ledger);
    // Re-open to verify persistence & idempotent schema migration.
    let reopened = SqliteEventLedger::open(&db_path).unwrap();
    let stored = reopened
        .get_session_node("mm_native:pty_1")
        .unwrap()
        .unwrap();
    let sum = stored.compact_summary.unwrap();
    assert!(sum.len() <= 280);
    assert!(!sum.contains("sk-live999999999999999"));

    let comms = reopened.query_session_comms_since(1, 10).unwrap();
    assert_eq!(comms.len(), 1);
    let ex = comms[0].excerpt_redacted.as_deref().unwrap();
    assert!(ex.len() <= 280);
    assert!(!ex.contains("sk-live999999999999999"));

    let snap = reopened.graph_snapshot().unwrap();
    assert_eq!(snap.cursor, 2);
    assert_eq!(snap.nodes.len(), 1);
    assert_eq!(snap.edges.len(), 1);
    assert_eq!(snap.edges[0].from_node_id, "bot:mira");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ipc_graph_snapshot_subscribe_and_session_act_enforce_dedupe_and_kill_switch() {
    let root = temp_dir("ipc");
    let sock_path = root.join("mmmuxd.sock");
    let state = make_ipc_state();
    state
        .set_event_ledger_path(&root.join("events.db"))
        .unwrap();

    let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let called_clone = Arc::clone(&called);
    state.set_session_action_handler(Some(Arc::new(move |req: SessionActRequest| {
        let called = Arc::clone(&called_clone);
        Box::pin(async move {
            called.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(SessionActReceipt {
                session_id: req.session_id,
                idempotency_key: req.idempotency_key,
                action: req.action,
                outcome: "executed".to_owned(),
                detail: Some("ok".to_owned()),
                executed_at_ms: 1234,
            })
        })
    })));

    let handle = IpcServer::bind_unix(&sock_path, Arc::clone(&state))
        .await
        .unwrap()
        .spawn();

    // Open a dedicated `graph.subscribe` stream connection.
    let sub_stream = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
    let (sub_r, mut sub_w) = tokio::io::split(sub_stream);
    let mut sub_reader = BufReader::new(sub_r);
    sub_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"graph.subscribe\",\"params\":{\"since_cursor\":0}}\n",
        )
        .await
        .unwrap();
    sub_w.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Publish a node & edge; verify subscriber receives live frames & snapshot matches.
    state
        .upsert_graph_node(SessionNodeRecord {
            session_id: "hc:t10".to_owned(),
            device_id: "dev_m1b".to_owned(),
            kernel: "hc".to_owned(),
            native_id: "t10".to_owned(),
            enrollment_mode: "direct_enrolled".to_owned(),
            provenance: "managed".to_owned(),
            workspace_path_hash: None,
            workspace_label: Some("app".to_owned()),
            agent_kind: Some("codex".to_owned()),
            title: Some("t10".to_owned()),
            lifecycle_state: "active".to_owned(),
            exec_status: "working".to_owned(),
            status_confidence: "native".to_owned(),
            decision_gate_kind: None,
            compact_summary: Some("running".to_owned()),
            created_at_ms: 10,
            updated_at_ms: 10,
            ended_at_ms: None,
        })
        .unwrap();
    state
        .upsert_graph_edge(SessionEdgeRecord {
            edge_id: generate_uuid_v7(11),
            from_node_id: "bot:mira".to_owned(),
            from_node_kind: SessionNodeKind::LocalBot,
            to_node_id: "hc:t10".to_owned(),
            to_node_kind: SessionNodeKind::Session,
            edge_kind: SessionEdgeKind::ControlledBy,
            metadata_json: None,
            created_at_ms: 11,
            last_active_at_ms: 11,
        })
        .unwrap();

    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(2), sub_reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let pushed: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(pushed["id"], 7);
    assert_eq!(pushed["result"]["event"], "session.upserted");

    let mut client = IpcClient::connect_unix(&sock_path).await.unwrap();
    let snap = client.graph_snapshot().await.unwrap();
    assert_eq!(snap["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(snap["edges"].as_array().unwrap().len(), 1);

    // `session.act` executes once and deduplicates repeat `idempotency_key`.
    let act_req = SessionActRequest {
        session_id: "hc:t10".to_owned(),
        idempotency_key: "idem_1".to_owned(),
        action: "steer".to_owned(),
        payload: json!({ "text": "continue" }),
    };
    let r1 = client.session_act(&act_req).await.unwrap();
    assert_eq!(r1["outcome"], "executed");
    let r2 = client.session_act(&act_req).await.unwrap();
    assert_eq!(r2["outcome"], "duplicate_ignored");
    assert_eq!(called.load(std::sync::atomic::Ordering::Acquire), 1);

    // Kill Switch blocks `steer` but allows `stop`.
    state.guard.kill_switch.engage();
    let err = client
        .session_act(&SessionActRequest {
            idempotency_key: "idem_2".to_owned(),
            ..act_req.clone()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ERR_KILL_SWITCH_ENGAGED);

    let stop_ok = client
        .session_act(&SessionActRequest {
            idempotency_key: "idem_3".to_owned(),
            action: "stop".to_owned(),
            ..act_req
        })
        .await
        .unwrap();
    assert_eq!(stop_ok["outcome"], "executed");

    drop(sub_w);
    drop(sub_reader);
    handle.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn herdr_core_kernel_openrpc_singular_methods_and_full_cli_fallback() {
    use mmmux_core::session_kernel::discover_herdr_core_socket_from_home;

    let root = temp_dir("openrpc");
    // 1. Default socket discovery from home directory.
    let sock_dir = root.join(".local/state/herdr-core/default");
    fs::create_dir_all(&sock_dir).unwrap();
    let default_sock = sock_dir.join("default.sock");
    assert_eq!(discover_herdr_core_socket_from_home(&root), None);
    let listener = UnixListener::bind(&default_sock).unwrap();
    assert_eq!(
        discover_herdr_core_socket_from_home(&root),
        Some(default_sock.clone())
    );

    // 2. Mock server speaking real singular OpenRPC (`machine.list`, `terminal.list`, `terminal.run`, `terminal.send`, `terminal.read`, `terminal.kill`).
    let srv = tokio::spawn(async move {
        for _ in 0..6 {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let (r, mut w) = tokio::io::split(stream);
            let mut reader = BufReader::new(r);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            let resp = match req["method"].as_str() {
                Some("machine.list") => {
                    json!({ "jsonrpc": "2.0", "id": req["id"], "result": { "machines": [] } })
                }
                Some("terminal.list") => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": { "terminals": [{ "address": "t7", "agent": "codex", "status": "idle" }] }
                }),
                Some("terminal.run") => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": { "address": "t8", "name": "worker", "status": "working" }
                }),
                Some("terminal.send") | Some("terminal.kill") => {
                    json!({ "jsonrpc": "2.0", "id": req["id"], "result": {} })
                }
                Some("terminal.read") => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": { "text": "hello openrpc\n", "complete": true, "how": "screen" }
                }),
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "error": { "code": -32601, "message": "method not found" }
                }),
            };
            let mut out = serde_json::to_vec(&resp).unwrap();
            out.push(b'\n');
            w.write_all(&out).await.unwrap();
        }
    });

    let hc = HerdrCoreKernel::new("dev_m1d", Some(default_sock), None, None);
    let health = hc.health_check().await.unwrap();
    assert_eq!(health.transport, "unix_socket");
    let list = hc.list_sessions().await.unwrap();
    assert_eq!(list[0].session_id.as_str(), "hc:t7");
    let spawned = hc
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned(), "-c".to_owned(), "sleep 1".to_owned()],
            cwd: None,
            parent_session_id: None,
            title: Some("worker".to_owned()),
            agent_kind: None,
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(spawned.session_id.as_str(), "hc:t8");
    hc.send_text(&spawned.session_id, "echo hi", true)
        .await
        .unwrap();
    assert_eq!(
        hc.read_tail(&spawned.session_id, 10).await.unwrap(),
        "hello openrpc\n"
    );
    hc.kill(&spawned.session_id, false).await.unwrap();
    let _ = srv.await;

    // 3. Full CLI fallback for spawn (`hc run --bg --json`), send, interrupt, read, kill.
    let log_file = root.join("hc_cli.log");
    let fake_hc = root.join("fake_hc_m1d");
    fs::write(
        &fake_hc,
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\ncase \"$1\" in\n  run) printf '%s\\n' '{{\"address\":\"t42\",\"name\":\"cli-w\",\"status\":\"working\"}}' ;;\n  read) printf '%s\\n' 'from cli tail' ;;\n  kill) printf '%s\\n' '{{\"address\":\"t42\"}}' ;;\n  *) printf '%s\\n' '{{}}' ;;\nesac\n",
            log_file.display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_hc).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_hc, perms).unwrap();

    let hc_cli = HerdrCoreKernel::new(
        "dev_m1d",
        Some(root.join("missing.sock")),
        Some(fake_hc.to_string_lossy().into_owned()),
        None,
    );
    let cli_spawned = hc_cli
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo ok".to_owned()],
            cwd: None,
            parent_session_id: None,
            title: Some("cli-w".to_owned()),
            agent_kind: None,
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(cli_spawned.session_id.as_str(), "hc:t42");
    hc_cli
        .send_text(&cli_spawned.session_id, "hi", true)
        .await
        .unwrap();
    hc_cli.interrupt(&cli_spawned.session_id).await.unwrap();
    assert!(
        hc_cli
            .read_tail(&cli_spawned.session_id, 5)
            .await
            .unwrap()
            .contains("from cli tail")
    );
    hc_cli.kill(&cli_spawned.session_id, true).await.unwrap();

    let logged = fs::read_to_string(&log_file).unwrap();
    assert!(
        logged.contains("run --bg --json --name cli-w -- /bin/sh -c echo ok"),
        "log={logged}"
    );
    assert!(logged.contains("send t42 hi"), "log={logged}");
    assert!(logged.contains("interrupt t42"), "log={logged}");
    assert!(logged.contains("kill --json t42"), "log={logged}");

    let _ = fs::remove_dir_all(&root);
}
