//! M2a integration tests for `screen_rules`, `RexKernel`, `TmuxControlKernel`,
//! 4-tier `SessionKernelRegistry` priority, and live non-mock `tmux` smoke.

use mmmux_core::channel_adapter::DEFAULT_TMUX_QUIESCENCE_MS;
use mmmux_core::event_ledger::{SessionEdgeKind, SqliteEventLedger};
use mmmux_core::screen_rules::{
    DEFAULT_SCREEN_RULES_FILENAME, QuiescenceTracker, ScreenEvaluationInput, ScreenRuleSet,
    evaluate_dual_track_status,
};
use mmmux_core::session_kernel::{
    CanonicalSessionId, KernelEvent, KernelKind, KernelStatusConfidence, RexKernel, SessionKernel,
    SessionKernelRegistry, SpawnSessionRequest, TmuxControlEvent, TmuxControlKernel,
    discover_tmux_binary, parse_tmux_control_line,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("{prefix}_{}_{nanos}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write mock script");
    let mut perms = fs::metadata(path).expect("stat script").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod script");
}

fn open_test_ledger(dir: &Path, name: &str) -> Arc<Mutex<SqliteEventLedger>> {
    let db_path = dir.join(name);
    let ledger = SqliteEventLedger::open(&db_path).expect("open sqlite ledger");
    Arc::new(Mutex::new(ledger))
}

#[test]
fn screen_rules_builtin_six_classes_and_osc7501_precedence() {
    let rules = ScreenRuleSet::builtin();
    let names: Vec<&str> = rules.rules().iter().map(|r| r.agent.as_str()).collect();
    for expected in ["codex", "agy", "claude", "opencode", "pi", "shell"] {
        assert!(
            names.contains(&expected),
            "missing built-in rule '{expected}', got {names:?}"
        );
    }

    let cases = [
        ("codex", "⠋ Working on patch", "working"),
        (
            "codex",
            "Approve command execution? Select an option",
            "blocked",
        ),
        ("agy", "Approval required: allow once?", "blocked"),
        ("claude", "Do you want to proceed? Yes, allow", "blocked"),
        ("opencode", "Generating diff...", "working"),
        ("pi", "Task finished", "done"),
        ("shell", "user@host % ", "idle"),
    ];
    for (agent, screen, want_status) in cases {
        let mut tracker = QuiescenceTracker::new();
        let res = evaluate_dual_track_status(
            &rules,
            &mut tracker,
            ScreenEvaluationInput {
                pane_key: &format!("tmux:{agent}"),
                agent_kind: Some(agent),
                raw_screen: screen,
                now_ms: 1_000,
                fallback_status: "idle",
            },
        );
        assert_eq!(
            res.status, want_status,
            "agent={agent} screen={screen:?} res={res:?}"
        );
        assert_eq!(res.confidence, KernelStatusConfidence::Heuristic);
    }

    // Track A (OSC 7501) always overrides heuristic text with Native confidence + redaction.
    let mut tracker = QuiescenceTracker::new();
    let osc_raw = "⠋ Working on something\n\x1b]7501;{\"state\":\"blocked\",\"msg\":\"token=sk-1234567890abcdefghijklmnop\"}\x07";
    let res = evaluate_dual_track_status(
        &rules,
        &mut tracker,
        ScreenEvaluationInput {
            pane_key: "tmux:%99",
            agent_kind: Some("codex"),
            raw_screen: osc_raw,
            now_ms: 2_000,
            fallback_status: "idle",
        },
    );
    assert_eq!(res.status, "blocked");
    assert_eq!(res.confidence, KernelStatusConfidence::Native);
    assert_eq!(res.matched_rule.as_deref(), Some("osc7501"));
    let summary = res.compact_summary.unwrap_or_default();
    assert!(summary.len() <= 280);
    assert!(!summary.contains("sk-1234567890abcdefghijklmnop"));
}

