// hub-wake-sse.js — Persistent Hub SSE (/api/v2/events/stream) subscriber ->
// Engine 2 wake-router-core.js bridge for mmmux v2.0 Chrome MV3 extension.

import {
  normalizeTaskStatusEventToWakeEvent,
  routeTaskStatusEventToTab,
  routeWakeEventToTab,
} from "../wake-router-core.js";

export const HUB_WAKE_STORAGE_KEY = "mmmux_hub_wake_config_v1";
export const HUB_WAKE_CURSOR_STORAGE_KEY = "mmmux_hub_wake_cursor_v1";
export const HUB_WAKE_TOKEN_SESSION_KEY = "mmmux_hub_wake_token_v1";
export const MAX_SSE_BUFFER_BYTES = 256 * 1024;
export const BASE_RECONNECT_MS = 1000;
export const MAX_RECONNECT_MS = 30000;
const STABLE_STREAM_MS = 5000;

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);
const TERMINAL_TASK_STATUSES = new Set(["done", "blocked", "failed", "idle"]);

export function validateHubWakeBaseUrl(urlRaw) {
  const trimmed = String(urlRaw || "").trim();
  if (!trimmed) return { ok: false, error: "empty_hub_url" };
  let u;
  try {
    u = new URL(trimmed);
  } catch (_) {
    return { ok: false, error: "invalid_hub_url" };
  }
  if (u.username || u.password) {
    return { ok: false, error: "credentials_forbidden_in_url" };
  }
  const proto = u.protocol.toLowerCase();
  const host = u.hostname.toLowerCase();
  if (proto === "https:") {
    // Allowed everywhere.
  } else if (proto === "http:" && LOOPBACK_HOSTS.has(host)) {
    // Loopback HTTP allowed for local/isolated Hub testing.
  } else {
    return { ok: false, error: "insecure_hub_scheme_requires_https_or_loopback" };
  }
  const cleanPath = u.pathname.replace(/\/+$/, "");
  return { ok: true, baseUrl: `${u.origin}${cleanPath}` };
}

/**
 * Incremental SSE frame parser handling `\r\n` and `\n` boundaries (including `\r`
 * split across TCP chunks), multi-line `data:`, `id:`, `event:`, ignoring `: ping`
 * keepalive comments, and bounding buffer size. Returns remaining tail buffer.
 */
export function parseSseChunk(rawBuffer, onFrame) {
  let src = String(rawBuffer || "");
  if (src.length > MAX_SSE_BUFFER_BYTES) {
    throw new Error("sse_buffer_overflow");
  }
  // Preserve a trailing '\r' so a "\r\n" split across chunks is not turned into "\n\n".
  let trailingCr = "";
  if (src.endsWith("\r")) {
    trailingCr = "\r";
    src = src.slice(0, -1);
  }
  let rest = src.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  while (true) {
    const sep = rest.indexOf("\n\n");
    if (sep === -1) break;
    const block = rest.slice(0, sep);
    rest = rest.slice(sep + 2);
    if (!block.trim()) continue;
    let id = null;
    let event = "message";
    const dataLines = [];
    for (const line of block.split("\n")) {
      if (line.startsWith(":")) continue; // Keepalive comment (e.g. ": ping")
      const colon = line.indexOf(":");
      const field = colon === -1 ? line : line.slice(0, colon);
      const val = colon === -1 ? "" : line.slice(colon + 1).replace(/^ /, "");
      if (field === "id") id = val;
      else if (field === "event") event = val;
      else if (field === "data") dataLines.push(val);
    }
    if (dataLines.length > 0 || id !== null) {
      onFrame({ id, event, data: dataLines.join("\n") });
    }
  }
  return rest + trailingCr;
}

function resolveControllerBindingKey(wakeState, payload) {
  const candidates = [
    payload?.run_id,
    payload?.parent_session,
    payload?.task_id,
  ];
  for (const raw of candidates) {
    const key = typeof raw === "string" ? raw.trim() : "";
    if (key && wakeState.controllerTabs.has(key)) {
      return key;
    }
  }
  if (wakeState.controllerTabs.has("*")) {
    return "*";
  }
  return null;
}

function isDirectWakeEvent(payload) {
  return Boolean(
    payload
    && typeof payload === "object"
    && typeof payload.event_id === "string"
    && typeof payload.outcome === "string"
    && !payload.prev_status
  );
}

