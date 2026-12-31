import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";
import {
  assistantDeclaresPendingWork,
  classifyTurnActivityAnomaly,
  extractCleanResendUserPrompt,
  isIdleNudgeText,
  shouldAutoContinueWithoutLlm,
} from "../extension/binding-core.js";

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
  const tokens = [];
  let buf = "";
  let bracketDepth = 0;
  for (const ch of String(sel).trim()) {
    if (ch === "[") bracketDepth += 1;
    else if (ch === "]" && bracketDepth > 0) bracketDepth -= 1;
    if (/\s/.test(ch) && bracketDepth === 0) {
      if (buf) tokens.push(buf);
      buf = "";
    } else {
      buf += ch;
    }
  }
  if (buf) tokens.push(buf);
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
        let rawVal = body.slice(eq + 1).trim();
        let caseInsensitive = false;
        if (/\s+i$/i.test(rawVal)) {
          caseInsensitive = true;
          rawVal = rawVal.replace(/\s+i$/i, "").trim();
        }
        const val = rawVal.replace(/^["']|["']$/g, "");
        const actual = el.getAttribute(attr);
        if (actual == null) return false;
        const aStr = caseInsensitive ? String(actual).toLowerCase() : String(actual);
        const vStr = caseInsensitive ? val.toLowerCase() : val;
        if (body[eq - 1] === "*") {
          if (!aStr.includes(vStr)) return false;
        } else if (aStr !== vStr) {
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

  // Trusted Control Center Side Panel sender (no tab) may toggle conversation Auto.
  bgCtx.chrome = { runtime: { getURL: (p) => `chrome-extension://ext-id/${p}` } };
  const ccAuth = await bgCtx.authorizeConversationAutomation(
    { convKey, site: "gemini" },
    { url: "chrome-extension://ext-id/control-center.html" },
  );
  assert.deepEqual({ ...ccAuth }, { ok: true, convKey, site: "gemini" });
});

test("user never leaks native stream ports when handshake fails | Given openLocalHerdrStream in extension/local-auth.js | When the native host responds with an error frame | Then the native port is disconnected immediately and both opened and done reject cleanly", async () => {
  let disconnectCount = 0;
  let onMessageListener = null;
  const fakePort = {
    onMessage: { addListener(fn) { onMessageListener = fn; } },
    onDisconnect: { addListener() {} },
    postMessage() {
      queueMicrotask(() => {
        onMessageListener?.({ ok: false, error: "unsupported_native_message_type:stream" });
      });
    },
    disconnect() {
      disconnectCount += 1;
    },
  };
  const origChrome = globalThis.chrome;
  globalThis.chrome = {
    runtime: {
      connectNative: () => fakePort,
      lastError: null,
    },
  };
  try {
    const { openLocalHerdrStream } = await import("../extension/local-auth.js");
    const stream = openLocalHerdrStream({ baseUrl: "http://127.0.0.1:8772", path: "/push/events" });
    await assert.rejects(() => stream.opened, /unsupported_native_message_type:stream/);
    await assert.rejects(() => stream.done, /unsupported_native_message_type:stream/);
    assert.equal(disconnectCount, 1);
  } finally {
    if (origChrome === undefined) delete globalThis.chrome;
    else globalThis.chrome = origChrome;
  }
});

test("user keeps Gemini wake soft-mounted, debugger-free, pill-safe, and multi-account recoverable | Given wake.js and background.js Gemini wake paths | When checking mention typing, required/optional app promotion, draft comparison, and URL recovery | Then debugger trusted mention is ChatGPT-only, Gemini auto-wake demotes apps to optionalApps, pill-stripped draft checks run when pills exist, and deliverWakeToTab queries /u/*/app/*", () => {
  assert.match(wakeSource, /const trusted = ADAPTER\.name === "chatgpt" && selector && ADAPTER\.getSelectedComposerApps\(\)\.length === 0/);
  assert.match(wakeSource, /const softGeminiWakeApps = ADAPTER\.name === "gemini"\s*&& data\.browserActuation !== true\s*&& !explicitRequiredApps;/);
  assert.match(wakeSource, /const hasSelectedAppPills = typeof ADAPTER\.getSelectedComposerApps === "function"\s*&& ADAPTER\.getSelectedComposerApps\(\)\.length > 0;/);
  assert.match(wakeSource, /const curComposer = \(ADAPTER\.policy\?\.exactComposerMatch !== true \|\| hasSelectedAppPills\)/);
  assert.match(wakeSource, /const liveStripped = \(ADAPTER\.policy\?\.exactComposerMatch !== true \|\| hasSelectedAppPills\)/);
  assert.match(backgroundSource, /url\.origin === "https:\/\/gemini\.google\.com" && url\.pathname\.startsWith\("\/app\/"\)/);
  assert.match(backgroundSource, /\$\{url\.origin\}\/u\/\*\$\{url\.pathname\}\*/);
});

test("user strips connector mentions and detects step-exhaustion or reply-continue signals safely | Given binding-core nudge helpers | When evaluating @Mmmux-prefixed continue turns and assistant reply-continue or step-limit tails | Then prefixed continue turns stop looping on done replies, chain on pending work, and avoid firing on optional advice", () => {
  assert.equal(isIdleNudgeText("@Mmmux 继续"), true);
  assert.equal(isIdleNudgeText("@herdr continue"), true);
  assert.equal(isIdleNudgeText("@Mmmux 请继续验证 Convex"), false);

  const configured = "继续，按当前目标推进。";
  assert.equal(shouldAutoContinueWithoutLlm(`@Mmmux ${configured}`, "全部任务已完成。", configured), false);
  assert.equal(shouldAutoContinueWithoutLlm("@Mmmux 继续", "全部任务已完成。", configured), false);

  assert.equal(assistantDeclaresPendingWork("本轮已完成阶段 1，请回复“继续”以执行下一阶段。"), true);
  assert.equal(assistantDeclaresPendingWork("Please reply with continue to proceed to step 2."), true);
  assert.equal(assistantDeclaresPendingWork("单轮工具调用步数已达上限，剩余检查尚未执行。"), true);
  assert.equal(assistantDeclaresPendingWork("下一轮我将立即校验回归报告。"), true);
  assert.equal(assistantDeclaresPendingWork("处理完成。下一步建议用户可以自行添加监控告警。"), false);
  assert.equal(shouldAutoContinueWithoutLlm(`@Mmmux ${configured}`, "本轮工具调用配额已用尽，请回复继续。", configured), true);
});

test("user automatically emits h2w_turn_ended for completed Gemini turns without re-firing history | Given startProviderTurnEndWatch extracted from wake.js | When mounted on existing history, switched across convKey, armed by wake or generation, and settled for 3 stable ticks with empty composer | Then history never fires, pending composer or Auto-off blocks emission, and completed Auto-on turn emits h2w_turn_ended once and refreshes HUD", async () => {
  const startFn = wakeSource.indexOf("function startProviderTurnEndWatch()");
  const endFn = wakeSource.indexOf("\n  // ---- Idle nudge:", startFn);
  assert.ok(startFn > 0 && endFn > startFn);

  let intervalCb = null;
  const sent = [];
  let hudRefreshes = 0;
  let convKey = "https://gemini.google.com/app/1111222233334444";
  let sessionId = "1111222233334444";
  let assistantText = "Old historical reply before mount.";
  let userText = "Old question";
  let generating = false;
  let stopState = "completed";
  let hasInput = false;
  let automationEnabled = true;

  const ctx = {
    providerTurnEndWatchStarted: false,
    providerTurnEndArmHook: null,
    registeredBrowserSessionRef: "bs_demo",
    document: { hidden: false, addEventListener() {} },
    Date,
    setInterval(fn) { intervalCb = fn; return 1; },
    clearInterval() {},
    runtimeAlive: () => true,
    isExperimentalSiteActive: () => true,
    isTurnInProgress: () => generating,
    isComposerGenerating: () => generating,
    lastMessageByRole: (role) => (role === "assistant" ? assistantText : userText),
    assistantSignature: (t) => `${String(t || "").length}:${String(t || "")}`,
    normText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    isSendButton: () => false,
    findSendButton: () => null,
    sendBg: async (msg) => { sent.push(msg); return { ok: true }; },
    refreshPageHud: async () => { hudRefreshes += 1; },
    ADAPTER: {
      getConversationKey: () => convKey,
      getSessionIdentity: () => sessionId,
      getInputEl: () => null,
      observeGenerationStopState: () => stopState,
      inputHasContent: () => hasInput,
    },
  };
  Object.defineProperty(ctx, "automationEnabled", { get: () => automationEnabled });
  vm.createContext(ctx);
  vm.runInContext(`${wakeSource.slice(startFn, endFn)}\nstartProviderTurnEndWatch();`, ctx);
  assert.equal(typeof intervalCb, "function");

  // 1. Existing history must never trigger on startup.
  for (let i = 0; i < 5; i += 1) intervalCb();
  assert.equal(sent.length, 0);

  // 2. Switching convKey while idle resets baseline without firing.
  convKey = "https://gemini.google.com/app/aaaabbbbccccdddd";
  sessionId = "aaaabbbbccccdddd";
  assistantText = "Existing reply in second conversation.";
  for (let i = 0; i < 4; i += 1) intervalCb();
  assert.equal(sent.length, 0);

  // 3. Arm via wake hook, stay in_progress while streaming, block when composer has draft.
  ctx.providerTurnEndArmHook();
  generating = true;
  intervalCb();
  generating = false;
  stopState = "in_progress";
  assistantText = "New reply still streaming";
  intervalCb();
  assert.equal(sent.length, 0);

  stopState = "completed";
  hasInput = true;
  assistantText = "New reply finished, please reply continue.";
  for (let i = 0; i < 4; i += 1) intervalCb();
  assert.equal(sent.length, 0);

  // 4. Empty composer requires 3 consecutive stable ticks.
  hasInput = false;
  userText = "@Mmmux 继续";
  intervalCb(); // tick 1
  intervalCb(); // tick 2
  assert.equal(sent.length, 0);
  intervalCb(); // tick 3 -> emits once
  await new Promise((resolve) => setImmediate(resolve));
  const turnEnded = sent.filter((m) => m.type === "h2w_turn_ended");
  assert.equal(turnEnded.length, 1);
  assert.equal(turnEnded[0].convKey, convKey);
  assert.equal(turnEnded[0].conversation_id, sessionId);
  assert.equal(turnEnded[0].session_ref, "bs_demo");
  assert.equal(turnEnded[0].userText, "@Mmmux 继续");
  assert.equal(turnEnded[0].assistantText, "New reply finished, please reply continue.");
  assert.ok(hudRefreshes >= 1);

  // 5. Auto-off suppresses emission while still advancing settled signature.
  automationEnabled = false;
  ctx.providerTurnEndArmHook();
  assistantText = "Reply when Auto is off.";
  for (let i = 0; i < 4; i += 1) intervalCb();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 1);
});

test("user coordinates Gemini turn-end Auto with running workspaces and unbound pending-work tabs | Given maybeIdleNudgeInner extracted from background.js | When workspace is working without pending work versus unbound Gemini with explicit pending work versus unbound non-pending tab | Then working workspace defers to agent_settled, unbound Gemini continues, and non-pending unbound returns unbound", async () => {
  const fnStart = backgroundSource.indexOf("async function maybeIdleNudgeInner(msg)");
  const fnEnd = backgroundSource.indexOf("\nfunction paceIntervalSec()", fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart);

  const judgedFps = new Map();
  const remembered = [];
  const continuedTargets = [];
  let bindingsByConv = {};

  const ctx = {
    Date,
    Number,
    String,
    Boolean,
    Object,
    Array,
    Math,
    Map,
    lastTurnEndedPayload: new Map(),
    lastJudgedAssistantFp: judgedFps,
    lastIdleNudgeAt: new Map(),
    queuedInsertActorAccountRef: () => ({ accountRef: "bra_demo", identityStatus: "verified" }),
    loadBindings: async () => bindingsByConv,
    bindingsForConv: (all, key) => (all[key] ? [all[key]] : []),
    filterBindingsForTabActor: (rows) => rows,
    bindingOwningAccountRef: (b) => b?.browser_account_ref || null,
    queuedInsertStateForConversation: async () => ({ count: 0 }),
    automationScopeForConversation: () => ({ enabled: true }),
    paceIntervalSec: () => 30,
    rememberConversationNudgeState: (map, key, val) => { map.set(key, val); },
    rememberIdleNudge: (_key, res) => { remembered.push(res); return res; },
    browserConversationInfoFromSupportedUrl: (url) => (
      String(url).includes("gemini.google.com") ? { site: "gemini" } : { site: "chatgpt" }
    ),
    assistantDeclaresPendingWork,
    runtimeSemanticCapabilities: async () => ({ chat_available: false }),
    requestOwnedTabSnapshot: async () => ({ generating: false, turnInProgress: false }),
    looksLikeSubstantiveReply: () => true,
    isIdleNudgeText,
    assistantNudgeFingerprint: (t) => `fp:${String(t).length}`,
    workingPaneMap: (b) => b?.working_panes || {},
    scheduleIdleNudgeRetry: () => {},
    clearIdleNudgeRetry: () => {},
    runGoalSupervisor: async () => ({ owned: false }),
    autoContinueWithoutLlm: async (_convKey, target) => {
      continuedTargets.push(target);
      return { nudged: true, reason: "fallback_continue" };
    },
    callLog: () => {},
  };
  vm.createContext(ctx);
  vm.runInContext(`${backgroundSource.slice(fnStart, fnEnd)}`, ctx);

  // 1. Bound working workspace without explicit pending work defers to agent_settled SSE.
  const gemConv = "https://gemini.google.com/app/1234567890abcdef";
  bindingsByConv = {
    [gemConv]: { convKey: gemConv, site: "gemini", status: "working", tabId: 10 },
  };
  const rWorking = await ctx.maybeIdleNudgeInner({
    convKey: gemConv,
    _senderTabId: 10,
    userText: "Run tests",
    assistantText: "I started the worker agent and am waiting for the result.",
  });
  assert.equal(rWorking.nudged, false);
  assert.equal(rWorking.reason, "workspace_working");
  assert.ok(judgedFps.get(gemConv));

  // 2. Unbound Gemini tab with explicit pending work builds a temporary target and continues.
  bindingsByConv = {};
  const rUnboundGemini = await ctx.maybeIdleNudgeInner({
    convKey: gemConv,
    _senderTabId: 11,
    userText: "Continue",
    assistantText: "单轮步数已用尽，请回复继续。",
  });
  assert.equal(rUnboundGemini.nudged, true);
  assert.equal(continuedTargets.length, 1);
  assert.equal(continuedTargets[0].tabId, 11);
  assert.equal(continuedTargets[0].site, "gemini");
  assert.equal(continuedTargets[0].browser_account_ref, "bra_demo");

  // 3. Unbound non-pending tab preserves reason="unbound".
  const rUnboundOther = await ctx.maybeIdleNudgeInner({
    convKey: "https://chatgpt.com/c/12345678-1234-1234-1234-1234567890ab",
    _senderTabId: 12,
    userText: "Hello",
    assistantText: "Everything is finished.",
  });
  assert.equal(rUnboundOther.nudged, false);
  assert.equal(rUnboundOther.reason, "unbound");
});

