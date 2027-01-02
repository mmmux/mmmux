import { expect, test } from "nsh/test";
import { drawTerminalCanvas } from "./components/TerminalCanvas";
import { formatCommunicationAge } from "./i18n";
import { classifyTransportPath } from "./state";
import { openTray } from "./test-tray";
import { neutralTokens } from "./ui/tokens";
import {
  applyDirtyRowPatch,
  buildExternalAttachCommand,
  buildSessionGraphTree,
  classifyAttachErrorReason,
  createEmptyTerminalBuffer,
  createInMemoryWorkbenchPort,
  createWorkbenchStore,
  dispatchMmmuxDeepLink,
  encodeKeyEventToTerminalBytes,
  groupDelegatedWorkersByParent,
  groupRadarSessions,
  isDetachShortcut,
  parseMmmuxDeepLink,
  resolveVtColor,
  verifySessionIdentityFingerprint,
  type SessionEdgeRecord,
  type SessionNodeRecord,
} from "./workbench";

function makeNode(
  sessionId: string,
  kernel: string,
  execStatus: string,
  updatedAtMs: number,
  deviceId = "mac-a",
  enrollmentMode = "direct_enrolled",
): SessionNodeRecord {
  return {
    session_id: sessionId,
    device_id: deviceId,
    kernel,
    native_id: sessionId.split(":")[1] ?? sessionId,
    enrollment_mode: enrollmentMode,
    workspace_label: "mmmux",
    agent_kind: "codex",
    title: `Title ${sessionId}`,
    lifecycle_state: execStatus === "blocked" ? "blocked" : "active",
    exec_status: execStatus,
    status_confidence: "native",
    compact_summary: `summary ${sessionId}`,
    created_at_ms: 1_700_000_000_000,
    updated_at_ms: updatedAtMs,
  };
}

test("2.2.0-neutral tokens enforce <= 10% status soft tints and pure neutral surfaces", () => {
  expect(neutralTokens.version).toBe("2.2.0-neutral");
  expect(neutralTokens.light.canvas).toBe("#f5f6f7");
  expect(neutralTokens.light.surface).toBe("#ffffff");
  expect(neutralTokens.dark.canvas).toBe("#0e1012");
  expect(neutralTokens.dark.surface).toBe("#181b1f");
  for (const mode of ["light", "dark"] as const) {
    const status = neutralTokens[mode].status;
    for (const soft of [status.workingSoft, status.doneSoft, status.blockedSoft, status.alertSoft]) {
      const m = /^rgba\(\s*\d+,\s*\d+,\s*\d+,\s*([0-9.]+)\s*\)$/.exec(soft);
      expect(m).not.toBeNull();
      const alpha = Number(m![1]);
      expect(alpha).toBeGreaterThan(0);
      expect(alpha).toBeLessThanOrEqual(0.1);
    }
  }
});

test("radar groups pin Needs input top -> Working -> Done -> Idle and filter by device and kernel", () => {
  const nodes: SessionNodeRecord[] = [
    makeNode("hc:t1", "hc", "idle", 10, "mac-a"),
    makeNode("rex:b1", "rex", "working", 20, "mac-a"),
    makeNode("tmux:%9", "tmux", "blocked", 30, "mac-b", "bridged_via_hc"),
    makeNode("mm_native:p1", "mm_native", "done", 40, "mac-a"),
    makeNode("hc:t2", "hc", "blocked", 50, "mac-a"),
  ];

  const all = groupRadarSessions(nodes);
  expect(all.needsInput.map((n) => n.session_id)).toEqual(["hc:t2", "tmux:%9"]);
  expect(all.working.map((n) => n.session_id)).toEqual(["rex:b1"]);
  expect(all.done.map((n) => n.session_id)).toEqual(["mm_native:p1"]);
  expect(all.idle.map((n) => n.session_id)).toEqual(["hc:t1"]);

  const onlyTmux = groupRadarSessions(nodes, { kernel: "tmux" });
  expect(onlyTmux.needsInput.map((n) => n.session_id)).toEqual(["tmux:%9"]);
  expect(onlyTmux.working.length).toBe(0);

  const onlyMacA = groupRadarSessions(nodes, { deviceId: "mac-a" });
  expect(onlyMacA.needsInput.map((n) => n.session_id)).toEqual(["hc:t2"]);
});

