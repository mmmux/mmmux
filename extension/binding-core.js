// binding-core.js — binding state machine and pure logic, importable by Node tests
//
// Wake semantics:
//   - Initial hello records seq/status as a baseline without waking.
//   - agent_working arms the binding with persisted status="working".
//   - agent_settled wakes only after observed work; lastSettle deduplicates repeats.
//   - A reconnecting hello wakes once when persisted working became settled offline.

import { chatGptConversationInfo } from "./continuity-core.js";

export const SETTLED_STATUSES = ["idle", "done", "blocked"];

/**
 * Derive a conservative conversation identity directly from a supported tab URL.
 * Used only as a recovery path when an MV3 content script is temporarily absent
 * (for example immediately after reloading the extension while the tab stays open).
 */
export function conversationInfoFromSupportedUrl(rawUrl) {
  return chatGptConversationInfo(rawUrl);
}

/**
 * Pure wake-decision function.
 * @param {{status: string|null, lastSettle: {seq: any, at: number}|null}} prev
 * @param {"hello"|"working"|"settled"} kind
 * @param {object} data — hello: {agent:{status,seq}}; settled: {status, seq, at}
 * @returns {{wake: boolean, status: string|null, lastSettle: {seq:any,at:number}|null}}
 */
export function decideWake(prev, kind, data) {
  const status = prev?.status ?? null;
  const lastSettle = prev?.lastSettle ?? null;
  const settled = (s) => SETTLED_STATUSES.includes(s);

  if (kind === "hello") {
    const ag = data?.agent ?? null;
    if (!ag) return { wake: false, status, lastSettle };
    if (ag.status === "working") return { wake: false, status: "working", lastSettle };
    if (!settled(ag.status)) return { wake: false, status: ag.status, lastSettle };
    // Settled snapshot: recover an unreported offline transition; otherwise update baseline.
    const seq = ag.seq ?? `hello:${ag.status}`;
    if (status === "working" && (!lastSettle || lastSettle.seq !== seq)) {
      return { wake: true, status: ag.status, lastSettle: { seq, at: Date.now() } };
    }
    return { wake: false, status: ag.status, lastSettle };
  }

  if (kind === "working") {
    return { wake: false, status: "working", lastSettle };
  }

  if (kind === "settled") {
    if (!settled(data?.status)) return { wake: false, status, lastSettle };
    const seq = data.seq ?? `t:${data.at}`;
    if (seq != null && lastSettle?.seq === seq) return { wake: false, status: data.status, lastSettle };
    const wake = status === "working"; // Wake only after an observed working state.
    return { wake, status: data.status, lastSettle: { seq, at: Date.now() } };
  }

  return { wake: false, status, lastSettle };
}

/** Remove expired bindings and return retained entries plus pruned convKeys. */
export function pruneExpired(bindings, now = Date.now()) {
  const kept = {};
  const prunedKeys = [];
  for (const [k, b] of Object.entries(bindings)) {
    if (typeof b?.expires_at === "number" && b.expires_at <= now) prunedKeys.push(k);
    else kept[k] = b;
  }
  return { kept, prunedKeys };
}

function workspaceIdFromCatalogRow(workspace) {
  return String(workspace?.workspace_id || workspace?.id || "");
}

function workspaceIdFromBinding(binding) {
  if (binding?.workspace_id) return String(binding.workspace_id);
  if (typeof binding?.pane === "string" && binding.pane.includes(":")) return binding.pane.split(":")[0];
  return "";
}

/**
 * Reconcile workspace bindings against one authoritative Herdr workspace catalog.
 * Existing bindings learn local_project_key; live sibling workspaces with the same
 * local key inherit the same browser scope; closed workspaces are removed.
 */
