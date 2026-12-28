// options.js — settings + locale
import { detectOrLoadLocale, setLocale, getLocale, t, onLocaleReady } from "./i18n.js";
import { nativeHostFailure } from "./native-host-diagnostics.js";
import {
  MMMUX_ENDPOINT_MODES,
  MMMUX_MANAGED_CLOUD_MCP_URL,
  diagnoseEndpointPreset,
  normalizeMcpEndpointConfig,
} from "./mmmux-dual-engine.js";

const $ = (id) => document.getElementById(id);
const THEME_KEY = "mmmuxThemePreference";
const DEFAULT_WAKE_MODE_KEY = "mmmuxDefaultWakeMode";
const KEYS = [
  "mcpEndpointMode", "diyMcpEndpointUrl",
  "wakeTemplate", "progressTickSec", "progressFallbackSec",
  "progressTemplate", "manualContinueMessage", "automationMode", "enabled",
  "idleNudgeEnabled",
  THEME_KEY, DEFAULT_WAKE_MODE_KEY,
];
const TEMPLATE_FIELDS = [
  ["template", "wakeTemplate", "default_wake_template"],
  ["manualContinueMessage", "manualContinueMessage", "manual_continue_message"],
  ["progressTemplate", "progressTemplate", "default_progress_template"],
];

function runtimeMessage(message) {
  return new Promise((resolve) => {
    chrome.runtime.sendMessage(message, (resp) => {
      resolve({ resp, error: chrome.runtime.lastError?.message || "" });
    });
  });
}

/** Seconds: empty/invalid → fallback; <=0 → 0 (off); cap 86400. */
function parseTickSec(v, fallback = 120) {
  const n = Number(v);
  if (v === "" || v === undefined || v === null) return fallback;
  if (!Number.isFinite(n)) return fallback;
  if (n <= 0) return 0;
  return Math.min(Math.floor(n), 86400);
}

function normalizeThemePreference(value) {
  return value === "light" || value === "dark" ? value : "system";
}

function applyThemePreference(value) {
  const pref = normalizeThemePreference(value);
  const root = document.documentElement;
  if (pref === "system") delete root.dataset.theme;
  else root.dataset.theme = pref;
  const meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) meta.setAttribute("content", pref === "system" ? "light dark" : pref);
  if ($("themePreference")) $("themePreference").value = pref;
}

