//! M5a end-to-end verification:
//! 1. Single-target `hc:<id>` fast path uses direct `default.sock` OpenRPC
//!    (`terminal.get`/`terminal.read`/`terminal.send`/`terminal.interrupt`)
//!    without ever invoking `terminal.list` / `hc ls`.
//! 2. Short-TTL list cache serves repeat `list` calls without re-hitting socket,
//!    and invalidates immediately on mutating `send`/`stop`/`spawn`.
//! 3. Resident `mmmuxd.sock` local-first MCP delegation (`mcp.jsonrpc`) shares
//!    `SessionGraph`, `MmNativeKernel`, and caller parent-session ancestry.
//! 4. `mmmux_spawn` / `mmmux_stop` persist `spawned_by` + `controlled_by` edges,
//!    `agent_kind`, `provenance` (`managed` vs `discovered`), and support full
//!    NSH Workbench `graph.snapshot` -> `pty-attach` -> `detach` -> re-`attach`.

#![cfg(unix)]

use mmmux::host::HostV2Runtime;
use mmmux::mcp_stdio::handle_jsonrpc_request;
use mmmux::pool_slot::CrossDevicePoolSlot;
use mmmux_core::ipc::{IpcClient, IpcServer};
use mmmux_core::session_kernel::SessionKernel;
use mmmux_proto::frames::{ConnectMode, ControlFrameV2, decode_frame, encode_frame};
use mmmux_proto::pty_attach::{
    PTY_INPUT_WINDOW_BYTES, PTY_OUTPUT_DEFAULT_WINDOW_BYTES, PtyAttachFrameV2, PtyAttachMode,
    PtyStreamDirection,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

fn short_tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mm-m5a-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            % 1_000_000
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn single_target_hc_fastpath_skips_list_and_uses_unix_socket() {
    let dir = short_tmp_dir("hc-fast");
    let sock_path = dir.join("hc.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let list_calls = Arc::new(AtomicUsize::new(0));
    let get_calls = Arc::new(AtomicUsize::new(0));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::new(AtomicUsize::new(0));
    let interrupt_calls = Arc::new(AtomicUsize::new(0));

    let lc = Arc::clone(&list_calls);
    let gc = Arc::clone(&get_calls);
    let rc = Arc::clone(&read_calls);
    let sc = Arc::clone(&send_calls);
    let ic = Arc::clone(&interrupt_calls);

    let srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let lc = Arc::clone(&lc);
            let gc = Arc::clone(&gc);
            let rc = Arc::clone(&rc);
            let sc = Arc::clone(&sc);
            let ic = Arc::clone(&ic);
            tokio::spawn(async move {
                let (read_half, mut write_half) = tokio::io::split(stream);
                let mut reader = BufReader::new(read_half);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let id = req.get("id").cloned().unwrap_or(json!(1));
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let resp = match method {
                    "terminal.list" | "terminals.list" => {
                        lc.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "terminals": [
                                    {
                                        "address": "t59",
                                        "agent": "claude",
                                        "name": "worker-59",
                                        "parent": "t10",
                                        "cwd": "/tmp",
                                        "status": "idle"
                                    }
                                ]
                            }
                        })
                    }
                    "terminal.get" => {
                        gc.fetch_add(1, Ordering::SeqCst);
                        let term = req
                            .pointer("/params/terminal")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if term == "t59" {
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "address": "t59",
                                    "agent": "claude",
                                    "name": "worker-59",
                                    "parent": "t10",
                                    "cwd": "/tmp",
                                    "status": "idle"
                                }
                            })
                        } else {
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": "terminal not found" }
                            })
                        }
                    }
                    "terminal.read" => {
                        rc.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "text": "hello from socket fastpath\n" }
                        })
                    }
                    "terminal.send" => {
                        sc.fetch_add(1, Ordering::SeqCst);
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "sent": true } })
                    }
                    "terminal.interrupt" => {
                        ic.fetch_add(1, Ordering::SeqCst);
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } })
                    }
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                let _ = write_half.write_all(&out).await;
                let _ = write_half.flush().await;
            });
        }
    });

    let rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_m5a_fast".to_owned()),
    ));
    let ledger_path = dir.join("events.db");
    rt.ipc_state.set_event_ledger_path(&ledger_path).unwrap();
    rt.guard.set_local_full_access(true);
    rt.kernel_registry
        .reconfigure_herdr(Some(sock_path.clone()), None);

    // 1. `mmmux.terminals.get` on `hc:t59` hits `terminal.get`, NEVER `terminal.list`.
    let get_resp = handle_jsonrpc_request(
        &rt,
        "dev_m5a_fast",
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "mmmux_call",
                "arguments": {
                    "method": "mmmux.terminals.get",
                    "params": { "terminal": "hc:t59" }
                }
            }
        }),
    )
    .await
    .unwrap();
    assert_ne!(get_resp["result"]["isError"], json!(true));
    assert_eq!(list_calls.load(Ordering::SeqCst), 0);
    assert!(get_calls.load(Ordering::SeqCst) >= 1);

    // Passive hc discovery recorded `provenance: "discovered"` and `spawned_by` edge `hc:t10 -> hc:t59`.
    let graph = rt.ipc_state.graph_snapshot_payload().unwrap();
    let nodes = graph["nodes"].as_array().unwrap();
    let edges = graph["edges"].as_array().unwrap();
    let node_59 = nodes
        .iter()
        .find(|n| n["session_id"] == json!("hc:t59"))
        .expect("hc:t59 passively discovered in SessionGraph");
    assert_eq!(node_59["provenance"], json!("discovered"));
    assert!(
        edges.iter().any(|e| {
            e["from_node_id"] == json!("hc:t10")
                && e["to_node_id"] == json!("hc:t59")
                && e["edge_kind"] == json!("spawned_by")
        }),
        "passive hc parent edge hc:t10 -> hc:t59 must be synced"
    );

    // 2. `mmmux.terminals.read`, `send`, `interrupt` all bypass `terminal.list`.
    let read_resp = handle_jsonrpc_request(
        &rt,
        "dev_m5a_fast",
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "mmmux_call",
                "arguments": {
                    "method": "mmmux.terminals.read",
                    "params": { "terminal": "hc:t59", "lines": 10 }
                }
            }
        }),
    )
    .await
    .unwrap();
    assert!(
        read_resp["result"]["structuredContent"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("hello from socket fastpath")
    );
    assert_eq!(list_calls.load(Ordering::SeqCst), 0);
    assert_eq!(read_calls.load(Ordering::SeqCst), 1);

    let send_resp = handle_jsonrpc_request(
        &rt,
        "dev_m5a_fast",
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "mmmux_call",
                "arguments": {
                    "method": "mmmux.terminals.send",
                    "params": { "terminal": "hc:t59", "text": "echo hi" }
                }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(send_resp["result"]["structuredContent"]["ok"], json!(true));
    assert_eq!(list_calls.load(Ordering::SeqCst), 0);
    assert_eq!(send_calls.load(Ordering::SeqCst), 1);

    // 3. Repeat `herdr.list_sessions()` hits 2s TTL cache, and `mmmux_stop` invalidates it.
    let _ = rt.kernel_registry.herdr().list_sessions().await.unwrap();
    let _ = rt.kernel_registry.herdr().list_sessions().await.unwrap();
    assert_eq!(
        list_calls.load(Ordering::SeqCst),
        1,
        "second list_sessions within 2s TTL must hit cache"
    );

    let stop_resp = handle_jsonrpc_request(
        &rt,
        "dev_m5a_fast",
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "mmmux_stop",
                "arguments": { "target": "hc:t59" }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        stop_resp["result"]["structuredContent"]["stopped"],
        json!(true)
    );
    assert_eq!(interrupt_calls.load(Ordering::SeqCst), 1);

    let _ = rt.kernel_registry.herdr().list_sessions().await.unwrap();
    assert_eq!(
        list_calls.load(Ordering::SeqCst),
        2,
        "mmmux_stop must invalidate list cache immediately"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resident_daemon_mcp_delegation_spawn_tree_and_workbench_pty_reattach() {
    let dir = short_tmp_dir("spawn-tree");
    let sock_path = dir.join(mmmux_core::brand::BRAND_IPC_SOCKET_NAME);
    let ledger_path = dir.join("events.db");

    let daemon_rt = Arc::new(HostV2Runtime::new(
        CrossDevicePoolSlot::default(),
        Some("dev_m5a_daemon".to_owned()),
    ));
    daemon_rt
        .ipc_state
        .set_event_ledger_path(&ledger_path)
        .unwrap();
    daemon_rt.guard.set_local_full_access(true);
    daemon_rt
        .kernel_registry
        .mm_native()
        .set_socket_path(sock_path.clone());
    daemon_rt
        .kernel_registry
        .mm_native()
        .set_tmp_root(dir.join("native-tmp"));
    daemon_rt.install_local_mcp_handler();

    let server = IpcServer::bind_unix(&sock_path, Arc::clone(&daemon_rt.ipc_state))
        .await
        .unwrap();
    let ipc_handle = server.spawn();

    // 1. Delegate `mmmux_spawn` over authenticated `mmmuxd.sock` with caller parent context.
    let mut client = IpcClient::connect_unix(&sock_path).await.unwrap();
    let spawn_ipc = client
        .call(
            "mcp.jsonrpc",
            json!({
                "request": {
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": {
                        "name": "mmmux_spawn",
                        "arguments": {
                            "agent": "shell",
                            "task": "echo M5A_WORKER_READY",
                            "name": "m5a-child-worker",
                            "kernel": "mm_native",
                            "command": ["/bin/sh"]
                        }
                    }
                },
                "profile": "pro",
                "caller_principal": "local_stdio",
                "workspaces": [],
                "caller_parent_session": "hc:t2m2"
            }),
        )
        .await
        .unwrap();
    let spawn_res = &spawn_ipc["response"]["result"];
    assert_ne!(spawn_res["isError"], json!(true), "spawn_res={spawn_res}");
    let sc = &spawn_res["structuredContent"];
    let child_sid = sc["session_id"].as_str().unwrap().to_owned();
    assert!(child_sid.starts_with("mm_native:"));
    assert_eq!(sc["parent_session_id"], json!("hc:t2m2"));
    assert_eq!(sc["agent_kind"], json!("shell"));
    assert_eq!(sc["provenance"], json!("managed"));
    assert_eq!(
        sc["workbench_deeplink"],
        json!(format!("mmmux://workbench?session_id={child_sid}"))
    );

    // 2. Verify `graph.snapshot` over `mmmuxd.sock` shows parent->child `spawned_by` + `controlled_by`.
    let snap_val = client.call("graph.snapshot", json!({})).await.unwrap();
    let nodes = snap_val["nodes"].as_array().unwrap();
    let edges = snap_val["edges"].as_array().unwrap();
    let child_node = nodes
        .iter()
        .find(|n| n["session_id"] == json!(child_sid))
        .expect("spawned child must appear in resident daemon graph.snapshot");
    assert_eq!(child_node["provenance"], json!("managed"));
    assert_eq!(child_node["agent_kind"], json!("shell"));
    assert!(
        edges.iter().any(|e| {
            e["from_node_id"] == json!("hc:t2m2")
                && e["to_node_id"] == json!(child_sid)
                && e["edge_kind"] == json!("spawned_by")
        }),
        "missing spawned_by edge in graph.snapshot: {edges:?}"
    );
    assert!(
        edges.iter().any(|e| {
            e["to_node_id"] == json!(child_sid) && e["edge_kind"] == json!("controlled_by")
        }),
        "missing controlled_by edge in graph.snapshot: {edges:?}"
    );

    // 3. Full Workbench real-PTY flow: pty-attach (RW) -> read/write -> detach -> re-attach losslessly.
    for round in 1..=2 {
        let stream = UnixStream::connect(&sock_path).await.unwrap();
        let (rh, mut wh) = tokio::io::split(stream);
        let mut reader = BufReader::new(rh);
        let attach_id = format!("att_m5a_{round}");
        let open = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Open {
            protocol_version: 2,
            attach_id: attach_id.clone(),
            request_id: format!("req_m5a_{round}"),
            device_id: "dev_m5a_daemon".to_owned(),
            terminal_id: child_sid.clone(),
            rw_mode: PtyAttachMode::ReadWrite,
            cols: 80,
            rows: 24,
            output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            caller_principal: "local_workbench".to_owned(),
        });
        let wire = format!(
            "{}\n",
            encode_frame(&open, ConnectMode::DiyCloudflare).unwrap()
        );
        wh.write_all(wire.as_bytes()).await.unwrap();
        wh.flush().await.unwrap();

        // Approve pending RW attach in Guard (mirroring human click in NSH Workbench).
        let guard_ref = Arc::clone(&daemon_rt.guard);
        let approver = tokio::spawn(async move {
            for _ in 0..40 {
                let now_sec = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if let Ok(pending) = guard_ref.list_pending_approvals(now_sec)
                    && !pending.is_empty()
                {
                    for p in pending {
                        let _ = guard_ref.tier3.submit_decision(
                            &p.approval_id,
                            mmmux_core::guard::ApprovalDecision::AllowOnce,
                            now_sec,
                        );
                    }
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });

        let mut got_opened = false;
        let mut got_output = false;
        let mut acc_out = String::new();
        let marker = format!("M5A_ROUND_{round}");
        for _ in 0..40 {
            let mut line = String::new();
            let n = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                reader.read_line(&mut line),
            )
            .await
            .unwrap_or_else(|_| {
                panic!("round {round}: timed out; got_opened={got_opened}, acc_out={acc_out:?}")
            })
            .unwrap();
            if n == 0 {
                break;
            }
            let frame = decode_frame(line.trim(), ConnectMode::DiyCloudflare).unwrap();
            match frame {
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened { .. }) => {
                    got_opened = true;
                    use base64::Engine as _;
                    let input_cmd = format!("echo {marker}\n");
                    let input_frame = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                        protocol_version: 2,
                        attach_id: attach_id.clone(),
                        direction: PtyStreamDirection::Input,
                        offset: 0,
                        data_b64: base64::engine::general_purpose::STANDARD.encode(input_cmd),
                    });
                    let input_wire = format!(
                        "{}\n",
                        encode_frame(&input_frame, ConnectMode::DiyCloudflare).unwrap()
                    );
                    wh.write_all(input_wire.as_bytes()).await.unwrap();
                    wh.flush().await.unwrap();
                }
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                    direction: PtyStreamDirection::Output,
                    data_b64,
                    ..
                }) => {
                    use base64::Engine as _;
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data_b64)
                        .unwrap_or_default();
                    let text = String::from_utf8_lossy(&bytes);
                    acc_out.push_str(&text);
                    if acc_out.contains(&marker) {
                        got_output = true;
                        break;
                    }
                }
                ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed { code, reason, .. }) => {
                    panic!("round {round}: PtyAttachV2 closed unexpectedly: {code}: {reason}");
                }
                _ => {}
            }
        }
        assert!(got_opened, "round {round}: PtyAttachV2::Opened expected");
        assert!(got_output, "round {round}: live PTY stdout marker expected");

        // Clean detach (Detach frame) so round 2 can cleanly re-attach.
        let detach = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Detach {
            protocol_version: 2,
            attach_id,
        });
        let detach_wire = format!(
            "{}\n",
            encode_frame(&detach, ConnectMode::DiyCloudflare).unwrap()
        );
        let _ = wh.write_all(detach_wire.as_bytes()).await;
        let _ = wh.flush().await;
        approver.abort();
    }

    // 4. Stop the spawned worker cleanly via delegated `mmmux_stop`.
    let stop_ipc = client
        .call(
            "mcp.jsonrpc",
            json!({
                "request": {
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "tools/call",
                    "params": {
                        "name": "mmmux_stop",
                        "arguments": { "target": child_sid, "force": true }
                    }
                },
                "profile": "pro",
                "caller_principal": "local_stdio",
                "workspaces": []
            }),
        )
        .await
        .unwrap();
    let stop_sc = &stop_ipc["response"]["result"]["structuredContent"];
    assert_eq!(stop_sc["stopped"], json!(true));
    assert_eq!(stop_sc["force"], json!(true));

    ipc_handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
