import { signal, type KeyEvent } from "nsh";
import { callBridge, streamBridge } from "./native";
import { neutralTokens, type ThemeMode } from "./ui/tokens";

export type KernelFilter = "all" | "hc" | "rex" | "tmux" | "mm_native";
export type RadarBucket = "needs_input" | "working" | "done" | "idle";
export type CenterMode = "graph" | "approvals" | "terminal";
export type EnrollmentMode = "direct_enrolled" | "bridged_via_hc";

export type MmmuxDeepLinkRoute =
  | { kind: "guard"; approvalId: string }
  | { kind: "workbench"; sessionId: string | null };

const CANONICAL_SESSION_ID_RE = /^(hc|tmux|mm_native|rex):[^\s\x00-\x1f]{1,240}$/;

/** Parse `mmmux://guard?approval_id=...` and `mmmux://workbench?session_id=...` deep links. */
export function parseMmmuxDeepLink(rawUrl: string): MmmuxDeepLinkRoute | null {
  if (typeof rawUrl !== "string") return null;
  const trimmed = rawUrl.trim();
  if (!trimmed.startsWith("mmmux://")) return null;

  const guardMatch = /^mmmux:\/\/guard\?approval_id=(apr_[1-9][0-9]{0,19})$/.exec(trimmed);
  if (guardMatch) {
    return { kind: "guard", approvalId: guardMatch[1] };
  }

  const withoutScheme = trimmed.slice("mmmux://".length);
  const queryIdx = withoutScheme.indexOf("?");
  const authorityAndPath = (queryIdx >= 0 ? withoutScheme.slice(0, queryIdx) : withoutScheme).replace(/\/+$/, "");
  if (authorityAndPath !== "workbench") {
    return null;
  }

  if (queryIdx < 0) {
    return { kind: "workbench", sessionId: null };
  }

  const query = withoutScheme.slice(queryIdx + 1);
  if (!query) {
    return { kind: "workbench", sessionId: null };
  }

  let sawSessionIdParam = false;
  let decodedSessionId: string | null = null;
  for (const part of query.split("&")) {
    if (!part) continue;
    const eq = part.indexOf("=");
    const rawKey = eq >= 0 ? part.slice(0, eq) : part;
    const rawVal = eq >= 0 ? part.slice(eq + 1) : "";
    if (rawKey !== "session_id") continue;
    sawSessionIdParam = true;
    try {
      decodedSessionId = decodeURIComponent(rawVal.replace(/\+/g, "%20")).trim();
    } catch {
      return null;
    }
    break;
  }

  if (!sawSessionIdParam) {
    return { kind: "workbench", sessionId: null };
  }
  if (!decodedSessionId || !CANONICAL_SESSION_ID_RE.test(decodedSessionId)) {
    return null;
  }
  return { kind: "workbench", sessionId: decodedSessionId };
}

export function dispatchMmmuxDeepLink(
  rawUrl: string,
  handlers: {
    onGuard(approvalId: string): void;
    onWorkbench(sessionId: string | null): void;
  },
): MmmuxDeepLinkRoute | null {
  const route = parseMmmuxDeepLink(rawUrl);
  if (!route) return null;
  if (route.kind === "guard") {
    handlers.onGuard(route.approvalId);
  } else {
    handlers.onWorkbench(route.sessionId);
  }
  return route;
}

export interface SessionNodeRecord {
  session_id: string;
  device_id: string;
  kernel: string;
  native_id: string;
  enrollment_mode?: EnrollmentMode | string;
  workspace_path_hash?: string | null;
  workspace_label?: string | null;
  agent_kind?: string | null;
  title?: string | null;
  lifecycle_state: string;
  exec_status: string;
  status_confidence: string;
  decision_gate_kind?: string | null;
  compact_summary?: string | null;
  created_at_ms: number;
  updated_at_ms: number;
  ended_at_ms?: number | null;
}

export interface SessionEdgeRecord {
  edge_id: string;
  from_node_id: string;
  from_node_kind: string;
  to_node_id: string;
  to_node_kind: string;
  edge_kind: string;
  metadata_json?: string | null;
  created_at_ms: number;
  last_active_at_ms: number;
}

export interface SessionCommunication {
  edgeId: string;
  peerId: string;
  peerLabel: string;
  peerInTree: boolean;
  direction: "inbound" | "outbound";
  messageCount: number | null;
  lastMessageAtMs: number;
}

