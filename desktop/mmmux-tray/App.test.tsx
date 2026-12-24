import { expect, open, test } from "nsh/test";
import {
  createInMemoryDaemonIpcTransport,
  createTrayStore,
  createUnavailableDaemonTransport,
  MmmuxIpcClient,
} from "./state";

test("user operates tray tabs, Kill Switch, approvals, and hot-unlock | Given the mmmux NSH tray app | When navigating views, toggling Kill Switch, resolving an approval, and upgrading | Then every reactive state settles deterministically", async () => {
  const inMem = createInMemoryDaemonIpcTransport();
  const app = await open("./App.tsx", {
    host: { handlers: { mmmux_ipc_send_line: (line: unknown) => inMem.sendLine(String(line)) } },
  });

  // Default Computers tab (initial Kill Switch state is unknown and lists start empty in real IPC mode)
  expect(app.texts()).toContain("Fleet Computers");
  expect(app.texts()).not.toContain("MacBook-Pro (This Mac)");
  expect(app.texts()).toContain("Kill Switch Unknown · Unconfirmed");

  // Kill Switch engage & resume
  await app.press("Retry Pause (Unconfirmed)");
  expect(app.texts()).toContain("Kill Switch Engaged");
  expect(app.texts()).toContain("Resume Connection");
  await app.press("Resume Connection");
  expect(app.texts()).toContain("MM MUX · Connected");

  // Add Folder action
  await app.press("Add Folder");
  expect(app.texts()).toContain("~/Projects/new-workspace");

  // Connect AI tab
  await app.press("Connect AI");
  expect(app.texts()).toContain("Dual-Engine 30s Connect");
  await app.press("Copy MCP Endpoint");
  expect(app.texts()).toContain("Copied MCP URL");
  await app.press("Pro 18-Tool");

  // Guard tab BEFORE syncFromDaemon: Free Read-Only Starter & NO pre-populated demo approval card
  await app.press("Guard");
  expect(app.texts()).toContain("Free Read-Only Starter");
  expect(app.texts()).toContain("No pending Tier 3 approvals");
  await app.press("Enable Personal");
  expect(app.texts()).toContain("Personal · Write & Agent Unlocked");

  // Switch back to Computers to Sync IPC, then resolve synced apr_101 on Guard tab
  await app.press("Computers");
  await app.press("Sync IPC");
  await Promise.resolve();
  expect(app.texts()).toContain("MacBook-Pro (This Mac)");
  await app.press("Guard");
  await app.press("Allow Once");
  expect(app.texts().join(" ")).toContain("allowed_once");
  await app.press("Deny");
  await Promise.resolve();
  expect(app.texts()).toContain("No pending Tier 3 approvals");

  // Activity tab (empty in real IPC mode until daemon events populate)
  await app.press("Activity");
  expect(app.texts()).toContain("Local Audit Stream");
});

test("user resolves blocked WakeEvent in tray and copies compact [mmmux wake] receipt | Given mmmuxd.sock Wake inbox | When syncing wake events, copying receipt, and resolving Blocked in tray | Then primary chat tokens are saved and wake.ack clears the item", async () => {
  const inMem = createInMemoryDaemonIpcTransport();
  const ipc = new MmmuxIpcClient(inMem);
  await ipc.call("wake.publish", {
    event_id: "wk_tray_1",
    run_id: "run_1",
    task_id: "task_1",
    dispatch_id: "disp_1",
    pane_id: "pane_hc_01",
    device_id: "dev_local",
    outcome: "blocked",
    artifact_head_sha: "24eda63",
    compact_summary: "Approve Cargo test run",
    decision_gate: "command_approval",
    created_at_ms: 1700000000000,
  });

  const store = createTrayStore(inMem);
  await store.syncWakeEvents();
  expect(store.wakeEvents().length).toBe(1);
  const copied = await store.copyCompactWakeReceipt("wk_tray_1");
  expect(copied).toContain("[mmmux wake] event=wk_tray_1");
  await store.resolveBlockedWakeInTray("wk_tray_1", "AllowOnce");
  expect(store.wakeEvents().length).toBe(0);

  const taskRes = await store.syncTaskEvents(0);
  expect(taskRes.latest_seq).toBe(0);
  const ackRes = await store.ackTaskEvent("01944200-0000-7000-8000-000000000001");
  expect(ackRes.acked).toBe(true);
});

test("user observes P2P UDP promotion and 1.5s zero-drop WSS failover in tray | Given the mmmux NSH tray app | When probing UDP, promoting Direct P2P, triggering 1.5s failover, and syncing IPC | Then the P2P badge and IPC status update accurately", async () => {
  const inMem = createInMemoryDaemonIpcTransport();
  const app = await open("./App.tsx", {
    host: { handlers: { mmmux_ipc_send_line: (line: unknown) => inMem.sendLine(String(line)) } },
  });

  expect(app.texts()).toContain("RelayWssActive");

  await app.press("Probe UDP");
  expect(app.texts()).toContain("Probing UDP...");

  await app.press("Promote P2P");
  expect(app.texts()).toContain("Direct P2P 4.8ms");

  await app.press("Simulate 1.5s Failover");
  expect(app.texts()).toContain("Zero-Drop WSS Fallback");

  await app.press("Sync IPC");
  await Promise.resolve();
  expect(app.texts()).toContain("mmmuxd.sock · synced");
  expect(app.texts()).toContain("Direct P2P 4.8ms");
});

