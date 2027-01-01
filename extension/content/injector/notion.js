// injector/notion.js — Notion AI full-page chat adapter
const NOTION_AI_INPUT = '.content-editable-leaf-rtl[role="textbox"][contenteditable="true"]';
const NOTION_AI_MODEL = '[data-testid="agent-chat-model-button"]';
const NOTION_AI_SEND = '[data-testid="agent-chat-send-button"]';
const NOTION_AI_STOP = [
  '[data-testid="agent-chat-stop-button"]', '[data-testid="agent-chat-cancel-button"]',
  '[aria-label="Stop" i]', '[aria-label^="Stop " i]',
  '[aria-label^="停止"]', '[aria-label="生成を停止"]',
].join(", ");
const NOTION_AI_ID = /^(?:[0-9a-f]{32}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$/i;

class NotionAdapter extends BaseAdapter {
  get name() { return "notion"; }

  getConversationIdentity() {
    const url = new URL(location.href);
    if (!["https://www.notion.so", "https://app.notion.com"].includes(url.origin)) return null;
    const path = url.pathname.replace(/\/+$/, "");
    const match = path.match(/^\/ai(?:\/([^/]+))?$/);
    if (!match) return null;
    const threadIds = url.searchParams.getAll("threadId");
    if (match[1]) threadIds.push(match[1]);
    if (threadIds.length > 1 || threadIds.some((id) => !NOTION_AI_ID.test(id))) return null;
    const sessionId = threadIds[0]?.toLowerCase() || null;
    const threadQuery = url.searchParams.has("threadId") ? "?threadId=" + sessionId : "";
    return { sessionId, convKey: url.origin + path + threadQuery };
  }

  getConversationKey() { return this.getConversationIdentity()?.convKey || null; }

  getInputEl() {
    if (!this.getConversationIdentity()) return null;
    const inputs = [...document.querySelectorAll(NOTION_AI_INPUT)]
      .filter((el) => this.elementVisible(el) && this.composerScope(el));
    return inputs.length === 1 ? inputs[0] : null;
  }

  composerScope(input) {
    // Both the AI textbox and the model picker belong to the composer row.
    const row = input?.parentElement?.parentElement;
    return row?.querySelector(NOTION_AI_MODEL) ? row : null;
  }

  getSendButtonCandidates() {
    const scope = this.composerScope(this.getInputEl());
    return scope ? [...scope.querySelectorAll(NOTION_AI_SEND)] : [];
  }

  isGenerating(input = this.getInputEl()) {
    const scope = this.composerScope(input);
    if (!scope) return undefined;
    if (scope.getAttribute("aria-busy") === "true" || [...scope.querySelectorAll(NOTION_AI_STOP)]
      .some((el) => this.elementVisible(el))) return true;
    return [...scope.querySelectorAll(NOTION_AI_SEND)].some((el) => this.elementVisible(el))
      ? false : undefined;
  }
}

registerH2WAdapter(new NotionAdapter());
