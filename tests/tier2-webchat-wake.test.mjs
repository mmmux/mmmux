import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import {
  bindRunControllerTab,
  createWakeRouterState,
  routeWakeEventToTab,
  WAKE_DELIVERY_MODES,
  WAKE_SCOPED_PROVIDERS,
  WAKE_SUPPORTED_PROVIDERS,
} from "../extension/wake-router-core.js";

const extension = new URL("../extension/", import.meta.url);
const read = (file) => readFileSync(new URL(file, extension), "utf8");
const manifest = JSON.parse(read("manifest.json"));
const wakeSource = read("content/wake.js");
const sharedDraftTracking = wakeSource.slice(
  wakeSource.indexOf("  let composerEditRevision ="),
  wakeSource.indexOf("  function captureComposerDraftSnapshot("),
);
const wakeListener = wakeSource.slice(
  wakeSource.indexOf("  let mmmuxLastUserInputAt ="),
  wakeSource.indexOf('      if (msg?.type === "h2w_schedule_durable_archive_retry")'),
) + "    }); } catch (error) { throw error; }";
const threadId = "123e4567-e89b-12d3-a456-426614174000";
const draft = "[mmmux wake] verification complete";
const providers = [
  {
    site: "grok",
    url: "https://grok.com/c/" + threadId,
    inputSelector: 'div.ProseMirror[role="textbox"][contenteditable="true"]',
    sendSelector: 'button[data-testid="chat-submit"]',
    stopSelector: 'button[aria-label*="Stop" i]',
  },
  {
    site: "perplexity",
    url: "https://www.perplexity.ai/search/example-thread",
    inputSelector: '.composer-editable[data-lexical-editor="true"][contenteditable="true"]',
    sendSelector: 'button[aria-label="Submit" i]',
    stopSelector: 'button[data-testid="stop-button"]',
  },
  {
    site: "notion",
    url: "https://app.notion.com/ai?threadId=" + threadId,
    inputSelector: '.content-editable-leaf-rtl[role="textbox"][contenteditable="true"]',
    sendSelector: '[data-testid="agent-chat-send-button"]',
    stopSelector: '[data-testid="agent-chat-stop-button"]',
  },
  {
    site: "deepseek",
    url: "https://chat.deepseek.com/a/chat/s/" + threadId,
    sessionId: threadId,
    home: "/",
    inputSelector: 'textarea[name="search"]',
    scopeSelector: '._020ab5b',
    sendSelector: '._52c986b:has(svg path[d^="M8.3125 0.980206C"])',
    stopSelector: '._52c986b:has(svg path[d^="M2 4.88C2 3.68009"])',
    textarea: true,
  },
  {
    site: "doubao",
    url: "https://www.doubao.com/chat/1234567890123456789",
    sessionId: "1234567890123456789",
    home: "/chat",
    inputSelector: '[data-testid="chat_input_input"] .tiptap[contenteditable="true"]',
    scopeSelector: '[data-testid="chat_input"]',
    sendSelector: 'button[data-testid="chat_input_send_button"]',
    stopSelector: '[data-testid="chat_input_local_break_button"]',
    emptyIdleSelector: '[data-testid="asr_btn"][data-state="inactive"]',
  },
];
const expandedProviders = providers.filter((provider) => provider.sessionId);

function scriptFor(url) {
  const match = new URL(url).origin + "/*";
  const scripts = manifest.content_scripts.filter((spec) => spec.matches.includes(match));
  assert.equal(scripts.length, 1, "one static script per Tier 2 origin");
  return scripts[0];
}

