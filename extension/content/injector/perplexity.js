// injector/perplexity.js — Perplexity thread and composer adapter
const PERPLEXITY_COMPOSER = '.composer-editable[data-lexical-editor="true"][contenteditable="true"]';
const PERPLEXITY_SEND = [
  'button[data-testid="submit-button"]', 'button[aria-label="Submit" i]',
  'button[aria-label="提交"]', 'button[aria-label="送信"]',
].join(", ");
const PERPLEXITY_STOP = [
  'button[data-testid="stop-button"]', 'button[aria-label="Stop" i]',
  'button[aria-label^="Stop " i]',
  'button[aria-label^="停止"]', 'button[aria-label="生成を停止"]',
].join(", ");
const PERPLEXITY_IDLE = [
  PERPLEXITY_SEND, 'button[aria-label="Use voice mode" i]',
  'button[aria-label="使用语音模式"]', 'button[aria-label="音声モードを使用"]',
].join(", ");

class PerplexityAdapter extends BaseAdapter {
  get name() { return "perplexity"; }

  getConversationIdentity() {
    const url = new URL(location.href);
    if (url.origin !== "https://www.perplexity.ai") return null;
    const path = url.pathname.replace(/\/+$/, "") || "/";
    if (path === "/") return { sessionId: null, convKey: url.origin + path };
    const thread = path.match(/^\/search\/([^/]{1,2048})$/);
    if (!thread) return null;
    let sessionId;
    try { sessionId = decodeURIComponent(thread[1]); } catch (_) { return null; }
    if (sessionId.length > 512 || /[\/\\\s\u0000-\u001f\u007f]/u.test(sessionId)) return null;
    return { sessionId, convKey: url.origin + path };
  }

  getConversationKey() { return this.getConversationIdentity()?.convKey || null; }

  getInputEl() {
    if (!this.getConversationIdentity()) return null;
    const inputs = [...document.querySelectorAll(PERPLEXITY_COMPOSER)]
      .filter((el) => this.elementVisible(el) && this.composerScope(el));
    return inputs.length === 1 ? inputs[0] : null;
  }

  composerScope(input) { return input?.closest('[class~="group/composer-row"]'); }

  getSendButtonCandidates() {
    const scope = this.composerScope(this.getInputEl());
    return scope ? [...scope.querySelectorAll(PERPLEXITY_SEND)] : [];
  }

  isGenerating(input = this.getInputEl()) {
    const scope = this.composerScope(input);
    if (!scope) return undefined;
    if (scope.getAttribute("aria-busy") === "true" || [...scope.querySelectorAll(PERPLEXITY_STOP)]
      .some((el) => this.elementVisible(el))) return true;
    return [...scope.querySelectorAll(PERPLEXITY_IDLE)].some((el) => this.elementVisible(el))
      ? false : undefined;
  }
}

registerH2WAdapter(new PerplexityAdapter());
