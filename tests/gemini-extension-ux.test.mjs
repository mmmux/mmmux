import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const baseSource = readFileSync(new URL("../extension/content/base.js", import.meta.url), "utf8");
const geminiSource = readFileSync(new URL("../extension/content/injector/gemini.js", import.meta.url), "utf8");
const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
const backgroundSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");

function makeNode({ tag = "div", text = "", attrs = {}, children = [], visible = true, disabled = false } = {}) {
  const attrMap = new Map(Object.entries(attrs));
  const node = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    _text: "",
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
    get className() {
      return attrMap.get("class") || "";
    },
    get id() {
      return attrMap.get("id") || "";
    },
    get offsetWidth() { return visible ? 120 : 0; },
    get offsetHeight() { return visible ? 32 : 0; },
    get offsetParent() { return visible ? {} : null; },
    getClientRects() { return visible ? [{ width: 120, height: 32 }] : []; },
    getAttribute(k) { return attrMap.has(k) ? attrMap.get(k) : null; },
    setAttribute(k, v) { attrMap.set(k, String(v)); },
    hasAttribute(k) { return attrMap.has(k); },
    appendChild(child) {
      if (typeof child === "string") {
        const txt = { nodeType: 3, data: child, parentElement: node, textContent: child };
        node.childNodes.push(txt);
        return txt;
      }
      child.parentElement = node;
      node.childNodes.push(child);
      return child;
    },
    remove() {
      if (!node.parentElement) return;
      node.parentElement.childNodes = node.parentElement.childNodes.filter((c) => c !== node);
      node.parentElement = null;
    },
    cloneNode(deep = false) {
      const copy = makeNode({
        tag: node.tagName.toLowerCase(),
        attrs: Object.fromEntries(attrMap.entries()),
        visible,
        disabled,
      });
      if (deep) {
        for (const c of node.childNodes) {
          if (c.nodeType === 3) copy.appendChild(c.data);
          else copy.appendChild(c.cloneNode(true));
        }
      }
      return copy;
    },
    contains(other) {
      for (let cur = other; cur; cur = cur.parentElement) {
        if (cur === node) return true;
      }
      return false;
    },
    closest(sel) {
      const parts = String(sel).split(",").map((s) => s.trim()).filter(Boolean);
      for (let cur = node; cur; cur = cur.parentElement) {
        if (parts.some((p) => matchesSelector(cur, p))) return cur;
      }
      return null;
    },
    matches(sel) {
      return String(sel).split(",").map((s) => s.trim()).filter(Boolean).some((p) => matchesSelector(node, p));
    },
    querySelectorAll(sel) {
      const parts = String(sel).split(",").map((s) => s.trim()).filter(Boolean);
      const out = [];
      const walk = (cur) => {
        for (const child of cur.childNodes || []) {
          if (child.nodeType !== 1) continue;
          if (parts.some((p) => matchesSelector(child, p))) out.push(child);
          walk(child);
        }
      };
      walk(node);
      return out;
    },
    querySelector(sel) {
      return node.querySelectorAll(sel)[0] || null;
    },
    click() {
      node.clickCount += 1;
      node.onClick?.(node);
    },
    focus() {},
    get textContent() {
      if (!node.childNodes.length) return node._text;
      return node._text + node.childNodes.map((c) => c.nodeType === 3 ? c.data : c.textContent).join("");
    },
    get innerText() {
      return node.textContent;
    },
  };
  if (text) node.appendChild(text);
  for (const child of children) node.appendChild(child);
  return node;
}

function matchesSelector(el, sel) {
  if (!el || el.nodeType !== 1) return false;
  const tokens = String(sel).trim().split(/\s+/);
  if (tokens.length > 1) {
    if (!matchesSimple(el, tokens[tokens.length - 1])) return false;
    let cur = el.parentElement;
    for (let i = tokens.length - 2; i >= 0; i -= 1) {
      while (cur && !matchesSimple(cur, tokens[i])) cur = cur.parentElement;
      if (!cur) return false;
      cur = cur.parentElement;
    }
    return true;
  }
  return matchesSimple(el, tokens[0]);
}