#[test]
fn screen_rules_user_toml_override_and_15s_quiescence_debounce() {
    assert_eq!(DEFAULT_TMUX_QUIESCENCE_MS, 15_000);
    let tmp = TempDirGuard::new("m2a_rules");
    let custom_toml = r#"
# Override codex and add custom agent
[[rules]]
agent = "codex"
enabled = true
quiescence_ms = 15000
working = ["busy-token"]
blocked = ["gate-token"]
done = ["done-token"]
idle = ["idle>"]

[[rules]]
agent = "mybot"
enabled = true
quiescence_ms = 10000
working = ["mybot-running"]
blocked = ["mybot-wait"]
done = ["mybot-ok"]
idle = ["mybot>"]
"#;
    fs::write(tmp.path().join(DEFAULT_SCREEN_RULES_FILENAME), custom_toml).expect("write override");
    let rules = ScreenRuleSet::load_with_user_override(tmp.path());
    assert!(rules.rule_for(Some("mybot")).is_some());

    let mut tracker = QuiescenceTracker::new();
    let r1 = evaluate_dual_track_status(
        &rules,
        &mut tracker,
        ScreenEvaluationInput {
            pane_key: "tmux:%7",
            agent_kind: Some("codex"),
            raw_screen: "busy-token step 1",
            now_ms: 1_000,
            fallback_status: "idle",
        },
    );
    assert_eq!(r1.status, "working");

    // Screen switches to idle prompt at t=2000 -> hold working until 15s quiescence elapses.
    let r2 = evaluate_dual_track_status(
        &rules,
        &mut tracker,
        ScreenEvaluationInput {
            pane_key: "tmux:%7",
            agent_kind: Some("codex"),
            raw_screen: "idle>",
            now_ms: 2_000,
            fallback_status: "idle",
        },
    );
    assert_eq!(r2.status, "working");
    assert_eq!(r2.matched_rule.as_deref(), Some("quiescence_hold"));

    let r3 = evaluate_dual_track_status(
        &rules,
        &mut tracker,
        ScreenEvaluationInput {
            pane_key: "tmux:%7",
            agent_kind: Some("codex"),
            raw_screen: "idle>",
            now_ms: 16_999,
            fallback_status: "idle",
        },
    );
    assert_eq!(r3.status, "working");

    let r4 = evaluate_dual_track_status(
        &rules,
        &mut tracker,
        ScreenEvaluationInput {
            pane_key: "tmux:%7",
            agent_kind: Some("codex"),
            raw_screen: "idle>",
            now_ms: 17_000,
            fallback_status: "idle",
        },
    );
    assert_eq!(r4.status, "done");
    assert_eq!(r4.confidence, KernelStatusConfidence::Heuristic);
    assert_eq!(r4.matched_rule.as_deref(), Some("quiescence_debounce"));
}

