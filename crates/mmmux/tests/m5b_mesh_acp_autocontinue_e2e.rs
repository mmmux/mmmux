//! M5b end-to-end verification:
//! 1. `HostV2Runtime` automatically wires `ResidentDirectMeshPool` into `pool_slot`
//!    (eliminating the empty `CrossDevicePoolSlot`).
//! 2. `/supervisor` local `Auto-Continue` / `Queued Follow-ups`:
//!    - Auto-dispatches queued follow-up on `working -> done`
//!    - Immediately halts on `blocked` / `failed`
//!    - Immediately halts when Kill Switch is engaged
//! 3. Dual-path observability (`cloud_ingress_path` vs `peer_mesh_path`) & 6-tier priority.

#![cfg(unix)]

use mmmux::direct_mesh_pool::{
    PeerDirectoryEntry, TransportPriorityTier, format_mesh_observability_json,
};
use mmmux::host::HostV2Runtime;
use mmmux::pool_slot::CrossDevicePoolSlot;
use mmmux_core::session_kernel::{KernelKind, SpawnSessionRequest};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Arc;

#[tokio::test]
async fn supervisor_auto_continue_dispatches_on_done_and_halts_on_blocked_or_kill_switch() {
    let slot: CrossDevicePoolSlot = CrossDevicePoolSlot::default();
    let rt = Arc::new(HostV2Runtime::new(
        slot.clone(),
        Some("dev_m5b_supervisor".to_owned()),
    ));
    rt.install_resident_direct_mesh_pool();
    // Verify `CrossDevicePoolSlot` is populated when wired in production serve startup.
    assert!(
        slot.read().unwrap().is_some(),
        "HostV2Runtime must inject ResidentDirectMeshPool into CrossDevicePoolSlot"
    );

    let tmp_dir = std::env::temp_dir().join(format!("mm-m5b-ac-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    rt.kernel_registry
        .mm_native()
        .set_tmp_root(tmp_dir.join("native-tmp"));

    let snap = rt
        .kernel_registry
        .spawn(
            Some(KernelKind::MmNative),
            SpawnSessionRequest {
                command: vec!["/bin/sh".to_owned()],
                cwd: None,
                parent_session_id: None,
                title: Some("auto-continue-worker".to_owned()),
                agent_kind: Some("shell".to_owned()),
                cols: 80,
                rows: 24,
                extra_env: BTreeMap::new(),
            },
        )
        .await
        .unwrap();
    let sid = snap.session_id.as_str().to_owned();

    // Enable auto-continue and enqueue two follow-ups.
    rt.supervisor_auto_continue
        .lock()
        .unwrap()
        .insert(sid.clone(), true);
    rt.enqueue_supervisor_followup(&sid, "echo FOLLOWUP_ONE".to_owned());
    rt.enqueue_supervisor_followup(&sid, "echo FOLLOWUP_TWO".to_owned());

    // 1. `working -> done` automatically dispatches FOLLOWUP_ONE.
    let r1 = rt
        .process_auto_continue_on_transition(&sid, "working", "done")
        .await;
    assert_eq!(r1, "dispatched_queued_followup");

    // 2. `working -> blocked` immediately halts without popping FOLLOWUP_TWO.
    let r2 = rt
        .process_auto_continue_on_transition(&sid, "working", "blocked")
        .await;
    assert_eq!(r2, "stopped_by_blocked_or_failed");
    assert_eq!(
        rt.supervisor_queued_followups
            .lock()
            .unwrap()
            .get(&sid)
            .map(|q| q.len()),
        Some(1)
    );

    // 3. Kill Switch engaged immediately halts even on `working -> done`.
    rt.guard.kill_switch.engage();
    let r3 = rt
        .process_auto_continue_on_transition(&sid, "working", "done")
        .await;
    assert_eq!(r3, "stopped_by_kill_switch");
    assert_eq!(
        rt.supervisor_queued_followups
            .lock()
            .unwrap()
            .get(&sid)
            .map(|q| q.len()),
        Some(1)
    );

    let _ = rt.kernel_registry.kill(&snap.session_id, true).await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn dual_path_observability_separates_cloud_ingress_and_peer_mesh_path() {
    let rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_yitaidiannao".to_owned()),
    ));
    rt.direct_mesh_pool
        .update_peer_directory(vec![PeerDirectoryEntry {
            device_id: "dev_macbookair".to_owned(),
            device_name: "macbookair".to_owned(),
            os_platform: "darwin-arm64".to_owned(),
            pubkey_ed25519: "pk_test".to_owned(),
            online: true,
            enrollment_mode: "direct_enrolled".to_owned(),
            lan_addrs: vec!["192.168.31.108:4433".parse().unwrap()],
            tailnet_ipv4: Some(Ipv4Addr::new(100, 100, 1, 2)),
            tailnet_port: Some(4433),
            udp_p2p_addr: Some("192.168.31.108:5511".parse().unwrap()),
        }]);
    rt.direct_mesh_pool.record_rtt_sample(
        "dev_macbookair",
        TransportPriorityTier::P2LanDirect,
        2,
        true,
    );

    let obs = format_mesh_observability_json(&rt.direct_mesh_pool);
    assert_eq!(obs["cloud_ingress_path"], "wss_relay");
    assert_eq!(obs["priority_ladder"].as_array().unwrap().len(), 6);
    let peer = &obs["peers"][0];
    assert_eq!(peer["device_name"], "macbookair");
    assert_eq!(peer["cloud_ingress_path"], "wss_relay");
    assert_eq!(peer["peer_mesh_path"], "p1_established_healthy_direct");
    assert_eq!(peer["enrollment_mode"], "direct_enrolled");
}
