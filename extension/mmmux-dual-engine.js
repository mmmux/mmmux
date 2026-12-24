// mmmux-dual-engine.js — Pure helpers for mmmux v2.0 Dual-Engine endpoint
// presets and Read-Only Shield / hot-unlock paywall notice handling.

export const MMMUX_BRAND_NAME = "mmmux";
export const MMMUX_TAGLINE = "MM MUX — Dual-Engine AI Connector";
export const MMMUX_MANAGED_CLOUD_MCP_URL = "https://app.mmmux.com/mcp";
export const MMMUX_UNLOCK_BILLING_URL = "https://app.mmmux.com/billing?intent=unlock_write";
export const MMMUX_ENDPOINT_MODES = Object.freeze({
  MANAGED_CLOUD: "managed_cloud",
  DIY_CLOUDFLARE: "diy_cloudflare",
});
export const MMMUX_UPGRADE_REQUIRED_ERROR_CODE = "upgrade_required_for_write_and_exec";
export const MMMUX_PLAN_TIERS = Object.freeze({
  FREE_STARTER: "free_starter",
  PERSONAL: "personal",
  PRO: "pro",
});
export const MMMUX_WRITE_EXEC_CAPABILITIES = Object.freeze([
  "write_fs",
  "exec_cmd",
  "dispatch_agent",
  "browser_actuate",
]);

const ALLOWED_BILLING_HOSTS = new Set(["app.mmmux.com", "mmmux.com"]);

/**
 * Validate and normalize a Personal Cloudflare DIY MCP endpoint URL.
 * Empty values are allowed unless the caller requires a DIY URL.
 */
export function normalizeDiyMcpUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed) return { ok: true, url: "" };
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch (_) {
    return { ok: false, error: "invalid_diy_mcp_url" };
  }
  if (parsed.protocol !== "https:" || !parsed.hostname) {
    return { ok: false, error: "invalid_diy_mcp_url" };
  }
  const cleanPathname = parsed.pathname.length > 1
    ? parsed.pathname.replace(/\/+$/, "") || "/"
    : parsed.pathname;
  return {
    ok: true,
    url: `${parsed.origin}${cleanPathname}${parsed.search}${parsed.hash}`,
  };
}

/**
 * Normalize Dual-Engine endpoint mode and DIY Cloudflare URL.
 */
export function normalizeMcpEndpointConfig(
  { mcpEndpointMode, diyMcpEndpointUrl } = {},
  { requireDiyUrl = false } = {},
) {
  const mode = mcpEndpointMode === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    ? MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    : MMMUX_ENDPOINT_MODES.MANAGED_CLOUD;
  const diyCheck = normalizeDiyMcpUrl(diyMcpEndpointUrl);
  if (mode === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE && (!diyCheck.ok || (requireDiyUrl && !diyCheck.url))) {
    return {
      ok: false,
      error: "invalid_diy_mcp_url",
      mcpEndpointMode: mode,
      diyMcpEndpointUrl: String(diyMcpEndpointUrl || "").trim(),
    };
  }
  const cleanDiyUrl = diyCheck.ok ? diyCheck.url : "";
  return {
    ok: true,
    mcpEndpointMode: mode,
    diyMcpEndpointUrl: cleanDiyUrl,
    activeEndpointUrl: mode === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
      ? cleanDiyUrl
      : MMMUX_MANAGED_CLOUD_MCP_URL,
  };
}

/**
 * Restrict billing upgrade links to trusted mmmux HTTPS origins.
 */
export function sanitizeUpgradeBillingUrl(rawUrl) {
  try {
    const parsed = new URL(String(rawUrl || "").trim());
    if (parsed.protocol === "https:" && ALLOWED_BILLING_HOSTS.has(parsed.hostname.toLowerCase())) {
      return parsed.toString();
    }
  } catch (_) {}
  return MMMUX_UNLOCK_BILLING_URL;
}

function isUpgradeRequiredCandidate(node) {
  if (!node || typeof node !== "object" || Array.isArray(node)) return false;
  return node.error_code === MMMUX_UPGRADE_REQUIRED_ERROR_CODE
    || node.error === MMMUX_UPGRADE_REQUIRED_ERROR_CODE
    || node.outcome === MMMUX_UPGRADE_REQUIRED_ERROR_CODE
    || node.code === MMMUX_UPGRADE_REQUIRED_ERROR_CODE;
}