test("user auto-clicks persistent Always Allow on Gemini collapsible inline Mmmux permission cards and pauses Auto submit | Given Gemini inline collapsible cards (regular DOM and open shadowRoot), an unrelated Google Workspace card near mmmux chat text, and wake.js permission watcher / turn-progress helpers | When createPermissionClicker, isTurnInProgress, and syncAutomationPermissionWatch run | Then Mmmux cards click 始终允许 with full pointer/mouse sequence even before hydration, unrelated cards stay untouched, account mismatches still block, and pending cards keep isTurnInProgress true", async () => {
  const { ctx, doc, root, perm } = loadGeminiRuntime();
  const dispatched = [];
  const attachEvents = (btn) => {
    btn.dispatchEvent = (ev) => { dispatched.push(ev.type); return true; };
    btn.ownerDocument = doc;
    return btn;
  };
  const origPointer = globalThis.PointerEvent;
  const origMouse = globalThis.MouseEvent;
  class FakePointerEvent {
    constructor(type, init = {}) { this.type = type; Object.assign(this, init); }
  }
  class FakeMouseEvent {
    constructor(type, init = {}) { this.type = type; Object.assign(this, init); }
  }
  globalThis.PointerEvent = FakePointerEvent;
  globalThis.MouseEvent = FakeMouseEvent;
  ctx.PointerEvent = FakePointerEvent;
  ctx.MouseEvent = FakeMouseEvent;
  try {
    // 1. Exact screenshot DOM: outer Mmmux header + collapsible question button + inner subtitle & 3 buttons.
    const denyBtn = attachEvents(makeNode({ tag: "button", text: "不允许" }));
    const onceBtn = attachEvents(makeNode({ tag: "button", text: "允许一次" }));
    const alwaysBtn = attachEvents(makeNode({
      tag: "button",
      text: "始终允许",
      attrs: { "aria-label": "选择始终允许" },
    }));
    const innerActionArea = makeNode({
      tag: "div",
      children: [
        makeNode({ tag: "p", text: "选择允许 Gemini 在此应用上执行操作，无需再询问。" }),
        makeNode({ tag: "div", children: [denyBtn, onceBtn, alwaysBtn] }),
      ],
    });
    const collapsibleHeader = makeNode({
      tag: "button",
      attrs: { "aria-expanded": "false" },
      text: "要允许 Gemini 使用“mmmux prompt”吗？",
    });
    const outerCard = makeNode({
      tag: "div",
      children: [
        makeNode({ tag: "div", text: "Mmmux" }),
        collapsibleHeader,
        innerActionArea,
      ],
    });
    const earlierMessage = makeNode({ tag: "p", text: "Previous chat discussed mmmux setup." });
    const wsDeny = attachEvents(makeNode({ tag: "button", text: "不允许" }));
    const wsAlways = attachEvents(makeNode({ tag: "button", text: "始终允许" }));
    const wsCard = makeNode({
      tag: "div",
      children: [
        makeNode({ tag: "div", text: "Google Workspace" }),
        makeNode({ tag: "p", text: "选择允许 Gemini 在 Google Workspace 上执行操作。" }),
        makeNode({ tag: "div", children: [wsDeny, wsAlways] }),
      ],
    });
    const stream = makeNode({ tag: "div", children: [earlierMessage, wsCard, outerCard] });
    root.appendChild(stream);
    // Attach ownerDocument recursively for ancestor climbing.
    const setOwner = (n) => {
      n.ownerDocument = doc;
      for (const c of n.childNodes || []) if (c.nodeType === 1) setOwner(c);
    };
    setOwner(root);

    const clicker = perm.createPermissionClicker({ requireMmmuxCard: true });
    const hit = clicker.tryClick(root);
    assert.equal(hit.handled, true);
    assert.equal(hit.button, alwaysBtn);
    assert.equal(alwaysBtn.clickCount, 1);
    assert.equal(onceBtn.clickCount, 0);
    assert.equal(denyBtn.clickCount, 0);
    assert.equal(wsAlways.clickCount, 0);
    assert.deepEqual(dispatched, ["pointerdown", "mousedown", "pointerup", "mouseup"]);

    // 2. Open shadowRoot variant.
    const shadowHost = makeNode({ tag: "div" });
    const sDeny = attachEvents(makeNode({ tag: "button", text: "不允许" }));
    const sOnce = attachEvents(makeNode({ tag: "button", text: "允许一次" }));
    const sAlways = attachEvents(makeNode({ tag: "button", text: "始终允许" }));
    const sHeader = makeNode({ tag: "button", attrs: { "aria-expanded": "true" }, text: "要允许 Gemini 使用“mmmux prompt”吗？" });
    const sCard = makeNode({
      tag: "div",
      children: [
        sHeader,
        makeNode({ tag: "div", children: [makeNode({ tag: "p", text: "允许在此应用上执行操作" }), sDeny, sOnce, sAlways] }),
      ],
    });
    const shadowRoot = {
      nodeType: 11,
      host: shadowHost,
      childNodes: [sCard],
      querySelectorAll: (s) => sCard.querySelectorAll(s),
    };
    sCard.getRootNode = () => shadowRoot;
    sCard.parentElement = null;
    setOwner(sCard);
    shadowHost.shadowRoot = shadowRoot;
    const shadowOnlyRoot = makeNode({ tag: "body", children: [shadowHost] });
    const shadowHit = perm.createPermissionClicker({ requireMmmuxCard: true }).tryClick(shadowOnlyRoot);
    assert.equal(shadowHit.handled, true);
    assert.equal(shadowHit.button, sAlways);
    assert.equal(sAlways.clickCount, 1);
    assert.equal(sOnce.clickCount, 0);

    // 3. wake.js isTurnInProgress pauses Auto submit when a pending permission card exists.
    const turnStart = wakeSource.indexOf("  function hasPendingPermissionCard()");
    const turnEnd = wakeSource.indexOf("\n  // Keep aligned with binding-core.js", turnStart);
    assert.ok(turnStart > 0 && turnEnd > turnStart);
    let permTryCalls = 0;
    const turnCtx = {
      PERM: perm,
      ADAPTER: { name: "gemini" },
      document: {
        ...doc,
        childNodes: [shadowOnlyRoot],
        querySelectorAll: (s) => shadowOnlyRoot.querySelectorAll(s),
        body: shadowOnlyRoot,
      },
      permWatchOptions: { requireMmmuxCard: true },
      permClicker: perm.createPermissionClicker({ requireMmmuxCard: true }),
      permObs: {},
      permissionTryClick: () => { permTryCalls += 1; },
      isComposerGenerating: () => false,
      assistantToolsInProgress: () => false,
    };
    sAlways.clickCount = 0;
    vm.createContext(turnCtx);
    vm.runInContext(wakeSource.slice(turnStart, turnEnd), turnCtx);
    assert.equal(turnCtx.isTurnInProgress(), true);
    assert.equal(permTryCalls, 1);

    // 4. syncAutomationPermissionWatch & permissionTryClick work on unbound/unhydrated Gemini
    // while still blocking clicks when an already-hydrated account mismatches.
    const permBlockStart = wakeSource.indexOf("  const PERM = window.__H2W_PERMISSION__;");
    const permBlockEnd = wakeSource.indexOf("\n  // ---- Perform one wake-up ----", permBlockStart);
    assert.ok(permBlockStart > 0 && permBlockEnd > permBlockStart);
    const makeWakePermHarness = ({ registeredAccount, liveAccount }) => {
      const targetDeny = attachEvents(makeNode({ tag: "button", text: "不允许" }));
      const targetAlways = attachEvents(makeNode({ tag: "button", text: "始终允许" }));
      const targetCard = makeNode({
        tag: "div",
        children: [
          makeNode({ tag: "div", text: "Mmmux" }),
          makeNode({ tag: "p", text: "允许 Gemini 使用工具？" }),
          makeNode({ tag: "div", children: [targetDeny, targetAlways] }),
        ],
      });
      const body = makeNode({ tag: "body", children: [targetCard] });
      const harnessDoc = { hidden: false, body, documentElement: body, querySelectorAll: (s) => body.querySelectorAll(s) };
      const setHarnessOwner = (n) => { n.ownerDocument = harnessDoc; for (const c of n.childNodes || []) if (c.nodeType === 1) setHarnessOwner(c); };
      setHarnessOwner(body);
      const harness = {
        window: { __H2W_PERMISSION__: perm },
        document: harnessDoc,
        MutationObserver: class { observe() {} disconnect() {} },
        BROWSER_PERFORMANCE: null,
        uiPressure: null,
        runtimeAlive: () => true,
        isExperimentalSiteActive: () => true,
        registeredConversationBound: false,
        registeredAccountNativeIdentity: registeredAccount,
        registeredBrowserSessionRef: null,
        registeredBrowserGeneration: null,
        activeActuationGuard: () => null,
        verifyActiveActuationGuard: async () => ({ ok: true }),
        resetRegistrationOnAccountSwitch: () => {},
        ADAPTER: {
          name: "gemini",
          getConversationKey: () => "https://gemini.google.com/app/1234567890abcdef",
          getAccountObservation: async () => ({ nativeIdentity: liveAccount }),
        },
        console: { log() {} },
        Date,
        Number,
        Boolean,
        setTimeout,
        clearTimeout,
      };
      vm.createContext(harness);
      vm.runInContext(`${wakeSource.slice(permBlockStart, permBlockEnd)}\nglobalThis.__p = { syncAutomationPermissionWatch };`, harness);
      return { harness, targetAlways };
    };

    const unhydrated = makeWakePermHarness({ registeredAccount: null, liveAccount: null });
    unhydrated.harness.__p.syncAutomationPermissionWatch();
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
    assert.equal(unhydrated.targetAlways.clickCount, 1);

    const mismatched = makeWakePermHarness({ registeredAccount: "acct-A", liveAccount: "acct-B" });
    mismatched.harness.__p.syncAutomationPermissionWatch();
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
    assert.equal(mismatched.targetAlways.clickCount, 0);
  } finally {
    globalThis.PointerEvent = origPointer;
    globalThis.MouseEvent = origMouse;
  }
});

test("user sees crisp 1px Porcelain card borders without flickering left inset stripes on hover | Given extension/control-center.css | When checking bound, needs-input, blocked, and pinned selectors | Then none use inset 3px 0 0 shadows while retaining clean 1px borders and soft state fills", () => {
  const ccCss = readFileSync(new URL("../extension/control-center.css", import.meta.url), "utf8");
  assert.doesNotMatch(ccCss, /box-shadow:\s*inset\s+3px\s+0\s+0/);
  assert.match(ccCss, /\.workspace\.context-bound\s*\{\s*border-color:\s*var\(--primary\);\s*\}/);
  assert.match(ccCss, /\.workspace\.needs-input\s*\{\s*border-color:\s*var\(--blocked\);\s*\}/);
  assert.match(ccCss, /\.pane\.pane-blocked\s*\{\s*background:\s*var\(--blocked-soft\);\s*\}/);
  assert.match(ccCss, /\.pane\.pane-blocked:hover\s*\{\s*background:\s*var\(--blocked-soft\);\s*\}/);
  assert.match(ccCss, /\.pane\.pinned\s*\{\s*background:\s*var\(--working-soft\);\s*\}/);
  assert.match(ccCss, /\.pane\.pinned:hover\s*\{\s*background:\s*var\(--working-soft\);\s*\}/);
});

test("user detects aborted Gemini turn shell purely from structural incompleteness regardless of text | Given classifyTurnActivityAnomaly | When evaluating arbitrary gibberish XYZ-999 with shellIncomplete true versus false | Then only shellIncomplete true triggers aborted_shell safe_retry", () => {
  const aborted = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "Check status",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    deltaMcpCalls: 0,
    deltaMutationCalls: 0,
    bootIdChanged: false,
    hasPendingPermission: false,
    wakeTriggered: false,
  });
  assert.equal(aborted.anomalous, true);
  assert.equal(aborted.kind, "aborted_shell");
  assert.equal(aborted.retryMode, "safe_retry");

  const normalSameText = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "Check status",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: false, hasFooter: true, hasCopyAction: true },
    deltaMcpCalls: 1,
    deltaMutationCalls: 0,
    bootIdChanged: false,
    hasPendingPermission: false,
    wakeTriggered: false,
  });
  assert.equal(normalSameText.anomalous, false);
});

test("user splits zero-activity collapse and mutation reconcile_first retry modes from real MCP deltas | Given classifyTurnActivityAnomaly | When deltaMcpCalls is 0 vs 1, deltaMutationCalls is 1 on aborted shell, or permission card is pending | Then zero activity collapses safely, active MCP stays normal, mutations choose reconcile_first, and pending permission never triggers", () => {
  const collapsed = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "@Mmmux run tests and inspect repo",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: false, hasFooter: true, hasCopyAction: true, hasToolCard: false },
    deltaMcpCalls: 0,
    deltaMutationCalls: 0,
    bootIdChanged: false,
    hasPendingPermission: false,
    wakeTriggered: true,
  });
  assert.equal(collapsed.anomalous, true);
  assert.equal(collapsed.kind, "zero_activity_collapse");
  assert.equal(collapsed.retryMode, "safe_retry");

  const withMcpCall = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "@Mmmux run tests and inspect repo",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: false, hasFooter: true, hasCopyAction: true, hasToolCard: false },
    deltaMcpCalls: 1,
    deltaMutationCalls: 0,
    bootIdChanged: false,
    hasPendingPermission: false,
    wakeTriggered: true,
  });
  assert.equal(withMcpCall.anomalous, false);

  const mutatedAbort = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "Apply edit",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    deltaMcpCalls: 2,
    deltaMutationCalls: 1,
    bootIdChanged: false,
    hasPendingPermission: false,
    wakeTriggered: false,
  });
  assert.equal(mutatedAbort.anomalous, true);
  assert.equal(mutatedAbort.kind, "aborted_shell");
  assert.equal(mutatedAbort.retryMode, "reconcile_first");

  const pendingPerm = classifyTurnActivityAnomaly({
    site: "gemini",
    userText: "Apply edit",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    deltaMcpCalls: 0,
    deltaMutationCalls: 0,
    bootIdChanged: false,
    hasPendingPermission: true,
    wakeTriggered: false,
  });
  assert.equal(pendingPerm.anomalous, false);
});

