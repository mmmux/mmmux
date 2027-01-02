import { createBrowserStateStore } from "./browser-state-store.js";
import { createPinnedTarget, revalidatePinnedTarget } from "./target-pin.js";
import { ACTION_TYPES, ACTION_RISK, actionModesForTarget, buildActionDescriptor, classifyAction } from "./control-actions.js";
import {
  controlCenterStats,
  createRenderCoalescer,
  formatElapsed,
  runtimePresentation,
  sortWorkspaces,
  workspaceAggregateStatus,
  workspaceRowsForPage,
} from "./control-center-model.js";
import { boundedTail } from "./browser-state.js";
import { nativeHostFailure } from "./native-host-diagnostics.js";
import { detectOrLoadLocale, getLocale, t } from "./i18n.js";
import {
  MMMUX_PLAN_TIERS,
  MMMUX_UNLOCK_BILLING_URL,
  createInitialHotUnlockState,
  extractUpgradeRequiredNotice,
  shouldAcceptControlStateUpdate,
  transitionHotUnlockState,
} from "./mmmux-dual-engine.js";

const TARGET_KEY = "herdrControlPinnedTarget";
const CONV_TARGETS_KEY = "herdrControlPinnedTargetsByConv";
const CONV_TARGETS_MAX = 64;
const EXPANDED_WORKSPACES_KEY = "herdrControlExpandedWorkspaces";
const DEVICE_PANEL_COLLAPSED_KEY = "herdrControlDevicePanelCollapsed";
const THEME_KEY = "mmmuxThemePreference";
const DEFAULT_WAKE_MODE_KEY = "mmmuxDefaultWakeMode";
const THEME_ORDER = ["system", "light", "dark"];
const NATIVE_HOST_INSTALL_CMD = "mm native-host install";
const store = createBrowserStateStore();
const expandedWorkspaces = new Set();
let expansionSeeded = false;
let pinnedTarget = null;
let convPinnedTargets = {};
let runtimeHealthy = false;
let lastRuntimeFailure = null;
let themePreference = "system";
let hasSnapshot = false;
let eventStreamHealthy = null;
let selectedMode = null;
let pageContext = { loading: true, tabId: null, windowId: null, response: null, error: null };
let pageContextRefreshSeq = 0;
let fleetContext = { loading: true, response: null, error: null, updatedAt: 0 };
let devicePanelCollapsed = false;
let bindingMutationWorkspaceId = null;
let actionInFlight = false;
let pageAutoMutationInFlight = false;
let projectInstructionsSyncInFlight = false;
let projectInstructionsSyncStatus = null;
let hotUnlockState = createInitialHotUnlockState();

const $ = (id) => document.getElementById(id);
const runtimeDot = $("runtimeDot");
const runtimeText = $("runtimeText");
const runtimeStats = $("runtimeStats");
const deviceSummary = $("deviceSummary");
const deviceToggleButton = $("deviceToggleButton");
const deviceChevron = $("deviceChevron");
const devicePanelBody = $("devicePanelBody");
const deviceList = $("deviceList");
const deviceHelp = $("deviceHelp");
const workspaceList = $("workspaceList");
const controlDock = $("controlDock");
const pageContextCard = $("pageContextCard");
const pageContextTitle = $("pageContextTitle");
const pageContextMeta = $("pageContextMeta");
const pageContextHelp = $("pageContextHelp");
const pageAutoSwitchWrap = $("pageAutoSwitchWrap");
const pageAutoSwitch = $("pageAutoSwitch");
const wakeTabBindSwitch = $("wakeTabBindSwitch");
const syncProjectInstructionsButton = $("syncProjectInstructionsButton");
const targetCard = $("targetCard");
const targetTitle = $("targetTitle");
const targetKindBadge = $("targetKindBadge");
const targetDetails = $("targetDetails");
const unpinButton = $("unpinButton");
const inspectButton = $("inspectButton");
const readTailButton = $("readTailButton");
const agentQuickActions = $("agentQuickActions");
const interruptButton = $("interruptButton");
const composer = $("composer");
const composerFooter = $("composerFooter");
const riskBadge = $("riskBadge");
const blockedReason = $("blockedReason");
const actionHeading = $("actionHeading");
const modeTabs = $("modeTabs");
const modeHelp = $("modeHelp");
const sendButton = $("sendButton");
const actionModeBadge = $("actionModeBadge");
const result = $("result");
const entitlementTierBadge = $("entitlementTierBadge");
const themeToggleButton = $("themeToggleButton");
const nativeHostSetupCard = $("nativeHostSetupCard");
const nativeHostSetupTitle = $("nativeHostSetupTitle");
const nativeHostSetupHint = $("nativeHostSetupHint");
const nativeHostCommand = $("nativeHostCommand");
const copyNativeHostCmdButton = $("copyNativeHostCmdButton");
const retryNativeHostButton = $("retryNativeHostButton");
const readOnlyUpgradeBanner = $("readOnlyUpgradeBanner");
const upgradeBannerBadge = $("upgradeBannerBadge");
const dismissUpgradeBannerButton = $("dismissUpgradeBannerButton");
const upgradeBannerMessage = $("upgradeBannerMessage");
const upgradeBannerRetryHint = $("upgradeBannerRetryHint");
const upgradeBannerActions = $("upgradeBannerActions");
const upgradeUnlockLink = $("upgradeUnlockLink");

function bg(message) {
  return new Promise((resolve) => {
    chrome.runtime.sendMessage(message, (response) => {
      if (chrome.runtime.lastError) resolve({ ok: false, error: chrome.runtime.lastError.message });
      else resolve(response || { ok: false, error: "empty-response" });
    });
  });
}

function runtimeErrorPresentation(response) {
  const raw = String(response?.error || "").trim();
  const failure = nativeHostFailure(raw);
  // Distinct remediations: an absent host is installed with native-host
  // install, while an installed host owned by another origin is switched with
  // native-host use <channel>. Never echo the raw token as the only message.
  if (failure === "owner-inactive") return { message: t("native_host_owner_inactive"), detail: raw };
  if (failure === "host-missing") return { message: t("native_host_help"), detail: raw };
  return {
    message: raw || t("cc_runtime_request_failed", {
      status: response?.status ? ` (${response.status})` : "",
    }),
    detail: raw,
  };
}

function statusDotClass(status) {
  if (status === "working") return "working";
  if (status === "done" || status === "idle") return "done";
  if (status === "blocked") return "blocked";
  return "";
}

function statusLabel(status) {
  if (status === "working") return t("cc_status_working");
  if (status === "done") return t("cc_status_done");
  if (status === "idle") return t("cc_status_idle");
  if (status === "blocked") return t("cc_status_blocked");
  if (status === "terminal-only") return t("cc_status_terminal");
  return t("cc_status_unknown");
}

function activityLabel(at, nowMs = Date.now()) {
  const value = Date.parse(at || "");
  if (!Number.isFinite(value)) return "—";
  const seconds = Math.max(0, Math.floor((nowMs - value) / 1000));
  if (seconds < 10) return t("cc_time_now");
  if (seconds < 60) return t("cc_time_seconds_ago", { value: seconds });
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return t("cc_time_minutes_ago", { value: minutes });
  return t("cc_time_hours_ago", { value: Math.floor(minutes / 60) });
}

function fleetStatusDot(device) {
  if (device?.authorization === "revoked" || device?.connection === "offline") return "offline";
  if (device?.authorization === "suspended" || device?.connection === "stale") return "stale";
  if (device?.connection === "online" && device?.health === "ok") return "healthy";
  return "";
}

function deviceAuthorizationLabel(value) {
  const key = `cc_device_authorization_${String(value || "unknown")}`;
  const label = t(key);
  return label === key ? String(value || t("cc_status_unknown")) : label;
}

function deviceConnectionLabel(value) {
  const key = `cc_device_connection_${String(value || "offline")}`;
  const label = t(key);
  return label === key ? String(value || t("cc_status_unknown")) : label;
}

function deviceLastSeenLabel(value) {
  const ms = Number(value);
  if (!Number.isFinite(ms) || ms < 0) return t("cc_device_last_seen_unknown");
  if (ms < 10_000) return t("cc_time_now");
  if (ms < 60_000) return t("cc_time_seconds_ago", { value: Math.floor(ms / 1000) });
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) return t("cc_time_minutes_ago", { value: minutes });
  return t("cc_time_hours_ago", { value: Math.floor(minutes / 60) });
}

function fleetFailureText(response) {
  const code = String(response?.code || "");
  if (code === "native_origin_not_active") return t("native_host_owner_inactive");
  if (code === "native_host_not_installed") return t("cc_devices_native_host_missing");
  if (code === "device_inventory_admin_required") return t("cc_devices_owner_required");
  if (response?.http_status === 404 || code === "not_found" || code === "device_inventory_platform_unsupported") {
    return t("cc_devices_runtime_unavailable");
  }
  return t("cc_devices_unavailable", { error: response?.error || code || "unknown" });
}