test("user invokes all 8 mmmuxd.sock JSON-RPC methods through typed IPC client | Given an IPC transport | When calling status, workspaces, guard, entitlement, and pool.dispatch | Then responses and fail-closed invariants hold", async () => {
  const client = new MmmuxIpcClient(createInMemoryDaemonIpcTransport());
  const store = createTrayStore(createInMemoryDaemonIpcTransport());

  const status = await client.call("daemon.status", {});
  expect(status.daemon_name).toBe("mmmuxd");
  expect(status.protocol_version).toBe(2);

  const list = await client.call("computers.list", {});
  expect(list.computers.length).toBe(2);

  const added = await client.call("workspaces.add", { path: "~/Projects/lane2" });
  expect(added.added).toBe(true);

  const pending = await client.call("guard.list_pending", {});
  expect(pending.pending.length).toBe(1);

  const decision = await client.call("guard.submit_decision", {
    approval_id: "apr_101",
    decision: "AllowOnce",
  });
  expect(decision.accepted).toBe(true);

  const ent = await client.call("entitlement.status", {});
  expect(ent.tier).toBe("pro");

  const delivered = await client.call("pool.dispatch", {
    target_device_or_alias: "dev_gpu",
    client_request_id: "req_1",
    is_mutating: true,
    required_dedupe_kind: "write_file",
    method: "write_file",
    payload: { path: "a.txt" },
  });
  expect("Delivered" in delivered.outcome).toBe(true);

  const unknown = await client.call("pool.dispatch", {
    target_device_or_alias: "dev_gpu",
    client_request_id: "req_unknown_sent",
    is_mutating: true,
    required_dedupe_kind: "write_file",
    method: "write_file",
    payload: { path: "b.txt" },
  });
  expect("PostSendUnknownFailClosed" in unknown.outcome).toBe(true);

  await client.call("guard.set_kill_switch", { engaged: true });
  let blocked = false;
  try {
    await client.call("pool.dispatch", {
      target_device_or_alias: "dev_gpu",
      client_request_id: "req_2",
      is_mutating: false,
      required_dedupe_kind: "read_files",
      method: "read_files",
      payload: {},
    });
  } catch (e) {
    blocked = String(e).includes("-32010");
  }
  expect(blocked).toBe(true);

  await store.syncFromDaemon();
  expect(store.ipcSyncState()).toBe("synced");
  expect(store.ipcErrorMessage()).toBeNull();
  expect(store.p2pIndicator()).toBe("Direct P2P 4.8ms");

  const offlineStore = createTrayStore(createUnavailableDaemonTransport("socket_not_found"));
  await offlineStore.syncFromDaemon();
  expect(offlineStore.ipcSyncState()).toBe("error");
  expect(offlineStore.ipcErrorMessage()).toBe("socket_not_found");
});

test("user syncs region, Tier 3 pending card, and Free->Personal hot-unlock via mmmuxd.sock bridge | Given a custom host IPC bridge | When syncFromDaemon and submitDecisionViaIpc run | Then active_region, approval_id, and hot-unlock tier update live", async () => {
  const sentMethods: string[] = [];
  const bridge = {
    sendLine(line: string) {
      const req = JSON.parse(line);
      sentMethods.push(req.method);
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            version: "2.0.0-alpha.1",
            protocol_version: 2,
            kill_switch_engaged: false,
            active_p2p_state: "direct_p2p_promoted",
            p2p_rtt_ms: 6.2,
            active_region: "ap-1",
            pending_approvals_count: 1,
            authorized_workspaces_count: 2,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: { computers: [] },
        });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            pending: [
              {
                approval_id: "apr_live_9",
                caller_principal: "claude-web",
                device_id: "dev_1",
                tool: "write_file",
                target: "~/Desktop/live.md",
                hold_seconds: 20,
                expires_at_unix: 999999,
                status: "pending",
              },
            ],
          },
        });
      }
      if (req.method === "entitlement.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            jti: "ent_live",
            tenant_id: "ten_1",
            tier: "personal",
            max_devices: 2,
            device_rank: 1,
            capabilities: ["read_fs", "write_fs", "exec_cmd", "dispatch_agent"],
          },
        });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: { approval_id: "apr_live_9", decision: "AllowOnce", accepted: true },
      });
    },
  };

  const store = createTrayStore(bridge);
  await store.syncFromDaemon();
  expect(store.activeRegion()).toBe("ap-1");
  expect(store.planTier()).toBe("personal");
  expect(store.pendingApproval()?.approvalId).toBe("apr_live_9");
  await store.submitDecisionViaIpc("AllowOnce");
  expect(store.pendingApproval()?.status).toBe("allowed_once");
  expect(sentMethods).toContain("guard.submit_decision");
});