function applyI18n() {
  document.documentElement.lang = getLocale() === "zh" ? "zh-CN" : getLocale();
  document.title = t("options_title");
  $("title").textContent = t("options_title");
  $("subtitle").textContent = t("options_subtitle");
  $("title_general").textContent = t("options_general_section");
  $("title_continuity").textContent = t("options_continuity_section");
  $("title_diagnostics").textContent = t("options_diagnostics_section");
  $("hint_diagnostics").textContent = t("options_diagnostics_hint");
  $("brand_tagline_options").textContent = t("cc_brand_tagline");
  $("title_dual_engine").textContent = t("options_dual_engine_section");
  $("hint_dual_engine").textContent = t("options_dual_engine_hint");
  $("lab_endpoint_mode").textContent = t("label_endpoint_mode");
  $("opt_endpoint_managed").textContent = t("endpoint_mode_managed_cloud");
  $("opt_endpoint_diy").textContent = t("endpoint_mode_diy_cloudflare");
  $("lab_managed_endpoint_url").textContent = t("label_managed_endpoint_url");
  $("copyManagedEndpoint").textContent = t("copy_managed_endpoint");
  $("lab_diy_endpoint_url").textContent = t("label_diy_endpoint_url");
  $("hint_diy_endpoint_url").textContent = t("hint_diy_endpoint_url");
  $("checkEndpointPreset").textContent = t("check_endpoint_preset");
  $("lab_locale").textContent = t("label_locale");
  $("hint_locale").textContent = t("hint_locale");
  $("lab_wake").textContent = t("label_wake_template");
  $("hint_wake").textContent = t("hint_wake_template");
  $("lab_manual_continue").textContent = t("label_manual_continue_message");
  $("hint_manual_continue").textContent = t("hint_manual_continue_message");
  $("lab_tick").textContent = t("label_tick");
  $("hint_tick").textContent = t("hint_tick");
  $("lab_fallback").textContent = t("label_fallback");
  $("hint_fallback").textContent = t("hint_fallback");
  $("lab_progress").textContent = t("label_progress_template");
  $("hint_progress").textContent = t("hint_progress_template");
  $("lab_automation_mode").textContent = t("label_automation_mode");
  $("hint_automation_mode").textContent = t("hint_automation_mode");
  $("lab_theme").textContent = t("options_theme_label");
  $("hint_theme").textContent = t("options_theme_hint");
  $("opt_theme_system").textContent = t("theme_system");
  $("opt_theme_light").textContent = t("theme_light");
  $("opt_theme_dark").textContent = t("theme_dark");
  $("title_surfaces").textContent = t("options_surfaces_section");
  $("hint_surfaces").textContent = t("options_surfaces_hint");
  $("note_surfaces").textContent = t("options_surfaces_note");
  $("lab_wake_mode").textContent = t("options_wake_mode_label");
  $("hint_wake_mode").textContent = t("options_wake_mode_hint");
  $("opt_wake_draft").textContent = t("wake_mode_semi_auto_draft");
  $("opt_wake_auto").textContent = t("wake_mode_auto_send_when_idle");
  $("opt_wake_notify").textContent = t("wake_mode_notify_only");
  $("title_runtime_config").textContent = t("options_runtime_config_section");
  $("hint_runtime_config").textContent = t("options_runtime_config_hint");
  $("hint_runtime_config_routes").textContent = t("options_runtime_config_routes_hint");
  $("runtime_config_guide").textContent = t("open_runtime_config_guide");
  $("runtime_config_guide").href = runtimeConfigGuideUrl();
  $("resetTemplates").textContent = t("reset_templates");
  $("hint_reset_templates").textContent = t("hint_reset_templates");
  $("save").textContent = t("save");
  $("test").textContent = t("test");
  $("uiLocale").value = getLocale();
  document.documentElement.classList.remove("i18n-pending");
}

function setStatus(text, cls) {
  $("status").textContent = text;
  $("status").className = cls || "";
  $("status").classList.add("status-box");
}

function setConnectionStatus(text, cls) {
  $("connectionStatus").textContent = text;
  $("connectionStatus").className = cls || "";
  $("connectionStatus").classList.add("status-box");
}

function renderEndpointDiagnostics() {
  const box = $("endpointDiagnostics");
  if (!box) return;
  const diag = diagnoseEndpointPreset({
    mcpEndpointMode: $("mcpEndpointMode").value,
    diyMcpEndpointUrl: $("diyMcpEndpointUrl").value,
  });
  if (diag.code === "managed_cloud_ready") {
    box.className = "status-box ok";
    box.textContent = `✓ ${t("diag_managed_cloud_ready", { url: diag.endpointUrl })}`;
    return;
  }
  if (!diag.ok) {
    box.className = "status-box err";
    box.textContent = diag.code === "diy_url_missing"
      ? t("diag_diy_url_missing")
      : `✖ ${t("error_invalid_diy_endpoint_url")}`;
    return;
  }
  const lines = [
    `✓ ${t("diag_diy_ready", { url: diag.endpointUrl })}`,
    t("diag_diy_single_device_note"),
  ];
  if (diag.warnings.includes("diy_points_to_managed_host")) {
    lines.push(t("diag_diy_warn_managed_host"));
  }
  if (diag.warnings.includes("diy_missing_mcp_path")) {
    lines.push(t("diag_diy_warn_missing_mcp_path"));
  }
  box.className = diag.warnings.length > 0 ? "status-box" : "status-box ok";
  box.textContent = lines.join("\n");
}