export function reconcileWorkspaceCatalogBindings(bindings, workspaces, now = Date.now()) {
  if (!Array.isArray(workspaces)) {
    return { kept: { ...(bindings || {}) }, prunedKeys: [], inheritedKeys: [], changed: false };
  }

  const live = new Map();
  for (const workspace of workspaces) {
    const workspaceId = workspaceIdFromCatalogRow(workspace);
    if (workspaceId) live.set(workspaceId, workspace);
  }

  const kept = {};
  const prunedKeys = [];
  const inheritedKeys = [];
  let changed = false;

  for (const [storeKey, binding] of Object.entries(bindings || {})) {
    const workspaceId = workspaceIdFromBinding(binding);
    if (workspaceId && !live.has(workspaceId)) {
      prunedKeys.push(storeKey);
      changed = true;
      continue;
    }
    const next = { ...binding };
    const liveRow = live.get(workspaceId);
    const localProjectKey = liveRow?.local_project_key;
    if (typeof localProjectKey === "string" && localProjectKey && next.local_project_key !== localProjectKey) {
      next.local_project_key = localProjectKey;
      changed = true;
    }
    const liveRoots = Array.isArray(liveRow?.roots)
      ? liveRow.roots.filter((root) => typeof root === "string" && root.trim()).map((root) => root.trim()).slice(0, 16)
      : [];
    if (liveRoots.length && JSON.stringify(next.project_roots || []) !== JSON.stringify(liveRoots)) {
      next.project_roots = liveRoots;
      changed = true;
    }
    // Preserve trusted device identity for browser conversation/project binding.
    // New bindings may carry device_id; existing single-device bindings remain valid
    // without it (backward compatible). Device switching must not change device_id.
    const liveDeviceId = typeof liveRow?.device_id === "string" ? liveRow.device_id.trim() : "";
    if (liveDeviceId && next.device_id !== liveDeviceId) {
      // Only adopt live device_id if binding had none; otherwise preserve original
      // to keep cross-device retry fail-closed.
      if (!next.device_id) {
        next.device_id = liveDeviceId;
        changed = true;
      }
    }
    kept[storeKey] = next;
  }

  const sources = Object.values(kept).filter((binding) => binding?.convKey && binding?.local_project_key);
  for (const source of sources) {
    for (const workspace of live.values()) {
      const workspaceId = workspaceIdFromCatalogRow(workspace);
      if (!workspaceId || workspace.local_project_key !== source.local_project_key) continue;
      // Device-aware inheritance: sibling workspace with same local_project_key
      // must remain on the same device as the source binding; otherwise a
      // shared path could silently route to another device.
      if (source.device_id && workspace.device_id && source.device_id !== workspace.device_id) continue;
      const storeKey = `${source.convKey}::${workspaceId}`;
      if (kept[storeKey]) continue;
      const inherited = {
        ...source,
        workspace_id: workspaceId,
        workspace_label: workspaceTitleWithId({
          id: workspaceId,
          label: workspace.label,
          roots: workspace.roots,
        }),
        pane: null,
        focus_agent: null,
        agent: null,
        workingPanes: {},
        created_at: now,
        last_seen_at: now,
        persistence: "local_project_inherited",
        status: "unknown",
        lastSettle: null,
      };
      // Preserve device affinity for the inherited sibling
      if (source.device_id) inherited.device_id = source.device_id;
      else if (workspace.device_id) inherited.device_id = workspace.device_id;
      inherited.revision = bindingRevision(inherited);
      kept[storeKey] = inherited;
      inheritedKeys.push(storeKey);
      changed = true;
    }
  }

  return { kept, prunedKeys, inheritedKeys, changed };
}

/** Content-addressed binding revision, preferring workspace scope. */
export function bindingRevision(b) {
  const scope = b.workspace_id || b.pane || "";
  const s = `${scope}\0${b.convKey}\0${b.created_at}`;
  let h = 0;
  for (let i = 0; i < s.length; i++) { h = (h * 31 + s.charCodeAt(i)) | 0; }
  return `h2w:${(h >>> 0).toString(16)}`;
}

/** Filter agents belonging to a workspace id. */
export function agentsInWorkspace(agents, workspaceId) {
  if (!workspaceId) return [];
  return (agents || []).filter((a) => a && a.workspace === workspaceId);
}

/** Count agents still in working status. */
export function scopeWorkingCount(agents) {
  return (agents || []).filter((a) => a && a.status === "working").length;
}

const IDLE_LIKE = new Set(["idle", "done", "blocked"]);

/** Human-facing workspace title: prefer herdr label, else project folder, else id. */
export function workspaceDisplayName(opts = {}) {
  const id = opts.id || opts.workspace_id || null;
  const label = (opts.label || opts.workspace_label || "").trim();
  if (label) return label;
  const roots = Array.isArray(opts.roots) ? opts.roots : [];
  const folders = [];
  for (const r of roots) {
    const base = String(r || "").replace(/\/+$/, "").split("/").filter(Boolean).pop();
    if (base && !folders.includes(base)) folders.push(base);
  }
  if (!folders.length && Array.isArray(opts.agents)) {
    for (const a of opts.agents) {
      const base = String(a?.cwd || "").replace(/\/+$/, "").split("/").filter(Boolean).pop();
      if (base && !folders.includes(base)) folders.push(base);
    }
  }
  if (folders.length === 1) return folders[0];
  if (folders.length > 1) return folders.slice(0, 2).join("+");
  return id || "?";
}

/** Title with id for disambiguation: `novo (w5A)`. */
export function workspaceTitleWithId(opts = {}) {
  const id = opts.id || opts.workspace_id || "";
  const name = workspaceDisplayName(opts);
  if (id && name !== id) return `${name} (${id})`;
  return name || id || "?";
}

/**
 * Format a workspace-wide agent/pane roster for wake messages.
 * @param {Array<object>} agents agents in one workspace (from /push/state or hello)
 * @param {string|null} focusPane pane that triggered this wake (marked)
 * @param {{label?: string, id?: string, roots?: string[]}|null} workspaceMeta
 * @returns {{roster: string, idle_count: number, working_count: number, idle_hint: string, workspace_label: string}}
 */