function renderDevicePanelCollapse() {
  devicePanelBody.hidden = devicePanelCollapsed;
  deviceToggleButton.setAttribute("aria-expanded", String(!devicePanelCollapsed));
  deviceToggleButton.title = t(devicePanelCollapsed ? "cc_devices_expand" : "cc_devices_collapse");
  deviceChevron.textContent = devicePanelCollapsed ? "›" : "⌄";
}

async function persistDevicePanelCollapse() {
  try {
    await chrome.storage.local.set({ [DEVICE_PANEL_COLLAPSED_KEY]: devicePanelCollapsed });
  } catch (_) { /* UI state remains valid for this panel lifetime. */ }
}

function renderFleet() {
  deviceList.replaceChildren();
  deviceHelp.hidden = true;
  deviceHelp.className = "device-help";
  deviceHelp.textContent = "";

  if (fleetContext.loading) {
    const loading = document.createElement("div");
    loading.className = "device-empty";
    loading.textContent = t("cc_devices_loading");
    deviceList.appendChild(loading);
    deviceSummary.textContent = "";
    return;
  }

  const response = fleetContext.response;
  if (!response?.ok) {
    deviceSummary.textContent = "";
    const empty = document.createElement("div");
    empty.className = "device-empty";
    empty.textContent = t("cc_devices_not_available");
    deviceList.appendChild(empty);
    deviceHelp.hidden = false;
    deviceHelp.classList.add("error");
    deviceHelp.textContent = fleetFailureText(response || { error: fleetContext.error });
    return;
  }

  // Revoked identities are authorization tombstones, not current fleet members.
  // Edge filters them too; keep this defensive filter for older/stale runtimes.
  const devices = Array.isArray(response.devices)
    ? response.devices.filter((device) => device?.authorization !== "revoked")
    : [];
  devices.sort((a, b) => {
    const rank = (device) => device.connection === "online" ? 0
      : device.connection === "stale" ? 1 : 2;
    return rank(a) - rank(b) || String(a.name || a.device_id).localeCompare(String(b.name || b.device_id));
  });
  const online = devices.filter((device) => device.authorization === "active" && device.connection === "online").length;
  deviceSummary.textContent = t("cc_devices_summary", { online, total: devices.length });
  const observedAt = Number(response.observed_at_ms || 0);
  deviceSummary.title = observedAt > 0
    ? t("cc_devices_observed", { value: new Date(observedAt).toLocaleTimeString() })
    : "";

  if (!devices.length) {
    const empty = document.createElement("div");
    empty.className = "device-empty";
    empty.textContent = t("cc_devices_empty");
    deviceList.appendChild(empty);
    return;
  }

  const localDeviceId = String(response.local?.device_id || "");
  for (const device of devices) {
    const row = document.createElement("div");
    row.className = "device-row";

    const dot = document.createElement("span");
    dot.className = `dot ${fleetStatusDot(device)}`;

    const main = document.createElement("div");
    main.className = "device-main";
    const nameLine = document.createElement("div");
    nameLine.className = "device-name-line";
    const name = document.createElement("span");
    name.className = "device-name";
    name.textContent = device.name || device.device_id || t("cc_status_unknown");
    nameLine.appendChild(name);
    if (localDeviceId && device.device_id === localDeviceId) {
      const current = document.createElement("span");
      current.className = "device-this";
      current.textContent = t("cc_device_this");
      nameLine.appendChild(current);
    }
    const meta = document.createElement("div");
    meta.className = "device-meta";
    const runtime = [device.runtime_version, device.runtime_generation].filter(Boolean).join(" · ") || t("cc_status_unknown");
    const staleGeneration = localDeviceId === device.device_id && response.local?.link_generation_stale === true
      ? ` · ${t("cc_device_generation_stale")}` : "";
    meta.textContent = `${deviceAuthorizationLabel(device.authorization)} · ${deviceConnectionLabel(device.connection)} · ${String(device.health || t("cc_status_unknown"))} · ${runtime}${staleGeneration}`;
    main.append(nameLine, meta);

    const lastSeen = document.createElement("span");
    lastSeen.className = "device-last-seen";
    lastSeen.textContent = deviceLastSeenLabel(device.last_seen_ago_ms);
    lastSeen.title = device.device_id || "";
    row.append(dot, main, lastSeen);
    deviceList.appendChild(row);
  }
}

async function refreshFleet() {
  fleetContext = { ...fleetContext, loading: true, error: null };
  renderFleet();
  const response = await bg({ type: "mmmux_control_fleet" });
  fleetContext = {
    loading: false,
    response,
    error: response?.error || null,
    updatedAt: Date.now(),
  };
  renderFleet();
}

function paneSummary(pane) {
  if (pane.terminal_title) return pane.terminal_title;
  if (pane.last_output) {
    const lines = String(pane.last_output).trim().split("\n").filter(Boolean);
    return lines.at(-1) || "";
  }
  return pane.agent
    ? `${pane.agent.name || pane.agent.kind || "agent"} · ${statusLabel(pane.status)}`
    : t("cc_status_terminal");
}

function applyStaticI18n() {
  const locale = getLocale();
  document.documentElement.lang = locale === "zh" ? "zh-CN" : locale;
  document.title = t("cc_title");
  document.querySelectorAll("[data-i18n]").forEach((element) => {
    const key = element.getAttribute("data-i18n");
    if (key) element.textContent = t(key);
  });
  document.querySelectorAll("[data-i18n-aria]").forEach((element) => {
    const key = element.getAttribute("data-i18n-aria");
    if (key) element.setAttribute("aria-label", t(key));
  });
  document.querySelectorAll("[data-i18n-title]").forEach((element) => {
    const key = element.getAttribute("data-i18n-title");
    if (key) element.setAttribute("title", t(key));
  });
}

function normalizeThemePreference(value) {
  return value === "light" || value === "dark" ? value : "system";
}

function themeLabel(pref) {
  if (pref === "light") return t("theme_light");
  if (pref === "dark") return t("theme_dark");
  return t("theme_system");
}

function applyThemePreference(value) {
  themePreference = normalizeThemePreference(value);
  const root = document.documentElement;
  if (themePreference === "system") {
    delete root.dataset.theme;
  } else {
    root.dataset.theme = themePreference;
  }
  const meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) meta.setAttribute("content", themePreference === "system" ? "light dark" : themePreference);
  if (themeToggleButton) {
    themeToggleButton.textContent = themePreference === "light" ? "☀" : themePreference === "dark" ? "☾" : "◐";
    const label = t("cc_theme_toggle_title", { mode: themeLabel(themePreference) });
    themeToggleButton.title = label;
    themeToggleButton.setAttribute("aria-label", label);
  }
}

function renderNativeHostSetupCard() {
  if (!nativeHostSetupCard) return;
  if (runtimeHealthy || (lastRuntimeFailure !== "host-missing" && lastRuntimeFailure !== "owner-inactive")) {
    nativeHostSetupCard.hidden = true;
    return;
  }
  nativeHostSetupCard.hidden = false;
  const isOwnerInactive = lastRuntimeFailure === "owner-inactive";
  if (nativeHostSetupTitle) {
    nativeHostSetupTitle.textContent = t(isOwnerInactive ? "cc_native_host_owner_title" : "cc_native_host_setup_title");
  }
  if (nativeHostSetupHint) {
    nativeHostSetupHint.textContent = t(isOwnerInactive ? "cc_native_host_owner_hint" : "cc_native_host_setup_hint");
  }
  if (nativeHostCommand) nativeHostCommand.textContent = NATIVE_HOST_INSTALL_CMD;
  if (copyNativeHostCmdButton) copyNativeHostCmdButton.textContent = t("cc_native_host_copy_cmd");
  if (retryNativeHostButton) retryNativeHostButton.textContent = t("cc_native_host_retry");
}

function siteLabel(site) {
  if (site === "chatgpt") return "ChatGPT";
  if (site === "claude" || site === "claude.ai") return "Claude";
  if (site === "gemini") return "Gemini";
  if (site === "grok") return t("cc_site_grok");
  if (site === "perplexity") return t("cc_site_perplexity");
  if (site === "notion") return t("cc_site_notion");
  if (site === "z.ai" || site === "zai") return "z.ai";
  if (site === "deepseek") return t("cc_site_deepseek");
  if (site === "doubao") return t("cc_site_doubao");
  return site || t("cc_page_unknown_site");
}

function shortIdentity(value, max = 18) {
  const text = String(value || "");
  return text.length > max ? `${text.slice(0, 8)}…${text.slice(-6)}` : text;
}

function pageContextInfo() {
  return pageContext.response?.pageInfo || pageContext.response?.convInfo || null;
}

function pageContextBindings() {
  return Array.isArray(pageContext.response?.sessionBindings) ? pageContext.response.sessionBindings : [];
}

function pageContextBindingKey() {
  const info = pageContextInfo();
  return pageContext.response?.bindingKey
    || info?.project_key
    || info?.pageKey
    || info?.convKey
    || null;
}

function pageContextBindingIds() {
  return new Set(pageContextBindings().map((binding) => String(binding?.workspace_id || "")).filter(Boolean));
}

/** Workspaces bound automatically by the extension on this conversation's behalf. */
function pageContextAutoBindingIds() {
  return new Set(pageContextBindings()
    .filter((binding) => binding?.persistence === "auto")
    .map((binding) => String(binding?.workspace_id || ""))
    .filter(Boolean));
}

