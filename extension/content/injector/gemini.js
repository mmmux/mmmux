// injector/gemini.js — gemini.google.com browser-control adapter
// Provider-native selectors and ids stay inside this adapter and never become
// Herdr core mutation inputs or portable resource identity.
const GEMINI_ADAPTER_CAPABILITIES = Object.freeze({
  browserActuation: true,
  stopGeneration: true,
});
const GEMINI_ADAPTER_POLICY = Object.freeze({
  experimentalStorageFlag: null,
  operationalHud: true,
  submitAckTimeoutMs: 4000,
  jsonBridge: false,
  boundedSingleShotSubmit: true,
  boundedSubmitPrimitive: "click",
  exactTurnReference: true,
  exactComposerMatch: true,
  requireHydratedConversationForRegistration: true,
});

// Live UAT (2026-12-14): Gemini chats use 16 lowercase hex IDs under /app/<id>
// or /u/<0..=99>/app/<id>; Spark routes keep /u/<n>/spark/chat/<id>.
const GEMINI_APP_PATH_RE = /^(?:\/u\/(0|[1-9][0-9]?))?\/app\/([0-9a-f]{16})\/?$/;
const GEMINI_SPARK_PATH_RE = /^\/u\/([0-9]{1,3})\/spark\/chat\/([^/?#]+)\/?$/;
const GEMINI_COMPOSER_SELECTORS = Object.freeze([
  'rich-textarea div.ql-editor.textarea[contenteditable="true"]',
  'rich-textarea div.ql-editor[contenteditable="true"]',
  'div.ql-editor.textarea[contenteditable="true"]',
  'div.ql-editor[contenteditable="true"]',
  'rich-textarea [role="textbox"][contenteditable="true"]',
  '[contenteditable="true"][role="textbox"]',
]);
const GEMINI_COMPOSER_WRAPPER_SELECTOR = "input-area-v2, .input-area-container";
const GEMINI_SEND_LABEL_RE = /^(?:send message|send|submit|发送消息|发送|傳送訊息|傳送|發送訊息|發送|送信)$/i;
const GEMINI_STOP_LABEL_RE = /^(?:stop response|stop|stop generating|stop streaming|stop output|stop reply|stop answer|interrupt|interrupt response|停止回应|停止响应|停止回答|停止生成|停止输出|停止回复|停止|停止回應|停止響應|停止產生|停止輸出|停止回覆|中断|中斷|中止|回答を停止|応答を停止|生成を停止)$/i;
const GEMINI_STOPPED_STATUS_RE = /\byou stopped this response\b|已停止(?:生成|回应|响应|回答|回复)|已停止產生|応答を停止しました/i;
const GEMINI_ASCII_EMAIL_RE = /^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$/;
const GEMINI_DISPLAY_EMAIL_RE = /^[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,24}$/;
const GEMINI_USER_INDEX_RE = /^(?:0|[1-9][0-9]?)$/;
const GEMINI_NON_ACCOUNT_ANCESTORS = "model-response, model-response-content, message-content, user-query, .conversation-container, chat-history, infinite-scroller";
const GEMINI_ACCOUNT_CHROME_SELECTOR = 'header, [role="banner"], #gb, top-bar-actions, [data-ogsr-up], [data-ogsr-fb]';
const GEMINI_ACCOUNT_GB_CLASS_RE = /(?:^|\s)gb_[A-Za-z0-9_-]+(?:\s|$)/;
const GEMINI_NON_ANSWER_ANCESTORS = 'model-thoughts, thinking-overlay, spark-thinking-steps, remy-goal-status-footer, message-actions, [role="status"]';
const GEMINI_NON_ANSWER_STRIP_SELECTOR = '.cdk-visually-hidden, .screen-reader-model-response-label, .code-block-decoration, .header-formatted, model-thoughts, thinking-overlay, spark-thinking-steps, remy-goal-status-footer, message-actions, [role="status"]';
const GEMINI_BLOCK_TAG_RE = /^(?:p|div|li|ul|ol|h[1-6]|tr|table|pre|blockquote|section|article|header|footer|message-content|model-response|user-query)$/;
const GEMINI_TABLE_CELL_RE = /^(?:td|th)$/;

function normalizeStrictAsciiEmail(rawValue) {
  if (typeof rawValue !== "string") return null;
  const trimmed = rawValue.trim();
  if (!trimmed || trimmed.length > 320) return null;
  // Validate strict ASCII characters BEFORE lowercasing so Unicode homoglyphs
  // like U+212A (Kelvin K) cannot normalize into ASCII "k".
  if (!GEMINI_ASCII_EMAIL_RE.test(trimmed)) return null;
  const lower = trimmed.toLowerCase();
  const atIdx = lower.indexOf("@");
  const local = lower.slice(0, atIdx);
  const domain = lower.slice(atIdx + 1);
  if (!local || local.length > 64 || !domain || domain.length > 255) return null;
  if (local.startsWith(".") || local.endsWith(".") || local.includes("..")) return null;
  const labels = domain.split(".");
  if (labels.length < 2) return null;
  for (const label of labels) {
    if (!label || label.length > 63 || label.startsWith("-") || label.endsWith("-")) return null;
  }
  return /^[a-z]{2,}$/.test(labels[labels.length - 1]) ? lower : null;
}

// Whitespace-canonical FNV-1a 32-bit digest for verifying turn container text
// against accepted user message refs.
function geminiCanonicalTextDigest(text) {
  const canonical = String(text || "").replace(/[\u00a0\ufeff]/g, " ").split(/\s+/u).filter(Boolean).join(" ");
  let hash = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(canonical)) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

function emitCleanTextChunk(state, rawText) {
  const text = String(rawText ?? "");
  if (!text) return;
  if (state.pendingBreak && state.chunks.length > 0) {
    const prev = state.chunks[state.chunks.length - 1];
    if (!prev.endsWith("\n") && !text.startsWith("\n")) {
      state.chunks.push("\n");
    }
  } else if (state.pendingCellTab && state.chunks.length > 0) {
    const prev = state.chunks[state.chunks.length - 1];
    if (!prev.endsWith("\n") && !prev.endsWith("\t") && !text.startsWith("\n") && !text.startsWith("\t")) {
      state.chunks.push("\t");
    }
  }
  state.pendingBreak = false;
  state.pendingCellTab = false;
  state.chunks.push(text);
}

function readGeminiComputedOrInlineStyle(el) {
  let computed = null;
  try {
    if (typeof getComputedStyle === "function" && el) computed = getComputedStyle(el);
  } catch (_) {}
  const inlineStyle = String(el?.getAttribute?.("style") || "");
  const compVis = String(computed?.visibility || "").trim().toLowerCase();
  const compDisp = String(computed?.display || "").trim().toLowerCase();
  const compOpac = computed?.opacity != null ? String(computed.opacity).trim() : "";
  const styleVis = String(el?.style?.visibility || "").trim().toLowerCase();
  const styleDisp = String(el?.style?.display || "").trim().toLowerCase();
  const styleOpac = el?.style?.opacity != null ? String(el.style.opacity).trim() : "";
  const inlineVis = inlineStyle.match(/(?:^|;)\s*visibility\s*:\s*([a-z-]+)/i)?.[1]?.toLowerCase() || "";
  const inlineDisp = inlineStyle.match(/(?:^|;)\s*display\s*:\s*([a-z-]+)/i)?.[1]?.toLowerCase() || "";
  const inlineOpac = inlineStyle.match(/(?:^|;)\s*opacity\s*:\s*([0-9.+-]+)/i)?.[1] || "";
  return {
    visibility: compVis || styleVis || inlineVis,
    display: compDisp || styleDisp || inlineDisp,
    opacity: compOpac !== "" ? compOpac : (styleOpac !== "" ? styleOpac : inlineOpac),
  };
}

function isGeminiSignOutLinkVisible(el) {
  if (!el || el.isConnected === false) return false;
  for (let cur = el; cur; cur = cur.parentElement) {
    if (cur.hidden === true) return false;
    if (typeof cur.hasAttribute === "function" && cur.hasAttribute("hidden")) return false;
    if (typeof cur.hasAttribute !== "function" && cur.getAttribute?.("hidden") != null) return false;
    if (String(cur.getAttribute?.("aria-hidden") || "").trim().toLowerCase() === "true") return false;
    const { visibility, display, opacity } = readGeminiComputedOrInlineStyle(cur);
    if (visibility === "hidden" || visibility === "collapse" || display === "none") return false;
    if (opacity !== "" && Number(opacity) === 0) return false;
  }
  if (el.offsetParent !== null) return true;
  try {
    const r = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
    return Boolean(r && r.width > 0 && r.height > 0);
  } catch (_) {
    return false;
  }
}

class GeminiAdapter extends BaseAdapter {
  constructor() {
    super();
    this._submitBaseline = null;
    this._stoppedUserRefs = new Set();
    this._stoppedTurnKeys = new Set();
    this._stoppedContainers = new WeakSet();
    this._turnsWithLaterContainer = new Set();
    this._settledCompleteMaxLen = new Map();
    this._syntheticContainerIds = new WeakMap();
    this._syntheticContainerSeq = 0;
  }

  get name() { return "gemini"; }
  get capabilities() { return GEMINI_ADAPTER_CAPABILITIES; }
  get policy() { return GEMINI_ADAPTER_POLICY; }
  get needsMainWorldInsert() { return true; }

  getConversationIdentity() {
    try {
      const url = new URL(location.href);
      if (url.origin !== "https://gemini.google.com") return null;
      const appMatch = url.pathname.match(GEMINI_APP_PATH_RE);
      if (appMatch) {
        const userSlot = appMatch[1] ?? null;
        const sessionId = appMatch[2];
        return {
          kind: "app",
          userSlot,
          sessionId,
          convKey: `${url.origin}/app/${sessionId}`,
        };
      }
      const sparkMatch = url.pathname.match(GEMINI_SPARK_PATH_RE);
      if (!sparkMatch) return null;
      const sessionId = decodeURIComponent(sparkMatch[2]);
      if (!sessionId || sessionId.length > 512 || /[\u0000-\u001f\u007f]/.test(sessionId)) return null;
      return {
        kind: "spark",
        userSlot: sparkMatch[1],
        sessionId,
        convKey: `${url.origin}/u/${sparkMatch[1]}/spark/chat/${encodeURIComponent(sessionId)}`,
      };
    } catch (_) {
      return null;
    }
  }

  getSessionIdentity() {
    return this.getConversationIdentity()?.sessionId || null;
  }

  getConversationKey() {
    return this.getConversationIdentity()?.convKey || null;
  }

  getNativeSessionIdentity() {
    return this.getSessionIdentity();
  }

  getCanonicalConversationUrl() {
    return this.getConversationKey();
  }

  hasClassToken(element, token) {
    if (!element || !token) return false;
    if (typeof element.classList?.contains === "function") {
      return element.classList.contains(token);
    }
    const raw = String(element.getAttribute?.("class") || element.className || "");
    return raw.split(/\s+/).includes(token);
  }

  normalizeLabel(text) {
    return String(text || "").replace(/\s+/g, " ").trim();
  }

  getComposerScope() {
    const input = this.getInputEl();
    if (!input) return null;
    return input.closest?.(GEMINI_COMPOSER_WRAPPER_SELECTOR) || null;
  }

  isWithinComposerScope(element) {
    if (!element) return false;
    const composerScope = this.getComposerScope();
    if (!composerScope) return false;
    if (typeof composerScope.contains === "function") {
      return composerScope.contains(element);
    }
    let cursor = element;
    while (cursor) {
      if (cursor === composerScope) return true;
      cursor = cursor.parentElement;
    }
    return false;
  }

  readDisplayStyle(el) {
    return readGeminiComputedOrInlineStyle(el);
  }

  isElementHiddenByStyleOrAttr(el) {
    for (let cur = el; cur; cur = cur.parentElement) {
      if (cur.hidden === true) return true;
      if (typeof cur.hasAttribute === "function" && cur.hasAttribute("hidden")) return true;
      if (typeof cur.hasAttribute !== "function" && cur.getAttribute?.("hidden") != null) return true;
      const { visibility, display, opacity } = this.readDisplayStyle(cur);
      if (visibility === "hidden" || visibility === "collapse" || display === "none") return true;
      if (opacity !== "" && Number(opacity) === 0) return true;
    }
    return false;
  }

  isNodeVisibleForText(el) {
    if (!el || el.isConnected === false) return false;
    if (this.isElementHiddenByStyleOrAttr(el)) return false;
    const { display } = this.readDisplayStyle(el);
    if (display === "contents") return true;
    if (this.elementVisible(el)) return true;
    const children = el.children ? [...el.children] : [];
    return children.length > 0 && children.some((child) => this.isNodeVisibleForText(child));
  }

  elementVisible(el) {
    if (!super.elementVisible(el)) return false;
    return !this.isElementHiddenByStyleOrAttr(el);
  }

  getInputEl() {
    for (const selector of GEMINI_COMPOSER_SELECTORS) {
      for (const element of document.querySelectorAll(selector)) {
        if (element && this.elementVisible(element) && element.closest?.(GEMINI_COMPOSER_WRAPPER_SELECTOR)) {
          return element;
        }
      }
    }
    return null;
  }

  matchesUniquelyForMainWorld(selector, target) {
    if (!selector || !target) return false;
    const all = [...document.querySelectorAll(selector)];
    return all.length === 1 && all[0] === target;
  }

  getWatchMainWorldSelector() {
    const input = this.getInputEl();
    if (!input) return null;
    if (input.id && typeof CSS?.escape === "function") {
      const byId = `#${CSS.escape(input.id)}[contenteditable="true"]`;
      if (this.matchesUniquelyForMainWorld(byId, input)) return byId;
    }
    const scope = this.getComposerScope();
    const wrapper = scope?.tagName && String(scope.tagName).toLowerCase() === "input-area-v2"
      ? "input-area-v2"
      : (scope ? ".input-area-container" : null);
    if (!wrapper) return null;
    for (const candidate of GEMINI_COMPOSER_SELECTORS) {
      const scoped = `${wrapper} ${candidate}`;
      if (this.matchesUniquelyForMainWorld(scoped, input)) {
        return scoped;
      }
    }
    return null;
  }

  _parseAtMentionItemKey(el) {
    if (!el || el.nodeType !== 1 || typeof el.getAttribute !== "function") return null;
    const raw = String(el.getAttribute("data-item-key") || "").trim();
    if (!raw) return null;
    const colonIdx = raw.indexOf(":");
    const dblColonIdx = raw.indexOf("::");
    if (colonIdx < 0 || dblColonIdx < 0 || dblColonIdx <= colonIdx) return null;
    const kind = raw.slice(0, colonIdx).trim();
    const id = raw.slice(colonIdx + 1, dblColonIdx).trim();
    const title = raw.slice(dblColonIdx + 2).trim();
    const isCustomMcp = /^custom_mcp__/i.test(id);
    const isNotebook = /(?:^|[:_/-])(?:notebook|notebooklm|knowledge|source)(?:$|[:_/-])/i.test(id);
    const isStyle = kind === "6" || /(?:^|[:_/-])styles?(?:$|[:_/-])/i.test(id);
    const isResource = isStyle || isNotebook || /(?:^|[:_/-])(?:google_?drive|drive|file|files|doc|docs|gem|gems)(?:$|[:_/-])/i.test(id);
    const isBuiltInTool = !isCustomMcp && !isResource && /(?:_mcp|_tool|_connector|_extension)$/i.test(id);
    return { raw, kind, id, title, isCustomMcp, isBuiltInTool, isStyle, isNotebook, isResource };
  }

  _getMentionGroupHeaderText(el) {
    if (!el || el.nodeType !== 1) return "";
    const group = typeof el.closest === "function"
      ? el.closest('.at-mentions-v2-group, [role="group"]')
      : null;
    if (!group || typeof group.querySelector !== "function") return "";
    const header = group.querySelector(".at-mentions-v2-group-header");
    if (!header) return "";
    return String(header.textContent || "")
      .replace(/[\u200b-\u200d\u2060\uFEFF]/g, "")
      .replace(/\s+/g, " ")
      .trim();
  }

  _isNotebookResourceElement(el) {
    if (!el || el.nodeType !== 1) return false;
    const NOTEBOOK_HEADER_RE = /^(?:notebooks?|notebooklm|sources?|knowledge(?:\s+sources?)?|笔记本|知识库|来源|ノートブック|ソース)$/i;
    const groupHeader = this._getMentionGroupHeaderText(el);
    if (groupHeader && NOTEBOOK_HEADER_RE.test(groupHeader)) return true;
    const parsed = this._parseAtMentionItemKey(el);
    if (parsed?.isNotebook) return true;
    const getAttr = (name) => (typeof el.getAttribute === "function" ? el.getAttribute(name) : null);
    if (String(getAttr("data-notebook-id") || "").trim() || String(getAttr("data-source-id") || "").trim()) return true;
    const toolName = String(getAttr("data-mention-tool-name") || "").trim();
    if (toolName && /(?:^|[_-])(?:notebook|notebooklm)(?:$|[_-])/i.test(toolName)) return true;
    const NOTEBOOK_TOKEN_RE = /(?:^|[^a-z])(?:notebook|notebooks|notebooklm)(?:[^a-z]|$)|笔记本|ノートブック/i;
    const inspect = (node) => {
      if (!node || node.nodeType !== 1) return false;
      const ng = (name) => (typeof node.getAttribute === "function" ? node.getAttribute(name) : null);
      const tag = String(node.tagName || "").toUpperCase();
      if (tag === "NOTEBOOK-CHIP" || tag === "NOTEBOOK-ITEM" || tag === "KNOWLEDGE-SOURCE-CHIP") return true;
      if (String(ng("data-notebook-id") || "").trim() || String(ng("data-source-id") || "").trim()) return true;
      const nt = String(ng("data-mention-tool-name") || "").trim();
      if (nt && /(?:^|[_-])(?:notebook|notebooklm)(?:$|[_-])/i.test(nt)) return true;
      const cls = String(ng("class") || node.className || "");
      if (cls && NOTEBOOK_TOKEN_RE.test(cls)) return true;
      for (const attr of ["href", "data-href", "data-url"]) {
        const val = String(ng(attr) || "").trim();
        if (val && /(?:^|\/)notebooks?(?:\/|$|\?)/i.test(val)) return true;
      }
      for (const attr of ["fonticon", "data-icon", "data-mat-icon-name"]) {
        const val = String(ng(attr) || "").trim();
        if (val && /(?:^|[_-])(?:book|books|menu_book|auto_stories|library_books|notebook|source_notes)(?:$|[_-])/i.test(val)) return true;
      }
      for (const attr of ["aria-label", "title", "aria-description", "data-subtitle", "data-description"]) {
        const val = String(ng(attr) || "").trim();
        if (val && NOTEBOOK_TOKEN_RE.test(val)) return true;
      }
      return false;
    };
    if (inspect(el)) return true;
    if (typeof el.querySelectorAll === "function") {
      for (const child of el.querySelectorAll("[data-notebook-id], [data-source-id], [data-mention-tool-name], notebook-chip, notebook-item, knowledge-source-chip, mat-icon, [href], [data-href], [data-url], [aria-label], [title], [data-subtitle], [data-description], span, div, small, p")) {
        if (inspect(child)) return true;
        const cTag = String(child?.tagName || "").toUpperCase();
        if (cTag === "SPAN" || cTag === "DIV" || cTag === "SMALL" || cTag === "P") {
          const ownText = String(child?.textContent || "")
            .replace(/[\u200b-\u200d\u2060\uFEFF]/g, "")
            .replace(/\s+/g, " ")
            .trim();
          if (ownText && ownText.length <= 48 && /^(?:notebook|notebooks|notebooklm|source|sources|knowledge|笔记本|知识库|来源|ノートブック|ソース)$/i.test(ownText)) {
            return true;
          }
        }
      }
    }
    return false;
  }

  _isUnconnectedToolOption(el) {
    if (!el || el.nodeType !== 1) return false;
    if (this._parseAtMentionItemKey(el)?.isCustomMcp) return false;
    const aria = String(el.getAttribute?.("aria-label") || "").replace(/\s+/g, " ").trim();
    if (aria && /\bconnect$/i.test(aria)) return true;
    if (typeof el.querySelectorAll === "function") {
      for (const node of el.querySelectorAll("span, div, small")) {
        const txt = String(node?.textContent || "")
          .replace(/[\u200b-\u200d\u2060\uFEFF]/g, "")
          .replace(/\s+/g, " ")
          .trim();
        if (txt && /^(?:connect|连接|接続)$/i.test(txt)) return true;
      }
    }
    return false;
  }

  _isNonConnectorResourceElement(el) {
    if (!el || el.nodeType !== 1) return false;
    const getAttr = (name) => (typeof el.getAttribute === "function" ? el.getAttribute(name) : null);
    const RESOURCE_GROUP_HEADER_RE = /^(?:notebooks?|notebooklm|styles?|gems?|files?|google\s+drive|drive|sources?|knowledge(?:\s+sources?)?|documents?|docs?|笔记本|样式|风格|文件|云端硬盘|来源|知识库|ノートブック|スタイル|ファイル|ドライブ|ソース)$/i;
    const groupHeader = this._getMentionGroupHeaderText(el);
    if (groupHeader && RESOURCE_GROUP_HEADER_RE.test(groupHeader)) return true;
    const parsedKey = this._parseAtMentionItemKey(el);
    if (parsedKey?.isResource) return true;
    const RESOURCE_TOOL_NAME_RE = /(?:^|[_-])(?:notebook|notebooklm|google_?drive|drive|file|files|doc|docs|gem|gems|style|styles|source|sources|knowledge)(?:$|[_-])/i;
    const RESOURCE_TAG_RE = /^(?:NOTEBOOK-CHIP|FILE-CHIP|SOURCE-CHIP|DRIVE-CHIP|GEM-CHIP|ATTACHMENT-CHIP|NOTEBOOK-ITEM|UPLOADED-FILE|KNOWLEDGE-SOURCE-CHIP)$/;
    const RESOURCE_TYPE_ATTRS = [
      "data-item-type",
      "data-resource-type",
      "data-source-type",
      "data-entity-type",
      "data-chip-type",
      "data-mention-type",
      "data-mention-kind",
      "data-category",
      "data-kind",
      "data-type",
    ];
    const RESOURCE_ID_ATTRS = [
      "data-notebook-id",
      "data-file-id",
      "data-drive-id",
      "data-gem-id",
      "data-source-id",
    ];
    const RESOURCE_TYPE_RE = /(?:^|[^a-z])(?:notebook|notebooks|notebooklm|google[-_]?drive|drive|file|files|attachment|attachments|knowledge|source|sources|document|doc|pdf|gem|gems|style|styles)(?:[^a-z]|$)/i;
    const RESOURCE_CLASS_RE = /(?:^|[^a-z])(?:notebook|notebooks|notebooklm|google[-_]?drive|drive[-_]?(?:file|item|chip|icon|option)|file[-_]?(?:chip|item|icon|attachment|option)|attachment[-_]?(?:chip|item|option)|knowledge[-_]?(?:source|chip|base|option)|source[-_]?(?:chip|item|pill|option)|gem[-_]?(?:chip|item|icon|option))|(?:^|[-_\s])(?:notebook|notebooks)(?:[-_\s]|$)/i;
    const RESOURCE_HREF_RE = /(?:^|\/)notebooks?(?:\/|$|\?)|drive\.google\.com|docs\.google\.com|(?:^|\/)gems?(?:\/|$|\?)/i;
    const RESOURCE_ICON_RE = /(?:^|[_-])(?:book|books|menu_book|auto_stories|library_books|notebook|description|article|draft|insert_drive_file|drive_file|drive_folder|drive_pdf|folder|folder_open|attach_file|attachment|sticky_note|sticky_note_2|note|docs|topic|diamond|snippet_folder|source_notes|newsstand)(?:$|[_-])/i;
    const RESOURCE_TEXT_RE = /\b(?:notebook|notebooks|notebooklm|google\s+drive|drive\s+file|knowledge\s+base|knowledge\s+source|notebook\s+source|source\s+file|file\s+attachment|uploaded\s+file|gem|gems)\b|(?:笔记本|云端硬盘|知识库|上传的文件|文件附件|来源文件|附件|ノートブック|ドキュメント|ソース|ファイル)/i;
    const RESOURCE_BADGE_EXACT_RE = /^(?:notebook|notebooks|notebooklm|drive|google\s+drive|file|files|attachment|source|sources|document|doc|pdf|gem|gems|style|styles|笔记本|样式|风格|文档|文件|附件|来源|知识库|ノートブック|スタイル|ファイル|ソース|ドキュメント)$/i;

    const inspectNode = (node) => {
      if (!node || node.nodeType !== 1) return false;
      const ng = (name) => (typeof node.getAttribute === "function" ? node.getAttribute(name) : null);
      const tag = String(node.tagName || "").toUpperCase();
      if (RESOURCE_TAG_RE.test(tag)) return true;
      for (const attr of RESOURCE_ID_ATTRS) {
        if (String(ng(attr) || "").trim()) return true;
      }
      const toolName = String(ng("data-mention-tool-name") || "").trim();
      if (toolName && RESOURCE_TOOL_NAME_RE.test(toolName)) return true;
      for (const attr of RESOURCE_TYPE_ATTRS) {
        const val = String(ng(attr) || "").trim();
        if (val && RESOURCE_TYPE_RE.test(val)) return true;
      }
      for (const attr of ["href", "data-href", "data-url"]) {
        const val = String(ng(attr) || "").trim();
        if (val && RESOURCE_HREF_RE.test(val)) return true;
      }
      const cls = String(ng("class") || node.className || "");
      if (cls && RESOURCE_CLASS_RE.test(cls)) return true;
      for (const attr of ["fonticon", "data-icon", "data-mat-icon-name"]) {
        const val = String(ng(attr) || "").trim();
        if (val && RESOURCE_ICON_RE.test(val)) return true;
      }
      if (tag === "MAT-ICON") {
        const iconText = String(node.textContent || "").replace(/\s+/g, " ").trim();
        if (iconText && RESOURCE_ICON_RE.test(iconText)) return true;
      }
      if (tag === "IMG") {
        const alt = String(ng("alt") || "").trim();
        const src = String(ng("src") || "").trim();
        if (alt && RESOURCE_TEXT_RE.test(alt)) return true;
        if (src && /(?:notebook|drive_icon|drive\.google|docs\.google)/i.test(src)) return true;
      }
      for (const attr of ["aria-label", "title", "aria-description", "data-subtitle", "data-description"]) {
        const val = String(ng(attr) || "").replace(/\s+/g, " ").trim();
        if (val && RESOURCE_TEXT_RE.test(val)) return true;
      }
      return false;
    };

    if (inspectNode(el)) return true;
    if (typeof el.querySelectorAll === "function") {
      const descendants = el.querySelectorAll(
        "notebook-chip, file-chip, source-chip, drive-chip, gem-chip, attachment-chip, mat-icon, img, [data-mention-tool-name], [data-notebook-id], [data-file-id], [data-drive-id], [data-gem-id], [data-source-id], [data-item-type], [data-resource-type], [data-source-type], [data-entity-type], [data-chip-type], [data-mention-type], [data-mention-kind], [data-category], [data-kind], [data-type], [data-icon], [data-mat-icon-name], [fonticon], [href], [data-href], [data-url], [aria-label], [title], [data-subtitle], [data-description], span, div, small, p",
      );
      for (const child of descendants) {
        if (inspectNode(child)) return true;
        const cTag = String(child?.tagName || "").toUpperCase();
        if (cTag === "SPAN" || cTag === "DIV" || cTag === "SMALL" || cTag === "P") {
          const ownText = String(child?.textContent || "")
            .replace(/[\u200b-\u200d\u2060\uFEFF]/g, "")
            .replace(/\s+/g, " ")
            .trim();
          if (ownText && ownText.length <= 48 && RESOURCE_BADGE_EXACT_RE.test(ownText)) {
            return true;
          }
        }
      }
    }
    const ownAria = String(getAttr("aria-label") || "").replace(/\s+/g, " ").trim();
    if (ownAria && RESOURCE_TEXT_RE.test(ownAria)) return true;
    return false;
  }

  _hasNonConnectorResourceAncestor(el, stopAt = null) {
    const STOP_TAGS = new Set(["BODY", "HTML", "INPUT-AREA-V2", "USER-QUERY", "MODEL-RESPONSE"]);
    let cur = el?.parentElement || null;
    let depth = 0;
    while (cur && depth < 3) {
      if (stopAt && cur === stopAt) break;
      const tag = String(cur.tagName || "").toUpperCase();
      if (STOP_TAGS.has(tag)) break;
      const ce = String(cur.getAttribute?.("contenteditable") || "").trim().toLowerCase();
      if (ce === "true") break;
      const cls = String(cur.getAttribute?.("class") || cur.className || "");
      if (/\binput-area-container\b/i.test(cls)) break;
      if (this._isNonConnectorResourceElement(cur)) return true;
      cur = cur.parentElement || null;
      depth += 1;
    }
    return false;
  }

  _isExplicitConnectorElement(el) {
    if (!el || el.nodeType !== 1) return false;
    if (this._isNonConnectorResourceElement(el)) return false;
    const parsedKey = this._parseAtMentionItemKey(el);
    if (parsedKey && (parsedKey.isCustomMcp || parsedKey.isBuiltInTool)) return true;
    const CONNECTOR_GROUP_HEADER_RE = /^(?:connectors?|extensions?|apps?|tools?|mcp(?:\s+servers?)?|integrations?|connected\s+apps?|连接器|扩展程序|应用|工具|コネクタ|拡張機能|アプリ|ツール)$/i;
    const groupHeader = this._getMentionGroupHeaderText(el);
    if (groupHeader && CONNECTOR_GROUP_HEADER_RE.test(groupHeader)) return true;
    const CONNECTOR_TOOL_NAME_RE = /^(?:custom_mcp__[a-z0-9_-]+|[a-z0-9_-]+_(?:mcp|tool|connector|extension))$/i;
    const CONNECTOR_TAG_RE = /^(?:EXTENSION-OPTION|CONNECTOR-OPTION|TOOL-OPTION|APP-OPTION|EXTENSION-CHIP|CONNECTOR-CHIP|TOOL-CHIP|MCP-CHIP|APP-CHIP)$/;
    const CONNECTOR_ID_ATTRS = ["data-extension-id", "data-tool-id", "data-connector-id", "data-app-id", "app-mention-name"];
    const CONNECTOR_TYPE_ATTRS = [
      "data-item-type",
      "data-resource-type",
      "data-source-type",
      "data-entity-type",
      "data-chip-type",
      "data-mention-type",
      "data-mention-kind",
      "data-category",
      "data-kind",
      "data-type",
    ];
    const CONNECTOR_TYPE_RE = /(?:^|[^a-z])(?:extension|extensions|connector|connectors|tool|tools|mcp|app|apps|plugin|plugins|integration|integrations)(?:[^a-z]|$)/i;
    const CONNECTOR_CLASS_RE = /(?:^|[^a-z])(?:extension|connector|mcp|tool-option|tool-chip|app-mention|app-chip|app-option|inline-mention|inline-selection-pill)(?:[^a-z]|$)/i;
    const CONNECTOR_ICON_RE = /(?:^|[_-])(?:extension|extensions|extension_on|cable|hub|api|webhook|integration_instructions|build|handyman|power|bolt|plug|plugin|apps|terminal|code_blocks|settings_input_component|mcp)(?:$|[_-])/i;
    const CONNECTOR_TEXT_RE = /\b(?:extension|extensions|connector|connectors|mcp|mcp\s+server|tool|tools|connected\s+app|integration|plugin)\b|(?:扩展程序|连接器|应用|工具|插件|拡張機能|コネクタ|アプリ|ツール)/i;
    const CONNECTOR_BADGE_EXACT_RE = /^(?:extension|extensions|connector|connectors|mcp|mcp\s+server|tool|tools|app|connected\s+app|integration|plugin|扩展程序|连接器|应用|工具|插件|拡張機能|コネクタ|アプリ|ツール)$/i;

    const inspectNode = (node) => {
      if (!node || node.nodeType !== 1) return false;
      const ng = (name) => (typeof node.getAttribute === "function" ? node.getAttribute(name) : null);
      const tag = String(node.tagName || "").toUpperCase();
      if (CONNECTOR_TAG_RE.test(tag)) return true;
      for (const attr of CONNECTOR_ID_ATTRS) {
        if (String(ng(attr) || "").trim()) return true;
      }
      const toolName = String(ng("data-mention-tool-name") || "").trim();
      if (toolName && CONNECTOR_TOOL_NAME_RE.test(toolName)) return true;
      if (tag === "IMG") {
        const src = String(ng("src") || "").trim();
        if (src && /domain=mmmux\.com/i.test(src)) return true;
      }
      for (const attr of CONNECTOR_TYPE_ATTRS) {
        const val = String(ng(attr) || "").trim();
        if (val && CONNECTOR_TYPE_RE.test(val)) return true;
      }
      const cls = String(ng("class") || node.className || "");
      if (cls && CONNECTOR_CLASS_RE.test(cls)) return true;
      for (const attr of ["fonticon", "data-icon", "data-mat-icon-name"]) {
        const val = String(ng(attr) || "").trim();
        if (val && CONNECTOR_ICON_RE.test(val)) return true;
      }
      if (tag === "MAT-ICON") {
        const iconText = String(node.textContent || "").replace(/\s+/g, " ").trim();
        if (iconText && CONNECTOR_ICON_RE.test(iconText)) return true;
      }
      for (const attr of ["aria-label", "title", "aria-description", "data-subtitle", "data-description"]) {
        const val = String(ng(attr) || "").replace(/\s+/g, " ").trim();
        if (val && CONNECTOR_TEXT_RE.test(val)) return true;
      }
      return false;
    };

    if (inspectNode(el)) return true;
    if (typeof el.querySelectorAll === "function") {
      const descendants = el.querySelectorAll(
        "mat-icon, img, [data-mention-tool-name], [data-extension-id], [data-tool-id], [data-connector-id], [data-app-id], [app-mention-name], [data-item-type], [data-resource-type], [data-source-type], [data-entity-type], [data-chip-type], [data-mention-type], [data-mention-kind], [data-category], [data-kind], [data-type], [data-icon], [data-mat-icon-name], [fonticon], [aria-label], [title], [data-subtitle], [data-description], span, div, small, p",
      );
      for (const child of descendants) {
        if (inspectNode(child)) return true;
        const cTag = String(child?.tagName || "").toUpperCase();
        if (cTag === "SPAN" || cTag === "DIV" || cTag === "SMALL" || cTag === "P") {
          const ownText = String(child?.textContent || "")
            .replace(/[\u200b-\u200d\u2060\uFEFF]/g, "")
            .replace(/\s+/g, " ")
            .trim();
          if (ownText && ownText.length <= 48 && CONNECTOR_BADGE_EXACT_RE.test(ownText)) {
            return true;
          }
        }
      }
    }
    return false;
  }

  _extractCandidateRawLabel(el, wantedLower) {
    const clean = (s) => String(s || "").replace(/[\u200b-\u200d\u2060\uFEFF]/g, "").replace(/\s+/g, " ").trim().replace(/^@+/, "");
    const parsedKey = this._parseAtMentionItemKey(el);
    if (parsedKey?.title) {
      const val = clean(parsedKey.title);
      if (val && val.toLowerCase() === wantedLower) return val;
    }
    const titleEl = el?.querySelector?.(".at-mentions-v2-item-title");
    if (titleEl) {
      const val = clean(titleEl.textContent);
      if (val && val.toLowerCase() === wantedLower) return val;
    }
    const nodes = [el, ...(el?.querySelectorAll?.("[data-keyword], [data-value], [app-mention-name]") || [])];
    for (const n of nodes) {
      for (const attr of ["data-keyword", "data-value", "app-mention-name"]) {
        const val = clean(n?.getAttribute?.(attr));
        if (val && val.toLowerCase() === wantedLower) return val;
      }
    }
    const ariaVal = clean(el?.getAttribute?.("aria-label"));
    if (ariaVal && ariaVal.toLowerCase() === wantedLower) return ariaVal;
    const labelNodes = [...(el?.querySelectorAll?.("span, div, button, strong, b") || []), el];
    let best = "";
    for (const n of labelNodes) {
      if (!n) continue;
      const val = clean(n.textContent);
      if (val && val.toLowerCase() === wantedLower) {
        best = val;
        if (!n.children || n.children.length === 0) return val;
      }
    }
    return best;
  }

  isNotebookContextActive() {
    try {
      const path = String(
        (typeof window !== "undefined" && window?.location?.pathname)
        || (typeof location !== "undefined" && location?.pathname)
        || "",
      );
      if (/(?:^|\/)(?:u\/\d+\/)?notebooks?(?:\/|$)/i.test(path)) return true;
    } catch (_) {}
    if (typeof document === "undefined" || typeof document.querySelectorAll !== "function") return false;
    // Detect active Notebook-bound conversations on /u/<n>/app/<id> routes where
    // Gemini marks the bound Notebook entry in the sidebar with aria-current="page".
    try {
      const activeNotebookLinks = [
        ...document.querySelectorAll('a[aria-current="page"][href*="/notebook/"], a[aria-current="page"][href*="/notebooks/"]'),
      ];
      for (const link of activeNotebookLinks) {
        if (!link || link.isConnected === false || !this.elementVisible(link)) continue;
        return true;
      }
    } catch (_) {}
    const selector = [
      "notebook-panel",
      "notebook-drawer",
      "notebook-sidebar",
      "notebook-sources",
      "notebook-context",
      "notebook-header",
      "[data-notebook-id]",
      "[data-notebook-panel]",
      "[data-notebook-context]",
      '[data-test-id*="notebook" i]',
      '[data-testid*="notebook" i]',
      '[class*="notebook-panel" i]',
      '[class*="notebook-drawer" i]',
      '[class*="notebook-sidebar" i]',
      '[class*="notebook-sources" i]',
      '[class*="notebook-header" i]',
      '[class*="notebook-context" i]',
      '[aria-label*="Notebook sources" i]',
    ].join(", ");
    let nodes = [];
    try {
      nodes = [...document.querySelectorAll(selector)];
    } catch (_) {
      return false;
    }
    for (const el of nodes) {
      if (!el || el.isConnected === false || !this.elementVisible(el)) continue;
      if (typeof el.closest === "function") {
        if (el.closest('.cdk-overlay-pane, mat-autocomplete-panel, [role="listbox"], [role="menu"]')) continue;
        if (el.closest('nav, [role="navigation"], bard-sidenav, side-navigation-v2, conversations-list')) continue;
      }
      const tag = String(el.tagName || "").toUpperCase();
      if (tag === "A" && el.getAttribute?.("href") && !el.getAttribute?.("data-notebook-id")) continue;
      return true;
    }
    return false;
  }

  _extractVerifiedChipKeyword(el) {
    if (!el || el.nodeType !== 1) return null;
    if (this._isNonConnectorResourceElement(el)) return null;
    if (this._hasNonConnectorResourceAncestor(el)) return null;
    const getAttr = (name) => (typeof el.getAttribute === "function" ? el.getAttribute(name) : null);
    if (String(getAttr("contenteditable") || "").trim().toLowerCase() === "true") return null;
    const cls = String(getAttr("class") || el.className || "");
    const toolName = String(getAttr("data-mention-tool-name") || "").trim();
    const isAtMentionChip = String(getAttr("data-at-mention-chip") || "").trim().toLowerCase() === "true"
      || /\b(?:inline-chip-pill|query-mention-chip)\b/i.test(cls);
    const attrKeys = [
      "data-keyword",
      "app-mention-name",
      "data-mention",
      "data-app-id",
      "data-extension-id",
      "data-tool-id",
      "data-connector-id",
    ];
    if (toolName) {
      if (!/^(?:custom_mcp__[a-z0-9_-]+|[a-z0-9_-]+_(?:mcp|tool|connector|extension)|mmmux|herdr)$/i.test(toolName)) {
        return null;
      }
      const titleNode = typeof el.querySelector === "function"
        ? el.querySelector(".inline-chip-label, .query-mention-chip-title")
        : null;
      const rawTitle = String(
        getAttr("data-doc-chip-title")
        || titleNode?.textContent
        || el.textContent
        || "",
      ).replace(/[\u200b-\u200d\u2060\uFEFF]/g, "").trim().replace(/^@+/, "").toLowerCase();
      return /^[a-z0-9_-]{1,64}$/.test(rawTitle) ? rawTitle : null;
    }
    for (const attr of attrKeys) {
      const raw = String(getAttr(attr) || "").trim().replace(/^@+/, "").toLowerCase();
      if (/^[a-z0-9_-]{1,64}$/.test(raw)) return raw;
    }
    if (isAtMentionChip) return null;
    const tag = String(el.tagName || "").toUpperCase();
    const isStructuredChip = (
      (typeof el.matches === "function" && (() => {
        try { return el.matches(".ql-mention, mat-chip, mat-chip-row"); } catch (_) { return false; }
      })())
      || tag === "MAT-CHIP"
      || tag === "MAT-CHIP-ROW"
      || /\bql-mention\b/i.test(cls)
      || (String(getAttr("contenteditable") || "").trim().toLowerCase() === "false"
        && (Boolean(getAttr("data-mention-id"))
          || String(getAttr("role") || "").trim().toLowerCase() === "button"
          || /(?:mention|chip)/i.test(cls)))
    );
    if (!isStructuredChip) return null;
    const rawLabel = String(el.textContent || "").replace(/[\u200b-\u200d\u2060\uFEFF]/g, "").trim().replace(/^@+/, "").toLowerCase();
    return /^[a-z0-9_-]{1,64}$/.test(rawLabel) ? rawLabel : null;
  }

  getVerifiedAppChipNodes(root = this.getInputEl()) {
    if (!root || typeof root.querySelectorAll !== "function") return [];
    const selector = [
      "[data-inline-selection-pill][data-keyword]",
      'span[data-appearance="inline-mention"][app-mention-name]',
      '[data-at-mention-chip="true"]',
      "[data-mention-tool-name]",
      ".inline-chip-pill",
      ".query-mention-chip",
      "[data-mention]",
      "[data-app-id]",
      "[data-extension-id]",
      "[data-tool-id]",
      "[data-connector-id]",
      ".ql-mention",
      "mat-chip",
      "mat-chip-row",
      '[contenteditable="false"]',
    ].join(", ");
    const seen = new Set();
    const out = [];
    for (const el of root.querySelectorAll(selector)) {
      if (!el || seen.has(el)) continue;
      if (!this._extractVerifiedChipKeyword(el)) continue;
      let nested = false;
      for (const prev of out) {
        if (typeof prev.contains === "function" && prev.contains(el)) {
          nested = true;
          break;
        }
      }
      if (nested) continue;
      seen.add(el);
      out.push(el);
    }
    return out;
  }

  getSelectedComposerApps() {
    const input = this.getInputEl();
    if (!input) return [];
    const out = [];
    const seen = new Set();
    const addKw = (kw) => {
      if (kw && !seen.has(kw)) {
        seen.add(kw);
        out.push(kw);
      }
    };
    for (const chip of this.getVerifiedAppChipNodes(input)) {
      addKw(this._extractVerifiedChipKeyword(chip));
    }
    const scope = typeof this.getComposerScope === "function" ? this.getComposerScope() : null;
    if (scope && scope !== input) {
      for (const chip of this.getVerifiedAppChipNodes(scope)) {
        if (typeof input.contains === "function" && input.contains(chip)) continue;
        if (!this.elementVisible(chip)) continue;
        addKw(this._extractVerifiedChipKeyword(chip));
      }
      const candidates = typeof scope.querySelectorAll === "function"
        ? scope.querySelectorAll('mat-chip, mat-chip-row, [role="button"], button')
        : [];
      for (const el of candidates) {
        if (!el || (typeof input.contains === "function" && input.contains(el))) continue;
        if (!this.elementVisible(el)) continue;
        if (typeof this.isSendButton === "function" && this.isSendButton(el)) continue;
        if (this._isNonConnectorResourceElement(el)) continue;
        if (this._hasNonConnectorResourceAncestor(el, scope)) continue;
        const aria = String(el.getAttribute?.("aria-label") || "").replace(/\s+/g, " ").trim();
        const text = String(el.textContent || "").replace(/\s+/g, " ").trim();
        if (/(?:stop|send|发送|停止|mic|microphone|voice|语音|麦克风|upload|attach|上传|附件|add file|open upload|notebook|笔记本|ノートブック|drive|云端硬盘|knowledge|知识库|source|来源|\bfile\b|文件|\bgems?\b)/i.test(aria)) {
          continue;
        }
        const exactMatch = aria.match(/^(?:@?(mmmux|herdr)|(?:remove|取消选择|移除|unselect)\s+@?(mmmux|herdr))$/i)
          || text.match(/^(?:@?(mmmux|herdr)|(?:remove|取消选择|移除|unselect)\s+@?(mmmux|herdr))$/i);
        if (exactMatch) {
          addKw(String(exactMatch[1] || exactMatch[2]).toLowerCase());
          continue;
        }
        if (text && text.length <= 28) {
          const pillMatch = text.match(/(?:^|\s)@?(mmmux|herdr)(?:\s|[×x✕]|$)/i);
          if (pillMatch) addKw(String(pillMatch[1]).toLowerCase());
        }
      }
    }
    return out;
  }

  getComposerTextWithoutAppPills() {
    const input = this.getInputEl();
    if (!input) return "";
    if (typeof input.cloneNode === "function") {
      try {
        const clone = input.cloneNode(true);
        for (const chip of this.getVerifiedAppChipNodes(clone)) {
          chip.remove?.();
        }
        if (typeof clone.querySelectorAll === "function") {
          for (const hidden of clone.querySelectorAll(".cdk-visually-hidden")) {
            hidden.remove?.();
          }
        }
        return String(clone.textContent || "").replace(/[\u200b-\u200d\u2060\uFEFF]/g, "").trim();
      } catch (_) {}
    }
    const chipSet = new Set(this.getVerifiedAppChipNodes(input));
    const chunks = [];
    const walk = (node) => {
      if (!node) return;
      if (node.nodeType === 3) {
        chunks.push(String(node.data ?? node.textContent ?? ""));
        return;
      }
      if (node.nodeType !== 1) return;
      if (chipSet.has(node)) return;
      const cls = String(node.getAttribute?.("class") || node.className || "");
      if (/\bcdk-visually-hidden\b/.test(cls)) return;
      for (const child of node.childNodes || []) walk(child);
    };
    walk(input);
    return chunks.join("").replace(/[\u200b-\u200d\u2060\uFEFF]/g, "").trim();
  }

  composerHasOnlyAppPills(requiredApps = []) {
    const requested = [...new Set((Array.isArray(requiredApps) ? requiredApps : [])
      .map((app) => String(app || "").trim().toLowerCase())
      .filter(Boolean))];
    if (!requested.length) return false;
    const selected = this.getSelectedComposerApps();
    if (!requested.every((app) => selected.includes(app))) return false;
    return this.getComposerTextWithoutAppPills() === "";
  }

  getLatestUserAppKeywords(latestUser = null) {
    const userEl = latestUser || (() => {
      const queries = document.querySelectorAll(".conversation-container user-query, user-query");
      return queries.length ? queries[queries.length - 1] : null;
    })();
    if (!userEl) return [];
    const out = new Set();
    for (const chip of this.getVerifiedAppChipNodes(userEl)) {
      const kw = this._extractVerifiedChipKeyword(chip);
      if (kw) out.add(kw);
    }
    const text = typeof this.extractUserText === "function"
      ? String(this.extractUserText(userEl) || "")
      : String(userEl.textContent || "");
    const re = /(?:^|\s)@(mmmux|herdr)\b/gi;
    let m;
    while ((m = re.exec(text)) !== null) {
      out.add(String(m[1]).toLowerCase());
    }
    return [...out];
  }

  getComposerOwnedPopup(input = this.getInputEl()) {
    if (!input) return null;
    const scope = this.getComposerScope();
    const isPopupVisible = (el) => {
      if (!el || el.isConnected === false) return false;
      if (input.contains?.(el)) return false;
      return this.elementVisible(el);
    };
    for (const host of [input, scope]) {
      if (!host || typeof host.getAttribute !== "function") continue;
      for (const attr of ["aria-controls", "aria-owns"]) {
        const rawIds = String(host.getAttribute(attr) || "").trim();
        if (!rawIds) continue;
        for (const id of rawIds.split(/\s+/)) {
          if (!id) continue;
          const el = document.getElementById(id);
          if (isPopupVisible(el)) return el;
        }
      }
    }
    const active = document.activeElement;
    const inputFocused = active === input || (typeof input.contains === "function" && input.contains(active));
    if (!inputFocused) return null;
    if (document.hidden === true) return null;
    if (!/^@[a-z0-9_-]{0,64}$/i.test(this.getComposerTextWithoutAppPills())) return null;

    const optionSelector = '.at-mentions-v2-item, [role="option"], mat-option, [role="menuitem"], button, [role="button"]';
    const rawContainers = [...document.querySelectorAll('.at-mentions-menu-redesign-panel, .cdk-overlay-pane, mat-autocomplete-panel, [role="listbox"], [role="menu"]')];
    const visibleContainers = rawContainers.filter((el) => {
      if (!isPopupVisible(el)) return false;
      const opts = [...(el.querySelectorAll?.(optionSelector) || [])];
      return opts.some((opt) => this.elementVisible(opt));
    });
    const topContainers = visibleContainers.filter((el) => !visibleContainers.some((other) => other !== el && other.contains?.(el)));
    if (topContainers.length === 1) return topContainers[0];
    if (topContainers.length > 1) {
      const v2Containers = topContainers.filter((el) => (
        this.hasClassToken(el, "at-mentions-menu-redesign-panel")
        || Boolean(el.querySelector?.(".at-mentions-v2-item"))
      ));
      if (v2Containers.length === 1) return v2Containers[0];
    }
    return null;
  }

  inspectComposerAppCandidates(keyword) {
    const wanted = String(keyword || "").trim().toLowerCase();
    const notebookLocked = this.isNotebookContextActive();
    const input = this.getInputEl();
    if (!wanted || !input) {
      return {
        candidates: [],
        rawMatchCount: 0,
        connectorCount: 0,
        blockedResourceCount: 0,
        ambiguousRemainingCount: 0,
        maskedByNotebook: false,
        notebookLocked,
      };
    }
    const popup = this.getComposerOwnedPopup(input);
    if (!popup) {
      return {
        candidates: [],
        rawMatchCount: 0,
        connectorCount: 0,
        blockedResourceCount: 0,
        ambiguousRemainingCount: 0,
        maskedByNotebook: false,
        notebookLocked,
      };
    }
    const optionSelector = '.at-mentions-v2-item, [role="option"], mat-option, [role="menuitem"], button, [role="button"]';
    const seen = new Set();
    const matches = [];
    const isEnabledVisible = (el) => {
      if (!el || !this.elementVisible(el) || input.contains?.(el)) return false;
      if (el.disabled === true || el.getAttribute?.("aria-disabled") === "true") return false;
      return true;
    };
    const matchesKeyword = (el) => {
      const parsedKey = this._parseAtMentionItemKey(el);
      if (parsedKey?.title && parsedKey.title.replace(/^@+/, "").toLowerCase() === wanted) return true;
      const titleNode = typeof el.querySelector === "function" ? el.querySelector(".at-mentions-v2-item-title") : null;
      if (titleNode && String(titleNode.textContent || "").replace(/\s+/g, " ").trim().replace(/^@+/, "").toLowerCase() === wanted) return true;
      const ariaLabel = String(el.getAttribute?.("aria-label") || "").replace(/\s+/g, " ").trim().replace(/^@+/, "").toLowerCase();
      if (ariaLabel && ariaLabel === wanted) return true;
      const nodes = [el, ...(el.querySelectorAll?.("[data-keyword], [data-value]") || [])];
      for (const n of nodes) {
        for (const attr of ["data-keyword", "data-value"]) {
          const val = String(n?.getAttribute?.(attr) || "").trim().replace(/^@+/, "").toLowerCase();
          if (val && val === wanted) return true;
        }
      }
      const labelNodes = [el, ...(el.querySelectorAll?.("span, div") || [])];
      return labelNodes.some((node) => (
        String(node.textContent || "").replace(/\s+/g, " ").trim().replace(/^@+/, "").toLowerCase() === wanted
      ));
    };
    for (const candidate of popup.querySelectorAll(optionSelector)) {
      if (seen.has(candidate) || !isEnabledVisible(candidate) || !matchesKeyword(candidate)) continue;
      seen.add(candidate);
      matches.push(candidate);
    }
    // Collapse nested clickable wrappers (e.g. <mat-option><button>MMmux</button></mat-option>)
    // to their outermost option element so a single menu row is not treated as ambiguous.
    const collapsed = matches.filter((el) => !matches.some((other) => other !== el && other.contains?.(el)));
    const nonResource = [];
    let blockedResourceCount = 0;
    let blockedNotebookCount = 0;
    for (const el of collapsed) {
      if (this._isNonConnectorResourceElement(el)) {
        blockedResourceCount += 1;
        if (this._isNotebookResourceElement(el)) blockedNotebookCount += 1;
        continue;
      }
      nonResource.push(el);
    }
    const customMcpItems = nonResource.filter((el) => this._parseAtMentionItemKey(el)?.isCustomMcp === true);
    const explicitConnectors = nonResource.filter((el) => this._isExplicitConnectorElement(el));
    let narrowed;
    if (customMcpItems.length > 0) {
      narrowed = customMcpItems;
    } else if (explicitConnectors.length > 0) {
      const connectedOnly = explicitConnectors.filter((el) => !this._isUnconnectedToolOption(el));
      narrowed = connectedOnly.length > 0 ? connectedOnly : explicitConnectors;
    } else {
      narrowed = nonResource;
    }
    const ambiguousRemainingCount = narrowed.length;
    if (narrowed.length > 1) {
      const canonicalExact = wanted === "mmmux"
        ? "Mmmux"
        : (wanted === "herdr" ? "Herdr" : null);
      if (canonicalExact) {
        const exactCaseMatches = narrowed.filter((el) => this._extractCandidateRawLabel(el, wanted) === canonicalExact);
        if (exactCaseMatches.length > 0) narrowed = exactCaseMatches;
      }
    }
    return {
      candidates: narrowed,
      rawMatchCount: collapsed.length,
      connectorCount: explicitConnectors.length,
      blockedResourceCount,
      blockedNotebookCount,
      ambiguousRemainingCount,
      maskedByNotebook: narrowed.length === 0 && blockedNotebookCount > 0,
      notebookLocked,
    };
  }

  getComposerAppCandidates(keyword) {
    return this.inspectComposerAppCandidates(keyword).candidates;
  }

  describeComposerAppSearch(keyword) {
    const wanted = String(keyword || "").trim().toLowerCase();
    const input = this.getInputEl();
    const inspection = this.inspectComposerAppCandidates(wanted);
    return {
      composer_found: Boolean(input),
      document_has_focus: typeof document?.hasFocus === "function" ? document.hasFocus() : false,
      document_visible: typeof document !== "undefined" ? document.visibilityState === "visible" : false,
      composer_focused: Boolean(input && typeof document !== "undefined" && (input === document.activeElement || input.contains?.(document.activeElement))),
      composer_owned_popup_visible: Boolean(input && this.getComposerOwnedPopup(input)),
      raw_match_count: inspection.rawMatchCount,
      connector_count: inspection.connectorCount,
      blocked_resource_count: inspection.blockedResourceCount,
      candidate_count: inspection.candidates.length,
      masked_by_notebook: inspection.maskedByNotebook,
      notebook_locked: inspection.notebookLocked,
      selected_apps: this.getSelectedComposerApps(),
    };
  }

  getComposerAppSuggestionButtons(keyword) {
    return this.getComposerAppCandidates(keyword);
  }

  isSendButton(element) {
    if (!element || !this.elementVisible(element) || !this.isWithinComposerScope(element)) return false;
    if (element.disabled === true
        || element.getAttribute?.("aria-disabled") === "true"
        || element.getAttribute?.("data-disabled") === "true") {
      return false;
    }
    if (element.closest?.("speech-dictation-mic-button, model-response, message-actions, tts-control")) {
      return false;
    }
    if (this.hasClassToken(element, "stop")) return false;
    if (element.querySelector?.('mat-icon[fonticon="mic"], mat-icon[fonticon="stop"], mat-icon[fonticon="volume_up"], mat-icon[fonticon="volume_off"], .stop-icon')) {
      return false;
    }
    const ariaLabel = this.normalizeLabel(element.getAttribute?.("aria-label"));
    if (ariaLabel) return GEMINI_SEND_LABEL_RE.test(ariaLabel);
    const title = this.normalizeLabel(element.getAttribute?.("title"));
    if (title) return GEMINI_SEND_LABEL_RE.test(title);
    const text = this.normalizeLabel(element.innerText || element.textContent);
    if (text) return GEMINI_SEND_LABEL_RE.test(text);
    return this.hasClassToken(element, "send-button")
      && Boolean(element.querySelector?.('mat-icon[fonticon="arrow_upward"], mat-icon[fonticon="send"]'));
  }

  getSendButtonCandidates() {
    const composerScope = this.getComposerScope();
    if (!composerScope || typeof composerScope.querySelectorAll !== "function") return [];
    const selectors = [
      'button[aria-label="Send message"]',
      "button.send-button",
      'button, [role="button"]',
    ];
    const seen = new Set();
    const output = [];
    for (const selector of selectors) {
      for (const element of composerScope.querySelectorAll(selector)) {
        if (seen.has(element) || !this.isSendButton(element)) continue;
        seen.add(element);
        output.push(element);
      }
    }
    return output;
  }

  getSendButton() {
    return this.getSendButtonCandidates()[0] || null;
  }

  isExplicitStopElement(element) {
    if (!element || !this.elementVisible(element) || !this.isWithinComposerScope(element)) return false;
    if (element.closest?.("model-response, message-actions, tts-control, speech-dictation-mic-button")) {
      return false;
    }
    if (element.querySelector?.('mat-icon[fonticon="mic"], mat-icon[fonticon="volume_up"], mat-icon[fonticon="volume_off"], mat-icon[fonticon="arrow_upward"]')) {
      return false;
    }
    const ariaLabel = this.normalizeLabel(element.getAttribute?.("aria-label"));
    if (ariaLabel) return GEMINI_STOP_LABEL_RE.test(ariaLabel);
    const title = this.normalizeLabel(element.getAttribute?.("title"));
    if (title) return GEMINI_STOP_LABEL_RE.test(title);
    const text = this.normalizeLabel(element.innerText || element.textContent);
    if (text) return GEMINI_STOP_LABEL_RE.test(text);
    return this.hasClassToken(element, "send-button")
      && this.hasClassToken(element, "stop")
      && Boolean(element.querySelector?.('mat-icon[fonticon="stop"], .stop-icon'));
  }

  getStopButtonCandidates() {
    const composerScope = this.getComposerScope();
    if (!composerScope || typeof composerScope.querySelectorAll !== "function") return [];
    const selectors = [
      'button[aria-label="Stop response"]',
      "button.send-button.stop",
      'button, [role="button"]',
    ];
    const seen = new Set();
    const output = [];
    for (const selector of selectors) {
      for (const element of composerScope.querySelectorAll(selector)) {
        if (seen.has(element) || !this.isExplicitStopElement(element)) continue;
        seen.add(element);
        output.push(element);
      }
    }
    return output;
  }

  getContainerId(container) {
    if (!container) return null;
    const isValid = (raw) => {
      const val = String(raw || "").trim();
      if (!val || val.length > 128 || /[:\s\u0000-\u001f\u007f]/.test(val)) return null;
      return val;
    };
    const nativeId = isValid(container.getAttribute?.("id") || container.id || "");
    if (nativeId) return nativeId;
    for (const attr of ["data-turn-id", "data-message-id", "data-conversation-turn-id", "data-h2w-turn-id"]) {
      const val = isValid(container.getAttribute?.(attr) || "");
      if (val) return val;
    }
    const testId = isValid(container.getAttribute?.("data-test-id") || "");
    if (testId && !/^(?:conversation-container|turn|chat-turn|message|response)$/i.test(testId)) {
      return testId;
    }
    let childNodes = [];
    try {
      childNodes = [...(container.querySelectorAll?.("user-query, model-response") || [])]
        .filter((el) => this.elementVisible(el));
    } catch (_) {
      childNodes = [];
    }
    for (const child of childNodes) {
      for (const attr of ["id", "data-message-id", "data-turn-id"]) {
        const val = isValid(child.getAttribute?.(attr) || (attr === "id" ? child.id : "") || "");
        if (val) return val;
      }
    }
    if (childNodes.length === 0) return null;
    if (this._syntheticContainerIds?.has(container)) {
      return this._syntheticContainerIds.get(container);
    }
    if (this._submitBaseline) return null;
    if (this.allConversationContainers().some((c) => Boolean(isValid(c.getAttribute?.("id") || c.id || "")))) {
      return null;
    }
    if (!this._syntheticContainerIds) this._syntheticContainerIds = new WeakMap();
    this._syntheticContainerSeq = (this._syntheticContainerSeq || 0) + 1;
    const synthetic = `h2w-turn-${this._syntheticContainerSeq}`;
    this._syntheticContainerIds.set(container, synthetic);
    try { container.setAttribute?.("data-h2w-turn-id", synthetic); } catch (_) {}
    return synthetic;
  }

  getRegistrationDiagnosticCounters() {
    const convIdentity = this.getConversationIdentity();
    const containers = this.allConversationContainers();
    const hydratedContainerCount = containers.filter((container) => (
      this.elementVisible(container) && Boolean(this.getContainerId(container))
    )).length;
    return {
      urlSlot: convIdentity?.userSlot ?? null,
      containerCount: containers.length,
      hydratedContainerCount,
    };
  }

  getTurnId(element) {
    const container = element?.closest?.(".conversation-container") || null;
    return this.getContainerId(container);
  }

  allConversationContainers() {
    return [...document.querySelectorAll(".conversation-container")];
  }

  containerIdCounts(containers = this.allConversationContainers()) {
    const counts = new Map();
    for (const container of containers) {
      const id = this.getContainerId(container);
      if (id) counts.set(id, (counts.get(id) || 0) + 1);
    }
    return counts;
  }

  collectCleanText(node, stripSelector, skipHidden, state) {
    if (!node) return;
    if (node.nodeType === 3) {
      emitCleanTextChunk(state, node.nodeValue ?? node.data ?? "");
      return;
    }
    if (node.nodeType != null && node.nodeType !== 1) return;
    if (skipHidden && !this.isNodeVisibleForText(node)) return;
    if (stripSelector) {
      const matchedStrip = typeof node.matches === "function"
        ? node.matches(stripSelector)
        : node.closest?.(stripSelector) === node;
      if (matchedStrip) return;
    }
    const tag = String(node.tagName || "").toLowerCase();
    if (tag === "br") {
      state.pendingBreak = false;
      state.pendingCellTab = false;
      state.chunks.push("\n");
      return;
    }
    const isCell = GEMINI_TABLE_CELL_RE.test(tag);
    const isBlock = GEMINI_BLOCK_TAG_RE.test(tag);
    if (isBlock && state.chunks.length > 0) {
      state.pendingBreak = true;
      state.pendingCellTab = false;
    }
    if (node.childNodes && node.childNodes.length > 0) {
      for (const child of node.childNodes) {
        this.collectCleanText(child, stripSelector, skipHidden, state);
      }
    } else if (Array.isArray(node.children) && node.children.length > 0) {
      if (typeof node._ownText === "string" && node._ownText) {
        emitCleanTextChunk(state, node._ownText);
      }
      for (const child of node.children) {
        this.collectCleanText(child, stripSelector, skipHidden, state);
      }
    } else {
      emitCleanTextChunk(state, node.innerText ?? node.textContent ?? "");
    }
    if (isCell && state.chunks.length > 0) {
      state.pendingCellTab = true;
    }
    if (isBlock && state.chunks.length > 0) {
      state.pendingBreak = true;
      state.pendingCellTab = false;
    }
  }

  extractCleanNodeText(node, stripSelector, { skipHidden = false } = {}) {
    if (!node) return "";
    const state = { chunks: [], pendingBreak: false, pendingCellTab: false };
    this.collectCleanText(node, stripSelector, skipHidden, state);
    return state.chunks.join("").replace(/\r\n?/g, "\n").trim();
  }

  extractUserText(element) {
    if (!element || !this.elementVisible(element)) return "";
    const allQueryTexts = [...(element.querySelectorAll?.(".query-text") || [])];
    if (allQueryTexts.length > 0) {
      const selected = [];
      for (const qn of allQueryTexts) {
        if (!this.isNodeVisibleForText(qn)) continue;
        if (selected.some((parent) => typeof parent.contains === "function" && parent.contains(qn))) {
          continue;
        }
        selected.push(qn);
      }
      if (!selected.length) return "";
      const parts = [];
      for (const qn of selected) {
        const text = this.extractCleanNodeText(qn, ".cdk-visually-hidden, .screen-reader-user-query-label", { skipHidden: true });
        if (text) parts.push(text);
      }
      return parts.join("\n").trim();
    }
    return this.extractCleanNodeText(element, ".cdk-visually-hidden, .screen-reader-user-query-label", { skipHidden: true });
  }

  extractAssistantText(element) {
    if (!element || !this.elementVisible(element)) return "";
    const candidates = [];
    for (const candidate of element.querySelectorAll?.("message-content") || []) {
      if (!this.isNodeVisibleForText(candidate)) continue;
      if (candidate.closest?.(GEMINI_NON_ANSWER_ANCESTORS)) continue;
      if (candidates.some((selected) => typeof selected.contains === "function" && selected.contains(candidate))) {
        continue;
      }
      candidates.push(candidate);
    }
    const parts = [];
    for (const candidate of candidates) {
      const text = this.extractCleanNodeText(candidate, GEMINI_NON_ANSWER_STRIP_SELECTOR, { skipHidden: true });
      if (text) parts.push(text);
    }
    return parts.join("\n").trim();
  }

  ownVisibleResponseFooters(modelResponse) {
    if (!modelResponse || !this.elementVisible(modelResponse)) return [];
    const footers = [];
    for (const footer of modelResponse.querySelectorAll?.(".response-footer, response-footer") || []) {
      if (!this.elementVisible(footer)) continue;
      const nonAnswer = footer.closest?.(GEMINI_NON_ANSWER_ANCESTORS);
      if (nonAnswer && modelResponse.contains?.(nonAnswer)) continue;
      footers.push(footer);
    }
    return footers;
  }

  hasVisibleStoppedStatus(root) {
    if (!root) return false;
    for (const status of root.querySelectorAll?.('[role="status"]') || []) {
      if (!this.elementVisible(status)) continue;
      const text = this.extractCleanNodeText(status, "", { skipHidden: true });
      if (GEMINI_STOPPED_STATUS_RE.test(text)) return true;
    }
    return false;
  }

  hasVisibleMessageActions(root) {
    if (!root) return false;
    for (const actions of root.querySelectorAll?.("message-actions") || []) {
      if (this.elementVisible(actions)) return true;
    }
    return false;
  }

  isSubmitBaselineReady() {
    const identity = this.getConversationIdentity();
    if (!identity) return true;
    return this.allConversationContainers().some((container) => (
      this.elementVisible(container) && Boolean(this.getContainerId(container))
    ));
  }

  // Require at least one visible hydrated conversation container with a turn ID
  // before registering a Gemini conversation route so unauthorized/deleted chat
  // error pages cannot register a bogus session during their pre-redirect window.
  isConversationReadyForRegistration() {
    const identity = this.getConversationIdentity();
    if (!identity) return false;
    return this.allConversationContainers().some((container) => (
      this.elementVisible(container) && Boolean(this.getContainerId(container))
    ));
  }

  clearSubmitBaseline() {
    this._submitBaseline = null;
  }

  matchesSubmitBaseline(dispatchId, generation, sessionRef) {
    const baseline = this._submitBaseline;
    const identity = baseline?.submitIdentity;
    return Boolean(identity && /^bd_[0-9a-f]{64}$/.test(dispatchId)
      && identity.dispatchId === dispatchId && identity.generation === generation
      && identity.sessionRef === sessionRef && baseline.sessionId === this.getSessionIdentity()
      && baseline.path === location.pathname);
  }

  captureSubmitBaseline(submitIdentity = null) {
    const sessionId = this.getSessionIdentity() || null;
    const containers = this.allConversationContainers();
    const containerSet = new WeakSet();
    const knownIds = new Set();
    for (const container of containers) {
      containerSet.add(container);
      const id = this.getContainerId(container);
      if (id) knownIds.add(id);
    }
    const userNodes = new WeakSet();
    for (const u of document.querySelectorAll("user-query")) {
      userNodes.add(u);
    }
    const assistantNodes = new WeakSet();
    for (const a of document.querySelectorAll("model-response")) {
      assistantNodes.add(a);
    }
    this._submitBaseline = {
      sessionId,
      submitIdentity,
      path: location.pathname,
      lastContainer: containers[containers.length - 1] || null,
      // A remount can only be checked against a complete, unambiguous history.
      orderedIds: sessionId && knownIds.size === containers.length
        ? [...knownIds] : null,
      pending: null,
      containerSet,
      knownIds,
      userNodes,
      assistantNodes,
    };
    return this._submitBaseline;
  }

  getLatestValidUserContainer() {
    const sessionId = this.getSessionIdentity();
    if (!sessionId) return null;
    const allContainers = this.allConversationContainers();
    const idCounts = this.containerIdCounts(allContainers);

    if (this._submitBaseline && this._submitBaseline.sessionId && this._submitBaseline.sessionId !== sessionId) {
      this._submitBaseline = null;
    }

    const baseline = this._submitBaseline && (this._submitBaseline.sessionId === null || this._submitBaseline.sessionId === sessionId)
      ? this._submitBaseline
      : null;

    if (baseline) {
      const anchorIdx = baseline.lastContainer ? allContainers.indexOf(baseline.lastContainer) : -1;
      const remounted = baseline.lastContainer !== null && anchorIdx < 0;
      const unavailable = { container: null, turnId: null, userEl: null, text: "", count: remounted ? 0 : baseline.knownIds.size };
      const sameHistory = () => baseline.orderedIds
        && allContainers.length === baseline.orderedIds.length + 1
        && baseline.orderedIds.every((id, i) => this.getContainerId(allContainers[i]) === id);
      if (remounted) {
        // An ID match alone cannot replace a lost anchor. Only follow the very
        // same pending turn already seen after the original anchor at submit.
        if (!baseline.pending || !sameHistory()
            || baseline.path !== location.pathname
            || !this.elementVisible(allContainers[allContainers.length - 2])) return unavailable;
      } else if (allContainers.length !== anchorIdx + 2) {
        return unavailable;
      }
      const container = allContainers[allContainers.length - 1];
      if (!this.elementVisible(container) || baseline.containerSet.has(container)) return unavailable;
      const turnId = this.getContainerId(container);
      if (turnId && (baseline.knownIds.has(turnId) || idCounts.get(turnId) !== 1)) return unavailable;
      const visibleUsers = [...(container.querySelectorAll?.("user-query") || [])]
        .filter((u) => this.elementVisible(u));
      const userEl = visibleUsers[0];
      if (visibleUsers.length !== 1 || baseline.userNodes.has(userEl)) return unavailable;
      const text = this.extractUserText(userEl);
      if (!text) return unavailable;
      if (!turnId) {
        // Never acknowledge a placeholder. Pin only a single new, generating
        // turn, without retaining the prompt or keeping detached nodes alive.
        if (!baseline.pending && !container.id && sameHistory() && baseline.path === location.pathname
            && this.getStopButtonCandidates().length === 1) {
          baseline.pending = {
            nodes: new WeakSet([container, userEl]),
            digest: geminiCanonicalTextDigest(text),
            turnId: null,
          };
        }
        return unavailable;
      }
      const pending = baseline.pending;
      if (pending?.nodes.has(container) && pending.nodes.has(userEl)
          && pending.digest === geminiCanonicalTextDigest(text)) {
        pending.turnId ??= turnId;
        if (remounted && pending.turnId !== turnId) return unavailable;
      } else if (remounted) return unavailable;
      return {
        container,
        turnId,
        userEl,
        text,
        count: allContainers.length,
        fromSubmitBaseline: true,
      };
    }

    const latestContainer = allContainers[allContainers.length - 1] || null;
    if (!latestContainer || !this.elementVisible(latestContainer)) {
      return { container: null, turnId: null, userEl: null, text: "", count: 0 };
    }
    const turnId = this.getContainerId(latestContainer);
    if (!turnId || idCounts.get(turnId) !== 1) {
      return { container: null, turnId: null, userEl: null, text: "", count: 0 };
    }
    const visibleUsers = [...(latestContainer.querySelectorAll?.("user-query") || [])]
      .filter((u) => this.elementVisible(u));
    if (visibleUsers.length !== 1) {
      return { container: null, turnId: null, userEl: null, text: "", count: 0 };
    }
    const text = this.extractUserText(visibleUsers[0]);
    if (!text) {
      return { container: null, turnId: null, userEl: null, text: "", count: 0 };
    }
    return {
      container: latestContainer,
      turnId,
      userEl: visibleUsers[0],
      text,
      count: allContainers.length,
      fromSubmitBaseline: false,
    };
  }

  getMessageSnapshot(role) {
    if (role !== "user" && role !== "assistant") {
      return { messageId: null, text: "", count: 0 };
    }
    const sessionId = this.getSessionIdentity();
    if (!sessionId) return { messageId: null, text: "", count: 0 };
    const valid = this.getLatestValidUserContainer();
    if (!valid || !valid.container || !valid.turnId) {
      return { messageId: null, exactMessageId: false, text: "", count: valid?.count || 0 };
    }
    if (role === "user") {
      const digest = geminiCanonicalTextDigest(valid.text);
      return {
        messageId: `gemini-dom-v1:${sessionId}:user:turn:${valid.turnId}:t${digest}`,
        exactMessageId: valid.fromSubmitBaseline === true,
        text: valid.text,
        count: valid.count,
      };
    }
    const responses = [...(valid.container.querySelectorAll?.("model-response") || [])]
      .filter((mr) => this.elementVisible(mr));
    if (responses.length !== 1) {
      return { messageId: null, text: "", count: 0 };
    }
    const assistantText = this.extractAssistantText(responses[0]);
    if (!assistantText) {
      return { messageId: null, text: "", count: 0 };
    }
    return {
      messageId: `gemini-dom-v1:${sessionId}:assistant:turn:${valid.turnId}`,
      text: assistantText,
      count: valid.count,
    };
  }

  getLastMessageText(role) {
    return this.getMessageSnapshot(role).text;
  }

  isGenerationInProgress() {
    if (this.getStopButtonCandidates().length > 0) return true;
    const containers = this.allConversationContainers().filter((c) => this.elementVisible(c));
    const latest = containers[containers.length - 1] || null;
    if (!latest) return false;
    const responses = [...(latest.querySelectorAll?.("model-response") || [])]
      .filter((mr) => this.elementVisible(mr));
    const latestMr = responses[responses.length - 1] || null;
    if (!latestMr) return false;
    const footers = this.ownVisibleResponseFooters(latestMr);
    if (!footers.length) return false;
    if (footers.some((f) => this.hasClassToken(f, "animated"))) return true;
    return !this.hasClassToken(footers[footers.length - 1], "complete");
  }

  observeGenerationStopState() {
    if (this.getStopButtonCandidates().length > 0) return "in_progress";
    const containers = this.allConversationContainers().filter((c) => this.elementVisible(c));
    const latest = containers[containers.length - 1] || null;
    if (!latest) return "in_progress";
    const responses = [...(latest.querySelectorAll?.("model-response") || [])]
      .filter((mr) => this.elementVisible(mr));
    if (responses.length > 1) return "in_progress";
    const latestMr = responses[0] || null;
    const footers = latestMr ? this.ownVisibleResponseFooters(latestMr) : [];
    const hasAnimated = footers.some((f) => this.hasClassToken(f, "animated"));
    if (hasAnimated) return "in_progress";
    const hasStoppedStatus = this.hasVisibleStoppedStatus(latest);
    const hasActions = this.hasVisibleMessageActions(latestMr || latest);
    if (hasStoppedStatus && !hasActions) return "stopped";
    const hasComplete = footers.length > 0 && footers.every((f) => this.hasClassToken(f, "complete"));
    if (hasComplete && hasActions && !hasStoppedStatus) return "completed";
    return "in_progress";
  }

  inspectLatestTurnStructure() {
    const containers = this.allConversationContainers().filter((c) => this.elementVisible(c));
    const latest = containers[containers.length - 1] || null;
    const responses = latest
      ? [...(latest.querySelectorAll?.("model-response") || [])].filter((mr) => this.elementVisible(mr))
      : [];
    const latestMr = responses[responses.length - 1] || null;
    const hasModelResponse = Boolean(latestMr);
    const footers = latestMr ? this.ownVisibleResponseFooters(latestMr) : [];
    const hasFooter = footers.length > 0;
    const hasAnimated = footers.some((f) => this.hasClassToken(f, "animated"));
    const hasCompleteFooter = hasFooter && footers.every((f) => this.hasClassToken(f, "complete"));
    const hasActions = Boolean(latestMr && this.hasVisibleMessageActions(latestMr));
    const hasStoppedStatus = Boolean(latest && this.hasVisibleStoppedStatus(latest));
    const composerGenerating = this.getStopButtonCandidates().length > 0 || hasAnimated;
    const stopState = this.observeGenerationStopState();
    const mrClean = latestMr ? String(this.extractAssistantText(latestMr) || "") : "";
    const responseCharCount = mrClean.replace(/\s+/g, " ").trim().length;
    const q = (sel) => {
      try { return Boolean(latestMr?.querySelector?.(sel)); } catch (_) { return false; }
    };
    const hasCodeBlock = q("pre, code-block");
    const hasStructuredList = q("ul, ol, table");
    const hasToolCard = q(
      "[data-test-id*='tool'], [data-test-id*='extension'], tool-call, extension-card, .extension-chip, [class*='tool-call'], [class*='mcp']",
    );
    let assistantBlockCount = 0;
    if (latestMr && responseCharCount > 0) {
      let matched = [];
      try {
        matched = [...(latestMr.querySelectorAll?.("p, pre, code-block, ul, ol, table, blockquote, h1, h2, h3, h4") || [])]
          .filter((el) => {
            if (!this.elementVisible(el)) return false;
            const nonAnswer = el.closest?.(GEMINI_NON_ANSWER_ANCESTORS);
            if (nonAnswer && latestMr.contains?.(nonAnswer)) return false;
            return true;
          });
      } catch (_) {
        matched = [];
      }
      const topBlocks = matched.filter((el) => !matched.some((other) => other !== el && other.contains?.(el)));
      assistantBlockCount = topBlocks.length > 0 ? topBlocks.length : 1;
    }
    const users = latest
      ? [...(latest.querySelectorAll?.("user-query") || [])].filter((u) => this.elementVisible(u))
      : [];
    const latestUser = users[users.length - 1] || null;
    const userClean = latestUser ? String(this.extractUserText(latestUser) || "") : "";
    const userCharCount = userClean.replace(/\s+/g, " ").trim().length;
    const userHasAppChip = Boolean(latestUser && this.getVerifiedAppChipNodes(latestUser).length > 0);
    const userHasRawConnectorMention = Boolean(
      latestUser && /(?:^|\s)@(?:mmmux|herdr)\b/i.test(String(userClean || latestUser.textContent || "")),
    );
    const hasResponseContainer = Boolean(latestMr || latest);
    const turnId = latest ? String(this.getContainerId(latest) || "") : "";
    const shellIncomplete = Boolean(
      hasResponseContainer
      && !composerGenerating
      && !hasCompleteFooter
      && !hasActions
      && !hasStoppedStatus
      && stopState !== "completed",
    );
    return {
      hasResponseContainer,
      hasModelResponse,
      turnId,
      hasFooter,
      hasCompleteFooter,
      hasCopyAction: hasActions,
      hasActionBar: hasActions,
      hasStoppedStatus,
      composerGenerating,
      stopState,
      responseCharCount,
      assistantBlockCount,
      userCharCount,
      userHasAppChip,
      userHasRawConnectorMention,
      hasCodeBlock,
      hasStructuredList,
      hasToolCard,
      shellIncomplete,
    };
  }

  noteStoppedTurn(userRef = null) {
    if (typeof userRef === "string" && userRef) {
      this._stoppedUserRefs.add(userRef);
      const match = userRef.match(/^gemini-dom-v1:([^:]+):user:turn:([^:]+):t([0-9a-f]{8})$/);
      if (match) {
        this._stoppedTurnKeys.add(`${match[1]}:${match[2]}`);
      }
    }
    const containers = this.allConversationContainers().filter((c) => this.elementVisible(c));
    const latest = containers[containers.length - 1] || null;
    if (latest) {
      this._stoppedContainers.add(latest);
      const sessionId = this.getSessionIdentity();
      const turnId = this.getContainerId(latest);
      if (sessionId && turnId) this._stoppedTurnKeys.add(`${sessionId}:${turnId}`);
    }
    this.clearSubmitBaseline();
  }

  getResultSettlementSnapshot(acceptedUserMessageRef) {
    if (typeof acceptedUserMessageRef !== "string" || !acceptedUserMessageRef) return null;
    if (this._stoppedUserRefs.has(acceptedUserMessageRef)) return null;
    const sessionId = this.getSessionIdentity();
    if (!sessionId) return null;
    const match = acceptedUserMessageRef.match(
      /^gemini-dom-v1:([^:]+):user:turn:([^:]+):t([0-9a-f]{8})$/,
    );
    if (!match || match[1] !== sessionId) return null;
    const turnId = match[2];
    const expectedDigest = match[3];
    const turnKey = `${sessionId}:${turnId}`;
    if (this._stoppedTurnKeys.has(turnKey) || this._turnsWithLaterContainer.has(turnKey)) {
      return null;
    }

    const allContainers = this.allConversationContainers();
    const idMatches = allContainers.filter((c) => this.getContainerId(c) === turnId);
    if (idMatches.length !== 1) return null;
    const container = idMatches[0];
    if (!this.elementVisible(container) || this._stoppedContainers.has(container)) return null;

    // If any later container exists after this turn (even with empty id=""),
    // Gemini may re-render/truncate earlier turns during the new turn. Permanently
    // refuse settling this turn after a later turn has appeared.
    if (allContainers[allContainers.length - 1] !== container) {
      this._turnsWithLaterContainer.add(turnKey);
      return null;
    }

    // Also confirm no visible user-query exists outside and after this container.
    const allUsers = [...document.querySelectorAll("user-query")].filter((u) => this.elementVisible(u));
    const visibleUsersInContainer = [...(container.querySelectorAll?.("user-query") || [])]
      .filter((u) => this.elementVisible(u));
    if (visibleUsersInContainer.length !== 1) return null;
    if (allUsers.length > 0 && allUsers[allUsers.length - 1] !== visibleUsersInContainer[0]) {
      this._turnsWithLaterContainer.add(turnKey);
      return null;
    }

    const userText = this.extractUserText(visibleUsersInContainer[0]);
    if (!userText || geminiCanonicalTextDigest(userText) !== expectedDigest) return null;

    if (this.hasVisibleStoppedStatus(container)) return null;
    const visibleResponses = [...(container.querySelectorAll?.("model-response") || [])]
      .filter((mr) => this.elementVisible(mr));
    if (visibleResponses.length !== 1) return null;
    const assistantElement = visibleResponses[0];
    if (this.hasVisibleStoppedStatus(assistantElement)) return null;

    const footers = this.ownVisibleResponseFooters(assistantElement);
    if (!footers.length) return null;
    if (footers.some((f) => this.hasClassToken(f, "animated"))) return null;
    if (!footers.every((f) => this.hasClassToken(f, "complete"))) return null;
    if (!this.hasVisibleMessageActions(assistantElement)) return null;

    const assistantText = this.extractAssistantText(assistantElement);
    if (!assistantText) return null;

    const prevMax = this._settledCompleteMaxLen.get(turnKey) || 0;
    if (assistantText.length < prevMax) return null;
    this._settledCompleteMaxLen.set(turnKey, assistantText.length);

    return {
      ok: true,
      currentNodeRole: "assistant",
      finished: true,
      status: "complete",
      messageId: `gemini-dom-v1:${sessionId}:assistant:turn:${turnId}`,
      userMessageId: acceptedUserMessageRef,
      text: assistantText,
    };
  }

  async readWizGlobalData(timeoutMs = 1500) {
    if (typeof chrome === "undefined" || typeof chrome.runtime?.sendMessage !== "function") {
      return null;
    }
    const boundedMs = Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : 1500;
    return await new Promise((resolve) => {
      let settled = false;
      const done = (value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(value);
      };
      const timer = setTimeout(() => done(null), boundedMs);
      try {
        chrome.runtime.sendMessage({ type: "h2w_read_gemini_wiz_data" }, (response) => {
          void chrome.runtime?.lastError;
          done(response?.ok && response.data && typeof response.data === "object" ? response.data : null);
        });
      } catch (_) {
        done(null);
      }
    });
  }

  isGoogleAccountChromeLink(element) {
    if (!isGeminiSignOutLinkVisible(element)) return false;
    if (element.closest?.(GEMINI_NON_ACCOUNT_ANCESTORS)) return false;
    if (element.closest?.('[role="dialog"], [role="menu"], iframe')) return false;
    if (element.closest?.(GEMINI_ACCOUNT_CHROME_SELECTOR)) return true;
    for (let cur = element; cur; cur = cur.parentElement) {
      const cls = String(cur.getAttribute?.("class") || cur.className || "");
      if (cls && GEMINI_ACCOUNT_GB_CLASS_RE.test(cls)) return true;
    }
    return false;
  }

  extractSingleCleanEmailFromLabel(label) {
    const trimmed = String(label || "").trim();
    if (!trimmed) return null;
    const direct = normalizeStrictAsciiEmail(trimmed);
    if (direct) return direct;
    const tokens = trimmed.split(/[\s()（）<>[\],;"\u3000]+/).filter(Boolean);
    const atTokens = tokens.filter((token) => token.includes("@"));
    if (atTokens.length !== 1) return null;
    return normalizeStrictAsciiEmail(atTokens[0]);
  }

  readSignOutOptionsEmails() {
    const emails = new Set();
    let pageSlot = null;
    try {
      const slotMatch = new URL(location.href).pathname.match(/^\/u\/(0|[1-9][0-9]?)(?:\/|$)/);
      if (slotMatch) pageSlot = slotMatch[1];
    } catch (_) {}
    for (const element of document.querySelectorAll("a[href][aria-label]")) {
      if (!this.isGoogleAccountChromeLink(element)) continue;
      const rawHref = String(element.getAttribute?.("href") || "").trim();
      if (!rawHref) continue;
      let parsed = null;
      try {
        parsed = new URL(rawHref, location.href);
      } catch (_) {
        continue;
      }
      if (parsed.origin !== "https://accounts.google.com"
          || parsed.pathname !== "/SignOutOptions") {
        continue;
      }
      if (pageSlot !== null) {
        const authUser = parsed.searchParams.get("authuser");
        if (authUser !== null && GEMINI_USER_INDEX_RE.test(authUser.trim()) && authUser.trim() !== pageSlot) {
          continue;
        }
      }
      const extracted = this.extractSingleCleanEmailFromLabel(element.getAttribute?.("aria-label") || "");
      if (extracted) emails.add(extracted);
    }
    return [...emails];
  }

  async getAccountObservation(timeoutMs = 1500) {
    const wiz = await this.readWizGlobalData(timeoutMs);
    const rawIndex = wiz?.QrtxK != null ? String(wiz.QrtxK).trim() : "";
    const userIndex = GEMINI_USER_INDEX_RE.test(rawIndex) ? rawIndex : null;
    const convIdentity = this.getConversationIdentity();
    const urlSlot = convIdentity?.userSlot ?? null;
    const wizEmail = normalizeStrictAsciiEmail(wiz?.oPEP7c);
    if (convIdentity?.userSlot != null && userIndex !== null && convIdentity.userSlot !== userIndex) {
      return {
        nativeIdentity: null,
        email: null,
        userIndex,
        reason: "slot_mismatch",
        urlSlot,
        wizSlot: userIndex,
        hasWizEmail: Boolean(wizEmail),
        domEmailCount: null,
      };
    }

    const domEmails = this.readSignOutOptionsEmails();
    const domEmailCount = domEmails.length;
    const multiDomResolvedByWiz = Boolean(domEmails.length > 1 && wizEmail && domEmails.includes(wizEmail));
    if (domEmails.length > 1 && !multiDomResolvedByWiz) {
      return {
        nativeIdentity: null,
        email: null,
        userIndex,
        reason: "email_conflict",
        urlSlot,
        wizSlot: userIndex,
        hasWizEmail: Boolean(wizEmail),
        domEmailCount,
      };
    }
    const domEmail = domEmails.length === 1 ? domEmails[0] : null;
    if (wizEmail && domEmail && wizEmail !== domEmail) {
      return {
        nativeIdentity: null,
        email: null,
        userIndex,
        reason: "email_conflict",
        urlSlot,
        wizSlot: userIndex,
        hasWizEmail: Boolean(wizEmail),
        domEmailCount,
      };
    }
    const email = multiDomResolvedByWiz ? wizEmail : (wizEmail || domEmail || null);

    if (!email || !globalThis.crypto?.subtle) {
      return {
        nativeIdentity: null,
        email: null,
        userIndex,
        urlSlot,
        wizSlot: userIndex,
        hasWizEmail: Boolean(wizEmail),
        domEmailCount,
      };
    }
    const digest = await globalThis.crypto.subtle.digest(
      "SHA-256",
      new TextEncoder().encode(email),
    );
    const hex = [...new Uint8Array(digest)]
      .map((value) => value.toString(16).padStart(2, "0"))
      .join("");
    return {
      nativeIdentity: `google-account-sha256:${hex}`,
      email: GEMINI_DISPLAY_EMAIL_RE.test(email) ? email : null,
      userIndex,
      urlSlot,
      wizSlot: userIndex,
      hasWizEmail: Boolean(wizEmail),
      domEmailCount,
    };
  }

  async getAccountNativeIdentity(timeoutMs = 1500) {
    return (await this.getAccountObservation(timeoutMs)).nativeIdentity;
  }
}

registerH2WAdapter(new GeminiAdapter());