test("user fails closed without false Kill Switch or cross-card approval when bridge is missing | Given no attached mmmuxd.sock bridge or an empty pending list | When toggling Kill Switch or syncing empty approvals | Then Kill Switch stays false, error surfaces, and stale approval cards clear", async () => {
  delete (globalThis as unknown as { __MMMUX_IPC_BRIDGE__?: unknown }).__MMMUX_IPC_BRIDGE__;
  delete (globalThis as unknown as { __MMMUX_TEST_IN_MEMORY_IPC__?: boolean }).__MMMUX_TEST_IN_MEMORY_IPC__;

  const unattachedStore = createTrayStore();
  expect(unattachedStore.pendingApproval()).toBeNull();
  const ok = await unattachedStore.setKillSwitchViaIpc(true);
  expect(ok).toBe(false);
  expect(unattachedStore.killSwitchState()).toBe("unknown");
  expect(unattachedStore.killSwitchEngaged()).toBe(false);
  expect(unattachedStore.ipcSyncState()).toBe("error");
  expect(unattachedStore.ipcErrorMessage()).toBe("mmmuxd.sock bridge not attached");

  const resolvedWrongId = await unattachedStore.submitDecisionViaIpc("AllowOnce", "apr_other");
  expect(resolvedWrongId).toBe(false);
  expect(unattachedStore.pendingApproval()).toBeNull();

  const emptyPendingBridge = {
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            version: "2.0.0",
            protocol_version: 2,
            kill_switch_engaged: false,
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            active_region: "na-1",
            pending_approvals_count: 0,
            authorized_workspaces_count: 1,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: { jti: "e1", tenant_id: "t1", tier: "free_starter", max_devices: 1, device_rank: 1, capabilities: ["read_fs"] },
      });
    },
  };
  const liveStore = createTrayStore(emptyPendingBridge);
  await liveStore.syncFromDaemon();
  expect(liveStore.pendingApproval()).toBeNull();

  const unattachedApp = await open("./App.tsx");
  expect(unattachedApp.texts()).toContain("Kill Switch Unknown · Unconfirmed");
  await unattachedApp.press("Retry Pause (Unconfirmed)");
  expect(unattachedApp.texts()).not.toContain("Kill Switch Engaged");
  expect(unattachedApp.texts()).toContain("Kill Switch Unknown · Unconfirmed");
  expect(unattachedApp.texts()).toContain("Retry Pause (Unconfirmed)");
  expect(unattachedApp.texts()).toContain("IPC Error: mmmuxd.sock bridge not attached");
});