function setup(provider, {
  generating = false, composer = true, startsGeneratingOnInput = false,
  unknown = false, scopeBusy = false, unavailableSend = false, editWhileWaiting = false,
} = {}) {
  let sendCount = 0;
  let sendUnavailable = unavailableSend;
  let banner = null;
  let listen;
  const listeners = new Map();
  const emit = (type, event) => {
    for (const listener of listeners.get(type) || []) listener(event);
  };
  const send = {
    offsetParent: {}, getAttribute: (key) => key === "data-testid" ? "chat-submit" : null,
    classList: { contains: (cls) => cls === "ds-button--disabled" && sendUnavailable },
    get disabled() { return provider.site === "doubao" && sendUnavailable; },
    click() { sendCount += 1; },
  };
  const stop = {
    get offsetParent() { return generating ? {} : null; },
    getBoundingClientRect: () => ({ width: 0, height: 0 }),
    disabled: true, getAttribute: () => null,
  };
  const controls = (selectors) => selectors.split(", ").flatMap((selector) => {
    if (selector === provider.sendSelector && !unknown && (!provider.emptyIdleSelector || readDraft())) return [send];
    if (selector === provider.stopSelector && (provider.site === "doubao" || generating)) return [stop];
    if (selector === provider.emptyIdleSelector && !unknown && !readDraft()) return [send];
    return [];
  });
  const scope = {
    getAttribute: (key) => key === "aria-busy" && scopeBusy ? "true" : null,
    querySelector: (selector) => selector === '[data-testid="agent-chat-model-button"]' ? {} : null,
    querySelectorAll: controls,
  };
  const input = {
    offsetParent: {}, textContent: "", parentElement: { parentElement: scope },
    contains: (el) => el === input,
    closest: (selector) => selector === (provider.scopeSelector || '[class~="group/composer-row"]') ? scope : null,
    querySelector: () => null,
    focus() { document.activeElement = input; },
  };
  if (provider.textarea) input.value = "";
  const readDraft = () => provider.textarea ? input.value : input.textContent;
  const writeDraft = (text) => {
    if (provider.textarea) input.value = text;
    else input.textContent = text;
  };
  const genericInput = { ...input, textContent: "ordinary document block" };
  const document = {
    querySelectorAll(selector) {
      if (selector.split(", ").includes(provider.inputSelector)) return composer ? [input] : [];
      return controls(selector);
    },
    querySelector(selector) {
      return selector.includes("#prompt-textarea") ? genericInput : this.querySelectorAll(selector)[0] || null;
    },
    addEventListener(type, listener) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(listener);
    },
    execCommand(command, _ui, text) {
      assert.equal(command, "insertText");
      assert.equal(document.activeElement, input);
      emit("beforeinput", { target: input, isTrusted: true });
      writeDraft(text);
      emit("input", { target: input, isTrusted: true });
      if (startsGeneratingOnInput) generating = true;
      return true;
    },
    getElementById: () => null,
    createElement: () => ({ style: {}, setAttribute() {}, addEventListener() {}, append(...nodes) { this.children = nodes; } }),
    body: { appendChild(node) { banner = node.children[0].textContent; } },
  };
  const location = new URL(provider.url);
  let now = 3000;
  const context = vm.createContext({
    URL, document, location, window: {}, Date: { now: () => now },
    setTimeout(resolve, delay) {
      now += delay;
      if (editWhileWaiting) {
        emit("beforeinput", { target: input, isTrusted: true });
        sendUnavailable = false;
      }
      resolve();
    },
    chrome: { runtime: { onMessage: { addListener(fn) { listen = fn; } } } },
  });
  for (const file of scriptFor(provider.url).js.filter((file) => /^content\/(base|injector\/)/.test(file))) {
    vm.runInContext(read(file), context, { filename: file });
  }
  context.ADAPTER = context.window.__H2W_ADAPTER__;
  vm.runInContext(sharedDraftTracking + wakeListener, context, { filename: "wake.js" });
  return {
    adapter: context.ADAPTER,
    location, input, genericInput,
    readDraft, writeDraft, emit,
    get banner() { return banner; },
    get sends() { return sendCount; },
    probe: () => new Promise((resolve) => listen({ type: "mmmux_wake_probe_tab" }, {}, resolve)),
    deliver: (domAction, expectedUrl = provider.url, compactText = draft) => new Promise((resolve) => listen({
      type: "mmmux_wake_deliver", domAction, expectedUrl, compactText,
    }, {}, resolve)),
  };
}

test("user gets one static adapter on each Tier 2 origin | Given the packaged manifest | When matching the chat sites | Then the adapter loads between BaseAdapter and Wake and locale resources are accessible", () => {
  for (const [url, site] of [...providers.map(({ url, site }) => [url, site]), ["https://www.notion.so/ai", "notion"]]) {
    const script = scriptFor(url);
    assert.equal(script.run_at, "document_idle");
    assert.deepEqual(script.js.slice(0, 2), ["content/base.js", "content/injector/" + site + ".js"]);
    assert.equal(script.js.at(-1), "content/wake.js");
    assert.ok(manifest.web_accessible_resources.some((spec) => (
      spec.matches.includes(new URL(url).origin + "/*") && spec.resources.includes("locales/*.json")
    )));
  }
});

