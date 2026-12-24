import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const rootDir = resolve(import.meta.dirname, "..");
const wakeSource = readFileSync(resolve(rootDir, "extension/content/wake.js"), "utf8");
const geminiAdapterSource = readFileSync(resolve(rootDir, "extension/content/injector/gemini.js"), "utf8");

function sliceBetween(src, startMarker, endMarker) {
  const start = src.indexOf(startMarker);
  assert.ok(start >= 0, `missing start marker: ${startMarker}`);
  const end = src.indexOf(endMarker, start);
  assert.ok(end > start, `missing end marker: ${endMarker}`);
  return src.slice(start, end);
}

function buildSharedWakeHarness(opts = {}) {
  const composerFnSlice = sliceBetween(
    wakeSource,
    "function composerHasSameWake(text) {",
    "  let composerEditRevision = 0;",
  );
  const performWakeSlice = sliceBetween(
    wakeSource,
    "async function performWake(data) {",
    "\n  // ---- Delivery confirmation",
  );
  const actuationSlice = sliceBetween(
    wakeSource,
    "async function performBrowserActuationCommand(command) {",
    "\n    evidence.command_accepted = true;",
  );

  const state = {
    inputText: opts.initialText ?? "",
    textNodeData: opts.initialText ?? "",
    clearComposerCalls: 0,
    clearDraftCalls: 0,
    ensureCommittedCalls: 0,
    submitCalls: 0,
    lastWakeNorm: "",
    lastWakeAt: 0,
    lastFailedWakeNorm: opts.lastFailedWakeNorm ?? "",
    lastUncertainNorm: "",
    lastUncertainAt: 0,
    wakeInFlight: false,
    activeWakeSiteEpoch: null,
  };

  const factory = new Function(
    "state",
    `
    const normText = (s) => String(s || "").replace(/[\\u00a0\\ufeff\\u200b-\\u200d\\u2060]/g, " ").replace(/\\s+/g, " ").trim();
    const canonicalAcceptanceText = normText;
    const isHerdrWakeComposerText = (s) => normText(s).startsWith("[mmmux-wake]");
    const wait = async () => {};
    const document = { hidden: false };
    const textNode = {
      nodeType: 3,
      get data() { return state.textNodeData; },
      remove() { state.textNodeData = ""; state.inputText = ""; },
    };
    const inputEl = {
      get childNodes() { return state.textNodeData ? [textNode] : []; },
      get innerText() { return state.inputText; },
      get textContent() { return state.inputText; },
      style: { opacity: "" },
    };
    const ADAPTER = {
      name: "chatgpt",
      needsMainWorldInsert: ${opts.needsMainWorldInsert !== false},
      policy: { boundedSingleShotSubmit: true },
      getInputEl: () => inputEl,
      getConversationKey: () => "https://chatgpt.com/c/shared-test",
      getComposerTextWithoutAppPills: () => state.inputText,
      inputHasContent: () => normText(state.inputText) !== "",
      fillInput: (t) => { state.inputText = t; state.textNodeData = t; },
    };
    const composerTextRaw = () => state.inputText;
    const composerNorm = () => normText(composerTextRaw());
    const mainWorldCommitted = () => false;
    let lastWakeNorm = state.lastWakeNorm;
    let lastWakeAt = state.lastWakeAt;
    let lastFailedWakeNorm = state.lastFailedWakeNorm;
    let uncertainSubmitWakeNorm = "";
    let wakeInFlight = false;
    let activeWakeSiteEpoch = null;
    const isWakeCurrent = () => true;
    const runtimeAlive = () => true;
    const currentHerdrRequiredApps = () => [];
    const hadActuationGuard = false;
    const previousActuationGuard = undefined;
    const isTurnInProgress = () => false;
    const isComposerGenerating = () => false;
    const composerBusyReason = () => null;
    const findSendButton = () => null;
    const waitForComposerIdle = async () => true;
    const startPermissionWatch = () => {};
    const noteWakeResult = (n, ok) => { if (ok) lastFailedWakeNorm = ""; else if (n) lastFailedWakeNorm = n; };
    const hasRecentUncertainSubmit = () => false;
    const noteUncertainSubmit = () => {};
    const clearUncertainSubmit = () => {};
    const clearComposer = async (expectedDraftText = null) => {
      state.clearComposerCalls += 1;
      state.lastClearExpected = expectedDraftText;
      if (state.mutateDuringClearGuard) {
        state.inputText = state.mutateDuringClearGuard;
        state.textNodeData = state.mutateDuringClearGuard;
      }
      if (typeof expectedDraftText === "string" && canonicalAcceptanceText(composerTextRaw()) !== canonicalAcceptanceText(expectedDraftText)) {
        return { ok: false, blocked: "user-typing" };
      }
      state.inputText = "";
      state.textNodeData = "";
      return { ok: true };
    };
    const clearAutomationDraft = async () => {
      state.clearDraftCalls += 1;
      state.inputText = "";
      state.textNodeData = "";
      return "cleared";
    };
    const ensureCommitted = async (text) => {
      state.ensureCommittedCalls += 1;
      if (${opts.commitFails === true}) {
        if (${Boolean(opts.onCommitFailText)}) {
          state.textNodeData = ${JSON.stringify(opts.onCommitFailText ?? "")};
          state.inputText = state.textNodeData;
        }
        return false;
      }
      state.inputText = text;
      state.textNodeData = text;
      return true;
    };
    const submitChatGptOnce = async () => {
      state.submitCalls += 1;
      return { ok: false, attempted: false, error: "send-button-missing" };
    };
    const submit = async () => {
      state.submitCalls += 1;
      return false;
    };
    const providerAcceptanceDigests = async (text) => ({
      accepted_user_text_sha256: "raw:" + normText(text),
      accepted_user_text_canonical_sha256: "canon:" + normText(text),
    });
    const fetchChatGptConversationSnapshot = async () => ({
      ok: true,
      userMessageId: "user-1",
      userText: "prior",
    });
    const chatGptDispatchBaselineRejectionReason = () => "missing-baseline";
    const providerMessageSnapshot = () => ({ messageId: "user-1", count: 1 });
    const browserRejectedEvidence = (ev, code) => ({ ...ev, rejected: true, result: { error: code } });
    const browserUnavailableEvidence = (ev, code) => ({ ...ev, resource_available: false, result: { error: code } });
    const composerBusyProbe = () => ({ busy: true });
    const makeUncertainIdentityEvidence = (err) => ({ command_accepted: true, resource_available: true, rejected: false, result: { error: err } });
    const providerCanonicalConversationObserved = () => true;
    const observeBrowserResultSettlement = async () => true;
    const isActuationCurrent = () => true;
    const recheckActuationIdentity = async () => ({ ok: true });
    const actuationGuard = {
      verify: async () => ({ ok: true }),
      identityInvalidated: false,
      failureKind: null,
    };
    const readBrowserCommandEnvelope = (cmd) => ({
      message: cmd.params.message,
      requiredApps: [],
      expectedGeneration: cmd.expected_generation,
      creatingSession: false,
      reasonPrefix: "browser_dispatch",
      evidence: { command_accepted: false, resource_available: true, rejected: false, result: {} },
    });
    ${composerFnSlice}
    ${performWakeSlice}
    return {
      composerHasSameWake,
      isExtensionStaleComposer,
      performWake,
      runActuation: async (message) => {
        const params = { message, recoverable_automation_draft_sha256s: [] };
        const command = { operation: "mmmux.browser_dispatch.submit", expected_generation: 1, params };
        const siteEpoch = 1;
        const { requiredApps, expectedGeneration, creatingSession, reasonPrefix, evidence } = readBrowserCommandEnvelope(command);
        ${actuationSlice.slice(actuationSlice.indexOf("let result;"))}
      },
    };
    `,
  );

  return { state, api: factory(state) };
}

test("user keeps partial draft intact when insert fails on shared adapters | Given a ChatGPT-like composer holding user text containing the outgoing text as a substring | When MAIN-world insert fails with !committedOk | Then zero substring text nodes are removed and inserted is false", async () => {
  const { state, api } = buildSharedWakeHarness({
    initialText: "",
    commitFails: true,
    onCommitFailText: "keep my prefix retry me suffix",
  });
  const res = await api.performWake({ template: "retry me", browserActuation: false });
  assert.equal(res.ok, false);
  assert.equal(res.error, "insert-failed");
  assert.equal(res.inserted, false);
  assert.equal(state.textNodeData, "keep my prefix retry me suffix");
});

test("user rejects substring matches in composerHasSameWake and isExtensionStaleComposer | Given shared wake helpers with a partial or extended composer draft | When checking exact wake or stale failed draft equality | Then substring overlaps return false and only exact canonical matches return true", () => {
  const { state, api } = buildSharedWakeHarness({
    initialText: "hello world extra user notes",
    lastFailedWakeNorm: "hello world",
  });
  assert.equal(api.composerHasSameWake("hello world"), false);
  assert.equal(api.isExtensionStaleComposer("hello world extra user notes"), false);

  state.inputText = "  hello   world  ";
  assert.equal(api.composerHasSameWake("hello world"), true);
  assert.equal(api.isExtensionStaleComposer("hello world"), true);
});