test("user enforces bounded 2-retry backoff and exhaustion reset in maybeIdleNudgeInner | Given maybeIdleNudgeInner with anomaly retry state | When aborted_shell repeats 3 times then a normal completed turn settles | Then retries schedule 4000ms then 10000ms with safe_retry/reconcile_first, third attempt stops with anomaly_retry_exhausted, and normal turn resets count", async () => {
  const fnStart = backgroundSource.indexOf("async function maybeIdleNudgeInner(msg)");
  const fnEnd = backgroundSource.indexOf("\nfunction paceIntervalSec()", fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart);

  const scheduled = [];
  const badges = [];
  const retryMap = new Map();
  let mcpLive = { ok: true, boot_id: "boot_1", mcp_call_seq: 1, mcp_mutation_seq: 0 };

  const ctx = {
    Date,
    Number,
    String,
    Boolean,
    Object,
    Array,
    Math,
    Map,
    MAX_ANOMALY_RETRIES_PER_GOAL: 2,
    ANOMALY_RETRY_DELAYS_MS: [4000, 10000],
    anomalyRetryStateByConv: retryMap,
    clearAnomalyRetryTimer: (k) => { const p = retryMap.get(k); if (p) p.timerId = null; },
    resetAnomalyRetryState: (k) => { retryMap.delete(k); },
    anomalyRetryPrompt: (mode) => (mode === "reconcile_first" ? "RECONCILE_PROMPT" : "SAFE_PROMPT"),
    fetchLocalMcpActivity: async () => mcpLive,
    classifyTurnActivityAnomaly,
    setActionBadge: (text) => { badges.push(text); },
    setTimeout: (_fn, ms) => { scheduled.push(ms); return scheduled.length; },
    routeWake: async () => ({ ok: true }),
    lastTurnEndedPayload: new Map(),
    lastJudgedAssistantFp: new Map(),
    lastIdleNudgeAt: new Map(),
    queuedInsertActorAccountRef: () => ({ accountRef: "bra_1", identityStatus: "verified" }),
    loadBindings: async () => ({}),
    bindingsForConv: () => [],
    filterBindingsForTabActor: (rows) => rows,
    bindingOwningAccountRef: () => null,
    queuedInsertStateForConversation: async () => ({ count: 0 }),
    automationScopeForConversation: () => ({ enabled: true }),
    paceIntervalSec: () => 30,
    rememberConversationNudgeState: (map, k, v) => { map.set(k, v); },
    rememberIdleNudge: (_k, r) => r,
    browserConversationInfoFromSupportedUrl: () => ({ site: "gemini" }),
    assistantDeclaresPendingWork,
    runtimeSemanticCapabilities: async () => ({ chat_available: false }),
    requestOwnedTabSnapshot: async () => ({ generating: false, turnInProgress: false }),
    looksLikeSubstantiveReply: () => true,
    isIdleNudgeText,
    assistantNudgeFingerprint: (t) => `fp:${String(t).length}`,
    workingPaneMap: () => ({}),
    scheduleIdleNudgeRetry: () => {},
    clearIdleNudgeRetry: () => {},
    runGoalSupervisor: async () => ({ owned: false }),
    autoContinueWithoutLlm: async () => ({ nudged: false, reason: "fallback_complete" }),
    callLog: () => {},
  };
  vm.createContext(ctx);
  vm.runInContext(backgroundSource.slice(fnStart, fnEnd), ctx);

  const convKey = "https://gemini.google.com/app/9988776655443322";
  const r1 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 21,
    submittedAt: Date.now(),
    userText: "Run check",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    turnStartMcpSeq: 1,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(r1.reason, "anomaly_retry_scheduled");
  assert.equal(r1.attempt, 1);
  assert.equal(r1.delay_ms, 4000);
  assert.equal(r1.retry_mode, "safe_retry");
  assert.equal(r1.send, "SAFE_PROMPT");

  mcpLive = { ok: true, boot_id: "boot_1", mcp_call_seq: 3, mcp_mutation_seq: 1 };
  const r2 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 21,
    submittedAt: Date.now(),
    userText: "Run check",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    turnStartMcpSeq: 1,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(r2.reason, "anomaly_retry_scheduled");
  assert.equal(r2.attempt, 2);
  assert.equal(r2.delay_ms, 10000);
  assert.equal(r2.retry_mode, "reconcile_first");
  assert.equal(r2.send, "RECONCILE_PROMPT");

  const r3 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 21,
    submittedAt: Date.now(),
    userText: "Run check",
    assistantText: "XYZ-999",
    turnStructure: { shellIncomplete: true, hasFooter: false, hasCopyAction: false },
    turnStartMcpSeq: 3,
    turnStartMutationSeq: 1,
    turnStartBootId: "boot_1",
  });
  assert.equal(r3.nudged, false);
  assert.equal(r3.reason, "anomaly_retry_exhausted");
  assert.deepEqual(badges, ["!"]);
  assert.deepEqual(scheduled, [4000, 10000]);

  // Normal completed turn clears retry count for subsequent goals.
  ctx.loadBindings = async () => ({ [convKey]: { convKey, site: "gemini", status: "idle", tabId: 21 } });
  ctx.bindingsForConv = (all, k) => (all[k] ? [all[k]] : []);
  const rNormal = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 21,
    userText: "Summarize",
    assistantText: "Here is a complete normal response with plenty of substantive detail for the user.",
    turnStructure: { shellIncomplete: false, hasFooter: true, hasCopyAction: true },
    turnStartMcpSeq: 3,
    turnStartMutationSeq: 1,
    turnStartBootId: "boot_1",
  });
  assert.equal(rNormal.reason, "fallback_complete");
  assert.equal(retryMap.has(convKey), false);
});

test("user emits h2w_turn_ended for incomplete Gemini shell after 4 ticks using turnId keys and pauses on pending permission | Given startProviderTurnEndWatch | When two aborted turns share identical text with distinct turnIds and a permission card appears | Then pending permission suppresses emission while distinct turnIds each emit after 4 ticks with MCP baseline", async () => {
  const startFn = wakeSource.indexOf("function startProviderTurnEndWatch()");
  const endFn = wakeSource.indexOf("\n  // ---- Idle nudge:", startFn);
  assert.ok(startFn > 0 && endFn > startFn);

  let intervalCb = null;
  const sent = [];
  let turnId = "turn-0";
  let assistantText = "XYZ-999";
  let pendingPermission = false;
  let shellIncomplete = true;
  let mcpSeq = 5;

  const ctx = {
    providerTurnEndWatchStarted: false,
    providerTurnEndArmHook: null,
    registeredBrowserSessionRef: "bs_ab",
    document: { hidden: false, addEventListener() {} },
    Date,
    Promise,
    setInterval(fn) { intervalCb = fn; return 1; },
    clearInterval() {},
    runtimeAlive: () => true,
    isExperimentalSiteActive: () => true,
    isTurnInProgress: () => false,
    isComposerGenerating: () => false,
    hasPendingPermissionCard: () => pendingPermission,
    lastMessageByRole: (role) => (role === "assistant" ? assistantText : "Do task"),
    assistantSignature: (t) => `${String(t || "").length}:${String(t || "")}`,
    normText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    isSendButton: () => false,
    findSendButton: () => null,
    sendBg: async (msg) => {
      sent.push(msg);
      if (msg.type === "h2w_mcp_activity") {
        return { ok: true, boot_id: "boot_1", mcp_call_seq: mcpSeq, mcp_mutation_seq: 0 };
      }
      return { ok: true };
    },
    refreshPageHud: async () => {},
    ADAPTER: {
      name: "gemini",
      getConversationKey: () => "https://gemini.google.com/app/aborted1234567890",
      getSessionIdentity: () => "aborted1234567890",
      getInputEl: () => null,
      observeGenerationStopState: () => "in_progress",
      inspectLatestTurnStructure: () => ({
        turnId,
        hasResponseContainer: true,
        hasFooter: !shellIncomplete,
        hasCopyAction: !shellIncomplete,
        shellIncomplete,
      }),
      inputHasContent: () => false,
    },
    automationEnabled: true,
  };
  vm.createContext(ctx);
  vm.runInContext(`${wakeSource.slice(startFn, endFn)}\nstartProviderTurnEndWatch();`, ctx);

  // Turn 1 with pending permission must not emit on aborted-shell path.
  turnId = "turn-1";
  pendingPermission = true;
  ctx.providerTurnEndArmHook();
  await new Promise((resolve) => setImmediate(resolve));
  for (let i = 0; i < 6; i += 1) intervalCb();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 0);

  // Clearing permission requires 4 consecutive ticks to emit.
  pendingPermission = false;
  intervalCb();
  intervalCb();
  intervalCb();
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 0);
  intervalCb();
  await new Promise((resolve) => setImmediate(resolve));

  // Turn 2 with identical assistantText ("XYZ-999") but new turnId emits again.
  turnId = "turn-2";
  mcpSeq = 8;
  ctx.providerTurnEndArmHook();
  await new Promise((resolve) => setImmediate(resolve));
  for (let i = 0; i < 4; i += 1) intervalCb();
  await new Promise((resolve) => setImmediate(resolve));

  const emitted = sent.filter((m) => m.type === "h2w_turn_ended");
  assert.equal(emitted.length, 2);
  assert.equal(emitted[0].turnStructure.shellIncomplete, true);
  assert.equal(emitted[0].turnStartMcpSeq, 5);
  assert.equal(emitted[0].wakeTriggered, true);
  assert.equal(emitted[1].turnStructure.turnId, "turn-2");
  assert.equal(emitted[1].turnStartMcpSeq, 8);
});

test("user sees accurate structural turn metrics without counting user-query as model reply | Given Gemini inspectLatestTurnStructure | When a conversation turn has no model-response versus a multi-block model-response with code/tool elements and chip or raw mention | Then missing model-response reports hasModelResponse false and zero response metrics while user and assistant block counts stay exact", () => {
  const { root, adapter } = loadGeminiRuntime();

  // 1. Turn with only <user-query> (raw @Mmmux mention + <pre> inside user prompt) and NO <model-response>.
  const userQueryRaw = makeNode({
    tag: "user-query",
    children: [
      makeNode({ tag: "div", attrs: { class: "query-text" }, text: "Check build status @Mmmux" }),
      makeNode({ tag: "pre", text: "echo user-code" }),
    ],
  });
  const turnEmpty = makeNode({
    tag: "div",
    attrs: { class: "conversation-container", id: "turn-empty-1" },
    children: [userQueryRaw],
  });
  root.appendChild(turnEmpty);

  const emptyStruct = adapter.inspectLatestTurnStructure();
  assert.equal(emptyStruct.hasResponseContainer, true);
  assert.equal(emptyStruct.hasModelResponse, false);
  assert.equal(emptyStruct.responseCharCount, 0);
  assert.equal(emptyStruct.assistantBlockCount, 0);
  assert.equal(emptyStruct.hasCodeBlock, false);
  assert.equal(emptyStruct.hasStructuredList, false);
  assert.equal(emptyStruct.hasToolCard, false);
  assert.equal(emptyStruct.userHasAppChip, false);
  assert.equal(emptyStruct.userHasRawConnectorMention, true);
  assert.ok(emptyStruct.userCharCount > 0);

  // 2. Turn with verified app chip in user-query and multi-block model-response (nested p inside blockquote must count once).
  const chip = makeNode({
    tag: "span",
    attrs: { "data-inline-selection-pill": "", "data-keyword": "mmmux" },
    text: "@Mmmux",
  });
  const userQueryChip = makeNode({
    tag: "user-query",
    children: [
      chip,
      makeNode({ tag: "div", attrs: { class: "query-text" }, text: "Inspect repo state now" }),
    ],
  });
  const mr = makeNode({
    tag: "model-response",
    children: [
      makeNode({
        tag: "message-content",
        children: [
          makeNode({ tag: "p", text: "First summary paragraph." }),
          makeNode({
            tag: "blockquote",
            children: [makeNode({ tag: "p", text: "Quoted nested line." })],
          }),
          makeNode({ tag: "ul", children: [makeNode({ tag: "li", text: "item one" })] }),
        ],
      }),
      makeNode({ tag: "div", attrs: { class: "response-footer complete" } }),
    ],
  });
  const turnMulti = makeNode({
    tag: "div",
    attrs: { class: "conversation-container", id: "turn-multi-2" },
    children: [userQueryChip, mr],
  });
  root.appendChild(turnMulti);

  const multiStruct = adapter.inspectLatestTurnStructure();
  assert.equal(multiStruct.hasModelResponse, true);
  assert.ok(multiStruct.responseCharCount > 0);
  assert.equal(multiStruct.assistantBlockCount, 3);
  assert.equal(multiStruct.hasStructuredList, true);
  assert.equal(multiStruct.userHasAppChip, true);
  assert.equal(multiStruct.userHasRawConnectorMention, false);
});