test("user sees unknown Kill Switch on failed resume+readback, blocks stale sync overwrite, and refreshes on approval mismatch | Given out-of-order IPC responses and mismatched receipts | When toggling Kill Switch, syncing concurrently, or submitting mismatched approval | Then tri-state, monotonic seq, and sync refresh protect UI", async () => {
  // 1. Failed resume + failed daemon.status readback -> "unknown" tri-state
  let failResumeAndStatus = false;
  let releaseSlowSync!: () => void;
  const slowSyncGate = new Promise<void>((resolve) => {
    releaseSlowSync = resolve;
  });
  let slowSyncStarted = false;
  let currentEngaged = false;

  const store = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        if (!slowSyncStarted && failResumeAndStatus === false && currentEngaged === false) {
          slowSyncStarted = true;
          await slowSyncGate;
        }
        if (failResumeAndStatus) {
          throw new Error("daemon_unreachable");
        }
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            version: "2.0.0-alpha.1",
            protocol_version: 2,
            kill_switch_engaged: currentEngaged,
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 1,
            authorized_workspaces_count: 1,
          },
        });
      }
      if (req.method === "guard.set_kill_switch") {
        if (failResumeAndStatus) {
          throw new Error("resume_timeout");
        }
        currentEngaged = Boolean(req.params.engaged);
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: { engaged: currentEngaged },
        });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            pending: [
              {
                approval_id: "apr_fresh_2",
                caller_principal: "claude-web",
                device_id: "dev_1",
                tool: "write_file",
                target: "~/Desktop/fresh.md",
                hold_seconds: 20,
                expires_at_unix: 999999,
                status: "pending",
              },
            ],
          },
        });
      }
      if (req.method === "guard.submit_decision") {
        // Deliberately return mismatched approval_id receipt!
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: { approval_id: "apr_other", decision: "AllowOnce", accepted: true },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          jti: "e1",
          tenant_id: "t1",
          tier: "personal",
          max_devices: 2,
          device_rank: 1,
          capabilities: ["read_fs", "write_fs"],
        },
      });
    },
  });

  // Start slow syncFromDaemon (captures engaged=false), then engage Kill Switch before slow sync resolves.
  const slowSyncPromise = store.syncFromDaemon();
  const engagedOk = await store.setKillSwitchViaIpc(true);
  expect(engagedOk).toBe(true);
  expect(store.killSwitchState()).toBe("engaged");
  releaseSlowSync();
  await slowSyncPromise;
  // Stale sync MUST NOT overwrite newer Kill Switch confirmation!
  expect(store.killSwitchState()).toBe("engaged");
  expect(store.killSwitchEngaged()).toBe(true);

  // Failed resume + failed readback -> "unknown" (never stuck showing "engaged" or "resumed")
  failResumeAndStatus = true;
  const resumeOk = await store.setKillSwitchViaIpc(false);
  expect(resumeOk).toBe(false);
  expect(store.killSwitchState()).toBe("unknown");
  expect(store.killSwitchEngaged()).toBe(false);
  expect(store.killSwitchMutationError()).toBe("resume_timeout");
  expect(store.ipcErrorMessage()).toBe("daemon_unreachable");

  // Mismatched approval receipt fails closed and refreshes pendingApproval via syncFromDaemon
  failResumeAndStatus = false;
  const decisionOk = await store.submitDecisionViaIpc("AllowOnce", "apr_stale_1");
  expect(decisionOk).toBe(false);
  expect(store.pendingApproval()?.approvalId).toBe("apr_fresh_2");

  // Failed syncFromDaemon() transitions confirmed ("engaged") -> "unknown"
  await store.syncFromDaemon();
  expect(store.killSwitchState()).toBe("engaged");
  failResumeAndStatus = true;
  await store.syncFromDaemon();
  expect(store.killSwitchState()).toBe("unknown");
  expect(store.killSwitchEngaged()).toBe(false);

  // Delayed setKillSwitchViaIpc(true) receipt arriving after a newer syncFromDaemon() (engaged: false)
  // MUST NOT overwrite "resumed" back to "engaged"
  let releaseDelayedToggle!: () => void;
  const delayedToggleGate = new Promise<void>((resolve) => {
    releaseDelayedToggle = resolve;
  });
  let delayNextToggle = true;
  const raceStore = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "guard.set_kill_switch") {
        if (delayNextToggle) {
          delayNextToggle = false;
          await delayedToggleGate;
        }
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { engaged: true } });
      }
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            version: "2.0.0-alpha.1",
            protocol_version: 2,
            kill_switch_engaged: false,
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 0,
            authorized_workspaces_count: 1,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          jti: "e1",
          tenant_id: "t1",
          tier: "personal",
          max_devices: 2,
          device_rank: 1,
          capabilities: ["read_fs", "write_fs"],
        },
      });
    },
  });

  const delayedTogglePromise = raceStore.setKillSwitchViaIpc(true);
  await raceStore.syncFromDaemon();
  expect(raceStore.killSwitchState()).toBe("resumed");
  releaseDelayedToggle();
  await delayedTogglePromise;
  expect(raceStore.killSwitchState()).toBe("resumed");
  expect(raceStore.killSwitchEngaged()).toBe(false);
});

test("user sees resumed state when daemon.status races ahead of guard.set_kill_switch(false) commit and recovers from lost receipt | Given a daemon exposing daemon_instance_id and kill_switch_epoch | When resume starts before a pre-mutation sync that resolves first or a receipt is lost | Then monotonic epoch keeps resumed/synced and lost receipt stays unknown until post-failure sync", async () => {
  const daemonInstanceId = "dinst_p8w2_race";
  let daemonEngaged = true;
  let daemonEpoch = 1n;
  let releaseResumeCommit!: () => void;
  const resumeCommitGate = new Promise<void>((resolve) => {
    releaseResumeCommit = resolve;
  });
  let dropNextMutationReceipt = false;
  let dropStatusReadback = false;

  const store = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        if (dropStatusReadback) {
          throw new Error("status_readback_timeout");
        }
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: daemonInstanceId,
            version: "2.0.0-alpha.1",
            protocol_version: 2,
            kill_switch_engaged: daemonEngaged,
            kill_switch_epoch: daemonEpoch.toString(),
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 0,
            authorized_workspaces_count: 1,
          },
        });
      }
      if (req.method === "guard.set_kill_switch") {
        if (dropNextMutationReceipt) {
          throw new Error("lost_receipt_eof");
        }
        await resumeCommitGate;
        daemonEngaged = Boolean(req.params.engaged);
        daemonEpoch += 1n;
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            engaged: daemonEngaged,
            kill_switch_engaged: daemonEngaged,
            daemon_instance_id: daemonInstanceId,
            kill_switch_epoch: daemonEpoch.toString(),
            mutation_id: req.params.mutation_id ?? null,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          jti: "e1",
          tenant_id: "t1",
          tier: "personal",
          max_devices: 2,
          device_rank: 1,
          capabilities: ["read_fs", "write_fs"],
        },
      });
    },
  });

  // 1. Initial sync observes engaged=true, epoch="1"
  await store.syncFromDaemon();
  expect(store.killSwitchState()).toBe("engaged");

  // 2. Exact t2cv interleaving:
  //    - setKillSwitchViaIpc(false) starts (seq=2), awaits commit gate
  //    - syncFromDaemon() starts later (seq=3), reads pre-mutation (engaged=true, epoch="1")
  //    - resume commits (engaged=false, epoch="2") and resolves
  const resumePromise = store.setKillSwitchViaIpc(false);
  const preMutationSync = store.syncFromDaemon();
  await preMutationSync;
  expect(store.killSwitchState()).toBe("engaged");

  releaseResumeCommit();
  const resumeResult = await resumePromise;
  expect(resumeResult).toBe(true);
  expect(store.killSwitchState()).toBe("resumed");
  expect(store.killSwitchEngaged()).toBe(false);
  expect(store.ipcSyncState()).toBe("synced");

  // 3. Lost receipt + failed readback -> stays "unknown" until a fresh post-failure sync settles
  dropNextMutationReceipt = true;
  dropStatusReadback = true;
  const lostOk = await store.setKillSwitchViaIpc(true);
  expect(lostOk).toBe(false);
  expect(store.killSwitchState()).toBe("unknown");
  expect(store.killSwitchEngaged()).toBe(false);

  dropStatusReadback = false;
  await store.syncFromDaemon();
  expect(store.killSwitchState()).toBe("resumed");
  expect(store.ipcSyncState()).toBe("synced");
});