export function formatWorkspaceRoster(agents, focusPane = null, workspaceMeta = null) {
  const list = Array.isArray(agents) ? agents.slice() : [];
  list.sort((a, b) => String(a?.pane || "").localeCompare(String(b?.pane || "")));
  const wsId = workspaceMeta?.id || list[0]?.workspace || null;
  const workspace_label = workspaceTitleWithId({
    id: wsId,
    label: workspaceMeta?.label,
    roots: workspaceMeta?.roots,
    agents: list,
  });
  let working_count = 0;
  let idle_count = 0;
  const lines = [];
  for (const a of list) {
    const status = a?.status || "unknown";
    if (status === "working") working_count += 1;
    else if (IDLE_LIKE.has(status)) idle_count += 1;
    const pane = a?.pane || "?";
    const agent = a?.name || a?.agent || "(unnamed)";
    const title = String(a?.terminal_title || a?.label || "").replace(/\s+/g, " ").trim().slice(0, 120);
    const cwd = String(a?.cwd || "").replace(/\/Users\/[^/]+/, "~").slice(-60);
    const mark = focusPane && pane === focusPane ? " ← focus" : "";
    const doing = title || "(no terminal title)";
    lines.push(`- ${pane} · ${agent} · ${status}${mark}\n  title/doing: ${doing}${cwd ? `\n  cwd: ${cwd}` : ""}`);
  }
  const roster = lines.length
    ? `workspace ${workspace_label} pane roster (${list.length}):\n${lines.join("\n")}`
    : `workspace ${workspace_label} pane roster: (no agents)`;
  const idle_hint = idle_count > 0
    ? `${idle_count} idle pane(s). Decide on the web: (1) keep for the next task (2) summarize / write docs and wrap up (3) reclaim and start a new agent. Do not default to closing or keeping all.`
    : "";
  return { roster, idle_count, working_count, idle_hint, workspace_label };
}

/** Render a wake template; agent/pane identify focus while workspace_label is the binding. */
export function buildWakeTemplate(template, fields) {
  const t = (template ?? "").trim();
  if (!t) return "";
  const output = String(fields.output ?? "").slice(0, 4000).trim();
  const roster = String(fields.roster ?? "").trim();
  const idle_hint = String(fields.idle_hint ?? "").trim();
  let out = t
    .replaceAll("{agent}", fields.agent ?? "")
    .replaceAll("{pane}", fields.pane ?? "")
    .replaceAll("{status}", fields.status ?? "")
    .replaceAll("{workspace}", fields.workspace ?? "")
    .replaceAll("{workspace_label}", fields.workspace_label ?? fields.workspace ?? "")
    .replaceAll("{working_count}", String(fields.working_count ?? ""))
    .replaceAll("{roster}", roster)
    .replaceAll("{idle_hint}", idle_hint)
    .replaceAll("{output}", output);
  out = out.replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
  return out;
}

/**
 * Workspace-scoped wake decision.
 *
 * - hello: arm when any scoped agent is working; recover a completed round if previously armed
 * - working: always arm without waking
 * - settled: emit partial while peers remain working, or round when all are settled
 */
export function reconcileWorkspaceWakeKind(kind, workingCount) {
  const n = Number.isFinite(Number(workingCount)) ? Math.max(0, Number(workingCount)) : 0;
  if (kind === "partial" && n === 0) return "round";
  if (kind === "round" && n > 0) return "partial";
  return kind;
}

export function normalizePinnedPaneId(value) {
  if (value === null || value === undefined) return null;
  const s = String(value).trim();
  if (!s || s.length > 128 || /[\u0000-\u001f\u007f]/.test(s)) return null;
  return s;
}

export function collectBindingOwnedPaneIds(binding, workspaceAgents = []) {
  const pinned = normalizePinnedPaneId(binding?.pinned_pane_id);
  const explicitOwned = Array.isArray(binding?.owned_panes)
    ? binding.owned_panes.map(normalizePinnedPaneId).filter(Boolean)
    : [];
  if (!pinned && explicitOwned.length === 0) return null;
  const owned = new Set();
  if (pinned) owned.add(pinned);
  for (const id of explicitOwned) owned.add(id);
  const agents = Array.isArray(workspaceAgents) ? workspaceAgents : [];
  for (let hop = 0; hop < 6; hop += 1) {
    let added = false;
    for (const a of agents) {
      const paneId = normalizePinnedPaneId(a?.pane || a?.pane_id || a?.id);
      const parentId = normalizePinnedPaneId(a?.parent || a?.parent_pane_id);
      if (paneId && parentId && owned.has(parentId) && !owned.has(paneId)) {
        owned.add(paneId);
        added = true;
      }
    }
    if (!added) break;
  }
  return owned;
}

