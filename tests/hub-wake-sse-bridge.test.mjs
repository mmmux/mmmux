import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import http from "node:http";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  createHubWakeBridge,
  parseSseChunk,
  validateHubWakeBaseUrl,
} from "../extension/background/hub-wake-sse.js";
import {
  WAKE_DELIVERY_MODES,
  bindRunControllerTab,
  createWakeRouterState,
} from "../extension/wake-router-core.js";

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");

async function waitFor(predicate, timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((r) => setTimeout(r, 20));
  }
  throw new Error("timed out waiting for condition");
}

test("user receives Hub SSE terminal and blocked events into SemiAutoDraft and AutoSendWhenIdle | Given a real local HTTP SSE server and bound WebChat tab | When terminal done and blocked events stream over SSE | Then SemiAutoDraft pre-fills, AutoSendWhenIdle sends only when strictly idle, and busy downgrades cleanly", async () => {
  const seenCursors = [];
  const srv = http.createServer((req, res) => {
    const u = new URL(req.url, "http://127.0.0.1");
    seenCursors.push(u.searchParams.get("since_cursor"));
    res.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
      connection: "keep-alive",
    });
    res.write(": ping\n\n");
    res.write(
      `id: 1\nevent: task_status\ndata: ${JSON.stringify({
        event_id: "evt_sse_work_1",
        device_id: "dev_1",
        local_seq: 1,
        cloud_cursor: 1,
        task_id: "tsk_1",
        parent_session: "run_1",
        channel: "hc",
        target: "p1",
        prev_status: "idle",
        status: "working",
        status_confidence: "exact",
        payload_mode: "compact_summary_redacted",
        summary: "working",
        completed_at_ms: 1700000000001,
      })}\n\n`,
    );
    res.write(
      `id: 2\nevent: task_status\ndata: ${JSON.stringify({
        event_id: "evt_sse_done_2",
        device_id: "dev_1",
        local_seq: 2,
        cloud_cursor: 2,
        task_id: "tsk_1",
        parent_session: "run_1",
        channel: "hc",
        target: "p1",
        prev_status: "working",
        status: "done",
        status_confidence: "exact",
        payload_mode: "compact_summary_redacted",
        summary: "build passed",
        completed_at_ms: 1700000000002,
      })}\n\n`,
    );
    res.write(
      `id: 3\nevent: task_status\ndata: ${JSON.stringify({
        event_id: "evt_sse_blk_3",
        device_id: "dev_1",
        local_seq: 3,
        cloud_cursor: 3,
        task_id: "tsk_2",
        parent_session: "run_2",
        channel: "hc",
        target: "p2",
        prev_status: "working",
        status: "blocked",
        status_confidence: "exact",
        payload_mode: "compact_summary_redacted",
        summary: "approve choice A/B",
        completed_at_ms: 1700000000003,
      })}\n\n`,
    );
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  try {
    const wakeState = createWakeRouterState();
    bindRunControllerTab(wakeState, {
      runId: "run_1",
      tabId: 101,
      url: "https://chatgpt.com/c/abc",
      mode: WAKE_DELIVERY_MODES.SEMI_AUTO_DRAFT,
    });
    bindRunControllerTab(wakeState, {
      runId: "run_2",
      tabId: 102,
      url: "https://gemini.google.com/app",
      mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE,
    });

    const delivered = [];
    const bridge = createHubWakeBridge({
      wakeState,
      getTabSnapshot: async (tabId) => {
        if (tabId === 101) {
          return {
            url: "https://chatgpt.com/c/abc",
            isGenerating: false,
            composerEmpty: true,
            userTyping: false,
          };
        }
        return {
          url: "https://gemini.google.com/app",
          isGenerating: true,
          composerEmpty: true,
          userTyping: false,
        };
      },
      executeDomAction: async (tabId, receipt) => {
        delivered.push({ tabId, domAction: receipt.domAction, status: receipt.status, text: receipt.compactText });
      },
    });

    const cfgRes = bridge.configure({
      hubBaseUrl: `http://127.0.0.1:${port}`,
      tenantId: "ten_e2e",
      bearerToken: "mmx_pat_test_token",
      enabled: true,
      sinceCursor: 0,
    });
    assert.equal(cfgRes.ok, true);

    await waitFor(() => delivered.length === 2);
    bridge.stop();

    assert.equal(seenCursors[0], "0");
    assert.equal(bridge.getStatus().lastCursor, 3);
    assert.equal(delivered[0].tabId, 101);
    assert.equal(delivered[0].domAction, "prefill_draft");
    assert.equal(delivered[0].status, "delivered");
    assert.match(delivered[0].text, /build passed/);

    // Blocked event while generating downgrades AutoSendWhenIdle -> skipped_busy prefill_draft
    assert.equal(delivered[1].tabId, 102);
    assert.equal(delivered[1].status, "skipped_busy");
    assert.equal(delivered[1].domAction, "prefill_draft");
    assert.match(delivered[1].text, /gate=option_select/);
  } finally {
    srv.closeAllConnections?.();
    await new Promise((r) => srv.close(r));
  }
});