function syncEndpointModeVisibility() {
  const mode = $("mcpEndpointMode").value === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    ? MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    : MMMUX_ENDPOINT_MODES.MANAGED_CLOUD;
  $("managedEndpointField").hidden = mode !== MMMUX_ENDPOINT_MODES.MANAGED_CLOUD;
  $("diyEndpointField").hidden = mode !== MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE;
  renderEndpointDiagnostics();
}

async function loadForm() {
  const cfg = await chrome.storage.local.get(KEYS);
  const endpoint = normalizeMcpEndpointConfig(cfg);
  $("mcpEndpointMode").value = endpoint.mcpEndpointMode;
  $("managedEndpointUrl").textContent = MMMUX_MANAGED_CLOUD_MCP_URL;
  $("diyMcpEndpointUrl").value = endpoint.diyMcpEndpointUrl;
  syncEndpointModeVisibility();
  $("template").value = cfg.wakeTemplate || t("default_wake_template");
  $("progressTickSec").value = cfg.progressTickSec ?? 60;
  $("progressFallbackSec").value = cfg.progressFallbackSec ?? 1200;
  $("progressTemplate").value = cfg.progressTemplate || t("default_progress_template");
  $("manualContinueMessage").value = (cfg.manualContinueMessage && String(cfg.manualContinueMessage).trim())
    ? cfg.manualContinueMessage
    : t("manual_continue_message");
  $("automationMode").checked = cfg.automationMode === "project_auto"
    || (cfg.automationMode == null && cfg.enabled === true);
  applyThemePreference(cfg[THEME_KEY]);
  if ($("defaultWakeMode")) {
    const mode = String(cfg[DEFAULT_WAKE_MODE_KEY] || "semi_auto_draft");
    $("defaultWakeMode").value = ["semi_auto_draft", "auto_send_when_idle", "notify_only"].includes(mode)
      ? mode
      : "semi_auto_draft";
  }
}

function templateDefaults() {
  return Object.fromEntries(TEMPLATE_FIELDS.map(([, storageKey, localeKey]) => [storageKey, t(localeKey)]));
}

function resetTemplateFields() {
  for (const [elementId, , localeKey] of TEMPLATE_FIELDS) {
    $(elementId).value = t(localeKey);
  }
}

function setupGuideUrl() {
  if (getLocale() === "zh") {
    return "https://github.com/mmmux/mmmux/blob/main/docs/i18n/zh-CN/quick-start.md";
  }
  return "https://github.com/mmmux/mmmux/blob/main/docs/i18n/en/quick-start.md";
}

function runtimeConfigGuideUrl() {
  if (getLocale() === "zh") {
    return "https://github.com/mmmux/mmmux/blob/main/docs/i18n/zh-CN/extension.md";
  }
  return "https://github.com/mmmux/mmmux/blob/main/docs/i18n/en/extension.md";
}

function setConnectionFailure(text) {
  const status = $("connectionStatus");
  status.className = "status-box err";
  status.replaceChildren();
  const message = document.createElement("span");
  message.textContent = text;
  status.append(message, document.createElement("br"));
  const link = document.createElement("a");
  link.href = setupGuideUrl();
  link.target = "_blank";
  link.rel = "noreferrer";
  link.textContent = t("open_github_setup_guide");
  status.append(link);
}

$("uiLocale").addEventListener("change", async () => {
  const previousDefaults = templateDefaults();
  await setLocale($("uiLocale").value);
  applyI18n();
  const localizedConfig = { uiLocale: getLocale() };
  for (const [elementId, storageKey, localeKey] of TEMPLATE_FIELDS) {
    if ($(elementId).value === previousDefaults[storageKey]) {
      $(elementId).value = t(localeKey);
      localizedConfig[storageKey] = $(elementId).value;
    }
  }
  await new Promise((resolve) => {
    chrome.runtime.sendMessage({ type: "h2w_set_config", config: localizedConfig }, () => resolve());
  });
});

$("resetTemplates").addEventListener("click", () => {
  resetTemplateFields();
  setStatus(t("templates_reset_pending_save"), "");
});