#[cfg(unix)]
#[tokio::test]
async fn rex_kernel_socket_rpc_and_cli_fallback_with_graph_edges() {
    let tmp = TempDirGuard::new("m2a_rex");
    let sock_path = tmp.path().join("rex.sock");
    let ledger = open_test_ledger(tmp.path(), "graph.db");

    // Spawn mock Unix socket JSON-RPC server for RexKernel.
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind mock rex socket");
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (read_half, mut write_half) = tokio::io::split(stream);
                let mut reader = BufReader::new(read_half);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                    let id = req.get("id").cloned().unwrap_or(json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "health" => json!({ "version": "rex-mock 1.0" }),
                        "sessions.list" => json!({
                            "sessions": [
                                { "id": "blk_1", "title": "alpha", "status": "working", "agent": "codex" }
                            ]
                        }),
                        "sessions.spawn" => {
                            let parent = req["params"]
                                .get("parent_session_id")
                                .cloned()
                                .unwrap_or(Value::Null);
                            json!({
                                "session": {
                                    "id": "blk_child",
                                    "title": "child",
                                    "status": "idle",
                                    "parent_session_id": parent
                                }
                            })
                        }
                        "sessions.send" => json!({ "ok": true }),
                        "sessions.read" => json!({ "text": "hello-from-rex-socket\n" }),
                        "sessions.kill" => json!({ "ok": true }),
                        _ => json!({}),
                    };
                    let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    let mut buf = serde_json::to_vec(&resp).expect("encode resp");
                    buf.push(b'\n');
                    if write_half.write_all(&buf).await.is_err() {
                        break;
                    }
                    let _ = write_half.flush().await;
                    line.clear();
                }
            });
        }
    });

    let rex = RexKernel::new(
        "dev_test",
        Some(sock_path.clone()),
        None,
        tmp.path().join("mmmuxd.sock"),
        Some(Arc::clone(&ledger)),
    );
    let health = rex.health_check().await.expect("rex health");
    assert!(health.available);
    assert_eq!(health.transport, "socket");

    let list = rex.list_sessions().await.expect("rex list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].session_id.as_str(), "rex:blk_1");
    assert_eq!(list[0].status_confidence, KernelStatusConfidence::Native);

    let parent_id = CanonicalSessionId::parse("rex:blk_1").expect("parse parent");
    let spawned = rex
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned()],
            cwd: None,
            parent_session_id: Some(parent_id.clone()),
            title: Some("child".to_owned()),
            agent_kind: Some("codex".to_owned()),
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .expect("rex spawn");
    assert_eq!(spawned.session_id.as_str(), "rex:blk_child");
    assert_eq!(spawned.parent_session_id.as_ref(), Some(&parent_id));

    rex.send_text(&spawned.session_id, "hi", true)
        .await
        .expect("rex send");
    let tail = rex
        .read_tail(&spawned.session_id, 20)
        .await
        .expect("rex read");
    assert!(tail.contains("hello-from-rex-socket"));
    rex.kill(&spawned.session_id, false)
        .await
        .expect("rex kill");

    // Verify SessionGraph persisted spawned_by edge in SQLite.
    {
        let g = ledger.lock().expect("lock ledger");
        let snap = g.graph_snapshot().expect("graph snapshot");
        assert!(
            snap.edges.iter().any(|e| {
                e.from_node_id == "rex:blk_1"
                    && e.to_node_id == "rex:blk_child"
                    && e.edge_kind == SessionEdgeKind::SpawnedBy
            }),
            "expected spawned_by edge, got {:?}",
            snap.edges
        );
    }

    server_task.abort();

    // Verify seamless CLI fallback when socket is absent.
    let mock_rex = tmp.path().join("mock_rex.sh");
    write_executable_script(
        &mock_rex,
        r#"#!/bin/sh
case "$1" in
  --version) echo "rex-cli-fallback 0.9" ;;
  ls) echo '[{"id":"cli_1","title":"fb","status":"idle"}]' ;;
  spawn) echo '{"id":"cli_2","title":"spawned","status":"working"}' ;;
  send) exit 0 ;;
  capture) echo "from-rex-cli" ;;
  kill) exit 0 ;;
  *) exit 1 ;;
esac
"#,
    );
    let rex_cli = RexKernel::new(
        "dev_test",
        Some(tmp.path().join("missing.sock")),
        Some(mock_rex.to_string_lossy().into_owned()),
        tmp.path().join("mmmuxd.sock"),
        None,
    );
    let h = rex_cli.health_check().await.expect("cli health");
    assert!(h.available);
    assert_eq!(h.transport, "cli");
    let cli_list = rex_cli.list_sessions().await.expect("cli list");
    assert_eq!(cli_list[0].session_id.as_str(), "rex:cli_1");
    let cli_spawn = rex_cli
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned()],
            cwd: None,
            parent_session_id: None,
            title: Some("spawned".to_owned()),
            agent_kind: None,
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .expect("cli spawn");
    assert_eq!(cli_spawn.session_id.as_str(), "rex:cli_2");
    assert_eq!(
        rex_cli
            .read_tail(&cli_spawn.session_id, 10)
            .await
            .expect("cli read")
            .trim(),
        "from-rex-cli"
    );
    rex_cli
        .send_text(&cli_spawn.session_id, "echo ok", true)
        .await
        .expect("cli send");
    rex_cli
        .kill(&cli_spawn.session_id, false)
        .await
        .expect("cli kill");
}

