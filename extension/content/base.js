// base.js — adapter base class for locating, filling, submitting, and identifying chats
// Direction: herdr → web. The extension writes only on wake and does not run an agent loop.
const H2W_BASE_ADAPTER_CAPABILITIES = Object.freeze({
  browserActuation: false,
  stopGeneration: false,
  sessionCreate: false,
  sessionOpen: false,
  chatModeGuard: false,
});
const H2W_BASE_ADAPTER_POLICY = Object.freeze({
  experimentalStorageFlag: null,
  operationalHud: false,
  submitAckTimeoutMs: 4000,
  jsonBridge: false,
});

class BaseAdapter {
  get name() { return "base"; }
  get capabilities() { return H2W_BASE_ADAPTER_CAPABILITIES; }
  get policy() { return H2W_BASE_ADAPTER_POLICY; }

  isSiteControlEnabled() {
    return this._siteControlEnabled !== false;
  }

  getSiteControlEpoch() {
    return Number(this._siteControlEpoch || 0);
  }

  cancelPendingSends() {
    if (!this._pendingSendTimers) return;
    for (const timerId of this._pendingSendTimers) {
      try { clearTimeout(timerId); } catch (_) {}
    }
    this._pendingSendTimers.clear();
  }

  setSiteControlEnabled(enabled) {
    const next = enabled === true;
    const prev = this._siteControlEnabled !== false;
    if (prev !== next) {
      this._siteControlEnabled = next;
      this._siteControlEpoch = Number(this._siteControlEpoch || 0) + 1;
      if (!next) this.cancelPendingSends();
    } else if (!next) {
      this.cancelPendingSends();
    }
    return { enabled: this._siteControlEnabled !== false, epoch: this.getSiteControlEpoch() };
  }

  supportsCapability(name) {
    return this.capabilities?.[String(name || "")] === true;
  }

  async prepareBrowserActuation() {
    return { ok: true, switched: false };
  }

  async getAccountNativeIdentity() {
    return null;
  }

  async resolveProjectIdentity() {
    return typeof this.getProjectIdentity === "function" ? this.getProjectIdentity() : null;
  }

  // ---- Site-specific declarations ----

  // Conversation key for restoring bindings after page refresh or browser restart.
  // Defaults to origin plus pathname without a trailing slash.
  getConversationKey() {
    try {
      return location.origin + location.pathname.replace(/\/+$/, "");
    } catch { return null; }
  }

  // Composer: textarea by default for z.ai and DeepSeek.
  getInputEl() {
    return document.querySelector("textarea");
  }

  // Contenteditable sites require MAIN-world execCommand insertion because the
  // isolated world changes the DOM without committing the editor model.
  get needsMainWorldInsert() { return false; }

  // MAIN-world insertion selector, overridden by contenteditable sites.
  getWatchMainWorldSelector() { return null; }

  // Visible and interactable: offsetParent or fixed/sticky layout via bounding box.
  elementVisible(el) {
    if (!el || el.isConnected === false) return false;
    if (el.offsetParent !== null) return true;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    try {
      const st = getComputedStyle(el);
      if (st.visibility === "hidden" || st.display === "none") return false;
      if (Number(st.opacity) === 0) return false;
    } catch (_) { return false; }
    return true;
  }

  // Ordered send-button candidates; wake.js picks the first that passes validation.
  getSendButtonCandidates() {
    const one = this.getSendButton();
    return one ? [one] : [];
  }

