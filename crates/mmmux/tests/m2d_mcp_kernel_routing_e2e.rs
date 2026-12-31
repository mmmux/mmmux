#![cfg(unix)]

//! M2d E2E tests: zero-`hc` MCP routing across `tmux` and `mm_native`,
//! `controlled_by` SessionGraph edges without prompt plaintext, multi-kernel
//! `task_events` / `task_wait`, and exited session `done`/`failed` convergence
//! with default `include_ended = false` filtering.

use mmmux::host::{
    HostV2Runtime, execute_local_sandboxed_mcp_tool_with_proof, refresh_kernel_transitions,
};
use mmmux::pool_slot::CrossDevicePoolSlot;
use mmmux_core::event_ledger::{SessionEdgeKind, SqliteEventLedger};
use mmmux_core::session_kernel::{KernelKind, SpawnSessionRequest};
use mmmux_proto::orchestration::{TaskChannelKind, TaskExecutionStatus};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("mmmux-m2d-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    p
}

#[cfg(unix)]
#[tokio::test]
async fn m2d_zero_hc_mcp_prompt_read_controlled_by_and_exit_convergence() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = temp_dir("e2e");
    let db_path = tmp.join("events.db");
    let ledger = SqliteEventLedger::open(&db_path).expect("open sqlite ledger");
    let ledger_arc = Arc::new(std::sync::Mutex::new(ledger));

    // Configure mock tmux only (zero hc binary, zero hc socket).
    let fake_tmux = tmp.join("fake_tmux.sh");
    fs::write(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  -V) echo "tmux 3.6b" ;;
  set-option) exit 0 ;;
  set-environment) exit 0 ;;
  list-panes) printf "%%7|MM|dev|MM|0|MM|/tmp|MM|codex|MM|0|MM|tmux-agent\n" ;;
  send-keys) exit 0 ;;
  capture-pane) printf "TMUX_TAIL_OUTPUT_OK\n" ;;
  *) exit 0 ;;