test("user keeps each WebChat wake tied to its conversation | Given Perplexity and Notion AI routes | When reading the adapter conversation identity | Then thread IDs survive tracking parameters and unrelated pages have no identity", () => {
  const perplexity = setup(providers[1]);
  perplexity.location.search = "?utm_source=example";
  assert.equal(perplexity.adapter.getConversationIdentity().sessionId, "example-thread");
  assert.equal(perplexity.adapter.getConversationKey(), providers[1].url);
  perplexity.location.pathname = "/settings";
  assert.equal(perplexity.adapter.getConversationKey(), null);

  const notion = setup(providers[2]);
  notion.location.searchParams.set("utm_source", "example");
  assert.equal(notion.adapter.getConversationIdentity().sessionId, threadId);
  assert.equal(notion.adapter.getConversationKey(), providers[2].url);
  notion.location.searchParams.append("threadId", threadId);
  assert.equal(notion.adapter.getConversationKey(), null);
  notion.location.href = "https://www.notion.so/ai/" + threadId;
  assert.equal(notion.adapter.getConversationIdentity().sessionId, threadId);
  notion.location.pathname = "/p/" + threadId;
  assert.equal(notion.adapter.getConversationKey(), null);
  assert.equal(notion.adapter.getInputEl(), null);
});

test("user keeps DeepSeek and Doubao wakes tied to the selected chat | Given home, thread, and unrelated URLs | When the adapter resolves the current conversation | Then the key identifies the chat and unsupported routes offer no composer", () => {
  for (const provider of expandedProviders) {
    const { adapter, location } = setup(provider);
    location.href = provider.url + "/?utm_source=example#footer";
    assert.equal(adapter.getConversationIdentity().sessionId, provider.sessionId);
    assert.equal(adapter.getConversationKey(), provider.url);
    location.pathname = provider.home;
    assert.equal(adapter.getConversationIdentity().sessionId, null);
    assert.equal(adapter.getConversationKey(), location.origin + provider.home);
    location.pathname = new URL(provider.url).pathname + "%2Fextra";
    assert.equal(adapter.getConversationKey(), null);
    assert.equal(adapter.getInputEl(), null);
    location.pathname = "/settings";
    assert.equal(adapter.getInputEl(), null);
  }
});

test("user gets a draft by default and a send only while idle | Given Tier 2 adapters and their composer controls | When Wake delivers in draft or auto-send mode | Then only explicit idle permits one click and late generation leaves a draft", async () => {
  for (const provider of providers) {
    const manual = setup(provider);
    assert.equal((await manual.probe()).isGenerating, false, provider.site);
    assert.equal((await manual.deliver("prefill_draft")).applied, "prefill_draft", provider.site);
    assert.equal(manual.readDraft(), draft);
    assert.equal(manual.sends, 0);

    const idle = setup(provider);
    assert.equal((await idle.deliver("insert_and_send")).applied, "insert_and_send", provider.site);
    assert.equal(idle.sends, 1);

    const busy = setup(provider, { generating: true });
    assert.equal((await busy.probe()).isGenerating, true, provider.site);
    assert.equal((await busy.deliver("insert_and_send")).applied, "banner_only", provider.site);
    assert.equal(busy.sends, 0);
    assert.equal(busy.readDraft(), "");

    const late = setup(provider, { startsGeneratingOnInput: true });
    assert.equal((await late.deliver("insert_and_send")).applied, "prefill_draft", provider.site);
    assert.equal(late.sends, 0);
    assert.equal(late.readDraft(), draft);
  }
});