test("buildSessionGraphTree produces indented parent-child order and handles cycles safely", () => {
  const nodes = [
    makeNode("hc:root", "hc", "working", 100),
    makeNode("rex:child", "rex", "blocked", 200),
    makeNode("tmux:%3", "tmux", "working", 150, "mac-b", "bridged_via_hc"),
  ];
  const edges: SessionEdgeRecord[] = [
    {
      edge_id: "e0",
      from_node_id: "bot:mira",
      from_node_kind: "local_bot",
      to_node_id: "hc:root",
      to_node_kind: "session",
      edge_kind: "controlled_by",
      created_at_ms: 1,
      last_active_at_ms: 2,
    },
    {
      edge_id: "e1",
      from_node_id: "hc:root",
      from_node_kind: "session",
      to_node_id: "rex:child",
      to_node_kind: "session",
      edge_kind: "spawned_by",
      created_at_ms: 2,
      last_active_at_ms: 3,
    },
    // Deliberate cycle edge back to root
    {
      edge_id: "e2",
      from_node_id: "rex:child",
      from_node_kind: "session",
      to_node_id: "hc:root",
      to_node_kind: "session",
      edge_kind: "communicates_with",
      created_at_ms: 3,
      last_active_at_ms: 4,
    },
  ];

  const tree = buildSessionGraphTree(nodes, edges);
  expect(tree.length).toBe(3);
  expect(tree.some((item) => item.depth === 1)).toBe(true);
});

test("directed handoffs show peer, count and time and locate the peer without changing ancestry", async () => {
  const parent = makeNode("hc:parent", "hc", "working", 10);
  const worker = { ...makeNode("rex:worker", "rex", "working", 20), title: "Implementation worker" };
  const reviewer = { ...makeNode("tmux:%3", "tmux", "idle", 30, "mac-b"), title: "Reviewer" };
  const workerId = worker.session_id;
  const reviewerId = reviewer.session_id;
  const now = 1_700_000_000_000;
  const sent: SessionEdgeRecord = {
    edge_id: "sent",
    edge_kind: "communicates_with",
    from_node_id: workerId,
    from_node_kind: "session",
    to_node_id: reviewerId,
    to_node_kind: "session",
    created_at_ms: now - 180_000,
    last_active_at_ms: now - 120_000,
    metadata_json: JSON.stringify({ msg_count: 3, last_msg_at_ms: now - 120_000, char_len: 17 }),
  };
  const wb = createWorkbenchStore(createInMemoryWorkbenchPort({
    nodes: [parent, worker, reviewer],
    edges: [
      { ...sent, edge_id: "spawn", edge_kind: "spawned_by", from_node_id: parent.session_id, to_node_id: workerId },
      sent,
      { ...sent, edge_id: "reply", from_node_id: reviewerId, to_node_id: workerId, metadata_json: "{broken", last_active_at_ms: now - 60_000 },
      { ...sent, edge_id: "unavailable", from_node_id: "hc:ended", to_node_id: workerId, last_active_at_ms: now - 180_000, metadata_json: null },
    ],
  }));
  await wb.refresh();
  const [reply, handoff, unavailable] = wb.sessionCommunications(workerId);
  expect([reply.direction, reply.messageCount, reply.lastMessageAtMs]).toEqual(["inbound", null, now - 60_000]);
  expect(handoff).toEqual({ edgeId: "sent", direction: "outbound", peerId: reviewerId, peerLabel: "Reviewer", peerInTree: true, messageCount: 3, lastMessageAtMs: now - 120_000 });
  expect(unavailable.peerInTree).toBe(false);
  expect(wb.sessionCommunications(reviewerId)[1].direction).toBe("inbound");
  expect(formatCommunicationAge("en", handoff.lastMessageAtMs, now)).toBe("2m ago");
  expect(formatCommunicationAge("zh-CN", handoff.lastMessageAtMs, now)).toBe("2 分钟前");

  wb.kernelFilter.set("rex");
  wb.deviceFilter.set("mac-a");
  wb.centerMode.set("terminal");
  wb.locateInTree(handoff.peerId);
  expect(wb.centerMode()).toBe("graph");
  expect(wb.selectedSessionId()).toBe(reviewerId);
  expect(wb.kernelFilter()).toBe("all");
  expect(wb.deviceFilter()).toBe("all");
  const tree = wb.graphTree();
  expect(tree.find((entry) => entry.node.session_id === workerId)?.depth).toBe(1);
  expect(tree.find((entry) => entry.node.session_id === reviewerId)?.depth).toBe(0);
});