export function filterScopeAgentsForBinding(binding, workspaceAgents = []) {
  const list = Array.isArray(workspaceAgents) ? workspaceAgents : [];
  const owned = collectBindingOwnedPaneIds(binding, list);
  if (owned === null) return list;
  return list.filter((a) => owned.has(normalizePinnedPaneId(a?.pane || a?.pane_id || a?.id)));
}

export function selectBindingsForPaneEvent(workspaceBindingEntries, paneId, workspaceAgents = []) {
  const entries = Array.isArray(workspaceBindingEntries) ? workspaceBindingEntries : [];
  const cleanPane = normalizePinnedPaneId(paneId);
  if (!cleanPane) return entries;
  const exactMatches = [];
  const unpinnedWildcards = [];
  for (const entry of entries) {
    const binding = Array.isArray(entry) ? entry[1] : null;
    const owned = collectBindingOwnedPaneIds(binding, workspaceAgents);
    if (owned === null) {
      unpinnedWildcards.push(entry);
    } else if (owned.has(cleanPane)) {
      exactMatches.push(entry);
    }
  }
  return exactMatches.length > 0 ? exactMatches : unpinnedWildcards;
}

export function transferExclusivePanePinInWorkspace(
  bindingsMap,
  targetStoreKey,
  workspaceId,
  nextPinnedPaneId,
  wsAgents = [],
  recomputeBindingScopeFn = null,
) {
  const nextPin = normalizePinnedPaneId(nextPinnedPaneId);
  const ws = String(workspaceId || "").trim();
  if (!bindingsMap || typeof bindingsMap !== "object" || !ws || !nextPin) return [];
  const displacedStoreKeys = [];
  for (const [otherKey, other] of Object.entries(bindingsMap)) {
    if (otherKey === targetStoreKey || !other || typeof other !== "object") continue;
    const otherWs = String(other.workspace_id || "").trim();
    if (otherWs !== ws) continue;
    if (normalizePinnedPaneId(other.pinned_pane_id) !== nextPin) continue;
    const updated = { ...other, pinned_pane_id: null };
    if (typeof recomputeBindingScopeFn === "function") {
      recomputeBindingScopeFn(updated, wsAgents);
    } else {
      const scope = filterScopeAgentsForBinding(updated, wsAgents);
      const nextWp = {};
      for (const a of scope) {
        const pid = normalizePinnedPaneId(a?.pane || a?.pane_id || a?.id);
        if (a?.status === "working" && pid) nextWp[pid] = true;
      }
      updated.workingPanes = nextWp;
      if (Object.keys(nextWp).length > 0) updated.status = "working";
      else if (scope.some((a) => a?.status === "blocked")) updated.status = "blocked";
      else if (scope.some((a) => a?.status === "done")) updated.status = "done";
      else if (scope.length > 0) updated.status = "idle";
      else updated.status = "unknown";
      updated.revision = bindingRevision(updated);
    }
    bindingsMap[otherKey] = updated;
    displacedStoreKeys.push(otherKey);
  }
  return displacedStoreKeys;
}

export function pickPreferredActiveTab(
  tabs,
  { windowInteractedTabId = null, globalInteractedTabId = null, isSupportedUrl = null } = {},
) {
  if (!Array.isArray(tabs) || tabs.length === 0) return null;
  if (tabs.length === 1) return tabs[0];
  if (Number.isInteger(windowInteractedTabId)) {
    const winMatch = tabs.find((t) => t?.id === windowInteractedTabId);
    if (winMatch) return winMatch;
  }
  if (Number.isInteger(globalInteractedTabId)) {
    const globalMatch = tabs.find((t) => t?.id === globalInteractedTabId);
    if (globalMatch) return globalMatch;
  }
  if (typeof isSupportedUrl === "function") {
    const webMatch = tabs.find((t) => Boolean(isSupportedUrl(t?.url)));
    if (webMatch) return webMatch;
  }
  return tabs[0];
}

export function decideWorkspaceWake(prev, kind, data, scopeAgents) {
  const status = prev?.status ?? null;
  const lastSettle = prev?.lastSettle ?? null;
  const settled = (s) => SETTLED_STATUSES.includes(s);
  const workingN = scopeWorkingCount(scopeAgents);

  if (kind === "hello") {
    if (workingN > 0) {
      return { wake: false, kind: "none", status: "working", lastSettle, working_count: workingN };
    }
    const anySettled = (scopeAgents || []).find((a) => settled(a?.status));
    const seq = anySettled
      ? (anySettled.seq ?? `hello:${anySettled.status}`)
      : `hello:empty`;
    if (status === "working" && (!lastSettle || lastSettle.seq !== seq)) {
      return {
        wake: true, kind: "round",
        status: anySettled?.status ?? "idle",
        lastSettle: { seq, at: Date.now() },
        working_count: 0,
      };
    }
    return {
      wake: false, kind: "none",
      status: anySettled?.status ?? status ?? "idle",
      lastSettle,
      working_count: 0,
    };
  }

  if (kind === "working") {
    return { wake: false, kind: "none", status: "working", lastSettle, working_count: Math.max(1, workingN) };
  }

  if (kind === "settled") {
    if (!settled(data?.status)) {
      return { wake: false, kind: "none", status, lastSettle, working_count: workingN };
    }
    const seq = data.seq ?? `t:${data.at}:${data.pane || ""}`;
    if (seq != null && lastSettle?.seq === seq) {
      return { wake: false, kind: "none", status: data.status, lastSettle, working_count: workingN };
    }
    if (workingN > 0) {
      const wake = status === "working";
      return {
        wake, kind: wake ? "partial" : "none",
        status: "working",
        lastSettle: wake ? { seq, at: Date.now() } : lastSettle,
        working_count: workingN,
      };
    }
    const wake = status === "working";
    return {
      wake, kind: wake ? "round" : "none",
      status: data.status,
      lastSettle: { seq, at: Date.now() },
      working_count: 0,
    };
  }

  return { wake: false, kind: "none", status, lastSettle, working_count: workingN };
}


