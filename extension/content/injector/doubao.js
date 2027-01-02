// injector/doubao.js — Doubao thread and composer adapter
const DOUBAO_COMPOSER = '[data-testid="chat_input"]';
const DOUBAO_INPUT = [
  'textarea[data-testid="chat_input_input"]',
  '[data-testid="chat_input_input"] .tiptap[contenteditable="true"]',
].join(", ");
const DOUBAO_SEND = 'button[data-testid="chat_input_send_button"]';
const DOUBAO_STOP = [
  '[data-testid="chat_input_local_break_button"]',
  'button[aria-label="停止生成"]', 'button[aria-label="Stop generating" i]',
].join(", ");
const DOUBAO_VOICE_IDLE = '[data-testid="asr_btn"][data-state="inactive"]';

class DoubaoAdapter extends BaseAdapter {
  get name() { return "doubao"; }

  getConversationIdentity() {
    const url = new URL(location.href);
    if (url.origin !== "https://www.doubao.com") return null;
    const path = url.pathname.replace(/\/+$/, "");
    const route = path.match(/^\/chat(?:\/(\d{1,32}))?$/);
    return route ? { sessionId: route[1] || null, convKey: url.origin + path } : null;
  }

  getConversationKey() { return this.getConversationIdentity()?.convKey || null; }

  getInputEl() {
    if (!this.getConversationIdentity()) return null;
    const inputs = [...document.querySelectorAll(DOUBAO_INPUT)]
      .filter((el) => this.elementVisible(el) && this.composerScope(el));
    return inputs.length === 1 ? inputs[0] : null;
  }

  composerScope(input) { return input?.closest(DOUBAO_COMPOSER); }

  getSendButtonCandidates() {
    const scope = this.composerScope(this.getInputEl());
    return scope ? [...scope.querySelectorAll(DOUBAO_SEND)].filter((el) => this.elementVisible(el)) : [];
  }

  isGenerating(input = this.getInputEl()) {
    const scope = this.composerScope(input);
    if (!scope) return undefined;
    if (scope.getAttribute("aria-busy") === "true" || [...scope.querySelectorAll(DOUBAO_STOP)]
      .some((el) => this.elementVisible(el))) return true;
    if (input.disabled || input.readOnly) return undefined;
    return [...scope.querySelectorAll(DOUBAO_SEND + ", " + DOUBAO_VOICE_IDLE)]
      .some((el) => this.elementVisible(el)) ? false : undefined;
  }
}

registerH2WAdapter(new DoubaoAdapter());