$("mcpEndpointMode").addEventListener("change", () => {
  syncEndpointModeVisibility();
});

$("diyMcpEndpointUrl").addEventListener("input", () => {
  renderEndpointDiagnostics();
});

$("checkEndpointPreset").addEventListener("click", () => {
  renderEndpointDiagnostics();
});

$("copyManagedEndpoint").addEventListener("click", async () => {
  try {
    await navigator.clipboard?.writeText(MMMUX_MANAGED_CLOUD_MCP_URL);
    setStatus(`✓ ${t("copied_managed_endpoint")}`, "ok");
  } catch (_) {
    setStatus(MMMUX_MANAGED_CLOUD_MCP_URL, "");
  }
});

$("save").addEventListener("click", async () => {
  const selectedMode = $("mcpEndpointMode").value === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    ? MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE
    : MMMUX_ENDPOINT_MODES.MANAGED_CLOUD;
  const endpoint = normalizeMcpEndpointConfig(
    {
      mcpEndpointMode: selectedMode,
      diyMcpEndpointUrl: $("diyMcpEndpointUrl").value,
    },
    { requireDiyUrl: selectedMode === MMMUX_ENDPOINT_MODES.DIY_CLOUDFLARE },
  );
  if (!endpoint.ok) {
    setStatus(`✖ ${t("error_invalid_diy_endpoint_url")}`, "err");
    return;
  }
  const config = {
    mcpEndpointMode: endpoint.mcpEndpointMode,
    diyMcpEndpointUrl: endpoint.diyMcpEndpointUrl,
    wakeTemplate: $("template").value,
    progressTickSec: parseTickSec($("progressTickSec").value, 60),
    progressFallbackSec: parseTickSec($("progressFallbackSec").value, 1200),
    progressTemplate: $("progressTemplate").value,
    manualContinueMessage: $("manualContinueMessage").value.trim() || t("manual_continue_message"),
    automationMode: $("automationMode").checked ? "project_auto" : "manual",
    [THEME_KEY]: normalizeThemePreference($("themePreference")?.value),
    [DEFAULT_WAKE_MODE_KEY]: String($("defaultWakeMode")?.value || "semi_auto_draft"),
    uiLocale: getLocale(),
  };
  const { resp, error } = await runtimeMessage({ type: "h2w_set_config", config });
  if (error || !resp?.ok) {
    setStatus(`${t("save_failed")}: ${error}`, "err");
    return;
  }
  setStatus(`✓ ${t("saved")}`, "ok");
  $("manualContinueMessage").value = config.manualContinueMessage;
});

$("test").addEventListener("click", () => {
  setConnectionStatus(t("testing"), "");
  // Exercise the exact same bounded background transport used by the HUD / Control Center.
  // Direct Options-page fetch can otherwise hang indefinitely on Chrome's
  // loopback-network permission gate and hide the actual remediation.
  chrome.runtime.sendMessage({ type: "h2w_agents" }, (resp) => {
    if (chrome.runtime.lastError) {
      setConnectionFailure(`✖ ${t("unreachable_detail", { msg: chrome.runtime.lastError.message })}`);
      return;
    }
    if (resp?.ok) {
      setConnectionStatus(`✓ ${t("connect_ok", { n: resp.agents?.length || 0 })}`, "ok");
      return;
    }
    if (resp?.status === 401) {
      setConnectionFailure(`✖ ${t("http_401")}`);
      return;
    }
    const localError = String(resp?.error || "");
    if (nativeHostFailure(localError) === "owner-inactive") {
      setConnectionFailure(`✖ ${t("native_host_owner_inactive")}`);
      return;
    }
    if (/native[- ]messaging|native host|native-host|specified native/i.test(localError)) {
      setConnectionFailure(`✖ ${t("native_host_help")}`);
      return;
    }
    const detail = /native.*timeout/i.test(localError)
      ? t("native_ipc_timeout_help")
      : (localError || `HTTP ${resp?.status || "?"}`);
    setConnectionFailure(`✖ ${t("unreachable_detail", { msg: detail })}`);
  });
});