function indexSessionCommunications(
  nodes: readonly SessionNodeRecord[],
  edges: readonly SessionEdgeRecord[],
): Map<string, SessionCommunication[]> {
  const sessions = new Map(nodes.map((node) => [node.session_id, node]));
  const links = new Map<string, SessionCommunication[]>();
  for (const edge of edges) {
    if (edge.edge_kind !== "communicates_with" || edge.from_node_id === edge.to_node_id
        || edge.from_node_kind !== "session" || edge.to_node_kind !== "session") continue;
    let metadata: { msg_count?: unknown; last_msg_at_ms?: unknown } | null = null;
    try {
      metadata = JSON.parse(edge.metadata_json ?? "null");
    } catch {
      // Older or malformed metadata still leaves a usable relationship.
    }
    const count = metadata?.msg_count;
    const time = metadata?.last_msg_at_ms;
    const add = (sessionId: string, peerId: string, direction: SessionCommunication["direction"]) => {
      if (!sessions.has(sessionId)) return;
      const peer = sessions.get(peerId);
      const label = [...(peer?.title?.trim() || peer?.native_id || peerId)];
      const entries = links.get(sessionId) ?? [];
      entries.push({
        edgeId: edge.edge_id,
        peerId,
        peerLabel: label.length > 16 ? label.slice(0, 15).join("") + "…" : label.join(""),
        peerInTree: peer !== undefined,
        direction,
        messageCount: typeof count === "number" && Number.isSafeInteger(count) && count > 0 ? count : null,
        lastMessageAtMs: typeof time === "number" && Number.isFinite(time) && time > 0 ? time : edge.last_active_at_ms,
      });
      links.set(sessionId, entries);
    };
    add(edge.from_node_id, edge.to_node_id, "outbound");
    add(edge.to_node_id, edge.from_node_id, "inbound");
  }
  for (const entries of links.values()) {
    entries.sort((a, b) => b.lastMessageAtMs - a.lastMessageAtMs || a.edgeId.localeCompare(b.edgeId));
  }
  return links;
}

export interface GraphPendingApproval {
  approval_id: string;
  caller_principal?: string;
  device_id: string;
  tool: string;
  target: string;
  target_folder?: string | null;
  hold_seconds?: number;
  expires_at_unix: number;
  status?: string;
}

export interface GraphSnapshotPayload {
  cursor: number;
  nodes: SessionNodeRecord[];
  edges: SessionEdgeRecord[];
  pending_approvals: GraphPendingApproval[];
}

export type VtColor =
  | { kind: "default" }
  | { kind: "indexed"; index: number }
  | { kind: "rgb"; r: number; g: number; b: number };

export interface VtCellAttrs {
  bold?: boolean;
  underline?: boolean;
  inverse?: boolean;
  fg: VtColor;
  bg: VtColor;
}

export interface VtStyleRun {
  col: number;
  text: string;
  attrs: VtCellAttrs;
}

export interface DirtyRow {
  row: number;
  runs: VtStyleRun[];
}

export interface Osc7501Event {
  status: string;
  summary?: string | null;
}

export interface DirtyRowPatch {
  cols: number;
  rows: number;
  cursor_row: number;
  cursor_col: number;
  cursor_visible: boolean;
  full_redraw: boolean;
  revision: number;
  dirty_rows: DirtyRow[];
  osc7501?: Osc7501Event | null;
}

export interface TerminalBuffer {
  cols: number;
  rows: number;
  cursorRow: number;
  cursorCol: number;
  cursorVisible: boolean;
  revision: number;
  rowRuns: VtStyleRun[][];
  osc7501: Osc7501Event | null;
}

export interface SessionTreeEntry {
  node: SessionNodeRecord;
  depth: number;
  incomingEdgeKind: string | null;
  parentLabel: string | null;
}

export interface SessionIdentityFingerprint {
  session_id: string;
  native_id: string;
  created_at_ms: number;
}

export type UnreachableReason =
  | "device_offline"
  | "terminal_unavailable"
  | "access_denied"
  | null;

export interface ParentTaskGroup {
  parentId: string;
  parentNode: SessionNodeRecord | null;
  parentClosed: boolean;
  workers: SessionTreeEntry[];
}

export interface OrganizedTaskTree {
  groups: ParentTaskGroup[];
  unlinked: SessionNodeRecord[];
}

export interface RadarGroups {
  needsInput: SessionNodeRecord[];
  working: SessionNodeRecord[];
  done: SessionNodeRecord[];
  idle: SessionNodeRecord[];
}

export interface SessionActInput {
  session_id: string;
  idempotency_key?: string;
  action: "approve" | "deny" | "steer" | "select_option" | "interrupt" | "stop";
  payload?: Record<string, unknown>;
}

export interface PtyAttachEvent {
  event: "pty_attaching" | "pty_approval_hold" | "pty_opened" | "pty_patch" | "pty_closed";
  attach_id: string;
  session_id?: string;
  terminal_id?: string;
  approval_id?: string;
  expires_in_sec?: number;
  writer_lease_granted?: boolean;
  read_only?: boolean;
  cols?: number;
  rows?: number;
  patch?: DirtyRowPatch;
  code?: string;
  reason?: string;
}

