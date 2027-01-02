import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import {
  bindRunControllerTab,
  createWakeRouterState,
  detectWebChatProvider,
  formatCompactWakeReceipt,
  normalizeTaskStatusEventToWakeEvent,
  routeTaskStatusEventToTab,
  routeWakeEventToTab,
  WAKE_DELIVERY_MODES,
  WAKE_SCOPED_PROVIDERS,
} from "../extension/wake-router-core.js";

const SAMPLE_WAKE = {
  event_id: "wk_evt_01",
  run_id: "run_alpha",
  task_id: "task_1",
  dispatch_id: "disp_1",
  pane_id: "pane_hc_01",
  device_id: "dev_1",
  outcome: "accepted",
  artifact_head_sha: "24eda63",
  compact_summary: "\u001b[32mAll 12 tests passed\u001b[0m",
  decision_gate: null,
  created_at_ms: 1700000000000,
};

test("user binds a supported WebChat tab as a Run controller | Given the supported providers and both Notion origins | When the tab is bound | Then it routes under the matching provider with default drafts", () => {
  const state = createWakeRouterState();
  for (const [idx, [url, expected]] of [
    ["https://gemini.google.com/app", "gemini"],
    ["https://chatgpt.com/c/123", "chatgpt"],
    ["https://claude.ai/chat/456", "claude"],
    ["https://grok.com/c/123e4567-e89b-12d3-a456-426614174000", "grok"],
    ["https://www.perplexity.ai/search/example-thread", "perplexity"],
    ["https://www.notion.so/ai", "notion"],
    ["https://app.notion.com/ai", "notion"],
    ["https://chat.deepseek.com/a/chat/s/789", "deepseek"],
  ].entries()) {
    assert.equal(detectWebChatProvider(url), expected);
    const res = bindRunControllerTab(state, { runId: `run_${idx}`, tabId: idx + 10, url });
    assert.equal(res.ok, true);
    assert.equal(res.binding.provider, expected);
    assert.equal(res.binding.mode, WAKE_DELIVERY_MODES.SEMI_AUTO_DRAFT);
  }
  const bad = bindRunControllerTab(state, { runId: "run_bad", tabId: 99, url: "https://evil.example/" });
  assert.equal(bad.ok, false);
  assert.equal(bad.error, "unsupported_webchat_provider");
});