test("user keeps unrelated editors and changed routes untouched | Given a missing composer, unknown generation state, or changed URL | When Wake attempts delivery | Then it never clicks Send or writes to a document editor", async () => {
  for (const provider of providers) {
    const noComposer = setup(provider, { composer: false });
    assert.equal((await noComposer.probe()).composerEmpty, false);
    assert.equal((await noComposer.deliver("prefill_draft")).applied, "banner_only");
    assert.equal(noComposer.genericInput.textContent, "ordinary document block");
    assert.equal(noComposer.banner, draft);

    const unknown = setup(provider, { unknown: true });
    assert.equal((await unknown.probe()).isGenerating, undefined);
    assert.equal((await unknown.deliver("insert_and_send")).applied, "banner_only");
    assert.equal(unknown.sends, 0);

    const moved = setup(provider);
    moved.location.searchParams.set("threadId", "changed");
    assert.equal((await moved.deliver("prefill_draft")).reason, "session_url_changed");
    assert.equal(moved.readDraft(), "");
  }
});

test("user keeps their draft during DeepSeek and Doubao wakes | Given existing text, an active IME, or an edit while Send is unavailable | When Wake attempts to insert and send | Then the editor keeps the draft and no Send button is clicked", async () => {
  for (const provider of expandedProviders) {
    for (const userDraft of ["my draft", " "]) {
      const existing = setup(provider);
      existing.writeDraft(userDraft);
      assert.equal((await existing.probe()).composerEmpty, false);
      assert.equal((await existing.deliver("prefill_draft")).applied, "banner_only");
      assert.equal(existing.readDraft(), userDraft);
      assert.equal(existing.sends, 0);
    }

    const composing = setup(provider);
    composing.emit("compositionstart", { target: composing.input, isTrusted: true });
    assert.equal((await composing.probe()).userTyping, true);
    assert.equal((await composing.deliver("insert_and_send")).applied, "banner_only");
    assert.equal(composing.readDraft(), "");
    assert.equal(composing.sends, 0);

    const edited = setup(provider, { unavailableSend: true, editWhileWaiting: true });
    assert.equal((await edited.deliver("insert_and_send")).applied, "prefill_draft");
    assert.equal(edited.readDraft(), draft);
    assert.equal(edited.sends, 0);
  }
});

test("user receives a routed receipt in DeepSeek and Doubao | Given the eight-provider Wake Router and a scoped tab binding | When a receipt arrives or the tab switches threads | Then only the bound idle composer can autosend and a busy composer keeps a draft", async () => {
  assert.equal(WAKE_SUPPORTED_PROVIDERS.length, 8);
  for (const provider of expandedProviders) {
    const { site, url } = provider;
    assert.ok(WAKE_SUPPORTED_PROVIDERS.includes(site));
    assert.ok(WAKE_SCOPED_PROVIDERS.includes(site));
    const state = createWakeRouterState();
    const runId = "run_example";
    const tabId = 42;
    assert.equal(bindRunControllerTab(state, { runId, tabId, url: url.replace("https:", "http:") }).ok, false);
    const bound = bindRunControllerTab(state, { runId, tabId, url, mode: WAKE_DELIVERY_MODES.AUTO_SEND_WHEN_IDLE });
    assert.equal(bound.binding.provider, site);
    const event = { event_id: "wake_example", run_id: runId, compact_summary: "verification complete" };
    const idle = setup(provider);
    const idleSnapshot = { tabId, ...await idle.probe() };
    const switchedUrl = url.replace(provider.sessionId, "1234");
    assert.equal(routeWakeEventToTab(state, event, { ...idleSnapshot, url: switchedUrl }).reason, "controller_tab_mismatch");
    const receipt = routeWakeEventToTab(state, event, idleSnapshot);
    assert.equal(receipt.domAction, "insert_and_send");
    assert.match(receipt.compactText, /^\[mmmux wake\] event=wake_example /);
    assert.equal((await idle.deliver(receipt.domAction, url, receipt.compactText)).applied, "insert_and_send");
    assert.equal(idle.sends, 1);

    const busy = setup(provider, { scopeBusy: true });
    const busySnapshot = { tabId, ...await busy.probe() };
    assert.equal(busySnapshot.isGenerating, true);
    const deferred = routeWakeEventToTab(state, { ...event, event_id: "wake_busy" }, busySnapshot);
    assert.equal(deferred.status, "skipped_busy");
    assert.equal((await busy.deliver(deferred.domAction, url, deferred.compactText)).applied, "prefill_draft");
    assert.equal(busy.readDraft(), deferred.compactText);
    assert.equal(busy.sends, 0);
  }
});