test("applyDirtyRowPatch updates single rows, resizes, and drawTerminalCanvas renders runs and cursor", () => {
  const empty = createEmptyTerminalBuffer(20, 4);
  const full = applyDirtyRowPatch(empty, {
    cols: 20,
    rows: 4,
    cursor_row: 0,
    cursor_col: 5,
    cursor_visible: true,
    full_redraw: true,
    revision: 1,
    dirty_rows: [
      {
        row: 0,
        runs: [
          {
            col: 0,
            text: "HELLO",
            attrs: { bold: true, underline: true, inverse: true, fg: { kind: "rgb", r: 10, g: 200, b: 120 }, bg: { kind: "default" } },
          },
        ],
      },
    ],
    osc7501: { status: "working", summary: "compiling" },
  });
  expect(full.rowRuns[0][0].text).toBe("HELLO");
  expect(full.osc7501?.status).toBe("working");

  const partial = applyDirtyRowPatch(full, {
    cols: 20,
    rows: 4,
    cursor_row: 2,
    cursor_col: 2,
    cursor_visible: true,
    full_redraw: false,
    revision: 2,
    dirty_rows: [
      {
        row: 2,
        runs: [{ col: 0, text: "OK", attrs: { fg: { kind: "indexed", index: 196 }, bg: { kind: "default" } } }],
      },
    ],
  });
  expect(partial.rowRuns[0][0].text).toBe("HELLO");
  expect(partial.rowRuns[2][0].text).toBe("OK");
  expect(partial.osc7501?.status).toBe("working");
  expect(resolveVtColor({ kind: "indexed", index: 196 }, "dark", true)).toContain("rgb(");

  const rects: Array<[number, number, number, number]> = [];
  const texts: string[] = [];
  drawTerminalCanvas(
    {
      fillStyle: "",
      font: "",
      textBaseline: "top",
      fillRect: (x, y, w, h) => rects.push([Number(x), Number(y), Number(w), Number(h)]),
      fillText: (text) => texts.push(text),
    },
    { width: 320, height: 120 },
    partial,
    "dark",
    true,
  );
  expect(texts).toContain("HELLO");
  expect(texts).toContain("OK");
  // Background + inverse box + underline + cursor block >= 4 rects.
  expect(rects.length).toBeGreaterThanOrEqual(4);
});

test("keyboard encoding and external terminal commands handle Ctrl+\\ detach and all kernels", () => {
  const noMod = { control: false, alt: false, shift: false, platform: false, altGraph: false };
  expect(encodeKeyEventToTerminalBytes({ key: "Enter", modifiers: noMod })).toBe("\r");
  expect(encodeKeyEventToTerminalBytes({ key: "ArrowUp", modifiers: noMod })).toBe("\x1b[A");
  expect(encodeKeyEventToTerminalBytes({ key: "c", modifiers: { ...noMod, control: true } })).toBe("\x03");
  expect(isDetachShortcut({ key: "\\", modifiers: { ...noMod, control: true } })).toBe(true);
  expect(encodeKeyEventToTerminalBytes({ key: "\\", modifiers: { ...noMod, control: true } })).toBeNull();

  expect(buildExternalAttachCommand({ session_id: "hc:t1", kernel: "hc", native_id: "t1" })).toBe("hc attach t1");
  expect(buildExternalAttachCommand({ session_id: "rex:b1", kernel: "rex", native_id: "b1" })).toBe("rex attach b1");
  expect(buildExternalAttachCommand({ session_id: "tmux:%4", kernel: "tmux", native_id: "%4" })).toBe("tmux attach-session -t %4");
  expect(buildExternalAttachCommand({ session_id: "mm_native:p1", kernel: "mm_native", native_id: "p1" })).toBe("mm attach mm_native:p1");
});