test("user does not clear matching user draft during bounded browser actuation | Given non-Gemini browser_dispatch.submit where the user already typed the same message | When performWake and performBrowserActuationCommand run | Then performWake blocks user-typing with zero clears and clearAutomationDraft is not called", async () => {
  const { state, api } = buildSharedWakeHarness({ initialText: "same human draft" });
  const wakeRes = await api.performWake({ template: "same human draft", browserActuation: true });
  assert.equal(wakeRes.ok, false);
  assert.equal(wakeRes.blocked, "user-typing");
  assert.equal(wakeRes.inserted, undefined);
  assert.equal(state.clearComposerCalls, 0);
  assert.equal(state.submitCalls, 0);
  assert.equal(state.inputText, "same human draft");
});

test("user still clears failed automation draft after real insertion on shared adapters | Given non-Gemini performWake inserts the message and then fails submit | When performBrowserActuationCommand handles the failed submit | Then inserted is true and clearAutomationDraft runs", async () => {
  const { state, api } = buildSharedWakeHarness({ initialText: "" });
  const ev = await api.runActuation("fresh automation message");
  assert.equal(ev.rejected, true);
  assert.equal(ev.result?.error, "browser_dispatch_submit_failed");
  assert.equal(state.ensureCommittedCalls, 1);
  assert.equal(state.submitCalls, 1);
  assert.equal(state.clearDraftCalls, 1);
});

test("user prevents bogus registration on Gemini multi-account error page | Given a Gemini /u/1/app/... route with no hydrated conversation container | When checking GeminiAdapter hydration guard and wake.js registration gate | Then registration stays blocked and zero invalid session is registered", () => {
  assert.match(geminiAdapterSource, /requireHydratedConversationForRegistration:\s*true/);
  assert.match(geminiAdapterSource, /isConversationReadyForRegistration\(\)/);
  assert.match(wakeSource, /requireHydratedConversationForRegistration === true[\s\S]*!ADAPTER\.isConversationReadyForRegistration\(\)/);
  assert.match(wakeSource, /lastBrowserRegistrationStatus = "provider_readback_unavailable"/);
});

test("user preserves live edits made while clearComposer awaits guard verification | Given a stale failed wake draft where the user appends new text during async guard verification | When clearComposer re-verifies expectedDraftText after verifyActiveActuationGuard | Then clearing aborts with user-typing and zero MAIN-world or textarea writes occur", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  let mainWorldCalls = 0;
  let liveText = "[mmmux-wake] stale prompt";
  const runClear = new Function(
    "hooks",
    `
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => hooks.getText();
    const verifyActiveActuationGuard = async () => {
      hooks.onAwaitGuard();
      return { ok: true };
    };
    const liveEl = { id: "composer-a", isConnected: true };
    const ADAPTER = {
      needsMainWorldInsert: true,
      policy: { exactComposerMatch: false },
      getInputEl: () => liveEl,
      getConversationKey: () => "https://chatgpt.com/c/shared-test",
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    const insertMainWorld = async (_t, _sel, _focus, extra) => {
      hooks.onMainWorld(extra);
      return { ok: true, committed: true, clearOpId: extra?.clearOpId };
    };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )({
    getText: () => liveText,
    onAwaitGuard: () => { liveText = "[mmmux-wake] stale prompt plus user edit"; },
    onMainWorld: () => { mainWorldCalls += 1; },
  });

  const snap = runClear.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale prompt", siteEpoch: 1 });
  const outcome = await runClear.clearComposer(snap);
  assert.equal(outcome.ok, false);
  assert.equal(outcome.blocked, "user-typing");
  assert.equal(mainWorldCalls, 0);
  assert.equal(liveText, "[mmmux-wake] stale prompt plus user edit");
});

test("user aborts clear when composer element swaps with identical text | Given a stale failed draft on element A while element B with identical text replaces it during async guard check | When clearComposer runs | Then clearing aborts with composer-element-changed and zero main-world writes occur", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  let mainWorldCalls = 0;
  const elA = { id: "composer-a", isConnected: true };
  const elB = { id: "composer-b", isConnected: true };
  let activeEl = elA;
  const runClear = new Function(
    "hooks",
    `
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => "[mmmux-wake] identical text";
    const verifyActiveActuationGuard = async () => {
      hooks.onAwaitGuard();
      return { ok: true };
    };
    const ADAPTER = {
      needsMainWorldInsert: true,
      policy: { exactComposerMatch: false },
      getInputEl: () => hooks.getEl(),
      getConversationKey: () => "https://chatgpt.com/c/shared-test",
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    const insertMainWorld = async () => {
      hooks.onMainWorld();
      return { ok: true };
    };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )({
    getEl: () => activeEl,
    onAwaitGuard: () => { activeEl = elB; },
    onMainWorld: () => { mainWorldCalls += 1; },
  });

  const snap = runClear.captureComposerDraftSnapshot({
    exactText: "[mmmux-wake] identical text",
    siteEpoch: 1,
    el: elA,
  });
  const outcome = await runClear.clearComposer(snap);
  assert.equal(outcome.ok, false);
  assert.equal(outcome.blocked, "composer-element-changed");
  assert.equal(mainWorldCalls, 0);
});