test("user captures empty-response turns automatically from idle MCP baseline without a Send click | Given startProviderTurnEndWatch mounted on an idle turn | When turnId advances via native suggestion click and the tab goes hidden with no model-response | Then it auto-arms preserving the idle baseline and emits emptyResponse after 6 stable ticks", async () => {
  const startFn = wakeSource.indexOf("function startProviderTurnEndWatch()");
  const endFn = wakeSource.indexOf("\n  // ---- Idle nudge:", startFn);
  assert.ok(startFn > 0 && endFn > startFn);

  let intervalCb = null;
  const sent = [];
  const doc = { hidden: false, addEventListener() {} };
  let turnId = "turn-base";
  let hasModelResponse = true;
  let responseCharCount = 40;
  let assistantText = "Previous completed reply.";
  let mcpSeq = 12;

  const ctx = {
    providerTurnEndWatchStarted: false,
    providerTurnEndArmHook: null,
    registeredBrowserSessionRef: "bs_empty",
    document: doc,
    Date,
    Promise,
    setInterval(fn) { intervalCb = fn; return 1; },
    clearInterval() {},
    runtimeAlive: () => true,
    isExperimentalSiteActive: () => true,
    isTurnInProgress: () => false,
    isComposerGenerating: () => false,
    hasPendingPermissionCard: () => false,
    lastMessageByRole: (role) => (role === "assistant" ? assistantText : "Run check @Mmmux"),
    assistantSignature: (t) => `${String(t || "").length}:${String(t || "")}`,
    normText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    isSendButton: () => false,
    findSendButton: () => null,
    sendBg: async (msg) => {
      sent.push(msg);
      if (msg.type === "h2w_mcp_activity") {
        return { ok: true, boot_id: "boot_v19", mcp_call_seq: mcpSeq, mcp_mutation_seq: 0 };
      }
      return { ok: true };
    },
    refreshPageHud: async () => {},
    ADAPTER: {
      name: "gemini",
      getConversationKey: () => "https://gemini.google.com/app/emptyturn12345678",
      getSessionIdentity: () => "emptyturn12345678",
      getInputEl: () => null,
      observeGenerationStopState: () => "in_progress",
      inspectLatestTurnStructure: () => ({
        turnId,
        hasResponseContainer: true,
        hasModelResponse,
        composerGenerating: false,
        responseCharCount,
        shellIncomplete: false,
      }),
      inputHasContent: () => false,
    },
    automationEnabled: true,
  };
  vm.createContext(ctx);
  vm.runInContext(`${wakeSource.slice(startFn, endFn)}\nstartProviderTurnEndWatch();`, ctx);

  // Let initial idle MCP baseline fetch resolve.
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sent.filter((m) => m.type === "h2w_mcp_activity").length, 1);

  // Simulate FollowUp chip creating a new turn with zero model-response while MCP already bumped to 15.
  turnId = "turn-empty-new";
  hasModelResponse = false;
  responseCharCount = 0;
  assistantText = "";
  mcpSeq = 15;

  intervalCb(); // tick 1: auto-arms preserving idle baseline (mcpSeq 12)
  doc.hidden = true; // background tab must still settle an armed turn
  for (let i = 0; i < 4; i += 1) intervalCb(); // ticks 2..5
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 0);

  intervalCb(); // tick 6 -> emits once
  await new Promise((resolve) => setImmediate(resolve));
  const emitted = sent.filter((m) => m.type === "h2w_turn_ended");
  assert.equal(emitted.length, 1);
  assert.equal(emitted[0].emptyResponse, true);
  assert.equal(emitted[0].assistantText, "");
  assert.equal(emitted[0].turnStartMcpSeq, 12);
  assert.equal(emitted[0].turnStructure.hasModelResponse, false);
  assert.equal(emitted[0].turnStructure.turnId, "turn-empty-new");
});

test("user resends clean stripped prompts with Mmmux directly on zero-activity collapse or empty response and stops after 2 retries | Given maybeIdleNudgeInner and routeWakeAttempt | When arbitrary short reply XYZ-000 or emptyResponse repeats under zero MCP activity vs after mutation | Then safe_retry strips bare mentions and dispatches without workspace roster, stops at anomaly_retry_exhausted on attempt 3, and mutation uses reconcile_first", async () => {
  assert.equal(extractCleanResendUserPrompt("@Mmmux Check status @Mmmux"), "Check status");
  assert.equal(extractCleanResendUserPrompt("Continue task, @herdr。"), "Continue task");
  assert.equal(extractCleanResendUserPrompt("contact user@mmmux please"), "contact user@mmmux please");

  const fnStart = backgroundSource.indexOf("async function maybeIdleNudgeInner(msg)");
  const fnEnd = backgroundSource.indexOf("\nfunction paceIntervalSec()", fnStart);
  const routeStart = backgroundSource.indexOf("async function routeWakeAttempt(");
  const routeEnd = backgroundSource.indexOf("\nasync function deliverWakeToTab(", routeStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart && routeStart > 0 && routeEnd > routeStart);

  const delivered = [];
  const timers = [];
  const badges = [];
  const retryMap = new Map();
  let mcpLive = { ok: true, boot_id: "boot_1", mcp_call_seq: 4, mcp_mutation_seq: 0 };
  const convKey = "https://gemini.google.com/app/collapse123456789";

  const ctx = {
    Date,
    Number,
    String,
    Boolean,
    Object,
    Array,
    Math,
    Map,
    MAX_ANOMALY_RETRIES_PER_GOAL: 2,
    ANOMALY_RETRY_DELAYS_MS: [4000, 10000],
    anomalyRetryStateByConv: retryMap,
    clearAnomalyRetryTimer: (k) => { const p = retryMap.get(k); if (p) p.timerId = null; },
    resetAnomalyRetryState: (k) => { retryMap.delete(k); },
    anomalyRetryPrompt: (mode) => (mode === "reconcile_first" ? "RECONCILE_PROMPT" : "SAFE_PROMPT"),
    fetchLocalMcpActivity: async () => mcpLive,
    classifyTurnActivityAnomaly,
    extractCleanResendUserPrompt,
    setActionBadge: (text) => { badges.push(text); },
    setTimeout: (fn, ms) => { const id = timers.length + 1; timers.push({ id, fn, ms }); return id; },
    routeWake: async (b, extra, template) => ctx.routeWakeAttempt(b, extra, template),
    automationEnabledForBinding: () => true,
    automationRuntimeGate: async () => ({ ok: true }),
    loadHandoffTransfers: async () => ({}),
    activeTransferFromSource: () => null,
    bindingDeliveryConvKey: (b) => b?.convKey || "",
    bindingOwningAccountRef: (b) => b?.browser_account_ref || null,
    bindingRequiredApps: () => [],
    CFG: {},
    defaultWakeTemplate: () => "DEFAULT",
    deliverWakeToTab: async (b, payload) => { delivered.push({ b, payload }); return { ok: true }; },
    lastTurnEndedPayload: new Map(),
    lastJudgedAssistantFp: new Map(),
    lastIdleNudgeAt: new Map(),
    queuedInsertActorAccountRef: () => ({ accountRef: "bra_1", identityStatus: "verified" }),
    loadBindings: async () => ({ [convKey]: { convKey, site: "gemini", status: "idle", tabId: 33, workspace: "ws_1" } }),
    bindingsForConv: (all, k) => (all[k] ? [all[k]] : []),
    filterBindingsForTabActor: (rows) => rows,
    queuedInsertStateForConversation: async () => ({ count: 0 }),
    automationScopeForConversation: () => ({ enabled: true }),
    paceIntervalSec: () => 30,
    rememberConversationNudgeState: (map, k, v) => { map.set(k, v); },
    rememberIdleNudge: (_k, r) => r,
    browserConversationInfoFromSupportedUrl: () => ({ site: "gemini" }),
    assistantDeclaresPendingWork,
    runtimeSemanticCapabilities: async () => ({ chat_available: false }),
    requestOwnedTabSnapshot: async () => ({ generating: false, turnInProgress: false, inputHasContent: false }),
    looksLikeSubstantiveReply: () => true,
    isIdleNudgeText,
    assistantNudgeFingerprint: (t) => `fp:${String(t)}`,
    workingPaneMap: () => ({}),
    scheduleIdleNudgeRetry: () => {},
    clearIdleNudgeRetry: () => {},
    runGoalSupervisor: async () => ({ owned: false }),
    autoContinueWithoutLlm: async () => ({ nudged: false, reason: "fallback_complete" }),
    callLog: () => {},
  };
  vm.createContext(ctx);
  vm.runInContext(`${backgroundSource.slice(fnStart, fnEnd)}\n${backgroundSource.slice(routeStart, routeEnd)}`, ctx);

  // 1. Zero-activity collapsed gibberish reply "XYZ-000" triggers clean direct resend with @Mmmux.
  const r1 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 33,
    submittedAt: Date.now(),
    userText: "@Mmmux Verify current pane @Mmmux",
    assistantText: "XYZ-000",
    turnStructure: {
      hasResponseContainer: true,
      hasModelResponse: true,
      responseCharCount: 7,
      assistantBlockCount: 1,
      userCharCount: 33,
      userHasRawConnectorMention: true,
      hasToolCard: false,
    },
    turnStartMcpSeq: 4,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(r1.reason, "anomaly_retry_scheduled");
  assert.equal(r1.cause, "zero_activity_collapse");
  assert.equal(r1.retry_mode, "safe_retry");
  assert.equal(r1.send, "Verify current pane");

  // Run scheduled timer and confirm clean direct payload (no roster, optionalApps: ["mmmux"]).
  timers[0].fn();
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(delivered.length, 1);
  assert.equal(delivered[0].payload.data.template, "Verify current pane");
  assert.equal(delivered[0].payload.data.llmNudge, false);
  assert.equal(delivered[0].payload.data.allowAnomalyResend, true);
  assert.deepEqual([...delivered[0].payload.data.optionalApps], ["mmmux"]);
  assert.equal(delivered[0].payload.data.template.includes("pane roster"), false);

  // 2. Identical collapsed text "XYZ-000" still allows retry 2 (not blocked by same_assistant).
  const r2 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 33,
    submittedAt: Date.now(),
    userText: "@Mmmux Verify current pane @Mmmux",
    assistantText: "XYZ-000",
    turnStructure: {
      hasResponseContainer: true,
      hasModelResponse: true,
      responseCharCount: 7,
      assistantBlockCount: 1,
      userHasRawConnectorMention: true,
      hasToolCard: false,
    },
    turnStartMcpSeq: 4,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(r2.reason, "anomaly_retry_scheduled");
  assert.equal(r2.attempt, 2);
  assert.equal(r2.delay_ms, 10000);

  // 3. Third failure hits anomaly_retry_exhausted.
  const r3 = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 33,
    submittedAt: Date.now(),
    userText: "@Mmmux Verify current pane @Mmmux",
    assistantText: "XYZ-000",
    turnStructure: {
      hasResponseContainer: true,
      hasModelResponse: true,
      responseCharCount: 7,
      assistantBlockCount: 1,
      userHasRawConnectorMention: true,
      hasToolCard: false,
    },
    turnStartMcpSeq: 4,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(r3.reason, "anomaly_retry_exhausted");
  assert.deepEqual(badges, ["!"]);

  // 4. Reset state and verify empty_response with local mutation uses reconcile_first prompt.
  retryMap.delete(convKey);
  mcpLive = { ok: true, boot_id: "boot_1", mcp_call_seq: 6, mcp_mutation_seq: 1 };
  const rEmptyMut = await ctx.maybeIdleNudgeInner({
    convKey,
    _senderTabId: 33,
    userText: "@Mmmux Apply patch",
    assistantText: "",
    emptyResponse: true,
    turnStructure: {
      turnId: "t-empty-mut",
      hasResponseContainer: true,
      hasModelResponse: false,
      composerGenerating: false,
      responseCharCount: 0,
    },
    turnStartMcpSeq: 4,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });
  assert.equal(rEmptyMut.reason, "anomaly_retry_scheduled");
  assert.equal(rEmptyMut.cause, "empty_response");
  assert.equal(rEmptyMut.retry_mode, "reconcile_first");
  assert.equal(rEmptyMut.send, "RECONCILE_PROMPT");
});

test("user settles quiescent partial-signal Gemini turns with an auto-mounted Mmmux pill while protecting real drafts | Given startProviderTurnEndWatch and h2w_snapshot_turn | When hasActionBar is true with hasCompleteFooter false and composer contains only an Mmmux chip versus user draft text | Then pill-only turns emit h2w_turn_ended after 3 ticks and user drafts suppress emission", async () => {
  const startFn = wakeSource.indexOf("function startProviderTurnEndWatch()");
  const endFn = wakeSource.indexOf("\n  // ---- Idle nudge:", startFn);
  assert.ok(startFn > 0 && endFn > startFn);

  let intervalCb = null;
  const sent = [];
  let turnId = "turn-deadzone-0";
  let assistantText = "Initial complete reply.";
  let composerTextWithoutPills = "";
  let selectedApps = ["mmmux"];

  const ctx = {
    providerTurnEndWatchStarted: false,
    providerTurnEndArmHook: null,
    registeredBrowserSessionRef: "bs_dz",
    document: { hidden: false, addEventListener() {} },
    Date,
    Promise,
    setInterval(fn) { intervalCb = fn; return 1; },
    clearInterval() {},
    runtimeAlive: () => true,
    isExperimentalSiteActive: () => true,
    isTurnInProgress: () => false,
    isComposerGenerating: () => false,
    hasPendingPermissionCard: () => false,
    lastMessageByRole: (role) => (role === "assistant" ? assistantText : "Check status @Mmmux"),
    assistantSignature: (t) => `${String(t || "").length}:${String(t || "")}`,
    normText: (t) => String(t || "").replace(/\s+/g, " ").trim(),
    isSendButton: () => false,
    findSendButton: () => null,
    sendBg: async (msg) => {
      sent.push(msg);
      if (msg.type === "h2w_mcp_activity") {
        return { ok: true, boot_id: "boot_v20", mcp_call_seq: 9, mcp_mutation_seq: 0 };
      }
      return { ok: true };
    },
    refreshPageHud: async () => {},
    ADAPTER: {
      name: "gemini",
      getConversationKey: () => "https://gemini.google.com/app/deadzone12345678",
      getSessionIdentity: () => "deadzone12345678",
      getInputEl: () => null,
      observeGenerationStopState: () => "in_progress",
      inspectLatestTurnStructure: () => ({
        turnId,
        hasResponseContainer: true,
        hasModelResponse: true,
        hasCompleteFooter: false,
        hasActionBar: true,
        hasCopyAction: true,
        composerGenerating: false,
        shellIncomplete: false,
        responseCharCount: assistantText.length,
        assistantBlockCount: 1,
      }),
      // Auto-mounted @Mmmux chip makes inputHasContent() true while stripped text is empty.
      inputHasContent: () => true,
      getSelectedComposerApps: () => selectedApps,
      getComposerTextWithoutAppPills: () => composerTextWithoutPills,
    },
    automationEnabled: true,
  };
  vm.createContext(ctx);
  vm.runInContext(`${wakeSource.slice(startFn, endFn)}\nstartProviderTurnEndWatch();`, ctx);
  await new Promise((resolve) => setImmediate(resolve));

  // 1. Partial-signal turn (hasActionBar=true, hasCompleteFooter=false, stopState=in_progress)
  //    with a real user draft beside the chip must stay suppressed.
  turnId = "turn-deadzone-1";
  assistantText = "XYZ-111";
  composerTextWithoutPills = "draft";
  for (let i = 0; i < 4; i += 1) intervalCb();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 0);

  // 2. Clearing user draft while leaving only the @Mmmux pill settles after 3 stable ticks.
  composerTextWithoutPills = "";
  intervalCb(); // tick 1
  intervalCb(); // tick 2
  assert.equal(sent.filter((m) => m.type === "h2w_turn_ended").length, 0);
  intervalCb(); // tick 3 -> emits once
  await new Promise((resolve) => setImmediate(resolve));
  const emitted = sent.filter((m) => m.type === "h2w_turn_ended");
  assert.equal(emitted.length, 1);
  assert.equal(emitted[0].assistantText, "XYZ-111");
  assert.equal(emitted[0].turnStructure.turnId, "turn-deadzone-1");

  // 3. h2w_snapshot_turn uses composerHasUserDraftText() for inputHasContent.
  const snapStart = wakeSource.indexOf('if (msg?.type === "h2w_snapshot_turn")');
  const snapEnd = wakeSource.indexOf('if (msg?.type === "h2w_handoff_prompt")', snapStart);
  assert.ok(snapStart > 0 && snapEnd > snapStart);
  const snapSlice = wakeSource.slice(snapStart, snapEnd);
  assert.match(snapSlice, /inputHasContent:\s*typeof composerHasUserDraftText === "function"\s*\?\s*composerHasUserDraftText\(\)/);
  assert.match(wakeSource, /function composerHasUserDraftText\(\)/);
});