/**
 * Pure progress-tick decision for the background setInterval callback.
 *
 * Rules:
 *   - Non-positive or nonnumeric progressTickSec disables ticks.
 *   - Only working state can tick.
 *   - Tick after progressTickSec has elapsed since lastTickAt.
 *
 * @param {{status: string|null, lastTickAt: number|null}} prev
 * @param {number} now Date.now()
 * @param {{progressTickSec: number}} cfg
 * @returns {boolean}
 */
export function shouldProgressTick(prev, now, cfg) {
  const sec = Number(cfg?.progressTickSec);
  if (!Number.isFinite(sec) || sec <= 0) return false; // Disabled.
  if (!prev || prev.status !== "working") return false; // Not working.
  const lastTickAt = prev.lastTickAt ?? null;
  if (typeof lastTickAt !== "number") return false; // No baseline.
  return now - lastTickAt >= sec * 1000;
}

/**
 * Progress-summary fingerprint: remove spinner, clock, and whitespace noise.
 */
export function progressOutputFingerprint(output) {
  return String(output ?? "")
    .replace(/\u001b\[[0-9;]*[A-Za-z]/g, "")
    .replace(/[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏◐◓◑◒■□▪▫•●○◎◉]+/g, "")
    .replace(/\b\d{1,2}:\d{2}(:\d{2})?\b/g, "")
    .replace(/\b\d+[ms]\b/gi, "")
    .replace(/\s+/g, " ")
    .trim()
    .slice(-1200);
}

/**
 * Decide whether to send a progress message after a tick.
 *
 * Rules:
 *   - progressTickSec controls checks, not send cadence.
 *   - After a send, skip until progressFallbackSec has elapsed from lastSentAt.
 *   - Outside the cooldown, changed output yields new_output; unchanged output at
 *     the fallback boundary yields fallback.
 *
 * lastSentAt is initialized when armed and updated after each send.
 * hasProgressSent records whether this working round sent progress.
 *
 * @param {{lastSentAt: number|null, lastOutputSent: string, hasProgressSent?: boolean}} prev
 * @param {number} now
 * @param {string} output summary for this round
 * @param {{progressFallbackSec?: number}} cfg
 * @returns {{send: boolean, reason: "new_output"|"fallback"|"skip"}}
 */
export function shouldSendProgress(prev, now, output, cfg) {
  const out = String(output ?? "").trim();
  const fp = progressOutputFingerprint(out);
  const prevFp = progressOutputFingerprint(prev?.lastOutputSent ?? "");
  const lastSentAt = prev?.lastSentAt;
  const fallbackSec = Number(cfg?.progressFallbackSec);
  const fallbackMs = Number.isFinite(fallbackSec) && fallbackSec > 0 ? fallbackSec * 1000 : 0;
  const hasProgressSent = prev?.hasProgressSent === true;

  // After the first send, enforce cooldown from the actual last send time.
  if (hasProgressSent && typeof lastSentAt === "number" && fallbackMs > 0 && now - lastSentAt < fallbackMs) {
    return { send: false, reason: "skip" };
  }

  if (fp.length > 0 && fp !== prevFp) {
    return { send: true, reason: "new_output" };
  }
  if (fallbackMs > 0 && typeof lastSentAt === "number" && now - lastSentAt >= fallbackMs) {
    return { send: true, reason: "fallback" };
  }
  return { send: false, reason: "skip" };
}

/**
 * Fingerprint of text we injected as a continue-nudge.
 * Use this on assistantText (should never match) or to recognize our own user bubble —
 * never as a reason to skip judging the *next* assistant reply after we nudged.
 */
function stripLeadingConnectorMention(text) {
  return String(text || "").trim().replace(/^(?:@(?:mmmux|herdr)\s+)+/iu, "").trim();
}

export function extractCleanResendUserPrompt(userText) {
  let clean = String(userText || "").trim();
  if (!clean) return "";
  clean = clean.replace(/^(?:@(?:mmmux|herdr)(?=$|\s|[,，:：;；])[\s,，:：;；]*)+/iu, "").trim();
  clean = clean.replace(/(?:(?:^|[\s,，:：;；]+)@(?:mmmux|herdr)\b)+[\s。.!！?？,，;；]*$/iu, "").trim();
  return clean;
}

export function isIdleNudgeText(text) {
  const t = stripLeadingConnectorMention(text);
  if (!t) return false;
  // Legacy heuristic templates (short injected lines).
  if (t.length <= 400 && /tools\/call\s*=\s*0|MCP 本轮|talk-without-tools|禁止口头\s*PASS|停在半途|剩余项.*PASS\/FAIL/i.test(t)) {
    return true;
  }
  // Short continue lines we just injected from the judge model.
  // No \b after 继续: CJK is not a JS word char, so bare "继续" would miss.
  if (t.length <= 120 && (/^继续/u.test(t) || /^continue\b/i.test(t))) return true;
  // Extension-authored bounded anomaly retry prompts (EN/ZH/JA).
  if (t.length <= 400 && /^(?:上一轮执行意外中断|上一轮在本地工具写入后意外中断|The previous turn ended unexpectedly|直前のターンが途中で中断|直前のターンはローカルツールの変更後に中断)/u.test(t)) {
    return true;
  }
  return false;
}

function promptImpliesActionableWork(userText, wakeTriggered = false) {
  if (wakeTriggered === true) return true;
  const raw = String(userText || "").trim();
  if (!raw) return false;
  if (/@(?:mmmux|herdr)\b/i.test(raw) || /\bmmmux_[a-z_]+\b/i.test(raw)) return true;
  if (/\b(?:git|cargo|npm|node|pytest|ssh|rsync|curl|docker)\b/i.test(raw)) return true;
  if (isIdleNudgeText(raw)) return true;
  const stripped = stripLeadingConnectorMention(raw);
  return /(?:执行|运行|检查|修复|继续|提交|合并|部署|创建|修改|写入|读取|测试|编译|\b(?:run|execute|check|fix|continue|commit|merge|deploy|create|edit|write|read|test|build)\b)/iu.test(stripped);
}

/**
 * Pure structural and activity-based anomaly classifier.
 * Deliberately never matches provider error wording; relies exclusively on DOM
 * lifecycle completeness, local mmmuxd MCP activity deltas, and output collapse.
 */
export function classifyTurnActivityAnomaly(evidence = {}) {
  if (evidence?.hasPendingPermission === true) {
    return { anomalous: false, kind: null, retryMode: null, reason: "pending_permission" };
  }
  const assistantText = String(evidence?.assistantText || "").trim();
  if (assistantDeclaresPendingWork(assistantText)) {
    return { anomalous: false, kind: null, retryMode: null, reason: "declared_pending_work" };
  }
  const turnStructure = evidence?.turnStructure && typeof evidence.turnStructure === "object"
    ? evidence.turnStructure
    : null;
  const bootIdChanged = evidence?.bootIdChanged === true;
  const deltaMcpCalls = typeof evidence?.deltaMcpCalls === "number" && Number.isFinite(evidence.deltaMcpCalls)
    ? evidence.deltaMcpCalls
    : null;
  const deltaMutationCalls = typeof evidence?.deltaMutationCalls === "number" && Number.isFinite(evidence.deltaMutationCalls)
    ? evidence.deltaMutationCalls
    : null;

  const isEmptyResponse = evidence?.emptyResponse === true
    || (
      turnStructure?.hasResponseContainer === true
      && turnStructure?.composerGenerating !== true
      && (
        turnStructure?.hasModelResponse === false
        || (turnStructure?.responseCharCount === 0 && assistantText.length === 0)
      )
    );
  if (isEmptyResponse) {
    const retryMode = !bootIdChanged && deltaMutationCalls !== null && deltaMutationCalls > 0
      ? "reconcile_first"
      : "safe_retry";
    return {
      anomalous: true,
      kind: "empty_response",
      retryMode,
      reason: "empty_model_response",
    };
  }

  const hasCodeBlock = turnStructure?.hasCodeBlock === true || /```/.test(assistantText);
  const hasStructuredList = turnStructure?.hasStructuredList === true
    || /(?:^|\n)\s*(?:[-*•]|\d+\.)\s+/m.test(assistantText);

  if (
    turnStructure?.shellIncomplete === true
    && assistantText.length > 0
    && !hasCodeBlock
    && !hasStructuredList
  ) {
    const retryMode = !bootIdChanged && deltaMutationCalls !== null && deltaMutationCalls > 0
      ? "reconcile_first"
      : "safe_retry";
    return {
      anomalous: true,
      kind: "aborted_shell",
      retryMode,
      reason: "shell_incomplete_without_action_bar",
    };
  }

  const userTextStr = String(evidence?.userText || "").trim();
  const userCharLen = typeof turnStructure?.userCharCount === "number" && Number.isFinite(turnStructure.userCharCount)
    ? turnStructure.userCharCount
    : 0;
  const actionable = typeof evidence?.userRequestedToolWork === "boolean"
    ? evidence.userRequestedToolWork
    : (
      promptImpliesActionableWork(evidence?.userText, evidence?.wakeTriggered === true)
      || turnStructure?.userHasAppChip === true
      || turnStructure?.userHasRawConnectorMention === true
      || (evidence?.isBoundWorkspace === true && (userCharLen >= 12 || userTextStr.length >= 12))
    );
  const lines = assistantText.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  const hasConcreteArtifact = /(?:\/[\w.-]+\/|\b[a-z0-9_-]+\.(?:rs|js|mjs|ts|tsx|json|md|py|sh|toml|css|html)\b|\bmmmux_[a-z_]+\b)/i.test(assistantText);
  const blockCountOk = typeof turnStructure?.assistantBlockCount === "number"
    ? turnStructure.assistantBlockCount <= 1
    : true;
  if (
    !bootIdChanged
    && deltaMcpCalls === 0
    && actionable
    && turnStructure?.hasToolCard !== true
    && !hasCodeBlock
    && !hasStructuredList
    && !hasConcreteArtifact
    && assistantText.length > 0
    && assistantText.length <= 220
    && lines.length <= 2
    && blockCountOk
  ) {
    return {
      anomalous: true,
      kind: "zero_activity_collapse",
      retryMode: "safe_retry",
      reason: "zero_mcp_activity_collapsed_reply",
    };
  }

  return { anomalous: false, kind: null, retryMode: null, reason: "normal" };
}

/** True when composer text looks like an extension-injected herdr wake template. */
export function isHerdrWakeComposerText(text) {
  const t = String(text || "").replace(/\s+/g, " ").trim();
  if (!t) return false;
  return /^mmmux workspace\b/i.test(t);
}

/**
 * Whether assistant text looks like a finished prose reply (not a mid-turn tool stub).
 * Used to avoid LLM nudge while ChatGPT is still invoking tools or showing short status lines.
 */
export function looksLikeSubstantiveReply(text) {
  const t = String(text || "").replace(/\s+/g, " ").trim();
  if (t.length < 60) return false;
  if (/^(?:calling|called|running|searching|fetching|executing|using|invoking|waiting)\b/i.test(t) && t.length < 160) {
    return false;
  }
  if (/^herdr_[a-z_]+\b/i.test(t) && t.length < 140) return false;
  const stripped = t.replace(/\{"tool"[^}]*\}/gi, "").trim();
  if (stripped.length < 50) return false;
  return true;
}

/** Stable short hash of assistant body so we do not re-judge identical settled text. */
export function assistantNudgeFingerprint(text) {
  const t = String(text || "").replace(/\s+/g, " ").trim().slice(0, 2000);
  let h = 2166136261;
  for (let i = 0; i < t.length; i++) {
    h ^= t.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return `${t.length}:${(h >>> 0).toString(16)}`;
}

/** Built-in judge protocol. This is product policy, not a user setting. */
const DEFAULT_LLM_JUDGE_PROMPT =
  "判断下面这段对话里助手是否已经做完用户要求的全部任务。"
  + "若已全部做完，只回复：好的。"
  + "若还有下一步/未完成/待验证，只回复：继续，按你的建议推进。"
  + "不要解释、不要加其它字。对话：\n{content}";

/** Built-in terminal tokens for the fixed judge protocol. */
const DEFAULT_LLM_DONE_TOKENS = ["好的", "done", "ok", "completed", "finished"];

/**
 * Whether a judge reply matches a built-in terminal token.
 * Whole-reply match after stripping trailing punctuation; ASCII case-insensitive.
 */
function llmReplyMatchesDoneToken(reply) {
  const t = String(reply || "").trim()
    .replace(/^["「『]+|["」』]+$/g, "")
    .replace(/^```\w*\n?|\n?```$/g, "")
    .trim();
  if (!t) return false;
  const core = t.replace(/[.!！。…\s]+$/u, "").trim();
  for (const kw of DEFAULT_LLM_DONE_TOKENS) {
    const k = String(kw).trim();
    if (!k) continue;
    if (/^[a-z0-9_-]+$/i.test(k)) {
      if (core.toLowerCase() === k.toLowerCase()) return true;
      if (new RegExp(`^${k.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}[.!！。…]*$`, "i").test(t)) return true;
    } else if (core === k || new RegExp(`^${k.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}[.!！。…]*$`, "u").test(t)) {
      return true;
    }
  }
  return false;
}

/**
 * Build the fixed judge protocol message.
 */
export function buildLlmJudgeUserMessage(parts) {
  const user = String(parts?.userText || "").trim().slice(0, 1500);
  const assistant = String(parts?.assistantText || "").trim().slice(0, 6000);
  const content = user
    ? `用户:\n${user}\n\n助手:\n${assistant}`
    : assistant;
  return DEFAULT_LLM_JUDGE_PROMPT
    .replaceAll("{content}", content)
    .replaceAll("{user}", user)
    .replaceAll("{assistant}", assistant);
}

/**
 * Strong self-declared pending-work signals in the assistant's own tail.
 * Keep this deliberately narrower than generic "next steps" wording so a
 * completed answer that merely offers optional suggestions is not auto-woken.
 */
export function assistantDeclaresPendingWork(text) {
  const tail = String(text || "").trim().slice(-2400);
  if (!tail) return false;
  return /(?:^|\n)\s*(?:下一步|接下来)\s*[:：]?\s*(?:\n\s*)?(?:我会|我将|继续|先(?:查|检查|读取|确认|修复|处理|等待)|需要(?:查|检查|读取|确认|修复|处理|等待))/mu.test(tail)
    || /(?:^|[。！？\n])\s*我(?:会|将)(?:继续|接着|再)(?:做|查|读取|检查|确认|修复|推进|处理|等待)?/u.test(tail)
    || /(?:^|[。！？\n])\s*(?:仍需|还需要|尚需|尚未完成|仍未完成|待(?:验证|确认|检查|处理|完成))(?:[：:，,。.!！\s]|$)/u.test(tail)
    || /(?:^|\n)\s*(?:next|remaining work)\s*[:\-]?\s*(?:i will|i'll|continue|need to)/im.test(tail)
    || /\bI\s+(?:will|need to)\s+continue\b/i.test(tail)
    || /\b(?:still need to|not yet complete|pending (?:verification|validation|work|check))\b/i.test(tail)
    || /(?:请|再|请再)\s*回(?:复|一句)(?:一句)?[：:\s]*[“"'「『`*]*(?:继续|continue)/iu.test(tail)
    || /(?:please\s+)?(?:reply|respond)(?:\s+with)?[：:\s]+["'“`]*(?:continue|继续)/i.test(tail)
    || /(?:单轮|本轮|工具调用)(?:配额|步数|预算|次数)[^\n。！？]{0,24}(?:用尽|耗尽|已满|上限)/u.test(tail)
    || /下一轮\s*(?:我(?:将|会|即刻|立即)|第\s*1\s*(?:步|次)|首步)/u.test(tail);
}


/**
 * Bounded no-LLM Auto fallback. One ordinary settled turn may receive the
 * configured Continue message. A turn that was itself triggered by that exact
 * message (or a legacy short Continue) only chains again when the assistant
 * explicitly says work remains unfinished.
 */
export function shouldAutoContinueWithoutLlm(userText, assistantText, configuredContinueText = "") {
  const pending = assistantDeclaresPendingWork(assistantText);
  const normalizedUser = stripLeadingConnectorMention(userText).replace(/\s+/g, " ").trim();
  const normalizedConfigured = stripLeadingConnectorMention(configuredContinueText).replace(/\s+/g, " ").trim();
  const isConfiguredContinue = Boolean(normalizedConfigured && normalizedUser === normalizedConfigured);
  if ((isConfiguredContinue || isIdleNudgeText(normalizedUser)) && !pending) return false;
  return true;
}

/**
 * Interpret a tiny judge-model reply.
 * - Matches a built-in terminal token → done (do not wake)
 * - Looks like continue / unfinished → wake with the model reply text itself
 *
 * @param {string} text
 * @returns {{ done: boolean, cont: boolean, nudgeText: string, raw: string }}
 */
export function interpretLlmJudgeReply(text) {
  const raw = String(text || "").trim();
  if (!raw) return { done: false, cont: false, nudgeText: "", raw };
  const t = raw.replace(/^["「『]+|["」』]+$/g, "").replace(/^```\w*\n?|\n?```$/g, "").trim();
  const nudgeText = t.slice(0, 500);

  const wantsContinue = /继续|推进|没(有)?做完|未完成|下一步|还没/u.test(t) || /^continue\b/i.test(t);
  // Mixed "好的，没有完成。继续。" → continue with model text.
  if (wantsContinue && /继续|推进|没(有)?做完|未完成/.test(t) && !llmReplyMatchesDoneToken(t)) {
    return { done: false, cont: true, nudgeText, raw: t };
  }
  if (wantsContinue && /继续/.test(t) && /好的|没(有)?做完|未完成/.test(t)) {
    return { done: false, cont: true, nudgeText, raw: t };
  }
  if (llmReplyMatchesDoneToken(t)) {
    return { done: true, cont: false, nudgeText: "", raw: t };
  }
  if (wantsContinue) {
    return { done: false, cont: true, nudgeText, raw: t };
  }
  return { done: false, cont: false, nudgeText: "", raw: t };
}

/** Legacy pace presets removed — use numeric seconds in Options (0 = off). */
