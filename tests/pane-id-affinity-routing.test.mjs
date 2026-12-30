import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import {
  agentsInWorkspace,
  buildWakeTemplate,
  collectBindingOwnedPaneIds,
  filterScopeAgentsForBinding,
  formatWorkspaceRoster,
  isIdleNudgeText,
  normalizePinnedPaneId,
  pickPreferredActiveTab,
  reconcileWorkspaceWakeKind,
  selectBindingsForPaneEvent,
  transferExclusivePanePinInWorkspace,
} from "../extension/binding-core.js";

const backgroundSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");
const baseSource = readFileSync(new URL("../extension/content/base.js", import.meta.url), "utf8");
const geminiSource = readFileSync(new URL("../extension/content/injector/gemini.js", import.meta.url), "utf8");

function makeNode({ tag = "div", text = "", attrs = {}, children = [], visible = true, disabled = false } = {}) {
  const attrMap = new Map(Object.entries(attrs));
  const node = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    _text: text,
    childNodes: [],
    parentElement: null,
    isConnected: true,
    hidden: false,
    disabled,
    clickCount: 0,
    style: {},
    classList: {
      contains: (c) => String(attrMap.get("class") || "").split(/\s+/).includes(c),
    },
    get textContent() {
      if (this.childNodes.length === 0) return this._text;
      return this.childNodes.map((c) => c.textContent || "").join(" ");
    },
    get innerText() { return this.textContent; },
    getAttribute: (k) => (attrMap.has(k) ? attrMap.get(k) : null),
    setAttribute: (k, v) => attrMap.set(k, String(v)),
    hasAttribute: (k) => attrMap.has(k),
    contains(other) {
      let cur = other;
      while (cur) {
        if (cur === this) return true;
        cur = cur.parentElement;
      }
      return false;
    },
    getBoundingClientRect: () => (visible ? { width: 100, height: 28, top: 0, left: 0 } : { width: 0, height: 0, top: 0, left: 0 }),
    getClientRects: () => (visible ? [{ width: 100, height: 28, top: 0, left: 0 }] : []),
    click() { this.clickCount += 1; },
    dispatchEvent() { return true; },
    querySelectorAll(sel) {
      const tokens = String(sel).split(",").map((s) => s.trim()).filter(Boolean);
      const out = [];
      const matchesOne = (el, tok) => {
        if (tok === "button") return el.tagName === "BUTTON";
        if (tok === "mat-option") return el.tagName === "MAT-OPTION";
        if (tok === "span") return el.tagName === "SPAN";
        if (tok === "div") return el.tagName === "DIV";
        const attrMatch = tok.match(/^\[([a-z0-9_-]+)=["']?([^"'\]=]+)["']?\]$/i);
        if (attrMatch) return el.getAttribute(attrMatch[1]) === attrMatch[2];
        if (tok === "[data-keyword], [data-value]") return el.hasAttribute("data-keyword") || el.hasAttribute("data-value");
        return false;
      };
      const walk = (el) => {
        for (const child of el.childNodes) {
          if (child.nodeType !== 1) continue;
          if (tokens.some((tok) => matchesOne(child, tok))) out.push(child);
          walk(child);
        }
      };
      walk(this);
      return out;
    },
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; },
    matches(sel) {
      const tokens = String(sel).split(",").map((s) => s.trim()).filter(Boolean);
      return tokens.some((tok) => {
        if (tok === "button") return this.tagName === "BUTTON";
        if (tok === "mat-option") return this.tagName === "MAT-OPTION";
        if (tok === "span") return this.tagName === "SPAN";
        if (tok === "div") return this.tagName === "DIV";
        const m = tok.match(/^\[([a-z0-9_-]+)=["']?([^"'\]=]+)["']?\]$/i);
        return Boolean(m && this.getAttribute(m[1]) === m[2]);
      });
    },
    closest(sel) {
      const tokens = String(sel).split(",").map((s) => s.trim()).filter(Boolean);
      let cur = this;
      while (cur) {
        for (const tok of tokens) {
          const m = tok.match(/^\[([a-z0-9_-]+)=["']?([^"'\]=]+)["']?\]$/i);
          if (m && cur.getAttribute?.(m[1]) === m[2]) return cur;
        }
        cur = cur.parentElement;
      }
      return null;
    },
  };
  for (const ch of children) {
    if (typeof ch === "string") {
      node.childNodes.push({ nodeType: 3, data: ch, textContent: ch, parentElement: node });
    } else {
      ch.parentElement = node;
      node.childNodes.push(ch);
    }
  }
  if (!children.length && text) {
    node.childNodes.push({ nodeType: 3, data: text, textContent: text, parentElement: node });
  }
  return node;
}

