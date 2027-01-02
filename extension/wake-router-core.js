// wake-router-core.js — Engine 2 browser extension Wake Router (Channel 1).
// Binds supported WebChat tabs as Run controller pages,
// enforces strict event_id idempotency, strips ANSI, and implements safe
// SemiAutoDraft (default) vs guarded AutoSendWhenIdle DOM injection.

export const WAKE_SUPPORTED_PROVIDERS = Object.freeze([
  "gemini",
  "chatgpt",
  "claude",
  "grok",
  "perplexity",
  "notion",
  "deepseek",
  "doubao",
]);

export const WAKE_SCOPED_PROVIDERS = Object.freeze(["grok", "perplexity", "notion", "deepseek", "doubao"]);

export const WAKE_DELIVERY_MODES = Object.freeze({
  SEMI_AUTO_DRAFT: "semi_auto_draft",
  AUTO_SEND_WHEN_IDLE: "auto_send_when_idle",
  NOTIFY_ONLY: "notify_only",
});

export const MAX_COMPACT_RECEIPT_CHARS = 512;
const MAX_SEEN_WAKE_EVENTS = 4096;
const MAX_RECEIPTS_RETAINED = 128;

export function detectWebChatProvider(urlRaw) {
  let url;
  try {
    url = new URL(String(urlRaw || ""));
  } catch (_) {
    return null;
  }
  const host = url.hostname;
  if (host === "gemini.google.com") return "gemini";
  if (host === "chatgpt.com" || host === "chat.openai.com") return "chatgpt";
  if (host === "claude.ai") return "claude";
  if (url.origin === "https://grok.com") return "grok";
  if (url.origin === "https://www.perplexity.ai") return "perplexity";
  if (url.origin === "https://www.notion.so" || url.origin === "https://app.notion.com") return "notion";
  if (url.origin === "https://chat.deepseek.com") return "deepseek";
  if (url.origin === "https://www.doubao.com") return "doubao";
  return null;
}

export function normalizeControllerSessionKey(urlRaw) {
  try {
    const u = new URL(String(urlRaw || ""));
    const cleanPath = u.pathname.length > 1 ? u.pathname.replace(/\/+$/, "") : u.pathname;
    const base = u.origin + cleanPath;
    if (u.origin === "https://grok.com" && /^\/project\//i.test(cleanPath)) {
      const chats = new URLSearchParams(u.searchParams.getAll("chat").map((chat) => ["chat", chat]));
      return chats.size ? base + "?" + chats : base;
    }
    if (u.origin === "https://www.notion.so" || u.origin === "https://app.notion.com") {
      // Keep query- and fragment-based navigation in the tab binding fence.
      return base + u.search + u.hash;
    }
    return base;
  } catch (_) {
    return "";
  }
}