export function createHubWakeBridge({
  wakeState,
  getTabSnapshot,
  executeDomAction,
  onCursorAdvance = null,
  fetchImpl = (...args) => globalThis.fetch(...args),
  setTimer = (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimer = (id) => globalThis.clearTimeout(id),
} = {}) {
  let config = {
    hubBaseUrl: "",
    tenantId: "ten_default",
    bearerToken: "",
    enabled: false,
  };
  let lastCursor = 0;
  let state = "idle"; // idle | connecting | connected | reconnecting | paused_kill_switch | auth_error | stopped
  let generation = 0;
  let abortCtrl = null;
  let reconnectTimer = null;
  let reconnectAttempts = 0;
  let lastError = null;
  let lastActionStatus = null;

  function clearReconnectTimer() {
    if (reconnectTimer !== null) {
      clearTimer(reconnectTimer);
      reconnectTimer = null;
    }
  }

  function advanceCursor(candidate) {
    const num = Number(candidate);
    if (Number.isFinite(num) && num > lastCursor) {
      lastCursor = Math.floor(num);
      if (typeof onCursorAdvance === "function") {
        try {
          void Promise.resolve(onCursorAdvance(lastCursor)).catch(() => {});
        } catch (_) { /* ignore cursor callback errors */ }
      }
    }
  }

  async function processParsedPayload(payload, frameId = null, expectedGen = generation) {
    if (expectedGen !== generation || !config.enabled) return;
    if (!payload || typeof payload !== "object") return;
    const candidateCursor = payload.cloud_cursor !== undefined ? payload.cloud_cursor : frameId;

    const directWake = isDirectWakeEvent(payload);
    if (!directWake) {
      const st = String(payload.status || "").trim().toLowerCase();
      if (!TERMINAL_TASK_STATUSES.has(st)) {
        // Non-terminal (e.g. working) safely advances cursor without DOM delivery.
        advanceCursor(candidateCursor);
        return;
      }
      if (!normalizeTaskStatusEventToWakeEvent(payload)) {
        return;
      }
    }

    const runKey = resolveControllerBindingKey(wakeState, payload);
    if (!runKey) {
      lastActionStatus = "no_controller_tab_bound";
      // Do NOT advance cursor for undelivered terminal events when no controller tab is bound.
      return;
    }
    const binding = wakeState.controllerTabs.get(runKey);
    if (!binding) return;

    let snapshot = { tabId: binding.tabId, url: "" };
    try {
      const probed = await getTabSnapshot(binding.tabId, binding);
      if (expectedGen !== generation || !config.enabled) return;
      if (probed && typeof probed === "object") {
        snapshot = { tabId: binding.tabId, ...probed };
      }
    } catch (_) {
      if (expectedGen !== generation || !config.enabled) return;
      snapshot = { tabId: binding.tabId, url: "" };
    }

    const receipt = directWake
      ? routeWakeEventToTab(wakeState, { ...payload, run_id: runKey }, snapshot)
      : routeTaskStatusEventToTab(wakeState, payload, snapshot, Date.now(), runKey);

    if (typeof executeDomAction === "function" && receipt.domAction && receipt.domAction !== "none") {
      lastActionStatus = `dispatching:${receipt.domAction}`;
      try {
        const domRes = await executeDomAction(binding.tabId, receipt, binding, snapshot.url);
        if (expectedGen !== generation || !config.enabled) return;
        if (domRes && typeof domRes === "object") {
          if (domRes.ok === false) {
            lastActionStatus = `dom_rejected:${domRes.reason || "unknown"}`;
          } else if (typeof domRes.applied === "string" && domRes.applied) {
            lastActionStatus = `${receipt.status}:${domRes.applied}`;
          } else if (domRes.ok === true) {
            lastActionStatus = `${receipt.status}:${receipt.domAction}`;
          } else {
            lastActionStatus = "dom_rejected:invalid_receipt";
          }
        } else {
          lastActionStatus = `${receipt.status}:${receipt.domAction}`;
        }
      } catch (_) {
        if (expectedGen !== generation || !config.enabled) return;
        lastActionStatus = "dom_action_error";
      }
    } else {
      lastActionStatus = `${receipt.status}:${receipt.domAction}`;
    }
    if (expectedGen === generation && config.enabled) {
      advanceCursor(candidateCursor);
    }
  }

  function scheduleReconnect(gen, reason) {
    if (gen !== generation || !config.enabled) return;
    clearReconnectTimer();
    state = "reconnecting";
    lastError = reason || "disconnected";
    const delay = Math.min(MAX_RECONNECT_MS, BASE_RECONNECT_MS * (2 ** reconnectAttempts));
    reconnectAttempts += 1;
    reconnectTimer = setTimer(() => {
      reconnectTimer = null;
      if (gen === generation && config.enabled) {
        void connectLoop(gen);
      }
    }, delay);
  }

  async function connectLoop(gen) {
    if (gen !== generation || !config.enabled) return;
    const urlCheck = validateHubWakeBaseUrl(config.hubBaseUrl);
    if (!urlCheck.ok) {
      state = "stopped";
      lastError = urlCheck.error;
      return;
    }
    state = "connecting";
    lastError = null;
    abortCtrl = new AbortController();

    const tenant = encodeURIComponent(config.tenantId || "ten_default");
    const streamUrl = `${urlCheck.baseUrl}/api/v2/events/stream?tenant_id=${tenant}&since_cursor=${lastCursor}`;
    const headers = { accept: "text/event-stream" };
    if (config.bearerToken) {
      headers.authorization = `Bearer ${config.bearerToken}`;
    }

    let res;
    try {
      res = await fetchImpl(streamUrl, {
        method: "GET",
        headers,
        credentials: config.bearerToken ? "omit" : "include",
        redirect: "error",
        signal: abortCtrl.signal,
      });
    } catch (err) {
      if (gen !== generation || abortCtrl?.signal?.aborted) return;
      scheduleReconnect(gen, err?.message || "fetch_failed");
      return;
    }

    if (gen !== generation) return;
    if (!res.ok) {
      let bodyText = "";
      try { bodyText = await res.text(); } catch (_) {}
      if (res.status === 403 && bodyText.includes("kill_switch_engaged")) {
        state = "paused_kill_switch";
        lastError = "kill_switch_engaged";
        return;
      }
      if (res.status === 401 || res.status === 403) {
        state = "auth_error";
        lastError = `http_${res.status}`;
        return;
      }
      scheduleReconnect(gen, `http_${res.status}`);
      return;
    }

    if (!res.body || typeof res.body.getReader !== "function") {
      scheduleReconnect(gen, "missing_response_body");
      return;
    }

    state = "connected";
    const connectedAt = Date.now();
    let receivedValidFrame = false;
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let processingChain = Promise.resolve();

    try {
      while (gen === generation && config.enabled) {
        const { value, done } = await reader.read();
        if (done || gen !== generation) break;
        buffer += decoder.decode(value, { stream: true });
        buffer = parseSseChunk(buffer, (frame) => {
          if (!frame.data) return;
          let parsed = null;
          try {
            parsed = JSON.parse(frame.data);
          } catch (_) {
            lastError = "malformed_sse_json";
            return;
          }
          receivedValidFrame = true;
          reconnectAttempts = 0;
          processingChain = processingChain
            .then(() => processParsedPayload(parsed, frame.id, gen))
            .catch(() => {});
        });
      }
      await processingChain;
    } catch (err) {
      if (gen !== generation || abortCtrl?.signal?.aborted) return;
      scheduleReconnect(gen, err?.message || "stream_read_error");
      return;
    }

    if (receivedValidFrame || Date.now() - connectedAt >= STABLE_STREAM_MS) {
      reconnectAttempts = 0;
    }
    if (gen === generation && config.enabled) {
      scheduleReconnect(gen, "stream_ended");
    }
  }

  function stop() {
    generation += 1;
    clearReconnectTimer();
    if (abortCtrl) {
      try { abortCtrl.abort(); } catch (_) {}
      abortCtrl = null;
    }
    state = "stopped";
  }

  function configure(next = {}) {
    const urlCheck = next.hubBaseUrl !== undefined
      ? validateHubWakeBaseUrl(next.hubBaseUrl)
      : (config.hubBaseUrl ? validateHubWakeBaseUrl(config.hubBaseUrl) : { ok: false, error: "empty_hub_url" });
    if (next.enabled && !urlCheck.ok) {
      return { ok: false, error: urlCheck.error };
    }
    const nextUrl = urlCheck.ok ? urlCheck.baseUrl : config.hubBaseUrl;
    const nextTenant = typeof next.tenantId === "string" && next.tenantId.trim()
      ? next.tenantId.trim()
      : config.tenantId;
    const hubChanged = Boolean(config.hubBaseUrl && nextUrl !== config.hubBaseUrl);
    const tenantChanged = Boolean(config.tenantId && nextTenant !== config.tenantId);

    stop();

    const nextToken = typeof next.bearerToken === "string"
      ? next.bearerToken.trim()
      : (hubChanged ? "" : config.bearerToken);

    config = {
      hubBaseUrl: nextUrl,
      tenantId: nextTenant,
      bearerToken: nextToken,
      enabled: Boolean(next.enabled),
    };

    if (Number.isFinite(Number(next.sinceCursor)) && Number(next.sinceCursor) >= 0) {
      lastCursor = Math.floor(Number(next.sinceCursor));
    } else if (hubChanged || tenantChanged) {
      lastCursor = 0;
    }

    reconnectAttempts = 0;
    lastError = null;
    if (config.enabled) {
      void start();
    } else {
      state = "idle";
    }
    return { ok: true, status: getStatus() };
  }

  async function start() {
    if (!config.enabled) {
      state = "idle";
      return getStatus();
    }
    const urlCheck = validateHubWakeBaseUrl(config.hubBaseUrl);
    if (!urlCheck.ok) {
      state = "stopped";
      lastError = urlCheck.error;
      return getStatus();
    }
    generation += 1;
    const gen = generation;
    clearReconnectTimer();
    if (abortCtrl) {
      try { abortCtrl.abort(); } catch (_) {}
      abortCtrl = null;
    }
    void connectLoop(gen);
    return getStatus();
  }

  function getStatus() {
    return {
      state,
      enabled: config.enabled,
      hubBaseUrl: config.hubBaseUrl,
      tenantId: config.tenantId,
      hasBearerToken: Boolean(config.bearerToken),
      lastCursor,
      reconnectAttempts,
      lastError,
      lastActionStatus,
      boundRunsCount: wakeState?.controllerTabs?.size || 0,
    };
  }

  return {
    configure,
    start,
    stop,
    getStatus,
    processParsedPayload,
  };
}