function matchesSimple(el, compound) {
  let rest = String(compound || "").trim();
  if (!rest) return false;
  const tagM = rest.match(/^[a-zA-Z0-9_-]+/);
  if (tagM) {
    if (el.tagName.toLowerCase() !== tagM[0].toLowerCase()) return false;
    rest = rest.slice(tagM[0].length);
  }
  while (rest.length > 0) {
    if (rest[0] === ".") {
      const m = rest.slice(1).match(/^[a-zA-Z0-9_-]+/);
      if (!m || !el.classList.contains(m[0])) return false;
      rest = rest.slice(1 + m[0].length);
      continue;
    }
    if (rest[0] === "[") {
      const end = rest.indexOf("]");
      if (end < 0) return false;
      const body = rest.slice(1, end);
      rest = rest.slice(end + 1);
      const eq = body.indexOf("=");
      if (eq < 0) {
        if (!el.hasAttribute(body.trim())) return false;
      } else {
        const attr = body.slice(0, eq).replace(/\*$/, "").trim();
        const val = body.slice(eq + 1).trim().replace(/^["']|["']$/g, "");
        const actual = el.getAttribute(attr);
        if (actual == null) return false;
        if (body[eq - 1] === "*") {
          if (!String(actual).includes(val)) return false;
        } else if (String(actual) !== val) {
          return false;
        }
      }
      continue;
    }
    return false;
  }
  return true;
}

function loadGeminiRuntime({ url = "https://gemini.google.com/app/1234567890abcdef" } = {}) {
  const root = makeNode({ tag: "body" });
  const doc = {
    body: root,
    documentElement: root,
    activeElement: null,
    hasFocus: () => true,
    querySelectorAll: (s) => root.querySelectorAll(s),
    querySelector: (s) => root.querySelector(s),
    getElementById: (id) => root.querySelectorAll(`[id="${id}"]`)[0] || null,
  };
  let adapter = null;
  const ctx = {
    window: null,
    document: doc,
    location: new URL(url),
    URL,
    CSS: { escape: (s) => String(s) },
    TextEncoder,
    setTimeout,
    clearTimeout,
    console,
  };
  ctx.window = ctx;
  vm.createContext(ctx);
  vm.runInContext(baseSource, ctx);
  vm.runInContext(geminiSource, ctx);
  adapter = ctx.window.__H2W_ADAPTER__;
  return { ctx, doc, root, adapter, perm: ctx.window.__H2W_PERMISSION__ };
}

test("user auto-mounts Mmmux connector in Gemini composer without mistaking plain text | Given Gemini adapter with operationalHud enabled and a CDK mention overlay | When plain @mmmux text vs verified chip is inspected and ensureRequiredComposerApps selects @Mmmux | Then plain text is rejected, verified chips are detected, and @Mmmux candidate is selected", async () => {
  const { doc, root, adapter } = loadGeminiRuntime();
  assert.equal(adapter.policy.operationalHud, true);

  const editor = makeNode({
    tag: "div",
    attrs: { class: "ql-editor textarea", contenteditable: "true", role: "textbox" },
  });
  const rich = makeNode({ tag: "rich-textarea", children: [editor] });
  const area = makeNode({ tag: "input-area-v2", children: [rich] });
  root.appendChild(area);

  // 1. Plain text "@mmmux" inside <p> must NOT be treated as a selected chip.
  const plainP = makeNode({ tag: "p", text: "@mmmux" });
  editor.appendChild(plainP);
  assert.deepEqual([...adapter.getSelectedComposerApps()], []);
  assert.equal(adapter.getComposerTextWithoutAppPills(), "@mmmux");
  assert.equal(adapter.composerHasOnlyAppPills(["mmmux"]), false);

  // 2. Focus editor and mount CDK overlay with Mmmux option; verify getComposerAppCandidates finds it.
  doc.activeElement = editor;
  const mmmuxOpt = makeNode({ tag: "mat-option", attrs: { role: "option" }, text: "Mmmux" });
  const overlay = makeNode({
    tag: "div",
    attrs: { class: "cdk-overlay-pane" },
    children: [makeNode({ tag: "mat-autocomplete-panel", children: [mmmuxOpt] })],
  });
  root.appendChild(overlay);
  assert.equal(adapter.getComposerAppCandidates("mmmux").length, 1);

  // 3. Replace plain text with a verified chip node and verify wake.js ensureRequiredComposerApps recognizes it.
  plainP.remove();
  const chip = makeNode({
    tag: "span",
    attrs: { "data-appearance": "inline-mention", "app-mention-name": "Mmmux", contenteditable: "false" },
    text: "@Mmmux",
  });
  editor.appendChild(chip);
  assert.deepEqual([...adapter.getSelectedComposerApps()], ["mmmux"]);
  assert.equal(adapter.getComposerTextWithoutAppPills(), "");
  assert.equal(adapter.composerHasOnlyAppPills(["mmmux"]), true);

  // Verify wake.js ensureRequiredComposerApps accepts Gemini and returns ok when chip is present.
  const fnStart = wakeSource.indexOf("async function ensureRequiredComposerApps(");
  const fnEnd = wakeSource.indexOf("\n  function ", fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart);
  const wakeCtx = {
    ADAPTER: adapter,
    document: doc,
    wait: async () => {},
    chrome: { runtime: { sendMessage: (_m, cb) => cb?.({ ok: false }), lastError: null } },
    normalizeHerdrMentionAlias: (s) => String(s || "").trim(),
  };
  vm.createContext(wakeCtx);
  const ensureFn = vm.runInContext(`(${wakeSource.slice(fnStart, fnEnd)})`, wakeCtx);
  const res = await ensureFn(["mmmux"]);
  assert.equal(res.ok, true);
});

test("user auto-allows Mmmux permission dialogs in Gemini without clicking unrelated connectors | Given Gemini mat-dialog-container and inline permission cards with Always allow, Allow, and Cancel | When createPermissionClicker runs with requireMmmuxCard enabled | Then Mmmux exec dialogs click Always allow or Allow while Google Workspace dialogs are skipped", () => {
  const { root, perm } = loadGeminiRuntime();
  assert.equal(perm.isHerdrPermissionCard(makeNode({ tag: "div", text: "要允许 Gemini 使用“mmmux exec”吗？" })), true);
  assert.equal(perm.isHerdrPermissionCard(makeNode({ tag: "div", text: "要允许 Gemini 使用“Google Workspace”吗？" })), false);

  const wsAllow = makeNode({ tag: "button", text: "Always allow" });
  const wsCancel = makeNode({ tag: "button", text: "Cancel" });
  const wsDialog = makeNode({
    tag: "mat-dialog-container",
    children: [
      makeNode({ tag: "p", text: "Allow Gemini to use Google Workspace?" }),
      makeNode({ tag: "div", children: [wsCancel, wsAllow] }),
    ],
  });
  root.appendChild(wsDialog);

  const clicker = perm.createPermissionClicker({ requireMmmuxCard: true });
  assert.equal(clicker.tryClick(root).handled, false);
  assert.equal(wsAllow.clickCount, 0);

  const mmAlways = makeNode({ tag: "button", text: "始终允许" });
  const mmAllow = makeNode({ tag: "button", text: "允许" });
  const mmCancel = makeNode({ tag: "button", text: "取消" });
  const mmDialog = makeNode({
    tag: "mat-dialog-container",
    children: [
      makeNode({ tag: "p", text: "要允许 Gemini 使用“mmmux exec”吗？" }),
      makeNode({ tag: "div", children: [mmCancel, mmAllow, mmAlways] }),
    ],
  });
  root.appendChild(mmDialog);

  const hit = clicker.tryClick(root);
  assert.equal(hit.handled, true);
  assert.equal(hit.button?.textContent, "始终允许");
  assert.equal(mmAlways.clickCount, 1);
  assert.equal(mmAllow.clickCount, 0);
});

test("user toggles conversation-scoped Auto continuation on bound Gemini chats safely | Given background.js conversationAutomationSiteForConversation and authorizeConversationAutomation | When experimentalGeminiEnabled is toggled for /app/<16hex> and /u/1/app/<16hex> or spoofed from another conversation | Then enabled matching Gemini tabs authorize cleanly while disabled or cross-conversation senders fail closed", async () => {
  const startReg = backgroundSource.indexOf("const PROVIDER_REGISTRY = Object.freeze(");
  const endReg = backgroundSource.indexOf("const CORE_TAB_PROVIDER_ORDER =", startReg);
  const startSiteFn = backgroundSource.indexOf("function conversationAutomationSiteForConversation(");
  const endSiteFn = backgroundSource.indexOf("\nfunction zAiConversationInfo(", startSiteFn);
  const startAuthFn = backgroundSource.indexOf("async function authorizeConversationAutomation(");
  const endAuthFn = backgroundSource.indexOf("\nfunction sanitizeConversationAutomation(", startAuthFn);
  assert.ok(startReg > 0 && endReg > startReg);
  assert.ok(startSiteFn > 0 && endSiteFn > startSiteFn);
  assert.ok(startAuthFn > 0 && endAuthFn > startAuthFn);

  let geminiEnabled = false;
  const bgCtx = {
    URL,
    UUID_RE: /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i,
    providerScriptDef: (d) => d,
    providerProjectPageKey: (s, p) => `${s}:${p}`,
    isRootSiteHomeUrl: () => false,
    chatGptConversationInfo: () => null,
    experimentalSiteEnabled: (site) => site === "gemini" && geminiEnabled,
  };
  vm.createContext(bgCtx);
  vm.runInContext(
    `${backgroundSource.slice(startReg, endReg)}\n${backgroundSource.slice(startSiteFn, endSiteFn)}\n${backgroundSource.slice(startAuthFn, endAuthFn)}`,
    bgCtx,
  );

  const convKey = "https://gemini.google.com/app/1234567890abcdef";
  assert.equal(bgCtx.conversationAutomationSiteForConversation(convKey), null);
  const disabledAuth = await bgCtx.authorizeConversationAutomation(
    { convKey, site: "gemini" },
    { tab: { url: "https://gemini.google.com/u/1/app/1234567890abcdef" } },
  );
  assert.deepEqual({ ...disabledAuth }, { ok: false, error: "experimental-site-disabled" });

  geminiEnabled = true;
  assert.equal(bgCtx.conversationAutomationSiteForConversation(convKey), "gemini");
  const okAuth = await bgCtx.authorizeConversationAutomation(
    { convKey, site: "gemini" },
    { tab: { url: "https://gemini.google.com/u/1/app/1234567890abcdef" } },
  );
  assert.deepEqual({ ...okAuth }, { ok: true, convKey, site: "gemini" });

  const spoofAuth = await bgCtx.authorizeConversationAutomation(
    { convKey, site: "gemini" },
    { tab: { url: "https://gemini.google.com/app/fedcba0987654321" } },
  );
  assert.deepEqual({ ...spoofAuth }, { ok: false, error: "conversation-automation-sender-mismatch" });
});