function projectInstructionContext(state) {
  const info = pageContextInfo();
  if (info?.site !== "chatgpt") return null;
  const bindings = pageContextBindings().filter((binding) => binding?.project_id && binding?.workspace_id);
  if (!bindings.length) return null;
  const projectId = String(info.project_id || bindings[0].project_id || "").trim();
  if (!projectId) return null;
  const projectName = String(info.project_name || bindings.find((binding) => binding.project_name)?.project_name || projectId).trim();
  const workspaces = new Map((state.workspaces || []).map((workspace) => [String(workspace.workspace_id), workspace]));
  const devices = new Map((fleetContext.response?.devices || []).map((device) => [String(device.device_id || ""), device]));
  const rows = [];
  const seen = new Set();
  for (const binding of bindings.slice(0, 20)) {
    const workspaceId = String(binding.workspace_id || "").trim();
    if (!workspaceId || seen.has(workspaceId)) continue;
    seen.add(workspaceId);
    const workspace = workspaces.get(workspaceId) || null;
    const deviceId = String(binding.device_id || workspace?.device_id || "").trim();
    const device = devices.get(deviceId) || null;
    const deviceName = String(device?.name || deviceId || "unknown").trim();
    const workspaceLabel = String(binding.workspace_label || workspace?.label || workspaceId).trim();
    const roots = (Array.isArray(workspace?.roots) && workspace.roots.length ? workspace.roots : binding.project_roots || [])
      .filter((root) => typeof root === "string" && root.trim())
      .map((root) => root.trim())
      .slice(0, 6);
    if (!roots.length && binding.local_project_key) roots.push(String(binding.local_project_key));
    rows.push(`- device: ${deviceName}${deviceId && deviceName !== deviceId ? ` [${deviceId}]` : ""}; workspace: ${workspaceLabel} [${workspaceId}]; local folders: ${roots.length ? roots.join(", ") : "unknown"}`);
  }
  if (!rows.length) return null;
  const managedBlock = [
    "[MMMUX_PROJECT_CONTEXT_START]",
    "mmmux managed project mapping. Re-sync this block from the mmmux extension when mappings change.",
    `ChatGPT project: ${projectName}${projectName !== projectId ? ` [${projectId}]` : ""}`,
    "Work locations:",
    ...rows,
    "For work in this ChatGPT Project, use these mapped locations before asking the user to identify a device or folder. Refresh live mmmux state before execution; when live state conflicts with this block, live state is current.",
    "[MMMUX_PROJECT_CONTEXT_END]",
  ].join("\n");
  return { projectId, projectName, managedBlock };
}

function renderPageContext(state) {
  const info = pageContextInfo();
  const bindings = pageContextBindings();
  const supported = Boolean(info?.site);

  if (pageContext.loading && !supported) {
    pageContextCard.hidden = true;
    return;
  }

  if (!supported) {
    pageContextCard.hidden = true;
    return;
  }

  pageContextCard.hidden = false;
  const rawConvId = info.conversation_id
    ? shortIdentity(info.conversation_id, 6)
    : (info.project_id ? shortIdentity(String(info.project_id).replace(/^g-p-/, ""), 6) : "");
  const shortConv = rawConvId ? `#${rawConvId}` : "";
  pageContextTitle.textContent = shortConv ? `${siteLabel(info.site)} ${shortConv}` : siteLabel(info.site);
  const accountDisplay = typeof pageContext.response?.accountDisplay === "string"
    ? pageContext.response.accountDisplay
    : "";
  const statusText = info.is_site_home
    ? t("cc_page_site_home_meta")
    : bindings.length
      ? t("cc_page_binding_count", { count: bindings.length })
      : t("cc_page_unbound");
  pageContextMeta.textContent = accountDisplay ? `${accountDisplay} · ${statusText}` : statusText;
  const identity = [];
  if (info.project_id) identity.push(t("cc_page_project_id", { value: shortIdentity(info.project_id, 48) }));
  if (info.conversation_id) identity.push(t("cc_page_conversation_id", { value: shortIdentity(info.conversation_id, 48) }));
  pageContextTitle.title = identity.join(" · ");
  pageContextMeta.title = identity.join(" · ");
  let helpText = pageContext.error || "";
  if (!helpText) {
    const diag = pageContext.response?.wakeDiagnostics || null;
    if (diag?.registration?.ok === false) {
      helpText = t("cc_page_diag_reg_blocked", {
        reason: String(diag.registration.reason || diag.registration.status || "unknown"),
      });
    } else if (diag?.connector?.ok === false && diag.connector.reason === "connector-masked-by-notebook") {
      helpText = t("cc_page_diag_connector_masked_by_notebook");
    } else if (diag?.connector?.notebookLocked === true
      || (diag?.connector?.ok === false && diag.connector.reason === "notebook-context-blocks-connector")) {
      helpText = t("cc_page_diag_notebook_locked");
    } else if (diag?.lastWake?.ok === false) {
      helpText = t("cc_page_diag_wake_failed", {
        reason: String(diag.lastWake.reason || diag.lastWake.error || diag.lastWake.blocked || "unknown"),
      });
    }
  }
  pageContextHelp.hidden = !helpText;
  pageContextHelp.textContent = helpText;
  const pageAutoAvailable = Boolean(
    info?.project_id
      || pageContext.response?.config?.conversationAutomationAvailable === true
  );
  if (pageAutoSwitchWrap) pageAutoSwitchWrap.hidden = !pageAutoAvailable;
  if (pageAutoSwitch) {
    const pageAutoEnabled = pageContext.response?.config?.enabled === true;
    pageAutoSwitch.setAttribute("aria-checked", String(pageAutoEnabled));
    pageAutoSwitch.disabled = pageAutoMutationInFlight;
  }
  const projectContext = projectInstructionContext(state);
  syncProjectInstructionsButton.hidden = !projectContext;
  syncProjectInstructionsButton.disabled = projectInstructionsSyncInFlight || !projectContext;
  syncProjectInstructionsButton.textContent = projectInstructionsSyncInFlight
    ? t("cc_project_instructions_syncing")
    : projectInstructionsSyncStatus === "done"
      ? t("cc_project_instructions_synced")
      : t("cc_project_instructions_sync");
  syncProjectInstructionsButton.title = projectContext ? t("cc_project_instructions_sync_help") : "";
}

function boundPinnedPaneIdForWorkspace(workspaceId) {
  const ws = String(workspaceId || "");
  if (!ws) return null;
  const row = pageContextBindings().find((binding) => String(binding?.workspace_id || "") === ws);
  return row?.pinned_pane_id ? String(row.pinned_pane_id) : null;
}

function syncPinnedTargetForCurrentConversation(panes = store.get().panes || []) {
  const bindingKey = pageContextBindingKey();
  if (!bindingKey) return;
  const paneList = Array.isArray(panes) ? panes : [];
  const boundWithPin = pageContextBindings().find((binding) => Boolean(binding?.pinned_pane_id)) || null;
  if (boundWithPin?.pinned_pane_id) {
    const matched = paneList.find((pane) => pane.pane_id === boundWithPin.pinned_pane_id);
    if (matched) {
      pinnedTarget = createPinnedTarget(matched);
      return;
    }
    pinnedTarget = {
      pane_id: String(boundWithPin.pinned_pane_id),
      workspace_id: String(boundWithPin.workspace_id || ""),
      agent: null,
      stale: false,
    };
    return;
  }
  const savedConvTarget = convPinnedTargets[bindingKey] || null;
  if (savedConvTarget?.workspace_id && pageContextBindingIds().has(String(savedConvTarget.workspace_id))) {
    // Bound workspace has no pinned_pane_id (e.g. displaced by another conversation claiming it).
    void persistConvPinnedTarget(bindingKey, null);
    pinnedTarget = null;
    return;
  }
  pinnedTarget = savedConvTarget;
}

async function resolveCurrentTargetTab() {
  let localTabs = [];
  try {
    localTabs = await chrome.tabs.query({ active: true, currentWindow: true });
  } catch (_) {}
  const winId = Number.isInteger(localTabs[0]?.windowId) ? localTabs[0].windowId : null;
  try {
    const resolved = await bg({ type: "h2w_resolve_active_tab", windowId: winId });
    if (resolved?.ok && resolved.tab?.id) {
      return localTabs.find((tab) => tab.id === resolved.tab.id) || resolved.tab;
    }
  } catch (_) {}
  return localTabs[0] || null;
}

async function persistConvPinnedTarget(bindingKey, target) {
  if (!bindingKey) return;
  const next = { ...convPinnedTargets };
  delete next[bindingKey];
  if (target?.pane_id) {
    next[bindingKey] = target;
  }
  const keys = Object.keys(next);
  while (keys.length > CONV_TARGETS_MAX) {
    delete next[keys.shift()];
  }
  convPinnedTargets = next;
  await chrome.storage.local.set({ [CONV_TARGETS_KEY]: convPinnedTargets });
}