test("user prevents retired instance A/9 from overwriting newer instance B/0, rejects malformed u64 epochs and equal-epoch conflicts, and starts empty in real IPC mode | Given out-of-order daemon instances, malformed versioned fields, and no fake demo fixtures | When syncing A/9 -> slow A -> B/0 -> late A/9, malformed B epochs, and equal-epoch conflicts | Then B/0 stays resumed and synced, invalid payloads fail closed to unknown, and initial lists are empty", async () => {
  // 1. Default real IPC mode starts empty without fake demo devices/folders/rules/activities, while initialFixtures injects test fixtures.
  const emptyStore = createTrayStore(createUnavailableDaemonTransport("offline"));
  expect(emptyStore.computers()).toEqual([]);
  expect(emptyStore.authorizedFolders()).toEqual([]);
  expect(emptyStore.automationRules()).toEqual([]);
  expect(emptyStore.activities()).toEqual([]);

  const injectedStore = createTrayStore(createUnavailableDaemonTransport("offline"), {
    computers: [{ id: "dev_fixture", name: "Fixture-Mac", routeLabel: "Direct", online: true }],
    authorizedFolders: ["~/Fixture"],
  });
  expect(injectedStore.computers().length).toBe(1);
  expect(injectedStore.authorizedFolders()).toEqual(["~/Fixture"]);

  // 2. Exact 宿 3 race: A/9 engaged -> slow A poll -> B/0 resumed -> late A/9 resolves
  let phase: "A9_ENGAGED" | "SLOW_A" | "B0_RESUMED" = "A9_ENGAGED";
  let releaseSlowA!: () => void;
  const slowAGate = new Promise<void>((resolve) => {
    releaseSlowA = resolve;
  });

  const raceStore = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        if (phase === "A9_ENGAGED") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              daemon_name: "mmmuxd",
              daemon_instance_id: "inst_A",
              version: "2.0.0-rc.2",
              protocol_version: 2,
              kill_switch_engaged: true,
              kill_switch_epoch: "9",
              active_p2p_state: "relay_wss_active",
              p2p_rtt_ms: null,
              pending_approvals_count: 0,
              authorized_workspaces_count: 0,
            },
          });
        }
        if (phase === "SLOW_A") {
          await slowAGate;
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              daemon_name: "mmmuxd",
              daemon_instance_id: "inst_A",
              version: "2.0.0-rc.2",
              protocol_version: 2,
              kill_switch_engaged: true,
              kill_switch_epoch: "9",
              active_p2p_state: "relay_wss_active",
              p2p_rtt_ms: null,
              pending_approvals_count: 0,
              authorized_workspaces_count: 0,
            },
          });
        }
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_B",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "0",
            active_p2p_state: "direct_p2p_promoted",
            p2p_rtt_ms: 3.2,
            pending_approvals_count: 0,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          jti: "e1",
          tenant_id: "t1",
          tier: "personal",
          max_devices: 2,
          device_rank: 1,
          capabilities: ["read_fs", "write_fs"],
        },
      });
    },
  });

  await raceStore.syncFromDaemon();
  expect(raceStore.killSwitchState()).toBe("engaged");
  expect(raceStore.ipcSyncState()).toBe("synced");

  phase = "SLOW_A";
  const slowAPromise = raceStore.syncFromDaemon();
  phase = "B0_RESUMED";
  await raceStore.syncFromDaemon();
  expect(raceStore.killSwitchState()).toBe("resumed");
  expect(raceStore.killSwitchEngaged()).toBe(false);
  expect(raceStore.ipcSyncState()).toBe("synced");

  releaseSlowA();
  await slowAPromise;
  expect(raceStore.killSwitchState()).toBe("resumed");
  expect(raceStore.killSwitchEngaged()).toBe(false);
  expect(raceStore.ipcSyncState()).toBe("synced");

  // 3. Malformed epochs on B must enter "unknown" without falling back to legacy seq logic
  let nextBPayload: Record<string, unknown> = {
    daemon_name: "mmmuxd",
    daemon_instance_id: "inst_B",
    version: "2.0.0-rc.2",
    protocol_version: 2,
    kill_switch_engaged: true,
    kill_switch_epoch: "not-a-u64",
    active_p2p_state: "relay_wss_active",
    p2p_rtt_ms: null,
    pending_approvals_count: 0,
    authorized_workspaces_count: 0,
  };
  const malformedStore = createTrayStore({
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: nextBPayload });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: { jti: "e1", tenant_id: "t1", tier: "personal", max_devices: 2, device_rank: 1, capabilities: [] },
      });
    },
  });

  // Establish protocolVersioned=true on inst_B/0 resumed
  nextBPayload = { ...nextBPayload, kill_switch_engaged: false, kill_switch_epoch: "0" };
  await malformedStore.syncFromDaemon();
  expect(malformedStore.killSwitchState()).toBe("resumed");

  for (const badEpoch of ["not-a-u64", "01", "18446744073709551616", 5, undefined]) {
    nextBPayload = {
      ...nextBPayload,
      kill_switch_engaged: true,
      kill_switch_epoch: badEpoch,
    };
    await malformedStore.syncFromDaemon();
    expect(malformedStore.killSwitchState()).toBe("unknown");
    expect(malformedStore.killSwitchEngaged()).toBe(false);
    expect(malformedStore.ipcSyncState()).toBe("error");
  }

  // Equal-epoch conflicting boolean on inst_B (epoch "0" was false, now true) -> "unknown"
  nextBPayload = { ...nextBPayload, kill_switch_engaged: true, kill_switch_epoch: "0" };
  await malformedStore.syncFromDaemon();
  expect(malformedStore.killSwitchState()).toBe("unknown");
  expect(malformedStore.killSwitchEngaged()).toBe(false);
  expect(malformedStore.ipcSyncState()).toBe("error");

  // Subsequent valid B/1 recovers cleanly
  nextBPayload = { ...nextBPayload, kill_switch_engaged: true, kill_switch_epoch: "1" };
  await malformedStore.syncFromDaemon();
  expect(malformedStore.killSwitchState()).toBe("engaged");
  expect(malformedStore.killSwitchEngaged()).toBe(true);
  expect(malformedStore.ipcSyncState()).toBe("synced");
});