#[cfg(unix)]
#[tokio::test]
async fn tmux_control_mode_parser_and_mock_cli_fallback() {
    let tmp = TempDirGuard::new("m2a_tmux_mock");
    let ledger = open_test_ledger(tmp.path(), "tmux.db");

    // Verify pure -CC control-mode parser including octal-escaped OSC 7501.
    let ev = parse_tmux_control_line(r"%output %14 \033]7501;state=blocked;msg=allow\007\012")
        .expect("parse %output");
    match ev {
        TmuxControlEvent::Output {
            pane_id,
            osc_events,
            ..
        } => {
            assert_eq!(pane_id, "%14");
            assert_eq!(osc_events.len(), 1);
            assert_eq!(osc_events[0].status, "blocked");
            assert_eq!(osc_events[0].summary.as_deref(), Some("allow"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(
        parse_tmux_control_line("%window-add @2"),
        Some(TmuxControlEvent::WindowAdd {
            window_id: "@2".to_owned()
        })
    );
    assert_eq!(
        parse_tmux_control_line("%window-close @2"),
        Some(TmuxControlEvent::WindowClose {
            window_id: "@2".to_owned()
        })
    );
    assert_eq!(
        parse_tmux_control_line("%window-renamed @2 work"),
        Some(TmuxControlEvent::WindowRenamed {
            window_id: "@2".to_owned(),
            name: "work".to_owned()
        })
    );
    assert_eq!(
        parse_tmux_control_line("%session-changed $1 main"),
        Some(TmuxControlEvent::SessionChanged {
            session_id: "$1".to_owned(),
            name: "main".to_owned()
        })
    );
    assert_eq!(
        parse_tmux_control_line("%sessions-changed"),
        Some(TmuxControlEvent::SessionsChanged)
    );
    assert_eq!(
        parse_tmux_control_line("%exit"),
        Some(TmuxControlEvent::Exit { reason: None })
    );

    // Mock tmux CLI verifying allow-passthrough, new-session, list-panes, send-keys, capture-pane, kill-pane.
    let log_file = tmp.path().join("tmux.log");
    let mock_tmux = tmp.path().join("mock_tmux.sh");
    write_executable_script(
        &mock_tmux,
        &format!(
            r#"#!/bin/sh
echo "$@" >> "{}"
case "$1" in
  -V) echo "tmux 3.6b" ;;
  set-option) exit 0 ;;
  set-environment) exit 0 ;;
  new-session) echo "%42" ;;
  list-panes) printf "%%42\twork\t0\t/tmp\tcodex\t0\tmy-codex\n" ;;
  capture-pane) printf "⠋ Thinking...\n" ;;
  send-keys) exit 0 ;;
  kill-pane) exit 0 ;;
  *) exit 0 ;;
esac
"#,
            log_file.display()
        ),
    );
    let tmux = TmuxControlKernel::with_server_and_rules(
        "dev_test",
        Some(mock_tmux.to_string_lossy().into_owned()),
        None,
        tmp.path().join("mmmuxd.sock"),
        Arc::new(ScreenRuleSet::builtin()),
        Some(Arc::clone(&ledger)),
    );
    let mut rx = tmux.subscribe_events().await.expect("subscribe");
    let ingested = tmux.ingest_control_line(
        r"%output %14 \033]7501;state=blocked;msg=confirm\007",
        5_000,
    );
    assert!(matches!(ingested, Some(TmuxControlEvent::Output { .. })));
    let k_ev = rx.recv().await.expect("kernel event");
    match k_ev {
        KernelEvent::SessionStatusChanged {
            session_id,
            status,
            status_confidence,
            ..
        } => {
            assert_eq!(session_id.as_str(), "tmux:%14");
            assert_eq!(status, "blocked");
            assert_eq!(status_confidence, KernelStatusConfidence::Native);
        }
        other => panic!("unexpected kernel event: {other:?}"),
    }

    let spawned = tmux
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned()],
            cwd: None,
            parent_session_id: None,
            title: Some("work".to_owned()),
            agent_kind: Some("codex".to_owned()),
            cols: 80,
            rows: 24,
            extra_env: BTreeMap::new(),
        })
        .await
        .expect("tmux spawn");
    assert_eq!(spawned.session_id.as_str(), "tmux:%42");
    let panes = tmux.list_sessions().await.expect("tmux list");
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].exec_status, "working");
    assert_eq!(
        panes[0].status_confidence,
        KernelStatusConfidence::Heuristic
    );

    tmux.send_text(&spawned.session_id, "echo hi", true)
        .await
        .expect("tmux send");
    let tail = tmux.read_tail(&spawned.session_id, 10).await.expect("tail");
    assert!(tail.contains("Thinking"));
    tmux.kill(&spawned.session_id, false)
        .await
        .expect("tmux kill");

    let recorded = fs::read_to_string(&log_file).expect("read tmux log");
    assert!(recorded.contains("allow-passthrough on"));
    assert!(recorded.contains("new-session"));
    assert!(recorded.contains("list-panes"));
    assert!(recorded.contains("send-keys -t %42 -l -- echo hi"));
    assert!(recorded.contains("kill-pane -t %42"));
}