async function refreshPageContext() {
  const seq = ++pageContextRefreshSeq;
  let tab = null;
  try { tab = await resolveCurrentTargetTab(); }
  catch (error) {
    if (seq !== pageContextRefreshSeq) return;
    pageContext = { loading: false, tabId: null, windowId: null, response: null, error: String(error?.message || error) };
    renderAll();
    return;
  }
  if (seq !== pageContextRefreshSeq) return;
  if (!tab?.id) {
    pageContext = { loading: false, tabId: null, windowId: tab?.windowId || null, response: null, error: null };
    renderAll();
    return;
  }
  const sameTab = pageContext.tabId === tab.id;
  pageContext = {
    loading: true,
    tabId: tab.id,
    windowId: tab.windowId ?? null,
    response: sameTab ? pageContext.response : null,
    error: null,
  };
  renderPageContext(store.get());
  const response = await bg({ type: "h2w_state", tabId: tab.id });
  if (seq !== pageContextRefreshSeq) return;
  pageContext = {
    loading: false,
    tabId: tab.id,
    windowId: tab.windowId ?? null,
    response,
    error: response?.error || null,
  };
  syncPinnedTargetForCurrentConversation(store.get().panes || []);
  renderAll();
}

function seedExpansion(state) {
  if (expansionSeeded) return;
  const workspaces = sortWorkspaces(state.workspaces || []);
  if (!workspaces.length) return;
  for (const workspace of workspaces) {
    if (
      expandedWorkspaces.size < 3
      || workspace.panes?.some((pane) => pane.status === "blocked" || pane.status === "working")
    ) {
      expandedWorkspaces.add(workspace.workspace_id);
    }
  }
  expansionSeeded = true;
}

function restoreExpansionPreference(value) {
  if (!Array.isArray(value)) return false;
  expandedWorkspaces.clear();
  for (const workspaceId of value) {
    const id = String(workspaceId || "").trim();
    if (id) expandedWorkspaces.add(id);
  }
  expansionSeeded = true;
  return true;
}

async function persistExpansionPreference() {
  expansionSeeded = true;
  try {
    await chrome.storage.local.set({
      [EXPANDED_WORKSPACES_KEY]: [...expandedWorkspaces].sort(),
    });
  } catch (_) { /* UI state remains valid for this panel lifetime. */ }
}

function currentPane() {
  if (!pinnedTarget?.pane_id) return null;
  return (store.get().panes || []).find((pane) => pane.pane_id === pinnedTarget.pane_id) || null;
}

function reconcileTarget() {
  pinnedTarget = revalidatePinnedTarget(pinnedTarget, store.get().panes || []);
  return pinnedTarget;
}

function renderRuntime(state) {
  const stats = controlCenterStats(state);
  const presentation = runtimePresentation({ runtimeHealthy, eventStreamHealthy });
  runtimeDot.className = `dot ${presentation.dot}`;
  const runtimeLabel = !runtimeHealthy
    ? t("cc_runtime_unavailable")
    : eventStreamHealthy === false
      ? t("cc_runtime_reconnecting")
      : t("cc_runtime_healthy");
  runtimeText.textContent = runtimeLabel;
  const runtimeHint = `${t("cc_brand")} Runtime · ${runtimeLabel}`;
  runtimeDot.title = runtimeHint;
  runtimeDot.setAttribute("aria-label", runtimeHint);
  if (stats.working > 0) {
    runtimeStats.hidden = false;
    runtimeStats.textContent = t("cc_stats", stats);
    runtimeStats.title = t("cc_stats", stats);
  } else {
    runtimeStats.hidden = true;
    runtimeStats.textContent = "";
    runtimeStats.title = "";
  }
}

function renderWorkspaceTree(state) {
  seedExpansion(state);
  controlDock.remove();
  controlDock.hidden = true;
  workspaceList.replaceChildren();
  const pageBoundIds = pageContextBindingIds();
  const pageAutoBoundIds = pageContextAutoBindingIds();
  const workspaces = workspaceRowsForPage(state.workspaces || [], pageContextBindings());
  if (!workspaces.length) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = runtimeHealthy ? t("cc_no_panes") : t("cc_runtime_unavailable");
    workspaceList.appendChild(empty);
    return;
  }

  const fragment = document.createDocumentFragment();
  const pageSupported = Boolean(pageContextBindingKey() && pageContext.tabId && !pageContext.loading);
  const bindingBusy = Boolean(bindingMutationWorkspaceId);
  for (const workspace of workspaces) {
    const workspaceId = String(workspace.workspace_id);
    const workspaceName = workspace.label || workspaceId;
    const contextBound = pageBoundIds.has(workspaceId);
    const hasBlockedPane = (workspace.panes || []).some((pane) => pane.status === "blocked");
    const section = document.createElement("section");
    section.className = [
      "workspace",
      contextBound ? "context-bound" : "",
      hasBlockedPane ? "needs-input" : "",
    ].filter(Boolean).join(" ");
    section.dataset.workspaceId = workspaceId;

    const header = document.createElement("div");
    header.className = "workspace-header";
    const expanded = expandedWorkspaces.has(workspaceId) || hasBlockedPane;

    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "workspace-toggle";
    toggle.dataset.workspaceToggle = workspaceId;
    toggle.setAttribute("aria-expanded", String(expanded));

    const chevron = document.createElement("span");
    chevron.className = "chevron";
    chevron.textContent = expanded ? "▾" : "▸";
    const stateDot = document.createElement("span");
    stateDot.className = `dot ${hasBlockedPane ? "blocked" : statusDotClass(workspaceAggregateStatus(workspace))}`;
    const nameWrap = document.createElement("span");
    nameWrap.className = "workspace-name-wrap";
    const name = document.createElement("span");
    name.className = "workspace-name";
    name.textContent = workspaceName;
    nameWrap.appendChild(name);
    if (hasBlockedPane) {
      const badge = document.createElement("span");
      badge.className = "needs-input-pill";
      badge.textContent = t("cc_needs_input_badge");
      nameWrap.appendChild(badge);
    }
    const id = document.createElement("span");
    id.className = "workspace-id";
    id.textContent = workspaceId;
    const count = document.createElement("span");
    count.className = "workspace-count";
    const workingCount = (workspace.panes || []).filter((pane) => pane.status === "working").length;
    const paneCount = workspace.panes?.length || 0;
    count.textContent = t("cc_workspace_count", { panes: paneCount });
    count.title = t("cc_workspace_count_detail", { panes: paneCount, working: workingCount });
    count.setAttribute("aria-label", count.title);
    toggle.append(chevron, stateDot, nameWrap, id, count);

    header.appendChild(toggle);
    if (pageSupported) {
      const bindingToggle = document.createElement("button");
      const contextAutoBound = contextBound && pageAutoBoundIds.has(workspaceId);
      bindingToggle.type = "button";
      bindingToggle.className = [
        "workspace-binding-toggle",
        bindingMutationWorkspaceId === workspaceId ? "binding-busy" : "",
        contextAutoBound ? "context-auto-bound" : "",
      ].filter(Boolean).join(" ");
      bindingToggle.dataset.workspaceBindingAction = workspaceId;
      bindingToggle.setAttribute("role", "switch");
      bindingToggle.setAttribute("aria-checked", String(contextBound));
      bindingToggle.setAttribute("aria-pressed", String(contextBound));
      bindingToggle.disabled = bindingBusy;
      const bindingLabel = document.createElement("span");
      bindingLabel.className = "sr-only";
      bindingLabel.textContent = bindingMutationWorkspaceId === workspaceId
        ? t("cc_workspace_binding_updating")
        : contextBound
          ? (contextAutoBound ? t("cc_workspace_bound_auto") : t("cc_workspace_bound"))
          : t("cc_workspace_bind");
      const bindingThumb = document.createElement("span");
      bindingThumb.className = "mm-switch-thumb";
      bindingThumb.setAttribute("aria-hidden", "true");
      bindingToggle.append(bindingLabel, bindingThumb);
      bindingToggle.title = bindingBusy
        ? t("cc_workspace_binding_busy_reason")
        : contextAutoBound
          ? t("cc_workspace_bound_auto_hint", { workspace: workspaceName })
          : contextBound
            ? t("cc_workspace_unbind_hint", { workspace: workspaceName })
            : t("cc_workspace_bind_hint", { workspace: workspaceName });
      bindingToggle.setAttribute("aria-label", contextBound
        ? t("cc_workspace_unbind_aria", { workspace: workspaceName })
        : t("cc_workspace_bind_aria", { workspace: workspaceName }));
      header.appendChild(bindingToggle);
    }
    section.appendChild(header);

    if (expanded) {
      const panes = document.createElement("div");
      panes.className = "panes";
      const paneOrder = (pane) => {
        if (pane.status === "blocked") return 0;
        if (pane.status === "working") return 1;
        if (pane.status === "done") return 2;
        if (pane.status === "idle") return 3;
        return 4;
      };
      const sortedPanes = [...(workspace.panes || [])].sort((a, b) => paneOrder(a) - paneOrder(b));
      for (const pane of sortedPanes) {
        const row = document.createElement("div");
        row.className = [
          "pane",
          pane.status === "blocked" ? "pane-blocked" : "",
          pinnedTarget?.pane_id === pane.pane_id ? "pinned" : "",
        ].filter(Boolean).join(" ");
        row.dataset.paneId = pane.pane_id;
        row.title = contextBound ? t("cc_pin_for_conversation_hint") : t("cc_pin_hint");

        const first = document.createElement("div");
        first.className = "pane-line";
        const dot = document.createElement("span");
        dot.className = `dot ${statusDotClass(pane.status)}`;
        const paneId = document.createElement("span");
        paneId.className = "pane-id";
        paneId.textContent = pane.pane_id;
        const agent = document.createElement("span");
        agent.className = "pane-agent";
        agent.textContent = pane.agent?.name || pane.agent?.kind || t("cc_terminal");
        const focus = document.createElement("span");
        focus.className = "focus-badge";
        focus.textContent = pane.focused ? t("cc_focused") : "";
        const isBoundPinned = boundPinnedPaneIdForWorkspace(workspace.workspace_id) === pane.pane_id;
        const pinBadge = isBoundPinned ? document.createElement("span") : null;
        if (pinBadge) {
          pinBadge.className = "pane-pin-badge";
          pinBadge.textContent = t("cc_pane_pinned_badge");
        }
        const status = document.createElement("span");
        status.className = "status";
        status.textContent = statusLabel(pane.status);
        if (pinBadge) first.append(dot, paneId, agent, focus, pinBadge, status);
        else first.append(dot, paneId, agent, focus, status);

        const meta = document.createElement("div");
        meta.className = "pane-meta";
        const elapsed = pane.agent?.started_at ? formatElapsed(pane.agent.started_at) : "—";
        const activity = activityLabel(pane.agent?.last_activity_at || pane.last_event_at);
        meta.textContent = t("cc_meta", {
          cwd: pane.cwd || pane.project_root || "—",
          elapsed,
          activity,
        });

        const summary = document.createElement("div");
        summary.className = "pane-summary";
        summary.textContent = paneSummary(pane);
        row.append(first, meta, summary);
        if (pinnedTarget?.pane_id === pane.pane_id) {
          controlDock.hidden = false;
          row.appendChild(controlDock);
        }
        panes.appendChild(row);
      }
      section.appendChild(panes);
    }
    fragment.appendChild(section);
  }
  workspaceList.appendChild(fragment);
}