test("user aborts clear and insert when main-world selector or receipt is missing | Given a MAIN-world adapter where selector is missing or insertMainWorld returns no ok receipt | When clearComposer runs | Then clearing fails closed without reporting success", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  const el = { id: "composer-a", isConnected: true };
  const makeRunner = ({ selector, mwResponse }) => new Function(
    `
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => "[mmmux-wake] stale prompt";
    const verifyActiveActuationGuard = async () => ({ ok: true });
    const el = ${JSON.stringify(el)};
    const ADAPTER = {
      needsMainWorldInsert: true,
      policy: { exactComposerMatch: false },
      getInputEl: () => el,
      getConversationKey: () => "https://chatgpt.com/c/shared-test",
      getWatchMainWorldSelector: () => ${JSON.stringify(selector)},
    };
    const insertMainWorld = async () => (${JSON.stringify(mwResponse)});
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )();

  const r1 = makeRunner({ selector: null, mwResponse: { ok: true } });
  const missingSelector = await r1.clearComposer(r1.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale prompt", siteEpoch: 1 }));
  assert.equal(missingSelector.ok, false);
  assert.equal(missingSelector.blocked, "main-world-selector-missing");

  const r2 = makeRunner({ selector: "#prompt-textarea", mwResponse: {} });
  const missingReceipt = await r2.clearComposer(r2.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale prompt", siteEpoch: 1 }));
  assert.equal(missingReceipt.ok, false);
  assert.equal(missingReceipt.blocked, "main-world-clear-unconfirmed");

  const r3 = makeRunner({
    selector: "#prompt-textarea",
    mwResponse: { ok: true, committed: true, clearOpId: "h2w_clr_wrong_op" },
  });
  const mismatchedOpId = await r3.clearComposer(r3.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale prompt", siteEpoch: 1 }));
  assert.equal(mismatchedOpId.ok, false);
  assert.equal(mismatchedOpId.blocked, "main-world-clear-unconfirmed");
});

test("user blocks main-world clear before mutation when element swaps or target is missing | Given a bound composer element replaced by a new same-text node after content-script dispatch or initially absent | When clearComposer and h2wMainWorldInsertText run | Then zero DOM mutation occurs on the replacement element and receipts correlate by clearOpId", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  const bgSource = readFileSync(resolve(rootDir, "extension/background.js"), "utf8");
  const fenceSlice = sliceBetween(
    bgSource,
    "function buildMainWorldIdentityFence(msg, tabId) {",
    "\n// Must remain self-contained for chrome.scripting.executeScript",
  );
  const mwInsertSlice = sliceBetween(
    bgSource,
    "async function h2wMainWorldInsertText(text, selector, append) {",
    "\n// Commit a contenteditable fill",
  );

  // Case 1: initial getInputEl() is null -> stops immediately with composer-missing (never calls MAIN world)
  let mwCallsOnNull = 0;
  const runNullClear = new Function(
    "onMw",
    `
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const verifyActiveActuationGuard = async () => ({ ok: true });
    const canonicalAcceptanceText = (s) => String(s || "").trim();
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => "[mmmux-wake] stale";
    const ADAPTER = {
      needsMainWorldInsert: true,
      getInputEl: () => null,
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    const insertMainWorld = async () => { onMw(); return { ok: true }; };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )(() => { mwCallsOnNull += 1; });
  const nullSnap = runNullClear.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale", siteEpoch: 1, el: null });
  const nullRes = await runNullClear.clearComposer(nullSnap);
  assert.equal(nullRes.ok, false);
  assert.equal(nullRes.blocked, "composer-missing");
  assert.equal(mwCallsOnNull, 0);

  // Case 2: element swaps AFTER content-script guard check, right before MAIN-world write executes
  const buildFence = new Function(`${fenceSlice}
return buildMainWorldIdentityFence;`)();
  const makeEl = (id, initialText) => {
    const attrs = new Map();
    let text = initialText;
    return {
      id,
      isConnected: true,
      offsetParent: {},
      get innerText() { return text; },
      set innerText(v) { text = v; },
      get textContent() { return text; },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      focus() {},
      dispatchEvent() { return true; },
    };
  };
  const originalEl = makeEl("orig", "[mmmux-wake] identical draft");
  const swappedEl = makeEl("swapped", "[mmmux-wake] identical draft");
  let livePageEl = originalEl;
  let execDeleteCount = 0;
  let liveHref = "https://chatgpt.com/c/conv-1";

  const runMainWorld = new Function(
    "ctx",
    `
    const location = { get href() { return ctx.getHref(); } };
    const window = { getSelection: () => ({ rangeCount: 1, removeAllRanges() {}, addRange() {} }) };
    const document = {
      documentElement: { getAttribute: (k) => (k === "data-h2w-site-epoch" ? "1" : null) },
      get activeElement() { return ctx.getLiveEl(); },
      querySelectorAll: () => [ctx.getLiveEl()],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: (cmd) => {
        if (cmd === "delete") {
          ctx.onDelete();
          ctx.getLiveEl().innerText = "";
        }
        return true;
      },
    };
    class InputEvent { constructor(t, o) { this.type = t; this.opts = o; } }
    ${mwInsertSlice}
    return h2wMainWorldInsertText;
    `,
  )({
    getHref: () => liveHref,
    getLiveEl: () => livePageEl,
    onDelete: () => { execDeleteCount += 1; },
  });

  const runClearWithSwap = new Function(
    "deps",
    `
    const location = { get href() { return deps.getHref(); } };
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => deps.getContentEl().innerText;
    const verifyActiveActuationGuard = async () => ({ ok: true });
    const ADAPTER = {
      name: "chatgpt",
      needsMainWorldInsert: true,
      getInputEl: () => deps.getContentEl(),
      getConversationKey: () => "https://chatgpt.com/c/conv-1",
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    const insertMainWorld = async (text, selector, append, extra) => {
      deps.beforeMainWorldExec();
      const fence = deps.buildFence({
        site: "chatgpt",
        text,
        clearMode: extra.clearMode,
        convKey: extra.expectedConvKey,
        expectedDraftText: extra.expectedDraftText,
        expectedClearBind: extra.expectedClearBind,
        expectedClearLease: extra.expectedClearLease,
        expectedDocHref: extra.expectedDocHref,
        expectedSiteEpoch: extra.expectedSiteEpoch,
        clearOpId: extra.clearOpId,
      }, 1);
      return deps.runMainWorld(text, selector, append, fence);
    };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  );

  // Subcase 2a: DOM node replaced with identical text while message crosses to MAIN world
  const clearSwap = runClearWithSwap({
    getHref: () => liveHref,
    getContentEl: () => originalEl,
    beforeMainWorldExec: () => { livePageEl = swappedEl; },
    buildFence,
    runMainWorld,
  });
  const swapOutcome = await clearSwap.clearComposer(
    clearSwap.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] identical draft", siteEpoch: 1, el: originalEl }),
  );
  assert.equal(swapOutcome.ok, false);
  assert.equal(swapOutcome.blocked, "composer-element-changed");
  assert.equal(execDeleteCount, 0);
  assert.equal(swappedEl.innerText, "[mmmux-wake] identical draft");
  assert.equal(originalEl.getAttribute("data-h2w-clear-bind"), null);

  // Subcase 2b: Bound original element still live & matching -> clears cleanly with correlated clearOpId
  livePageEl = originalEl;
  const clearValid = runClearWithSwap({
    getHref: () => liveHref,
    getContentEl: () => originalEl,
    beforeMainWorldExec: () => {},
    buildFence,
    runMainWorld,
  });
  const okOutcome = await clearValid.clearComposer(
    clearValid.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] identical draft", siteEpoch: 1, el: originalEl }),
  );
  assert.equal(okOutcome.ok, true);
  assert.equal(execDeleteCount, 1);
  assert.equal(originalEl.innerText, "");
});

test("user preserves draft when edit-and-retype, IME composition, focus mutation, or partial delete occurs | Given continuous composerEditRevision and post-focus MAIN-world verification | When snapshot is missing, user edits and re-types identical text, focus mutates text, or delete leaves partial residue | Then zero selectAll or substring retries run and drafts stay intact", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  const bgSource = readFileSync(resolve(rootDir, "extension/background.js"), "utf8");
  const mwInsertSlice = sliceBetween(
    bgSource,
    "async function h2wMainWorldInsertText(text, selector, append) {",
    "\n// Commit a contenteditable fill",
  );

  // 1. Missing pinned snapshot fails closed; edit-and-retype increments composerEditRevision -> blocked
  const listeners = new Map();
  let mwCalled = 0;
  let liveText = "[mmmux-wake] same text";
  const el = { id: "composer-a", isConnected: true, setAttribute() {}, removeAttribute() {} };
  const harness = new Function(
    "hooks",
    `
    const document = {
      addEventListener: (evt, fn) => hooks.listeners.set(evt, fn),
    };
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 0;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => hooks.getText();
    const verifyActiveActuationGuard = async () => ({ ok: true });
    const ADAPTER = {
      needsMainWorldInsert: true,
      getInputEl: () => hooks.el,
      getConversationKey: () => "https://chatgpt.com/c/conv-1",
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    const insertMainWorld = async () => { hooks.onMw(); return { ok: true, committed: true }; };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )({ listeners, el, getText: () => liveText, onMw: () => { mwCalled += 1; } });

  const missingSnap = await harness.clearComposer();
  assert.equal(missingSnap.ok, false);
  assert.equal(missingSnap.blocked, "missing-pinned-snapshot");

  const snap = harness.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] same text", siteEpoch: 0, el });
  // User edits and re-types identical text -> composerEditRevision increments
  listeners.get("input")({ isComposing: false });
  const editedSameText = await harness.clearComposer(snap);
  assert.equal(editedSameText.ok, false);
  assert.equal(editedSameText.blocked, "user-typing");
  assert.equal(mwCalled, 0);

  // 2. MAIN-world focus() mutates draft synchronously -> aborts with focus-mutated-draft and 0 deletes
  const execCalls = [];
  const focusMutatedEl = {
    isConnected: true,
    offsetParent: {},
    innerText: "[mmmux-wake] old",
    textContent: "[mmmux-wake] old",
    getAttribute: (k) => (k === "data-h2w-clear-bind" || k === "data-h2w-clear-lease" ? "op_focus_1" : null),
    focus() {
      this.innerText = "user focus-restored text";
      this.textContent = "user focus-restored text";
    },
    dispatchEvent() { return true; },
  };
  const mwFocusRunner = new Function(
    "ctx",
    `
    const location = { href: "https://chatgpt.com/c/conv-1" };
    const window = { getSelection: () => ({ rangeCount: 1, removeAllRanges() {}, addRange() {} }) };
    const document = {
      documentElement: { getAttribute: (k) => (k === "data-h2w-site-epoch" ? "1" : null) },
      activeElement: ctx.el,
      addEventListener() {},
      removeEventListener() {},
      querySelectorAll: () => [ctx.el],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: (cmd) => { ctx.execCalls.push(cmd); return true; },
    };
    class InputEvent { constructor(t, o) { this.type = t; this.opts = o; } }
    ${mwInsertSlice}
    return h2wMainWorldInsertText;
    `,
  )({ el: focusMutatedEl, execCalls });

  const focusRes = await mwFocusRunner("", "#prompt-textarea", false, {
    site: "chatgpt",
    clearMode: true,
    expectedConvKey: "https://chatgpt.com/c/conv-1",
    expectedDocHref: "https://chatgpt.com/c/conv-1",
    expectedSiteEpoch: 1,
    expectedClearBind: "op_focus_1",
    expectedClearLease: "op_focus_1",
    clearOpId: "op_focus_1",
    h2wClearLease: "op_focus_1",
    expectedDraftText: "[mmmux-wake] old",
  });
  assert.equal(focusRes.ok, false);
  assert.equal(focusRes.committed, false);
  assert.equal(focusRes.blocked, "focus-mutated-draft");
  assert.deepEqual(execCalls, []);

  // 3. Partial delete residue -> zero selectAll, zero retry, returns clear-incomplete-or-mutated
  const partialExecCalls = [];
  const partialEl = {
    isConnected: true,
    offsetParent: {},
    innerText: "abc",
    textContent: "abc",
    getAttribute: (k) => (k === "data-h2w-clear-bind" || k === "data-h2w-clear-lease" ? "op_part_1" : null),
    focus() {},
    dispatchEvent() { return true; },
  };
  const mwPartialRunner = new Function(
    "ctx",
    `
    const location = { href: "https://chatgpt.com/c/conv-1" };
    const window = { getSelection: () => ({ rangeCount: 1, removeAllRanges() {}, addRange() {} }) };
    const document = {
      documentElement: { getAttribute: (k) => (k === "data-h2w-site-epoch" ? "0" : null) },
      activeElement: ctx.el,
      addEventListener() {},
      removeEventListener() {},
      querySelectorAll: () => [ctx.el],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: (cmd) => {
        ctx.partialExecCalls.push(cmd);
        if (cmd === "delete") { ctx.el.innerText = "a"; ctx.el.textContent = "a"; }
        return true;
      },
    };
    class InputEvent { constructor(t, o) { this.type = t; this.opts = o; } }
    ${mwInsertSlice}
    return h2wMainWorldInsertText;
    `,
  )({ el: partialEl, partialExecCalls });

  const partialRes = await mwPartialRunner("", "#prompt-textarea", false, {
    site: "chatgpt",
    clearMode: true,
    expectedConvKey: "https://chatgpt.com/c/conv-1",
    expectedDocHref: "https://chatgpt.com/c/conv-1",
    expectedSiteEpoch: 0,
    expectedClearBind: "op_part_1",
    expectedClearLease: "op_part_1",
    clearOpId: "op_part_1",
    expectedDraftText: "abc",
  });
  assert.equal(partialRes.ok, false);
  assert.equal(partialRes.committed, false);
  assert.equal(partialRes.blocked, "clear-incomplete-or-mutated");
  assert.deepEqual(partialExecCalls, ["delete"]);
  assert.equal(partialEl.innerText, "a");
});