test("user sees C/2 resumed when earlier setKillSwitchViaIpc(false) resolves after poll adopts C/1 engaged, and sees degraded IPC when computers.list fails | Given active instance C | When reqSeq=1 resume settles C/2 after reqSeq=2 adopted C/1, or computers.list throws after daemon.status | Then C/2 resumed is applied and list failure reports degraded instead of synced", async () => {
  // 1. A1 P0: reqSeq=1 resume issued first -> reqSeq=2 poll adopts inst_C/1 engaged -> reqSeq=1 resolves inst_C/2 resumed
  let releaseResume!: () => void;
  const resumeGate = new Promise<void>((r) => { releaseResume = r; });
  const a1Store = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "guard.set_kill_switch") {
        await resumeGate;
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            engaged: false,
            kill_switch_engaged: false,
            daemon_instance_id: "inst_C",
            kill_switch_epoch: "2",
            mutation_id: req.params.mutation_id ?? null,
          },
        });
      }
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_C",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: true,
            kill_switch_epoch: "1",
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 0,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "computers.list") return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      if (req.method === "guard.list_pending") return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: { jti: "e1", tenant_id: "t1", tier: "personal", max_devices: 2, device_rank: 1, capabilities: [] },
      });
    },
  });

  const pResume = a1Store.setKillSwitchViaIpc(false);
  await a1Store.syncFromDaemon();
  expect(a1Store.killSwitchState()).toBe("engaged");
  releaseResume();
  const resumeApplied = await pResume;
  expect(resumeApplied).toBe(true);
  expect(a1Store.killSwitchState()).toBe("resumed");
  expect(a1Store.killSwitchEngaged()).toBe(false);
  expect(a1Store.ipcSyncState()).toBe("synced");

  // 2. A7 P2: daemon.status succeeds (resumed), computers.list fails -> ipcSyncState === "degraded" (not "synced")
  const degradedStore = createTrayStore({
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_D",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "0",
            active_p2p_state: "direct_p2p_promoted",
            p2p_rtt_ms: 4.1,
            pending_approvals_count: 0,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, error: { code: -32000, message: "computers_list_timeout" } });
      }
      return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: {} });
    },
  });
  await degradedStore.syncFromDaemon();
  expect(degradedStore.killSwitchState()).toBe("resumed");
  expect(degradedStore.ipcSyncState()).toBe("degraded");
  expect(degradedStore.ipcErrorMessage()).toContain("computers_list_timeout");
});