test("user routes concurrent panes in the same workspace strictly to their pinned conversations with round wake kind and target hint | Given two conversations bound to ws_a94d7500 pinned to t2m2 and t2m8 | When t2m2 settles while t2m8 stays working and routeWakeAttempt renders the wake template | Then only convA wakes as a full round with working_count 0 and Pinned target pane t2m2, and t2m8 targets only convB", async () => {
  const ws = "ws_a94d7500";
  const convA = { convKey: "https://gemini.google.com/app/aaa", workspace_id: ws, pinned_pane_id: "t2m2", site: "gemini", tabId: 101 };
  const convB = { convKey: "https://gemini.google.com/app/bbb", workspace_id: ws, pinned_pane_id: "t2m8", site: "gemini", tabId: 102 };
  const agents = [
    { pane: "t2m2", workspace: ws, status: "done", name: "codex" },
    { pane: "t2m8", workspace: ws, status: "working", name: "codex" },
  ];

  const entries = [["convA::ws_a94d7500", convA], ["convB::ws_a94d7500", convB]];
  const forT2m2 = selectBindingsForPaneEvent(entries, "t2m2", agents);
  assert.deepEqual(forT2m2.map(([k]) => k), ["convA::ws_a94d7500"]);

  const forT2m8 = selectBindingsForPaneEvent(entries, "t2m8", agents);
  assert.deepEqual(forT2m8.map(([k]) => k), ["convB::ws_a94d7500"]);

  const scopeA = filterScopeAgentsForBinding(convA, agents);
  assert.deepEqual(scopeA.map((a) => a.pane), ["t2m2"]);

  const fnStart = backgroundSource.indexOf("async function routeWakeAttempt(");
  const fnEnd = backgroundSource.indexOf("\nasync function deliverWakeToTab(", fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart);

  let deliveredPayload = null;
  const ctx = {
    CFG: { wakeTemplate: "wake {pane} wc={working_count}" },
    Map, Set, Array, Object, String, Number, Boolean, Math, Date, Promise,
    automationEnabledForBinding: () => true,
    automationRuntimeGate: async () => ({ ok: true }),
    loadHandoffTransfers: async () => ({}),
    activeTransferFromSource: () => null,
    bindingDeliveryConvKey: (b) => b.convKey,
    bindingOwningAccountRef: () => null,
    normalizeWorkspaceId: (b) => b.workspace_id,
    normalizePinnedPaneId,
    collectBindingOwnedPaneIds,
    filterScopeAgentsForBinding,
    agentsInWorkspace,
    workingPaneMap: () => ({}),
    cachedPushWorkspaceCatalog: () => [],
    workspaceMetaForBinding: () => null,
    canonicalWorkspaceLabel: () => "mmmux (ws_a94d7500)",
    workspaceTitleWithId: ({ id }) => id,
    fetchState: async () => ({ ok: true, agents, workspaces: [{ id: ws, label: "mmmux" }] }),
    formatWorkspaceRoster,
    reconcileWorkspaceWakeKind,
    defaultPartialTemplate: () => "partial {pane} wc={working_count}",
    defaultWakeTemplate: () => "wake {pane} wc={working_count}",
    buildWakeTemplate,
    isIdleNudgeText,
    bindingRequiredApps: () => ["mmmux"],
    setTimeout,
    clearTimeout,
    callLog: () => {},
    deliverWakeToTab: async (_b, payload) => {
      deliveredPayload = payload;
      return { ok: true };
    },
  };
  vm.createContext(ctx);
  vm.runInContext(backgroundSource.slice(fnStart, fnEnd), ctx);

  const res = await ctx.routeWakeAttempt(convA, { pane: "t2m2", status: "done" }, "wake {pane} wc={working_count}", "round");
  assert.equal(res.ok, true);
  assert.equal(deliveredPayload.data.working_count, 0);
  assert.equal(deliveredPayload.data.pane, "t2m2");
  assert.match(deliveredPayload.data.template, /Pinned target pane for this conversation: t2m2/);
  assert.doesNotMatch(deliveredPayload.data.template, /t2m8/);
});