export interface WorkbenchPort {
  fetchGraphSnapshot(): Promise<GraphSnapshotPayload>;
  actOnSession(req: SessionActInput): Promise<Record<string, unknown>>;
  attachPty(
    req: { session_id: string; device_id?: string; read_only: boolean; cols: number; rows: number; attach_id?: string },
    onEvent: (event: PtyAttachEvent) => void,
    onExit: (error: Error | null) => void,
  ): () => void;
  sendPtyInput(attachId: string, text: string): Promise<void>;
  resizePty(attachId: string, cols: number, rows: number): Promise<void>;
  detachPty(attachId: string): Promise<void>;
  openExternalTerminal?(command: string): void;
}

export function normalizeKernelName(kernel: string): string {
  const k = kernel.trim().toLowerCase();
  if (k === "herdr_core" || k === "herdr") return "hc";
  if (k === "mm-native") return "mm_native";
  return k;
}

export function classifyRadarBucket(node: SessionNodeRecord): RadarBucket {
  const status = node.exec_status.trim().toLowerCase();
  if (
    status === "blocked"
    || status === "needs_input"
    || status === "waiting_approval"
    || node.lifecycle_state === "blocked"
  ) {
    return "needs_input";
  }
  if (status === "working" || status === "running" || status === "active") {
    return "working";
  }
  if (
    status === "done"
    || status === "completed"
    || status === "settled"
    || status === "failed"
    || node.lifecycle_state === "settled"
    || node.lifecycle_state === "ended"
  ) {
    return "done";
  }
  return "idle";
}

export function groupRadarSessions(
  nodes: readonly SessionNodeRecord[],
  filter: { deviceId?: string | null; kernel?: KernelFilter } = {},
): RadarGroups {
  const deviceFilter = filter.deviceId && filter.deviceId !== "all" ? filter.deviceId : null;
  const kernelFilter = filter.kernel && filter.kernel !== "all" ? filter.kernel : null;

  const filtered = nodes
    .filter((n) => (!deviceFilter || n.device_id === deviceFilter))
    .filter((n) => (!kernelFilter || normalizeKernelName(n.kernel) === kernelFilter))
    .sort((a, b) => b.updated_at_ms - a.updated_at_ms || a.session_id.localeCompare(b.session_id));

  const groups: RadarGroups = { needsInput: [], working: [], done: [], idle: [] };
  for (const node of filtered) {
    const bucket = classifyRadarBucket(node);
    if (bucket === "needs_input") groups.needsInput.push(node);
    else if (bucket === "working") groups.working.push(node);
    else if (bucket === "done") groups.done.push(node);
    else groups.idle.push(node);
  }
  return groups;
}

/** Cycle-safe topological tree builder (`WebChat / Bot -> Parent -> Child`). */
export function buildSessionGraphTree(
  nodes: readonly SessionNodeRecord[],
  edges: readonly SessionEdgeRecord[],
): SessionTreeEntry[] {
  const byId = new Map<string, SessionNodeRecord>();
  for (const node of nodes) {
    byId.set(node.session_id, node);
  }

  const children = new Map<string, Array<{ childId: string; edge: SessionEdgeRecord }>>();
  const hasSessionParent = new Set<string>();
  const externalParent = new Map<string, SessionEdgeRecord>();

  for (const edge of edges) {
    if (!byId.has(edge.to_node_id)) continue;
    if (edge.edge_kind === "spawned_by" && byId.has(edge.from_node_id) && edge.from_node_id !== edge.to_node_id) {
      hasSessionParent.add(edge.to_node_id);
      const list = children.get(edge.from_node_id) ?? [];
      list.push({ childId: edge.to_node_id, edge });
      children.set(edge.from_node_id, list);
    } else if (edge.edge_kind === "controlled_by" && !byId.has(edge.from_node_id) && !externalParent.has(edge.to_node_id)) {
      externalParent.set(edge.to_node_id, edge);
    }
  }

  const orderedRoots = nodes
    .filter((n) => !hasSessionParent.has(n.session_id))
    .sort((a, b) => {
      const rank = (x: SessionNodeRecord) => {
        const bucket = classifyRadarBucket(x);
        return bucket === "needs_input" ? 0 : bucket === "working" ? 1 : bucket === "done" ? 2 : 3;
      };
      return rank(a) - rank(b) || b.updated_at_ms - a.updated_at_ms;
    });

  const visited = new Set<string>();
  const result: SessionTreeEntry[] = [];

  const visit = (
    node: SessionNodeRecord,
    depth: number,
    incomingEdgeKind: string | null,
    parentLabel: string | null,
  ) => {
    if (visited.has(node.session_id)) return;
    visited.add(node.session_id);
    result.push({ node, depth, incomingEdgeKind, parentLabel });
    const next = (children.get(node.session_id) ?? []).sort((a, b) =>
      a.childId.localeCompare(b.childId),
    );
    for (const item of next) {
      const child = byId.get(item.childId);
      if (child && !visited.has(child.session_id)) {
        visit(child, depth + 1, item.edge.edge_kind, node.session_id);
      }
    }
  };

  for (const root of orderedRoots) {
    const ext = externalParent.get(root.session_id);
    visit(root, 0, ext?.edge_kind ?? null, ext?.from_node_id ?? null);
  }
  // Ensure disconnected cycles are still rendered safely.
  for (const node of nodes) {
    if (!visited.has(node.session_id)) {
      visit(node, 0, null, null);
    }
  }
  return result;
}