#[cfg(unix)]
#[tokio::test]
async fn registry_four_tier_priority_and_multi_kernel_coexistence() {
    let tmp = TempDirGuard::new("m2a_registry");
    let mk_mock = |name: &str, body: &str| {
        let p = tmp.path().join(name);
        write_executable_script(&p, body);
        p.to_string_lossy().into_owned()
    };

    let hc_bin = mk_mock(
        "mock_hc.sh",
        r#"#!/bin/sh
case "$1" in
  ls) echo '{"terminals":[{"address":"t1","status":"idle","name":"hc-pane"}]}' ;;
  run) echo '{"terminal":{"address":"t_new","status":"idle"}}' ;;
  *) exit 0 ;;
esac
"#,
    );
    let rex_bin = mk_mock(
        "mock_rex.sh",
        r#"#!/bin/sh
case "$1" in
  --version) echo "rex 1.0" ;;
  ls) echo '[{"id":"r1","status":"idle","title":"rex-pane"}]' ;;
  spawn) echo '{"id":"r_new","status":"idle"}' ;;
  *) exit 0 ;;
esac
"#,
    );
    let tmux_bin = mk_mock(
        "mock_tmux.sh",
        r#"#!/bin/sh
case "$1" in
  -V) echo "tmux 3.6b" ;;
  list-panes) printf "%%9\twork\t0\t/tmp\tsh\t0\ttmux-pane\n" ;;
  new-session) echo "%99" ;;
  capture-pane) printf "$\n" ;;
  *) exit 0 ;;