test("user inherits transitive sub-agents under pinned parent pane without cross-talk or cycles | Given convA pinned to t2m2, convB pinned to t2m8, and unpinned convC with child t2m9 and grandchild t2m10 | When collecting owned panes and selecting event targets | Then t2m9 and t2m10 route exclusively to convA and cycles terminate safely", () => {
  const ws = "ws_a94d7500";
  const convA = { workspace_id: ws, pinned_pane_id: "t2m2" };
  const convB = { workspace_id: ws, pinned_pane_id: "t2m8" };
  const convC = { workspace_id: ws, pinned_pane_id: null };
  const agents = [
    { pane: "t2m2", workspace: ws, status: "done" },
    { pane: "t2m9", workspace: ws, parent: "t2m2", status: "working" },
    { pane: "t2m10", workspace: ws, parent: "t2m9", status: "working" },
    { pane: "t2m_cyc", workspace: ws, parent: "t2m_cyc", status: "idle" },
    { pane: "t2m8", workspace: ws, status: "working" },
  ];

  const ownedA = collectBindingOwnedPaneIds(convA, agents);
  assert.deepEqual([...ownedA].sort(), ["t2m10", "t2m2", "t2m9"]);

  const entries = [["A", convA], ["B", convB], ["C", convC]];
  assert.deepEqual(selectBindingsForPaneEvent(entries, "t2m9", agents).map(([k]) => k), ["A"]);
  assert.deepEqual(selectBindingsForPaneEvent(entries, "t2m10", agents).map(([k]) => k), ["A"]);
  assert.deepEqual(selectBindingsForPaneEvent(entries, "t2m8", agents).map(([k]) => k), ["B"]);
});

test("user isolates claimed panes from wildcard bindings while unclaimed panes still reach unpinned conversations | Given unpinned convA and convB pinned to t2m8 on ws_a94d7500 | When events arrive for t2m8 versus unclaimed t2m2 | Then t2m8 reaches only convB and t2m2 reaches only convA", () => {
  const ws = "ws_a94d7500";
  const convA = { workspace_id: ws, pinned_pane_id: null };
  const convB = { workspace_id: ws, pinned_pane_id: "t2m8" };
  const entries = [["A", convA], ["B", convB]];
  const agents = [
    { pane: "t2m2", workspace: ws, status: "done" },
    { pane: "t2m8", workspace: ws, status: "done" },
  ];

  assert.deepEqual(selectBindingsForPaneEvent(entries, "t2m8", agents).map(([k]) => k), ["B"]);
  assert.deepEqual(selectBindingsForPaneEvent(entries, "t2m2", agents).map(([k]) => k), ["A"]);
});