/**
 * Step 2 (Organize): Group delegated workers strictly by explicit `spawned_by` edges.
 * Never infers ancestry from similar titles, prompts, or working directories; unlinked
 * sessions remain separately discoverable in `unlinked`. Active children stay reachable
 * under their parent group even after the parent session is closed or removed.
 */
export function groupDelegatedWorkersByParent(
  nodes: readonly SessionNodeRecord[],
  edges: readonly SessionEdgeRecord[],
): OrganizedTaskTree {
  const byId = new Map<string, SessionNodeRecord>();
  for (const node of nodes) {
    byId.set(node.session_id, node);
  }

  const childrenByParent = new Map<string, string[]>();
  const parentOf = new Map<string, string>();
  for (const edge of edges) {
    if (edge.edge_kind !== "spawned_by") continue;
    if (!byId.has(edge.to_node_id) || edge.from_node_id === edge.to_node_id) continue;
    if (!parentOf.has(edge.to_node_id)) {
      parentOf.set(edge.to_node_id, edge.from_node_id);
      const list = childrenByParent.get(edge.from_node_id) ?? [];
      list.push(edge.to_node_id);
      childrenByParent.set(edge.from_node_id, list);
    }
  }

  // Find top-level parent IDs that have at least one delegated child.
  const topParentIds = new Set<string>();
  for (const parentId of childrenByParent.keys()) {
    let cur = parentId;
    const seen = new Set<string>();
    while (parentOf.has(cur) && !seen.has(cur)) {
      seen.add(cur);
      cur = parentOf.get(cur)!;
    }
    topParentIds.add(cur);
  }

  const linkedNodeIds = new Set<string>();
  const groups: ParentTaskGroup[] = [];

  for (const rootParentId of [...topParentIds].sort()) {
    const parentNode = byId.get(rootParentId) ?? null;
    if (parentNode) linkedNodeIds.add(parentNode.session_id);
    const workers: SessionTreeEntry[] = [];
    const visited = new Set<string>([rootParentId]);

    const walk = (pid: string, depth: number) => {
      const kids = [...(childrenByParent.get(pid) ?? [])].sort();
      for (const cid of kids) {
        if (visited.has(cid)) continue;
        visited.add(cid);
        const child = byId.get(cid);
        if (!child) continue;
        linkedNodeIds.add(child.session_id);
        workers.push({
          node: child,
          depth,
          incomingEdgeKind: "spawned_by",
          parentLabel: pid,
        });
        walk(cid, depth + 1);
      }
    };
    walk(rootParentId, 1);

    const parentClosed =
      parentNode === null
      || parentNode.lifecycle_state === "ended"
      || parentNode.lifecycle_state === "destroyed"
      || parentNode.lifecycle_state === "settled";
    groups.push({
      parentId: rootParentId,
      parentNode,
      parentClosed,
      workers,
    });
  }

  const unlinked = nodes
    .filter((n) => !linkedNodeIds.has(n.session_id))
    .sort((a, b) => b.updated_at_ms - a.updated_at_ms || a.session_id.localeCompare(b.session_id));

  return { groups, unlinked };
}

/** Step 5: Classify terminal open/reconnect failures into 3 distinct UI states. */
export function classifyAttachErrorReason(
  code?: string | null,
  reason?: string | null,
): UnreachableReason {
  const combined = `${code ?? ""} ${reason ?? ""}`.toLowerCase();
  if (!combined.trim() || combined.includes("detached") || combined.includes("user")) {
    return null;
  }
  if (
    combined.includes("device_offline")
    || combined.includes("offline")
    || combined.includes("unreachable")
  ) {
    return "device_offline";
  }
  if (
    combined.includes("access_denied")
    || combined.includes("denied")
    || combined.includes("unauthorized")
    || combined.includes("forbidden")
    || combined.includes("kill_switch")
  ) {
    return "access_denied";
  }
  if (
    combined.includes("terminal_unavailable")
    || combined.includes("not_found")
    || combined.includes("expired")
    || combined.includes("removed")
    || combined.includes("identity_mismatch")
    || combined.includes("reused_pane")
  ) {
    return "terminal_unavailable";
  }
  return "terminal_unavailable";
}

/** Verify `(session_id, native_id, created_at_ms)` fingerprint to prevent opening a reused pane. */
export function verifySessionIdentityFingerprint(
  expected: SessionIdentityFingerprint,
  actual: Pick<SessionNodeRecord, "session_id" | "native_id" | "created_at_ms">,
): boolean {
  return (
    expected.session_id === actual.session_id
    && expected.native_id === actual.native_id
    && expected.created_at_ms === actual.created_at_ms
  );
}