test("G1: submitDecisionViaIpc handles AllowOnce, TrustFolderSession, Deny and resets approvalBusy on IPC throw", async () => {
  for (const [decision, expectedStatus] of [
    ["AllowOnce", "allowed_once"],
    ["TrustFolderSession", "trusted_folder"],
    ["Deny", "denied"],
  ] as const) {
    const store = createTrayStore({
      sendLine(line: string) {
        const req = JSON.parse(line);
        if (req.method === "daemon.status") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              daemon_name: "mmmuxd",
              daemon_instance_id: "inst_g1",
              version: "2.0.0-rc.2",
              protocol_version: 2,
              kill_switch_engaged: false,
              kill_switch_epoch: "1",
              active_p2p_state: "relay_wss_active",
              p2p_rtt_ms: null,
              pending_approvals_count: 1,
              authorized_workspaces_count: 0,
            },
          });
        }
        if (req.method === "computers.list") return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
        if (req.method === "guard.list_pending") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              pending: [
                {
                  approval_id: `apr_${decision}`,
                  caller_principal: "claude-web",
                  device_id: "dev_1",
                  tool: "write_file",
                  target: "~/Desktop/live.md",
                  hold_seconds: 20,
                  expires_at_unix: 999999,
                  status: "pending",
                },
              ],
            },
          });
        }
        if (req.method === "entitlement.status") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: { jti: "e1", tenant_id: "t1", tier: "personal", max_devices: 2, device_rank: 1, capabilities: [] },
          });
        }
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: decision === "TrustFolderSession"
            ? {
                approval_id: `apr_${decision}`,
                decision,
                accepted: true,
                trusted_folder: "~/Desktop",
                folder_trusted: true,
              }
            : { approval_id: `apr_${decision}`, decision, accepted: true },
        });
      },
    });
    await store.syncFromDaemon();
    const ok = await store.submitDecisionViaIpc(decision);
    expect(ok).toBe(true);
    expect(store.approvalBusy()).toBe(false);
    expect(store.pendingApproval()?.status).toBe(expectedStatus);
  }

  // IPC transport throw must still clear approvalBusy and surface error
  const throwingStore = createTrayStore({
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "guard.submit_decision") {
        throw new Error("socket_broken_pipe");
      }
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_g1_err",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "1",
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 1,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "guard.list_pending") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            pending: [
              {
                approval_id: "apr_throw",
                caller_principal: "claude-web",
                device_id: "dev_1",
                tool: "write_file",
                target: "~/Desktop/live.md",
                hold_seconds: 20,
                expires_at_unix: 999999,
                status: "pending",
              },
            ],
          },
        });
      }
      return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [], jti: "e1", tenant_id: "t1", tier: "personal", max_devices: 2, device_rank: 1, capabilities: [] } });
    },
  });
  await throwingStore.syncFromDaemon();
  const ok = await throwingStore.submitDecisionViaIpc("AllowOnce");
  expect(ok).toBe(false);
  expect(throwingStore.approvalBusy()).toBe(false);
});

test("G4: confirmed Kill Switch readback is preserved after rejected mutation and late epoch advance does not clobber degraded sync", async () => {
  // 1. Mutation receipt rejected, immediate daemon.status readback confirms resumed -> state stays resumed
  const readbackStore = createTrayStore({
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "guard.set_kill_switch") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          error: { code: -32000, message: "mutation_timeout" },
        });
      }
      return JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          daemon_name: "mmmuxd",
          daemon_instance_id: "inst_g4",
          version: "2.0.0-rc.2",
          protocol_version: 2,
          kill_switch_engaged: false,
          kill_switch_epoch: "2",
          active_p2p_state: "relay_wss_active",
          p2p_rtt_ms: null,
          pending_approvals_count: 0,
          authorized_workspaces_count: 0,
        },
      });
    },
  });
  const applied = await readbackStore.setKillSwitchViaIpc(true);
  expect(applied).toBe(false);
  expect(readbackStore.killSwitchState()).toBe("resumed");
  expect(readbackStore.killSwitchEngaged()).toBe(false);
  expect(readbackStore.killSwitchMutationError()).toContain("mutation_timeout");

  // 2. Late mutation settling with higher epoch after a newer degraded syncFromDaemon must keep ipcSyncState === "degraded"
  let releaseLateMutation!: () => void;
  const lateStore = createTrayStore({
    async sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "guard.set_kill_switch") {
        await new Promise<void>((r) => {
          releaseLateMutation = r;
        });
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            engaged: true,
            daemon_instance_id: "inst_g4_late",
            kill_switch_epoch: "5",
            mutation_id: req.params.mutation_id ?? null,
          },
        });
      }
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_g4_late",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "1",
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 0,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "computers.list") {
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, error: { code: -32000, message: "list_failed" } });
      }
      return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [] } });
    },
  });

  const mutPromise = lateStore.setKillSwitchViaIpc(true);
  await lateStore.syncFromDaemon();
  expect(lateStore.ipcSyncState()).toBe("degraded");
  releaseLateMutation();
  const mutOk = await mutPromise;
  expect(mutOk).toBe(true);
  expect(lateStore.killSwitchState()).toBe("engaged");
  expect(lateStore.killSwitchMutationError()).toBeNull();
  expect(lateStore.ipcSyncState()).toBe("degraded");
});