test("workbench store coordinates graph actions, writer lease, PTY patches, and external jump", async () => {
  const port = createInMemoryWorkbenchPort({
    cursor: 7,
    nodes: [
      makeNode("hc:t1", "hc", "working", 100),
      makeNode("tmux:%9", "tmux", "blocked", 200, "remote-1", "bridged_via_hc"),
    ],
    edges: [
      {
        edge_id: "e1",
        from_node_id: "hc:t1",
        from_node_kind: "session",
        to_node_id: "tmux:%9",
        to_node_kind: "session",
        edge_kind: "spawned_by",
        created_at_ms: 1,
        last_active_at_ms: 2,
      },
    ],
    pending_approvals: [
      {
        approval_id: "apr_wb_1",
        device_id: "remote-1",
        tool: "mmmux_exec",
        target: "cargo test",
        expires_at_unix: Math.floor(Date.now() / 1000) + 120,
      },
    ],
  });
  const wb = createWorkbenchStore(port);
  await wb.refresh();
  expect(wb.nodes().length).toBe(2);
  expect(wb.radarGroups().needsInput[0].session_id).toBe("tmux:%9");

  await wb.actOnSession({ session_id: "tmux:%9", action: "approve", payload: { approval_id: "apr_wb_1" } });
  expect(port.actions.length).toBe(1);
  expect(wb.pendingApprovals().length).toBe(0);

  wb.acquireWriterLease("hc:t1");
  expect(wb.centerMode()).toBe("terminal");
  expect(wb.writerLeaseHeld()).toBe(true);
  expect(wb.terminalBuffer().rowRuns[0][0].text).toBe("$ hc:t1");

  expect(await wb.sendTerminalInput("pwd\r")).toBe(true);
  expect(port.inputs).toEqual(["pwd\r"]);

  await wb.resizeTerminal(100, 32);
  expect(port.resizes).toEqual([{ cols: 100, rows: 32 }]);

  await wb.releaseWriterLease();
  expect(wb.writerLeaseHeld()).toBe(false);

  const cmd = wb.openExternalTerminal(wb.nodes()[1]);
  expect(cmd).toBe("tmux attach-session -t %9");
  expect(port.externalCommands).toEqual(["tmux attach-session -t %9"]);

  await wb.detachTerminal();
  expect(wb.attachStatus()).toBe("idle");
});

test("main workbench window renders radar, SessionGraph, approvals, and terminal canvas cleanly", async () => {
  const app = await openTray({ width: 1200, height: 780, platform: "macos" });
  await app.press("多内核工作台");
  expect(app.texts()).toContain("多内核工作台");
  expect(app.texts()).toContain("拓扑树");
  expect(app.texts()).toContain("审批与纠偏");
  expect(app.texts()).toContain("真终端");
  expect(app.texts()).toContain("全局急停 (Kill Switch)");
  await app.press("审批与纠偏");
  expect(app.texts()).toContain("结构化纠偏 / 指令派发");
  await app.press("真终端");
  expect(app.texts()).toContain("终端逃生舱");
  expect(app.texts()).toContain("外部终端打开");
  expect(app.texts()).toContain("获取写租约");
  expect(app.texts()).toContain("Relay WSS");
  expect(app.texts()).toContain("-- ms");
});

test("mmmux://workbench deep-link parsing decodes %2F, %3A, %25 across all 4 kernels and rejects malformed URLs", () => {
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=hc%3Amacmini%2Ft143")).toEqual({
    kind: "workbench",
    sessionId: "hc:macmini/t143",
  });
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=tmux%3A%250")).toEqual({
    kind: "workbench",
    sessionId: "tmux:%0",
  });
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=mm_native%3Apty_42")).toEqual({
    kind: "workbench",
    sessionId: "mm_native:pty_42",
  });
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=rex%3Asess-9")).toEqual({
    kind: "workbench",
    sessionId: "rex:sess-9",
  });
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=hc:macmini/t143")).toEqual({
    kind: "workbench",
    sessionId: "hc:macmini/t143",
  });
  expect(parseMmmuxDeepLink("mmmux://workbench")).toEqual({
    kind: "workbench",
    sessionId: null,
  });
  expect(parseMmmuxDeepLink("mmmux://guard?approval_id=apr_99")).toEqual({
    kind: "guard",
    approvalId: "apr_99",
  });

  // Malformed or disallowed URLs fail closed.
  expect(parseMmmuxDeepLink("https://mmmux.com/workbench?session_id=hc:t1")).toBeNull();
  expect(parseMmmuxDeepLink("mmmux://guard?approval_id=apr_99&action=allow")).toBeNull();
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=%ZZ")).toBeNull();
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=")).toBeNull();
  expect(parseMmmuxDeepLink("mmmux://workbench?session_id=unknown:1")).toBeNull();
  expect(parseMmmuxDeepLink("mmmux://other?session_id=hc:t1")).toBeNull();

  const seen: string[] = [];
  dispatchMmmuxDeepLink("mmmux://workbench?session_id=tmux%3A%250", {
    onGuard: (id) => seen.push(`guard:${id}`),
    onWorkbench: (sid) => seen.push(`wb:${sid}`),
  });
  dispatchMmmuxDeepLink("mmmux://guard?approval_id=apr_7", {
    onGuard: (id) => seen.push(`guard:${id}`),
    onWorkbench: (sid) => seen.push(`wb:${sid}`),
  });
  expect(seen).toEqual(["wb:tmux:%0", "guard:apr_7"]);
});