function renderHubSseStatus(status) {
  const box = $("hubSseStatus");
  if (!box) return;
  if (!status || typeof status !== "object") {
    box.textContent = "Hub SSE status unavailable";
    box.className = "status-box err";
    return;
  }
  const cursorPart = Number.isFinite(Number(status.lastCursor)) ? `cursor=${status.lastCursor}` : "cursor=0";
  const errPart = status.lastError ? ` · error=${status.lastError}` : "";
  box.textContent = `state=${status.state || "idle"} · ${cursorPart} · bound=${status.boundRunsCount || 0}${errPart}`;
  box.className = status.lastError || status.state === "auth_error" || status.state === "paused_kill_switch"
    ? "status-box err"
    : "status-box ok";
}

async function loadHubSseConfig() {
  try {
    const stored = await chrome.storage.local.get(["mmmux_hub_wake_config_v1"]);
    const cfg = stored?.mmmux_hub_wake_config_v1;
    if (cfg && typeof cfg === "object") {
      if ($("hubSseEnabled")) $("hubSseEnabled").checked = Boolean(cfg.enabled);
      if ($("hubSseBaseUrl") && cfg.hubBaseUrl) $("hubSseBaseUrl").value = String(cfg.hubBaseUrl);
      if ($("hubSseTenantId") && cfg.tenantId) $("hubSseTenantId").value = String(cfg.tenantId);
    }
  } catch (_) {}
  chrome.runtime.sendMessage({ type: "mmmux_hub_wake_status" }, (resp) => {
    if (!chrome.runtime.lastError && resp?.ok) {
      renderHubSseStatus(resp.status);
    }
  });
}

$("saveHubSse")?.addEventListener("click", () => {
  const box = $("hubSseStatus");
  if (box) {
    box.textContent = "Saving Hub SSE configuration...";
    box.className = "status-box";
  }
  chrome.runtime.sendMessage(
    {
      type: "mmmux_hub_wake_configure",
      enabled: Boolean($("hubSseEnabled")?.checked),
      hubBaseUrl: String($("hubSseBaseUrl")?.value || "").trim(),
      tenantId: String($("hubSseTenantId")?.value || "").trim() || "ten_default",
    },
    (resp) => {
      if (chrome.runtime.lastError) {
        renderHubSseStatus({ state: "error", lastError: chrome.runtime.lastError.message });
        return;
      }
      if (!resp?.ok) {
        renderHubSseStatus({ state: "error", lastError: resp?.error || "configure_failed" });
        return;
      }
      renderHubSseStatus(resp.status);
    },
  );
});

$("themePreference")?.addEventListener("change", async () => {
  const pref = normalizeThemePreference($("themePreference").value);
  applyThemePreference(pref);
  try {
    await chrome.storage.local.set({ [THEME_KEY]: pref });
  } catch (_) {}
});

$("defaultWakeMode")?.addEventListener("change", async () => {
  const mode = String($("defaultWakeMode").value || "semi_auto_draft");
  try {
    await chrome.storage.local.set({ [DEFAULT_WAKE_MODE_KEY]: mode });
  } catch (_) {}
});

try {
  chrome.storage.onChanged?.addListener((changes, areaName) => {
    if (areaName !== "local") return;
    if (changes[THEME_KEY]) applyThemePreference(changes[THEME_KEY].newValue);
    if (changes[DEFAULT_WAKE_MODE_KEY] && $("defaultWakeMode")) {
      const next = String(changes[DEFAULT_WAKE_MODE_KEY].newValue || "semi_auto_draft");
      if (["semi_auto_draft", "auto_send_when_idle", "notify_only"].includes(next)) {
        $("defaultWakeMode").value = next;
      }
    }
  });
} catch (_) {}

onLocaleReady(async () => {
  applyI18n();
  await loadForm();
  await loadHubSseConfig();
});
void detectOrLoadLocale();