/**
 * Single-walk extraction of a Read-Only Shield / hot-unlock notice together
 * with the verified ancestry `(session_epoch, tenant_id)` scope. If any two
 * traversed levels along the path specify conflicting `session_epoch` or
 * `tenant_id`, fails closed with `{ notice: null, scope: { conflict: true }, conflict: true }`.
 */
export function extractUpgradeRequiredNoticeWithScope(payload, fallbackToolName = null) {
  if (!payload || typeof payload !== "object") {
    return {
      notice: null,
      scope: { session_epoch: null, tenant_id: null, conflict: false },
      conflict: false,
    };
  }

  const readNodeScope = (node) => {
    const epoch = Number.isInteger(node?.session_epoch) ? node.session_epoch : null;
    const tenant = typeof node?.tenant_id === "string" && node.tenant_id.trim()
      ? node.tenant_id.trim()
      : null;
    return { epoch, tenant };
  };

  const queue = [{ node: payload, epochs: new Set(), tenants: new Set() }];
  const visited = new Set();
  const globalEpochs = new Set();
  const globalTenants = new Set();
  let firstCandidate = null;
  let budgetExhausted = false;

  while (queue.length > 0 && visited.size < 32) {
    const { node, epochs, tenants } = queue.shift();
    if (!node || typeof node !== "object" || visited.has(node)) continue;
    visited.add(node);

    const { epoch, tenant } = readNodeScope(node);
    const nextEpochs = new Set(epochs);
    if (epoch !== null) {
      nextEpochs.add(epoch);
      globalEpochs.add(epoch);
    }
    const nextTenants = new Set(tenants);
    if (tenant !== null) {
      nextTenants.add(tenant);
      globalTenants.add(tenant);
    }

    if (nextEpochs.size > 1 || nextTenants.size > 1 || globalEpochs.size > 1 || globalTenants.size > 1) {
      return {
        notice: null,
        scope: { session_epoch: null, tenant_id: null, conflict: true, budget_exhausted: false },
        conflict: true,
        budgetExhausted: false,
      };
    }

    if (!firstCandidate && isUpgradeRequiredCandidate(node)) {
      firstCandidate = {
        error_code: MMMUX_UPGRADE_REQUIRED_ERROR_CODE,
        human_message: String(node.human_message || "").trim(),
        ai_instruction: String(node.ai_instruction || "").trim(),
        upgrade_url: sanitizeUpgradeBillingUrl(node.upgrade_url),
        retry_same_session_supported: node.retry_same_session_supported !== false,
        tool_name: String(node.tool_name || fallbackToolName || "").trim() || null,
      };
    }

    for (const key of ["detail", "data", "error_data", "notice", "result"]) {
      const child = node[key];
      if (child && typeof child === "object" && !visited.has(child)) {
        queue.push({ node: child, epochs: nextEpochs, tenants: nextTenants });
      }
    }

    if (node.structuredContent && typeof node.structuredContent === "object" && !visited.has(node.structuredContent)) {
      queue.push({ node: node.structuredContent, epochs: nextEpochs, tenants: nextTenants });
    }

    if (Array.isArray(node.content)) {
      if (node.content.length > 8) budgetExhausted = true;
      for (const item of node.content.slice(0, 8)) {
        if (item?.type === "text" && typeof item.text === "string" && item.text.includes("{")) {
          try {
            const parsed = JSON.parse(item.text);
            if (parsed && typeof parsed === "object" && !visited.has(parsed)) {
              queue.push({ node: parsed, epochs: nextEpochs, tenants: nextTenants });
            }
          } catch (_) {}
        }
      }
    }
  }

  if (queue.length > 0) {
    budgetExhausted = true;
  }

  if (budgetExhausted || globalEpochs.size > 1 || globalTenants.size > 1) {
    return {
      notice: null,
      scope: {
        session_epoch: null,
        tenant_id: null,
        conflict: true,
        budget_exhausted: budgetExhausted,
      },
      conflict: true,
      budgetExhausted,
    };
  }
  return {
    notice: firstCandidate,
    scope: {
      session_epoch: globalEpochs.size === 1 ? [...globalEpochs][0] : null,
      tenant_id: globalTenants.size === 1 ? [...globalTenants][0] : null,
      conflict: false,
      budget_exhausted: false,
    },
    conflict: false,
    budgetExhausted: false,
  };
}