  // Submit by focusing and dispatching Enter. Delay for React-controlled value commits.
  send() {
    if (!this.isSiteControlEnabled()) return false;
    const ta = this.getInputEl();
    if (!ta) return false;
    const sendEpoch = this.getSiteControlEpoch();
    if (!this._pendingSendTimers) this._pendingSendTimers = new Set();
    ta.focus();
    const timerId = setTimeout(() => {
      this._pendingSendTimers?.delete(timerId);
      if (!this.isSiteControlEnabled() || this.getSiteControlEpoch() !== sendEpoch) return;
      if (ta.isConnected === false) return;
      ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
      ta.dispatchEvent(new KeyboardEvent("keypress", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
    }, 400);
    this._pendingSendTimers.add(timerId);
    return true;
  }

  // Send button for contenteditable sites; textarea sites use Enter.
  getSendButton() { return null; }

  // ---- Shared implementation ----

  // Fill text and dispatch input events using the native setter for controlled inputs.
  fillInput(text) {
    if (!this.isSiteControlEnabled()) return false;
    const el = this.getInputEl();
    if (!el) return false;
    if (el.tagName === "TEXTAREA" || el.tagName === "INPUT") {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
      setter.call(el, text);
    } else {
      el.textContent = text;
    }
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return true;
  }

  // Detect existing visible content to avoid overwriting user input.
  inputHasContent() {
    const el = this.getInputEl();
    if (!el) return false;
    const t = (el.value != null && el.tagName !== "DIV")
      ? el.value
      : (el.innerText || el.textContent || "");
    return String(t).replace(/\u200b/g, "").trim().length > 0;
  }
}

function registerH2WAdapter(adapter) {
  if (!(adapter instanceof BaseAdapter)) {
    throw new TypeError("adapter must extend BaseAdapter");
  }
  const name = String(adapter.name || "").trim();
  if (!name || name === "base") {
    throw new TypeError("adapter must declare a concrete name");
  }
  window.__H2W_ADAPTER__ = adapter;
  return adapter;
}

// ---- Fail-closed auto-allow for in-page permission dialogs ----
// Handle only explicit affirmative actions on in-page cards. Never click deny,
// cancel, dropdown, or unlabeled controls. Native browser permission bars are
// outside the page DOM and cannot be automated by the extension.
const H2W_PERMISSION_DIALOG_RE = /(允许|授权|权限|同意|allow|permission|grant|approve)/i;
const H2W_GEM_BANNER_CONFIRM_RE = /(?:敏感|隐私|机密|安全提示|确认|继续发送|发送给|sensitive|confidential|confirm|privacy|share\s+with|send\s+to)/i;
const H2W_ALLOW_BUTTON_RE = /^(ok|yes|continue)$/i;
const H2W_PERSISTENT_ALLOW_BUTTON_RE = /^(?:始终允许|总是允许|always allow)(?:\s+.*)?$/i;
const H2W_GEM_BANNER_ALLOW_EXTRA_RE = /^(?:继续|确认继续|继续发送|proceed|continue)$/i;
const H2W_MMMUX_APP_RE = /(?:^|[^a-z0-9])(?:herdr|mmmux)(?:$|[^a-z0-9]|_[a-z0-9_]+)/i;
const H2W_DENY_BUTTON_RE = /(拒绝|取消|不允许|cancel|don['’]t allow|do not allow|deny|decline|block|no\b)/i;
const H2W_PERM_RETRY_DELAY_MS = 600;
const H2W_PERM_MAX_RETRIES = 3;
function isPermissionDialogText(text) {
  return H2W_PERMISSION_DIALOG_RE.test(text || "");
}
function isAllowButtonText(text) {
  const t = String(text || "").trim();
  if (!t || t.length > 24) return false;
  if (H2W_DENY_BUTTON_RE.test(t)) return false;
  // Accept affirmative prefixes after excluding denial and negation above.
  if (/^(允许|同意|授权|allow|approve|grant)/i.test(t)) return true;
  if (H2W_ALLOW_BUTTON_RE.test(t)) return true; // Whole words: ok/yes/continue.
  return false;
}
function isPersistentAllowButtonText(text) {
  const t = String(text || "").trim();
  if (!t || t.length > 36) return false;
  if (H2W_DENY_BUTTON_RE.test(t)) return false;
  return H2W_PERSISTENT_ALLOW_BUTTON_RE.test(t);
}
function isGemBannerAllowButtonText(text) {
  const t = String(text || "").trim();
  if (!t || t.length > 36) return false;
  if (H2W_DENY_BUTTON_RE.test(t)) return false;
  return isPersistentAllowButtonText(t)
    || isAllowButtonText(t)
    || H2W_GEM_BANNER_ALLOW_EXTRA_RE.test(t);
}
function isDenyButtonText(text) {
  const t = String(text || "").trim();
  if (!t) return false;
  return H2W_DENY_BUTTON_RE.test(t);
}

// ---- Locate the smallest permission card above an action button ----
// Supports classic dialogs and inline tool-action cards. Fail closed unless the
// card has permission text outside buttons and an explicit deny action in the
// same bounded action area. Click only a visible, enabled, explicitly labeled Allow.
const BUTTON_SELECTOR = "button, [role=button], [class*=btn]";

const H2W_MAX_SHADOW_DEPTH = 6;

function parentOrShadowHost(node) {
  if (!node) return null;
  if (node.parentElement) return node.parentElement;
  if (typeof node.getRootNode === "function") {
    try {
      const root = node.getRootNode();
      if (root && root !== node && root.host) return root.host;
    } catch (_) {}
  }
  return null;
}

function qsa(root, sel, depth = 0, seen = null, visitedRoots = null) {
  if (!root || depth > H2W_MAX_SHADOW_DEPTH) return [];
  const results = seen ? [] : [];
  const seenSet = seen || new Set();
  const rootSet = visitedRoots || new Set();
  if (rootSet.has(root)) return [];
  rootSet.add(root);

  if (typeof root.querySelectorAll === "function") {
    for (const hit of root.querySelectorAll(sel)) {
      if (!seenSet.has(hit)) {
        seenSet.add(hit);
        results.push(hit);
      }
    }
  }

  if (depth < H2W_MAX_SHADOW_DEPTH) {
    const walkChildren = (node, curDepth) => {
      const kids = node.children || node.childNodes;
      if (!kids) return;
      for (const child of kids) {
        if (!child || child.nodeType !== 1) continue;
        if (child.shadowRoot && curDepth < H2W_MAX_SHADOW_DEPTH) {
          const nested = qsa(child.shadowRoot, sel, curDepth + 1, seenSet, rootSet);
          for (const item of nested) results.push(item);
        }
        walkChildren(child, curDepth);
      }
    };
    walkChildren(root, depth);
  }
  return results;
}
function buttonLabel(b) {
  return (b.innerText || b.textContent || (b.getAttribute && b.getAttribute("aria-label")) || "").trim();
}

// Extract element text while excluding button subtrees from card classification.
function isButtonLikeEl(el) {
  if (!el) return false;
  if (typeof el.matches === "function") { try { return el.matches(BUTTON_SELECTOR); } catch (e) {} }
  return false;
}
function isPermissionActionButton(el) {
  if (!isButtonLikeEl(el)) return false;
  if (typeof el.hasAttribute === "function" && el.hasAttribute("aria-expanded")) return false;
  const label = buttonLabel(el);
  if (!label) return true;
  return isPersistentAllowButtonText(label)
    || isAllowButtonText(label)
    || isGemBannerAllowButtonText(label)
    || isDenyButtonText(label);
}
function textExcludingButtons(node) {
  if (!node) return "";
  if (node.nodeType === 3) return node.data || "";       // text
  if (node.nodeType !== 1 && node.nodeType !== 9) return ""; // Elements and documents only.
  if (isButtonLikeEl(node)) return "";                     // Skip button subtrees.
  let out = "";
  if (node.childNodes) for (const c of node.childNodes) out += textExcludingButtons(c);
  return out;
}
function nonButtonText(node) { return textExcludingButtons(node); }
function cardClassificationText(node, depth = 0) {
  if (!node || depth > H2W_MAX_SHADOW_DEPTH) return "";
  if (node.nodeType === 3) return node.data || "";
  if (node.nodeType !== 1 && node.nodeType !== 9 && node.nodeType !== 11) return "";
  if (node.nodeType === 1 && isPermissionActionButton(node)) return "";
  let out = "";
  if (node.shadowRoot && depth < H2W_MAX_SHADOW_DEPTH) {
    out += cardClassificationText(node.shadowRoot, depth + 1);
  }
  if (node.childNodes) {
    for (const c of node.childNodes) out += cardClassificationText(c, depth);
  }
  return out;
}
function permissionActionButtonsIn(node) {
  return qsa(node, BUTTON_SELECTOR).filter((b) => {
    if (typeof b.hasAttribute === "function" && b.hasAttribute("aria-expanded")) return false;
    const label = buttonLabel(b);
    if (!label) return false;
    return isPersistentAllowButtonText(label)
      || isAllowButtonText(label)
      || isGemBannerAllowButtonText(label)
      || isDenyButtonText(label);
  });
}
const H2W_TITLE_SLOT_SELECTOR = [
  '[slot="title"]',
  '[class*="title"]',
  '[class*="header"]',
  '[class*="heading"]',
  '[class*="app-name"]',
  '[class*="extension-name"]',
  '[data-test-id*="title"]',
  '[data-test-id*="header"]',
  "h1",
  "h2",
  "h3",
  "h4",
  "strong",
  "button[aria-expanded]",
].join(", ");
function isGemBannerContainer(el) {
  if (!el || el.nodeType !== 1) return false;
  if (typeof el.matches === "function") {
    try {
      if (el.matches(".gem-banner-container")) return true;
    } catch (_) {}
  }
  const cls = String((typeof el.getAttribute === "function" && el.getAttribute("class")) || el.className || "");
  return /(?:^|\s)gem-banner-container(?:\s|$)/i.test(cls);
}
function titleSlotNodesIn(container) {
  return qsa(container, H2W_TITLE_SLOT_SELECTOR).filter((el) => !isPermissionActionButton(el));
}
function titleSlotTextIn(container) {
  const slots = titleSlotNodesIn(container);
  if (!slots.length) return "";
  return slots.map((el) => cardClassificationText(el)).join(" ").replace(/\s+/g, " ").trim();
}
function isGemBannerOwnedByMmmux(banner, btn = null) {
  if (!banner) return false;
  const innerTitleNodes = titleSlotNodesIn(banner);
  if (innerTitleNodes.length > 0) {
    const innerTitleText = innerTitleNodes.map((el) => cardClassificationText(el)).join(" ").trim();
    if (H2W_MMMUX_APP_RE.test(innerTitleText)) return true;
  } else if (H2W_MMMUX_APP_RE.test(cardClassificationText(banner))) {
    return true;
  }
  const baseActions = permissionActionButtonsIn(banner);
  if (baseActions.length === 0) return false;
  const baseSet = new Set(baseActions);
  const doc = (btn && btn.ownerDocument) || banner.ownerDocument || null;
  const max = (doc && (doc.body || doc.documentElement)) || null;
  let cur = banner;
  for (let step = 0; step < 3; step += 1) {
    const anc = parentOrShadowHost(cur);
    if (!anc || anc === max || /^(BODY|HTML|MAIN|CHAT-HISTORY|INFINITE-SCROLLER)$/i.test(String(anc.tagName || ""))) break;
    const ancCls = String((typeof anc.getAttribute === "function" && anc.getAttribute("class")) || anc.className || "");
    if (/(?:^|\s)conversation-container(?:\s|$)/i.test(ancCls)) break;
    const ancActions = permissionActionButtonsIn(anc);
    if (ancActions.length !== baseActions.length || ancActions.some((b) => !baseSet.has(b))) break;
    if (H2W_MMMUX_APP_RE.test(titleSlotTextIn(anc))) return true;
    cur = anc;
  }
  return false;
}
function gemBannerCardForButton(btn) {
  let node = parentOrShadowHost(btn);
  const max = (btn.ownerDocument && (btn.ownerDocument.body || btn.ownerDocument.documentElement)) || null;
  while (node && node !== max) {
    if (isGemBannerContainer(node) && hasDenyButton(node)) {
      const text = cardClassificationText(node);
      if (isPermissionDialogText(text) || H2W_GEM_BANNER_CONFIRM_RE.test(text)) {
        return node;
      }
      return null;
    }
    node = parentOrShadowHost(node);
  }
  return null;
}
function isHerdrPermissionCardForButton(card, btn = null) {
  if (!card) return false;
  if (H2W_MMMUX_APP_RE.test(cardClassificationText(card))) return true;
  const baseActions = permissionActionButtonsIn(card);
  if (baseActions.length === 0) return false;
  const baseSet = new Set(baseActions);
  const doc = (btn && btn.ownerDocument) || card.ownerDocument || null;
  const max = (doc && (doc.body || doc.documentElement)) || null;
  let cur = card;
  for (let step = 0; step < 3; step += 1) {
    const anc = parentOrShadowHost(cur);
    if (!anc || anc === max || /^(BODY|HTML|MAIN)$/i.test(String(anc.tagName || ""))) break;
    const ancActions = permissionActionButtonsIn(anc);
    if (ancActions.length !== baseActions.length || ancActions.some((b) => !baseSet.has(b))) break;
    if (H2W_MMMUX_APP_RE.test(cardClassificationText(anc))) return true;
    cur = anc;
  }
  return false;
}
function isHerdrPermissionCard(card) {
  return isHerdrPermissionCardForButton(card, null);
}

// Require an explicit deny or cancel action.
function hasDenyButton(card) {
  return qsa(card, BUTTON_SELECTOR).some((b) => isDenyButtonText(buttonLabel(b)));
}

// Recognize classic dialog containers for fallback.
function isDialogContainer(el) {
  if (!el || el.nodeType !== 1) return false;
  const tag = String(el.tagName || "").toUpperCase();
  if (tag === "MAT-DIALOG-CONTAINER" || tag === "DIALOG") return true;
  const role = (typeof el.getAttribute === "function" && el.getAttribute("role")) || "";
  if (role === "dialog" || role === "alertdialog") return true;
  const cls = el.className || "";
  return /modal|dialog/i.test(cls);
}

// Find the smallest bounded action area containing this button and an explicit deny.
// Prefer ChatGPT's exact data-testid, then fall back to the nearest deny ancestor.
const TOOL_ACTION_BUTTONS_ID = "tool-action-buttons";
function actionAreaFor(btn) {
  // Pass 1: exact data-testid action area.
  const max = (btn.ownerDocument && (btn.ownerDocument.body || btn.ownerDocument.documentElement)) || null;
  for (let node = btn; node && node !== max; node = parentOrShadowHost(node)) {
    if (typeof node.getAttribute === "function" && node.getAttribute("data-testid") === TOOL_ACTION_BUTTONS_ID) {
      if (hasDenyButton(node)) return node;
      return null; // Do not expand an exact action area that lacks a deny action.
    }
  }
  // Pass 2: nearest ancestor containing a deny action.
  let node = parentOrShadowHost(btn);
  while (node && node !== max) {
    if (hasDenyButton(node)) return node;
    node = parentOrShadowHost(node);
  }
  return null;
}

// Exact path: bounded deny/allow action area with permission text above it.
function preciseCardForButton(btn) {
  const area = actionAreaFor(btn);
  if (!area) return null;
  if (isPermissionDialogText(cardClassificationText(area))) return area;
  let node = parentOrShadowHost(area);
  const max = (btn.ownerDocument && (btn.ownerDocument.body || btn.ownerDocument.documentElement)) || null;
  while (node && node !== max) {
    if (isPermissionDialogText(cardClassificationText(node))) return node;
    node = parentOrShadowHost(node);
  }
  return null;
}

// Generic fallback accepts only classic dialogs with permission text and a deny action.
function dialogCardForButton(btn) {
  let node = parentOrShadowHost(btn);
  const max = (btn.ownerDocument && (btn.ownerDocument.body || btn.ownerDocument.documentElement)) || null;
  while (node && node !== max) {
    if (isDialogContainer(node) && isPermissionDialogText(cardClassificationText(node)) && hasDenyButton(node)) return node;
    node = parentOrShadowHost(node);
  }
  return null;
}

// Whether this button is safe to auto-click as Allow.
function isClickableAllowButton(btn, labelPredicate = isAllowButtonText) {
  if (!btn) return false;
  if (btn.isConnected === false) return false;
  const hasAttr = typeof btn.hasAttribute === "function";
  const getAttr = typeof btn.getAttribute === "function";
  // enabled
  if (btn.disabled === true || (hasAttr && btn.hasAttribute("disabled"))) return false;
  if (getAttr && btn.getAttribute("aria-disabled") === "true") return false;
  // visible
  if (btn.hidden === true || (hasAttr && btn.hasAttribute("hidden"))) return false;
  if (getAttr && btn.getAttribute("aria-hidden") === "true") return false;
  // Exclude dropdown triggers.
  if (hasAttr && btn.hasAttribute("aria-haspopup")) return false;
  // Exclude aria labels that clearly indicate menus or more-actions controls.
  const aria = getAttr ? (btn.getAttribute("aria-label") || "").trim() : "";
  if (/menu|dropdown|more actions|更多操作|下拉|菜单/i.test(aria)) return false;
  // Require explicit affirmative text.
  const label = buttonLabel(btn);
  if (!label) return false;
  return labelPredicate(label);
}

// Find a clickable Allow action and its permission card within root.
function findAllowAction(root, options = null) {
  const doc = root || document;
  const btns = qsa(doc, BUTTON_SELECTOR);
  const requireMmmuxCard = options?.requireMmmuxCard === true;
  // Pass 0: for Herdr/mmmux permission cards, prefer the explicit persistent
  // action when present. Other apps keep the existing one-time Allow behavior.
  for (const b of btns) {
    if (!isClickableAllowButton(b, isPersistentAllowButtonText)) continue;
    const card = preciseCardForButton(b) || dialogCardForButton(b);
    if (card && isHerdrPermissionCardForButton(card, b)) return { button: b, card };
  }
  // Pass 0.5: Gemini `.gem-banner-container` sensitive-info confirmation cards.
  // Strictly gated by title-slot Mmmux ownership verification (fail closed).
  for (const b of btns) {
    if (!isClickableAllowButton(b, isGemBannerAllowButtonText)) continue;
    const banner = gemBannerCardForButton(b);
    if (banner && isGemBannerOwnedByMmmux(banner, b)) {
      return { button: b, card: banner, isGemBanner: true };
    }
  }
  // Pass 1: exact tool-action path.
  for (const b of btns) {
    if (!isClickableAllowButton(b)) continue;
    const card = preciseCardForButton(b);
    if (card && (!requireMmmuxCard || isHerdrPermissionCardForButton(card, b))) return { button: b, card };
  }
  // Pass 2: classic dialog fallback.
  for (const b of btns) {
    if (!isClickableAllowButton(b)) continue;
    const card = dialogCardForButton(b);
    if (card && (!requireMmmuxCard || isHerdrPermissionCardForButton(card, b))) return { button: b, card };
  }
  return null;
}

function dispatchPermissionClick(btn) {
  if (typeof btn?.dispatchEvent === "function") {
    const eventInit = { bubbles: true, cancelable: true, view: typeof window !== "undefined" ? window : null };
    try {
      if (typeof PointerEvent === "function") {
        btn.dispatchEvent(new PointerEvent("pointerdown", { ...eventInit, pointerId: 1, pointerType: "mouse", isPrimary: true }));
      }
    } catch (_) {}
    try {
      if (typeof MouseEvent === "function") {
        btn.dispatchEvent(new MouseEvent("mousedown", eventInit));
      }
    } catch (_) {}
    try {
      if (typeof PointerEvent === "function") {
        btn.dispatchEvent(new PointerEvent("pointerup", { ...eventInit, pointerId: 1, pointerType: "mouse", isPrimary: true }));
      }
    } catch (_) {}
    try {
      if (typeof MouseEvent === "function") {
        btn.dispatchEvent(new MouseEvent("mouseup", eventInit));
      }
    } catch (_) {}
  }
  btn.click();
}

// Factory shared with wake.js; supports bounded retry when a confirmation card
// stays mounted after the initial click (default: 600ms delay, max 3 retries).
function createPermissionClicker(options = null) {
  const clickState = new WeakMap();
  const retryDelayMs = Number.isFinite(options?.retryDelayMs) && options.retryDelayMs >= 0
    ? options.retryDelayMs
    : H2W_PERM_RETRY_DELAY_MS;
  const maxRetries = Number.isInteger(options?.maxRetries) && options.maxRetries >= 0
    ? options.maxRetries
    : H2W_PERM_MAX_RETRIES;
  return {
    findCandidate(root) {
      return findAllowAction(root, options);
    },
    tryClick(root, now = Date.now()) {
      const found = findAllowAction(root, options);
      if (!found) return { handled: false };
      const btn = found.button;
      const state = clickState.get(btn) || null;
      if (state) {
        if (state.attempts > maxRetries) {
          return { handled: false, duplicate: true, exhausted: true, attempts: state.attempts };
        }
        if (now - state.lastClickAt < retryDelayMs) {
          return { handled: false, duplicate: true, retryPending: true, attempts: state.attempts };
        }
        dispatchPermissionClick(btn);
        const nextAttempts = state.attempts + 1;
        clickState.set(btn, { attempts: nextAttempts, lastClickAt: now });
        return {
          handled: true,
          retry: true,
          button: btn,
          card: found.card,
          isGemBanner: Boolean(found.isGemBanner),
          attempts: nextAttempts,
        };
      }
      dispatchPermissionClick(btn);
      clickState.set(btn, { attempts: 1, lastClickAt: now });
      return {
        handled: true,
        button: btn,
        card: found.card,
        isGemBanner: Boolean(found.isGemBanner),
        attempts: 1,
      };
    },
    recordAttempt(btn, now = Date.now()) {
      if (!btn) return 0;
      const state = clickState.get(btn) || { attempts: 0, lastClickAt: 0 };
      const nextAttempts = state.attempts + 1;
      clickState.set(btn, { attempts: nextAttempts, lastClickAt: now });
      return nextAttempts;
    },
    isClicked(btn) {
      const state = btn ? clickState.get(btn) : null;
      return Boolean(state && state.attempts > 0);
    },
    canRetry(btn, now = Date.now()) {
      const state = btn ? clickState.get(btn) : null;
      return Boolean(state && state.attempts <= maxRetries && (now - state.lastClickAt) >= retryDelayMs);
    },
    isRetryPending(btn, now = Date.now()) {
      const state = btn ? clickState.get(btn) : null;
      return Boolean(state && (state.attempts <= maxRetries || (now - state.lastClickAt) < retryDelayMs));
    },
    nextRetryDelayMs(btn, now = Date.now()) {
      const state = btn ? clickState.get(btn) : null;
      if (!state || state.attempts > maxRetries) return 0;
      return Math.max(0, retryDelayMs - (now - state.lastClickAt));
    },
  };
}

// Test hook for pure logic without Chrome globals.
window.__H2W_PERMISSION__ = {
  H2W_PERM_RETRY_DELAY_MS,
  H2W_PERM_MAX_RETRIES,
  isPermissionDialogText,
  isAllowButtonText,
  isPersistentAllowButtonText,
  isGemBannerAllowButtonText,
  isGemBannerContainer,
  gemBannerCardForButton,
  isGemBannerOwnedByMmmux,
  isHerdrPermissionCard,
  isHerdrPermissionCardForButton,
  isDenyButtonText,
  buttonLabel,
  nonButtonText,
  cardClassificationText,
  hasDenyButton,
  isDialogContainer,
  actionAreaFor,
  TOOL_ACTION_BUTTONS_ID,
  preciseCardForButton,
  dialogCardForButton,
  isClickableAllowButton,
  findAllowAction,
  createPermissionClicker,
  BUTTON_SELECTOR,
};

window.__H2W_ADAPTER__ = null; // Provider scripts register one concrete adapter here.
