//! Phase 1 M1b E2E tests for local loopback SSE (`GET /v2/events/stream`),
//! `POST /v2/sessions/{session_id}/action`, and `mm wake-hook`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use mmmux::local_events::{
    LocalEventsState, WakeHookConfig, WakeHookDispatcher, WakeHookKind, WakeHookOutcome,
    build_local_events_router, parse_loopback_webhook_url, spawn_wake_hook_bridge,
};
use mmmux_core::direct_pool_port::{
    CrossDeviceDispatchRequest, CrossDeviceOutcome, DirectRoute, ResidentDirectPoolPort,
};
use mmmux_core::event_ledger::generate_uuid_v7;
use mmmux_core::guard::LocalGuardPipeline;
use mmmux_core::ipc::{ComputerStatus, DaemonIpcState, SessionActReceipt, SessionActRequest};
use mmmux_proto::entitlement::{EntitlementTicket, PlanTier};
use mmmux_proto::frames::ConnectMode;
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus, TaskStatusEvent,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt as _;

struct NoopPool;
impl ResidentDirectPoolPort for NoopPool {
    fn candidate_routes(&self, _target_device_id: &str) -> Vec<DirectRoute> {
        vec![DirectRoute::ManagedCloudRelay]
    }

    fn dispatch_on_route(
        &self,
        route: DirectRoute,
        _req: &CrossDeviceDispatchRequest,
    ) -> CrossDeviceOutcome {
        CrossDeviceOutcome::NotDelivered {
            route,
            reason: "noop".to_owned(),
        }
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").join(format!(
        "mm_m1b_ev_{label}_{}_{}",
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

fn make_ipc_state(db_path: &Path) -> Arc<DaemonIpcState> {
    let guard = Arc::new(LocalGuardPipeline::new(vec![], vec![]));
    let state = Arc::new(DaemonIpcState::new(
        guard,
        Arc::new(NoopPool),
        EntitlementTicket {
            v: 1,
            kid: "ed25519:test_kid".to_owned(),
            jti: "ent_ev".to_owned(),
            iss: "https://app.mmmux.com".to_owned(),
            tenant_id: "ten_ev".to_owned(),
            tier: PlanTier::Personal,
            max_devices: 5,
            device_rank: 1,
            capabilities: EntitlementTicket::personal_capabilities(),
            iat: 1_700_000_000,
            exp: u64::MAX,
            offline_grace_until: u64::MAX,
        },
        vec![ComputerStatus {
            device_id: "dev_ev".to_owned(),
            name: "local".to_owned(),
            os: "macos".to_owned(),
            online: true,
            route: DirectRoute::ManagedCloudRelay,
            rtt_ms: Some(10),
            authorized_folders: vec![],
        }],
        ConnectMode::ManagedCloud,
    ));
    state.set_event_ledger_path(db_path).unwrap();
    state
}

fn make_task_ev(seq: u64, status: TaskExecutionStatus, summary: Option<&str>) -> TaskStatusEvent {
    let prev = if status == TaskExecutionStatus::Working {
        TaskExecutionStatus::Idle
    } else {
        TaskExecutionStatus::Working
    };
    TaskStatusEvent {
        event_id: generate_uuid_v7(1000 + seq),
        device_id: "dev_ev".to_owned(),
        local_seq: seq,
        cloud_cursor: None,
        task_id: format!("task_{seq}"),
        parent_session: None,
        turn_id: None,
        dispatch_id: None,
        channel: TaskChannelKind::MmNative,
        target: "mm_native:pty_1".to_owned(),
        prev_status: prev,
        status,
        status_confidence: StatusConfidence::Exact,
        payload_mode: if summary.is_some() {
            TaskEventPayloadMode::CompactSummaryRedacted
        } else {
            TaskEventPayloadMode::MetadataOnly
        },
        summary: summary.map(str::to_owned),
        summary_sha256: None,
        encrypted_payload_b64: None,
        completed_at_ms: 1000 + seq,
    }
}

#[tokio::test]
async fn sse_stream_enforces_loopback_bearer_auth_and_resumes_from_last_event_id() {
    let root = temp_dir("sse");
    let ipc = make_ipc_state(&root.join("events.db"));
    ipc.publish_local_task_event(make_task_ev(
        1,
        TaskExecutionStatus::Working,
        Some("step 1"),
    ))
    .unwrap();
    ipc.publish_local_task_event(make_task_ev(2, TaskExecutionStatus::Done, Some("step 2")))
        .unwrap();

    let mut st = LocalEventsState::new(Arc::clone(&ipc), Some("secret_tok".to_owned()));
    st.heartbeat_interval = Duration::from_millis(80);
    let app = build_local_events_router(st);

    // Reject missing Bearer.
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v2/events/stream")
                .header("host", "127.0.0.1:9000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Reject browser Origin header.
    let origin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v2/events/stream")
                .header("host", "127.0.0.1:9000")
                .header("origin", "https://evil.example")
                .header("authorization", "Bearer secret_tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(origin.status(), StatusCode::FORBIDDEN);

    // Connect over a real loopback socket with `Last-Event-ID: 1` so only seq >= 2 replays.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /v2/events/stream HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer secret_tok\r\nLast-Event-ID: 1\r\n\r\n",
        addr.port()
    );
    client.write_all(req.as_bytes()).await.unwrap();

    // Wait briefly so backlog + at least one heartbeat arrive.
    tokio::time::sleep(Duration::from_millis(160)).await;
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&buf[..n]);
    assert!(text.contains("200 OK"), "got: {text}");
    assert!(text.contains("retry: 2000"), "got: {text}");
    assert!(
        text.contains("id: 2"),
        "expected replay of seq 2, got: {text}"
    );
    assert!(
        !text.contains("id: 1\n"),
        "must not replay seq 1, got: {text}"
    );
    assert!(
        text.contains(": heartbeat"),
        "expected heartbeat, got: {text}"
    );

    srv.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn session_action_http_route_forwards_to_ipc_handler_and_deduplicates() {
    let root = temp_dir("act");
    let ipc = make_ipc_state(&root.join("events.db"));
    ipc.set_session_action_handler(Some(Arc::new(|req: SessionActRequest| {
        Box::pin(async move {
            Ok(SessionActReceipt {
                session_id: req.session_id,
                idempotency_key: req.idempotency_key,
                action: req.action,
                outcome: "executed".to_owned(),
                detail: None,
                executed_at_ms: 42,
            })
        })
    })));
    let app = build_local_events_router(LocalEventsState::new(
        Arc::clone(&ipc),
        Some("tok_act".to_owned()),
    ));

    let body = json!({
        "idempotency_key": "k_http_1",
        "action": "interrupt",
        "payload": {}
    })
    .to_string();

    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/sessions/mm_native:pty_1/action")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer tok_act")
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let b1: Value = serde_json::from_slice(
        &axum::body::to_bytes(r1.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(b1["result"]["outcome"], "executed");

    let r2 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/sessions/mm_native:pty_1/action")
                .header("host", "127.0.0.1:8080")
                .header("authorization", "Bearer tok_act")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let b2: Value = serde_json::from_slice(
        &axum::body::to_bytes(r2.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(b2["result"]["outcome"], "duplicate_ignored");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wake_hook_enforces_loopback_dedupe_redaction_and_kill_switch() {
    assert!(parse_loopback_webhook_url("https://example.com/hook").is_err());
    assert!(parse_loopback_webhook_url("http://10.0.0.1:8080/hook").is_err());
    assert!(parse_loopback_webhook_url("http://127.0.0.1:8080/hook").is_ok());

    let root = temp_dir("hook");
    let ipc = make_ipc_state(&root.join("events.db"));

    // Start a real loopback HTTP receiver capturing posted webhook JSON bodies.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cap_clone = Arc::clone(&captured);
    let srv = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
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
            if data.is_empty() {
                continue;
            }
            let raw = String::from_utf8_lossy(&data);
            if let Some((_, body)) = raw.split_once("\r\n\r\n")
                && let Ok(val) = serde_json::from_str::<Value>(body.trim())
            {
                cap_clone.lock().unwrap().push(val);
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });

    let cmd_out = root.join("hook_cmd.json");
    let dispatcher = Arc::new(
        WakeHookDispatcher::new(
            Arc::clone(&ipc),
            vec![
                WakeHookConfig {
                    hook_id: "wh_local".to_owned(),
                    on: vec!["blocked".to_owned(), "done".to_owned()],
                    target: WakeHookKind::LoopbackWebhook {
                        url: format!("http://127.0.0.1:{port}/wake"),
                    },
                    timeout_ms: 2_000,
                    enabled: true,
                },
                WakeHookConfig {
                    hook_id: "cmd_local".to_owned(),
                    on: vec!["done".to_owned()],
                    target: WakeHookKind::Command {
                        argv: vec![
                            "/bin/sh".to_owned(),
                            "-c".to_owned(),
                            format!("cat > {}", cmd_out.display()),
                        ],
                    },
                    timeout_ms: 2_000,
                    enabled: true,
                },
            ],
        )
        .unwrap(),
    );

    let secret_summary = format!("api_key=sk-secret9999999999999 {}", "z".repeat(400));

    // 1. Working status is ignored.
    let working = dispatcher
        .dispatch("ev_w", "hc:t1", "working", Some("running"), 10)
        .await;
    assert_eq!(working[0].1, WakeHookOutcome::IgnoredStatus);

    // 2. Done triggers both webhook and command with redacted <= 280B summary.
    let done1 = dispatcher
        .dispatch("ev_d1", "hc:t1", "done", Some(&secret_summary), 20)
        .await;
    assert_eq!(done1[0].1, WakeHookOutcome::Delivered);
    assert_eq!(done1[1].1, WakeHookOutcome::Delivered);

    let received = captured.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    let wh_sum = received[0]["summary"].as_str().unwrap();
    assert!(wh_sum.len() <= 280);
    assert!(!wh_sum.contains("sk-secret9999999999999"));

    let cmd_payload: Value = serde_json::from_str(&fs::read_to_string(&cmd_out).unwrap()).unwrap();
    assert_eq!(cmd_payload["hook_id"], "cmd_local");
    assert!(cmd_payload["summary"].as_str().unwrap().len() <= 280);

    // 3. Duplicate (event_id, hook_id) is deduplicated.
    let dup = dispatcher
        .dispatch("ev_d1", "hc:t1", "done", Some("again"), 21)
        .await;
    assert_eq!(dup[0].1, WakeHookOutcome::Deduped);
    assert_eq!(dup[1].1, WakeHookOutcome::Deduped);

    // 4. Bridge picks up a new blocked event from SQLite WAL notify.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let bridge = spawn_wake_hook_bridge(Arc::clone(&ipc), Arc::clone(&dispatcher), shutdown_rx);
    tokio::time::sleep(Duration::from_millis(30)).await;
    ipc.publish_local_task_event(make_task_ev(
        10,
        TaskExecutionStatus::Blocked,
        Some("needs approval"),
    ))
    .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(captured.lock().unwrap().len(), 2);

    // 5. Kill Switch fails closed.
    ipc.guard.kill_switch.engage();
    let blocked_ks = dispatcher
        .dispatch("ev_ks", "hc:t1", "done", Some("after ks"), 30)
        .await;
    assert_eq!(blocked_ks[0].1, WakeHookOutcome::BlockedKillSwitch);
    assert_eq!(blocked_ks[1].1, WakeHookOutcome::BlockedKillSwitch);

    let _ = shutdown_tx.send(true);
    let _ = bridge.await;
    srv.abort();
    let _ = fs::remove_dir_all(&root);
}