test("user keeps wakes in the originally bound thread | Given a Grok project, Perplexity thread, or Notion AI tab | When the tab switches conversations | Then routing rejects the new conversation even if it is idle", () => {
  for (const [url, nextUrl] of [
    ["https://grok.com/project/example?chat=one", "https://grok.com/project/example?chat=two"],
    ["https://www.perplexity.ai/search/one", "https://www.perplexity.ai/search/two"],
    ["https://app.notion.com/ai?threadId=one", "https://app.notion.com/ai?threadId=two"],
  ]) {
    const state = createWakeRouterState();
    bindRunControllerTab(state, { runId: SAMPLE_WAKE.run_id, tabId: 42, url, mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE });
    const idle = { tabId: 42, isGenerating: false, composerEmpty: true, userTyping: false };
    assert.equal(routeWakeEventToTab(state, SAMPLE_WAKE, { ...idle, url: nextUrl }).reason, "controller_tab_mismatch");
    assert.equal(routeWakeEventToTab(state, SAMPLE_WAKE, { ...idle, url, isGenerating: true }).domAction, "prefill_draft");
    assert.equal(routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_evt_02" }, { ...idle, url }).domAction, "insert_and_send");
  }
});

test("user receives WakeEvent in default SemiAutoDraft mode with strict event_id dedupe | Given a bound Claude tab | When routing the same WakeEvent twice | Then first pre-fills compact ANSI-free draft without auto-sending and second is deduped", () => {
  const state = createWakeRouterState();
  bindRunControllerTab(state, { runId: "run_alpha", tabId: 42, url: "https://claude.ai/chat/1" });

  const first = routeWakeEventToTab(state, SAMPLE_WAKE, {
    tabId: 42,
    url: "https://claude.ai/chat/1",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(first.status, "delivered");
  assert.equal(first.domAction, "prefill_draft");
  assert.match(first.compactText, /^\[mmmux wake\] event=wk_evt_01/);
  assert.doesNotMatch(first.compactText, /\u001b/);
  assert.ok(first.action_id.startsWith("wk_act_"));

  const dup = routeWakeEventToTab(state, SAMPLE_WAKE, {
    tabId: 42,
    url: "https://claude.ai/chat/1",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(dup.status, "deduped");
  assert.equal(dup.domAction, "none");
});

test("user enables AutoSendWhenIdle safely without interrupting active generation or typing | Given a bound Gemini tab in AutoSendWhenIdle mode | When generating, user typing, or non-empty composer occurs | Then send is downgraded to skipped_busy and only fires when strictly idle & empty", () => {
  const state = createWakeRouterState();
  bindRunControllerTab(state, {
    runId: "run_alpha",
    tabId: 77,
    url: "https://gemini.google.com/app",
    mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE,
  });

  const busyGen = routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_gen" }, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: true,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(busyGen.status, "skipped_busy");
  assert.equal(busyGen.domAction, "prefill_draft");
  assert.equal(busyGen.downgradedFrom, WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE);

  const busyType = routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_type" }, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: false,
    composerEmpty: false,
    userTyping: true,
  });
  assert.equal(busyType.status, "skipped_busy");
  assert.equal(busyType.domAction, "banner_only");

  const idleOk = routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_idle" }, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(idleOk.status, "delivered");
  assert.equal(idleOk.domAction, "insert_and_send");
  assert.equal(formatCompactWakeReceipt({ ...SAMPLE_WAKE, event_id: "wk_idle" }), idleOk.compactText);

  // Unknown generating/typing flags, switched session URL, or missing tabId must NEVER auto-send
  const unknownState = routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_unk" }, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    composerEmpty: true,
  });
  assert.equal(unknownState.status, "skipped_busy");
  assert.notEqual(unknownState.domAction, "insert_and_send");

  const navigatedSession = routeWakeEventToTab(state, { ...SAMPLE_WAKE, event_id: "wk_nav" }, {
    tabId: 77,
    url: "https://gemini.google.com/app/other-session",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(navigatedSession.status, "failed");
  assert.equal(navigatedSession.reason, "controller_tab_mismatch");

  // Zero-plaintext receipt store: compactText must NOT be retained in state.receipts
  assert.equal(state.receipts.every((r) => !("compactText" in r)), true);

  // Layer 2/3 TaskStatusEvent -> WakeEvent bridge injects safely and preserves idempotency
  const taskEv = {
    event_id: "01944200-0000-7000-8000-000000000099",
    device_id: "dev_1",
    local_seq: 9,
    cloud_cursor: 42,
    task_id: "task_bridge",
    parent_session: "run_alpha",
    channel: "hc",
    target: "w4Y:p2",
    prev_status: "working",
    status: "done",
    status_confidence: "exact",
    payload_mode: "compact_summary_redacted",
    summary: "All tests green (0 failed)",
    completed_at_ms: 1700000099000,
  };
  const norm = normalizeTaskStatusEventToWakeEvent(taskEv);
  assert.equal(norm.outcome, "accepted");
  const bridged = routeTaskStatusEventToTab(state, taskEv, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(bridged.status, "delivered");
  assert.equal(bridged.domAction, "insert_and_send");
  const bridgedDup = routeTaskStatusEventToTab(state, taskEv, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(bridgedDup.status, "deduped");

  // Non-terminal working or unknown statuses MUST NOT map to accepted or auto-send
  assert.equal(normalizeTaskStatusEventToWakeEvent({ ...taskEv, status: "working" }), null);
  assert.equal(normalizeTaskStatusEventToWakeEvent({ ...taskEv, status: "unknown" }), null);
  const nonTerm = routeTaskStatusEventToTab(state, { ...taskEv, event_id: "01944200-0000-7000-8000-000000000100", status: "working" }, {
    tabId: 77,
    url: "https://gemini.google.com/app",
    isGenerating: false,
    composerEmpty: true,
    userTyping: false,
  });
  assert.equal(nonTerm.status, "failed");
  assert.equal(nonTerm.domAction, "none");
});

const backgroundSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");

test("user avoids generic DOM edits on Tier 2 chat pages | Given an outdated or missing provider listener | When the worker probes and delivers a Wake | Then it declines the generic composer fallback", async () => {
  const start = backgroundSource.indexOf("async function probeControllerTabSnapshot(");
  const end = backgroundSource.indexOf("\nconst mmmuxHubWakeBridge =", start);
  assert.ok(start >= 0 && end > start);
  for (const [provider, url] of [
    ["grok", "https://grok.com/"],
    ["perplexity", "https://www.perplexity.ai/"],
    ["notion", "https://app.notion.com/ai"],
    ["deepseek", "https://chat.deepseek.com/"],
    ["doubao", "https://www.doubao.com/chat/"],
  ]) {
    const runtime = {};
    const chrome = {
      runtime,
      tabs: {
        async get() { return { url }; },
        sendMessage(_id, msg, callback) {
          if (msg.type === "mmmux_wake_probe_tab") {
            callback({ url, isGenerating: false, composerEmpty: true, userTyping: false });
          } else {
            runtime.lastError = { message: "Receiving end does not exist" };
            try { callback(); } finally { delete runtime.lastError; }
          }
        },
      },
      scripting: { executeScript() { assert.fail("generic DOM fallback reached"); } },
    };
    const context = vm.createContext({ chrome, WAKE_SCOPED_PROVIDERS, detectWebChatProvider });
    vm.runInContext(backgroundSource.slice(start, end), context);
    const snapshot = await context.probeControllerTabSnapshot(42);
    assert.deepEqual({ ...snapshot }, { tabId: 42, url });
    const delivery = await context.deliverWakeReceiptToTab(42, { domAction: "prefill_draft" }, { provider }, url);
    assert.equal(delivery.reason, "wake_adapter_unavailable");
  }
});

test("user receives foreground agent_settled wake without waiting on a slow background tab | Given handlePushBlock extracted from background.js with a slow background binding ordered before an active foreground binding on the same workspace | When agent_settled arrives | Then the foreground binding runs first and finishes before the background binding settles", async () => {
  const blockStart = backgroundSource.indexOf("async function handlePushBlock(block, streamCtrl = null)");
  const blockEnd = backgroundSource.indexOf("\nasync function onPushHello", blockStart);
  assert.ok(blockStart > 0 && blockEnd > blockStart);

  const callOrder = [];
  let releaseBg = null;
  const fgDone = { value: false };
  const bgKey = "a_bg::ws_demo";
  const fgKey = "z_fg::ws_demo";

  const bindings = {
    [bgKey]: {
      convKey: "https://gemini.google.com/app/bg1",
      workspace_id: "ws_demo",
      last_seen_at: 200,
      execution_state: { state: "background", reachable: true, discarded: false },
    },
    [fgKey]: {
      convKey: "https://gemini.google.com/app/fg1",
      workspace_id: "ws_demo",
      last_seen_at: 100,
      execution_state: { active: true, state: "foreground", reachable: true },
    },
  };

  const ctx = {
    Promise,
    Number,
    String,
    Object,
    Array,
    Math,
    Date,
    JSON,
    pushStream: { ctrl: null, bootId: null },
    controlCenterWorkerInstanceId: "w_1",
    controlCenterSessionEpoch: 1,
    controlCenterSyncSeq: 1,
    broadcastControlMessage: () => {},
    captureControlRequestFence: () => ({}),
    currentStateFetchKey: () => "ep_1",
    isControlRequestFenceCurrent: () => true,
    loadBindings: async () => bindings,
    normalizeWorkspaceId: (b) => b?.workspace_id || "",
    pendingOutputByPane: new Map(),
    pendingKey: (s, p) => `${s}:${p}`,
    refreshAutoBindWatches: async () => {},
    callLog: () => {},
    onPushHello: async () => {},
    onPushWorking: async () => {},
    onPushSettled: async (storeKey) => {
      callOrder.push(storeKey);
      if (storeKey === bgKey) {
        await new Promise((resolve) => { releaseBg = resolve; });
      } else {
        fgDone.value = true;
      }
    },
  };
  vm.createContext(ctx);
  vm.runInContext(backgroundSource.slice(blockStart, blockEnd), ctx);

  const block = [
    "event: agent_settled",
    `data: ${JSON.stringify({ workspace: "ws_demo", pane: "t2m2", status: "done", seq: 5 })}`,
  ].join("\n");

  const fanoutPromise = ctx.handlePushBlock(block);
  await new Promise((resolve) => setImmediate(resolve));

  assert.deepEqual(callOrder, [fgKey, bgKey]);
  assert.equal(fgDone.value, true);
  assert.equal(typeof releaseBg, "function");

  releaseBg();
  await fanoutPromise;
});

test("user retries transient agent_settled failures with bounded backoff and stays fail-closed on attempted or policy refusals | Given onPushWorking, onPushSettled, and settled-wake retry helpers extracted from background.js | When transient failures occur, a new working round arrives, or attempted/uncertain/account_mismatch returns | Then retries run at 3s then 8s without fake green checkmarks until confirmed, working cancels pending retry, and fail-closed refusals never retry", async () => {
  const pushStart = backgroundSource.indexOf("async function onPushHello(");
  const pushEnd = backgroundSource.indexOf("\n// ---- Auto watcher", pushStart);
  const retryStart = backgroundSource.indexOf("const SETTLED_WAKE_RETRY_DELAYS_MS =");
  const retryEnd = backgroundSource.indexOf("\n// #1037:", retryStart);
  assert.ok(pushStart > 0 && pushEnd > pushStart && retryStart > 0 && retryEnd > retryStart);

  const storeKey = "fg::ws_demo";
  const convKey = "https://gemini.google.com/app/fg-retry";
  const bindings = {
    [storeKey]: {
      convKey,
      workspace_id: "ws_demo",
      status: "working",
      pane: "t2m2",
      lastSettle: null,
    },
  };
  const badges = [];
  const hudLast = new Map();
  const timers = [];
  let routeResponses = [];
  let routeCalls = 0;
  let seq = 1;

  const pendingOutput = new Map();
  const ctx = {
    Map,
    Set,
    Number,
    String,
    Object,
    Array,
    Math,
    Date,
    Promise,
    CFG: { wakeTemplate: "wake!" },
    lastIdleNudgeResult: hudLast,
    pendingOutputByPane: pendingOutput,
    pendingKey: (s, p) => `${s}:${p}`,
    loadBindings: async () => bindings,
    mutateBindingsSerialized: async (fn) => {
      const snapshot = { ...bindings };
      const res = fn(snapshot);
      if (res.changed) {
        for (const k of Object.keys(bindings)) delete bindings[k];
        Object.assign(bindings, res.nextBindings);
      }
      return { committed: true, changed: res.changed, result: res.result, bindings };
    },
    normalizeWorkspaceId: (b) => b?.workspace_id || "",
    agentsInWorkspace: () => [],
    workingPaneMap: (b) => { if (!b.workingPanes) b.workingPanes = {}; return b.workingPanes; },
    syntheticWorkingAgents: () => [],
    decideWorkspaceWake: (prev, kind, data) => {
      if (kind === "settled") {
        return { wake: true, kind: "round", status: "done", lastSettle: { seq: data.seq }, working_count: 0 };
      }
      return { wake: false, kind: "none", status: "working", lastSettle: prev.lastSettle, working_count: 1 };
    },
    automationEnabledForBinding: () => true,
    armProgressTimer: () => {},
    clearProgressTimer: () => {},
    routeAgentTaskInboxWake: async () => ({ matched: false }),
    bindingDeliveryConvKey: (b) => b?.convKey || "",
    bindingOwningAccountRef: () => null,
    supervisorCarry: () => null,
    runGoalSupervisor: async () => false,
    defaultWakeTemplate: () => "wake!",
    defaultPartialTemplate: () => "partial!",
    rememberIdleNudge: (k, v) => { hudLast.set(k, v); return v; },
    setActionBadge: (text) => { badges.push(text); },
    callLog: () => {},
    setInterval,
    clearInterval,
    setTimeout: (fn, ms) => {
      const rec = { fn, ms, cleared: false };
      timers.push(rec);
      return rec;
    },
    clearTimeout: (rec) => { if (rec) rec.cleared = true; },
    routeWake: async () => {
      routeCalls += 1;
      return routeResponses.shift() || { ok: true };
    },
  };
  vm.createContext(ctx);
  vm.runInContext(
    `${backgroundSource.slice(pushStart, pushEnd)}\n${backgroundSource.slice(retryStart, retryEnd)}`,
    ctx,
  );

  // Scenario A: transient failures -> bounded retries (3000ms -> 8000ms) -> success
  routeResponses = [
    { ok: false, reason: "identity_unobserved" },
    { ok: false, blocked: "composer-busy" },
    { ok: true },
  ];
  pendingOutput.set(`${storeKey}:t2m2`, "done");
  await ctx.onPushSettled(storeKey, { workspace: "ws_demo", pane: "t2m2", status: "done", seq: seq++ });
  assert.equal(badges.includes("✓"), false);
  assert.equal(badges.at(-1), "!");
  assert.equal(hudLast.get(convKey)?.reason, "wake_failed");
  assert.equal(timers.length, 1);
  assert.equal(timers[0].ms, 3000);

  timers[0].fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(badges.includes("✓"), false);
  assert.equal(timers.length, 2);
  assert.equal(timers[1].ms, 8000);

  timers[1].fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(badges.at(-1), "✓");
  assert.equal(hudLast.has(convKey), false);
  assert.equal(routeCalls, 3);

  // Scenario B: new onPushWorking cancels pending retry
  timers.length = 0;
  bindings[storeKey].status = "working";
  pendingOutput.set(`${storeKey}:t2m2`, "done");
  routeResponses = [{ ok: false, blocked: "user-typing" }];
  await ctx.onPushSettled(storeKey, { workspace: "ws_demo", pane: "t2m2", status: "done", seq: seq++ });
  assert.equal(timers.length, 1);
  assert.equal(timers[0].cleared, false);
  await ctx.onPushWorking(storeKey, { workspace: "ws_demo", pane: "t2m2", agent: "codex" });
  assert.equal(timers[0].cleared, true);

  // Scenario C: Fail-closed refusals never schedule retries or paint green checkmark
  for (const refused of [
    { ok: false, attempted: true, error: "submit-failed" },
    { ok: false, uncertain: true, blocked: "submit-uncertain" },
    { ok: false, reason: "account_mismatch" },
  ]) {
    timers.length = 0;
    badges.length = 0;
    bindings[storeKey].status = "working";
    pendingOutput.set(`${storeKey}:t2m2`, "done");
    routeResponses = [refused];
    await ctx.onPushSettled(storeKey, { workspace: "ws_demo", pane: "t2m2", status: "done", seq: seq++ });
    assert.equal(timers.length, 0, `must not retry ${JSON.stringify(refused)}`);
    assert.equal(badges.includes("✓"), false);
  }
});