test("user keeps manual turn visibility after performWake clears submitBaseline | Given performWake finally block and GeminiAdapter | When submitBaseline is captured during a wake and cleared on exit before 2 more manual turns are appended | Then getLastMessageText reads the latest manual user and assistant messages", () => {
  const wakeStart = wakeSource.indexOf("async function performWake(data)");
  const wakeEnd = wakeSource.indexOf("\n  // ---- Delivery confirmation", wakeStart);
  assert.ok(wakeStart > 0 && wakeEnd > wakeStart);
  const wakeFn = wakeSource.slice(wakeStart, wakeEnd);
  const finallyIdx = wakeFn.lastIndexOf("} finally {");
  assert.ok(finallyIdx > 0);
  const finallyBlock = wakeFn.slice(finallyIdx);
  assert.match(
    finallyBlock,
    /if\s*\(!boundedBrowserActuation\s*&&\s*typeof ADAPTER\.clearSubmitBaseline === "function"\)\s*\{\s*ADAPTER\.clearSubmitBaseline\(\);\s*\}/,
  );

  const { root, adapter } = loadGeminiRuntime();
  const addTurn = (id, userTxt, assistantTxt) => {
    const turn = makeNode({
      tag: "div",
      attrs: { class: "conversation-container", id },
      children: [
        makeNode({
          tag: "user-query",
          children: [makeNode({ tag: "div", attrs: { class: "query-text" }, text: userTxt })],
        }),
        makeNode({
          tag: "model-response",
          children: [
            makeNode({
              tag: "message-content",
              children: [makeNode({ tag: "p", text: assistantTxt })],
            }),
            makeNode({ tag: "div", attrs: { class: "response-footer complete" } }),
          ],
        }),
      ],
    });
    root.appendChild(turn);
  };

  addTurn("turn-1", "Wake prompt one", "Wake reply one");
  adapter.captureSubmitBaseline();

  // Without clearing baseline, appending 2 manual turns blinds getLastMessageText.
  addTurn("turn-2", "Manual prompt two", "Manual reply two");
  addTurn("turn-3", "Manual prompt three", "Manual reply three");
  assert.equal(adapter.getLastMessageText("user"), "");
  assert.equal(adapter.getLastMessageText("assistant"), "");

  // Clearing baseline as performWake's finally block now does restores live visibility.
  adapter.clearSubmitBaseline();
  assert.equal(adapter.getLastMessageText("user"), "Manual prompt three");
  assert.equal(adapter.getLastMessageText("assistant"), "Manual reply three");
});

test("user sees zero-plaintext registration and wake diagnostics persisted and surfaced in Control Center | Given h2wWakeDiagnosticsV1 helpers and Control Center renderPageContext | When registration is blocked, wake fails, then wake succeeds with query params and raw text passed | Then storage strips query params and plaintext, caps at 32 keys, and renderPageContext displays registration and wake diagnostic messages", async () => {
  const diagStart = backgroundSource.indexOf("const WAKE_DIAGNOSTICS_STORAGE_KEY =");
  const diagEnd = backgroundSource.indexOf("\nconst LLM_JUDGE_TIMEOUT_MS =", diagStart);
  assert.ok(diagStart > 0 && diagEnd > diagStart);
  const diagSlice = backgroundSource.slice(diagStart, diagEnd);

  const store = {};
  const ctx = {
    URL,
    Date,
    Number,
    String,
    Boolean,
    Object,
    Array,
    Math,
    Promise,
    chrome: {
      storage: {
        local: {
          get: async (k) => ({ [k]: store[k] }),
          set: async (obj) => { Object.assign(store, obj); },
        },
      },
    },
  };
  vm.createContext(ctx);
  vm.runInContext(
    `${diagSlice}\nthis.recordWakeDiagnostic = recordWakeDiagnostic; this.getWakeDiagnosticForConv = getWakeDiagnosticForConv; this.sanitizeConvDiagKey = sanitizeConvDiagKey;`,
    ctx,
  );

  // 1. Query params and arbitrary raw plaintext fields are never persisted.
  const rawUrl = "https://gemini.google.com/u/1/app/cf27d19e03a95aff?secret=token#frag";
  await ctx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 7,
    registration: {
      at: 1000,
      ok: false,
      status: "provider_readback_unavailable",
      reason: "baseline_unhydrated",
      urlSlot: "1",
      wizSlot: "1",
      hasWizEmail: true,
      domEmailCount: 2,
      containerCount: 3,
      hydratedContainerCount: 0,
      rawChatText: "SENSITIVE CHAT MUST BE DROPPED",
    },
  });
  const stored = store.h2wWakeDiagnosticsV1;
  const cleanKey = "https://gemini.google.com/u/1/app/cf27d19e03a95aff";
  assert.ok(stored[cleanKey]);
  assert.equal(JSON.stringify(stored).includes("secret=token"), false);
  assert.equal(JSON.stringify(stored).includes("SENSITIVE CHAT"), false);
  assert.equal(stored[cleanKey].registration.reason, "baseline_unhydrated");

  // 2. Wake failure then wake success updates lastWake cleanly.
  await ctx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 7,
    lastWake: { at: 2000, stage: "deliverWakeToTab", ok: false, reason: "identity_unobserved", error: null, blocked: null },
  });
  let d = await ctx.getWakeDiagnosticForConv(cleanKey);
  assert.equal(d.lastWake.ok, false);
  assert.equal(d.lastWake.reason, "identity_unobserved");

  await ctx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 7,
    lastWake: { at: 3000, stage: "onPushSettled", ok: true, reason: null, error: null, blocked: null, wakeKind: "round", settleSeq: 12, retryAttempt: 0 },
  });
  d = await ctx.getWakeDiagnosticForConv(cleanKey);
  assert.equal(d.lastWake.ok, true);
  assert.equal(d.lastWake.settleSeq, 12);

  // 3. Cap at 32 keys.
  for (let i = 0; i < 40; i += 1) {
    await ctx.recordWakeDiagnostic(`https://gemini.google.com/app/00000000000000${String(i).padStart(2, "0")}`, {
      site: "gemini",
      lastWake: { at: 4000 + i, stage: "onPushSettled", ok: true },
    });
  }
  assert.equal(Object.keys(store.h2wWakeDiagnosticsV1).length, 32);

  // 4. Control Center renderPageContext surfaces blocked registration or failed wake.
  const ccSource = readFileSync(new URL("../extension/control-center.js", import.meta.url), "utf8");
  const enLocale = JSON.parse(readFileSync(new URL("../extension/locales/en.json", import.meta.url), "utf8"));
  const zhLocale = JSON.parse(readFileSync(new URL("../extension/locales/zh.json", import.meta.url), "utf8"));
  const jaLocale = JSON.parse(readFileSync(new URL("../extension/locales/ja.json", import.meta.url), "utf8"));
  for (const loc of [enLocale, zhLocale, jaLocale]) {
    assert.ok(loc.cc_page_diag_reg_blocked);
    assert.ok(loc.cc_page_diag_wake_failed);
  }
  assert.match(ccSource, /diag\?\.registration\?\.ok === false/);
  assert.match(ccSource, /diag\?\.lastWake\?\.ok === false/);
  assert.match(ccSource, /cc_page_diag_reg_blocked/);
  assert.match(ccSource, /cc_page_diag_wake_failed/);
});

test("user resolves Gemini u1 multi-account headers, WIZ frameIds fallback, and synthetic container IDs without loosening empty Spark | Given GeminiAdapter and h2w_read_gemini_wiz_data handler | When header contains multiple accounts, dialog/menu links, mismatched authuser, or id-less hydrated containers vs empty container | Then valid u1 identity succeeds, single mismatch stays email_conflict, missing documentId falls back safely while empty string stays rejected, and synthetic IDs apply only to hydrated containers", async () => {
  // 1. Multi-account /u/1/ header with WIZ matching primary account, secondary link with authuser=0, and menu link.
  const { ctx, doc, root, adapter } = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" });
  ctx.chrome = {
    runtime: {
      sendMessage: (_msg, cb) => cb({ ok: true, data: { oPEP7c: "primary@example.com", QrtxK: "1" } }),
    },
  };
  ctx.crypto = globalThis.crypto;
  const header = makeNode({
    tag: "header",
    children: [
      makeNode({
        tag: "a",
        attrs: { href: "https://accounts.google.com/SignOutOptions?authuser=1", "aria-label": "Google Account: primary@example.com" },
      }),
      makeNode({
        tag: "a",
        attrs: { href: "https://accounts.google.com/SignOutOptions?hl=en", "aria-label": "Google Account: secondary@example.com" },
      }),
      makeNode({
        tag: "a",
        attrs: { href: "https://accounts.google.com/SignOutOptions?authuser=0", "aria-label": "Google Account: other@example.com" },
      }),
      makeNode({
        tag: "div",
        attrs: { role: "menu" },
        children: [
          makeNode({
            tag: "a",
            attrs: { href: "https://accounts.google.com/SignOutOptions?hl=en", "aria-label": "Google Account: menu@example.com" },
          }),
        ],
      }),
    ],
  });
  root.appendChild(header);
  const obs = await adapter.getAccountObservation();
  assert.ok(obs.nativeIdentity?.startsWith("google-account-sha256:"));
  assert.equal(obs.email, "primary@example.com");
  assert.equal(obs.urlSlot, "1");
  assert.equal(obs.wizSlot, "1");
  assert.equal(obs.hasWizEmail, true);

  // 2. Empty .conversation-container stays unhydrated; hydrated container without id gets stable synthetic id.
  const emptyContainer = makeNode({ tag: "div", attrs: { class: "conversation-container" } });
  root.appendChild(emptyContainer);
  assert.equal(adapter.getContainerId(emptyContainer), null);
  assert.equal(adapter.isSubmitBaselineReady(), false);

  const hydratedNoId = makeNode({
    tag: "div",
    attrs: { class: "conversation-container" },
    children: [
      makeNode({ tag: "user-query", children: [makeNode({ tag: "div", attrs: { class: "query-text" }, text: "hi" })] }),
    ],
  });
  root.appendChild(hydratedNoId);
  const id1 = adapter.getContainerId(hydratedNoId);
  const id2 = adapter.getContainerId(hydratedNoId);
  assert.match(String(id1), /^h2w-turn-\d+$/);
  assert.equal(id1, id2);
  assert.equal(adapter.isSubmitBaselineReady(), true);
  const counters = adapter.getRegistrationDiagnosticCounters();
  assert.equal(counters.urlSlot, "1");
  assert.equal(counters.containerCount, 2);
  assert.equal(counters.hydratedContainerCount, 1);

  // 3. h2w_read_gemini_wiz_data falls back to frameIds:[0] when documentId is undefined or throws, while explicit "" fails closed.
  const wStart = backgroundSource.indexOf('  if (msg?.type === "h2w_read_gemini_wiz_data") {');
  const wEnd = backgroundSource.indexOf('  if (msg?.type === "h2w_automation_state") {', wStart);
  assert.ok(wStart > 0 && wEnd > wStart);
  const execCalls = [];
  let throwDocId = false;
  const wCtx = {
    URL,
    Promise,
    Number,
    String,
    Object,
    Array,
    RegExp,
    configReady: Promise.resolve(),
    get location() { return { origin: "https://gemini.google.com" }; },
    get window() { return { WIZ_global_data: { oPEP7c: "primary@example.com", QrtxK: "1" } }; },
    chrome: {
      scripting: {
        executeScript: async (opts) => {
          execCalls.push(opts);
          if (throwDocId && opts.target.documentIds) throw new Error("documentId unsupported");
          return [{ result: opts.func() }];
        },
      },
    },
  };
  vm.createContext(wCtx);
  vm.runInContext(
    `async function invoke(msg, sender) { return await new Promise((resolve) => { const sendResponse = resolve; ${backgroundSource.slice(wStart, wEnd)} resolve({ ok: false }); }); }`,
    wCtx,
  );
  const baseSender = {
    tab: { id: 21, url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" },
    url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff",
    frameId: 0,
    documentLifecycle: "active",
  };
  const emptyDocRes = await wCtx.invoke({ type: "h2w_read_gemini_wiz_data" }, { ...baseSender, documentId: "" });
  assert.equal(emptyDocRes.ok, false);
  assert.equal(execCalls.length, 0);

  const undefDocRes = await wCtx.invoke({ type: "h2w_read_gemini_wiz_data" }, baseSender);
  assert.equal(undefDocRes.ok, true);
  assert.equal(undefDocRes.data.QrtxK, "1");
  assert.deepEqual([...execCalls[0].target.frameIds], [0]);

  throwDocId = true;
  const fallbackRes = await wCtx.invoke({ type: "h2w_read_gemini_wiz_data" }, { ...baseSender, documentId: "doc-bad" });
  assert.equal(fallbackRes.ok, true);
  assert.equal(fallbackRes.data.oPEP7c, "primary@example.com");
  assert.deepEqual([...execCalls[execCalls.length - 1].target.frameIds], [0]);
});

test("user finishes initial Gemini registration even after switching tab to hidden background | Given runConversationRegistration with bounded hydration retry | When startup encounters unhydrated DOM while document.hidden is true then hydrates before retry fires | Then retry fires with hydration-retry reason, registers cleanly, and clears the retry timer", async () => {
  const start = wakeSource.indexOf("  const HYDRATION_RETRY_DELAYS_MS =");
  const end = wakeSource.indexOf("\n  function installBfcacheLifecycleListeners()", start);
  assert.ok(start > 0 && end > start);

  let hydrated = false;
  let scheduled = [];
  let cleared = 0;
  const calls = [];
  const diagSent = [];

  const ctx = {
    Date,
    Map,
    Promise,
    Number,
    String,
    Boolean,
    Array,
    Math,
    Object,
    location: { href: "https://gemini.google.com/u/1/app/cf27d19e03a95aff", origin: "https://gemini.google.com" },
    document: { hidden: true },
    sessionStorage: { getItem: () => null, removeItem() {} },
    BROWSER_SESSION_RESERVATION_STORAGE_KEY: "h2w_bsr",
    registrationInFlight: new Map(),
    browserRegistrationAttempt: 0,
    registeredConvKey: null,
    lastCommittedConvKey: null,
    registeredBrowserSessionRef: null,
    registeredBrowserAccountRef: null,
    registeredBrowserGeneration: null,
    registeredHerdrAppKeyword: null,
    registeredConversationBound: false,
    registeredAccountNativeIdentity: null,
    lastPublishedAccountNativeIdentity: null,
    lastPublishedAttempt: null,
    lastBrowserRegistrationStatus: null,
    lastBrowserIdentityRelation: null,
    lastBrowserContactProof: null,
    lastBrowserBearerRelation: null,
    lastBrowserIdentityShape: null,
    registrationInstanceId: "ri_test",
    registrationDocumentGeneration: 1,
    CONTEXT_PRESSURE: null,
    setTimeout: (fn, ms) => { const item = { fn, ms, cleared: false }; scheduled.push(item); return item; },
    clearTimeout: (item) => { if (item) item.cleared = true; cleared += 1; },
    runtimeAlive: () => true,
    isExperimentalSiteActive: () => true,
    currentExperimentalSiteEpoch: () => 1,
    isExperimentalSiteEpochCurrent: () => true,
    browserAccountObservation: async () => ({ nativeIdentity: "google-account-sha256:abc", email: "a@example.com", urlSlot: "1", wizSlot: "1", hasWizEmail: true, domEmailCount: 1 }),
    browserAccountNativeIdentity: async () => "google-account-sha256:abc",
    chrome: {
      runtime: {
        sendMessage: (msg, cb) => {
          if (msg?.type === "h2w_report_registration_diag") diagSent.push(msg);
          cb?.({ ok: true });
        },
      },
    },
    resetRegistrationOnAccountSwitch: () => {},
    invalidateLocalRegistration: () => { ctx.registeredConvKey = null; },
    clearBrowserRegistrationScope: () => {},
    chatGptProjectCatalog: async () => [],
    currentAdapterProjectIdentity: async () => null,
    currentChatGptProjectFromCatalog: () => null,
    latestTurnForRole: () => null,
    syncAutomationPermissionWatch: () => {},
    restoreBrowserResultAssignment: () => {},
    acceptedDispatchAssignments: new Map(),
    clearBrowserPendingDispatchRefresh: () => {},
    armBrowserPendingDispatchRefresh: () => {},
    ensureConversationHealth: async () => {},
    usesOperationalHud: () => false,
    sendBg: async (msg) => {
      if (msg.type === "h2w_report_registration_diag") { diagSent.push(msg); return { ok: true }; }
      calls.push(msg);
      return { ok: true, bound: true, browser_generation: 2, browser_account_ref: "bra_1", browser_session_ref: "brs_1" };
    },
    ADAPTER: {
      name: "gemini",
      policy: { requireHydratedConversationForRegistration: true },
      getConversationKey: () => "https://gemini.google.com/app/cf27d19e03a95aff",
      isConversationReadyForRegistration: () => hydrated,
      getRegistrationDiagnosticCounters: () => ({ urlSlot: "1", containerCount: hydrated ? 1 : 0, hydratedContainerCount: hydrated ? 1 : 0 }),
    },
    console: { log() {} },
  };
  vm.createContext(ctx);
  vm.runInContext(
    `${wakeSource.slice(start, end)}\nthis.registerCurrentConversation = registerCurrentConversation;`,
    ctx,
  );

  // 1. Unhydrated startup while hidden reports diagnostic and schedules 800ms retry.
  await ctx.registerCurrentConversation("startup");
  assert.equal(calls.length, 0);
  assert.equal(diagSent.length, 1);
  assert.equal(diagSent[0].registration.reason, "baseline_unhydrated");
  assert.equal(scheduled.length, 1);
  assert.equal(scheduled[0].ms, 800);

  // 2. Hydrate DOM while still hidden, fire scheduled retry -> registers cleanly and clears retry.
  hydrated = true;
  scheduled[0].fn();
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls.length, 1);
  assert.equal(calls[0].type, "h2w_register");
  assert.equal(scheduled.length, 1);
});

