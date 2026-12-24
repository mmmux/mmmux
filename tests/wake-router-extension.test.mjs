import assert from "node:assert/strict";
import test from "node:test";
import {
  bindRunControllerTab,
  createWakeRouterState,
  detectWebChatProvider,
  formatCompactWakeReceipt,
  normalizeTaskStatusEventToWakeEvent,
  routeTaskStatusEventToTab,
  routeWakeEventToTab,
  WAKE_DELIVERY_MODES,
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

test("user binds Gemini, ChatGPT, Claude, or DeepSeek tab as Run controller | Given supported WebChat URLs | When bindRunControllerTab runs | Then all 4 providers bind cleanly and unknown origins fail closed", () => {
  const state = createWakeRouterState();
  for (const [idx, [url, expected]] of [
    ["https://gemini.google.com/app", "gemini"],
    ["https://chatgpt.com/c/123", "chatgpt"],
    ["https://claude.ai/chat/456", "claude"],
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