test("user gets one unambiguous MMmux mention candidate and clicks persistent Always Allow variants only on MMmux cards | Given d3d67fd nested mat-option button markup and persistent Allow button text variants | When GeminiAdapter.getComposerAppCandidates and createPermissionClicker run | Then nested option collapses to 1 candidate and 总是允许 / Always allow for this chat click once only on MMmux cards", () => {
  // 1. Nested <mat-option><button>MMmux</button></mat-option> collapses to 1 outermost element.
  const innerBtn = makeNode({ tag: "button", text: "MMmux" });
  const outerOpt = makeNode({ tag: "mat-option", attrs: { role: "option" }, children: [innerBtn] });
  const popup = makeNode({ tag: "div", attrs: { role: "listbox" }, children: [outerOpt] });
  const input = makeNode({ tag: "div", attrs: { contenteditable: "true" } });

  const gemCtx = {
    BaseAdapter: class {},
    registerH2WAdapter: () => {},
    console,
    Date,
    RegExp,
    String,
    Array,
    Set,
    Map,
    Object,
    Boolean,
    Number,
    Math,
    URL,
    document: { querySelector: () => null, querySelectorAll: () => [] },
    window: { location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" } },
    location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" },
  };
  vm.createContext(gemCtx);
  vm.runInContext(`${geminiSource}\nglobalThis.__GeminiAdapter = GeminiAdapter;`, gemCtx);
  const adapter = new gemCtx.__GeminiAdapter();
  adapter.getInputEl = () => input;
  adapter.getComposerOwnedPopup = () => popup;
  adapter.elementVisible = () => true;

  const candidates = adapter.getComposerAppCandidates("mmmux");
  assert.equal(candidates.length, 1);
  assert.equal(candidates[0], outerOpt);

  // 2. Persistent Allow variants ("总是允许", "Always allow for this chat") click only on MMmux cards.
  for (const allowLabel of ["总是允许", "Always allow for this chat"]) {
    const denyBtn = makeNode({ tag: "button", text: "不允许" });
    const allowOnceBtn = makeNode({ tag: "button", text: "允许一次" });
    const alwaysBtn = makeNode({ tag: "button", text: allowLabel });
    const mmmuxCard = makeNode({
      tag: "div",
      attrs: { role: "dialog" },
      children: [makeNode({ tag: "div", text: "要允许 Gemini 使用 MMmux 吗？" }), denyBtn, allowOnceBtn, alwaysBtn],
    });
    const otherDeny = makeNode({ tag: "button", text: "Don't allow" });
    const otherAlways = makeNode({ tag: "button", text: allowLabel });
    const otherCard = makeNode({
      tag: "div",
      attrs: { role: "dialog" },
      children: [makeNode({ tag: "div", text: "Allow Gemini to access Gmail?" }), otherDeny, otherAlways],
    });
    const root = makeNode({ tag: "main", children: [otherCard, mmmuxCard] });
    const doc = {
      body: root,
      querySelectorAll: (sel) => root.querySelectorAll(sel),
      querySelector: (sel) => root.querySelector(sel),
    };
    const permCtx = {
      globalThis: null,
      console,
      Date,
      RegExp,
      String,
      Array,
      Set,
      Map,
      WeakSet,
      Object,
      Boolean,
      Number,
      Math,
      document: doc,
      window: { getComputedStyle: () => ({ display: "block", visibility: "visible", opacity: "1" }) },
      getComputedStyle: () => ({ display: "block", visibility: "visible", opacity: "1" }),
      registerH2WAdapter: () => {},
    };
    permCtx.globalThis = permCtx;
    vm.createContext(permCtx);
    vm.runInContext(baseSource, permCtx);
    const clicker = permCtx.window.__H2W_PERMISSION__.createPermissionClicker({ requireMmmuxCard: true });
    const r = clicker.tryClick(doc);
    assert.equal(r.handled, true, `variant=${allowLabel}`);
    assert.equal(alwaysBtn.clickCount, 1, `variant=${allowLabel}`);
    assert.equal(allowOnceBtn.clickCount, 0);
    assert.equal(denyBtn.clickCount, 0);
    assert.equal(otherAlways.clickCount, 0);
    assert.equal(otherDeny.clickCount, 0);
  }
});

test("user mounts @MMmux on Gemini even when the browser window is unfocused and mounts watcher on core startup | Given Gemini DOM with document.hasFocus returning false while visible and activeElement on editor with @mmmux plus wake.js main startup IIFE | When getComposerAppCandidates runs unstubbed and wake.js startup branch is inspected | Then unfocused visible page resolves the single collapsed mat-option while hidden page returns empty, and core startup calls startAutoMountMmmuxWatch", () => {
  const innerBtn = makeNode({ tag: "button", text: "MMmux" });
  const outerOpt = makeNode({ tag: "mat-option", attrs: { role: "option" }, children: [innerBtn] });
  const overlay = makeNode({ tag: "div", attrs: { class: "cdk-overlay-pane" }, children: [outerOpt] });
  const editor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@mmmux" });
  const doc = {
    hidden: false,
    activeElement: editor,
    hasFocus: () => false,
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: (sel) => (String(sel).includes("cdk-overlay-pane") ? [overlay] : []),
  };
  const origMatches = overlay.matches.bind(overlay);
  overlay.matches = (sel) => String(sel).includes("cdk-overlay-pane") || origMatches(sel);

  const gemCtx = {
    BaseAdapter: class {},
    registerH2WAdapter: () => {},
    console,
    Date,
    RegExp,
    String,
    Array,
    Set,
    Map,
    Object,
    Boolean,
    Number,
    Math,
    URL,
    document: doc,
    window: { location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" } },
    location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" },
  };
  vm.createContext(gemCtx);
  vm.runInContext(`${geminiSource}\nglobalThis.__GeminiAdapter = GeminiAdapter;`, gemCtx);
  const adapter = new gemCtx.__GeminiAdapter();
  adapter.getInputEl = () => editor;
  adapter.getComposerScope = () => null;
  adapter.elementVisible = () => true;
  adapter.getComposerTextWithoutAppPills = () => "@mmmux";

  const unfocusedCandidates = adapter.getComposerAppCandidates("mmmux");
  assert.equal(unfocusedCandidates.length, 1);
  assert.equal(unfocusedCandidates[0], outerOpt);

  doc.hidden = true;
  assert.equal(adapter.getComposerAppCandidates("mmmux").length, 0);

  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  const startupAnchor = wakeSource.indexOf("// Talk-without-tools: watch turn boundaries");
  assert.ok(startupAnchor > 0);
  const geminiBranch = wakeSource.slice(startupAnchor, startupAnchor + 900);
  assert.match(geminiBranch, /else if \(ADAPTER\.name === "gemini"\)\s*\{[^}]*startProviderTurnEndWatch\(\);[^}]*startAutoMountMmmuxWatch\(\);/s);
});

test("user resolves the most recently interacted split-view tab instead of tabs[0] | Given two simultaneously active Gemini tabs #0ef742 and #cf27d1 in the same window | When pickPreferredActiveTab runs with window, global, or URL preference | Then #cf27d1 wins over tabs[0]", () => {
  const tabs = [
    { id: 1313314139, windowId: 7, active: true, url: "https://gemini.google.com/app/0ef74230fb2c1a3a" },
    { id: 1313314140, windowId: 7, active: true, url: "https://gemini.google.com/app/cf27d19e03a95aff" },
  ];
  assert.equal(pickPreferredActiveTab(tabs, { windowInteractedTabId: 1313314140 })?.id, 1313314140);
  assert.equal(pickPreferredActiveTab(tabs, { globalInteractedTabId: 1313314140 })?.id, 1313314140);
  const mixed = [
    { id: 1, windowId: 7, active: true, url: "https://example.com/" },
    { id: 2, windowId: 7, active: true, url: "https://gemini.google.com/app/cf27d19e03a95aff" },
  ];
  assert.equal(pickPreferredActiveTab(mixed, { isSupportedUrl: (u) => String(u).includes("gemini.google.com") })?.id, 2);
});

test("user hands off pinned_pane_id exclusively within the same workspace without old tab stealing wakes | Given 0ef74230fb2c1a3a::ws_a94d7500 holds pinned_pane_id t2m2 | When cf27d19e03a95aff::ws_a94d7500 claims t2m2 via transferExclusivePanePinInWorkspace | Then the old binding clears pinned_pane_id to null and t2m2 events route exclusively to cf27d19e03a95aff", () => {
  const ws = "ws_a94d7500";
  const oldKey = "https://gemini.google.com/app/0ef74230fb2c1a3a::ws_a94d7500";
  const newKey = "https://gemini.google.com/app/cf27d19e03a95aff::ws_a94d7500";
  const bindingsMap = {
    [oldKey]: { workspace_id: ws, pinned_pane_id: "t2m2", status: "working", workingPanes: { t2m2: true } },
    [newKey]: { workspace_id: ws, pinned_pane_id: "t2m2", status: "working", workingPanes: { t2m2: true } },
  };
  const wsAgents = [
    { pane: "t2m2", workspace: ws, status: "done" },
    { pane: "t2m8", workspace: ws, status: "idle" },
  ];
  const displaced = transferExclusivePanePinInWorkspace(bindingsMap, newKey, ws, "t2m2", wsAgents);
  assert.deepEqual(displaced, [oldKey]);
  assert.equal(bindingsMap[oldKey].pinned_pane_id, null);
  assert.equal(bindingsMap[oldKey].status, "done");
  assert.equal(bindingsMap[newKey].pinned_pane_id, "t2m2");

  const routed = selectBindingsForPaneEvent(Object.entries(bindingsMap), "t2m2", wsAgents);
  assert.deepEqual(routed.map(([k]) => k), [newKey]);
});

test("user sees short 6-char conversation ID in Control Center and live split-view focus wiring without extra timers | Given control-center.js and wake.js | When inspecting pageContextTitle rendering, resolveCurrentTargetTab usage, focus listeners, and interaction tracker | Then short #<6-char> ID renders on title, active-tab broadcast and window focus trigger refresh, and wake.js uses passive events with zero new setInterval", () => {
  const ccSource = readFileSync(new URL("../extension/control-center.js", import.meta.url), "utf8");
  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  assert.match(ccSource, /pageContextTitle\.textContent\s*=\s*shortConv\s*\?\s*`\$\{siteLabel\(info\.site\)\}\s+\$\{shortConv\}`\s*:\s*siteLabel\(info\.site\)/);
  assert.match(ccSource, /message\?\.type === "mmmux_control_active_tab_changed"/);
  assert.match(ccSource, /chrome\.windows\?\.onFocusChanged\?\.addListener/);
  assert.ok((ccSource.match(/await resolveCurrentTargetTab\(\)/g) || []).length >= 2);
  const trackerStart = wakeSource.indexOf("function installActiveTabInteractionTracker()");
  const trackerEnd = wakeSource.indexOf("function ensureWakeWatchersMounted()", trackerStart);
  assert.ok(trackerStart > 0 && trackerEnd > trackerStart);
  const trackerBody = wakeSource.slice(trackerStart, trackerEnd);
  assert.match(trackerBody, /pointerdown/);
  assert.match(trackerBody, /h2w_tab_interacted/);
  assert.doesNotMatch(trackerBody, /setInterval/);
});

test("user commits Gemini wake messages with in-editor or toolbar @Mmmux pills without tripping exactComposerMatch | Given wake.js mainWorldCommitted and GeminiAdapter.getSelectedComposerApps | When an @Mmmux pill lives inside ql-editor or as a toolbar button inside input-area-v2 while plain text stays inside ql-editor | Then selected pills resolve mmmux only for real pills and mainWorldCommitted accepts body text excluding the pill", () => {
  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  const commitStart = wakeSource.indexOf("function mainWorldCommitted(");
  const commitEnd = wakeSource.indexOf("\n  async function ensureCommitted(", commitStart);
  assert.ok(commitStart > 0 && commitEnd > commitStart);

  // 1. In-editor pill strips pill text during exactComposerMatch check.
  const editorWithPill = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@Mmmux Hello world" });
  const commitCtx = {
    ADAPTER: {
      policy: { exactComposerMatch: true },
      getInputEl: () => editorWithPill,
      getSelectedComposerApps: () => ["mmmux"],
      getComposerTextWithoutAppPills: () => "Hello world",
    },
    canonicalAcceptanceText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    normText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    extractDomNodeTextWithHttpLinks: (el) => el.innerText || "",
  };
  vm.createContext(commitCtx);
  vm.runInContext(wakeSource.slice(commitStart, commitEnd), commitCtx);
  assert.equal(commitCtx.mainWorldCommitted("Hello world"), true);
  assert.equal(commitCtx.mainWorldCommitted("Different text"), false);

  // 2. Toolbar [mm Mmmux] button outside ql-editor is recognized; plain "@mmmux" inside ql-editor is not.
  const toolbarBtn = makeNode({ tag: "button", attrs: { "aria-label": "Remove Mmmux" }, text: "mm Mmmux" });
  const emptyEditor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "" });
  const scopeWithToolbar = makeNode({ tag: "input-area-v2", children: [emptyEditor, toolbarBtn] });
  const gemCtx = {
    BaseAdapter: class {},
    registerH2WAdapter: () => {},
    console, Date, RegExp, String, Array, Set, Map, Object, Boolean, Number, Math, URL,
    document: { querySelector: () => null, querySelectorAll: () => [] },
    window: { location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" } },
    location: { href: "https://gemini.google.com/app/demo", origin: "https://gemini.google.com" },
  };
  vm.createContext(gemCtx);
  vm.runInContext(`${geminiSource}\nglobalThis.__GeminiAdapter = GeminiAdapter;`, gemCtx);
  const adapter = new gemCtx.__GeminiAdapter();
  adapter.elementVisible = () => true;
  adapter.isSendButton = () => false;
  adapter.getVerifiedAppChipNodes = () => [];
  adapter.getInputEl = () => emptyEditor;
  adapter.getComposerScope = () => scopeWithToolbar;
  adapter.getComposerTextWithoutAppPills = () => "";
  assert.equal(adapter.getSelectedComposerApps().includes("mmmux"), true);
  assert.equal(adapter.composerHasOnlyAppPills(["mmmux"]), true);

  const plainEditor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@mmmux" });
  const plainScope = makeNode({ tag: "input-area-v2", children: [plainEditor] });
  adapter.getInputEl = () => plainEditor;
  adapter.getComposerScope = () => plainScope;
  assert.equal(adapter.getSelectedComposerApps().length, 0);
});