test("user auto-allows only Mmmux-owned Gemini gem-banner-container confirmation cards with bounded 600ms retries | Given base.js permission helpers | When a Mmmux-titled .gem-banner-container and a Google Workspace .gem-banner-container are evaluated and clicked over time | Then only Mmmux is clicked, retries run every 600ms up to 3 times while isRetryPending stays true, and non-Mmmux fails closed", () => {
  const baseSource = readFileSync(new URL("../extension/content/base.js", import.meta.url), "utf8");
  const makeEl = (tag, { cls = "", attrs = {}, text = "", children = [] } = {}) => {
    const node = {
      nodeType: 1,
      tagName: tag.toUpperCase(),
      className: cls,
      attrs: { ...attrs },
      textContent: text,
      innerText: text,
      childNodes: [],
      children: [],
      parentElement: null,
      ownerDocument: null,
      isConnected: true,
      clickCount: 0,
      hasAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attrs, name); },
      getAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null; },
      matches(sel) {
        return sel.split(",").map((s) => s.trim()).some((part) => {
          if (part === ".gem-banner-container") return /(?:^|\s)gem-banner-container(?:\s|$)/.test(this.className);
          if (part === "button") return this.tagName === "BUTTON";
          if (part === "[role=button]") return this.attrs.role === "button";
          if (part === "[class*=btn]") return /btn/i.test(this.className);
          if (part === '[slot="title"]') return this.attrs.slot === "title";
          if (part === '[class*="title"]') return /title/i.test(this.className);
          if (part === '[class*="header"]') return /header/i.test(this.className);
          if (part === '[class*="heading"]') return /heading/i.test(this.className);
          if (part === '[class*="app-name"]') return /app-name/i.test(this.className);
          if (part === '[class*="extension-name"]') return /extension-name/i.test(this.className);
          if (part === '[data-test-id*="title"]') return /title/i.test(this.attrs["data-test-id"] || "");
          if (part === '[data-test-id*="header"]') return /header/i.test(this.attrs["data-test-id"] || "");
          if (/^h[1-4]$/.test(part)) return this.tagName === part.toUpperCase();
          if (part === "strong") return this.tagName === "STRONG";
          if (part === "button[aria-expanded]") return this.tagName === "BUTTON" && this.hasAttribute("aria-expanded");
          return false;
        });
      },
      querySelectorAll(sel) {
        const out = [];
        const walk = (n) => {
          for (const c of n.childNodes) {
            if (c.nodeType === 1) {
              if (c.matches(sel)) out.push(c);
              walk(c);
            }
          }
        };
        walk(this);
        return out;
      },
      click() { this.clickCount += 1; },
      dispatchEvent() { return true; },
    };
    if (text && children.length === 0) {
      node.childNodes.push({ nodeType: 3, data: text });
    }
    for (const ch of children) {
      if (typeof ch === "string") {
        node.childNodes.push({ nodeType: 3, data: ch });
      } else {
        ch.parentElement = node;
        node.childNodes.push(ch);
        node.children.push(ch);
      }
    }
    return node;
  };
  const body = makeEl("body");
  const doc = {
    body,
    documentElement: body,
    querySelectorAll: (sel) => body.querySelectorAll(sel),
  };
  const attachDoc = (n) => {
    n.ownerDocument = doc;
    for (const c of n.children) attachDoc(c);
  };

  const mmTitle = makeEl("div", { cls: "banner-title", text: "Mmmux" });
  const mmText = makeEl("p", { text: "检测到可能包含敏感信息，确认继续发送给 Mmmux 吗？" });
  const mmCancel = makeEl("button", { text: "取消" });
  const mmConfirm = makeEl("button", { text: "继续" });
  const mmBanner = makeEl("div", { cls: "gem-banner-container", children: [mmTitle, mmText, mmCancel, mmConfirm] });

  const wsTitle = makeEl("div", { cls: "banner-title", text: "Google Workspace" });
  const wsText = makeEl("p", { text: "检测到敏感信息，确认继续发送给 Google Workspace 吗？" });
  const wsCancel = makeEl("button", { text: "取消" });
  const wsConfirm = makeEl("button", { text: "继续" });
  const wsBanner = makeEl("div", { cls: "gem-banner-container", children: [wsTitle, wsText, wsCancel, wsConfirm] });

  // Non-Mmmux banner mounted first must still be rejected fail-closed.
  body.children = [wsBanner];
  body.childNodes = [wsBanner];
  wsBanner.parentElement = body;
  attachDoc(body);

  const ctx = {
    window: {},
    document: doc,
    console: { log() {}, warn() {} },
    Date,
    Set,
    WeakMap,
    Number,
    String,
    Boolean,
    Array,
    RegExp,
    Object,
  };
  vm.createContext(ctx);
  vm.runInContext(baseSource, ctx);
  const PERM = ctx.window.__H2W_PERMISSION__;
  assert.equal(PERM.findAllowAction(doc, { requireMmmuxCard: true }), null);

  // Mount Mmmux banner: matches Mmmux button, retries at 600ms up to 3 retries (4 total clicks).
  body.children = [wsBanner, mmBanner];
  body.childNodes = [wsBanner, mmBanner];
  mmBanner.parentElement = body;
  attachDoc(body);

  const found = PERM.findAllowAction(doc, { requireMmmuxCard: true });
  assert.equal(found?.button, mmConfirm);
  assert.equal(found?.isGemBanner, true);

  const clicker = PERM.createPermissionClicker({ requireMmmuxCard: true });
  const r0 = clicker.tryClick(doc, 1000);
  assert.equal(r0.handled, true);
  assert.equal(r0.attempts, 1);
  assert.equal(clicker.isRetryPending(mmConfirm, 1200), true);
  assert.equal(clicker.tryClick(doc, 1599).handled, false);
  assert.equal(clicker.tryClick(doc, 1600).handled, true);
  assert.equal(clicker.tryClick(doc, 2200).handled, true);
  assert.equal(clicker.tryClick(doc, 2800).handled, true);
  assert.equal(mmConfirm.clickCount, 4);
  assert.equal(wsConfirm.clickCount, 0);
  assert.equal(mmCancel.clickCount, 0);
  const exhausted = clicker.tryClick(doc, 3400);
  assert.equal(exhausted.handled, false);
  assert.equal(exhausted.exhausted, true);
  assert.equal(clicker.isRetryPending(mmConfirm, 3400), false);
});