esac
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_tmux).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_tmux, perms).unwrap();

    let rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_m2d".to_owned()),
    ));
    let auth_dir = tmp.join("ws");
    fs::create_dir_all(&auth_dir).unwrap();
    let auth_canon = auth_dir.canonicalize().unwrap();
    rt.guard.authorize_workspace(&auth_canon).unwrap();
    rt.ipc_state.set_event_ledger_path(&db_path).unwrap();
    rt.kernel_registry.set_ledger(Some(Arc::clone(&ledger_arc)));
    rt.ipc_state
        .set_session_registry(Some(Arc::clone(&rt.kernel_registry)));
    rt.kernel_registry.reconfigure_herdr(
        Some(tmp.join("no_hc.sock")),
        Some(tmp.join("no_hc").to_string_lossy().into_owned()),
    );
    rt.kernel_registry
        .reconfigure_rex(Some(tmp.join("no_rex.sock")), None);
    rt.kernel_registry
        .reconfigure_tmux(Some(fake_tmux.to_string_lossy().into_owned()), None);

    let (_tx, cancel_rx) = watch::channel(false);

    // 1. MCP mmmux_prompt routes to explicit tmux:%7 without any hc binary.
    let secret_prompt = "DO_NOT_LEAK_PROMPT_SECRET_CANARY_987";
    let prompt_res = execute_local_sandboxed_mcp_tool_with_proof(
        json!({
            "id": 1,
            "params": {
                "name": "mmmux_prompt",
                "caller_principal": "pat_ci_bot",
                "arguments": {
                    "target": "tmux:%7",
                    "prompt": secret_prompt
                }
            }
        }),
        &rt,
        None,
        cancel_rx.clone(),
    )
    .await;
    assert_eq!(
        prompt_res["structuredContent"]["ok"], true,
        "res={prompt_res}"
    );
    assert_eq!(prompt_res["structuredContent"]["session_id"], "tmux:%7");
    assert_eq!(prompt_res["structuredContent"]["kernel"], "tmux");

    // 2. MCP mmmux_call(mmmux.terminals.read) reads tmux:%7 tail without hc.
    let read_res = execute_local_sandboxed_mcp_tool_with_proof(
        json!({
            "id": 2,
            "params": {
                "name": "mmmux_call",
                "caller_principal": "pat_ci_bot",
                "arguments": {
                    "method": "mmmux.terminals.read",
                    "params": { "terminal": "tmux:%7", "lines": 20 }
                }
            }
        }),
        &rt,
        None,
        cancel_rx.clone(),
    )
    .await;
    assert!(
        read_res["structuredContent"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("TMUX_TAIL_OUTPUT_OK"),
        "read={read_res}"
    );

    // 3. Spawn two short mm_native sessions (exit 0 -> done, exit 3 -> failed).
    let ok_snap = rt
        .kernel_registry
        .spawn(
            Some(KernelKind::MmNative),
            SpawnSessionRequest {
                command: vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    "echo OK_DONE; exit 0".to_owned(),
                ],
                cwd: Some(auth_canon.clone()),
                parent_session_id: None,
                title: Some("ok-job".to_owned()),
                agent_kind: None,
                cols: 80,
                rows: 24,
                extra_env: BTreeMap::new(),
            },
        )
        .await
        .expect("spawn ok mm_native");
    let fail_snap = rt
        .kernel_registry
        .spawn(
            Some(KernelKind::MmNative),
            SpawnSessionRequest {
                command: vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    "echo BOOM; exit 3".to_owned(),
                ],
                cwd: Some(auth_canon.clone()),
                parent_session_id: None,
                title: Some("fail-job".to_owned()),
                agent_kind: None,
                cols: 80,
                rows: 24,
                extra_env: BTreeMap::new(),
            },
        )
        .await
        .expect("spawn fail mm_native");

    // Wait for both short children to finish and converge.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let s_ok = rt.kernel_registry.get_session(&ok_snap.session_id).await;
        let s_fail = rt.kernel_registry.get_session(&fail_snap.session_id).await;
        let both_ended = s_ok.as_ref().is_some_and(|s| s.lifecycle_state == "ended")
            && s_fail
                .as_ref()
                .is_some_and(|s| s.lifecycle_state == "ended");
        if both_ended || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let ok_after = rt
        .kernel_registry
        .get_session(&ok_snap.session_id)
        .await
        .unwrap();
    let fail_after = rt
        .kernel_registry
        .get_session(&fail_snap.session_id)
        .await
        .unwrap();
    assert_eq!(ok_after.lifecycle_state, "ended");
    assert_eq!(ok_after.exec_status, "done");
    assert_eq!(fail_after.lifecycle_state, "ended");
    assert_eq!(fail_after.exec_status, "failed");

    // 4. Multi-kernel transition refresh publishes MmNative terminal events.
    refresh_kernel_transitions(&rt).await;
    let (_cur, _more, events) = rt.ipc_state.query_local_task_events(0, true, None, 100);
    assert!(
        events.iter().any(|e| {
            e.channel == TaskChannelKind::Tmux
                && e.task_id == "tmux:%7"
                && e.status == TaskExecutionStatus::Working
        }),
        "missing tmux Working event in {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e.channel == TaskChannelKind::MmNative
                && e.task_id == ok_snap.session_id.as_str()
                && e.status == TaskExecutionStatus::Done
        }),
        "missing mm_native Done event in {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e.channel == TaskChannelKind::MmNative
                && e.task_id == fail_snap.session_id.as_str()
                && e.status == TaskExecutionStatus::Failed
        }),
        "missing mm_native Failed event in {events:?}"
    );

    // 5. SessionGraph records controlled_by edge with zero prompt plaintext.
    let graph_default = rt
        .ipc_state
        .graph_snapshot_payload()
        .expect("graph default");
    let graph_all = rt
        .ipc_state
        .graph_snapshot_payload_with_options(true)
        .expect("graph all");
    let edges = graph_all["edges"].as_array().unwrap();
    let ctrl_edge = edges
        .iter()
        .find(|e| {
            e["from_node_id"] == "mcp:pat_ci_bot"
                && e["to_node_id"] == "tmux:%7"
                && e["edge_kind"] == serde_json::to_value(SessionEdgeKind::ControlledBy).unwrap()
        })
        .expect("controlled_by edge missing");
    assert!(
        !ctrl_edge
            .get("metadata_json")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains(secret_prompt)
    );
    // Ended mm_native nodes hidden in default graph.snapshot, visible with include_ended=true.
    let default_node_ids: Vec<&str> = graph_default["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["session_id"].as_str())
        .collect();
    let all_node_ids: Vec<&str> = graph_all["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["session_id"].as_str())
        .collect();
    assert!(!default_node_ids.contains(&ok_snap.session_id.as_str()));
    assert!(all_node_ids.contains(&ok_snap.session_id.as_str()));

    // 6. mmmux_inspect hides ended kernel_sessions by default; include_ended=true reveals them.
    let insp_default = execute_local_sandboxed_mcp_tool_with_proof(
        json!({ "id": 3, "params": { "name": "mmmux_inspect", "arguments": {} } }),
        &rt,
        None,
        cancel_rx.clone(),
    )
    .await;
    let ks_default: Vec<&str> = insp_default["structuredContent"]["kernel_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(ks_default.contains(&"tmux:%7"), "ks_default={ks_default:?}");
    assert!(!ks_default.contains(&ok_snap.session_id.as_str()));
    assert!(!ks_default.contains(&fail_snap.session_id.as_str()));

    let insp_all = execute_local_sandboxed_mcp_tool_with_proof(
        json!({ "id": 4, "params": { "name": "mmmux_inspect", "arguments": { "include_ended": true } } }),
        &rt,
        None,
        cancel_rx,
    )
    .await;
    let ks_all: Vec<&str> = insp_all["structuredContent"]["kernel_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(ks_all.contains(&ok_snap.session_id.as_str()));
    assert!(ks_all.contains(&fail_snap.session_id.as_str()));

    let _ = fs::remove_dir_all(&tmp);
}
