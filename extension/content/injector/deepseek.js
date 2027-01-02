// injector/deepseek.js — DeepSeek thread and composer adapter
const DEEPSEEK_INPUT = 'textarea[name="search"]';
const DEEPSEEK_COMPOSER = '._020ab5b';
// The unlabeled round submit control switches icons for Send, Stop and loading.
const DEEPSEEK_SEND = [
  '._52c986b:has(svg path[d^="M8.3125 0.980206C"])',
  '[role="button"][aria-label="Send" i]', 'button[aria-label="Send" i]',
  '[role="button"][aria-label="发送"]', 'button[aria-label="发送"]',
].join(", ");
const DEEPSEEK_STOP = [
  '._52c986b:has(svg path[d^="M2 4.88C2 3.68009"])',
  '[aria-label="Stop generating" i]', '[aria-label="Stop response" i]',
  '[aria-label="停止生成"]', '[aria-label="停止回答"]',
].join(", ");

class DeepSeekAdapter extends BaseAdapter {
  get name() { return "deepseek"; }

  get replySelector() {
    return ".ds-message .ds-assistant-message-main-content";
  }

  getConversationIdentity() {
    const url = new URL(location.href);
    if (url.origin !== "https://chat.deepseek.com") return null;
    const path = url.pathname.replace(/\/+$/, "") || "/";
    const thread = path.match(/^\/a\/chat\/s\/([a-z0-9_-]{1,128})$/i);
    if (path !== "/" && !thread) return null;
    return { sessionId: thread?.[1] || null, convKey: url.origin + path };
  }

  getConversationKey() { return this.getConversationIdentity()?.convKey || null; }

  getInputEl() {
    if (!this.getConversationIdentity()) return null;
    const inputs = [...document.querySelectorAll(DEEPSEEK_INPUT)]
      .filter((el) => this.elementVisible(el) && this.composerScope(el));
    return inputs.length === 1 ? inputs[0] : null;
  }

  composerScope(input) { return input?.closest(DEEPSEEK_COMPOSER); }

  getSendButtonCandidates(input = this.getInputEl()) {
    const scope = this.composerScope(input);
    return scope ? [...scope.querySelectorAll(DEEPSEEK_SEND)].filter((el) => this.elementVisible(el)) : [];
  }

  getWakeSendButtonCandidates() {
    return this.getSendButtonCandidates().filter((el) => !el.classList.contains("ds-button--disabled"));
  }

  isGenerating(input = this.getInputEl()) {
    const scope = this.composerScope(input);
    if (!scope) return undefined;
    if (scope.getAttribute("aria-busy") === "true" || [...scope.querySelectorAll(DEEPSEEK_STOP)]
      .some((el) => this.elementVisible(el))) return true;
    if (input.disabled || input.readOnly) return undefined;
    return this.getSendButtonCandidates(input).length === 1 ? false : undefined;
  }
}

registerH2WAdapter(new DeepSeekAdapter());