export function extractUpgradeRequiredNotice(payload, fallbackToolName = null) {
  return extractUpgradeRequiredNoticeWithScope(payload, fallbackToolName).notice;
}

function normalizePlanTier(rawTier) {
  const value = String(rawTier || "").trim().toLowerCase();
  if (value === "personal") return MMMUX_PLAN_TIERS.PERSONAL;
  if (value === "pro" || value === "pro_fleet") return MMMUX_PLAN_TIERS.PRO;
  if (value === "free_starter" || value === "freestarter" || value === "free") {
    return MMMUX_PLAN_TIERS.FREE_STARTER;
  }
  return null;
}

/**
 * Decode the base64url payload segment of a signed `<payload>.<sig>`
 * EntitlementPushV2 envelope for advisory SidePanel UI display only.
 */
export function decodeEntitlementEnvelopePayload(envelope) {
  if (typeof envelope !== "string") return null;
  const trimmed = envelope.trim();
  const dot = trimmed.indexOf(".");
  if (dot <= 0) return null;
  const payloadB64Url = trimmed.slice(0, dot);
  if (!payloadB64Url || !/^[A-Za-z0-9_-]+$/.test(payloadB64Url)) return null;
  try {
    const base64 = payloadB64Url.replace(/-/g, "+").replace(/_/g, "/");
    const padded = base64.padEnd(base64.length + ((4 - (base64.length % 4)) % 4), "=");
    let jsonText = "";
    if (typeof Buffer !== "undefined") {
      jsonText = Buffer.from(padded, "base64").toString("utf8");
    } else if (typeof atob === "function") {
      const binary = atob(padded);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
      jsonText = new TextDecoder().decode(bytes);
    } else {
      return null;
    }
    const parsed = JSON.parse(jsonText);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : null;
  } catch (_) {
    return null;
  }
}

/**
 * Extract normalized entitlement tier and write/exec unlock state from a
 * runtime event or subscription payload.
 */
export function parseEntitlementUpdate(payload) {
  if (!payload || typeof payload !== "object") return null;

  let source = null;
  if (typeof payload.entitlement_envelope === "string") {
    source = decodeEntitlementEnvelopePayload(payload.entitlement_envelope);
  }
  if (!source && payload.entitlement && typeof payload.entitlement === "object") {
    source = payload.entitlement;
  }
  if (!source && payload.ticket && typeof payload.ticket === "object") {
    source = payload.ticket;
  }
  if (!source) source = payload;

  const tier = normalizePlanTier(source.tier ?? payload.tier);
  const rawCapabilities = Array.isArray(source.capabilities)
    ? source.capabilities
    : (Array.isArray(payload.capabilities) ? payload.capabilities : null);
  if (!tier && !rawCapabilities) return null;

  const capabilities = rawCapabilities
    ? rawCapabilities.map((item) => String(item || "").trim()).filter(Boolean)
    : [];
  const hasWriteCapability = capabilities.some((cap) => MMMUX_WRITE_EXEC_CAPABILITIES.includes(cap));
  const resolvedTier = tier || (hasWriteCapability ? MMMUX_PLAN_TIERS.PERSONAL : MMMUX_PLAN_TIERS.FREE_STARTER);
  const writeUnlocked = resolvedTier === MMMUX_PLAN_TIERS.PERSONAL
    || resolvedTier === MMMUX_PLAN_TIERS.PRO
    || hasWriteCapability;

  const tenantIdRaw = source.tenant_id ?? payload.tenant_id;
  const maxDevicesRaw = source.max_devices;
  const issuedAtRaw = payload.issued_at_unix ?? source.iat;
  const maxDevices = maxDevicesRaw != null && maxDevicesRaw !== "" && Number.isFinite(Number(maxDevicesRaw))
    ? Number(maxDevicesRaw)
    : null;
  const issuedAtUnix = issuedAtRaw != null
    && issuedAtRaw !== ""
    && Number.isFinite(Number(issuedAtRaw))
    && Number(issuedAtRaw) > 0
    ? Number(issuedAtRaw)
    : null;

  return {
    tier: resolvedTier,
    tenant_id: typeof tenantIdRaw === "string" && tenantIdRaw.trim() ? tenantIdRaw.trim() : null,
    capabilities,
    write_unlocked: writeUnlocked,
    max_devices: maxDevices,
    jti: typeof source.jti === "string" && source.jti.trim() ? source.jti.trim() : null,
    issued_at_unix: issuedAtUnix,
  };
}