function staleReasonLabel(reason) {
  if (reason === "pane_removed") return t("cc_stale_removed");
  if (reason === "target_revision_changed") return t("cc_stale_replaced");
  return reason || t("cc_status_unknown");
}

function renderTarget() {
  const target = reconcileTarget();
  const pane = currentPane();
  const hasTarget = Boolean(target?.pane_id);
  const stale = target?.stale === true;
  targetCard.classList.toggle("stale", stale);
  unpinButton.disabled = !hasTarget;
  inspectButton.disabled = !hasTarget || stale || !pane;
  readTailButton.disabled = !hasTarget || stale || !pane;
  const interruptDescriptor = buildActionDescriptor(ACTION_TYPES.INTERRUPT, { target });
  agentQuickActions.hidden = !hasTarget || !target?.agent;
  interruptButton.disabled = actionInFlight || !interruptDescriptor.executable;
  const readBlockedReason = !hasTarget
    ? t("cc_pin_first")
    : stale
      ? t("cc_target_stale_disabled_reason")
      : !pane ? t("cc_target_unavailable_reason") : "";
  inspectButton.title = readBlockedReason || t("cc_inspect_state");
  readTailButton.title = readBlockedReason || t("cc_read_tail");
  interruptButton.title = actionInFlight
    ? t("cc_action_busy_reason")
    : interruptDescriptor.executable ? "" : t("cc_stop_unavailable_reason");

  if (!hasTarget) {
    targetTitle.textContent = "";
    targetDetails.textContent = "";
    targetKindBadge.hidden = true;
    targetKindBadge.className = "target-kind-badge";
    actionHeading.textContent = "";
    agentQuickActions.hidden = true;
    controlDock.hidden = true;
    return;
  }
  const kind = target.agent ? "agent" : "terminal";
  targetKindBadge.hidden = true;
  targetKindBadge.className = `target-kind-badge ${kind}`;
  actionHeading.textContent = "";
  targetTitle.textContent = target.agent
    ? t("cc_agent_actions_for", { agent: target.agent?.name || target.agent?.kind || "Agent" })
    : t("cc_terminal_actions");
  targetDetails.textContent = stale ? t("cc_target_stale_short") : statusLabel(target.status);
}

function modePresentation(mode) {
  if (mode === ACTION_TYPES.STEER) {
    return { help: "cc_mode_steer_help", placeholder: "cc_placeholder_steer" };
  }
  if (mode === ACTION_TYPES.MMMUX_METHOD) {
    return { help: "cc_mode_mmmux_help", placeholder: "cc_placeholder_herdr" };
  }
  if ([ACTION_TYPES.TERMINAL_TEXT, ACTION_TYPES.TERMINAL_INPUT].includes(mode)) {
    return { help: "cc_mode_terminal_help", placeholder: "cc_placeholder_terminal" };
  }
  return { help: "cc_mode_prompt_help", placeholder: "cc_placeholder_prompt" };
}

function modeLabelKey(mode) {
  if (mode === ACTION_TYPES.STEER) return "cc_mode_steer";
  if ([ACTION_TYPES.TERMINAL_TEXT, ACTION_TYPES.TERMINAL_INPUT].includes(mode)) return "cc_mode_terminal";
  return "cc_mode_prompt";
}

function renderModeTabs(modes) {
  modeTabs.replaceChildren();
  modeTabs.hidden = modes.length === 0;
  for (const mode of modes) {
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.mode = mode;
    button.textContent = t(modeLabelKey(mode));
    button.classList.toggle("active", mode === selectedMode);
    button.addEventListener("click", () => {
      selectedMode = mode;
      renderComposerState();
    });
    modeTabs.appendChild(button);
  }
}

function riskLabel(mode) {
  const risk = classifyAction(mode);
  if (risk === ACTION_RISK.PROVIDER_STEER) return t("cc_risk_provider");
  if (risk === ACTION_RISK.TERMINAL_MUTATION) return t("cc_risk_terminal");
  if (risk === ACTION_RISK.UNKNOWN) return t("cc_risk_mmmux");
  return t("cc_risk_write");
}

function controlOutcomeLabel(outcome) {
  const key = `cc_outcome_${String(outcome || "failed")}`;
  const label = t(key);
  return label === key ? String(outcome || "failed") : label;
}

function controlOutcomeText(response) {
  const outcome = String(response?.outcome || (response?.ok ? "submitted" : "failed"));
  const lines = [controlOutcomeLabel(outcome)];
  const reason = response?.detail?.capability?.reason
    || response?.detail?.reason
    || response?.message
    || response?.error;
  if (reason && response?.ok !== true) lines.push(String(reason));
  if (outcome === "uncertain") lines.push(t("cc_control_uncertain_hint"));
  return lines.join("\n");
}

async function applyControlResponse(response) {
  const upgradeNotice = extractUpgradeRequiredNotice(response);
  if (upgradeNotice) {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "upgrade_required",
      payload: upgradeNotice,
    });
    renderUpgradeBanner();
    result.textContent = t("cc_outcome_upgrade_required_for_write_and_exec");
    return;
  }
  result.textContent = controlOutcomeText(response);
  if (response?.outcome === "stale_target") {
    pinnedTarget = { ...pinnedTarget, stale: true, stale_reason: "target_revision_changed" };
    await chrome.storage.local.set({ [TARGET_KEY]: pinnedTarget });
    await refreshSnapshot();
  }
}

function renderComposerState() {
  const modes = actionModesForTarget(pinnedTarget);
  if (!modes.includes(selectedMode)) selectedMode = modes[0] || null;
  renderModeTabs(modes);
  const hasMode = Boolean(selectedMode);
  composer.hidden = !hasMode;
  composerFooter.hidden = !hasMode;
  actionModeBadge.hidden = true;
  if (!hasMode) {
    modeHelp.textContent = t("cc_pin_first");
    sendButton.disabled = true;
    return;
  }
  const mode = modePresentation(selectedMode);
  const descriptor = buildActionDescriptor(selectedMode, { target: pinnedTarget });
  riskBadge.textContent = riskLabel(selectedMode);
  modeHelp.textContent = t(mode.help);
  composer.placeholder = t(mode.placeholder);
  actionModeBadge.textContent = descriptor.executable ? t("cc_live_badge") : t("cc_preview_badge");
  actionModeBadge.classList.toggle("live", descriptor.executable);
  if (actionInFlight) blockedReason.textContent = t("cc_action_busy_reason");
  else if (!pinnedTarget?.pane_id) blockedReason.textContent = t("cc_pin_first");
  else if (pinnedTarget.stale) blockedReason.textContent = t("cc_target_stale_short");
  else if (descriptor.executable) blockedReason.textContent = "";
  else blockedReason.textContent = t("cc_preview_only_reason");
  sendButton.textContent = descriptor.executable
    ? (selectedMode === ACTION_TYPES.STEER
      ? t("cc_execute_steer")
      : selectedMode === ACTION_TYPES.TERMINAL_INPUT
        ? t("cc_execute_terminal")
        : t("cc_execute_prompt"))
    : t("cc_preview_action");
  sendButton.disabled = actionInFlight || !pinnedTarget?.pane_id || pinnedTarget?.stale === true;
  sendButton.title = sendButton.disabled ? blockedReason.textContent : "";

}

