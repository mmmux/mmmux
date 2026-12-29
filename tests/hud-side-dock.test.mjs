import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");

function sliceSource(source, startMarker, endMarker, label) {
  const start = source.indexOf(startMarker);
  const end = source.indexOf(endMarker, start);
  assert.ok(start >= 0 && end > start, `${label} must remain extractable`);
  return source.slice(start, end);
}

function createVirtualTimers() {
  let now = 10_000;
  let nextId = 1;
  const timers = new Map();
  return {
    setTimeout(fn, delay = 0) {
      const id = nextId++;
      timers.set(id, { id, fn, at: now + Math.max(0, Number(delay) || 0) });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
    advanceBy(ms) {
      const target = now + Math.max(0, Number(ms) || 0);
      while (true) {
        let earliest = null;
        for (const item of timers.values()) {
          if (item.at <= target && (!earliest || item.at < earliest.at || (item.at === earliest.at && item.id < earliest.id))) {
            earliest = item;
          }
        }
        if (!earliest) break;
        timers.delete(earliest.id);
        now = earliest.at;
        earliest.fn();
      }
      now = target;
    },
  };
}

class FakeStyle {
  constructor(initial = {}) {
    this.props = new Map(Object.entries(initial));
  }
  get paddingBottom() {
    return this.props.get("padding-bottom") ?? "";
  }
  set paddingBottom(value) {
    if (value === "" || value === null || value === undefined) {
      this.props.delete("padding-bottom");
    } else {
      this.props.set("padding-bottom", String(value));
    }
  }
  removeProperty(name) {
    this.props.delete(name);
  }
}

class FakeElement {
  constructor(tagName, className = "") {
    this.tagName = tagName;
    this.className = className;
    this.id = "";
    this.hidden = false;
    this.disabled = false;
    this.textContent = "";
    this.title = "";
    this.style = new FakeStyle();
    this.attributes = new Map();
    this.listeners = new Map();
    this.children = [];
    this.parent = null;
    this.isConnected = false;
    this.focusVisible = false;
    this.focusCount = 0;
    this.shadowRoot = null;
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  dispatch(type, init = {}) {
    let propagationStopped = false;
    const event = {
      type,
      target: init.target ?? this,
      ...init,
      stopPropagation() {
        propagationStopped = true;
      },
    };
    for (const fn of this.listeners.get(type) ?? []) fn(event);
    return { propagationStopped };
  }
  appendChild(child) {
    child.parent = this;
    child.isConnected = this.isConnected;
    this.children.push(child);
    return child;
  }
  remove() {
    this.isConnected = false;
    if (this.parent) {
      this.parent.children = this.parent.children.filter((c) => c !== this);
      this.parent = null;
    }
  }
  focus() {
    this.focusCount += 1;
  }
  matches(selector) {
    if (selector === ":focus-visible") return this.focusVisible;
    return false;
  }
  contains(other) {
    if (!other) return false;
    let cur = other;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parent;
    }
    return false;
  }
  closest(selector) {
    if (selector === "button") {
      let cur = this;
      while (cur) {
        if (cur.tagName === "button") return cur;
        cur = cur.parent;
      }
    }
    if (selector === "form") return this._closestForm ?? null;
    return null;
  }
  querySelector(selector) {
    if (selector === ":focus-visible") {
      if (this.focusVisible) return this;
      for (const child of this.children) {
        const hit = child.querySelector(selector);
        if (hit) return hit;
      }
      return null;
    }
    if (selector.startsWith(".")) {
      const cls = selector.slice(1);
      const tokens = String(this.className || "").split(/\s+/).filter(Boolean);
      if (tokens.includes(cls)) return this;
      for (const child of this.children) {
        const hit = child.querySelector(selector);
        if (hit) return hit;
      }
    }
    return null;
  }
  attachShadow() {
    const root = new FakeShadowRoot(this);
    this.shadowRoot = root;
    return root;
  }
}

class FakeShadowRoot {
  constructor(host) {
    this.host = host;
    this.rawHtml = "";
    this.rootEl = new FakeElement("shadow-root");
    this.rootEl.isConnected = true;
  }
  get innerHTML() {
    return this.rawHtml;
  }
  set innerHTML(html) {
    this.rawHtml = String(html);
    this.rootEl.children = [];
    const toast = new FakeElement("div", "toast");
    toast.hidden = true;
    const dock = new FakeElement("div", "dock");
    const handle = new FakeElement("button", "handle");
    handle.setAttribute("aria-expanded", "false");
    const bar = new FakeElement("div", "bar");
    bar.hidden = true;
    const summary = new FakeElement("div", "summary");
    const webStatus = new FakeElement("span", "web-status");
    const status = new FakeElement("span", "status");
    const scopeCounts = new FakeElement("span", "scope-counts");
    summary.appendChild(webStatus);
    summary.appendChild(status);
    summary.appendChild(scopeCounts);
    const btnContinue = new FakeElement("button", "manual manual-continue");
    const btnStatus = new FakeElement("button", "manual manual-status");
    const btnJudge = new FakeElement("button", "manual manual-judge");
    const btnHandoff = new FakeElement("button", "manual manual-handoff");
    const btnQuick = new FakeElement("button", "quick");
    bar.appendChild(summary);
    bar.appendChild(btnContinue);
    bar.appendChild(btnStatus);
    bar.appendChild(btnJudge);
    bar.appendChild(btnHandoff);
    bar.appendChild(btnQuick);
    dock.appendChild(handle);
    dock.appendChild(bar);
    this.rootEl.appendChild(toast);
    this.rootEl.appendChild(dock);
  }
  querySelector(selector) {
    return this.rootEl.querySelector(selector);
  }
}

function createHudHarness() {
  const timers = createVirtualTimers();
  const docEl = new FakeElement("html");
  docEl.isConnected = true;
  docEl.style.paddingBottom = "32px";
  const form = new FakeElement("form");
  form.style.paddingBottom = "32px";
  const textarea = new FakeElement("textarea");
  textarea._closestForm = form;

  const document = {
    documentElement: docEl,
    body: docEl,
    hidden: false,
    getElementById(id) {
      return docEl.children.find((child) => child.id === id) ?? null;
    },
    createElement(tag) {
      return new FakeElement(tag);
    },
    querySelector(selector) {
      if (selector === "#prompt-textarea") return textarea;
      return null;
    },
  };

  const hudSection = sliceSource(
    wakeSource,
    "function hudText(",
    "async function refreshPageHud(",
    "HUD rendering section",
  );

  const sentMessages = [];
  const context = vm.createContext({
    HUD_ID: "mmmux-page-hud",
    hudEls: null,
    hudCache: null,
    hudLabels: null,
    hudPending: false,
    hudActionBusy: false,
    automationEnabled: false,
    lastAutoFeedbackKey: "",
    conversationHealth: null,
    document,
    Date,
    Number,
    String,
    Boolean,
    Object,
    Array,
    setTimeout: timers.setTimeout,
    clearTimeout: timers.clearTimeout,
    sendBg: async (msg) => {
      sentMessages.push(msg);
      return { ok: true };
    },
    updateQueuedInsertButton: () => {},
    hudBoundRuntimeState: (hud) => hud?.state || "idle",
    syncAutomationPermissionWatch: () => {},
    syncDocumentTitle: () => {},
    ADAPTER: { name: "chatgpt" },
    conversationHasPendingReply: () => false,
    isTurnInProgress: () => false,
    autoDecisionFeedback: () => null,
    syncHudManualButtons: () => {},
    manualContinueAction: async () => {},
    manualHandoffAction: async () => {},
    refreshPageHud: async () => {},
  });
  context.globalThis = context;

  vm.runInContext(
    `${hudSection}\nglobalThis.__exports = { ensurePageHud, paintPageHud, clearUnreadyPageHud };`,
    context,
  );

  return { timers, docEl, form, sentMessages, ...context.__exports };
}

const SAMPLE_LABELS = {
  web_state: "Web: {state}",
  scope_binding_count: "🔗{count}",
  scope_binding_hint: "{count} bound",
  scope_unbound: "Unbound",
  manual_continue: "Continue",
  manual_continue_hint: "Send continue",
  manual_status: "Status",
  manual_status_hint: "Check status",
  manual_judge: "Judge",
  manual_judge_hint: "Semantic check",
  manual_locked_by_auto: "Disable Auto first",
  handoff: "Handoff",
  handoff_hint: "Handoff session",
  handoff_resume: "Resume",
  handoff_working: "Working",
  handoff_starting: "Starting",
  handoff_started: "Started",
  handoff_fallback: "Fallback",
  handoff_failed: "Failed: {error}",
  handoff_llm_required: "LLM required",
  handoff_continuity_unavailable: "Continuity unavailable",
  handoff_copy_prompt: "Copy prompt",
  handoff_copy_prompt_hint: "Copy prompt",
  handoff_prompt_copied: "Copied",
  handoff_prompt_copy_failed: "Copy failed",
  automation_on: "Auto ON",
  automation_off: "Auto OFF",
  aria_toggle_automation: "Toggle Auto",
  auto_judging: "Judging",
  auto_result: "Result",
  auto_result_retry: "Retry",
  auto_result_with_cause: "Result: {cause}",
  states: { idle: "Idle", done: "Done", working: "Working" },
};

test("user expands and collapses the side floating HUD without overlapping or lifting the composer | Given a WebChat page with an active composer and leftover legacy bottom padding | When ensurePageHud mounts and the mouse enters and leaves the side dock | Then legacy bottom padding is cleared immediately, hover opens the panel, brief pointer overshoot within 150ms keeps it open, and leaving past 150ms collapses it", () => {
  const { timers, docEl, form, ensurePageHud } = createHudHarness();
  assert.equal(docEl.style.paddingBottom, "32px");
  assert.equal(form.style.paddingBottom, "32px");

  const ui = ensurePageHud();
  assert.equal(docEl.style.paddingBottom, "");
  assert.equal(form.style.paddingBottom, "");
  assert.match(ui.host.shadowRoot.innerHTML, /class="dock"/);
  assert.equal(ui.bar.hidden, true);
  assert.equal(ui.handle.getAttribute("aria-expanded"), "false");

  ui.dock.dispatch("pointerenter", { pointerType: "mouse" });
  assert.equal(ui.bar.hidden, false);
  assert.equal(ui.handle.getAttribute("aria-expanded"), "true");

  // Brief pointer gap while crossing diagonally toward the expanded bar must not snap shut.
  ui.dock.dispatch("pointerleave", { pointerType: "mouse" });
  timers.advanceBy(100);
  assert.equal(ui.bar.hidden, false);
  ui.dock.dispatch("pointerenter", { pointerType: "mouse" });
  timers.advanceBy(100);
  assert.equal(ui.bar.hidden, false);

  // Leaving for >= 150ms collapses cleanly.
  ui.dock.dispatch("pointerleave", { pointerType: "mouse" });
  timers.advanceBy(150);
  assert.equal(ui.bar.hidden, true);
  assert.equal(ui.handle.getAttribute("aria-expanded"), "false");
});

test("user operates the side floating HUD via click and keyboard | Given the collapsed side floating HUD handle | When the user clicks or focuses the handle and presses Escape | Then aria-expanded tracks open state, Escape collapses the bar without bubbling to the host page, and focus returns to the handle", () => {
  const { ensurePageHud } = createHudHarness();
  const ui = ensurePageHud();

  ui.handle.dispatch("click");
  assert.equal(ui.bar.hidden, false);
  assert.equal(ui.handle.getAttribute("aria-expanded"), "true");

  const escResult = ui.dock.dispatch("keydown", { key: "Escape" });
  assert.equal(escResult.propagationStopped, true);
  assert.equal(ui.bar.hidden, true);
  assert.equal(ui.handle.getAttribute("aria-expanded"), "false");
  assert.equal(ui.handle.focusCount, 1);

  ui.handle.focusVisible = true;
  ui.handle.dispatch("focus");
  assert.equal(ui.bar.hidden, false);
  ui.handle.focusVisible = false;
  ui.dock.dispatch("focusout", { relatedTarget: null });
  assert.equal(ui.bar.hidden, true);
});

test("user sees no composer padding mutation across repeated HUD paints | Given a mounted side floating HUD receiving workspace state updates | When paintPageHud renders working and automation-on states | Then the handle aria-label and status classes update while form and documentElement paddingBottom stay empty", () => {
  const { docEl, form, paintPageHud, ensurePageHud } = createHudHarness();
  paintPageHud({
    hud: {
      ok: true,
      labels: SAMPLE_LABELS,
      state: "working",
      enabled: true,
      effective_enabled: true,
      bound: true,
      bound_workspace_count: 2,
      runtime_available: true,
    },
  });
  const ui = ensurePageHud();
  assert.equal(docEl.style.paddingBottom, "");
  assert.equal(form.style.paddingBottom, "");
  assert.match(ui.bar.className, /automation-on/);
  assert.match(ui.bar.className, /working/);
  assert.equal(ui.handle.getAttribute("aria-label"), "mmmux ● Working");
});

test("user toggles Auto with a Porcelain pill switch in the floating HUD | Given a mounted side floating HUD | When paintPageHud switches between enabled and disabled states | Then the quick control exposes role=switch with synchronized aria-checked and aria-pressed attributes", () => {
  const { paintPageHud, ensurePageHud } = createHudHarness();
  const ui = ensurePageHud();
  assert.match(ui.host.shadowRoot.innerHTML, /<button[^>]*class="quick"[^>]*role="switch"[^>]*aria-checked="false"/);
  assert.match(ui.host.shadowRoot.innerHTML, /\.quick::before\s*\{/);
  assert.match(ui.host.shadowRoot.innerHTML, /\.quick::after\s*\{/);

  paintPageHud({
    hud: {
      ok: true,
      labels: SAMPLE_LABELS,
      state: "idle",
      enabled: true,
      effective_enabled: true,
      project_id: "g-p-0123456789abcdef0123456789abcdef",
      bound: true,
      bound_workspace_count: 1,
      runtime_available: true,
    },
  });
  assert.equal(ui.quick.getAttribute("aria-checked"), "true");
  assert.equal(ui.quick.getAttribute("aria-pressed"), "true");

  paintPageHud({
    hud: {
      ok: true,
      labels: SAMPLE_LABELS,
      state: "idle",
      enabled: false,
      effective_enabled: false,
      project_id: "g-p-0123456789abcdef0123456789abcdef",
      bound: true,
      bound_workspace_count: 1,
      runtime_available: true,
    },
  });
  assert.equal(ui.quick.getAttribute("aria-checked"), "false");
  assert.equal(ui.quick.getAttribute("aria-pressed"), "false");
});

test("user sees consistent Porcelain switch semantics in Control Center and Options | Given extension Control Center and Options sources | When inspecting binary toggle controls | Then Wake Router, Page Auto, Workspace binding, and Options automationMode use pill switch styling and switch semantics", () => {
  const ccHtml = readFileSync(new URL("../extension/control-center.html", import.meta.url), "utf8");
  const ccCss = readFileSync(new URL("../extension/control-center.css", import.meta.url), "utf8");
  const ccJs = readFileSync(new URL("../extension/control-center.js", import.meta.url), "utf8");
  const optHtml = readFileSync(new URL("../extension/options.html", import.meta.url), "utf8");

  assert.match(ccHtml, /id="wakeTabBindSwitch"[^>]*role="switch"[^>]*aria-checked="false"/);
  assert.match(ccHtml, /id="pageAutoSwitch"[^>]*role="switch"[^>]*aria-checked="false"/);
  assert.doesNotMatch(ccHtml, /id="bindCurrentTabWakeButton"|id="unbindWakeButton"/);
  assert.match(ccCss, /\.mm-switch-track\s*\{/);
  assert.match(ccCss, /\.mm-switch-thumb\s*\{/);
  assert.match(ccCss, /\.workspace-binding-toggle\s*\{[^}]*min-width:\s*44px/);
  assert.match(ccJs, /bindingToggle\.setAttribute\("role", "switch"\)/);
  assert.match(ccJs, /bindingToggle\.setAttribute\("aria-checked", String\(contextBound\)\)/);
  assert.match(ccJs, /bindingToggle\.setAttribute\("aria-pressed", String\(contextBound\)\)/);
  assert.match(ccJs, /wakeTabBindSwitch\?\.addEventListener\("click"/);
  assert.match(ccJs, /pageAutoSwitch\?\.addEventListener\("click"/);

  assert.match(optHtml, /<input type="checkbox" id="automationMode">/);
  assert.match(optHtml, /<input type="checkbox" id="hubSseEnabled">/);
  assert.match(optHtml, /\.switch-row input\[type="checkbox"\]\s*\{[^}]*appearance:\s*none/);
  assert.match(optHtml, /\.switch-row input\[type="checkbox"\]:checked::after\s*\{/);
});

test("user distinguishes Auto ON from Auto OFF on the collapsed floating HUD handle | Given a mounted side floating HUD with done versus idle workspace states | When paintPageHud toggles enabled false versus true | Then Auto OFF keeps plain handle with data-auto=off even when state is done, Auto ON adds auto-on class with data-auto=on, and shadow CSS renders the AUTO pill badge separately from the top-right runtime dot", () => {
  const { paintPageHud, ensurePageHud } = createHudHarness();
  const ui = ensurePageHud();
  const html = ui.host.shadowRoot.innerHTML;
  assert.match(html, /\.handle\.auto-on::before\s*\{[^}]*content:\s*"AUTO"/);
  assert.match(html, /\.handle::after\s*\{[^}]*top:\s*-2px;/);
  assert.doesNotMatch(html, /\.dock:has\(\.automation-on,\s*\.done\)/);

  paintPageHud({
    hud: {
      ok: true,
      labels: SAMPLE_LABELS,
      state: "done",
      enabled: false,
      effective_enabled: false,
      bound: true,
      bound_workspace_count: 1,
      runtime_available: true,
    },
  });
  assert.equal(ui.handle.className, "handle");
  assert.equal(ui.handle.getAttribute("data-auto"), "off");

  paintPageHud({
    hud: {
      ok: true,
      labels: SAMPLE_LABELS,
      state: "idle",
      enabled: true,
      effective_enabled: true,
      bound: true,
      bound_workspace_count: 1,
      runtime_available: true,
    },
  });
  assert.equal(ui.handle.className, "handle auto-on");
  assert.equal(ui.handle.getAttribute("data-auto"), "on");
});

test("user sees mmmux branding and no idle status dot on the floating HUD | Given real HUD scripts and the floating HUD shadow DOM | When rendering state across idle, done, working, blocked, and offline | Then status reads mmmux ● without Herdr ●, shadow CSS hides handle::after until active or alert classes match, and data-dot matches each state", () => {
  const hudCtx = vm.createContext({ globalThis: null, Date, Number, String, Boolean, Object, Array });
  hudCtx.globalThis = hudCtx;
  for (const rel of [
    "../extension/content/hud/state-view.js",
    "../extension/content/hud/tooltip.js",
    "../extension/content/hud/renderer.js",
    "../extension/content/hud/hud.js",
  ]) {
    const src = readFileSync(new URL(rel, import.meta.url), "utf8");
    vm.runInContext(src, hudCtx);
  }
  const statusEl = { textContent: "", title: "" };
  hudCtx.H2W_HUD.updateReadonlyHud(statusEl, {
    state: "idle",
    labels: {
      ...SAMPLE_LABELS,
      states: { idle: "Idle", done: "Done", working: "Working", blocked: "Blocked", ready: "Ready", offline: "Offline" },
    },
  });
  assert.match(statusEl.textContent, /^mmmux ● /);
  assert.doesNotMatch(statusEl.textContent, /Herdr ●/);

  const { paintPageHud, ensurePageHud } = createHudHarness();
  const ui = ensurePageHud();
  const html = ui.host.shadowRoot.innerHTML;
  assert.match(html, /\.handle::after\s*\{[^}]*opacity:\s*0;\s*transform:\s*scale\(0\.6\);\s*pointer-events:\s*none;/);
  assert.match(html, /\.dock:has\(\.working,\s*\.waiting,\s*\.blocked,\s*\.recovering,\s*\.failed\)\s*\.handle::after\s*\{\s*opacity:\s*1;\s*transform:\s*scale\(1\);\s*\}/);

  const cases = [
    { state: "idle", runtime: true, dot: "hidden" },
    { state: "done", runtime: true, dot: "hidden" },
    { state: "working", runtime: true, dot: "working" },
    { state: "blocked", runtime: true, dot: "blocked" },
    { state: "idle", runtime: false, dot: "failed" },
  ];
  for (const c of cases) {
    paintPageHud({
      hud: {
        ok: true,
        labels: SAMPLE_LABELS,
        state: c.state,
        enabled: false,
        effective_enabled: false,
        bound: true,
        bound_workspace_count: 1,
        runtime_available: c.runtime,
      },
    });
    assert.equal(ui.handle.getAttribute("data-dot"), c.dot, `state=${c.state} runtime=${c.runtime}`);
  }
});