export function stripAnsi(text) {
  return String(text || "").replace(/\u001b\[[0-9;]*[a-zA-Z]/g, "");
}

export function formatCompactWakeReceipt(ev) {
  if (!ev || typeof ev !== "object") return "";
  const eventId = String(ev.event_id || "").trim();
  const runId = String(ev.run_id || "").trim();
  const taskId = String(ev.task_id || "").trim();
  const paneId = String(ev.pane_id || "").trim();
  const outcome = String(ev.outcome || "accepted").trim().toLowerCase();
  const sha = String(ev.artifact_head_sha || "").trim();
  const gate = String(ev.decision_gate || "").trim().toLowerCase();
  const summary = stripAnsi(ev.compact_summary || "")
    .replace(/\s+/g, " ")
    .trim();
  const shaPart = sha ? ` sha=${sha.slice(0, 12)}` : "";
  const gatePart = gate ? ` gate=${gate}` : "";
  const raw = `[mmmux wake] event=${eventId} run=${runId} task=${taskId} pane=${paneId} outcome=${outcome}${shaPart}${gatePart} | ${summary}`;
  return raw.length > MAX_COMPACT_RECEIPT_CHARS
    ? `${raw.slice(0, MAX_COMPACT_RECEIPT_CHARS - 1)}…`
    : raw;
}

export function createWakeRouterState() {
  return {
    controllerTabs: new Map(), // run_id -> { tabId, provider, url, sessionKey, mode, boundAtMs }
    seenEventIds: [],
    seenEventSet: new Set(),
    receipts: [],
    nextActionSeq: 1,
  };
}

export function bindRunControllerTab(state, { runId, tabId, url, mode } = {}, nowMs = Date.now()) {
  const cleanRunId = String(runId || "").trim();
  if (!cleanRunId) return { ok: false, error: "missing_run_id" };
  if (!Number.isInteger(tabId) || tabId <= 0) return { ok: false, error: "invalid_tab_id" };
  const provider = detectWebChatProvider(url);
  if (!provider) return { ok: false, error: "unsupported_webchat_provider" };
  const sessionKey = normalizeControllerSessionKey(url);
  const normalizedMode = Object.values(WAKE_DELIVERY_MODES).includes(mode)
    ? mode
    : WAKE_DELIVERY_MODES.SEMI_AUTO_DRAFT;
  const binding = {
    runId: cleanRunId,
    tabId,
    provider,
    url: String(url),
    sessionKey,
    mode: normalizedMode,
    boundAtMs: nowMs,
  };
  state.controllerTabs.set(cleanRunId, binding);
  return { ok: true, binding };
}

export function unbindRunControllerTab(state, runId) {
  return state.controllerTabs.delete(String(runId || "").trim());
}

function nextActionId(state, eventId) {
  const seq = state.nextActionSeq++;
  return `wk_act_${seq}_${String(eventId || "").slice(0, 12)}`;
}

function rememberEventId(state, eventId) {
  if (state.seenEventSet.has(eventId)) return false;
  state.seenEventSet.add(eventId);
  state.seenEventIds.push(eventId);
  while (state.seenEventIds.length > MAX_SEEN_WAKE_EVENTS) {
    const oldest = state.seenEventIds.shift();
    state.seenEventSet.delete(oldest);
  }
  return true;
}

function pushMetadataReceipt(state, receipt) {
  // Zero-plaintext retention: never store compactText inside state.receipts.
  const { compactText: _omit, ...meta } = receipt;
  state.receipts.push(meta);
  while (state.receipts.length > MAX_RECEIPTS_RETAINED) {
    state.receipts.shift();
  }
}

/**
 * Route a WakeEvent into the bound Web Chat controller tab using safe DOM policies.
 *
 * `tabSnapshot`: `{ tabId, url, isGenerating, composerEmpty, userTyping }`
 */
export function routeWakeEventToTab(state, wakeEvent, tabSnapshot = {}, nowMs = Date.now()) {
  const rawEventId = typeof wakeEvent?.event_id === "string" ? wakeEvent.event_id : "";
  const eventId = rawEventId.trim();
  const runId = typeof wakeEvent?.run_id === "string" ? wakeEvent.run_id.trim() : "";
  if (!eventId || eventId !== rawEventId || !runId) {
    return {
      status: "failed",
      domAction: "none",
      reason: "invalid_wake_event",
      action_id: nextActionId(state, eventId || "invalid"),
    };
  }

  if (state.seenEventSet.has(eventId)) {
    const receipt = {
      event_id: eventId,
      action_id: nextActionId(state, eventId),
      target_id: runId,
      channel: "extension_dom",
      status: "deduped",
      domAction: "none",
      delivered_at_ms: nowMs,
    };
    pushMetadataReceipt(state, receipt);
    return receipt;
  }

  const binding = state.controllerTabs.get(runId);
  if (!binding) {
    return {
      event_id: eventId,
      action_id: nextActionId(state, eventId),
      target_id: runId,
      channel: "extension_dom",
      status: "failed",
      domAction: "none",
      reason: "no_controller_tab_bound",
      delivered_at_ms: nowMs,
    };
  }

  const snapshotProvider = detectWebChatProvider(tabSnapshot.url);
  const snapshotSessionKey = normalizeControllerSessionKey(tabSnapshot.url);
  if (
    !Number.isInteger(tabSnapshot.tabId)
    || tabSnapshot.tabId !== binding.tabId
    || snapshotProvider !== binding.provider
    || !snapshotSessionKey
    || snapshotSessionKey !== binding.sessionKey
  ) {
    return {
      event_id: eventId,
      action_id: nextActionId(state, eventId),
      target_id: `tab:${binding.tabId}`,
      channel: "extension_dom",
      status: "failed",
      domAction: "none",
      reason: "controller_tab_mismatch",
      delivered_at_ms: nowMs,
    };
  }

  rememberEventId(state, eventId);
  const compactText = formatCompactWakeReceipt(wakeEvent);
  const actionId = nextActionId(state, eventId);

  if (binding.mode === WAKE_DELIVERY_MODES.NOTIFY_ONLY) {
    const receipt = {
      event_id: eventId,
      action_id: actionId,
      target_id: `tab:${binding.tabId}`,
      provider: binding.provider,
      channel: "extension_dom",
      mode: binding.mode,
      status: "delivered",
      domAction: "banner_only",
      compactText,
      delivered_at_ms: nowMs,
    };
    pushMetadataReceipt(state, receipt);
    return receipt;
  }

  // Strict explicit boolean checks: missing/undefined state never counts as idle.
  const explicitlyIdle = tabSnapshot.isGenerating === false && tabSnapshot.userTyping === false;
  const composerEmpty = tabSnapshot.composerEmpty === true;

  if (binding.mode === WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE) {
    if (explicitlyIdle && composerEmpty) {
      const receipt = {
        event_id: eventId,
        action_id: actionId,
        target_id: `tab:${binding.tabId}`,
        provider: binding.provider,
        channel: "extension_dom",
        mode: binding.mode,
        status: "delivered",
        domAction: "insert_and_send",
        compactText,
        delivered_at_ms: nowMs,
      };
      pushMetadataReceipt(state, receipt);
      return receipt;
    }
    const receipt = {
      event_id: eventId,
      action_id: actionId,
      target_id: `tab:${binding.tabId}`,
      provider: binding.provider,
      channel: "extension_dom",
      mode: binding.mode,
      downgradedFrom: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE,
      status: "skipped_busy",
      domAction: composerEmpty && tabSnapshot.userTyping === false ? "prefill_draft" : "banner_only",
      compactText,
      reason: tabSnapshot.isGenerating !== false ? "model_generating_or_unknown" : tabSnapshot.userTyping !== false ? "user_typing_or_unknown" : "composer_non_empty",
      delivered_at_ms: nowMs,
    };
    pushMetadataReceipt(state, receipt);
    return receipt;
  }

  // Default: SemiAutoDraft — never auto-clicks send; pre-fills only when composer is cleanly empty.
  const canPrefill = composerEmpty && tabSnapshot.userTyping === false;
  const receipt = {
    event_id: eventId,
    action_id: actionId,
    target_id: `tab:${binding.tabId}`,
    provider: binding.provider,
    channel: "extension_dom",
    mode: binding.mode,
    status: canPrefill ? "delivered" : "skipped_busy",
    domAction: canPrefill ? "prefill_draft" : "banner_only",
    compactText,
    reason: canPrefill ? null : (tabSnapshot.userTyping !== false ? "user_typing_or_unknown" : "composer_non_empty"),
    delivered_at_ms: nowMs,
  };
  pushMetadataReceipt(state, receipt);
  return receipt;
}

/**
 * Convert a Layer 2/3 `TaskStatusEvent` (`cloud_cursor`, `status_confidence`,
 * redacted <=280B summary) into a `WakeEvent` for unified Engine 2 DOM routing.
 */
export function normalizeTaskStatusEventToWakeEvent(taskEvent, runIdOverride) {
  if (!taskEvent || typeof taskEvent !== "object") return null;
  const status = String(taskEvent.status || "").trim().toLowerCase();
  if (!["done", "blocked", "failed", "idle"].includes(status)) {
    return null;
  }
  const outcome = status === "blocked" ? "blocked" : status === "failed" ? "exhausted" : "accepted";
  const summary =
    typeof taskEvent.summary === "string" && taskEvent.summary.trim()
      ? taskEvent.summary.trim()
      : `${taskEvent.channel || "hc"}:${taskEvent.target || "pane"} ${taskEvent.prev_status || "working"}->${status} (${taskEvent.status_confidence || "inferred"})`;
  return {
    event_id: String(taskEvent.event_id || "").trim(),
    run_id: String(runIdOverride || taskEvent.parent_session || taskEvent.task_id || "").trim(),
    task_id: String(taskEvent.task_id || "").trim(),
    dispatch_id: String(taskEvent.dispatch_id || `disp_${taskEvent.local_seq || 1}`).trim(),
    pane_id: String(taskEvent.target || "").trim(),
    device_id: String(taskEvent.device_id || "").trim(),
    outcome,
    compact_summary: summary,
    decision_gate: status === "blocked" ? "option_select" : undefined,
    created_at_ms: Number(taskEvent.completed_at_ms || 0),
  };
}

export function routeTaskStatusEventToTab(state, taskEvent, tabSnapshot = {}, nowMs = Date.now(), runIdOverride) {
  const wakeEvent = normalizeTaskStatusEventToWakeEvent(taskEvent, runIdOverride);
  if (!wakeEvent) {
    return { status: "failed", domAction: "none", reason: "invalid_task_event" };
  }
  return routeWakeEventToTab(state, wakeEvent, tabSnapshot, nowMs);
}