export function createEmptyTerminalBuffer(cols = 80, rows = 24): TerminalBuffer {
  const safeCols = Math.max(1, Math.min(cols, 1000));
  const safeRows = Math.max(1, Math.min(rows, 1000));
  return {
    cols: safeCols,
    rows: safeRows,
    cursorRow: 0,
    cursorCol: 0,
    cursorVisible: true,
    revision: 0,
    rowRuns: Array.from({ length: safeRows }, () => []),
    osc7501: null,
  };
}

export function applyDirtyRowPatch(buffer: TerminalBuffer, patch: DirtyRowPatch): TerminalBuffer {
  const safeCols = Math.max(1, patch.cols);
  const safeRows = Math.max(1, patch.rows);
  const resized = safeCols !== buffer.cols || safeRows !== buffer.rows;
  const nextRows: VtStyleRun[][] =
    patch.full_redraw || resized
      ? Array.from({ length: safeRows }, () => [])
      : buffer.rowRuns.map((runs) => runs);

  for (const rowPatch of patch.dirty_rows) {
    if (rowPatch.row >= 0 && rowPatch.row < safeRows) {
      nextRows[rowPatch.row] = rowPatch.runs;
    }
  }

  return {
    cols: safeCols,
    rows: safeRows,
    cursorRow: Math.max(0, Math.min(patch.cursor_row, safeRows - 1)),
    cursorCol: Math.max(0, Math.min(patch.cursor_col, safeCols - 1)),
    cursorVisible: patch.cursor_visible,
    revision: patch.revision,
    rowRuns: nextRows,
    osc7501: patch.osc7501 !== undefined && patch.osc7501 !== null ? patch.osc7501 : buffer.osc7501,
  };
}

