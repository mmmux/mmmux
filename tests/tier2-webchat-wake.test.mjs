import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const extension = new URL("../extension/", import.meta.url);
const read = (file) => readFileSync(new URL(file, extension), "utf8");
const manifest = JSON.parse(read("manifest.json"));
const wakeSource = read("content/wake.js");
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
];

function scriptFor(url) {
  const match = new URL(url).origin + "/*";
  const scripts = manifest.content_scripts.filter((spec) => spec.matches.includes(match));
  assert.equal(scripts.length, 1, "one static script per Tier 2 origin");
  return scripts[0];
}

function setup(provider, { generating = false, composer = true, startsGeneratingOnInput = false, unknown = false } = {}) {
  let sendCount = 0;
  let banner = null;
  let listen;
  const send = { offsetParent: {}, getAttribute: (key) => key === "data-testid" ? "chat-submit" : null,
    click() { sendCount += 1; } };
  const stop = { offsetParent: {}, disabled: true, getAttribute: () => null };
  const controls = (selectors) => selectors.split(", ").flatMap((selector) => {
    if (selector === provider.sendSelector && !unknown) return [send];
    if (selector === provider.stopSelector && generating) return [stop];
    return [];
  });
  const scope = {
    getAttribute: () => null,
    querySelector: (selector) => selector === '[data-testid="agent-chat-model-button"]' ? {} : null,
    querySelectorAll: controls,
  };
  const input = {
    offsetParent: {}, textContent: "", parentElement: { parentElement: scope },
    contains: (el) => el === input,
    closest: (selector) => selector === '[class~="group/composer-row"]' ? scope : null,
    focus() { document.activeElement = input; },
  };
  const genericInput = { ...input, textContent: "ordinary document block" };
  const document = {
    querySelectorAll(selector) {
      if (selector === provider.inputSelector) return composer ? [input] : [];
      return controls(selector);
    },
    querySelector(selector) {
      return selector.includes("#prompt-textarea") ? genericInput : this.querySelectorAll(selector)[0] || null;
    },
    addEventListener() {},
    execCommand(command, _ui, text) {
      assert.equal(command, "insertText");
      assert.equal(document.activeElement, input);
      input.textContent = text;
      if (startsGeneratingOnInput) generating = true;
      return true;
    },
    getElementById: () => null,
    createElement: () => ({ style: {}, setAttribute() {}, addEventListener() {}, append(...nodes) { this.children = nodes; } }),
    body: { appendChild(node) { banner = node.children[0].textContent; } },
  };
  const location = new URL(provider.url);
  const context = vm.createContext({
    URL, document, location, window: {}, setTimeout,
    chrome: { runtime: { onMessage: { addListener(fn) { listen = fn; } } } },
  });
  for (const file of scriptFor(provider.url).js.filter((file) => /^content\/(base|injector\/)/.test(file))) {
    vm.runInContext(read(file), context, { filename: file });
  }
  context.ADAPTER = context.window.__H2W_ADAPTER__;
  vm.runInContext(wakeListener, context, { filename: "wake.js" });
  return {
    adapter: context.ADAPTER,
    location, input, genericInput,
    get banner() { return banner; },
    get sends() { return sendCount; },
    probe: () => new Promise((resolve) => listen({ type: "mmmux_wake_probe_tab" }, {}, resolve)),
    deliver: (domAction, expectedUrl = provider.url) => new Promise((resolve) => listen({
      type: "mmmux_wake_deliver", domAction, expectedUrl, compactText: draft,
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

test("user gets a draft by default and a send only while idle | Given the three Tier 2 adapters and their composer controls | When Wake delivers in draft or auto-send mode | Then only explicit idle permits one click and late generation leaves a draft", async () => {
  for (const provider of providers) {
    const manual = setup(provider);
    assert.equal((await manual.probe()).isGenerating, false, provider.site);
    assert.equal((await manual.deliver("prefill_draft")).applied, "prefill_draft", provider.site);
    assert.equal(manual.input.textContent, draft);
    assert.equal(manual.sends, 0);

    const idle = setup(provider);
    assert.equal((await idle.deliver("insert_and_send")).applied, "insert_and_send", provider.site);
    assert.equal(idle.sends, 1);

    const busy = setup(provider, { generating: true });
    assert.equal((await busy.probe()).isGenerating, true, provider.site);
    assert.equal((await busy.deliver("insert_and_send")).applied, "banner_only", provider.site);
    assert.equal(busy.sends, 0);
    assert.equal(busy.input.textContent, "");

    const late = setup(provider, { startsGeneratingOnInput: true });
    assert.equal((await late.deliver("insert_and_send")).applied, "prefill_draft", provider.site);
    assert.equal(late.sends, 0);
    assert.equal(late.input.textContent, draft);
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
    assert.equal(moved.input.textContent, "");
  }
});