async function mutateWorkspaceBinding(workspaceId) {
  const info = pageContextInfo();
  const bindingKey = pageContextBindingKey();
  if (!info?.site || !bindingKey || !pageContext.tabId || !workspaceId || bindingMutationWorkspaceId) return;
  const currentlyBound = pageContextBindingIds().has(String(workspaceId));
  const workspace = (store.get().workspaces || []).find((row) => String(row.workspace_id) === String(workspaceId));
  if (!currentlyBound && !workspace) return;

  bindingMutationWorkspaceId = String(workspaceId);
  renderAll();

  const response = currentlyBound
    ? await bg({ type: "h2w_unbind", tabId: pageContext.tabId, binding_key: bindingKey, workspace_id: workspaceId })
    : await bg({
      type: "h2w_bind",
      tabId: pageContext.tabId,
      binding_key: bindingKey,
      workspace_id: workspaceId,
      workspace_label: workspace.label || workspaceId,
      pinned_pane_id: (pinnedTarget?.workspace_id === String(workspaceId) && pinnedTarget?.pane_id)
        ? pinnedTarget.pane_id
        : null,
      local_project_key: workspace.local_project_key || null,
      roots: Array.isArray(workspace.roots) ? workspace.roots : [],
      device_id: workspace.device_id || null,
    });
  const actionError = !response?.ok && response?.error !== "already-bound"
    ? t(currentlyBound ? "cc_page_unbind_failed" : "cc_page_bind_failed", { error: response?.error || "unknown" })
    : null;

  await refreshPageContext();
  bindingMutationWorkspaceId = null;
  if (actionError) pageContext.error = actionError;
  renderAll();
}

try {
  chrome.tabs.onActivated.addListener(() => { void refreshPageContext(); });
  chrome.tabs.onUpdated.addListener((_tabId, changeInfo, tab) => {
    if (tab?.active && (changeInfo?.url || changeInfo?.status === "complete")) void refreshPageContext();
  });
  chrome.windows?.onFocusChanged?.addListener((windowId) => {
    if (windowId !== chrome.windows?.WINDOW_ID_NONE) void refreshPageContext();
  });
} catch (_) {}

function tierDisplayLabel(tier) {
  if (tier === MMMUX_PLAN_TIERS.PRO) return t("cc_tier_pro");
  if (tier === MMMUX_PLAN_TIERS.PERSONAL) return t("cc_tier_personal");
  if (tier === MMMUX_PLAN_TIERS.FREE_STARTER) return t("cc_tier_free_starter");
  return "";
}

function renderUpgradeBanner() {
  if (entitlementTierBadge) {
    const tierLabel = tierDisplayLabel(hotUnlockState.tier);
    if (tierLabel) {
      entitlementTierBadge.hidden = false;
      entitlementTierBadge.textContent = tierLabel;
      entitlementTierBadge.className = "entitlement-tier-badge";
      if (hotUnlockState.tier === MMMUX_PLAN_TIERS.PRO) entitlementTierBadge.classList.add("tier-pro");
      else if (hotUnlockState.tier === MMMUX_PLAN_TIERS.PERSONAL) entitlementTierBadge.classList.add("tier-personal");
      else entitlementTierBadge.classList.add("tier-free");
    } else {
      entitlementTierBadge.hidden = true;
      entitlementTierBadge.textContent = "";
      entitlementTierBadge.className = "entitlement-tier-badge";
    }
  }
  if (!readOnlyUpgradeBanner) return;
  if (hotUnlockState.bannerMode === "hidden") {
    readOnlyUpgradeBanner.hidden = true;
    readOnlyUpgradeBanner.classList.remove("unlocked");
    return;
  }
  readOnlyUpgradeBanner.hidden = false;
  if (hotUnlockState.bannerMode === "unlocked_confirmation") {
    const tierLabel = tierDisplayLabel(hotUnlockState.tier || MMMUX_PLAN_TIERS.PERSONAL);
    readOnlyUpgradeBanner.classList.add("unlocked");
    if (upgradeBannerBadge) upgradeBannerBadge.textContent = t("cc_hot_unlocked_badge", { tier: tierLabel });
    upgradeBannerMessage.textContent = t("cc_hot_unlocked_message", { tier: tierLabel });
    if (upgradeBannerActions) upgradeBannerActions.hidden = true;
    upgradeBannerRetryHint.hidden = false;
    upgradeBannerRetryHint.textContent = t("cc_hot_unlocked_retry_hint");
    return;
  }

  readOnlyUpgradeBanner.classList.remove("unlocked");
  const notice = hotUnlockState.upgradeNotice || {};
  if (upgradeBannerBadge) upgradeBannerBadge.textContent = t("cc_readonly_shield_badge");
  upgradeBannerMessage.textContent = notice.human_message || t("cc_upgrade_default_message");
  if (upgradeBannerActions) upgradeBannerActions.hidden = false;
  upgradeUnlockLink.href = notice.upgrade_url || MMMUX_UNLOCK_BILLING_URL;
  upgradeUnlockLink.textContent = t("cc_unlock_write_exec_cta");
  if (notice.retry_same_session_supported === true) {
    upgradeBannerRetryHint.hidden = false;
    upgradeBannerRetryHint.textContent = t("cc_upgrade_retry_same_session_hint");
  } else {
    upgradeBannerRetryHint.hidden = true;
    upgradeBannerRetryHint.textContent = "";
  }
}

function renderAll() {
  const state = store.get();
  renderDevicePanelCollapse();
  renderUpgradeBanner();
  renderNativeHostSetupCard();
  renderRuntime(state);
  renderPageContext(state);
  renderTarget();
  renderWorkspaceTree(state);
  renderComposerState();
}

const coalescer = createRenderCoalescer(renderAll, {
  delayMs: 40,
  isHidden: () => document.hidden,
});
store.subscribe(() => coalescer.schedule());

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) {
    if (!controlPort) connectControlPort(true);
    if (!fleetContext.updatedAt || Date.now() - fleetContext.updatedAt > 30_000) void refreshFleet();
    coalescer.flush();
  }
});

let activePortGen = 0;
let latestSubscribeNonce = null;

