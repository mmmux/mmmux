//! M5c end-to-end verification:
//! 1. Ed25519 mutually-authenticated LAN Direct TCP RPC between two peers:
//!    - Unsigned/unknown callers rejected (`direct_auth_failed`)
//!    - Signed `mesh.ping` measures real low RTT
//!    - `ResidentDirectMeshPool` with `build_live_mesh_dispatcher` dispatches
//!      `mmmux_inspect(computer="macbookair")` over live LAN Direct TCP and
//!      returns the peer's real structured response.
//! 2. Resident `mmmuxd.sock` `"mesh.observability"` IPC returns non-empty live
//!    peer diagnostics (instead of an empty local probe).

#![cfg(unix)]

use ed25519_dalek::SigningKey;
use mmmux::direct_mesh_pool::{
    PeerDirectoryEntry, SignedDirectMeshRequest, TransportPriorityTier, build_live_mesh_dispatcher,
    format_mesh_observability_json, probe_peer_direct_rtt_signed, send_signed_direct_tcp_rpc,
    verify_direct_mesh_request,
};
use mmmux::host::HostV2Runtime;
use mmmux::pool_slot::{CrossDevicePoolSlot, PoolRpcPort};
use mmmux_core::ipc::{IpcClient, IpcServer};
use mmmux_core::p2p_mesh::PeerKeyring;
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[tokio::test]
async fn live_ed25519_lan_direct_rpc_mesh_observability_and_auth_fail_closed() {
    let key_a = SigningKey::from_bytes(&[11u8; 32]);
    let key_rogue = SigningKey::from_bytes(&[99u8; 32]);

    let mut kr_b = PeerKeyring::default();
    kr_b.pin_peer("dev_yitaidiannao", key_a.verifying_key())
        .unwrap();
    let kr_b = Arc::new(RwLock::new(kr_b));

    let rt_b = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_macbookair".to_owned()),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = listener.local_addr().unwrap().port();

    let srv = tokio::spawn({
        let kr = Arc::clone(&kr_b);
        let rt = Arc::clone(&rt_b);
        async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let kr = Arc::clone(&kr);
                let rt = Arc::clone(&rt);
                tokio::spawn(async move {
                    let (rh, mut wh) = tokio::io::split(stream);
                    let mut reader = BufReader::new(rh);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: SignedDirectMeshRequest = match serde_json::from_str(line.trim()) {
                        Ok(v) => v,
                        Err(_) => return,
                    };
                    let ok = kr.read().unwrap().key_for(&req.caller_device_id).is_some()
                        && verify_direct_mesh_request(&req, "dev_macbookair", &kr.read().unwrap())
                            .is_ok();
                    if !ok {
                        let _ = wh
                            .write_all(
                                b"{\"ok\":false,\"delivery_state\":\"not_delivered\",\"code\":\"direct_auth_failed\",\"message\":\"rejected\"}\n",
                            )
                            .await;
                        return;
                    }
                    if req.rpc.get("method").and_then(Value::as_str) == Some("mesh.ping") {
                        let _ = wh
                            .write_all(b"{\"ok\":true,\"result\":{\"pong\":true}}\n")
                            .await;
                        return;
                    }
                    let inner = mmmux::mcp_stdio::handle_jsonrpc_request_with_caller(
                        &rt,
                        "dev_macbookair",
                        Some(mmmux_core::consumer_facade::ToolProfile::Pro18),
                        "peer_direct:dev_yitaidiannao",
                        req.rpc,
                    )
                    .await
                    .unwrap();
                    let resp = json!({ "ok": true, "result": inner["result"] });
                    let _ = wh.write_all(format!("{resp}\n").as_bytes()).await;
                    let _ = wh.flush().await;
                });
            }
        }
    });

    // 1. Rogue/unknown peer is rejected fail-closed with `direct_auth_failed`.
    let peer_addr = format!("127.0.0.1:{port_b}").parse().unwrap();
    let rogue_err = tokio::task::spawn_blocking({
        let kr = key_rogue.clone();
        move || {
            send_signed_direct_tcp_rpc(
                peer_addr,
                "dev_rogue",
                &kr,
                "dev_macbookair",
                json!({"jsonrpc":"2.0","id":1,"method":"mesh.ping","params":{}}),
                Duration::from_millis(500),
                Duration::from_secs(2),
            )
        }
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(rogue_err.code, "direct_auth_failed");

    // 2. Peer A wires live dispatcher, probes RTT, and dispatches `mmmux_inspect` over LAN Direct.
    let rt_a = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_yitaidiannao".to_owned()),
    ));
    rt_a.install_resident_direct_mesh_pool();
    rt_a.direct_mesh_pool
        .set_dispatcher(Some(build_live_mesh_dispatcher(
            "dev_yitaidiannao".to_owned(),
            key_a.clone(),
            None,
        )));
    let peer_b = PeerDirectoryEntry {
        device_id: "dev_macbookair".to_owned(),
        device_name: "macbookair".to_owned(),
        os_platform: "macos-aarch64".to_owned(),
        pubkey_ed25519: String::new(),
        online: true,
        enrollment_mode: "direct_enrolled".to_owned(),
        lan_addrs: vec![peer_addr],
        tailnet_ipv4: None,
        tailnet_port: None,
        udp_p2p_addr: None,
    };
    rt_a.direct_mesh_pool
        .update_peer_directory(vec![peer_b.clone()]);

    let (tier, rtt_ms) = tokio::task::spawn_blocking({
        let pb = peer_b.clone();
        let ka = key_a.clone();
        move || probe_peer_direct_rtt_signed(&pb, "dev_yitaidiannao", &ka)
    })
    .await
    .unwrap()
    .expect("signed LAN ping must succeed");
    assert_eq!(tier, TransportPriorityTier::P2LanDirect);
    assert!(
        rtt_ms < 200,
        "local loopback RTT should be low, got {rtt_ms}ms"
    );
    rt_a.direct_mesh_pool
        .record_rtt_sample("dev_macbookair", tier, rtt_ms, true);

    let outcome = tokio::task::spawn_blocking({
        let pool = Arc::clone(&rt_a.direct_mesh_pool);
        move || {
            pool.dispatch_rpc(
                "macbookair",
                &json!({ "name": "mmmux_inspect", "arguments": { "local_only": true } }),
                &json!(7),
            )
        }
    })
    .await
    .unwrap()
    .expect("live LAN Direct mmmux_inspect must succeed");
    assert_ne!(outcome.response["isError"], json!(true));
    assert!(outcome.response.get("structuredContent").is_some());

    // 3. Resident `mmmuxd.sock` IPC `"mesh.observability"` exposes real peer route & RTT.
    let pool_obs = Arc::clone(&rt_a.direct_mesh_pool);
    rt_a.ipc_state
        .set_mesh_observability_provider(Some(Arc::new(move || {
            format_mesh_observability_json(&pool_obs)
        })));
    let dir = std::env::temp_dir().join(format!("mm-m5c-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let sock = dir.join("mmmuxd.sock");
    let server = IpcServer::bind_unix(&sock, Arc::clone(&rt_a.ipc_state))
        .await
        .unwrap();
    let ipc_handle = server.spawn();

    let mut client = IpcClient::connect_unix(&sock).await.unwrap();
    let obs = client.call("mesh.observability", json!({})).await.unwrap();
    let peers = obs["peers"].as_array().unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0]["device_name"], json!("macbookair"));
    assert_eq!(
        peers[0]["peer_mesh_path"],
        json!("p1_established_healthy_direct")
    );
    assert!(peers[0]["rtt_ms"].as_u64().is_some());

    ipc_handle.shutdown().await;
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