test("user clicks trusted permission card via CDP and keeps retry watch active while tab is hidden during armed turn | Given background.js h2w_click_trusted_permission and wake.js permission guard | When CDP click runs and wake.js checks hidden tab with turnArmed | Then mouse events dispatch with debugger detach and hidden armed turn still permits permission check", async () => {
  const bgSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");
  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  assert.match(wakeSource, /if \(document\.hidden && !providerTurnArmed\) return;/);
  assert.match(wakeSource, /if \(\(!document\.hidden \|\| providerTurnArmed\) && typeof permObs !== "undefined"/);

  const handlerStart = bgSource.indexOf('  if (msg?.type === "h2w_click_trusted_permission") {');
  const handlerEnd = bgSource.indexOf('  if (msg?.type === "h2w_get_config") {', handlerStart);
  assert.ok(handlerStart > 0 && handlerEnd > handlerStart);

  const calls = [];
  let response = null;
  const ctx = {
    msg: { type: "h2w_click_trusted_permission", x: 120, y: 240, site: "gemini" },
    sender: { tab: { id: 77 } },
    sendResponse: (r) => { response = r; },
    mainWorldActuationScopeError: () => null,
    chrome: {
      runtime: { getManifest: () => ({}) },
      debugger: {
        attach: async (t, v) => { calls.push(["attach", t.tabId, v]); },
        sendCommand: async (t, m, p) => { calls.push(["cmd", t.tabId, m, p.type, p.x, p.y]); },
        detach: async (t) => { calls.push(["detach", t.tabId]); },
      },
    },
    Number,
    String,
  };
  vm.createContext(ctx);
  vm.runInContext(`(() => { ${bgSource.slice(handlerStart, handlerEnd)} })();`, ctx);
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(response?.ok, true);
  assert.equal(response?.method, "cdp_trusted_click");
  assert.deepEqual(
    calls.map((c) => c[0] === "cmd" ? c[3] : c[0]),
    ["attach", "mouseMoved", "mousePressed", "mouseReleased", "detach"],
  );
});

test("user blocks main-world insert from polluting an active user draft even when app pills exist | Given h2wMainWorldInsertText from background.js | When append=true runs on a composer holding a pill plus user text vs pill-only empty body | Then user draft is rejected with zero mutation while pill-only empty body succeeds", async () => {
  const bgSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");
  const start = bgSource.indexOf("async function h2wMainWorldInsertText(text, selector, append) {");
  const end = bgSource.indexOf("\nfunction h2wFillTargetProbe(", start);
  assert.ok(start > 0 && end > start);

  const makeComposer = (pillText, bodyText) => {
    let text = `${pillText}${bodyText}`;
    const chipNode = { nodeType: 1, textContent: pillText, remove() { this._removed = true; } };
    const el = {
      nodeType: 1,
      tagName: "DIV",
      isConnected: true,
      offsetParent: {},
      lastChild: null,
      get innerText() { return text; },
      get textContent() { return text; },
      set innerText(v) { text = v; },
      focus() {},
      contains() { return true; },
      dispatchEvent() { return true; },
      querySelectorAll(sel) { return sel.includes("mat-chip") && pillText ? [chipNode] : []; },
      cloneNode() {
        let stripped = false;
        return {
          querySelectorAll(sel) {
            return sel.includes("mat-chip") && pillText
              ? [{ remove() { stripped = true; } }]
              : [];
          },
          get innerText() { return stripped ? bodyText : `${pillText}${bodyText}`; },
          get textContent() { return stripped ? bodyText : `${pillText}${bodyText}`; },
        };
      },
      _append(chunk) { text += chunk; },
    };
    return el;
  };

  let activeEl = makeComposer("@Mmmux", " user typing draft");
  const execCalls = [];
  const doc = {
    activeElement: activeEl,
    querySelectorAll: () => [activeEl],
    createRange: () => ({ selectNodeContents() {}, collapse() {} }),
    execCommand: (cmd, _ui, val) => {
      execCalls.push([cmd, val]);
      if (cmd === "insertText") activeEl._append(val);
      return true;
    },
  };
  const ctx = {
    document: doc,
    window: { getSelection: () => ({ removeAllRanges() {}, addRange() {} }) },
    location: { href: "https://gemini.google.com/app/cf27d19e03a95aff", origin: "https://gemini.google.com", pathname: "/app/cf27d19e03a95aff" },
    InputEvent: function InputEvent(t, o) { this.type = t; this.opts = o; },
    URL,
    Set,
    String,
    Object,
    Boolean,
    Number,
  };
  vm.createContext(ctx);
  const insertFn = vm.runInContext(`${bgSource.slice(start, end)}\nh2wMainWorldInsertText;`, ctx);

  const blocked = await insertFn(" wake payload", "div.ql-editor", true, { site: "gemini" });
  assert.equal(blocked.ok, false);
  assert.equal(blocked.blocked, "user-typing");
  assert.equal(blocked.error, "composer-not-empty");
  assert.equal(execCalls.length, 0);

  activeEl = makeComposer("@Mmmux", "");
  doc.activeElement = activeEl;
  const allowed = await insertFn(" wake payload", "div.ql-editor", true, { site: "gemini" });
  assert.equal(allowed.ok, true);
  assert.equal(execCalls.length, 1);
});

test("user never gets stale instructions replayed after wake from sleep | Given maybeIdleNudgeInner anomaly_retry_nudge | When submittedAt is missing, older than 30s, or ages past 30s before the retry timer fires | Then zero replay wake is delivered while fresh <=30s submissions still retry", async () => {
  const backgroundSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");
  const { classifyTurnActivityAnomaly, extractCleanResendUserPrompt } = await import("../extension/binding-core.js");
  const fnStart = backgroundSource.indexOf("async function maybeIdleNudgeInner(msg) {");
  const fnEnd = backgroundSource.indexOf("\nfunction paceIntervalSec() {", fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart);

  const timers = [];
  const delivered = [];
  let fakeNow = 1000000;
  const FakeDate = { now: () => fakeNow };
  const convKey = "https://gemini.google.com/app/cf27d19e03a95aff";
  const ctx = {
    Date: FakeDate,
    setTimeout: (fn, ms) => { timers.push({ fn, ms }); return timers.length; },
    clearTimeout: () => {},
    Map,
    Set,
    String,
    Number,
    Boolean,
    Array,
    Object,
    Math,
    fetchLocalMcpActivity: async () => ({ ok: true, boot_id: "boot_1", mcp_call_seq: 4, mcp_mutation_seq: 0 }),
    classifyTurnActivityAnomaly,
    extractCleanResendUserPrompt,
    anomalyRetryStateByConv: new Map(),
    MAX_ANOMALY_RETRIES_PER_GOAL: 2,
    ANOMALY_RETRY_DELAYS_MS: [4000, 10000],
    clearAnomalyRetryTimer: () => {},
    anomalyRetryPrompt: () => "retry",
    routeWake: async (b, extra, text) => { delivered.push({ b, extra, text }); },
    lastTurnEndedPayload: new Map(),
    lastJudgedAssistantFp: new Map(),
    lastIdleNudgeAt: new Map(),
    queuedInsertActorAccountRef: () => ({ accountRef: "bra_1", identityStatus: "verified" }),
    loadBindings: async () => ({ [convKey]: { convKey, site: "gemini", status: "idle", tabId: 33, workspace: "ws_1" } }),
    bindingsForConv: (all, k) => (all[k] ? [all[k]] : []),
    filterBindingsForTabActor: (rows) => rows,
    queuedInsertStateForConversation: async () => ({ count: 0 }),
    automationScopeForConversation: () => ({ enabled: true }),
    paceIntervalSec: () => 30,
    rememberConversationNudgeState: (map, k, v) => { map.set(k, v); },
    rememberIdleNudge: (_k, r) => r,
    browserConversationInfoFromSupportedUrl: () => ({ site: "gemini" }),
    assistantDeclaresPendingWork: () => false,
    runtimeSemanticCapabilities: async () => ({ chat_available: false }),
    requestOwnedTabSnapshot: async () => ({ generating: false, turnInProgress: false, inputHasContent: false }),
    looksLikeSubstantiveReply: () => true,
    isIdleNudgeText: () => false,
    assistantNudgeFingerprint: (t) => `fp:${String(t)}`,
    workingPaneMap: () => ({}),
    scheduleIdleNudgeRetry: () => {},
    clearIdleNudgeRetry: () => {},
    runGoalSupervisor: async () => ({ owned: false }),
    autoContinueWithoutLlm: async () => ({ nudged: false }),
    callLog: () => {},
  };
  vm.createContext(ctx);
  vm.runInContext(backgroundSource.slice(fnStart, fnEnd), ctx);

  const payload = (submittedAt) => ({
    convKey,
    _senderTabId: 33,
    ...(submittedAt !== undefined ? { submittedAt } : {}),
    userText: "@Mmmux Check status",
    assistantText: "XYZ-000",
    turnStructure: {
      hasResponseContainer: true,
      hasModelResponse: true,
      responseCharCount: 7,
      assistantBlockCount: 1,
      userCharCount: 19,
      userHasRawConnectorMention: true,
      hasToolCard: false,
    },
    turnStartMcpSeq: 4,
    turnStartMutationSeq: 0,
    turnStartBootId: "boot_1",
  });

  assert.equal((await ctx.maybeIdleNudgeInner(payload(undefined))).reason, "stale_turn_no_resend");
  assert.equal((await ctx.maybeIdleNudgeInner(payload(fakeNow - 31000))).reason, "stale_turn_no_resend");
  assert.equal(timers.length, 0);

  // Fresh submission schedules retry, then laptop sleeps 45s -> timer aborts with zero delivery.
  const fresh = await ctx.maybeIdleNudgeInner(payload(fakeNow - 2000));
  assert.equal(fresh.reason, "anomaly_retry_scheduled");
  assert.equal(timers.length, 1);
  fakeNow += 45000;
  timers[0].fn();
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(delivered.length, 0);
});

test("user skips same-name MMmux Notebook option and selects @Mmmux connector | Given @ autocomplete popup listing MMmux Notebook first and Mmmux Connector second or two unannotated MMmux vs Mmmux rows | When GeminiAdapter.inspectComposerAppCandidates and getComposerAppCandidates run | Then Notebook row is skipped, connector row is returned uniquely, and exact-case Mmmux breaks ties", () => {
  const { adapter, doc } = loadGeminiRuntime({ url: "https://gemini.google.com/app/regularchat1234" });
  const editor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@mmmux" });
  doc.activeElement = editor;
  adapter.getInputEl = () => editor;
  adapter.elementVisible = () => true;
  adapter.getComposerTextWithoutAppPills = () => "@mmmux";

  // Case 1: Notebook first + explicit Connector second.
  const nbIcon = makeNode({ tag: "mat-icon", attrs: { fonticon: "menu_book" } });
  const nbSubtitle = makeNode({ tag: "span", attrs: { class: "option-subtitle" }, text: "Notebook" });
  const nbOpt = makeNode({
    tag: "mat-option",
    attrs: { role: "option", class: "notebook-option" },
    children: [nbIcon, makeNode({ tag: "span", text: "MMmux" }), nbSubtitle],
  });
  const connIcon = makeNode({ tag: "mat-icon", attrs: { fonticon: "extension" } });
  const connSubtitle = makeNode({ tag: "span", attrs: { class: "option-subtitle" }, text: "Extension" });
  const connOpt = makeNode({
    tag: "mat-option",
    attrs: { role: "option", "data-extension-id": "mmmux" },
    children: [connIcon, makeNode({ tag: "span", text: "Mmmux" }), connSubtitle],
  });
  const popup1 = makeNode({ tag: "div", attrs: { role: "listbox" }, children: [nbOpt, connOpt] });
  adapter.getComposerOwnedPopup = () => popup1;

  const res1 = adapter.inspectComposerAppCandidates("mmmux");
  assert.equal(res1.rawMatchCount, 2);
  assert.equal(res1.blockedResourceCount, 1);
  assert.equal(res1.connectorCount, 1);
  assert.equal(res1.maskedByNotebook, false);
  assert.deepEqual([...res1.candidates], [connOpt]);
  assert.deepEqual([...adapter.getComposerAppCandidates("mmmux")], [connOpt]);

  // Case 2: Unannotated MMmux vs exact-case Mmmux -> exact-case Mmmux preferred.
  const upperOpt = makeNode({ tag: "mat-option", attrs: { role: "option" }, children: [makeNode({ tag: "span", text: "MMmux" })] });
  const exactOpt = makeNode({ tag: "mat-option", attrs: { role: "option" }, children: [makeNode({ tag: "span", text: "Mmmux" })] });
  const popup2 = makeNode({ tag: "div", attrs: { role: "listbox" }, children: [upperOpt, exactOpt] });
  adapter.getComposerOwnedPopup = () => popup2;

  assert.deepEqual([...adapter.getComposerAppCandidates("mmmux")], [exactOpt]);
});

test("user never clicks a Notebook-only @MMmux option and sees connector-masked diagnostic in Side Panel | Given @ autocomplete popup containing only MMmux Notebook option | When GeminiAdapter.inspectComposerAppCandidates, background recordWakeDiagnostic, and control-center renderPageContext execute | Then candidates is empty, maskedByNotebook is true, zero-plaintext connector-masked-by-notebook is persisted, and Side Panel renders localized guidance", async () => {
  const { adapter, doc } = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" });
  const editor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@mmmux" });
  doc.activeElement = editor;
  adapter.getInputEl = () => editor;
  adapter.elementVisible = () => true;
  adapter.getComposerTextWithoutAppPills = () => "@mmmux";

  const nbOpt = makeNode({
    tag: "mat-option",
    attrs: { role: "option", "data-notebook-id": "3df8f10c-0000-0000-0000-000000000000", "aria-label": "MMmux Notebook" },
    children: [makeNode({ tag: "span", text: "MMmux" }), makeNode({ tag: "span", text: "笔记本" })],
  });
  const popup = makeNode({ tag: "div", attrs: { role: "listbox" }, children: [nbOpt] });
  adapter.getComposerOwnedPopup = () => popup;

  const inspect = adapter.inspectComposerAppCandidates("mmmux");
  assert.deepEqual([...inspect.candidates], []);
  assert.equal(inspect.blockedResourceCount, 1);
  assert.equal(inspect.maskedByNotebook, true);
  assert.deepEqual([...adapter.getComposerAppCandidates("mmmux")], []);
  const probe = adapter.describeComposerAppSearch("mmmux");
  assert.equal(probe.masked_by_notebook, true);
  assert.equal(probe.blocked_resource_count, 1);
  assert.equal(JSON.stringify(probe).includes("3df8f10c"), false);

  // Verify wake.js maps masked_by_notebook to connector-masked-by-notebook and reports diagnostic.
  const wakeSource = readFileSync(new URL("../extension/content/wake.js", import.meta.url), "utf8");
  assert.match(wakeSource, /'connector-masked-by-notebook'/);
  assert.match(wakeSource, /h2w_report_connector_diag/);

  // Verify background.js persists zero-plaintext connector diagnostic and preserves masked over generic locked within 60s.
  const bgSource = readFileSync(new URL("../extension/background.js", import.meta.url), "utf8");
  const start = bgSource.indexOf("let wakeDiagnosticsCache = null;");
  const end = bgSource.indexOf("\nfunction rememberConversationNudgeState(", start);
  assert.ok(start > 0 && end > start);
  const store = {};
  const bgCtx = {
    WAKE_DIAGNOSTICS_STORAGE_KEY: "h2wWakeDiagnosticsV1",
    WAKE_DIAGNOSTICS_MAX_KEYS: 32,
    URL, Date, Math, Number, String, Boolean, Object, Array, Promise,
    chrome: { storage: { local: { get: async (k) => ({ [k]: store[k] }), set: async (obj) => { Object.assign(store, obj); } } } },
  };
  vm.createContext(bgCtx);
  vm.runInContext(`${bgSource.slice(start, end)}\nthis.recordWakeDiagnostic = recordWakeDiagnostic; this.getWakeDiagnosticForConv = getWakeDiagnosticForConv;`, bgCtx);
  const rawUrl = "https://gemini.google.com/u/1/app/cf27d19e03a95aff?secret=xyz";
  await bgCtx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 12,
    connector: { at: 10000, ok: false, reason: "connector-masked-by-notebook", notebookLocked: true, blockedResourceCount: 1, notebookTitle: "PRIVATE TITLE" },
  });
  await bgCtx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 12,
    connector: { at: 15000, ok: false, reason: "notebook-context-blocks-connector", notebookLocked: true, blockedResourceCount: 0 },
  });
  const saved = await bgCtx.getWakeDiagnosticForConv("https://gemini.google.com/u/1/app/cf27d19e03a95aff");
  assert.equal(saved.connector.reason, "connector-masked-by-notebook");
  assert.equal(saved.connector.blockedResourceCount, 1);
  assert.equal(JSON.stringify(store).includes("PRIVATE TITLE"), false);
  assert.equal(JSON.stringify(store).includes("secret=xyz"), false);

  await bgCtx.recordWakeDiagnostic(rawUrl, {
    site: "gemini",
    tabId: 12,
    connector: { at: 20000, ok: true, reason: null, notebookLocked: false, blockedResourceCount: 0 },
  });
  const cleared = await bgCtx.getWakeDiagnosticForConv("https://gemini.google.com/u/1/app/cf27d19e03a95aff");
  assert.equal(cleared.connector.ok, true);
  assert.equal(cleared.connector.reason, null);
  assert.match(bgSource, /msg\?\.type === "h2w_report_connector_diag"/);

  // Verify Side Panel renders localized guidance across en/zh/ja.
  const ccSource = readFileSync(new URL("../extension/control-center.js", import.meta.url), "utf8");
  assert.match(ccSource, /cc_page_diag_connector_masked_by_notebook/);
  for (const lang of ["en", "zh", "ja"]) {
    const loc = JSON.parse(readFileSync(new URL(`../extension/locales/${lang}.json`, import.meta.url), "utf8"));
    assert.ok(loc.cc_page_diag_connector_masked_by_notebook?.includes("@Mmmux"), `locale ${lang}`);
  }
});

