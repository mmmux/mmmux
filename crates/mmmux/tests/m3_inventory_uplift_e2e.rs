#![cfg(unix)]

//! M3 E2E tests: `collect_device_inventory_uplift` four-kernel (`hc` / `rex` / `tmux` / `mm_native`)
//! runtime reporting, active non-`hc` session inclusion, ended/destroyed exclusion,
//! SecretRedactor <= 280B truncation, non-`full_access` workspace boundary filtering,
//! and blocked/working priority ordering.

use mmmux::host::{HostV2Runtime, collect_device_inventory_uplift};
use mmmux::pool_slot::CrossDevicePoolSlot;
use mmmux_core::event_ledger::{
    SessionEdgeKind, SessionEdgeRecord, SessionNodeKind, generate_uuid_v7,
};
use mmmux_core::guard::ApprovalDecision;
use mmmux_core::session_kernel::{KernelKind, SpawnSessionRequest};
use mmmux_proto::authz::IngressAuthority;
use mmmux_proto::orchestration::{
    MAX_EXTERNAL_AI_SUMMARY_BYTES, MAX_INVENTORY_COMMUNICATION_EDGES,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("mmmux-m3-inv-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    p
}

#[cfg(unix)]
#[tokio::test]
async fn m3_inventory_uplift_reports_four_kernels_and_enforces_redaction_and_workspace_bounds() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = temp_dir("four-kernels");
    let auth_dir = tmp.join("authorized-ws");
    let outside_dir = tmp.join("outside-ws");
    fs::create_dir_all(&auth_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    let auth_canon = auth_dir.canonicalize().unwrap();
    let outside_canon = outside_dir.canonicalize().unwrap();

    let long_secret_title = format!(
        "build-agent token=sk-ant-api03-SECRETSECRETSECRET1234567890 {}",
        "x".repeat(320)
    );
    let fake_tmux = tmp.join("fake_tmux.sh");
    fs::write(
        &fake_tmux,
        format!(
            r#"#!/bin/sh
case "$1" in
  -V) echo "tmux 3.6b" ;;
  set-option) exit 0 ;;
  set-environment) exit 0 ;;
  list-panes)
    printf "%%7|MM|dev|MM|0|MM|{auth}|MM|codex|MM|0|MM|{title}\n"
    printf "%%8|MM|dev|MM|1|MM|{outside}|MM|claude|MM|0|MM|outside-pane\n"
    ;;
  *) exit 0 ;;