test("user enforces cross-world clear lease revocation, self-write op attribution, and fail-closed missing-clear-fence | Given continuous data-h2w-clear-lease and data-h2w-self-write-op | When compositionstart fires across worlds, self-write input bubbles cleanly, or 3-arg empty fill runs | Then compositionstart aborts with lease-revoked-by-user-edit, self-write preserves editRevision, and 3-arg empty fill fails closed", async () => {
  const clearFnSlice = sliceBetween(
    wakeSource,
    "  let composerEditRevision = 0;",
    "\n  function removeQueuedInsertButton()",
  );
  const bgSource = readFileSync(resolve(rootDir, "extension/background.js"), "utf8");
  const mwInsertSlice = sliceBetween(
    bgSource,
    "async function h2wMainWorldInsertText(text, selector, append) {",
    "\n// Commit a contenteditable fill",
  );

  const makeRichEl = (initialText) => {
    const attrs = new Map();
    return {
      isConnected: true,
      offsetParent: {},
      innerText: initialText,
      textContent: initialText,
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      focus() {},
      dispatchEvent(evt) {
        if (evt?.type === "input") this._onInput?.(evt);
        return true;
      },
    };
  };

  // Case A: 3-arg empty fill and null identityFence fail closed with missing-clear-fence
  const noFenceRunner = new Function(
    "el",
    `
    const location = { href: "https://chatgpt.com/c/conv-1" };
    const window = { getSelection: () => ({ rangeCount: 1, removeAllRanges() {}, addRange() {} }) };
    const document = {
      documentElement: { getAttribute: () => "0" },
      activeElement: el,
      querySelectorAll: () => [el],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: () => { throw new Error("execCommand must not run without clearMode fence"); },
    };
    class InputEvent { constructor(t, o) { this.type = t; this.opts = o; } }
    ${mwInsertSlice}
    return h2wMainWorldInsertText;
    `,
  )(makeRichEl("user draft"));
  const threeArgRes = await noFenceRunner("", "#prompt-textarea", false);
  assert.equal(threeArgRes.ok, false);
  assert.equal(threeArgRes.blocked, "missing-clear-fence");
  const nullFenceRes = await noFenceRunner("", "#prompt-textarea", false, null);
  assert.equal(nullFenceRes.ok, false);
  assert.equal(nullFenceRes.blocked, "missing-clear-fence");

  // Case B: compositionstart between ISOLATED check and MAIN-world execution revokes lease
  const leaseEl = makeRichEl("[mmmux-wake] stale");
  const listeners = new Map();
  let mwDeleteCount = 0;
  const runCrossWorld = (targetEl, injectMidflightEvent) => new Function(
    "ctx",
    `
    const location = { href: "https://chatgpt.com/c/conv-1" };
    const window = { getSelection: () => ({ rangeCount: 1, removeAllRanges() {}, addRange() {} }) };
    const document = {
      documentElement: { getAttribute: (k) => (k === "data-h2w-site-epoch" ? "1" : null) },
      activeElement: ctx.el,
      addEventListener: (evt, fn) => ctx.listeners.set(evt, fn),
      removeEventListener() {},
      querySelectorAll: () => [ctx.el],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: (cmd) => {
        if (cmd === "delete") {
          ctx.onDelete();
          ctx.el.innerText = "";
          ctx.el.textContent = "";
        }
        return true;
      },
    };
    class InputEvent { constructor(t, o) { this.type = t; this.opts = o; } }
    const isWakeSiteRequestCurrent = () => true;
    const isExperimentalSiteEpochCurrent = () => true;
    const currentExperimentalSiteEpoch = () => 1;
    const canonicalAcceptanceText = (s) => String(s || "").trim().replace(/\\s+/g, " ");
    const normText = canonicalAcceptanceText;
    const composerTextRaw = () => ctx.el.innerText;
    const verifyActiveActuationGuard = async () => ({ ok: true });
    const ADAPTER = {
      name: "chatgpt",
      needsMainWorldInsert: true,
      getInputEl: () => ctx.el,
      getConversationKey: () => "https://chatgpt.com/c/conv-1",
      getWatchMainWorldSelector: () => "#prompt-textarea",
    };
    ${mwInsertSlice}
    const insertMainWorld = async (text, selector, append, extra) => {
      ctx.beforeMainWorld();
      return h2wMainWorldInsertText(text, selector, append, {
        site: "chatgpt",
        clearMode: extra.clearMode,
        expectedConvKey: extra.expectedConvKey,
        expectedDocHref: extra.expectedDocHref,
        expectedSiteEpoch: extra.expectedSiteEpoch,
        expectedClearBind: extra.expectedClearBind,
        expectedClearLease: extra.expectedClearLease,
        clearOpId: extra.clearOpId,
        expectedDraftText: extra.expectedDraftText,
      });
    };
    ${clearFnSlice}
    return { clearComposer, captureComposerDraftSnapshot };
    `,
  )({
    el: targetEl,
    listeners,
    onDelete: () => { mwDeleteCount += 1; },
    beforeMainWorld: () => injectMidflightEvent(listeners),
  });

  const compApi = runCrossWorld(leaseEl, (ls) => ls.get("compositionstart")({ isComposing: true }));
  const compSnap = compApi.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale", siteEpoch: 1, el: leaseEl });
  const compOutcome = await compApi.clearComposer(compSnap);
  assert.equal(compOutcome.ok, false);
  assert.equal(compOutcome.blocked, "lease-revoked-by-user-edit");
  assert.equal(mwDeleteCount, 0);
  assert.equal(leaseEl.innerText, "[mmmux-wake] stale");

  // Case C: clean self-write input event does NOT trigger false user-typing
  const cleanEl = makeRichEl("[mmmux-wake] stale");
  cleanEl._onInput = (evt) => listeners.get("input")?.({ target: cleanEl, isComposing: false, ...evt });
  const cleanApi = runCrossWorld(cleanEl, () => {});
  const cleanSnap = cleanApi.captureComposerDraftSnapshot({ exactText: "[mmmux-wake] stale", siteEpoch: 1, el: cleanEl });
  const cleanOutcome = await cleanApi.clearComposer(cleanSnap);
  assert.equal(cleanOutcome.ok, true);
  assert.equal(mwDeleteCount, 1);
  assert.equal(cleanEl.innerText, "");
});