export function extractUpgradeNoticeScope(payload) {
  return extractUpgradeRequiredNoticeWithScope(payload).scope;
}

export function shouldAcceptControlStateUpdate(currentState, message) {
  if (!message || typeof message !== "object") return false;
  const current = currentState && typeof currentState === "object"
    ? currentState
    : createInitialHotUnlockState();
  const currentWorkerId = typeof current.workerInstanceId === "string" && current.workerInstanceId
    ? current.workerInstanceId
    : null;
  const msgWorkerId = typeof message.worker_instance_id === "string" && message.worker_instance_id.trim()
    ? message.worker_instance_id.trim()
    : null;

  if (currentWorkerId !== null && msgWorkerId !== currentWorkerId) {
    return false;
  }
  const msgEpoch = Number.isInteger(message.session_epoch) ? message.session_epoch : null;
  if (currentWorkerId !== null && msgEpoch === null) {
    return false;
  }
  if (msgEpoch !== null) {
    if (msgEpoch < (current.sessionEpoch || 0)) return false;
    if (msgEpoch === (current.sessionEpoch || 0)
        && Number.isInteger(message.sync_seq)
        && message.sync_seq < (current.lastSyncSeq ?? -1)) {
      return false;
    }
  }
  return true;
}

export function createInitialHotUnlockState() {
  return {
    workerInstanceId: null,
    portGen: 0,
    lastSyncSeq: -1,
    tier: null,
    tenantId: null,
    jti: null,
    issuedAtUnix: null,
    sessionEpoch: 0,
    capabilities: [],
    bannerMode: "hidden",
    upgradeNotice: null,
    unlockedFromPaywall: false,
    unlockedAtMs: null,
  };
}

/**
 * Validate whether an incoming entitlement update may supersede the active
 * snapshot for the current stream/session, tenant, and monotonic timestamp.
 */
export function shouldAcceptEntitlementUpdate(
  currentSnapshot,
  nextUpdate,
  { activeSessionEpoch = null, eventSessionEpoch = null, allowTenantRebind = false } = {},
) {
  if (!nextUpdate || typeof nextUpdate !== "object") {
    return { ok: false, reason: "invalid_entitlement" };
  }
  if (
    activeSessionEpoch != null
    && eventSessionEpoch != null
    && eventSessionEpoch !== activeSessionEpoch
  ) {
    return { ok: false, reason: "stale_stream_generation" };
  }
  if (!nextUpdate.tenant_id) {
    return { ok: false, reason: "missing_tenant_id" };
  }
  if (nextUpdate.issued_at_unix == null || !Number.isFinite(nextUpdate.issued_at_unix)) {
    return { ok: false, reason: "missing_issued_at_unix" };
  }

  const current = currentSnapshot && typeof currentSnapshot === "object" ? currentSnapshot : null;
  if (!current) return { ok: true };

  const currentTenant = current.tenantId ?? current.tenant_id ?? null;
  if (currentTenant && !allowTenantRebind && nextUpdate.tenant_id !== currentTenant) {
    return { ok: false, reason: "cross_tenant_mismatch" };
  }

  const currentIssuedAt = current.issuedAtUnix ?? current.issued_at_unix ?? null;
  if (current.tier != null && currentIssuedAt != null) {
    if (nextUpdate.issued_at_unix < currentIssuedAt) {
      return { ok: false, reason: "stale_issued_at_unix" };
    }
    if (nextUpdate.issued_at_unix === currentIssuedAt) {
      const currentJti = current.jti ?? null;
      const nextJti = nextUpdate.jti ?? null;
      const currentCaps = Array.isArray(current.capabilities) ? [...current.capabilities].sort().join(",") : "";
      const nextCaps = Array.isArray(nextUpdate.capabilities) ? [...nextUpdate.capabilities].sort().join(",") : "";
      const samePayload = current.tier === nextUpdate.tier
        && (currentJti === nextJti)
        && currentCaps === nextCaps;
      if (!samePayload) {
        return { ok: false, reason: "conflicting_equal_timestamp" };
      }
    }
  }

  return { ok: true };
}

/**
 * Pure state machine driving the Control Center Read-Only Shield -> live
 * Personal/Pro hot-unlock confirmation transition.
 */