test("mmmux://workbench deep-link wakes main window, selects decoded session, and opens terminal view", async () => {
  // Cold launch via urlScheme (delivered through nsh.json schemes -> UrlScheme.on("open")).
  const app = await openTray({
    width: 1200,
    height: 780,
    platform: "macos",
    urlScheme: "mmmux://workbench?session_id=hc%3Amacmini%2Ft143",
  });
  expect(app.texts()).toContain("多内核工作台");
  expect(app.texts()).toContain("终端逃生舱");
  expect(app.texts()).toContain("hc:macmini/t143");

  // Warm launch delivery while running (decodes %3A and %25 for tmux:%0).
  await app.openWithUrl("mmmux://workbench?session_id=tmux%3A%250");
  expect(app.texts()).toContain("终端逃生舱");
  expect(app.texts()).toContain("tmux:%0");
});

test("classifyTransportPath distinguishes LAN Direct, P2P UDP, and Relay WSS with RTT formatting", () => {
  expect(classifyTransportPath("direct_p2_p_promoted", 2.4, 48)).toEqual({
    label: "LAN Direct",
    rttMs: 2.4,
    rttText: "2.4ms",
    tone: "done",
  });
  expect(classifyTransportPath("direct_p2p_promoted", 18.2, 55)).toEqual({
    label: "P2P UDP",
    rttMs: 18.2,
    rttText: "18ms",
    tone: "done",
  });
  expect(classifyTransportPath("direct_p2p_promoted", 12, 55, "lan_private").label).toBe("LAN Direct");
  expect(classifyTransportPath("relay_wss_active", null, 42)).toEqual({
    label: "Relay WSS",
    rttMs: 42,
    rttText: "42ms",
    tone: "neutral",
  });
  expect(classifyTransportPath("relay_wss_active", null, 380)).toEqual({
    label: "Relay WSS",
    rttMs: 380,
    rttText: "380ms",
    tone: "blocked",
  });
  expect(classifyTransportPath("parallel_direct_probe", null, null)).toEqual({
    label: "Relay WSS",
    rttMs: null,
    rttText: "-- ms",
    tone: "working",
  });
});