test("user recovers SSE stream with cursor resume and error isolation | Given a dropping SSE server and throwing tab probe or DOM hook | When stream reconnects and receives malformed or failing events | Then reconnect uses since_cursor without duplicate deliveries and stream stays healthy", async () => {
  let connCount = 0;
  const cursorsSeen = [];
  const srv = http.createServer((req, res) => {
    connCount += 1;
    const u = new URL(req.url, "http://127.0.0.1");
    cursorsSeen.push(u.searchParams.get("since_cursor"));
    res.writeHead(200, { "content-type": "text/event-stream" });
    if (connCount === 1) {
      res.write("data: {bad-json\n\n");
      res.write(
        `id: 10\ndata: ${JSON.stringify({
          event_id: "evt_rec_10",
          device_id: "dev_1",
          local_seq: 10,
          cloud_cursor: 10,
          task_id: "tsk_rec",
          parent_session: "run_rec",
          channel: "hc",
          target: "p1",
          prev_status: "working",
          status: "done",
          status_confidence: "exact",
          payload_mode: "compact_summary_redacted",
          summary: "first",
          completed_at_ms: 1700000000010,
        })}\n\n`,
      );
      res.end();
      return;
    }
    // Replay evt_rec_10 + deliver new evt_rec_11
    res.write(
      `id: 10\ndata: ${JSON.stringify({
        event_id: "evt_rec_10",
        device_id: "dev_1",
        local_seq: 10,
        cloud_cursor: 10,
        task_id: "tsk_rec",
        parent_session: "run_rec",
        channel: "hc",
        target: "p1",
        prev_status: "working",
        status: "done",
        status_confidence: "exact",
        payload_mode: "compact_summary_redacted",
        summary: "first",
        completed_at_ms: 1700000000010,
      })}\n\n`,
    );
    res.write(
      `id: 11\ndata: ${JSON.stringify({
        event_id: "evt_rec_11",
        device_id: "dev_1",
        local_seq: 11,
        cloud_cursor: 11,
        task_id: "tsk_rec",
        parent_session: "run_rec",
        channel: "hc",
        target: "p1",
        prev_status: "working",
        status: "done",
        status_confidence: "exact",
        payload_mode: "compact_summary_redacted",
        summary: "second",
        completed_at_ms: 1700000000011,
      })}\n\n`,
    );
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  try {
    const wakeState = createWakeRouterState();
    bindRunControllerTab(wakeState, {
      runId: "run_rec",
      tabId: 201,
      url: "https://claude.ai/chat/1",
      mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE,
    });

    const deliveredIds = [];
    const bridge = createHubWakeBridge({
      wakeState,
      setTimer: (fn) => setTimeout(fn, 15),
      getTabSnapshot: async () => ({
        url: "https://claude.ai/chat/1",
        isGenerating: false,
        composerEmpty: true,
        userTyping: false,
      }),
      executeDomAction: async (_tabId, receipt) => {
        deliveredIds.push(receipt.event_id);
        if (receipt.event_id === "evt_rec_10") {
          throw new Error("simulated DOM error");
        }
      },
    });

    bridge.configure({
      hubBaseUrl: `http://127.0.0.1:${port}`,
      tenantId: "ten_e2e",
      enabled: true,
      sinceCursor: 5,
    });

    await waitFor(() => deliveredIds.includes("evt_rec_11"));
    bridge.stop();

    assert.equal(cursorsSeen[0], "5");
    assert.equal(cursorsSeen[1], "10");
    assert.deepEqual(deliveredIds, ["evt_rec_10", "evt_rec_11"]);
  } finally {
    srv.closeAllConnections?.();
    await new Promise((r) => srv.close(r));
  }
});

test("user enforces fail-closed URL validation and kill-switch pause | Given unsafe URLs and a 403 kill_switch_engaged Hub response | When validating or connecting SSE bridge | Then unsafe URLs are rejected and kill switch pauses without tight reconnect", async () => {
  assert.equal(validateHubWakeBaseUrl("https://app.mmmux.com").ok, true);
  assert.equal(validateHubWakeBaseUrl("http://127.0.0.1:49849").ok, true);
  assert.equal(validateHubWakeBaseUrl("http://app.mmmux.com").ok, false);
  assert.equal(validateHubWakeBaseUrl("https://user:pass@app.mmmux.com").ok, false);

  const srv = http.createServer((_req, res) => {
    res.writeHead(403, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "kill_switch_engaged" }));
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  try {
    const bridge = createHubWakeBridge({ wakeState: createWakeRouterState() });
    bridge.configure({
      hubBaseUrl: `http://127.0.0.1:${port}`,
      tenantId: "ten_e2e",
      enabled: true,
    });
    await waitFor(() => bridge.getStatus().state === "paused_kill_switch");
    assert.equal(bridge.getStatus().lastError, "kill_switch_engaged");
    bridge.stop();
  } finally {
    srv.closeAllConnections?.();
    await new Promise((r) => srv.close(r));
  }

  // Incremental CRLF chunk parsing (including \r\n split across chunk boundary) & 2.0.0 version alignment
  const frames = [];
  let tail = parseSseChunk("id: 7\r\ndata: {\"a\":1}\r\n\r", (f) => frames.push(f));
  tail = parseSseChunk(`${tail}\nid: 8\r\ndata: {"b":2}\r\n\r\n`, (f) => frames.push(f));
  assert.equal(tail, "");
  assert.equal(frames.length, 2);
  assert.equal(frames[0].data, '{"a":1}');
  assert.equal(frames[1].data, '{"b":2}');

  // Switching hubBaseUrl clears inherited bearerToken & resets lastCursor
  const switchBridge = createHubWakeBridge({ wakeState: createWakeRouterState() });
  switchBridge.configure({
    hubBaseUrl: "https://hub-a.example",
    tenantId: "ten_a",
    bearerToken: "tok_secret_a",
    enabled: false,
    sinceCursor: 400,
  });
  switchBridge.configure({
    hubBaseUrl: "https://hub-b.example",
    tenantId: "ten_a",
    enabled: false,
  });
  assert.equal(switchBridge.getStatus().hasBearerToken, false);
  assert.equal(switchBridge.getStatus().lastCursor, 0);

  // Stopping bridge while getTabSnapshot is in-flight cancels DOM action
  const cancelState = createWakeRouterState();
  bindRunControllerTab(cancelState, { runId: "run_cancel", tabId: 303, url: "https://chatgpt.com/c/1" });
  let deliveredAfterStop = false;
  const cancelBridge = createHubWakeBridge({
    wakeState: cancelState,
    getTabSnapshot: async () => {
      cancelBridge.stop();
      return { url: "https://chatgpt.com/c/1", isGenerating: false, composerEmpty: true, userTyping: false };
    },
    executeDomAction: async () => { deliveredAfterStop = true; },
  });
  cancelBridge.configure({ hubBaseUrl: "https://hub-a.example", tenantId: "ten_a", enabled: false });
  await cancelBridge.processParsedPayload({
    event_id: "evt_cancel",
    device_id: "dev_1",
    local_seq: 1,
    cloud_cursor: 1,
    task_id: "tsk_1",
    parent_session: "run_cancel",
    channel: "hc",
    target: "p1",
    prev_status: "working",
    status: "done",
    status_confidence: "exact",
    payload_mode: "compact_summary_redacted",
    summary: "ok",
    completed_at_ms: 1700000000001,
  });
  assert.equal(deliveredAfterStop, false);

  const manifest = JSON.parse(readFileSync(join(REPO_ROOT, "extension/manifest.json"), "utf8"));
  const bg = readFileSync(join(REPO_ROOT, "extension/background.js"), "utf8");
  const wake = readFileSync(join(REPO_ROOT, "extension/content/wake.js"), "utf8");
  const brandToml = readFileSync(join(REPO_ROOT, "brand.toml"), "utf8");
  const brandVersion = /^version = "([^"]+)"/m.exec(brandToml)?.[1];
  assert.ok(brandVersion, "brand.toml missing version");
  assert.equal(manifest.version, brandVersion);
  assert.ok(bg.includes(`const H2W_SCRIPT_VERSION = "${brandVersion}";`));
  assert.ok(bg.includes("mmmuxHubWakeBridge"));
  assert.ok(wake.includes(`const H2W_CONTENT_VERSION = "${brandVersion}";`));
  assert.ok(wake.includes("mmmux_wake_deliver"));

  // Ensure screenshot-flagged legacy Herdr UI copy is scrubbed from extension surfaces
  const optionsHtml = readFileSync(join(REPO_ROOT, "extension/options.html"), "utf8");
  const ccHtml = readFileSync(join(REPO_ROOT, "extension/control-center.html"), "utf8");
  assert.doesNotMatch(optionsHtml, new RegExp("herdr-mcp/config\\.json"));
  assert.doesNotMatch(ccHtml, /Loading local Herdr state/);
  for (const loc of ["en.json", "zh.json", "ja.json"]) {
    const raw = readFileSync(join(REPO_ROOT, "extension/locales", loc), "utf8");
    assert.doesNotMatch(raw, new RegExp("herdr-mcp native-host"), `${loc} still contains legacy native-host CLI`);
    assert.doesNotMatch(raw, /Herdr (Browser Settings|浏览器设置)/, `${loc} still contains Herdr Browser Settings`);
  }

  // Ensure AutoSendWhenIdle DOM delivery reflects actual applied/rejected outcome & supports multilingual async submit
  assert.ok(wake.includes("findSendButton"));
  assert.ok(wake.includes("isComposerGenerating"));
  assert.ok(wake.includes("#composer-submit-button"));
  assert.ok(wake.includes("return true;"));
  assert.ok(wake.includes('document.querySelector("#prompt-textarea, textarea, [contenteditable=\'true\']")'));
  assert.ok(bg.includes("async (domAction, compactText, expUrl)"));
  assert.ok(bg.includes("#composer-submit-button"));

  const statusWakeState = createWakeRouterState();
  bindRunControllerTab(statusWakeState, {
    runId: "run_status",
    tabId: 404,
    url: "https://chatgpt.com/c/1",
    mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE,
  });
  let mockResult = { ok: true, applied: "prefill_draft" };
  const statusBridge = createHubWakeBridge({
    wakeState: statusWakeState,
    fetchImpl: async () => new Promise(() => {}),
    getTabSnapshot: async () => ({ url: "https://chatgpt.com/c/1", isGenerating: false, composerEmpty: true, userTyping: false }),
    executeDomAction: async () => mockResult,
  });
  statusBridge.configure({ hubBaseUrl: "https://hub-a.example", tenantId: "ten_a", enabled: true });
  await statusBridge.processParsedPayload({
    event_id: "evt_status_fallback",
    device_id: "dev_1",
    local_seq: 1,
    cloud_cursor: 1,
    task_id: "tsk_s1",
    parent_session: "run_status",
    channel: "hc",
    target: "p1",
    prev_status: "working",
    status: "done",
    status_confidence: "exact",
    payload_mode: "compact_summary_redacted",
    summary: "ok",
    completed_at_ms: 1700000000001,
  });
  assert.equal(statusBridge.getStatus().lastActionStatus, "delivered:prefill_draft");

  mockResult = { ok: false, reason: "session_url_changed" };
  await statusBridge.processParsedPayload({
    event_id: "evt_status_reject",
    device_id: "dev_1",
    local_seq: 2,
    cloud_cursor: 2,
    task_id: "tsk_s2",
    parent_session: "run_status",
    channel: "hc",
    target: "p1",
    prev_status: "working",
    status: "done",
    status_confidence: "exact",
    payload_mode: "compact_summary_redacted",
    summary: "ok",
    completed_at_ms: 1700000000002,
  });
  assert.equal(statusBridge.getStatus().lastActionStatus, "dom_rejected:session_url_changed");
  statusBridge.stop();
});