export function transitionHotUnlockState(currentState, event, nowMs = Date.now()) {
  const current = currentState && typeof currentState === "object"
    ? currentState
    : createInitialHotUnlockState();
  if (!event || typeof event !== "object") return current;

  const currentWorkerId = typeof current.workerInstanceId === "string" && current.workerInstanceId
    ? current.workerInstanceId
    : null;
  const eventWorkerId = typeof event.workerInstanceId === "string" && event.workerInstanceId.trim()
    ? event.workerInstanceId.trim()
    : null;
  const eventEpoch = Number.isInteger(event.sessionEpoch) && event.sessionEpoch >= 0
    ? event.sessionEpoch
    : null;
  const eventSyncSeq = Number.isInteger(event.syncSeq) && event.syncSeq >= 0
    ? event.syncSeq
    : null;

  const checkBoundOrdering = () => {
    if (currentWorkerId !== null && eventWorkerId !== currentWorkerId) {
      return false;
    }
    const effectiveEpoch = eventEpoch ?? current.sessionEpoch ?? 0;
    if (effectiveEpoch < (current.sessionEpoch ?? 0)) {
      return false;
    }
    if (effectiveEpoch === (current.sessionEpoch ?? 0)
        && eventSyncSeq !== null
        && eventSyncSeq <= (current.lastSyncSeq ?? -1)) {
      return false;
    }
    return true;
  };

  if (event.type === "port_disconnected") {
    const nextPortGen = Number.isInteger(event.portGen) && event.portGen > (current.portGen || 0)
      ? event.portGen
      : (current.portGen || 0) + 1;
    return {
      ...createInitialHotUnlockState(),
      portGen: nextPortGen,
    };
  }

  if (event.type === "port_handshake" || event.type === "subscribe_sync" || event.type === "sync_session") {
    if (event.type === "port_handshake") {
      if (Number.isInteger(event.portGen) && event.portGen !== (current.portGen || 0)) {
        return current;
      }
      if (currentWorkerId !== null) {
        return current;
      }
    } else if (event.type === "subscribe_sync") {
      if (Number.isInteger(event.portGen) && event.portGen !== (current.portGen || 0)) {
        return current;
      }
      if (event.expectedNonce != null && event.requestNonce !== event.expectedNonce) {
        return current;
      }
      if (currentWorkerId !== null && eventWorkerId !== currentWorkerId) {
        return current;
      }
    } else {
      // Legacy/direct sync_session: if workerInstanceId is already bound, require match
      if (currentWorkerId !== null && eventWorkerId !== currentWorkerId) {
        return current;
      }
    }

    const authEpoch = eventEpoch ?? (current.sessionEpoch || 0);
    if (currentWorkerId !== null) {
      if (authEpoch < (current.sessionEpoch || 0)) {
        return current;
      }
      if (authEpoch === (current.sessionEpoch || 0)
          && eventSyncSeq !== null
          && eventSyncSeq <= (current.lastSyncSeq ?? -1)) {
        return current;
      }
    }

    const nextWorkerId = eventWorkerId ?? currentWorkerId;
    const nextSyncSeq = eventSyncSeq !== null
      ? eventSyncSeq
      : (authEpoch > (current.sessionEpoch || 0) ? 0 : (current.lastSyncSeq ?? -1));

    // Always wipe stale authorization/notice fields cleanly before applying
    // authoritative full-snapshot fields (explicit null clears Tenant A).
    let base = {
      ...createInitialHotUnlockState(),
      portGen: current.portGen || 0,
      workerInstanceId: nextWorkerId,
      sessionEpoch: authEpoch,
      lastSyncSeq: nextSyncSeq,
    };

    if (event.entitlement) {
      const entEpoch = Number.isInteger(event.entitlement.session_epoch)
        ? event.entitlement.session_epoch
        : null;
      if (entEpoch !== null && entEpoch !== authEpoch) {
        return current;
      }
      base = transitionHotUnlockState(base, {
        type: "entitlement_update",
        payload: event.entitlement,
        workerInstanceId: nextWorkerId,
        sessionEpoch: authEpoch,
        syncSeq: nextSyncSeq + 1,
      }, nowMs);
      base = { ...base, lastSyncSeq: nextSyncSeq };
    }
    if (event.upgradeNotice) {
      const noticeScope = extractUpgradeNoticeScope(event.upgradeNotice);
      if (noticeScope.conflict || (noticeScope.session_epoch !== null && noticeScope.session_epoch !== authEpoch)) {
        return current;
      }
      if (noticeScope.tenant_id && base.tenantId && noticeScope.tenant_id !== base.tenantId) {
        return current;
      }
      base = transitionHotUnlockState(base, {
        type: "upgrade_required",
        payload: event.upgradeNotice,
        workerInstanceId: nextWorkerId,
        sessionEpoch: authEpoch,
        syncSeq: nextSyncSeq + 1,
      }, nowMs);
      base = { ...base, lastSyncSeq: nextSyncSeq };
    }
    return base;
  }

  if (event.type === "reset_session") {
    if (currentWorkerId !== null && eventWorkerId !== currentWorkerId) {
      return current;
    }
    if (Number.isInteger(event.sessionEpoch)) {
      if (event.sessionEpoch <= (current.sessionEpoch || 0)) {
        return current;
      }
      const nextSyncSeq = eventSyncSeq !== null ? eventSyncSeq : 0;
      return {
        ...createInitialHotUnlockState(),
        portGen: current.portGen || 0,
        workerInstanceId: currentWorkerId,
        sessionEpoch: event.sessionEpoch,
        lastSyncSeq: nextSyncSeq,
      };
    }
    const nextEpoch = (current.sessionEpoch || 0) + 1;
    const nextSyncSeq = eventSyncSeq !== null ? eventSyncSeq : 0;
    return {
      ...createInitialHotUnlockState(),
      portGen: current.portGen || 0,
      workerInstanceId: currentWorkerId,
      sessionEpoch: nextEpoch,
      lastSyncSeq: nextSyncSeq,
    };
  }

  if (event.type === "upgrade_required") {
    if (!checkBoundOrdering()) {
      return current;
    }
    const noticeScope = extractUpgradeNoticeScope(event.payload);
    if (noticeScope.conflict) {
      return current;
    }
    const noticeEpoch = eventEpoch ?? noticeScope.session_epoch;
    if (eventEpoch != null && noticeScope.session_epoch != null && eventEpoch !== noticeScope.session_epoch) {
      return current;
    }
    if (noticeEpoch != null && current.sessionEpoch != null && noticeEpoch !== current.sessionEpoch) {
      return current;
    }
    if (noticeEpoch == null && (current.sessionEpoch || 0) > 0) {
      return current;
    }
    if (noticeScope.tenant_id && current.tenantId && noticeScope.tenant_id !== current.tenantId) {
      return current;
    }
    if (current.tier === MMMUX_PLAN_TIERS.PERSONAL || current.tier === MMMUX_PLAN_TIERS.PRO) {
      return current;
    }
    const notice = extractUpgradeRequiredNotice(event.payload, event.toolName)
      || (event.payload && typeof event.payload === "object" && event.payload.error_code === MMMUX_UPGRADE_REQUIRED_ERROR_CODE
        ? event.payload
        : null);
    if (!notice) return current;
    return {
      ...current,
      tier: MMMUX_PLAN_TIERS.FREE_STARTER,
      bannerMode: "readonly_paywall",
      upgradeNotice: notice,
      unlockedFromPaywall: false,
      lastSyncSeq: eventSyncSeq !== null ? eventSyncSeq : current.lastSyncSeq,
    };
  }

  if (event.type === "entitlement_update") {
    if (!checkBoundOrdering()) {
      return current;
    }
    const parsed = parseEntitlementUpdate(event.payload);
    if (!parsed) return current;
    const payloadEpoch = Number.isInteger(event.payload?.session_epoch)
      ? event.payload.session_epoch
      : null;
    if (eventEpoch !== null && payloadEpoch !== null && eventEpoch !== payloadEpoch) {
      return current;
    }
    const check = shouldAcceptEntitlementUpdate(current, parsed, {
      activeSessionEpoch: current.sessionEpoch ?? null,
      eventSessionEpoch: eventEpoch ?? payloadEpoch ?? null,
      allowTenantRebind: event.allowTenantRebind === true,
    });
    if (!check.ok) return current;

    const nextTenantId = parsed.tenant_id ?? current.tenantId;
    const nextIssuedAt = parsed.issued_at_unix ?? current.issuedAtUnix;
    const nextSyncSeq = eventSyncSeq !== null ? eventSyncSeq : current.lastSyncSeq;
    if (parsed.write_unlocked) {
      const showConfirmation = current.bannerMode === "readonly_paywall"
        || current.tier === MMMUX_PLAN_TIERS.FREE_STARTER
        || current.bannerMode === "unlocked_confirmation";
      return {
        ...current,
        tier: parsed.tier,
        tenantId: nextTenantId,
        jti: parsed.jti ?? null,
        issuedAtUnix: nextIssuedAt,
        capabilities: parsed.capabilities,
        bannerMode: showConfirmation ? "unlocked_confirmation" : current.bannerMode,
        upgradeNotice: null,
        unlockedFromPaywall: showConfirmation ? true : current.unlockedFromPaywall,
        unlockedAtMs: current.unlockedAtMs ?? nowMs,
        lastSyncSeq: nextSyncSeq,
      };
    }
    return {
      ...current,
      tier: parsed.tier,
      tenantId: nextTenantId,
      jti: parsed.jti ?? null,
      issuedAtUnix: nextIssuedAt,
      capabilities: parsed.capabilities,
      bannerMode: current.bannerMode === "unlocked_confirmation" ? "hidden" : current.bannerMode,
      unlockedFromPaywall: false,
      lastSyncSeq: nextSyncSeq,
    };
  }

  if (event.type === "action_succeeded") {
    // Never fabricate a paid tier from a plain read/inspect success; only
    // transition if an authoritative paid entitlement is already active.
    if (
      current.bannerMode !== "readonly_paywall"
      || event.verifiedWriteExecuted !== true
      || (current.tier !== MMMUX_PLAN_TIERS.PERSONAL && current.tier !== MMMUX_PLAN_TIERS.PRO)
    ) {
      return current;
    }
    return {
      ...current,
      bannerMode: "unlocked_confirmation",
      upgradeNotice: null,
      unlockedFromPaywall: true,
      unlockedAtMs: nowMs,
    };
  }

  if (event.type === "dismiss") {
    if (!checkBoundOrdering()) {
      return current;
    }
    return {
      ...current,
      bannerMode: "hidden",
      upgradeNotice: null,
      lastSyncSeq: eventSyncSeq !== null ? eventSyncSeq : current.lastSyncSeq,
    };
  }

  return current;
}