function mintSubscribeNonce() {
  return `sub_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}

async function refreshSnapshot(force = false) {
  runtimeText.textContent = t("cc_runtime_connecting");
  const reqPortGen = activePortGen;
  const reqNonce = mintSubscribeNonce();
  latestSubscribeNonce = reqNonce;
  const response = await bg({ type: "mmmux_control_center_subscribe", force, request_nonce: reqNonce });
  if (reqPortGen !== activePortGen || reqNonce !== latestSubscribeNonce || response?.request_nonce !== reqNonce) {
    return false;
  }
  if (!shouldAcceptControlStateUpdate(hotUnlockState, response)) {
    return false;
  }
  if (Number.isInteger(response?.session_epoch)) {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "subscribe_sync",
      portGen: reqPortGen,
      requestNonce: response.request_nonce,
      expectedNonce: latestSubscribeNonce,
      workerInstanceId: response.worker_instance_id ?? null,
      sessionEpoch: response.session_epoch,
      syncSeq: response.sync_seq ?? null,
      entitlement: response.entitlement ?? null,
      upgradeNotice: response.upgrade_required ?? null,
    });
  }
  if (!response?.ok || !response.state) {
    runtimeHealthy = false;
    const rawError = String(response?.error || "").trim();
    const failureKind = nativeHostFailure(rawError);
    lastRuntimeFailure = (failureKind === "host-missing" || failureKind === "owner-inactive")
      ? failureKind
      : null;
    const failure = runtimeErrorPresentation(response);
    result.textContent = failure.message;
    result.title = failure.detail || "";
    renderAll();
    return false;
  }
  runtimeHealthy = true;
  lastRuntimeFailure = null;
  hasSnapshot = true;
  store.snapshot(response.state);
  renderAll();
  return true;
}

function handleControlMessage(message, portGen = activePortGen) {
  if (portGen !== activePortGen) return;
  if (message?.type === "mmmux_control_state" && message.state) {
    if (!shouldAcceptControlStateUpdate(hotUnlockState, message)) return;
    runtimeHealthy = true;
    hasSnapshot = true;
    eventStreamHealthy = true;
    store.snapshot(message.state);
  } else if (message?.type === "mmmux_control_session_sync") {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "port_handshake",
      portGen,
      workerInstanceId: message.worker_instance_id ?? null,
      sessionEpoch: message.session_epoch,
      syncSeq: message.sync_seq ?? null,
      entitlement: message.entitlement ?? null,
      upgradeNotice: message.upgrade_required ?? null,
    });
    renderUpgradeBanner();
  } else if (message?.type === "mmmux_control_event" && message.event) {
    eventStreamHealthy = true;
    const eventNotice = extractUpgradeRequiredNotice(message.event);
    if (eventNotice) {
      hotUnlockState = transitionHotUnlockState(hotUnlockState, {
        type: "upgrade_required",
        payload: eventNotice,
        workerInstanceId: message.worker_instance_id ?? message.event?.worker_instance_id ?? null,
        sessionEpoch: message.session_epoch ?? message.event?.session_epoch ?? hotUnlockState.sessionEpoch,
        syncSeq: message.sync_seq ?? message.event?.sync_seq ?? null,
      });
      renderUpgradeBanner();
    }
    store.event(message.event);
  } else if (message?.type === "mmmux_control_entitlement_updated" && message.entitlement) {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "entitlement_update",
      payload: message.entitlement,
      workerInstanceId: message.worker_instance_id ?? null,
      sessionEpoch: message.session_epoch ?? message.entitlement.session_epoch ?? null,
      syncSeq: message.sync_seq ?? null,
    });
    renderUpgradeBanner();
  } else if (message?.type === "mmmux_control_upgrade_required" && message.notice) {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "upgrade_required",
      payload: message.notice,
      workerInstanceId: message.worker_instance_id ?? null,
      sessionEpoch: message.session_epoch ?? message.notice?.session_epoch ?? null,
      syncSeq: message.sync_seq ?? null,
    });
    renderUpgradeBanner();
  } else if (message?.type === "mmmux_control_upgrade_cleared") {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "dismiss",
      workerInstanceId: message.worker_instance_id ?? null,
      sessionEpoch: message.session_epoch ?? null,
      syncSeq: message.sync_seq ?? null,
    });
    renderUpgradeBanner();
  } else if (message?.type === "mmmux_control_session_reset") {
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "reset_session",
      workerInstanceId: message.worker_instance_id ?? null,
      sessionEpoch: message.session_epoch,
      syncSeq: message.sync_seq ?? null,
    });
    renderUpgradeBanner();
  } else if (message?.type === "mmmux_control_binding_changed") {
    void refreshPageContext();
  } else if (message?.type === "mmmux_control_active_tab_changed") {
    if (Number.isInteger(message.tabId) && message.tabId !== pageContext.tabId) {
      void refreshPageContext();
    }
  } else if (message?.type === "mmmux_control_runtime") {
    eventStreamHealthy = message.healthy === true;
    if (message.healthy === true) runtimeHealthy = true;
    else if (!hasSnapshot) runtimeHealthy = false;
    coalescer.schedule();
  }
}

let controlPort = null;
function connectControlPort(reconcile = false) {
  if (controlPort) return;
  try {
    activePortGen += 1;
    latestSubscribeNonce = null;
    const myPortGen = activePortGen;
    hotUnlockState = transitionHotUnlockState(hotUnlockState, {
      type: "port_disconnected",
      portGen: myPortGen,
    });
    const port = chrome.runtime.connect({ name: "mmmux-control-center" });
    controlPort = port;
    port.onMessage.addListener((msg) => handleControlMessage(msg, myPortGen));
    port.onDisconnect.addListener(() => {
      if (controlPort !== port) return;
      controlPort = null;
      eventStreamHealthy = false;
      activePortGen += 1;
      latestSubscribeNonce = null;
      hotUnlockState = transitionHotUnlockState(hotUnlockState, {
        type: "port_disconnected",
        portGen: activePortGen,
      });
      renderUpgradeBanner();
      coalescer.schedule();
      setTimeout(() => {
        if (!document.hidden) connectControlPort(true);
      }, 250);
    });
    if (reconcile) void refreshSnapshot(true);
  } catch (_) {
    controlPort = null;
  }
}

workspaceList.addEventListener("click", async (event) => {
  if (event.target.closest?.("#controlDock")) return;
  const bindingAction = event.target.closest?.("[data-workspace-binding-action]");
  if (bindingAction) {
    await mutateWorkspaceBinding(bindingAction.dataset.workspaceBindingAction);
    return;
  }
  const toggle = event.target.closest?.("[data-workspace-toggle]");
  if (toggle) {
    const workspaceId = toggle.dataset.workspaceToggle;
    if (expandedWorkspaces.has(workspaceId)) expandedWorkspaces.delete(workspaceId);
    else expandedWorkspaces.add(workspaceId);
    void persistExpansionPreference();
    renderAll();
    return;
  }
  const paneNode = event.target.closest?.("[data-pane-id]");
  if (!paneNode) return;
  const pane = (store.get().panes || []).find((item) => item.pane_id === paneNode.dataset.paneId);
  if (!pane) return;
  const previousPaneId = pinnedTarget?.pane_id || null;
  const bindingKey = pageContextBindingKey();
  const paneIsBoundWorkspace = Boolean(bindingKey && pageContextBindingIds().has(String(pane.workspace_id)));
  if (previousPaneId === pane.pane_id && pinnedTarget?.stale !== true) {
    pinnedTarget = null;
    composer.value = "";
    if (bindingKey) await persistConvPinnedTarget(bindingKey, null);
    else await chrome.storage.local.remove(TARGET_KEY);
    if (paneIsBoundWorkspace && pageContext.tabId) {
      await bg({
        type: "h2w_set_binding_pane",
        tabId: pageContext.tabId,
        binding_key: bindingKey,
        workspace_id: pane.workspace_id,
        pinned_pane_id: null,
      });
      await refreshPageContext();
      return;
    }
    renderAll();
    return;
  }
  const previousKind = pinnedTarget?.pane_id ? (pinnedTarget.agent ? "agent" : "terminal") : null;
  const nextTarget = createPinnedTarget(pane);
  const nextKind = nextTarget.agent ? "agent" : "terminal";
  if (previousPaneId !== nextTarget.pane_id || previousKind !== nextKind) composer.value = "";
  pinnedTarget = nextTarget;
  if (bindingKey) await persistConvPinnedTarget(bindingKey, pinnedTarget);
  else await chrome.storage.local.set({ [TARGET_KEY]: pinnedTarget });
  result.textContent = "";
  if (paneIsBoundWorkspace && pageContext.tabId) {
    await bg({
      type: "h2w_set_binding_pane",
      tabId: pageContext.tabId,
      binding_key: bindingKey,
      workspace_id: pane.workspace_id,
      pinned_pane_id: pinnedTarget.pane_id,
    });
    await refreshPageContext();
    return;
  }
  renderAll();
});

$("refreshButton").addEventListener("click", () => {
  void Promise.all([refreshSnapshot(true), refreshFleet(), refreshPageContext()]);
});
$("collapseButton").addEventListener("click", () => {
  expandedWorkspaces.clear();
  devicePanelCollapsed = true;
  void persistExpansionPreference();
  void persistDevicePanelCollapse();
  renderAll();
});
deviceToggleButton.addEventListener("click", () => {
  devicePanelCollapsed = !devicePanelCollapsed;
  void persistDevicePanelCollapse();
  renderDevicePanelCollapse();
});
syncProjectInstructionsButton.addEventListener("click", async () => {
  if (projectInstructionsSyncInFlight) return;
  const context = projectInstructionContext(store.get());
  if (!context || !pageContext.tabId) return;
  projectInstructionsSyncInFlight = true;
  projectInstructionsSyncStatus = null;
  pageContext = { ...pageContext, error: null };
  renderPageContext(store.get());
  const response = await bg({
    type: "h2w_sync_project_instructions",
    tabId: pageContext.tabId,
    project_id: context.projectId,
    project_name: context.projectName,
    managed_block: context.managedBlock,
  });
  if (response?.ok) {
    projectInstructionsSyncStatus = "done";
    pageContext = { ...pageContext, error: null };
  } else {
    pageContext = {
      ...pageContext,
      error: t("cc_project_instructions_sync_failed", { error: response?.error || "unknown" }),
    };
  }
  projectInstructionsSyncInFlight = false;
  renderAll();
});
$("settingsButton").addEventListener("click", () => chrome.runtime.openOptionsPage());
dismissUpgradeBannerButton?.addEventListener("click", () => {
  hotUnlockState = transitionHotUnlockState(hotUnlockState, { type: "dismiss" });
  renderUpgradeBanner();
  void bg({ type: "mmmux_control_dismiss_upgrade_notice" });
});
unpinButton.addEventListener("click", async () => {
  pinnedTarget = null;
  await chrome.storage.local.remove(TARGET_KEY);
  result.textContent = t("cc_target_cleared");
  renderAll();
});
inspectButton.addEventListener("click", () => {
  const pane = currentPane();
  if (!pane) return;
  const inspect = { ...pane, last_output: pane.last_output ? boundedTail(pane.last_output, 2048) : null };
  result.textContent = JSON.stringify(inspect, null, 2);
});
readTailButton.addEventListener("click", async () => {
  if (!pinnedTarget?.pane_id || pinnedTarget.stale) return;
  readTailButton.disabled = true;
  result.textContent = t("cc_reading_tail");
  const response = await bg({
    type: "mmmux_control_read_tail",
    pane_id: pinnedTarget.pane_id,
    lines: 40,
    max_chars: 4096,
  });
  result.textContent = response?.ok
    ? boundedTail(response.tail || "", 4096) || t("cc_empty_tail")
    : t("cc_read_failed", { error: response?.error || "unknown" });
  renderTarget();
});

interruptButton.addEventListener("click", async () => {
  if (!pinnedTarget?.pane_id || pinnedTarget.stale || actionInFlight) return;
  if (!confirm(t("cc_interrupt_confirm"))) return;
  const descriptor = buildActionDescriptor(ACTION_TYPES.INTERRUPT, { target: pinnedTarget });
  if (!descriptor.executable) return;
  actionInFlight = true;
  renderAll();
  result.textContent = t("cc_interrupt_sending");
  const response = await bg({
    type: "mmmux_control_action",
    request: {
      action: descriptor.action,
      target: descriptor.target,
      args: descriptor.args,
      idempotency_key: `browser-control:${crypto.randomUUID()}`,
    },
  });
  await applyControlResponse(response);
  actionInFlight = false;
  renderAll();
});

sendButton.addEventListener("click", async () => {
  if (!pinnedTarget?.pane_id || pinnedTarget.stale || actionInFlight) return;
  const text = composer.value.trim();
  const descriptor = buildActionDescriptor(selectedMode, {
    target: pinnedTarget,
    text: selectedMode === ACTION_TYPES.MMMUX_METHOD ? "" : text,
    method: selectedMode === ACTION_TYPES.MMMUX_METHOD ? text : null,
  });
  if (!descriptor.executable) {
    result.textContent = JSON.stringify(descriptor, null, 2);
    return;
  }
  if (!text && [ACTION_TYPES.AGENT_PROMPT, ACTION_TYPES.STEER, ACTION_TYPES.TERMINAL_INPUT].includes(selectedMode)) {
    result.textContent = t("cc_control_text_required");
    return;
  }

  actionInFlight = true;
  renderComposerState();
  result.textContent = t("cc_control_sending");
  const request = {
    action: descriptor.action,
    target: descriptor.target,
    args: descriptor.args,
    idempotency_key: `browser-control:${crypto.randomUUID()}`,
  };
  const response = await bg({ type: "mmmux_control_action", request });
  await applyControlResponse(response);
  if (response?.ok && selectedMode === ACTION_TYPES.TERMINAL_INPUT) composer.value = "";
  actionInFlight = false;
  renderAll();
});

async function refreshHubWakePanel() {
  const statusEl = document.getElementById("hubWakeStatusText");
  const badgeEl = document.getElementById("hubWakeBadge");
  if (!statusEl) return;
  const resp = await bg({ type: "mmmux_hub_wake_status" });
  if (!resp?.ok || !resp.status) {
    statusEl.textContent = t("cc_wake_unavailable");
    if (badgeEl) {
      badgeEl.textContent = "";
      badgeEl.className = "status-pill wake-status-pill";
    }
    if (wakeTabBindSwitch) wakeTabBindSwitch.setAttribute("aria-checked", "false");
    return;
  }
  const st = resp.status;
  if (wakeTabBindSwitch) {
    wakeTabBindSwitch.setAttribute("aria-checked", String((st.boundRunsCount || 0) > 0));
  }
  if (badgeEl) {
    badgeEl.textContent = `${st.state || "idle"} · ${st.boundRunsCount || 0}`;
    const pillTone = st.lastError || st.state === "auth_error" || st.state === "paused_kill_switch"
      ? "alert"
      : st.state === "connected" || st.state === "open"
        ? "ok"
        : "";
    badgeEl.className = `status-pill wake-status-pill${pillTone ? ` ${pillTone}` : ""}`;
  }
  const errPart = st.lastError ? ` · ${st.lastError}` : "";
  const actPart = st.lastActionStatus ? ` · ${st.lastActionStatus}` : "";
  statusEl.textContent = `cursor ${st.lastCursor ?? 0}${actPart}${errPart}`;
}

themeToggleButton?.addEventListener("click", () => {
  const idx = THEME_ORDER.indexOf(themePreference);
  const next = THEME_ORDER[(idx + 1) % THEME_ORDER.length];
  applyThemePreference(next);
  try {
    void chrome.storage.local.set({ [THEME_KEY]: next });
  } catch (_) {}
});

copyNativeHostCmdButton?.addEventListener("click", async () => {
  try {
    await navigator.clipboard?.writeText(NATIVE_HOST_INSTALL_CMD);
    copyNativeHostCmdButton.textContent = `✓ ${t("cc_native_host_copied")}`;
    setTimeout(() => {
      if (copyNativeHostCmdButton) copyNativeHostCmdButton.textContent = t("cc_native_host_copy_cmd");
    }, 1800);
  } catch (_) {
    if (nativeHostCommand) {
      const sel = window.getSelection?.();
      const range = document.createRange?.();
      if (sel && range) {
        range.selectNodeContents(nativeHostCommand);
        sel.removeAllRanges();
        sel.addRange(range);
      }
    }
  }
});

retryNativeHostButton?.addEventListener("click", () => {
  void Promise.all([refreshSnapshot(true), refreshFleet(), refreshPageContext(), refreshHubWakePanel()]);
});

document.getElementById("hubWakeModeSelect")?.addEventListener("change", (event) => {
  const nextMode = String(event.target?.value || "semi_auto_draft");
  try {
    void chrome.storage.local.set({ [DEFAULT_WAKE_MODE_KEY]: nextMode });
  } catch (_) {}
});

try {
  chrome.storage.onChanged?.addListener((changes, areaName) => {
    if (areaName !== "local") return;
    if (changes[THEME_KEY]) applyThemePreference(changes[THEME_KEY].newValue);
    if (changes[DEFAULT_WAKE_MODE_KEY]) {
      const modeEl = document.getElementById("hubWakeModeSelect");
      if (modeEl && changes[DEFAULT_WAKE_MODE_KEY].newValue) {
        modeEl.value = String(changes[DEFAULT_WAKE_MODE_KEY].newValue);
      }
    }
  });
} catch (_) {}

pageAutoSwitch?.addEventListener("click", async () => {
  const info = pageContextInfo();
  if (!info?.site || pageAutoMutationInFlight) return;
  const currentEnabled = pageContext.response?.config?.enabled === true;
  pageAutoMutationInFlight = true;
  pageAutoSwitch.disabled = true;
  try {
    await bg({
      type: "h2w_set_project_automation",
      project_id: info.project_id || null,
      site: info.site,
      convKey: info.convKey || null,
      enabled: !currentEnabled,
      enable_project_gate: Boolean(info.project_id && !currentEnabled),
    });
  } finally {
    pageAutoMutationInFlight = false;
    await refreshPageContext();
  }
});

wakeTabBindSwitch?.addEventListener("click", async () => {
  const statusEl = document.getElementById("hubWakeStatusText");
  const modeEl = document.getElementById("hubWakeModeSelect");
  const isBound = wakeTabBindSwitch.getAttribute("aria-checked") === "true";
  if (isBound) {
    await bg({ type: "mmmux_hub_wake_unbind_tab", runId: "*" });
    await refreshHubWakePanel();
    return;
  }
  try {
    const tab = await resolveCurrentTargetTab();
    if (!tab?.id || !tab.url) {
      if (statusEl) statusEl.textContent = t("cc_wake_no_active_tab");
      return;
    }
    const res = await bg({
      type: "mmmux_hub_wake_bind_tab",
      runId: "*",
      tabId: tab.id,
      url: tab.url,
      mode: modeEl?.value || "semi_auto_draft",
    });
    if (!res?.ok && statusEl) {
      statusEl.textContent = `Bind failed: ${res?.error || "unsupported_tab"}`;
      return;
    }
    await refreshHubWakePanel();
  } catch (err) {
    if (statusEl) statusEl.textContent = `Bind error: ${err?.message || String(err)}`;
  }
});

refreshButton.addEventListener("click", () => {
  void refreshHubWakePanel();
});

async function start() {
  await detectOrLoadLocale();
  applyStaticI18n();
  document.documentElement.classList.remove("i18n-pending");
  const stored = await chrome.storage.local.get([
    TARGET_KEY,
    CONV_TARGETS_KEY,
    EXPANDED_WORKSPACES_KEY,
    DEVICE_PANEL_COLLAPSED_KEY,
    THEME_KEY,
    DEFAULT_WAKE_MODE_KEY,
  ]);
  applyThemePreference(stored[THEME_KEY]);
  const modeEl = document.getElementById("hubWakeModeSelect");
  if (modeEl && stored[DEFAULT_WAKE_MODE_KEY]) {
    modeEl.value = String(stored[DEFAULT_WAKE_MODE_KEY]);
  }
  convPinnedTargets = stored[CONV_TARGETS_KEY] && typeof stored[CONV_TARGETS_KEY] === "object"
    ? { ...stored[CONV_TARGETS_KEY] }
    : {};
  pinnedTarget = stored[TARGET_KEY] || null;
  restoreExpansionPreference(stored[EXPANDED_WORKSPACES_KEY]);
  devicePanelCollapsed = stored[DEVICE_PANEL_COLLAPSED_KEY] === true;
  connectControlPort(false);
  renderAll();
  renderFleet();
  await Promise.all([refreshSnapshot(), refreshPageContext(), refreshFleet(), refreshHubWakePanel()]);
}

void start();