test("user does not mistake a mounted MMmux Notebook chip for the @Mmmux connector | Given Gemini composer containing Notebook inline chip and Notebook toolbar chip vs real connector pill | When GeminiAdapter.getSelectedComposerApps runs | Then Notebook chips return empty while real @Mmmux connector pill returns mmmux", () => {
  const { adapter } = loadGeminiRuntime({ url: "https://gemini.google.com/app/regularchat5678" });
  adapter.elementVisible = () => true;
  adapter.isSendButton = () => false;

  // 1. Inline Notebook chip + toolbar Notebook button inside input-area-v2.
  const inlineNbChip = makeNode({
    tag: "mat-chip",
    attrs: { contenteditable: "false", class: "notebook-chip", "data-notebook-id": "nb-1" },
    text: "MMmux",
  });
  const inlineDriveChip = makeNode({
    tag: "span",
    attrs: { contenteditable: "false", class: "ql-mention" },
    children: [makeNode({ tag: "mat-icon", attrs: { fonticon: "insert_drive_file" } }), makeNode({ tag: "span", text: "MMmux" })],
  });
  const nbToolbarBtn = makeNode({
    tag: "button",
    attrs: { "aria-label": "Remove MMmux Notebook" },
    text: "MMmux",
  });
  const nbSourceWrap = makeNode({
    tag: "div",
    attrs: { class: "notebook-sources" },
    children: [makeNode({ tag: "button", attrs: { "aria-label": "Remove MMmux" }, text: "MMmux" })],
  });
  const editorWithNb = makeNode({
    tag: "div",
    attrs: { contenteditable: "true" },
    children: [inlineNbChip, inlineDriveChip],
  });
  const scopeWithNb = makeNode({
    tag: "input-area-v2",
    children: [editorWithNb, nbToolbarBtn, nbSourceWrap],
  });
  adapter.getInputEl = () => editorWithNb;
  adapter.getComposerScope = () => scopeWithNb;
  assert.deepEqual([...adapter.getSelectedComposerApps()], []);

  // 2. Real @Mmmux connector chip still resolves ["mmmux"].
  const realChip = makeNode({
    tag: "span",
    attrs: { contenteditable: "false", class: "ql-mention", "data-extension-id": "mmmux", "data-keyword": "mmmux" },
    children: [makeNode({ tag: "mat-icon", attrs: { fonticon: "extension" } }), makeNode({ tag: "span", text: "Mmmux" })],
  });
  const editorWithConn = makeNode({
    tag: "div",
    attrs: { contenteditable: "true" },
    children: [realChip],
  });
  const scopeWithConn = makeNode({ tag: "input-area-v2", children: [editorWithConn] });
  adapter.getInputEl = () => editorWithConn;
  adapter.getComposerScope = () => scopeWithConn;
  assert.deepEqual([...adapter.getSelectedComposerApps()], ["mmmux"]);
});

test("user sees Notebook mode blocking hint when Gemini is in a Notebook route or drawer context | Given /notebooks/... URL or visible Notebook panel outside navigation rail | When GeminiAdapter.isNotebookContextActive runs and control-center renders notebook-context-blocks-connector | Then isNotebookContextActive returns true and Side Panel renders cc_page_diag_notebook_locked across en/zh/ja", () => {
  // 1. URL /notebooks/<id> context.
  const nbUrlRt = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/notebooks/3df8f10c-1234" });
  nbUrlRt.adapter.elementVisible = () => true;
  assert.equal(nbUrlRt.adapter.isNotebookContextActive(), true);

  // 2. Regular chat URL with no notebook panel -> false.
  const chatRt = loadGeminiRuntime({ url: "https://gemini.google.com/app/regularchat9999" });
  chatRt.adapter.elementVisible = () => true;
  assert.equal(chatRt.adapter.isNotebookContextActive(), false);

  // 3. Regular chat URL with visible Notebook drawer -> true.
  const nbPanel = makeNode({ tag: "aside", attrs: { class: "notebook-panel", "aria-label": "Notebook sources" } });
  chatRt.root.appendChild(nbPanel);
  assert.equal(chatRt.adapter.isNotebookContextActive(), true);

  // 3b. Active sidebar Notebook link on /u/1/app/<id> -> true; inactive link or generic promo button -> false.
  const boundChatRt = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" });
  boundChatRt.adapter.elementVisible = () => true;
  const promoBtn = makeNode({ tag: "button", attrs: { "aria-label": "Try Gemini Notebook" } });
  const nav = makeNode({ tag: "nav", attrs: { "aria-label": "Notebooks" } });
  const inactiveNbLink = makeNode({ tag: "a", attrs: { href: "/notebook/3df8f10c-1234", "aria-label": "MMmux" } });
  nav.appendChild(inactiveNbLink);
  boundChatRt.root.appendChild(promoBtn);
  boundChatRt.root.appendChild(nav);
  assert.equal(boundChatRt.adapter.isNotebookContextActive(), false);
  const activeNbLink = makeNode({
    tag: "a",
    attrs: { href: "/notebook/3df8f10c-1234", "aria-current": "page", "aria-label": "MMmux" },
  });
  nav.appendChild(activeNbLink);
  assert.equal(boundChatRt.adapter.isNotebookContextActive(), true);

  // 4. Control Center rendering and locales (including proactive warning when notebookLocked is true).
  const ccSource = readFileSync(new URL("../extension/control-center.js", import.meta.url), "utf8");
  assert.match(ccSource, /notebookLocked === true/);
  assert.match(ccSource, /notebook-context-blocks-connector/);
  assert.match(ccSource, /cc_page_diag_notebook_locked/);
  for (const lang of ["en", "zh", "ja"]) {
    const loc = JSON.parse(readFileSync(new URL(`../extension/locales/${lang}.json`, import.meta.url), "utf8"));
    assert.ok(loc.cc_page_diag_notebook_locked?.includes("Notebook"), `locale ${lang}`);
    assert.ok(loc.cc_page_diag_notebook_locked?.includes("@Mmmux"), `locale ${lang}`);
  }
});

test("user picks custom_mcp connector from real Gemini at-mentions v2 grouped menu while skipping Notebooks, Styles, and unconnected tools | Given .cdk-overlay-pane.at-mentions-menu-redesign-panel with Notebooks, Styles, unconnected Connectors, custom_mcp__abc123 Mmmux, and an unrelated overlay | When getComposerOwnedPopup and inspectComposerAppCandidates run | Then v2 panel is selected, custom_mcp wins uniquely, Styles-only sets maskedByNotebook false, and Notebooks-only sets maskedByNotebook true", () => {
  const { adapter, doc, root } = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" });
  const editor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, text: "@mmmux" });
  const scope = makeNode({ tag: "input-area-v2", children: [editor] });
  root.appendChild(scope);
  doc.activeElement = editor;
  adapter.elementVisible = () => true;
  adapter.getInputEl = () => editor;
  adapter.getComposerScope = () => scope;
  adapter.getComposerTextWithoutAppPills = () => "@mmmux";

  const makeItem = ({ id, key, title, iconSrc = "", extraChildren = [] }) => makeNode({
    tag: "button",
    attrs: {
      type: "button",
      role: "menuitem",
      class: "at-mentions-v2-item ng-star-inserted",
      id,
      "data-item-key": key,
      "aria-label": title,
    },
    children: [
      ...(iconSrc ? [makeNode({ tag: "img", attrs: { class: "at-mentions-v2-item-icon", src: iconSrc } })] : []),
      makeNode({ tag: "span", attrs: { class: "at-mentions-v2-item-title" }, text: title }),
      ...extraChildren,
    ],
  });
  const makeGroup = (headerText, items) => makeNode({
    tag: "div",
    attrs: { class: "at-mentions-v2-group" },
    children: [
      makeNode({ tag: "div", attrs: { class: "at-mentions-v2-group-header" }, text: headerText }),
      ...items,
    ],
  });

  // Unrelated overlay tooltip/menu should not cause ambiguity against .at-mentions-menu-redesign-panel.
  const unrelatedOverlay = makeNode({
    tag: "div",
    attrs: { class: "cdk-overlay-pane" },
    children: [makeNode({ tag: "button", text: "Dismiss" })],
  });

  const nbItem = makeItem({ id: "at-mentions-v2-item-nb", key: "3:notebook__3df8f10c::MMmux", title: "MMmux" });
  const styleItem = makeItem({ id: "at-mentions-v2-item-st", key: "6:uuid-123::MMmux", title: "MMmux" });
  const unconnectedItem = makeItem({
    id: "at-mentions-v2-item-uc",
    key: "0:mmmux_tool::Mmmux",
    title: "Mmmux",
    extraChildren: [makeNode({ tag: "span", text: "Connect" })],
  });
  const customMcpItem = makeItem({
    id: "at-mentions-v2-item-0",
    key: "1:custom_mcp__abc123::Mmmux",
    title: "Mmmux",
    iconSrc: "https://www.google.com/s2/favicons?domain=mmmux.com&sz=32",
  });

  const v2Panel = makeNode({
    tag: "div",
    attrs: { class: "cdk-overlay-pane at-mentions-menu-redesign-panel" },
    children: [
      makeGroup("Notebooks", [nbItem]),
      makeGroup("Styles", [styleItem]),
      makeGroup("Connectors", [unconnectedItem, customMcpItem]),
    ],
  });
  root.appendChild(unrelatedOverlay);
  root.appendChild(v2Panel);

  assert.equal(adapter.getComposerOwnedPopup(editor), v2Panel);
  const fullRes = adapter.inspectComposerAppCandidates("mmmux");
  assert.equal(fullRes.rawMatchCount, 4);
  assert.equal(fullRes.blockedResourceCount, 2);
  assert.equal(fullRes.blockedNotebookCount, 1);
  assert.equal(fullRes.maskedByNotebook, false);
  assert.deepEqual([...fullRes.candidates], [customMcpItem]);
  assert.deepEqual([...adapter.getComposerAppCandidates("mmmux")], [customMcpItem]);

  // Styles-only popup -> empty candidates, maskedByNotebook false.
  v2Panel.remove();
  const stylesOnlyPanel = makeNode({
    tag: "div",
    attrs: { class: "cdk-overlay-pane at-mentions-menu-redesign-panel" },
    children: [makeGroup("Styles", [makeItem({ id: "st-only", key: "6:uuid-123::MMmux", title: "MMmux" })])],
  });
  root.appendChild(stylesOnlyPanel);
  const stylesRes = adapter.inspectComposerAppCandidates("mmmux");
  assert.deepEqual([...stylesRes.candidates], []);
  assert.equal(stylesRes.blockedResourceCount, 1);
  assert.equal(stylesRes.blockedNotebookCount, 0);
  assert.equal(stylesRes.maskedByNotebook, false);

  // Notebooks-only popup -> empty candidates, maskedByNotebook true.
  stylesOnlyPanel.remove();
  const nbOnlyPanel = makeNode({
    tag: "div",
    attrs: { class: "cdk-overlay-pane at-mentions-menu-redesign-panel" },
    children: [makeGroup("Notebooks", [makeItem({ id: "nb-only", key: "3:notebook__3df8f10c::MMmux", title: "MMmux" })])],
  });
  root.appendChild(nbOnlyPanel);
  const nbRes = adapter.inspectComposerAppCandidates("mmmux");
  assert.deepEqual([...nbRes.candidates], []);
  assert.equal(nbRes.blockedResourceCount, 1);
  assert.equal(nbRes.blockedNotebookCount, 1);
  assert.equal(nbRes.maskedByNotebook, true);
});

test("user verifies real Gemini v2 custom_mcp inline and query chips while rejecting notebooklm and tool-less chips | Given Gemini composer and user-query with data-at-mention-chip and data-mention-tool-name markup | When getSelectedComposerApps, getComposerTextWithoutAppPills, composerHasOnlyAppPills, getVerifiedAppChipNodes, and getLatestUserAppKeywords run | Then custom_mcp__abc123 resolves mmmux with empty plain text while notebooklm and tool-less chips return empty", () => {
  const { adapter } = loadGeminiRuntime({ url: "https://gemini.google.com/u/1/app/cf27d19e03a95aff" });
  adapter.elementVisible = () => true;
  adapter.isSendButton = () => false;

  // 1. Composer real custom_mcp chip.
  const inlineChip = makeNode({
    tag: "span",
    attrs: {
      class: "inline-chip-pill",
      dir: "auto",
      "data-at-mention-chip": "true",
      "data-mention-tool-name": "custom_mcp__abc123",
      "data-doc-chip-title": "Mmmux",
    },
    children: [
      makeNode({ tag: "span", attrs: { class: "inline-chip-leading inline-chip-leading--custom-icon" } }),
      makeNode({ tag: "span", attrs: { class: "inline-chip-label" }, text: "Mmmux" }),
    ],
  });
  const outerWrap = makeNode({ tag: "span", attrs: { contenteditable: "false" }, children: [inlineChip] });
  const editor = makeNode({ tag: "div", attrs: { contenteditable: "true" }, children: [outerWrap] });
  const scope = makeNode({ tag: "input-area-v2", children: [editor] });
  adapter.getInputEl = () => editor;
  adapter.getComposerScope = () => scope;

  assert.deepEqual([...adapter.getSelectedComposerApps()], ["mmmux"]);
  assert.equal(adapter.getComposerTextWithoutAppPills(), "");
  assert.equal(adapter.composerHasOnlyAppPills(["mmmux"]), true);

  // 2. user-query real custom_mcp chip.
  const queryChip = makeNode({
    tag: "span",
    attrs: {
      "data-at-mention-chip": "true",
      class: "query-mention-chip",
      "data-mention-tool-name": "custom_mcp__abc123",
    },
    children: [makeNode({ tag: "span", attrs: { class: "query-mention-chip-title" }, text: "Mmmux" })],
  });
  const userEl = makeNode({ tag: "user-query", children: [queryChip] });
  assert.deepEqual([...adapter.getVerifiedAppChipNodes(userEl)], [queryChip]);
  assert.deepEqual([...adapter.getLatestUserAppKeywords(userEl)], ["mmmux"]);

  // 3. Negative chips: notebooklm and tool-less doc/notebook chip fail closed.
  const notebookChip = makeNode({
    tag: "span",
    attrs: {
      class: "inline-chip-pill",
      "data-at-mention-chip": "true",
      "data-mention-tool-name": "notebooklm",
      "data-doc-chip-title": "MMmux",
    },
    children: [makeNode({ tag: "span", attrs: { class: "inline-chip-label" }, text: "MMmux" })],
  });
  const toolLessChip = makeNode({
    tag: "span",
    attrs: {
      class: "inline-chip-pill",
      "data-at-mention-chip": "true",
      "data-doc-chip-title": "MMmux",
    },
    children: [makeNode({ tag: "span", attrs: { class: "inline-chip-label" }, text: "MMmux" })],
  });
  const negEditor = makeNode({
    tag: "div",
    attrs: { contenteditable: "true" },
    children: [
      makeNode({ tag: "span", attrs: { contenteditable: "false" }, children: [notebookChip] }),
      makeNode({ tag: "span", attrs: { contenteditable: "false" }, children: [toolLessChip] }),
    ],
  });
  const negScope = makeNode({ tag: "input-area-v2", children: [negEditor] });
  adapter.getInputEl = () => negEditor;
  adapter.getComposerScope = () => negScope;
  assert.deepEqual([...adapter.getSelectedComposerApps()], []);
  assert.deepEqual([...adapter.getVerifiedAppChipNodes(makeNode({ tag: "user-query", children: [notebookChip, toolLessChip] }))], []);
});