test("G1 residual: TrustFolderSession does not widen target, rejects mismatched/unconfirmed trusted_folder, and consumes daemon canonical folder", async () => {
  const sentTrustPaths: Array<string | null> = [];
  let mode: "cwd_ok" | "explicit_mismatch" | "missing_trusted" = "cwd_ok";
  const g1Store = createTrayStore({
    sendLine(line: string) {
      const req = JSON.parse(line);
      if (req.method === "daemon.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            daemon_name: "mmmuxd",
            daemon_instance_id: "inst_g1_trust",
            version: "2.0.0-rc.2",
            protocol_version: 2,
            kill_switch_engaged: false,
            kill_switch_epoch: "1",
            active_p2p_state: "relay_wss_active",
            p2p_rtt_ms: null,
            pending_approvals_count: 1,
            authorized_workspaces_count: 0,
          },
        });
      }
      if (req.method === "computers.list") return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { computers: [] } });
      if (req.method === "guard.list_pending") {
        const pendingItem = mode === "cwd_ok"
          ? {
              approval_id: "apr_trust_cwd",
              caller_principal: "claude-web",
              device_id: "dev_1",
              tool: "exec_cmd",
              target: "/tmp/proj",
              hold_seconds: 20,
              expires_at_unix: 999999,
              status: "pending",
            }
          : {
              approval_id: "apr_trust_explicit",
              caller_principal: "claude-web",
              device_id: "dev_1",
              tool: "write_file",
              target: "/tmp/proj-a/live.md",
              target_folder: "/tmp/proj-a",
              hold_seconds: 20,
              expires_at_unix: 999999,
              status: "pending",
            };
        return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { pending: [pendingItem] } });
      }
      if (req.method === "entitlement.status") {
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: { jti: "e1", tenant_id: "t1", tier: "personal", max_devices: 2, device_rank: 1, capabilities: [] },
        });
      }
      if (req.method === "guard.submit_decision") {
        sentTrustPaths.push((req.params?.trust_folder_path as string | undefined) ?? null);
        if (mode === "cwd_ok") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              approval_id: "apr_trust_cwd",
              decision: "TrustFolderSession",
              accepted: true,
              trusted_folder: "/tmp/proj",
              folder_trusted: true,
            },
          });
        }
        if (mode === "explicit_mismatch") {
          return JSON.stringify({
            jsonrpc: "2.0",
            id: req.id,
            result: {
              approval_id: "apr_trust_explicit",
              decision: "TrustFolderSession",
              accepted: true,
              trusted_folder: "/tmp/proj-b",
              folder_trusted: true,
            },
          });
        }
        return JSON.stringify({
          jsonrpc: "2.0",
          id: req.id,
          result: {
            approval_id: "apr_trust_explicit",
            decision: "TrustFolderSession",
            accepted: true,
          },
        });
      }
      return JSON.stringify({ jsonrpc: "2.0", id: req.id, result: {} });
    },
  });

  // 1. cwd target without target_folder must NOT widen to "/tmp", omits trust_folder_path, consumes daemon canonical "/tmp/proj"
  await g1Store.syncFromDaemon();
  expect(g1Store.pendingApproval()?.targetFolder).toBeNull();
  const ok = await g1Store.submitDecisionViaIpc("TrustFolderSession");
  expect(ok).toBe(true);
  expect(g1Store.pendingApproval()?.status).toBe("trusted_folder");
  expect(g1Store.pendingApproval()?.targetFolder).toBe("/tmp/proj");
  expect(g1Store.authorizedFolders()).toContain("/tmp/proj");
  expect(sentTrustPaths).toEqual([null]);

  // 2. Explicit target_folder mismatch must fail closed
  mode = "explicit_mismatch";
  await g1Store.syncFromDaemon();
  expect(g1Store.pendingApproval()?.targetFolder).toBe("/tmp/proj-a");
  const mismatchRejected = await g1Store.submitDecisionViaIpc("TrustFolderSession");
  expect(mismatchRejected).toBe(false);
  expect(g1Store.pendingApproval()?.status).toBe("pending");
  expect(g1Store.ipcSyncState()).toBe("error");
  expect(g1Store.ipcErrorMessage()).toContain("mismatch");

  // 3. Unconfirmed TrustFolderSession (accepted: true but missing trusted_folder) must fail closed
  mode = "missing_trusted";
  await g1Store.syncFromDaemon();
  const rejected = await g1Store.submitDecisionViaIpc("TrustFolderSession");
  expect(rejected).toBe(false);
  expect(g1Store.pendingApproval()?.status).toBe("pending");
  expect(g1Store.ipcSyncState()).toBe("error");
  expect(g1Store.ipcErrorMessage()).toContain("trusted_folder");
});