esac
"#,
    );

    let reg = SessionKernelRegistry::new(
        "dev_reg",
        tmp.path().join("mmmuxd.sock"),
        tmp.path().join("pty-tmp"),
        Some(tmp.path().join("no_hc.sock")),
        Some(hc_bin),
        None,
    );
    reg.reconfigure_rex(Some(tmp.path().join("no_rex.sock")), Some(rex_bin));
    reg.reconfigure_tmux(Some(tmux_bin), None);

    let req = || SpawnSessionRequest {
        command: vec!["/bin/sh".to_owned(), "-c".to_owned(), "sleep 5".to_owned()],
        cwd: None,
        parent_session_id: None,
        title: None,
        agent_kind: None,
        cols: 80,
        rows: 24,
        extra_env: BTreeMap::new(),
    };

    // All 4 kernels coexist in list_all_sessions().
    let mm_sess = reg
        .spawn(Some(KernelKind::MmNative), req())
        .await
        .expect("mm");
    let all = reg.list_all_sessions().await;
    assert!(all.iter().any(|s| s.session_id.as_str() == "hc:t1"));
    assert!(all.iter().any(|s| s.session_id.as_str() == "rex:r1"));
    assert!(all.iter().any(|s| s.session_id.as_str() == "tmux:%9"));
    assert!(all.iter().any(|s| s.session_id == mm_sess.session_id));

    // Priority 1: hc
    assert_eq!(
        reg.spawn(None, req()).await.unwrap().kernel,
        KernelKind::HerdrCore
    );
    // Priority 2: rex (when hc disabled)
    reg.reconfigure_herdr(
        Some(tmp.path().join("no_hc.sock")),
        Some(
            tmp.path()
                .join("missing_hc_bin")
                .to_string_lossy()
                .into_owned(),
        ),
    );
    assert_eq!(
        reg.spawn(None, req()).await.unwrap().kernel,
        KernelKind::Rex
    );
    // Priority 3: tmux (when hc & rex disabled)
    reg.reconfigure_rex(Some(tmp.path().join("no_rex.sock")), None);
    assert_eq!(
        reg.spawn(None, req()).await.unwrap().kernel,
        KernelKind::Tmux
    );
    // Priority 4: mm_native (when hc, rex, tmux disabled)
    reg.reconfigure_tmux(None, None);
    let fallback = reg.spawn(None, req()).await.unwrap();
    assert_eq!(fallback.kernel, KernelKind::MmNative);

    let _ = reg.kill(&mm_sess.session_id, true).await;
    let _ = reg.kill(&fallback.session_id, true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn real_tmux_non_mock_smoke_lifecycle() {
    let Some(tmux_bin) = discover_tmux_binary() else {
        eprintln!("SKIP real_tmux_non_mock_smoke_lifecycle: tmux not installed on this host");
        return;
    };

    struct TmuxServerGuard {
        bin: String,
        server: String,
    }
    impl Drop for TmuxServerGuard {
        fn drop(&mut self) {
            let _ = Command::new(&self.bin)
                .args(["-L", &self.server, "kill-server"])
                .output();
        }
    }

    let tmp = TempDirGuard::new("m2a_real_tmux");
    let server = format!("mmmux_m2a_smoke_{}", std::process::id());
    let _guard = TmuxServerGuard {
        bin: tmux_bin.clone(),
        server: server.clone(),
    };

    let kernel = TmuxControlKernel::with_server_and_rules(
        "dev_smoke",
        Some(tmux_bin.clone()),
        Some(server.clone()),
        tmp.path().join("mmmuxd.sock"),
        Arc::new(ScreenRuleSet::builtin()),
        None,
    );

    let health = kernel.health_check().await.expect("real tmux health");
    assert!(health.available, "health={health:?}");
    assert!(health.version.as_deref().unwrap_or("").contains("tmux"));

    let spawned = kernel
        .spawn(SpawnSessionRequest {
            command: vec!["/bin/sh".to_owned()],
            cwd: None,
            parent_session_id: None,
            title: Some("m2a-smoke".to_owned()),
            agent_kind: Some("shell".to_owned()),
            cols: 100,
            rows: 30,
            extra_env: BTreeMap::new(),
        })
        .await
        .expect("real tmux spawn");
    assert!(spawned.session_id.as_str().starts_with("tmux:%"));

    let listed = kernel.list_sessions().await.expect("real tmux list");
    assert!(
        listed.iter().any(|s| s.session_id == spawned.session_id),
        "spawned pane missing in {listed:?}"
    );

    // Attach persistent -CC control mode and verify live events stream.
    let cc_handle = kernel
        .start_control_mode(Some("m2a-smoke"))
        .expect("start tmux -CC");
    assert!(cc_handle.is_active());

    kernel
        .send_text(&spawned.session_id, "echo MMMUX_M2A_REAL_TMUX_OK", true)
        .await
        .expect("real tmux send_text");

    let mut observed = String::new();
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(tail) = kernel.read_tail(&spawned.session_id, 40).await {
            observed = tail;
            if observed.contains("MMMUX_M2A_REAL_TMUX_OK") {
                break;
            }
        }
    }
    assert!(
        observed.contains("MMMUX_M2A_REAL_TMUX_OK"),
        "real tmux tail missing marker: {observed:?}"
    );
    cc_handle.shutdown();

    kernel
        .kill(&spawned.session_id, false)
        .await
        .expect("real tmux kill");
    let after = kernel.list_sessions().await.expect("list after kill");
    assert!(
        !after.iter().any(|s| s.session_id == spawned.session_id),
        "pane still present after kill: {after:?}"
    );
    eprintln!(
        "REAL_TMUX_SMOKE_OK version={:?} sid={}",
        health.version, spawned.session_id
    );
}