/** Map ANSI 0..15 / xterm 256 / truecolor without hardcoded hex literals. */
export function resolveVtColor(color: VtColor, theme: ThemeMode, isForeground: boolean): string {
  const t = neutralTokens[theme];
  if (color.kind === "default") {
    return isForeground ? t.textPrimary : t.surface;
  }
  if (color.kind === "rgb") {
    return `rgb(${color.r}, ${color.g}, ${color.b})`;
  }
  const idx = Math.max(0, Math.min(255, Math.floor(color.index)));
  if (idx < 16) {
    const table: Array<[number, number, number]> = [
      [17, 19, 21],
      [220, 38, 38],
      [22, 163, 74],
      [180, 83, 9],
      [37, 99, 235],
      [168, 85, 247],
      [8, 145, 178],
      [209, 213, 219],
      [107, 114, 128],
      [248, 113, 113],
      [62, 207, 142],
      [242, 163, 60],
      [110, 168, 255],
      [192, 132, 252],
      [45, 212, 191],
      [243, 244, 246],
    ];
    const [r, g, b] = table[idx];
    return `rgb(${r}, ${g}, ${b})`;
  }
  if (idx < 232) {
    const cube = idx - 16;
    const levels = [0, 95, 135, 175, 215, 255];
    const r = levels[Math.floor(cube / 36) % 6];
    const g = levels[Math.floor(cube / 6) % 6];
    const b = levels[cube % 6];
    return `rgb(${r}, ${g}, ${b})`;
  }
  const gray = 8 + (idx - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

export function isDetachShortcut(e: Pick<KeyEvent, "key" | "modifiers">): boolean {
  return Boolean(e.modifiers.control && (e.key === "\\" || e.key === "Backslash"));
}

export function encodeKeyEventToTerminalBytes(e: Pick<KeyEvent, "key" | "modifiers">): string | null {
  if (isDetachShortcut(e)) return null;
  if (e.modifiers.platform || e.modifiers.alt) return null;
  if (e.modifiers.control) {
    if (e.key.length === 1) {
      const code = e.key.toLowerCase().charCodeAt(0);
      if (code >= 97 && code <= 122) {
        return String.fromCharCode(code - 96);
      }
    }
    return null;
  }
  switch (e.key) {
    case "Enter":
      return "\r";
    case "Backspace":
      return "\x7f";
    case "Tab":
      return "\t";
    case "Escape":
      return "\x1b";
    case "ArrowUp":
      return "\x1b[A";
    case "ArrowDown":
      return "\x1b[B";
    case "ArrowRight":
      return "\x1b[C";
    case "ArrowLeft":
      return "\x1b[D";
    case "Home":
      return "\x1b[H";
    case "End":
      return "\x1b[F";
    case "Delete":
      return "\x1b[3~";
    default:
      return e.key.length === 1 ? e.key : null;
  }
}

export function buildExternalAttachCommand(node: Pick<SessionNodeRecord, "session_id" | "kernel" | "native_id">): string {
  const kernel = normalizeKernelName(node.kernel);
  if (kernel === "hc") return `hc attach ${node.native_id}`;
  if (kernel === "rex") return `rex attach ${node.native_id}`;
  if (kernel === "tmux") return `tmux attach-session -t ${node.native_id}`;
  return `mm attach ${node.session_id}`;
}

export function createNativeWorkbenchPort(): WorkbenchPort {
  return {
    async fetchGraphSnapshot() {
      const res = await callBridge("graph-snapshot");
      return {
        cursor: Number(res.cursor ?? 0),
        nodes: Array.isArray(res.nodes) ? (res.nodes as SessionNodeRecord[]) : [],
        edges: Array.isArray(res.edges) ? (res.edges as SessionEdgeRecord[]) : [],
        pending_approvals: Array.isArray(res.pending_approvals)
          ? (res.pending_approvals as GraphPendingApproval[])
          : [],
      };
    },
    async actOnSession(req) {
      return await callBridge("session-act", JSON.stringify(req));
    },
    attachPty(req, onEvent, onExit) {
      return streamBridge(
        "pty-attach",
        JSON.stringify(req),
        (msg) => {
          onEvent(msg as unknown as PtyAttachEvent);
        },
        onExit,
        300000,
      );
    },
    async sendPtyInput(attachId, text) {
      await callBridge("pty-input", JSON.stringify({ attach_id: attachId, text }));
    },
    async resizePty(attachId, cols, rows) {
      await callBridge("pty-resize", JSON.stringify({ attach_id: attachId, cols, rows }));
    },
    async detachPty(attachId) {
      await callBridge("pty-detach", JSON.stringify({ attach_id: attachId }));
    },
  };
}

export function createInMemoryWorkbenchPort(
  seed: Partial<GraphSnapshotPayload> = {},
): WorkbenchPort & {
  actions: SessionActInput[];
  inputs: string[];
  resizes: Array<{ cols: number; rows: number }>;
  externalCommands: string[];
  emitPatch(patch: DirtyRowPatch): void;
} {
  let activeEmit: ((event: PtyAttachEvent) => void) | null = null;
  let activeAttachId = "att_mem_1";
  let nodes = [...(seed.nodes ?? [])];
  const edges = [...(seed.edges ?? [])];
  let approvals = [...(seed.pending_approvals ?? [])];
  const actions: SessionActInput[] = [];
  const inputs: string[] = [];
  const resizes: Array<{ cols: number; rows: number }> = [];
  const externalCommands: string[] = [];

  return {
    actions,
    inputs,
    resizes,
    externalCommands,
    emitPatch(patch) {
      activeEmit?.({ event: "pty_patch", attach_id: activeAttachId, patch });
    },
    async fetchGraphSnapshot() {
      return {
        cursor: seed.cursor ?? 1,
        nodes: [...nodes],
        edges: [...edges],
        pending_approvals: [...approvals],
      };
    },
    async actOnSession(req) {
      actions.push(req);
      if (req.action === "approve" || req.action === "deny") {
        const aprId = String(req.payload?.approval_id ?? "");
        if (aprId) approvals = approvals.filter((a) => a.approval_id !== aprId);
      }
      if (req.action === "stop") {
        nodes = nodes.map((n) =>
          n.session_id === req.session_id ? { ...n, exec_status: "done", lifecycle_state: "ended" } : n,
        );
      }
      return {
        ok: true,
        receipt: {
          session_id: req.session_id,
          action: req.action,
          outcome: "executed",
        },
      };
    },
    attachPty(req, onEvent, onExit) {
      activeAttachId = req.attach_id ?? "att_mem_1";
      activeEmit = onEvent;
      onEvent({
        event: "pty_opened",
        attach_id: activeAttachId,
        terminal_id: req.session_id,
        writer_lease_granted: !req.read_only,
        read_only: req.read_only,
        cols: req.cols,
        rows: req.rows,
      });
      onEvent({
        event: "pty_patch",
        attach_id: activeAttachId,
        patch: {
          cols: req.cols,
          rows: req.rows,
          cursor_row: 0,
          cursor_col: 12,
          cursor_visible: true,
          full_redraw: true,
          revision: 1,
          dirty_rows: [
            {
              row: 0,
              runs: [
                {
                  col: 0,
                  text: `$ ${req.session_id}`,
                  attrs: { bold: true, fg: { kind: "indexed", index: 2 }, bg: { kind: "default" } },
                },
              ],
            },
          ],
          osc7501: { status: "working", summary: "session attached" },
        },
      });
      return () => {
        activeEmit = null;
        onExit(null);
      };
    },
    async sendPtyInput(_attachId, text) {
      inputs.push(text);
    },
    async resizePty(_attachId, cols, rows) {
      resizes.push({ cols, rows });
    },
    async detachPty() {
      const emit = activeEmit;
      activeEmit = null;
      emit?.({ event: "pty_closed", attach_id: activeAttachId, code: "detached", reason: "user" });
    },
    openExternalTerminal(command) {
      externalCommands.push(command);
    },
  };
}

export function createWorkbenchStore(port: WorkbenchPort = createNativeWorkbenchPort()) {
  const nodes = signal<SessionNodeRecord[]>([]);
  const edges = signal<SessionEdgeRecord[]>([]);
  const communications = signal(new Map<string, SessionCommunication[]>());
  const pendingApprovals = signal<GraphPendingApproval[]>([]);
  const cursor = signal(0);
  const loading = signal(false);
  const error = signal<string | null>(null);
  const actionMessage = signal<string | null>(null);
  const deviceFilter = signal<string>("all");
  const kernelFilter = signal<KernelFilter>("all");
  const centerMode = signal<CenterMode>("graph");
  const selectedSessionId = signal<string | null>(null);

  const attachedSessionId = signal<string | null>(null);
  const activeAttachId = signal<string | null>(null);
  const writerLeaseHeld = signal(false);
  const attachStatus = signal<"idle" | "attaching" | "approval_hold" | "open" | "closed">("idle");
  const unreachableReason = signal<UnreachableReason>(null);
  const followLiveOutput = signal(true);
  const highlightedTreeSessionId = signal<string | null>(null);
  const terminalBuffer = signal<TerminalBuffer>(createEmptyTerminalBuffer(80, 24));
  const lastExternalCommand = signal<string | null>(null);
  const openedFingerprints = new Map<string, SessionIdentityFingerprint>();

  let stopAttachStream: (() => void) | null = null;
  let attachGeneration = 0;

  const deviceIds = () => {
    const seen = new Set<string>();
    for (const n of nodes()) seen.add(n.device_id);
    return [...seen].sort();
  };

  const radarGroups = () =>
    groupRadarSessions(nodes(), {
      deviceId: deviceFilter(),
      kernel: kernelFilter(),
    });

  const graphTree = () => buildSessionGraphTree(nodes(), edges());
  const parentTaskGroups = () => groupDelegatedWorkersByParent(nodes(), edges());

  const selectedSession = () => {
    const id = selectedSessionId();
    if (!id) return nodes()[0] ?? null;
    return nodes().find((n) => n.session_id === id) ?? nodes()[0] ?? null;
  };

  const selectedSessionEdges = () => {
    const sess = selectedSession();
    if (!sess) return [];
    return edges().filter((e) => e.edge_kind !== "communicates_with"
      && (e.from_node_id === sess.session_id || e.to_node_id === sess.session_id));
  };

  const sessionCommunications = (sessionId: string) => communications().get(sessionId) ?? [];

  async function refresh() {
    if (loading()) return;
    loading.set(true);
    error.set(null);
    try {
      const snap = await port.fetchGraphSnapshot();
      cursor.set(snap.cursor);
      nodes.set(snap.nodes);
      edges.set(snap.edges);
      communications.set(indexSessionCommunications(snap.nodes, snap.edges));
      pendingApprovals.set(snap.pending_approvals);
      if (!selectedSessionId() && snap.nodes.length > 0) {
        selectedSessionId.set(snap.nodes[0].session_id);
      }
    } catch (err) {
      error.set(err instanceof Error ? err.message : String(err));
    } finally {
      loading.set(false);
    }
  }

  async function actOnSession(req: SessionActInput) {
    error.set(null);
    actionMessage.set(null);
    try {
      await port.actOnSession(req);
      actionMessage.set(`${req.action} → ${req.session_id}`);
      await refresh();
      return true;
    } catch (err) {
      error.set(err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  function stopLocalAttachStream() {
    attachGeneration += 1;
    stopAttachStream?.();
    stopAttachStream = null;
  }

  function locateInTree(sessionId: string) {
    deviceFilter.set("all");
    kernelFilter.set("all");
    selectedSessionId.set(sessionId);
    highlightedTreeSessionId.set(sessionId);
    centerMode.set("graph");
  }

  function openWorkerReadOnly(sessionId: string, cols = 80, rows = 24) {
    attachTerminal(sessionId, true, cols, rows);
  }

  function attachTerminal(sessionId: string, readOnly = true, cols = 80, rows = 24) {
    stopLocalAttachStream();
    const gen = attachGeneration;
    const node = nodes().find((n) => n.session_id === sessionId);
    selectedSessionId.set(sessionId);
    centerMode.set("terminal");
    unreachableReason.set(null);
    error.set(null);

    // Step 5: Verify identity fingerprint `(session_id, native_id, created_at_ms)` on reopen/reconnect.
    if (node) {
      const prior = openedFingerprints.get(sessionId);
      if (prior && !verifySessionIdentityFingerprint(prior, node)) {
        attachStatus.set("closed");
        writerLeaseHeld.set(false);
        unreachableReason.set("terminal_unavailable");
        error.set("pane_identity_mismatch: underlying terminal was reused or replaced");
        return;
      }
      if (!prior) {
        openedFingerprints.set(sessionId, {
          session_id: node.session_id,
          native_id: node.native_id,
          created_at_ms: node.created_at_ms,
        });
      }
    }

    attachedSessionId.set(sessionId);
    attachStatus.set("attaching");
    writerLeaseHeld.set(false);
    terminalBuffer.set(createEmptyTerminalBuffer(cols, rows));

    stopAttachStream = port.attachPty(
      { session_id: sessionId, device_id: node?.device_id, read_only: readOnly, cols, rows },
      (ev) => {
        if (gen !== attachGeneration) return;
        if (ev.attach_id) activeAttachId.set(ev.attach_id);
        if (ev.event === "pty_approval_hold") {
          attachStatus.set("approval_hold");
        } else if (ev.event === "pty_opened") {
          attachStatus.set("open");
          unreachableReason.set(null);
          writerLeaseHeld.set(Boolean(ev.writer_lease_granted));
        } else if (ev.event === "pty_patch" && ev.patch) {
          terminalBuffer.set(applyDirtyRowPatch(terminalBuffer(), ev.patch));
        } else if (ev.event === "pty_closed") {
          attachStatus.set("closed");
          writerLeaseHeld.set(false);
          activeAttachId.set(null);
          const classified = classifyAttachErrorReason(ev.code, ev.reason);
          if (classified) {
            unreachableReason.set(classified);
            error.set(`${classified}: ${ev.reason ?? ev.code ?? "unavailable"}`);
          }
        }
      },
      (err) => {
        if (gen !== attachGeneration) return;
        if (err) {
          const classified = classifyAttachErrorReason(err.message, err.message);
          unreachableReason.set(classified);
          error.set(err.message);
        }
        writerLeaseHeld.set(false);
        activeAttachId.set(null);
        if (attachStatus() !== "closed") attachStatus.set("idle");
      },
    );
  }

  function acquireWriterLease(sessionId?: string) {
    const target = sessionId ?? selectedSession()?.session_id;
    if (!target) return;
    const buf = terminalBuffer();
    attachTerminal(target, false, buf.cols, buf.rows);
  }

  async function releaseWriterLease() {
    const target = attachedSessionId() ?? selectedSession()?.session_id;
    await detachTerminal();
    if (target) {
      const buf = terminalBuffer();
      attachTerminal(target, true, buf.cols, buf.rows);
    }
  }

  async function sendTerminalInput(text: string) {
    const id = activeAttachId();
    if (!id || !writerLeaseHeld() || !text) return false;
    try {
      await port.sendPtyInput(id, text);
      return true;
    } catch (err) {
      error.set(err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  async function resizeTerminal(cols: number, rows: number) {
    const id = activeAttachId();
    const safeCols = Math.max(20, Math.min(240, Math.floor(cols)));
    const safeRows = Math.max(6, Math.min(120, Math.floor(rows)));
    if (!id) return;
    try {
      await port.resizePty(id, safeCols, safeRows);
    } catch {
      // Ignore transient resize error while stream transitions.
    }
  }

  async function detachTerminal() {
    const id = activeAttachId();
    stopLocalAttachStream();
    writerLeaseHeld.set(false);
    activeAttachId.set(null);
    attachStatus.set("idle");
    if (id) {
      try {
        await port.detachPty(id);
      } catch {
        // Stream may already be closed by daemon.
      }
    }
  }

  function openSessionDeepLink(sessionId: string) {
    deviceFilter.set("all");
    kernelFilter.set("all");
    selectedSessionId.set(sessionId);
    centerMode.set("terminal");
    attachTerminal(sessionId, true);
    void refresh();
  }

  function openExternalTerminal(node?: SessionNodeRecord | null) {
    const target = node ?? selectedSession();
    if (!target) return null;
    const cmd = buildExternalAttachCommand(target);
    lastExternalCommand.set(cmd);
    port.openExternalTerminal?.(cmd);
    return cmd;
  }

  return {
    nodes,
    edges,
    pendingApprovals,
    cursor,
    loading,
    error,
    actionMessage,
    deviceFilter,
    kernelFilter,
    centerMode,
    selectedSessionId,
    attachedSessionId,
    activeAttachId,
    writerLeaseHeld,
    attachStatus,
    unreachableReason,
    followLiveOutput,
    highlightedTreeSessionId,
    terminalBuffer,
    lastExternalCommand,
    deviceIds,
    radarGroups,
    graphTree,
    parentTaskGroups,
    selectedSession,
    selectedSessionEdges,
    sessionCommunications,
    refresh,
    actOnSession,
    locateInTree,
    openWorkerReadOnly,
    attachTerminal,
    acquireWriterLease,
    releaseWriterLease,
    sendTerminalInput,
    resizeTerminal,
    detachTerminal,
    openSessionDeepLink,
    openExternalTerminal,
  };
}

export type WorkbenchStore = ReturnType<typeof createWorkbenchStore>;