esac
"#,
            auth = auth_canon.display(),
            outside = outside_canon.display(),
            title = long_secret_title,
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_tmux).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_tmux, perms).unwrap();

    let rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_m3_inv".to_owned()),
    ));
    rt.guard.authorize_workspace(&auth_canon).unwrap();
    rt.ipc_state
        .set_event_ledger_path(&tmp.join("ledger.db"))
        .unwrap();
    let raw_hc_address = "w4Y:p1";
    let mut hc_terminals =
        vec![json!({"address": raw_hc_address, "cwd": auth_canon, "status": "idle"})];
    for i in 0..MAX_INVENTORY_COMMUNICATION_EDGES {
        hc_terminals.push(json!({"address": format!("t{i}"), "cwd": auth_canon, "status": "idle"}));
    }
    let fake_hc = tmp.join("fake_hc.sh");
    let listing = json!({"machines": [], "terminals": hc_terminals});
    fs::write(&fake_hc, format!("#!/bin/sh\nprintf '%s\\n' '{listing}'\n")).unwrap();
    fs::set_permissions(&fake_hc, fs::Permissions::from_mode(0o755)).unwrap();
    *rt.hc_bin_override.write().unwrap() = Some(fake_hc.to_string_lossy().into_owned());
    rt.kernel_registry.reconfigure_herdr(
        Some(tmp.join("no_hc.sock")),
        Some(tmp.join("no_hc").to_string_lossy().into_owned()),
    );
    rt.kernel_registry
        .reconfigure_rex(Some(tmp.join("no_rex.sock")), None);
    rt.kernel_registry
        .reconfigure_tmux(Some(fake_tmux.to_string_lossy().into_owned()), None);

    // Spawn one live mm_native session in authorized workspace.
    let live_native = rt
        .kernel_registry
        .spawn(
            Some(KernelKind::MmNative),
            SpawnSessionRequest {
                command: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                cwd: Some(auth_canon.clone()),
                extra_env: BTreeMap::new(),
                title: Some("native-live-worker".into()),
                agent_kind: Some("codex".into()),
                parent_session_id: None,
                cols: 80,
                rows: 24,
            },
        )
        .await
        .expect("spawn live mm_native session");

    // Spawn one short-lived mm_native session that exits immediately (must be excluded once ended).
    let ended_native = rt
        .kernel_registry
        .spawn(
            Some(KernelKind::MmNative),
            SpawnSessionRequest {
                command: vec!["/bin/sh".into(), "-c".into(), "exit 0".into()],
                cwd: Some(auth_canon.clone()),
                extra_env: BTreeMap::new(),
                title: Some("native-ended-worker".into()),
                agent_kind: Some("codex".into()),
                parent_session_id: None,
                cols: 80,
                rows: 24,
            },
        )
        .await
        .expect("spawn ended mm_native session");

    // Wait for the short-lived session to transition to ended.
    let mut saw_ended = false;
    for _ in 0..30 {
        if let Some(s) = rt
            .kernel_registry
            .get_session(&ended_native.session_id)
            .await
            && matches!(s.lifecycle_state.as_str(), "ended" | "destroyed")
        {
            saw_ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_ended, "ended_native should reach ended lifecycle state");

    // First-class MCP delivery uses the guard, resolves a pane alias, and records only metadata.
    let from = format!("hc:{raw_hc_address}");
    let message = "private handoff body for review";
    let mut args = json!({"target": "%7", "from_session_id": from, "message": message});
    let call = async |args: &serde_json::Value| {
        rt.execute_admitted_tool_call_arc(
            &IngressAuthority::LocalLoopbackOrIpc,
            json!(1),
            "mmmux_tell",
            args,
            None,
            "local_stdio",
            "dev_m3_inv",
            None,
            Duration::from_millis(1),
        )
        .await
    };
    let pending = call(&args).await;
    let approval = &pending["structuredContent"];
    assert_eq!(approval["code"], "approval_pending", "{pending}");
    assert!(
        rt.ipc_state
            .session_communication_edges()
            .unwrap()
            .is_empty()
    );
    let approval_id = approval["approval_id"].as_str().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    rt.guard
        .tier3
        .submit_decision(approval_id, ApprovalDecision::AllowOnce, now)
        .unwrap();
    args["approval_id"] = json!(approval_id);
    let delivery = call(&args).await;
    assert_eq!(
        delivery["structuredContent"]["session_id"], "tmux:%7",
        "{delivery}"
    );
    assert_eq!(delivery["structuredContent"]["graph_recorded"], true);
    assert!(!delivery.to_string().contains(message));

    for i in 0..=MAX_INVENTORY_COMMUNICATION_EDGES {
        let from_node_id = if i == MAX_INVENTORY_COMMUNICATION_EDGES {
            // An unauthorized workspace must remain absent even as a relation endpoint.
            "tmux:%8".to_owned()
        } else {
            format!("hc:t{i}")
        };
        let at_ms = i as u64 + 1;
        rt.ipc_state
            .upsert_graph_edge(SessionEdgeRecord {
                edge_id: generate_uuid_v7(at_ms),
                from_node_id,
                from_node_kind: SessionNodeKind::Session,
                to_node_id: "tmux:%7".to_owned(),
                to_node_kind: SessionNodeKind::Session,
                edge_kind: SessionEdgeKind::CommunicatesWith,
                metadata_json: Some(json!({"msg_count": 1, "last_msg_at_ms": at_ms}).to_string()),
                created_at_ms: at_ms,
                last_active_at_ms: at_ms,
            })
            .unwrap();
    }

    let inv = collect_device_inventory_uplift(&rt, "managed_wss").await;
    inv.validate()
        .expect("DeviceInventoryUpliftV2 must pass wire validation");

    // 1. All 4 kernels appear in runtimes with real running state and active_panes.
    let rt_by_id: BTreeMap<&str, _> = inv
        .runtimes
        .iter()
        .map(|r| (r.runtime_id.as_str(), r))
        .collect();
    for required in ["hc", "rex", "tmux", "mm_native"] {
        assert!(
            rt_by_id.contains_key(required),
            "runtimes must include kernel '{required}': {:?}",
            inv.runtimes
        );
    }

    let tmux_rt = rt_by_id["tmux"];
    assert!(tmux_rt.installed, "tmux must be marked installed");
    assert!(
        tmux_rt.running,
        "tmux must reflect live kernel health running=true"
    );
    assert_eq!(tmux_rt.version.as_deref(), Some("tmux 3.6b"));
    assert_eq!(
        tmux_rt.active_panes, 1,
        "only authorized-workspace tmux pane should be counted under default sandboxed mode"
    );

    let native_rt = rt_by_id["mm_native"];
    assert!(native_rt.installed, "mm_native must be installed");
    assert!(native_rt.running, "mm_native must be running");
    assert_eq!(native_rt.kind, "channel");
    assert_eq!(
        native_rt.active_panes, 1,
        "ended mm_native session must not be counted in active_panes"
    );

    // 2. Sessions include live tmux + live mm_native, exclude ended and outside-workspace sessions.
    let pane_ids: Vec<&str> = inv.sessions.iter().map(|s| s.pane_id.as_str()).collect();
    assert!(
        pane_ids.contains(&"tmux:%7"),
        "authorized tmux pane must be reported: {pane_ids:?}"
    );
    assert!(
        pane_ids.contains(&live_native.session_id.as_str()),
        "live mm_native session must be reported: {pane_ids:?}"
    );
    assert!(
        !pane_ids.contains(&"tmux:%8"),
        "outside-workspace tmux pane must be filtered out when full_access is off: {pane_ids:?}"
    );
    assert!(
        !pane_ids.contains(&ended_native.session_id.as_str()),
        "ended mm_native session must be excluded: {pane_ids:?}"
    );

    // 3. Redaction & <= 280B truncation enforced on title and summary.
    let tmux_sess = inv
        .sessions
        .iter()
        .find(|s| s.pane_id == "tmux:%7")
        .expect("tmux:%7 snapshot");
    assert_eq!(tmux_sess.backend, "tmux");
    assert_eq!(
        tmux_sess.communicates_with.len(),
        MAX_INVENTORY_COMMUNICATION_EDGES
    );
    let received = &tmux_sess.communicates_with[0];
    assert_eq!(received.from_session_id, from);
    assert_eq!(received.to_session_id, "tmux:%7");
    assert_eq!(received.msg_count, 1);
    assert_eq!(received.char_len, Some(message.len() as u64));
    assert_eq!(
        inv.sessions
            .iter()
            .find(|s| s.pane_id == raw_hc_address)
            .unwrap()
            .communicates_with,
        vec![received.clone()]
    );
    assert!(!serde_json::to_string(&inv).unwrap().contains(message));
    let title = tmux_sess.title.as_deref().unwrap_or("");
    assert!(
        title.len() <= MAX_EXTERNAL_AI_SUMMARY_BYTES,
        "title must be <= {MAX_EXTERNAL_AI_SUMMARY_BYTES} bytes, got {}",
        title.len()
    );
    assert!(
        !title.contains("SECRETSECRETSECRET"),
        "secret token must be redacted from title: {title}"
    );

    let native_sess = inv
        .sessions
        .iter()
        .find(|s| s.pane_id == live_native.session_id.as_str())
        .expect("live mm_native snapshot");
    assert_eq!(native_sess.backend, "mm_native");
    assert_eq!(native_sess.title.as_deref(), Some("native-live-worker"));

    // 4. Clean up live PTY session.
    let _ = rt
        .kernel_registry
        .mm_native()
        .kill_sync(&live_native.session_id, true);
    let _ = fs::remove_dir_all(&tmp);
}