/**
 * Diagnose Managed Cloud vs Personal Cloudflare DIY endpoint presets for
 * Options page live feedback.
 */
export function diagnoseEndpointPreset({ mcpEndpointMode, diyMcpEndpointUrl } = {}) {
  const mode = mcpEndpointMode === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    ? MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    : MMMUX_ENDPOINT_MODES.MANAGED_CLOUD;

  if (mode === MMMUX_ENDPOINT_MODES.MANAGED_CLOUD) {
    return {
      ok: true,
      mode,
      code: "managed_cloud_ready",
      endpointUrl: MMMUX_MANAGED_CLOUD_MCP_URL,
      host: "app.mmmux.com",
      isWorkersDev: false,
      hasMcpPath: true,
      singleTenantOnly: false,
      warnings: [],
    };
  }

  const trimmed = String(diyMcpEndpointUrl || "").trim();
  if (!trimmed) {
    return {
      ok: false,
      mode,
      code: "diy_url_missing",
      endpointUrl: "",
      host: "",
      isWorkersDev: false,
      hasMcpPath: false,
      singleTenantOnly: true,
      warnings: [],
    };
  }

  const check = normalizeDiyMcpUrl(trimmed);
  if (!check.ok || !check.url) {
    return {
      ok: false,
      mode,
      code: "invalid_diy_mcp_url",
      endpointUrl: "",
      host: "",
      isWorkersDev: false,
      hasMcpPath: false,
      singleTenantOnly: true,
      warnings: [],
    };
  }

  const parsed = new URL(check.url);
  const host = parsed.hostname.toLowerCase();
  const isWorkersDev = host.endsWith(".workers.dev");
  const hasMcpPath = parsed.pathname === "/mcp" || parsed.pathname.endsWith("/mcp");
  const warnings = [];
  if (ALLOWED_BILLING_HOSTS.has(host)) {
    warnings.push("diy_points_to_managed_host");
  }
  if (!hasMcpPath) {
    warnings.push("diy_missing_mcp_path");
  }

  return {
    ok: true,
    mode,
    code: warnings.length > 0 ? "diy_ready_with_warnings" : "diy_ready",
    endpointUrl: check.url,
    host,
    isWorkersDev,
    hasMcpPath,
    singleTenantOnly: true,
    warnings,
  };
}