test("5-step delegated worker acceptance scenario: strict spawned_by grouping, read-only default, detach/reopen, parent closed survival, 3 unreachable states, and pane identity fingerprint", async () => {
  // Parent chat delegates a test runner + an ACP reviewer; a third unrelated session
  // shares the exact same title and workspace_label but has NO spawned_by edge.
  const testWorker: SessionNodeRecord = {
    ...makeNode("hc:t101", "hc", "working", 2000, "dev_mac_a"),
    title: "cargo test --workspace",
    agent_kind: "codex",
    workspace_label: "mmmux",
    created_at_ms: 1001,
  };
  const acpReviewer: SessionNodeRecord = {
    ...makeNode("hc:t102", "hc", "blocked", 2100, "dev_mac_a"),
    title: "ACP PR review",
    agent_kind: "claude",
    workspace_label: "mmmux",
    created_at_ms: 1002,
  };
  const unrelatedSameTitle: SessionNodeRecord = {
    ...makeNode("hc:t199", "hc", "working", 2200, "dev_mac_a"),
    title: "cargo test --workspace",
    agent_kind: "codex",
    workspace_label: "mmmux",
    created_at_ms: 1099,
  };

  // Parent chat ("chat:parent_1") is already closed (absent from live nodes),
  // but spawned_by edges preserve exact parent grouping.
  const edges: SessionEdgeRecord[] = [
    {
      edge_id: "e_spawn_1",
      from_node_id: "chat:parent_1",
      from_node_kind: "webchat",
      to_node_id: "hc:t101",
      to_node_kind: "session",
      edge_kind: "spawned_by",
      created_at_ms: 1001,
      last_active_at_ms: 2000,
    },
    {
      edge_id: "e_spawn_2",
      from_node_id: "chat:parent_1",
      from_node_kind: "webchat",
      to_node_id: "hc:t102",
      to_node_kind: "session",
      edge_kind: "spawned_by",
      created_at_ms: 1002,
      last_active_at_ms: 2100,
    },
  ];

  // Step 2: Strict spawned_by grouping; never infers ancestry from title/cwd; parent closed stays reachable.
  const organized = groupDelegatedWorkersByParent([testWorker, acpReviewer, unrelatedSameTitle], edges);
  expect(organized.groups).toHaveLength(1);
  expect(organized.groups[0].parentId).toBe("chat:parent_1");
  expect(organized.groups[0].parentClosed).toBe(true);
  expect(organized.groups[0].workers.map((w) => w.node.session_id)).toEqual(["hc:t101", "hc:t102"]);
  expect(organized.unlinked.map((n) => n.session_id)).toEqual(["hc:t199"]);

  let attachCount = 0;
  let lastReadOnly: boolean | null = null;
  const basePort = createInMemoryWorkbenchPort({
    nodes: [testWorker, acpReviewer, unrelatedSameTitle],
    edges,
  });
  const port = {
    ...basePort,
    attachPty(
      req: { session_id: string; device_id?: string; read_only: boolean; cols: number; rows: number; attach_id?: string },
      onEvent: Parameters<typeof basePort.attachPty>[1],
      onExit: Parameters<typeof basePort.attachPty>[2],
    ) {
      attachCount += 1;
      lastReadOnly = req.read_only;
      return basePort.attachPty(req, onEvent, onExit);
    },
  };

  const wb = createWorkbenchStore(port);
  await wb.refresh();

  // Needs input -> locate back to tree node.
  wb.locateInTree("hc:t102");
  expect(wb.centerMode()).toBe("graph");
  expect(wb.selectedSessionId()).toBe("hc:t102");
  expect(wb.highlightedTreeSessionId()).toBe("hc:t102");

  // Step 3: Default open is read-only; input rejected until explicit writer lease.
  wb.openWorkerReadOnly("hc:t101");
  expect(lastReadOnly).toBe(true);
  expect(wb.writerLeaseHeld()).toBe(false);
  expect(await wb.sendTerminalInput("ls\r")).toBe(false);

  // Detach leaves worker running (no stop/kill action dispatched) & reopen hits same execution.
  await wb.detachTerminal();
  expect(basePort.actions).toHaveLength(0);
  wb.openWorkerReadOnly("hc:t101");
  expect(attachCount).toBe(2);
  expect(wb.attachStatus()).toBe("open");

  // Explicit Take Writer Lease upgrades to read-write.
  wb.acquireWriterLease("hc:t101");
  expect(lastReadOnly).toBe(false);
  expect(wb.writerLeaseHeld()).toBe(true);
  expect(await wb.sendTerminalInput("echo ok\r")).toBe(true);
  expect(basePort.inputs).toEqual(["echo ok\r"]);

  // Step 5: Identity fingerprint `(session_id, native_id, created_at_ms)` blocks reused pane ID.
  expect(verifySessionIdentityFingerprint({ session_id: "hc:t101", native_id: "t101", created_at_ms: 1001 }, testWorker)).toBe(true);
  const reusedPane: SessionNodeRecord = { ...testWorker, created_at_ms: 99999 };
  wb.nodes.set([reusedPane, acpReviewer, unrelatedSameTitle]);
  wb.openWorkerReadOnly("hc:t101");
  expect(wb.attachStatus()).toBe("closed");
  expect(wb.unreachableReason()).toBe("terminal_unavailable");
  expect(wb.error()).toContain("pane_identity_mismatch");

  // Step 5: Distinguish device_offline / terminal_unavailable / access_denied.
  expect(classifyAttachErrorReason("device_offline", "peer disconnected")).toBe("device_offline");
  expect(classifyAttachErrorReason("not_found", "terminal removed or history expired")).toBe("terminal_unavailable");
  expect(classifyAttachErrorReason("access_denied", "kill_switch engaged")).toBe("access_denied");
});