test("user resumes only leased automation drafts on Gemini retries and sees wake_failed cause in HUD feedback | Given performWake guard branch and autoDecisionFeedback from wake.js | When checking leased vs unleased matching drafts and wake_failed with cause insert-failed | Then leased drafts resumeOnly, unleased or boundedBrowserActuation drafts return user-typing, and HUD message surfaces submit failed (insert-failed)", () => {
  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  const branchStart = wakeSource.indexOf("const hasUserDraftAtWake = typeof composerHasUserDraftText === \"function\"");
  const branchEnd = wakeSource.indexOf("\n    wakeInFlight = true;", branchStart);
  assert.ok(branchStart > 0 && branchEnd > branchStart);
  const branchCode = wakeSource.slice(branchStart, branchEnd);
  assert.match(branchCode, /composerHasUserDraftText\(\)/);
  assert.match(branchCode, /automationDraftOpByEl\.get\(curInputEl\)/);
  assert.match(branchCode, /ownedOp\.editRevision === composerEditRevision/);
  assert.match(branchCode, /if \(hasValidAutomationLease && composerHasSameWake\(text\)\)\s*\{\s*resumeOnly = true;\s*\}/);

  const evalBranch = ({ leased, boundedBrowserActuation, sameWake, hasUserDraft = true }) => {
    const editorEl = {};
    const draftMap = new WeakMap();
    if (leased) draftMap.set(editorEl, { editRevision: 4 });
    const ctx = {
      ADAPTER: { policy: { exactComposerMatch: true }, inputHasContent: () => true, getInputEl: () => editorEl },
      composerHasUserDraftText: () => hasUserDraft,
      data: { llmNudge: false },
      requiredAppsOnly: false,
      boundedBrowserActuation,
      automationDraftOpByEl: draftMap,
      composerEditRevision: 4,
      composerIsComposing: false,
      composerHasSameWake: () => sameWake,
      isExtensionStaleComposer: () => false,
      composerNorm: () => "",
      captureComposerDraftSnapshot: () => null,
      text: "wake",
      siteEpoch: 1,
      resumeOnly: false,
      clearBeforeInsert: false,
      clearBeforeInsertSnapshot: null,
    };
    vm.createContext(ctx);
    const out = vm.runInContext(`(() => { ${branchCode}\n return { resumeOnly }; })()`, ctx);
    return out;
  };
  assert.equal(evalBranch({ leased: true, boundedBrowserActuation: false, sameWake: true }).resumeOnly, true);
  assert.equal(evalBranch({ leased: false, boundedBrowserActuation: false, sameWake: true }).blocked, "user-typing");
  assert.equal(evalBranch({ leased: true, boundedBrowserActuation: true, sameWake: true }).blocked, "user-typing");
  assert.equal(evalBranch({ leased: false, boundedBrowserActuation: false, sameWake: false, hasUserDraft: false }).blocked, undefined);

  const fbStart = wakeSource.indexOf("function autoDecisionFeedback(last)");
  const fbEnd = wakeSource.indexOf("\n  function hudLabelsReady(", fbStart);
  assert.ok(fbStart > 0 && fbEnd > fbStart);
  const fbCtx = {
    hudText: (k, vars, fallback) => {
      if (k === "reason_wake_failed") return "submit failed";
      if (k === "reason_insert-failed") return "insert-failed";
      if (k === "auto_result_retry") return `Auto: ${vars.result}; no message sent, will retry.`;
      return fallback || k;
    },
    String,
    Number,
  };
  vm.createContext(fbCtx);
  vm.runInContext(wakeSource.slice(fbStart, fbEnd), fbCtx);
  const fb = fbCtx.autoDecisionFeedback({ reason: "wake_failed", cause: "insert-failed", at: 123 });
  assert.equal(fb.message, "Auto: submit failed (insert-failed); no message sent, will retry.");
  assert.equal(fb.key, "123:wake_failed:insert-failed");
});