test("user preserves user-typed mention prefix on trusted-input failure, isolates concurrent clear leases per element/opId, and supports fenced explicit empty rich-text fill | Given wake.js, browser-page-kernel.js, and background.js | When trusted-input fails with user prefix, two clearComposer calls overlap, or kernel fill('') runs | Then user text is preserved, concurrent leases never cross-revoke, and fenced empty fill succeeds while unfenced empty fill fails closed", async () => {
  // 1. 扩 1: trusted-input-unavailable with user-typed prefix ("@h") MUST NOT clear
  const gateStart = wakeSource.indexOf("  async function ensureRequiredComposerApps(requiredApps) {");
  const gateEnd = wakeSource.indexOf("\n  function captureSubmitAckBaseline(", gateStart);
  const clearSearchStart = wakeSource.indexOf("  async function clearAutomationSearch(app) {");
  const clearSearchEnd = wakeSource.indexOf("\n  async function clearAutomationDraft(", clearSearchStart);
  assert.ok(gateStart >= 0 && gateEnd > gateStart && clearSearchStart >= 0 && clearSearchEnd > clearSearchStart);

  let composerText = "";
  let clearCount = 0;
  let editRev = 0;
  const fakeInputEl = { isConnected: true };
  const fakeAdapter = {
    name: "chatgpt",
    needsMainWorldInsert: true,
    getSelectedComposerApps: () => [],
    getComposerAppCandidates: () => [],
    getComposerAppSuggestionButtons: () => [],
    getComposerTextWithoutAppPills: () => composerText,
    getWatchMainWorldSelector: () => "#prompt-textarea",
    getInputEl: () => fakeInputEl,
    getConversationKey: () => "https://chatgpt.com/",
  };

  const gateFactory = new Function(
    "ADAPTER",
    "document",
    "chrome",
    "wait",
    "insertMainWorld",
    "clearComposer",
    "captureComposerDraftSnapshot",
    "currentExperimentalSiteEpoch",
    "composerEditRevision",
    "composerIsComposing",
    `${wakeSource.slice(clearSearchStart, clearSearchEnd)}\n${wakeSource.slice(gateStart, gateEnd)}\nreturn { ensureRequiredComposerApps, clearAutomationSearch };`,
  );

  // User types "@h" during trusted-input-unavailable
  composerText = "";
  const gateObj = gateFactory(
    fakeAdapter,
    { hasFocus: () => true },
    {
      runtime: {
        lastError: undefined,
        sendMessage(msg, cb) {
          if (msg.type === "h2w_type_trusted_mention") {
            composerText = "@h";
            editRev += 1;
            cb({ ok: false, error: "trusted-input-unavailable" });
            return;
          }
          cb({ ok: true });
        },
      },
    },
    async () => {},
    async () => ({ ok: true }),
    async () => { clearCount += 1; composerText = ""; return { ok: true }; },
    (opts) => ({ el: fakeInputEl, siteEpoch: 0, editRevision: editRev, isComposing: false, expectedDraftText: opts?.exactText ?? "", stripAppPills: true }),
    () => 0,
    editRev,
    false,
  );
  const appRes = await gateObj.ensureRequiredComposerApps(["herdr"]);
  assert.equal(appRes.ok, false);
  assert.equal(clearCount, 0, "must never clear user-typed prefix when trusted input returned error");
  assert.equal(composerText, "@h");

  // clearAutomationSearch without receipt MUST NOT clear
  await gateObj.clearAutomationSearch("herdr", null);
  assert.equal(clearCount, 0);
  assert.equal(composerText, "@h");

  // 2. 扩 2: Per-(element, clearOpId) clear lease isolation across two elements
  const leaseBlockStart = wakeSource.indexOf("  let composerEditRevision = 0;");
  const clearFnEnd = wakeSource.indexOf("\n    if (currentEl.tagName === \"TEXTAREA\"", leaseBlockStart);
  assert.ok(leaseBlockStart >= 0 && clearFnEnd > leaseBlockStart);
  const leaseSlice = `${wakeSource.slice(leaseBlockStart, clearFnEnd)}\n    return { ok: false, blocked: "unsupported" };\n  }`;

  const elA = {
    isConnected: true,
    attrs: new Map(),
    setAttribute(k, v) { this.attrs.set(k, String(v)); },
    getAttribute(k) { return this.attrs.get(k) ?? null; },
    removeAttribute(k) { this.attrs.delete(k); },
    contains(n) { return n === this; },
  };
  const elB = {
    isConnected: true,
    attrs: new Map(),
    setAttribute(k, v) { this.attrs.set(k, String(v)); },
    getAttribute(k) { return this.attrs.get(k) ?? null; },
    removeAttribute(k) { this.attrs.delete(k); },
    contains(n) { return n === this; },
  };
  let activeEl = elA;
  let releaseA;
  const gateA = new Promise((resolve) => { releaseA = resolve; });
  let enteredMainWorldA;
  const mainWorldAStarted = new Promise((resolve) => { enteredMainWorldA = resolve; });
  const docListeners = new Map();
  let bLeaseDuringA = null;
  const { clearComposer: isolatedClear, captureComposerDraftSnapshot: isolatedSnap } = new Function(
    "ADAPTER",
    "document",
    "location",
    "verifyActiveActuationGuard",
    "isWakeSiteRequestCurrent",
    "isExperimentalSiteEpochCurrent",
    "canonicalAcceptanceText",
    "composerTextRaw",
    "currentExperimentalSiteEpoch",
    "insertMainWorld",
    `${leaseSlice}\nreturn { clearComposer, captureComposerDraftSnapshot };`,
  )(
    { needsMainWorldInsert: true, getWatchMainWorldSelector: () => "#c", getInputEl: () => activeEl, getConversationKey: () => "c1" },
    { addEventListener(t, fn) { docListeners.set(t, fn); } },
    { href: "https://chatgpt.com/" },
    async () => ({ ok: true }),
    () => true,
    () => true,
    (v) => String(v || "").trim(),
    () => "stale",
    () => 0,
    async (_t, _s, _a, extra) => {
      if (extra.clearOpId === snapA.clearOpId) {
        enteredMainWorldA();
        await gateA;
      } else {
        bLeaseDuringA = elB.getAttribute("data-h2w-clear-lease");
      }
      return { ok: true, committed: true, clearOpId: extra.clearOpId };
    },
  );
  const snapA = isolatedSnap({ exactText: "stale", siteEpoch: 0, el: elA });
  const snapB = isolatedSnap({ exactText: "stale", siteEpoch: 0, el: elB });
  const pA = isolatedClear(snapA);
  await mainWorldAStarted;
  activeEl = elB;
  const pB = isolatedClear(snapB);
  const resB = await pB;
  assert.equal(resB.ok, true);
  assert.equal(bLeaseDuringA, snapB.clearOpId, "concurrent clear on elB must keep its own lease");
  assert.equal(elA.getAttribute("data-h2w-clear-lease"), snapA.clearOpId, "elB finishing must not strip elA's lease");
  activeEl = elA;
  releaseA();
  const resA = await pA;
  assert.equal(resA.ok, true);
  assert.equal(elA.getAttribute("data-h2w-clear-lease"), null);

  // 3. 扩 7: browser-page-kernel.js + browserPageMainWorldFill + h2wMainWorldInsertText support fenced explicit empty fill("")
  const kernelSrc = readFileSync(new URL("../extension/content/browser-page-kernel.js", import.meta.url), "utf8");
  const richEl = {
    tagName: "DIV",
    isContentEditable: true,
    isConnected: true,
    offsetParent: {},
    innerText: "existing draft",
    textContent: "existing draft",
    attrs: new Map(),
    setAttribute(k, v) { this.attrs.set(k, String(v)); },
    getAttribute(k) { return this.attrs.get(k) ?? null; },
    removeAttribute(k) { this.attrs.delete(k); },
    hasAttribute(k) { return this.attrs.has(k); },
    focus() {},
    contains(n) { return n === this; },
    dispatchEvent() { return true; },
  };
  assert.match(kernelSrc, /main_world_clear_fence/);
  // Verify kernel source emits fenced clear attributes when mainWorldFill && fillValue === ""
  const token = "f_test_empty";
  const clearOpId = `fclr_${token}`;
  richEl.setAttribute("data-h2w-fill-token", token);
  richEl.setAttribute("data-h2w-clear-bind", clearOpId);
  richEl.setAttribute("data-h2w-clear-lease", clearOpId);
  const fence = {
    clearMode: true,
    browserPageClear: true,
    clearOpId,
    expectedClearBind: clearOpId,
    expectedClearLease: clearOpId,
    expectedDraftText: "existing draft",
    expectedDocHref: "https://example.com/",
    pageGeneration: "gen_1",
  };
  const backgroundSource = readFileSync(resolve(rootDir, "extension/background.js"), "utf8");
  const fnStart = backgroundSource.indexOf("async function h2wMainWorldInsertText(text, selector, append) {");
  const fnEnd = backgroundSource.indexOf("\nfunction h2wFillTargetProbe(", fnStart);
  const insertFnBody = backgroundSource.slice(fnStart, fnEnd);
  const mwInsert = new Function(
    "document",
    "window",
    "location",
    "InputEvent",
    `${insertFnBody}\nreturn h2wMainWorldInsertText;`,
  )(
    {
      activeElement: richEl,
      querySelectorAll: () => [richEl],
      createRange: () => ({ selectNodeContents() {}, collapse() {} }),
      execCommand: (cmd) => {
        if (cmd === "delete") {
          richEl.innerText = "";
          richEl.textContent = "";
          return true;
        }
        return false;
      },
      addEventListener() {},
      removeEventListener() {},
    },
    { getSelection: () => ({ rangeCount: 1, anchorNode: richEl, focusNode: richEl, removeAllRanges() {}, addRange() {} }) },
    { href: "https://example.com/" },
    class InputEvent {},
  );
  // Unfenced 3-arg empty fill stays rejected
  const unfenced = await mwInsert("", "[data-h2w-fill-token]", false);
  assert.equal(unfenced.ok, false);
  assert.equal(unfenced.blocked, "missing-clear-fence");
  assert.equal(richEl.innerText, "existing draft");

  // Fenced empty fill succeeds and returns cleared: true
  const fenced = await mwInsert("", "[data-h2w-fill-token]", false, fence);
  assert.equal(fenced.ok, true);
  assert.equal(fenced.committed, true);
  assert.equal(fenced.cleared, true);
  assert.equal(richEl.innerText, "");

  // A3 P1: mainWorldCommitted rejects pre-existing superset user text on non-exactComposerMatch adapters
  const mcStart = wakeSource.indexOf("  function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(mcStart >= 0 && mcEnd > mcStart);
  const supersetEl = { innerText: "user prefix hello world suffix", textContent: "user prefix hello world suffix" };
  const mcHarness = new Function(
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "verifyActiveActuationGuard",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "insertMainWorld",
    "wait",
    "canonicalAcceptanceText",
    `${wakeSource.slice(mcStart, mcEnd)}\nreturn { mainWorldCommitted, ensureCommitted };`,
  )(
    {
      name: "claude",
      policy: { exactComposerMatch: false },
      getInputEl: () => supersetEl,
      inputHasContent: () => true,
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => supersetEl.innerText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (el) => el.innerText,
    async () => ({ ok: true }),
    () => true,
    () => supersetEl.innerText,
    async () => ({ ok: true }),
    async () => {},
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
  );
  assert.equal(mcHarness.mainWorldCommitted("hello world"), false, "superset text must not be accepted as committed");
  assert.equal(await mcHarness.ensureCommitted("hello world", 1), false, "ensureCommitted must fail closed when input already has content");

  // A6 P1 & A10 P3: browserPageMainWorldFill routes empty fill("") through fenced MAIN-world path even when trusted fill is allowed, and cleans up kernel fill lease listeners
  const mainFillStart = backgroundSource.indexOf("async function browserPageMainWorldFill(");
  const mainFillEnd = backgroundSource.indexOf("\nfunction browserPageFillVerdict(", mainFillStart);
  const normStart = backgroundSource.indexOf("function browserPageFillNormalize(");
  const normEnd = backgroundSource.indexOf("\nasync function browserPageTrustedHover(", normStart);
  assert.ok(mainFillStart >= 0 && mainFillEnd > mainFillStart && normStart >= 0 && normEnd > normStart);
  let trustedFillCalled = 0;
  let mainWorldArgs = null;
  let leaseCleanedId = null;
  const fillRunner = new Function(
    "chrome",
    "browserPageFillProbe",
    "browserPageTrustedFillAllowed",
    "browserPageTrustedFill",
    "h2wMainWorldInsertText",
    "browserPageFillVerdict",
    `${backgroundSource.slice(normStart, normEnd)}\n${backgroundSource.slice(mainFillStart, mainFillEnd)}\nreturn browserPageMainWorldFill;`,
  )(
    {
      scripting: {
        executeScript: async ({ world, func, args }) => {
          if (world === "MAIN") {
            mainWorldArgs = args;
            return [{ result: { ok: true, committed: true, cleared: true } }];
          }
          if (world === "ISOLATED") {
            new Function("document", "window", `return (${func.toString()});`)(
              { querySelectorAll: () => [] },
              { H2W_BROWSER_PAGE_KERNEL: { cleanupFillClearLease: (id) => { leaseCleanedId = id; }, invalidateGeneration: () => {} } },
            )(...(args || []));
          }
          return [{ result: null }];
        },
      },
    },
    async () => ({ ok: true, text: "" }),
    () => true,
    async () => { trustedFillCalled += 1; return { ok: true, cleared: true }; },
    () => {},
    ({ after, want, result }) => ({ applied: Boolean(result?.ok && after?.text === want), beforeMatched: false }),
  );
  const emptyFillOut = await fillRunner(1, {
    ok: true,
    ref: "e1",
    generation: "g1",
    main_world_fill_token: "f_tok1",
    main_world_clear_fence: fence,
    value: "",
  }, { page: { ownership: "owned" } });
  assert.equal(emptyFillOut.ok, true);
  assert.equal(trustedFillCalled, 0, "A6: empty fill must never call blind debugger trusted fill");
  assert.deepEqual(mainWorldArgs?.[3], fence, "A6: empty fill must pass clearFence to h2wMainWorldInsertText");
  assert.equal(leaseCleanedId, clearOpId, "A10: ISOLATED cleanup must invoke cleanupFillClearLease(clearOpId)");
});

test("user never loses edited or user-authored draft across failed submit recovery or app search | Given wake.js G2 safeguards | When user edits during post-failure digest await or app search await, or recovery matches text without matching opId | Then stale draft registration is skipped and recovery refuses to clear", async () => {
  // 1. G2: mainWorldCommitted / ensureAppendedCommitted / ensureTextAfterComposerAppSelection
  // and post-failure __H2W_LAST_AUTOMATION_DRAFT__ binding
  const mcStart = wakeSource.indexOf("function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(mcStart >= 0 && mcEnd > mcStart);
  assert.ok(
    wakeSource.includes("automationDraftOpByEl"),
    "G2: wake.js must track per-element automation draft opId in automationDraftOpByEl",
  );
  assert.ok(
    wakeSource.includes("createInsertReceipt"),
    "G2: wake.js must capture an immutable insertReceipt when automation writes",
  );

  // Exercise real post-failure registration guard logic from wake.js
  let inputText = "automation msg";
  let composerEditRevision = 10;
  const el = {
    isConnected: true,
    get innerText() { return inputText; },
    get textContent() { return inputText; },
  };
  const draftSliceStart = wakeSource.indexOf("const shouldCleanAutomationDraft = result?.inserted === true;");
  const draftSliceEnd = wakeSource.indexOf("const submitStage =", draftSliceStart);
  assert.ok(draftSliceStart >= 0 && draftSliceEnd > draftSliceStart);
  const regSnippet = wakeSource.slice(draftSliceStart, draftSliceEnd);
  assert.match(regSnippet, /insertReceipt/, "G2: post-failure draft registration must bind to insertReceipt");
  assert.match(regSnippet, /composerEditRevision/, "G2: post-failure draft registration must re-check composerEditRevision after await");

  // Simulate: insertReceipt captured at rev 10, then during await providerAcceptanceDigests user edits (rev -> 11)
  const globalObj = { __H2W_LAST_AUTOMATION_DRAFT__: null };
  const automationDraftOpByEl = new WeakMap();
  const insertReceipt = {
    opId: "op_1",
    convKey: "conv_1",
    accountRef: "acct_1",
    el,
    editRevision: 10,
    siteEpoch: 1,
    expectedText: "automation msg",
  };
  automationDraftOpByEl.set(el, { opId: "op_1", editRevision: 10 });
  const runner = new Function(
    "globalThis",
    "automationDraftOpByEl",
    "result",
    "actuationGuard",
    "creatingSession",
    "clearAutomationDraft",
    "message",
    "ADAPTER",
    "providerAcceptanceDigests",
    "requiredApps",
    "getRev",
    "getComposing",
    "canonicalAcceptanceText",
    `return (async () => {
      let draftCleanup = null;
      const draftCheck = await actuationGuard.verify({ allowRouteChange: creatingSession });
      ${regSnippet.replace(/composerEditRevision/g, "getRev()").replace(/composerIsComposing/g, "getComposing()")}
    })();`,
  );
  await runner(
    globalObj,
    automationDraftOpByEl,
    { ok: false, inserted: true, insertReceipt },
    { expectedAccountRef: "acct_1", verify: async () => ({ ok: true }) },
    false,
    async () => "clear_failed",
    "automation msg",
    {
      policy: { exactComposerMatch: false },
      getConversationKey: () => "conv_1",
      getInputEl: () => el,
      getComposerTextWithoutAppPills: () => inputText,
    },
    async () => {
      // User edits while awaiting digest!
      composerEditRevision = 11;
      automationDraftOpByEl.delete(el);
      inputText = "automation msg";
      return {
        accepted_user_text_sha256: "raw_1",
        accepted_user_text_canonical_sha256: "canon_1",
      };
    },
    [],
    () => composerEditRevision,
    () => false,
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
  );
  assert.equal(
    globalObj.__H2W_LAST_AUTOMATION_DRAFT__,
    null,
    "G2: user edit during post-failure digest await must prevent re-registering __H2W_LAST_AUTOMATION_DRAFT__",
  );
});

test("user never submits or confirms non-empty user draft via append or retry | Given wake.js G3 safeguards | When user draft is present in mainWorldCommitted, ensureCommitted, ensureTextAfterComposerAppSelection, or submitChatGptOnce | Then append/retry/submit fail closed", async () => {
  const mcStart = wakeSource.indexOf("function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(mcStart >= 0 && mcEnd > mcStart);
  let inputText = "user draft outgoing";
  let hasContent = true;
  let insertCalls = 0;
  let composing = false;
  const el = { isConnected: true, get innerText() { return inputText; }, get textContent() { return inputText; } };
  const mcHarness = new Function(
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "insertMainWorld",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "verifyActiveActuationGuard",
    "wait",
    "canonicalAcceptanceText",
    "composerIsComposing",
    `${wakeSource.slice(mcStart, mcEnd)}\nreturn { mainWorldCommitted, ensureCommitted, ensureAppendedCommitted, ensureTextAfterComposerAppSelection };`,
  )(
    {
      name: "chatgpt",
      policy: { exactComposerMatch: false },
      getInputEl: () => el,
      inputHasContent: () => hasContent,
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => inputText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => node.innerText,
    async () => { insertCalls += 1; return { ok: true }; },
    () => true,
    () => inputText,
    async () => ({ ok: true }),
    async () => {},
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    composing,
  );

  // G3.1: Non-empty preBaseline without proven ownedPrefix must fail closed
  assert.equal(
    mcHarness.mainWorldCommitted("outgoing", { preBaseline: "user draft", append: true }),
    false,
    "G3: non-empty append baseline without ownedPrefix must NOT confirm combined text",
  );
  // G3.2: ensureTextAfterComposerAppSelection must reject non-empty preBaseline
  inputText = "user draft";
  assert.equal(
    await mcHarness.ensureTextAfterComposerAppSelection("outgoing"),
    false,
    "G3: ensureTextAfterComposerAppSelection must refuse when user draft is present",
  );
  assert.equal(insertCalls, 0);

  // G3.3: ensureCommitted retry must re-check inputHasContent on attempt > 0
  inputText = "";
  hasContent = false;
  insertCalls = 0;
  const retryHarness = new Function(
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "insertMainWorld",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "verifyActiveActuationGuard",
    "wait",
    "canonicalAcceptanceText",
    "composerIsComposing",
    `${wakeSource.slice(mcStart, mcEnd)}\nreturn { ensureCommitted };`,
  )(
    {
      name: "chatgpt",
      policy: { exactComposerMatch: false },
      getInputEl: () => el,
      inputHasContent: () => hasContent,
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => inputText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => node.innerText,
    async () => {
      insertCalls += 1;
      // Simulate failed first insert, then user types draft before retry!
      inputText = "user typed something";
      hasContent = true;
      return { ok: true };
    },
    () => true,
    () => inputText,
    async () => ({ ok: true }),
    async () => {},
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    false,
  );
  assert.equal(await retryHarness.ensureCommitted("outgoing", 3), false);
  assert.equal(insertCalls, 1, "G3: ensureCommitted must not retry after user text appears");

  // G3.4: submitBrowserActuationOnce (called by submitChatGptOnce) must verify expectedMessage/editRevision even when exactComposerMatch is false
  const submitStart = wakeSource.indexOf("async function submitBrowserActuationOnce(");
  const submitEnd = wakeSource.indexOf("\n  async function submitChatGptOnce(", submitStart);
  assert.ok(submitStart >= 0 && submitEnd > submitStart);
  const submitBlock = wakeSource.slice(submitStart, submitEnd);
  assert.match(submitBlock, /expectedEditRevision/, "G3: submitChatGptOnce must check expectedEditRevision");
  assert.match(submitBlock, /expectedInputEl/, "G3: submitChatGptOnce must check expectedInputEl");
});

test("user never loses concurrent fill-clear lease listeners on null clearOpId | Given browser-page-kernel.js G6 isolation | When cleanupFillClearLease(null) or cleanupFillClearLease('') runs while opA and opB are active | Then both leases stay intact until targeted opA cleanup or pagehide", async () => {
  const kernelSource = readFileSync(resolve(rootDir, "extension/content/browser-page-kernel.js"), "utf8");
  const leaseStart = kernelSource.indexOf("const activeFillLeaseCleanups = new Map();");
  const leaseEnd = kernelSource.indexOf("\n  global.H2W_BROWSER_PAGE_KERNEL", leaseStart);
  assert.ok(leaseStart >= 0 && leaseEnd > leaseStart);

  const listeners = new Map();
  const fakeGlobal = {
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
  };
  const kernelHarness = new Function(
    "global",
    `${kernelSource.slice(leaseStart, leaseEnd)}\nreturn { activeFillLeaseCleanups, cleanupFillClearLease };`,
  )(fakeGlobal);

  let cleanedA = 0;
  let cleanedB = 0;
  kernelHarness.activeFillLeaseCleanups.set("opA", () => {
    cleanedA += 1;
    kernelHarness.activeFillLeaseCleanups.delete("opA");
  });
  kernelHarness.activeFillLeaseCleanups.set("opB", () => {
    cleanedB += 1;
    kernelHarness.activeFillLeaseCleanups.delete("opB");
  });

  // G6: null / empty clearOpId must NEVER clear active leases!
  kernelHarness.cleanupFillClearLease(null);
  kernelHarness.cleanupFillClearLease("");
  assert.equal(cleanedA, 0, "G6: null/empty clearOpId must not clean opA");
  assert.equal(cleanedB, 0, "G6: null/empty clearOpId must not clean opB");
  assert.equal(kernelHarness.activeFillLeaseCleanups.size, 2);

  // Targeted cleanup only cleans opA
  kernelHarness.cleanupFillClearLease("opA");
  assert.equal(cleanedA, 1);
  assert.equal(cleanedB, 0);
  assert.equal(kernelHarness.activeFillLeaseCleanups.size, 1);

  // Page unload cleans remaining opB
  for (const fn of listeners.get("pagehide") || []) fn();
  assert.equal(cleanedB, 1);
  assert.equal(kernelHarness.activeFillLeaseCleanups.size, 0);
});

test("user never loses draft retyped during verifyWakeGuard or 420ms settle wait and never retries after clearing first write | Given wake.js G2 and G3 residuals | When user retypes during post-insert guard/wait or clears composer during ensureCommitted poll | Then performWake aborts without submit/receipt and ensureCommitted stops after 1 attempt", async () => {
  // G3 residual: ensureCommitted stops retrying when user clears composer (bumping composerEditRevision)
  const mcStart = wakeSource.indexOf("function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(mcStart >= 0 && mcEnd > mcStart);
  let inputText = "";
  let rev = 1;
  let insertCalls = 0;
  const el = { isConnected: true, get innerText() { return inputText; }, get textContent() { return inputText; } };
  const retryHarness = new Function(
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "insertMainWorld",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "verifyActiveActuationGuard",
    "wait",
    "canonicalAcceptanceText",
    "getRev",
    "setLastCommittedWriteMeta",
    `${wakeSource.slice(mcStart, mcEnd).replace(/composerEditRevision/g, "getRev()").replace(/lastCommittedWriteMeta\s*=\s*([^;]+);/g, "setLastCommittedWriteMeta($1);")}\nreturn { ensureCommitted };`,
  )(
    {
      name: "chatgpt",
      policy: { exactComposerMatch: false },
      getInputEl: () => el,
      inputHasContent: () => inputText.trim() !== "",
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => inputText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => node.innerText,
    async () => {
      insertCalls += 1;
      // Write succeeds at rev=1, then user clears composer (empty, rev -> 2) before poll finishes
      inputText = "";
      rev += 1;
      return { ok: true };
    },
    () => true,
    () => inputText,
    async () => ({ ok: true }),
    async () => {},
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    () => rev,
    () => {},
  );
  assert.equal(await retryHarness.ensureCommitted("outgoing", 3), false);
  assert.equal(insertCalls, 1, "G3 residual: ensureCommitted must stop retrying when user edit/clear increments revision");

  // G2 residual: performWake binds write receipt BEFORE verifyWakeGuard / 420ms wait
  assert.match(wakeSource, /lastCommittedWriteMeta/, "G2 residual: wake.js must record lastCommittedWriteMeta synchronously on commit");
  const performWakeSlice = sliceBetween(
    wakeSource,
    "async function performWake(data) {",
    "\n  // ---- Delivery confirmation",
  );
  const preGuardIdx = performWakeSlice.indexOf("preGuardReceipt");
  const postInsertIdx = performWakeSlice.indexOf("const postInsertCheck = await verifyWakeGuard()");
  assert.ok(
    preGuardIdx > 0 && postInsertIdx > preGuardIdx,
    "G2 residual: needsMainWorldInsert path must bind preGuardReceipt BEFORE awaiting verifyWakeGuard()",
  );
  const fillIdx = performWakeSlice.indexOf("ADAPTER.fillInput(text)");
  const receiptIdx = performWakeSlice.indexOf("const insertReceipt = typeof createInsertReceipt", fillIdx);
  const wait420Idx = performWakeSlice.indexOf("await wait(420)", fillIdx);
  assert.ok(
    fillIdx > 0 && receiptIdx > fillIdx && wait420Idx > receiptIdx,
    "G2 residual: non-main-world fillInput path must bind insertReceipt BEFORE awaiting wait(420)",
  );
});

test("user normal MAIN insert bubbling input does not abort submit while subsequent user clear stops retries | Given background.js h2wMainWorldInsertText and wake.js self-write listeners | When normal MAIN insert dispatches bubbling input vs user subsequently clears | Then self-write keeps composerEditRevision unchanged and succeeds, while user clear increments revision and stops retry", async () => {
  const backgroundSource = readFileSync(resolve(rootDir, "extension/background.js"), "utf8");
  assert.match(wakeSource, /activeSelfWriteOpsByOpId/, "G3: wake.js must track activeSelfWriteOpsByOpId");
  assert.match(backgroundSource, /selfWriteOpId/, "G3: background.js must propagate selfWriteOpId for normal MAIN inserts");

  // Build real DOM-event harness connecting h2wMainWorldInsertText and wake.js self-write listener + ensureCommitted
  const listeners = new Map();
  const docObj = {
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    querySelector(sel) {
      return sel === "#c" ? inputEl : null;
    },
    querySelectorAll(sel) {
      return sel === "#c" ? [inputEl] : [];
    },
    createRange() {
      return { selectNodeContents() {}, collapse() {} };
    },
    execCommand(cmd, _ui, val) {
      if (cmd === "insertText") {
        inputEl.textContent = inputEl.textContent ? `${inputEl.textContent}${val}` : String(val || "");
        return true;
      }
      return false;
    },
  };
  let inputText = "";
  const attrs = new Map();
  const inputEl = {
    isConnected: true,
    get textContent() { return inputText; },
    set textContent(v) { inputText = String(v ?? ""); },
    get innerText() { return inputText; },
    set innerText(v) { inputText = String(v ?? ""); },
    get offsetParent() { return {}; },
    getBoundingClientRect() { return { width: 100, height: 40 }; },
    focus() {},
    setAttribute(k, v) { attrs.set(String(k), String(v)); },
    getAttribute(k) { return attrs.get(String(k)) ?? null; },
    removeAttribute(k) { attrs.delete(String(k)); },
    contains(n) { return n === inputEl; },
    dispatchEvent(ev) {
      const event = { ...ev, target: inputEl };
      for (const fn of listeners.get(ev.type) || []) fn(event);
      return true;
    },
  };

  const mwStart = backgroundSource.indexOf("async function h2wMainWorldInsertText(");
  const mwEnd = backgroundSource.indexOf("\nfunction h2wFillTargetProbe(", mwStart);
  assert.ok(mwStart >= 0 && mwEnd > mwStart);

  const swStart = wakeSource.indexOf("function isExtensionSelfWriteEvent(");
  const swEnd = wakeSource.indexOf("\n  function captureComposerDraftSnapshot(", swStart);
  const mcStart = wakeSource.indexOf("function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(swStart >= 0 && swEnd > swStart && mcStart >= 0 && mcEnd > mcStart);

  let insertCalls = 0;
  let forceUserClearAfterInsert = false;
  const harness = new Function(
    "document",
    "window",
    "location",
    "InputEvent",
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "verifyActiveActuationGuard",
    "wait",
    "canonicalAcceptanceText",
    `
    let composerEditRevision = 5;
    let composerIsComposing = false;
    let composerExtensionWriteDepth = 0;
    const activeClearLeasesByOpId = new Map();
    const activeSelfWriteOpsByOpId = new Map();
    let lastCommittedWriteMeta = null;
    const revokeActiveClearLease = () => {};
    ${backgroundSource.slice(mwStart, mwEnd)}
    function registerSelfWriteOp(el) {
      const selfWriteOpId = "h2w_sw_" + Math.random().toString(36).slice(2, 8);
      activeSelfWriteOpsByOpId.set(selfWriteOpId, { el });
      return {
        selfWriteOpId,
        cleanup: () => activeSelfWriteOpsByOpId.delete(selfWriteOpId),
      };
    }
    async function insertMainWorld(text, selector, append = false, extraOptions = null) {
      const res = await h2wMainWorldInsertText(text, selector, append, {
        ...(extraOptions?.selfWriteOpId ? { selfWriteOpId: extraOptions.selfWriteOpId } : {}),
      });
      return res;
    }
    ${wakeSource.slice(swStart, swEnd)}
    ${wakeSource.slice(mcStart, mcEnd)}
    return {
      ensureCommitted,
      getRev: () => composerEditRevision,
      getMeta: () => lastCommittedWriteMeta,
      getAttr: (k) => ADAPTER.getInputEl().getAttribute(k),
      dispatchUserClear() {
        const el = ADAPTER.getInputEl();
        el.textContent = "";
        el.dispatchEvent({ type: "input", bubbles: true, inputType: "deleteContentBackward", isComposing: false });
      },
    };
    `,
  )(
    docObj,
    { getSelection: () => ({ removeAllRanges() {}, addRange() {} }) },
    { href: "https://chatgpt.com/c/123" },
    class FakeInputEvent {
      constructor(type, init = {}) {
        this.type = type;
        Object.assign(this, init);
      }
    },
    {
      name: "chatgpt",
      policy: { exactComposerMatch: false },
      getInputEl: () => inputEl,
      getConversationKey: () => "https://chatgpt.com/c/123",
      inputHasContent: () => inputText.trim() !== "",
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => inputText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => node.innerText,
    () => true,
    () => inputText,
    async () => ({ ok: true }),
    async () => {
      if (forceUserClearAfterInsert) {
        forceUserClearAfterInsert = false;
        inputEl.textContent = "";
        inputEl.dispatchEvent({ type: "input", bubbles: true, inputType: "deleteContentBackward", isComposing: false });
      }
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
  );

  // Case 1: Normal MAIN insert dispatches bubbling InputEvent -> composerEditRevision stays 5 and ensureCommitted returns true
  const ok = await harness.ensureCommitted("hello world", 3);
  assert.equal(ok, true, "G3: bubbling self-write input from normal MAIN insert must not abort commit");
  assert.equal(harness.getRev(), 5, "G3: self-write input must NOT increment composerEditRevision");
  assert.equal(harness.getAttr("data-h2w-self-write-op"), null, "G3: self-write attribute must be cleaned up");

  // Case 2: Subsequent user clear increments revision and stops retries
  inputEl.textContent = "";
  const ok2 = await (async () => {
    forceUserClearAfterInsert = true;
    return harness.ensureCommitted("hello again", 3);
  })();
  assert.equal(ok2, false, "G3: user clear after insert must fail closed without retrying");
  assert.equal(harness.getRev(), 6, "G3: user clear must increment composerEditRevision");
  void insertCalls;
});

test("user app-select path mints pre-wait self-write receipt and aborts if user edits during guard or poll | Given wake.js ensureTextAfterComposerAppSelection | When self-write succeeds cleanly vs user retypes identical text during guard/poll | Then clean write binds pre-wait rev/opId while user retype during await aborts without claiming draft", async () => {
  const mcStart = wakeSource.indexOf("function mainWorldCommitted(");
  const mcEnd = wakeSource.indexOf("\n  function isHerdrWakeComposerText(", mcStart);
  assert.ok(mcStart >= 0 && mcEnd > mcStart);
  const appSelSlice = wakeSource.slice(
    wakeSource.indexOf("async function ensureTextAfterComposerAppSelection("),
    wakeSource.indexOf("\n  function isHerdrWakeComposerText("),
  );
  assert.match(appSelSlice, /registerSelfWriteOp/, "G2: ensureTextAfterComposerAppSelection must mint pre-wait selfWriteOpId");
  assert.match(appSelSlice, /preWriteRev/, "G2: ensureTextAfterComposerAppSelection must capture preWriteRev before await");

  let inputText = "";
  let rev = 10;
  let simulateRetypeDuringPoll = false;
  const el = {
    isConnected: true,
    get innerText() { return inputText; },
    get textContent() { return inputText; },
  };
  const activeOps = new Map();
  let lastMeta = null;
  const appHarness = new Function(
    "ADAPTER",
    "normText",
    "extractDomNodeTextWithHttpLinks",
    "insertMainWorld",
    "isWakeSiteRequestCurrent",
    "composerTextRaw",
    "verifyActiveActuationGuard",
    "wait",
    "canonicalAcceptanceText",
    "registerSelfWriteOp",
    "getRev",
    "setLastCommittedWriteMeta",
    `let composerIsComposing = false;
    ${wakeSource.slice(mcStart, mcEnd).replace(/composerEditRevision/g, "getRev()").replace(/lastCommittedWriteMeta\s*=\s*([^;]+);/g, "setLastCommittedWriteMeta($1);")}
    return { ensureTextAfterComposerAppSelection };`,
  )(
    {
      name: "chatgpt",
      policy: { exactComposerMatch: false },
      getInputEl: () => el,
      inputHasContent: () => inputText.trim() !== "",
      getWatchMainWorldSelector: () => "#c",
      getComposerTextWithoutAppPills: () => inputText,
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => node.innerText,
    async (text, _sel, _append, extra) => {
      assert.ok(extra?.selfWriteOpId, "G2: insertMainWorld on app-select path must receive selfWriteOpId");
      inputText = text.trim();
      return { ok: true };
    },
    () => true,
    () => inputText,
    async () => ({ ok: true }),
    async () => {
      if (simulateRetypeDuringPoll) {
        simulateRetypeDuringPoll = false;
        rev += 1; // User cleared & retyped identical text during 100ms poll
      }
    },
    (s) => String(s || "").replace(/\s+/g, " ").trim(),
    (node) => {
      const id = `h2w_sw_app_${activeOps.size + 1}`;
      activeOps.set(id, { el: node });
      return { selfWriteOpId: id, cleanup: () => activeOps.delete(id) };
    },
    () => rev,
    (m) => { lastMeta = m; },
  );

  // Case 1: Clean app-select write binds pre-wait rev & opId
  assert.equal(await appHarness.ensureTextAfterComposerAppSelection("outgoing"), true);
  assert.equal(lastMeta?.editRevision, 10);
  assert.ok(String(lastMeta?.opId || "").startsWith("h2w_sw_app_"));

  // Case 2: User edits & retypes identical text during 100ms poll -> must abort false and NOT bind lastMeta
  lastMeta = null;
  inputText = "";
  simulateRetypeDuringPoll = true;
  assert.equal(await appHarness.ensureTextAfterComposerAppSelection("outgoing"), false);
  assert.equal(lastMeta, null, "G2: user retype during app-select poll must NOT bind automation draft meta");
});
