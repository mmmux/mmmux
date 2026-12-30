import { host, signal } from "nsh";
import { callBridge } from "./native";

export type NavTab = "computers" | "connect" | "guard" | "activity";
export type ToolProfile = "consumer6" | "pro18";
export type PlanTier = "free_starter" | "personal" | "pro";
export type ApprovalStatus = "pending" | "allowed_once" | "trusted_folder" | "denied";
export type ApprovalDecisionWire = "AllowOnce" | "TrustFolderSession" | "Deny";
export type KillSwitchState = "engaged" | "resumed" | "unknown";
export type P2pMeshState =
  | "relay_wss_active"
  | "parallel_direct_probe"
  | "direct_p2p_promoted"
  | "direct_p2_p_promoted"
  | "zero_drop_wss_failover";
export type TransportPathLabel = "LAN Direct" | "P2P UDP" | "Relay WSS";

export interface TransportPathInfo {
  label: TransportPathLabel;
  rttMs: number | null;
  rttText: string;
  tone: "done" | "working" | "blocked" | "neutral";
}

export interface ComputerEntry {
  id: string;
  name: string;
  routeLabel: string;
  online: boolean;
}

export interface AutomationRuleEntry {
  id: string;
  label: string;
  scope: string;
  remainingUses: number;
}

export interface ActivityEntry {
  id: string;
  route: string;
  sourceDevice: string;
  tool: string;
  status: string;
}

export interface PendingApproval {
  approvalId: string;
  deviceId?: string;
  tool: string;
  target: string;
  targetFolder?: string | null;
  holdSeconds: number;
  expiresAtUnix?: number;
  holdUntilUnix?: number;
  status: ApprovalStatus;
}

export interface JsonRpcError {
  code: number;
  message: string;
  data?: unknown;
}

export interface JsonRpcRequest<P = unknown> {
  jsonrpc: "2.0";
  id: number;
  method: string;
  params: P;
}

export interface JsonRpcResponse<R = unknown> {
  jsonrpc: "2.0";
  id: number;
  result?: R;
  error?: JsonRpcError;
}

export interface DaemonStatusResult {
  daemon_name: string;
  daemon_instance_id?: string;
  version: string;
  protocol_version: number;
  kill_switch_engaged: boolean;
  kill_switch_epoch?: string | number;
  full_access_enabled?: boolean;
  relay_rtt_ms?: number | null;
  active_p2p_state: P2pMeshState;
  p2p_rtt_ms: number | null;
  p2p_peer_class?: string | null;
  active_region?: string | null;
  pending_approvals_count: number;
  authorized_workspaces_count: number;
}

export interface IpcComputerStatus {
  device_id: string;
  name: string;
  os: string;
  online: boolean;
  route: "user_space_easy_tier" | "tailnet_direct" | "managed_cloud_relay" | "diy_cloudflare_edge";
  rtt_ms: number | null;
  authorized_folders: string[];
}

export interface IpcPendingApprovalRecord {
  approval_id: string;
  caller_principal: string;
  device_id: string;
  tool: string;
  target: string;
  target_folder?: string | null;
  hold_seconds: number;
  hold_until_unix?: number;
  expires_at_unix: number;
  status: string;
}

export interface TrayTask {
  task_id: string;
  device_id?: string;
  status: string;
  local_seq: number;
  target?: string;
  summary?: string;
}

export interface TraySnapshot {
  status: DaemonStatusResult;
  pending: IpcPendingApprovalRecord[];
  trusted_folders: string[];
  authorized_folders: string[];
  tasks: TrayTask[];
}

export interface CrossDeviceDispatchRequest {
  target_device_or_alias: string;
  client_request_id: string;
  is_mutating: boolean;
  required_dedupe_kind: string;
  method: string;
  payload: unknown;
}

export interface PoolDispatchResult {
  outcome:
    | { Delivered: { route: string; result: unknown } }
    | { NotDelivered: { route: string; reason: string } }
    | { PostSendUnknownFailClosed: { route: string; reason: string } };
  elapsed_us: number;
}

export interface WakeEventEntry {
  event_id: string;
  run_id: string;
  task_id: string;
  dispatch_id: string;
  pane_id: string;
  device_id: string;
  outcome: "accepted" | "blocked" | "exhausted";
  artifact_head_sha?: string | null;
  compact_summary: string;
  decision_gate?: string | null;
  created_at_ms: number;
  compact_receipt?: string;
}

export interface IpcMethodMap {
  "daemon.status": { params: Record<string, never>; result: DaemonStatusResult };
  "computers.list": { params: Record<string, never>; result: { computers: IpcComputerStatus[] } };
  "workspaces.add": {
    params: { path: string };
    result: { added: boolean; canonical_path: string; authorized_workspaces: string[] };
  };
  "workspaces.revoke": {
    params: { path: string };
    result: { revoked: boolean; canonical_path?: string; authorized_workspaces: string[] };
  };
  "tray.trust_folder": { params: { path: string }; result: { folder: string } };
  "guard.list_pending": {
    params: { now_unix?: number };
    result: { pending: IpcPendingApprovalRecord[] };
  };
  "guard.revoke_all_trust": {
    params: Record<string, never>;
    result: { folders: string[] };
  };
  "guard.submit_decision": {
    params: {
      approval_id: string;
      decision: ApprovalDecisionWire;
      now_unix?: number;
      trust_folder_path?: string;
      daemon_instance_id?: string;
    };
    result: {
      approval_id: string;
      decision: ApprovalDecisionWire;
      accepted: boolean;
      trusted_folder?: string | null;
      folder_trusted?: boolean;
      trust_error?: string | null;
    };
  };
  "guard.set_kill_switch": {
    params: { engaged: boolean; mutation_id?: string };
    result: {
      engaged: boolean;
      kill_switch_engaged?: boolean;
      daemon_instance_id?: string;
      kill_switch_epoch?: string | number;
      mutation_id?: string | null;
    };
  };
  "entitlement.status": {
    params: Record<string, never>;
    result: {
      jti: string;
      tenant_id: string;
      tier: PlanTier;
      max_devices: number;
      device_rank: number;
      capabilities: string[];
    };
  };
  "pool.dispatch": {
    params: CrossDeviceDispatchRequest;
    result: PoolDispatchResult;
  };
  "wake.publish": {
    params: WakeEventEntry;
    result: { accepted: boolean; deduped: boolean; event_id: string; compact_receipt: string };
  };
  "wake.list": {
    params: Record<string, never>;
    result: { events: WakeEventEntry[] };
  };
  "wake.ack": {
    params: { event_id: string; decision?: string };
    result: { ok: boolean; event_id: string; action_id: string; deduped: boolean };
  };
  "events.list": {
    params: { since_seq?: number; include_acked?: boolean };
    result: { latest_seq: number; events: Array<Record<string, unknown>> };
  };
  "events.ack": {
    params: { event_id: string };
    result: { acked: boolean; event_id: string };
  };
}

export type IpcMethod = keyof IpcMethodMap;

export interface IpcTransport {
  sendLine(ndjsonLine: string): Promise<string> | string;
}

function deriveTargetFolder(record: IpcPendingApprovalRecord): string | null {
  if (typeof record.target_folder === "string" && record.target_folder.trim().length > 0) {
    return record.target_folder.trim();
  }
  return null;
}

function toPending(record: IpcPendingApprovalRecord): PendingApproval {
  return {
    approvalId: record.approval_id, deviceId: record.device_id, tool: record.tool,
    target: record.target, targetFolder: deriveTargetFolder(record), holdSeconds: record.hold_seconds,
    expiresAtUnix: record.expires_at_unix, holdUntilUnix: record.hold_until_unix, status: "pending",
  };
}

export function formatP2pIndicator(state: P2pMeshState, rttMs?: number | null): string {
  switch (state) {
    case "relay_wss_active":
      return "RelayWssActive";
    case "parallel_direct_probe":
      return "Probing UDP...";
    case "direct_p2p_promoted":
    case "direct_p2_p_promoted":
      return rttMs != null ? `Direct P2P ${rttMs.toFixed(1)}ms` : "Direct P2P";
    case "zero_drop_wss_failover":
      return "Zero-Drop WSS Fallback";
  }
}

export function formatRttMs(rttMs?: number | null): string {
  if (typeof rttMs !== "number" || !Number.isFinite(rttMs) || rttMs < 0) {
    return "-- ms";
  }
  const formatted = rttMs < 10 && !Number.isInteger(rttMs) ? rttMs.toFixed(1) : String(Math.round(rttMs));
  return `${formatted}ms`;
}

export function classifyTransportPath(
  state: P2pMeshState | string,
  p2pRttMs?: number | null,
  relayRttMs?: number | null,
  peerClass?: string | null,
): TransportPathInfo {
  const validP2p = typeof p2pRttMs === "number" && Number.isFinite(p2pRttMs) && p2pRttMs >= 0 ? p2pRttMs : null;
  const validRelay = typeof relayRttMs === "number" && Number.isFinite(relayRttMs) && relayRttMs >= 0 ? relayRttMs : null;
  if (state === "direct_p2p_promoted" || state === "direct_p2_p_promoted") {
    const isLan =
      peerClass === "lan_private"
      || peerClass === "loopback"
      || (!peerClass && validP2p !== null && validP2p <= 5);
    const rttMs = validP2p ?? validRelay;
    return {
      label: isLan ? "LAN Direct" : "P2P UDP",
      rttMs,
      rttText: formatRttMs(rttMs),
      tone: "done",
    };
  }
  const rttMs = validRelay;
  const tone =
    state === "parallel_direct_probe"
      ? "working"
      : rttMs !== null && rttMs > 300
        ? "blocked"
        : "neutral";
  return {
    label: "Relay WSS",
    rttMs,
    rttText: formatRttMs(rttMs),
    tone,
  };
}

export class MmmuxIpcClient {
  private nextId = 0;
  private readonly transport: IpcTransport;

  constructor(transport: IpcTransport) {
    this.transport = transport;
  }

  encodeRequest<M extends IpcMethod>(method: M, params: IpcMethodMap[M]["params"]): string {
    this.nextId += 1;
    const req: JsonRpcRequest<IpcMethodMap[M]["params"]> = {
      jsonrpc: "2.0",
      id: this.nextId,
      method,
      params,
    };
    return JSON.stringify(req);
  }

  decodeResponse<M extends IpcMethod>(rawLine: string, expectedId: number): IpcMethodMap[M]["result"] {
    const parsed = JSON.parse(rawLine.trim()) as JsonRpcResponse<IpcMethodMap[M]["result"]>;
    if (parsed.id !== expectedId) {
      throw new Error(`IPC response id mismatch: expected ${expectedId}, got ${parsed.id}`);
    }
    if (parsed.error) {
      throw new Error(`IPC error ${parsed.error.code}: ${parsed.error.message}`);
    }
    return parsed.result as IpcMethodMap[M]["result"];
  }

  async call<M extends IpcMethod>(
    method: M,
    params: IpcMethodMap[M]["params"],
  ): Promise<IpcMethodMap[M]["result"]> {
    const line = this.encodeRequest(method, params);
    const reqId = this.nextId;
    const responseLine = await this.transport.sendLine(`${line}\n`);
    return this.decodeResponse<M>(responseLine, reqId);
  }
}

export function createInMemoryDaemonIpcTransport(): IpcTransport {
  const daemonInstanceId = "dinst_in_memory_1";
  let killSwitchEngaged = false;
  let killSwitchEpoch = 0;
  const p2pState: P2pMeshState = "direct_p2p_promoted";
  const p2pRttMs: number | null = 4.8;
  const workspaces = ["~/Projects/q4-report", "~/Documents/mmmux-demo"];
  const wakeEvents: WakeEventEntry[] = [];
  const ackedWakeIds = new Set<string>();
  const pending: IpcPendingApprovalRecord[] = [
    {
      approval_id: "apr_101",
      caller_principal: "claude-web",
      device_id: "dev_local",
      tool: "write_file",
      target: "~/Desktop/export-summary.md",
      target_folder: "~/Desktop",
      hold_seconds: 20,
      expires_at_unix: 1_900_000_300,
      status: "pending",
    },
  ];

  const computers: IpcComputerStatus[] = [
    {
      device_id: "dev_local",
      name: "MacBook-Pro (This Mac)",
      os: "macos",
      online: true,
      route: "user_space_easy_tier",
      rtt_ms: 5,
      authorized_folders: workspaces,
    },
    {
      device_id: "dev_gpu",
      name: "Ubuntu-GPU",
      os: "linux",
      online: true,
      route: "tailnet_direct",
      rtt_ms: 18,
      authorized_folders: ["~/ml-jobs"],
    },
  ];

  return {
    sendLine(ndjsonLine: string): string {
      const req = JSON.parse(ndjsonLine.trim()) as JsonRpcRequest<Record<string, unknown>>;
      const ok = (result: unknown) =>
        `${JSON.stringify({ jsonrpc: "2.0", id: req.id, result })}\n`;
      const err = (code: number, message: string) =>
        `${JSON.stringify({ jsonrpc: "2.0", id: req.id, error: { code, message } })}\n`;

      switch (req.method) {
        case "daemon.status":
          return ok({
            daemon_name: "mmmuxd",
            daemon_instance_id: daemonInstanceId,
            version: "2.0.0-alpha.1",
            protocol_version: 2,
            kill_switch_engaged: killSwitchEngaged,
            kill_switch_epoch: String(killSwitchEpoch),
            active_p2p_state: p2pState,
            p2p_rtt_ms: p2pRttMs,
            pending_approvals_count: pending.length,
            authorized_workspaces_count: workspaces.length,
          });
        case "computers.list":
          return ok({ computers });
        case "workspaces.add": {
          const path = String(req.params?.path ?? "").trim();
          if (!path || path.includes("..")) {
            return err(-32602, "invalid workspace path");
          }
          const added = !workspaces.includes(path);
          if (added) {
            workspaces.push(path);
          }
          return ok({ added, canonical_path: path, authorized_workspaces: [...workspaces] });
        }
        case "workspaces.revoke": {
          const path = String(req.params?.path ?? "").trim();
          const idx = workspaces.indexOf(path);
          const revoked = idx !== -1;
          if (revoked) workspaces.splice(idx, 1);
          return ok({ revoked, canonical_path: path, authorized_workspaces: [...workspaces] });
        }
        case "guard.list_pending":
          return ok({ pending: [...pending] });
        case "guard.revoke_all_trust":
          return ok({ folders: [] });
        case "guard.submit_decision": {
          const approvalId = String(req.params?.approval_id ?? "");
          const decision = req.params?.decision as ApprovalDecisionWire;
          const idx = pending.findIndex((p) => p.approval_id === approvalId);
          if (idx === -1) {
            return err(-32602, `unknown approval_id '${approvalId}'`);
          }
          const rec = pending[idx];
          pending.splice(idx, 1);
          if (decision === "TrustFolderSession") {
            const requestedFolder = typeof req.params?.trust_folder_path === "string"
              ? req.params.trust_folder_path.trim()
              : "";
            const trustedFolder = requestedFolder || deriveTargetFolder(rec);
            if (!trustedFolder) {
              return ok({
                approval_id: approvalId,
                decision,
                accepted: true,
                folder_trusted: false,
                trust_error: "missing trusted folder path",
              });
            }
            if (!workspaces.includes(trustedFolder)) {
              workspaces.push(trustedFolder);
            }
            return ok({
              approval_id: approvalId,
              decision,
              accepted: true,
              trusted_folder: trustedFolder,
              folder_trusted: true,
            });
          }
          return ok({ approval_id: approvalId, decision, accepted: true });
        }
        case "guard.set_kill_switch": {
          killSwitchEngaged = Boolean(req.params?.engaged);
          killSwitchEpoch += 1;
          return ok({
            engaged: killSwitchEngaged,
            kill_switch_engaged: killSwitchEngaged,
            daemon_instance_id: daemonInstanceId,
            kill_switch_epoch: String(killSwitchEpoch),
            mutation_id: (req.params?.mutation_id as string | undefined) ?? null,
          });
        }
        case "entitlement.status":
          return ok({
            jti: "ent_ipc_demo",
            tenant_id: "ten_1",
            tier: "pro",
            max_devices: 10,
            device_rank: 1,
            capabilities: ["read_fs", "write_fs", "exec_cmd", "dispatch_agent", "p2p_mesh"],
          });
        case "pool.dispatch": {
          if (killSwitchEngaged) {
            return err(-32010, "kill switch engaged: cross-device pool dispatch blocked");
          }
          const dispatchReq = req.params as unknown as CrossDeviceDispatchRequest;
          if (dispatchReq.client_request_id === "req_unknown_sent") {
            return ok({
              outcome: {
                PostSendUnknownFailClosed: {
                  route: "user_space_easy_tier",
                  reason: "mutating frame sent before socket drop",
                },
              },
              elapsed_us: 190,
            });
          }
          return ok({
            outcome: {
              Delivered: {
                route: "tailnet_direct",
                result: { ok: true, target: dispatchReq.target_device_or_alias },
              },
            },
            elapsed_us: 240,
          });
        }
        case "wake.publish": {
          const ev = req.params as unknown as WakeEventEntry;
          const dup = wakeEvents.some((x) => x.event_id === ev.event_id);
          const receipt = `[mmmux wake] event=${ev.event_id} run=${ev.run_id} task=${ev.task_id} pane=${ev.pane_id} outcome=${ev.outcome} | ${ev.compact_summary}`;
          if (!dup) wakeEvents.push({ ...ev, compact_receipt: receipt });
          return ok({ accepted: true, deduped: dup, event_id: ev.event_id, compact_receipt: receipt });
        }
        case "wake.list":
          return ok({ events: wakeEvents.filter((ev) => !ackedWakeIds.has(ev.event_id)) });
        case "wake.ack": {
          const eid = String(req.params?.event_id ?? "");
          const first = !ackedWakeIds.has(eid);
          ackedWakeIds.add(eid);
          return ok({ ok: true, event_id: eid, action_id: `tray_ack_${eid}`, deduped: !first });
        }
        case "events.list":
          return ok({ latest_seq: 0, events: [] });
        case "events.ack":
          return ok({ acked: true, event_id: String(req.params?.event_id ?? "") });
        default:
          return err(-32601, `unknown method '${req.method}'`);
      }
    },
  };
}

export function createUnavailableDaemonTransport(
  reason = "mmmuxd.sock unavailable",
): IpcTransport {
  return {
    sendLine(_ndjsonLine: string) {
      throw new Error(reason);
    },
  };
}

export function resolveDefaultDaemonTransport(): IpcTransport {
  const g = globalThis as unknown as {
    __MMMUX_IPC_BRIDGE__?: IpcTransport;
    __MMMUX_TEST_IN_MEMORY_IPC__?: boolean;
  };
  if (g.__MMMUX_IPC_BRIDGE__ && typeof g.__MMMUX_IPC_BRIDGE__.sendLine === "function") {
    return g.__MMMUX_IPC_BRIDGE__;
  }
  if (g.__MMMUX_TEST_IN_MEMORY_IPC__ === true) {
    return createInMemoryDaemonIpcTransport();
  }
  return {
    async sendLine(ndjsonLine: string) {
      try {
        const reply = await host.call("mmmux_ipc_send_line", ndjsonLine);
        return String(reply);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        const code = (err as { code?: string } | null | undefined)?.code ?? "";
        if (
          code === "ERR_FEATURE_UNAVAILABLE_ON_PLATFORM"
          || code === "ERR_FEATURE_UNAVAILABLE"
          || msg.includes("ERR_FEATURE_UNAVAILABLE")
          || msg.includes("mmmux_ipc_send_line")
          || msg.includes("not handled")
        ) {
          try {
            return JSON.stringify(await callBridge("ipc", ndjsonLine));
          } catch (nativeError) {
            const reason = nativeError instanceof Error ? nativeError.message : "";
            if (reason === "daemon_unreachable") throw nativeError;
            throw new Error("mmmuxd.sock bridge not attached");
          }
        }
        throw err;
      }
    },
  };
}

export interface TrayInitialFixtures {
  computers?: ComputerEntry[];
  authorizedFolders?: string[];
  automationRules?: AutomationRuleEntry[];
  activities?: ActivityEntry[];
}

export function createTrayStore(
  transport?: IpcTransport,
  initialFixtures?: TrayInitialFixtures,
) {
  const ipcClient = new MmmuxIpcClient(transport ?? resolveDefaultDaemonTransport());
  const activeTab = signal<NavTab>("computers");
  const killSwitchState = signal<KillSwitchState>("unknown");
  const killSwitchEngaged = signal<boolean>(false);
  const killSwitchBusy = signal<boolean>(false);
  const killSwitchMutationError = signal<string | null>(null);
  const approvalBusy = signal<boolean>(false);
  const planTier = signal<PlanTier>("free_starter");
  const toolProfile = signal<ToolProfile>("consumer6");
  const copiedMcpEndpoint = signal<boolean>(false);
  const fullAccessEnabled = signal<boolean>(false);
  const relayRttMs = signal<number | null>(null);

  let latestIssuedSeq = 0;
  let lastKillSwitchSettledSeq = 0;
  let instanceAdoptedAtReqSeq = 0;
  let lastApprovalSeq = 0;
  let lastSyncStateSeq = 0;
  let mutationCounter = 0;
  let protocolVersioned = false;
  let activeDaemonInstanceId: string | null = null;
  const retiredInstances = new Set<string>();
  let lastAppliedEpoch: bigint = -1n;
  let lastAppliedEngaged: boolean | null = null;
  let pendingUnconfirmedMutationSeq: number | null = null;
  let mutationQueue: Promise<boolean> = Promise.resolve(true);

  const issueSeq = () => {
    latestIssuedSeq += 1;
    return latestIssuedSeq;
  };

  const parseStrictU64Epoch = (raw: unknown): bigint | null => {
    if (
      typeof raw !== "string"
      || raw.length === 0
      || raw.length > 20
      || !/^(?:0|[1-9][0-9]*)$/.test(raw)
    ) {
      return null;
    }
    const parsed = BigInt(raw);
    if (parsed < 0n || parsed > 0xffff_ffff_ffff_ffffn) {
      return null;
    }
    return parsed;
  };

  const normalizeInstanceId = (raw: unknown): string | null => {
    if (typeof raw !== "string") return null;
    const trimmed = raw.trim();
    return trimmed.length > 0 ? trimmed : null;
  };

  const applyConfirmedKillSwitch = (engaged: boolean) => {
    killSwitchState.set(engaged ? "engaged" : "resumed");
    killSwitchEngaged.set(engaged);
  };

  const setSyncOk = (seq: number, method: string) => {
    if (seq >= lastSyncStateSeq && seq >= instanceAdoptedAtReqSeq) {
      lastSyncStateSeq = Math.max(lastSyncStateSeq, seq);
      ipcSyncState.set("synced");
      ipcErrorMessage.set(null);
      ipcLastMethod.set(method);
    }
  };

  const setSyncErr = (seq: number, message: string) => {
    if (seq >= lastSyncStateSeq && seq >= instanceAdoptedAtReqSeq) {
      lastSyncStateSeq = seq;
      ipcSyncState.set("error");
      ipcErrorMessage.set(message);
    }
  };

  const setSyncDegraded = (seq: number, message: string) => {
    if (seq >= lastSyncStateSeq && seq >= instanceAdoptedAtReqSeq) {
      lastSyncStateSeq = seq;
      ipcSyncState.set("degraded");
      ipcErrorMessage.set(message);
    }
  };

  type KillSwitchReducerInput =
    | {
        kind: "ok";
        seq: number;
        source: "mutation" | "sync";
        rawInstanceId: unknown;
        rawEpoch: unknown;
        rawEngaged: unknown;
      }
    | {
        kind: "error";
        seq: number;
        source: "mutation" | "sync";
        message: string;
        rawInstanceId?: unknown;
      };

  type KillSwitchReducerResult = {
    accepted: boolean;
    epochAdvanced?: boolean;
    reason?: string;
  };

  const reduceKillSwitchResponse = (
    input: KillSwitchReducerInput,
  ): KillSwitchReducerResult => {
    const seq = input.seq;
    const instanceId = normalizeInstanceId(input.rawInstanceId);

    if (instanceId !== null && retiredInstances.has(instanceId)) {
      return { accepted: false, reason: "retired_instance" };
    }

    if (input.kind === "error") {
      if (seq < instanceAdoptedAtReqSeq) {
        return { accepted: false, reason: "pre_adoption_seq" };
      }
      if (input.source === "mutation") {
        pendingUnconfirmedMutationSeq = Math.max(
          pendingUnconfirmedMutationSeq ?? 0,
          seq,
        );
        if (seq === latestIssuedSeq || seq > lastKillSwitchSettledSeq) {
          lastKillSwitchSettledSeq = Math.max(lastKillSwitchSettledSeq, seq);
          killSwitchState.set("unknown");
          killSwitchEngaged.set(false);
          setSyncErr(seq, input.message);
        }
        return { accepted: false, reason: "mutation_error" };
      }
      if (seq === latestIssuedSeq && seq > lastKillSwitchSettledSeq) {
        lastKillSwitchSettledSeq = seq;
        killSwitchState.set("unknown");
        killSwitchEngaged.set(false);
        setSyncErr(seq, input.message);
      }
      return { accepted: false, reason: "sync_error" };
    }

    if (input.rawInstanceId !== undefined || input.rawEpoch !== undefined) {
      protocolVersioned = true;
    }

    const engagedValid = typeof input.rawEngaged === "boolean";
    const engaged = input.rawEngaged as boolean;

    if (protocolVersioned) {
      const epoch = parseStrictU64Epoch(input.rawEpoch);
      if (instanceId === null || !engagedValid || epoch === null) {
        if (
          seq >= instanceAdoptedAtReqSeq
          && seq === latestIssuedSeq
          && seq > lastKillSwitchSettledSeq
        ) {
          lastKillSwitchSettledSeq = seq;
          killSwitchState.set("unknown");
          killSwitchEngaged.set(false);
          setSyncErr(seq, "malformed versioned kill_switch payload");
        }
        return { accepted: false, reason: "malformed_versioned_payload" };
      }

      if (activeDaemonInstanceId === null || instanceId !== activeDaemonInstanceId) {
        // Switching to a newly observed instance requires the latest reqSeq.
        if (
          seq < instanceAdoptedAtReqSeq
          || seq !== latestIssuedSeq
          || seq <= lastKillSwitchSettledSeq
        ) {
          return { accepted: false, reason: "stale_instance_switch" };
        }
        if (activeDaemonInstanceId !== null) {
          retiredInstances.add(activeDaemonInstanceId);
        }
        activeDaemonInstanceId = instanceId;
        instanceAdoptedAtReqSeq = seq;
        lastAppliedEpoch = epoch;
        lastAppliedEngaged = engaged;
        pendingUnconfirmedMutationSeq = null;
        lastKillSwitchSettledSeq = seq;
        applyConfirmedKillSwitch(engaged);
        return { accepted: true };
      }

      // Already-active instance: merge monotonically by committed u64 epoch even
      // if an earlier-issued mutation receipt (seq < instanceAdoptedAtReqSeq)
      // commits a strictly newer epoch (A1 P0 fix).
      if (
        pendingUnconfirmedMutationSeq !== null
        && input.source === "sync"
        && seq <= pendingUnconfirmedMutationSeq
      ) {
        return { accepted: false, reason: "stale_pre_mutation_sync" };
      }

      if (epoch < lastAppliedEpoch) {
        return { accepted: false, reason: "stale_epoch" };
      }

      if (epoch > lastAppliedEpoch) {
        lastAppliedEpoch = epoch;
        lastAppliedEngaged = engaged;
        pendingUnconfirmedMutationSeq = null;
        lastKillSwitchSettledSeq = Math.max(lastKillSwitchSettledSeq, seq);
        applyConfirmedKillSwitch(engaged);
        return { accepted: true, epochAdvanced: true };
      }

      // Same active instance & equal epoch
      if (lastAppliedEngaged !== null && engaged !== lastAppliedEngaged) {
        if (
          seq >= instanceAdoptedAtReqSeq
          && (seq === latestIssuedSeq || seq > lastKillSwitchSettledSeq)
        ) {
          lastKillSwitchSettledSeq = Math.max(lastKillSwitchSettledSeq, seq);
          killSwitchState.set("unknown");
          killSwitchEngaged.set(false);
          setSyncErr(seq, "conflicting kill_switch_engaged for same epoch");
        }
        return { accepted: false, reason: "conflicting_same_epoch_boolean" };
      }

      if (seq < instanceAdoptedAtReqSeq) {
        return { accepted: false, reason: "pre_adoption_seq" };
      }
      if (seq !== latestIssuedSeq && seq <= lastKillSwitchSettledSeq) {
        return { accepted: false, reason: "stale_seq" };
      }
      pendingUnconfirmedMutationSeq = null;
      lastKillSwitchSettledSeq = Math.max(lastKillSwitchSettledSeq, seq);
      if (killSwitchState() === "unknown" || lastAppliedEngaged === null) {
        lastAppliedEngaged = engaged;
        applyConfirmedKillSwitch(engaged);
      }
      return { accepted: true };
    }

    // Legacy unversioned protocol (never entered once protocolVersioned is true)
    if (seq < instanceAdoptedAtReqSeq) {
      return { accepted: false, reason: "pre_adoption_seq" };
    }
    if (!engagedValid) {
      if (seq === latestIssuedSeq && seq > lastKillSwitchSettledSeq) {
        lastKillSwitchSettledSeq = seq;
        killSwitchState.set("unknown");
        killSwitchEngaged.set(false);
        setSyncErr(seq, "daemon.status missing boolean kill_switch_engaged");
      }
      return { accepted: false, reason: "malformed_legacy_payload" };
    }
    if (
      pendingUnconfirmedMutationSeq !== null
      && input.source === "sync"
      && seq <= pendingUnconfirmedMutationSeq
    ) {
      return { accepted: false, reason: "stale_pre_mutation_sync" };
    }
    if (seq !== latestIssuedSeq || seq <= lastKillSwitchSettledSeq) {
      return { accepted: false, reason: "stale_legacy_seq" };
    }
    pendingUnconfirmedMutationSeq = null;
    lastKillSwitchSettledSeq = seq;
    lastAppliedEngaged = engaged;
    applyConfirmedKillSwitch(engaged);
    return { accepted: true };
  };

  const ipcSyncState = signal<"idle" | "synced" | "degraded" | "error">("idle");
  const ipcErrorMessage = signal<string | null>(null);
  const ipcLastMethod = signal<string>("none");
  const p2pMeshState = signal<P2pMeshState>("relay_wss_active");
  const p2pRttMs = signal<number | null>(null);
  const p2pPeerClass = signal<string | null>(null);
  const activeRegion = signal<string | null>(null);
  const p2pHistory = signal<P2pMeshState[]>(["relay_wss_active"]);

  const computers = signal<ComputerEntry[]>(initialFixtures?.computers ?? []);

  const authorizedFolders = signal<string[]>(initialFixtures?.authorizedFolders ?? []);

  const pendingApproval = signal<PendingApproval | null>(null);
  const approvalQueue = signal<PendingApproval[]>([]);
  const recentApprovals = signal<PendingApproval[]>([]);
  const trustedFolders = signal<string[]>([]);
  const trayTasks = signal<TrayTask[]>([]);
  let trayInstance: string | undefined;

  function applyApprovals(records: IpcPendingApprovalRecord[], seq: number) {
    if (seq < lastApprovalSeq) return;
    const settled = new Set(recentApprovals().map((item) => item.approvalId));
    const next = records.filter((item) => !settled.has(item.approval_id)).map(toPending);
    approvalQueue.set(next);
    pendingApproval.set(next[0] ?? null);
    lastApprovalSeq = seq;
  }

  const automationRules = signal<AutomationRuleEntry[]>(
    initialFixtures?.automationRules ?? [],
  );

  const activities = signal<ActivityEntry[]>(initialFixtures?.activities ?? []);
  const wakeEvents = signal<WakeEventEntry[]>([]);
  const lastCopiedWakeReceipt = signal<string | null>(null);

  return {
    ipcClient,
    activeTab,
    killSwitchState,
    killSwitchEngaged,
    killSwitchBusy,
    killSwitchMutationError,
    approvalBusy,
    planTier,
    toolProfile,
    copiedMcpEndpoint,
    ipcSyncState,
    ipcErrorMessage,
    ipcLastMethod,
    p2pMeshState,
    p2pRttMs,
    activeRegion,
    p2pHistory,
    computers,
    authorizedFolders,
    pendingApproval,
    approvalQueue,
    recentApprovals,
    trustedFolders,
    trayTasks,
    automationRules,
    activities,
    wakeEvents,
    lastCopiedWakeReceipt,
    p2pIndicator() {
      return formatP2pIndicator(p2pMeshState(), p2pRttMs());
    },
    transportPath() {
      return classifyTransportPath(p2pMeshState(), p2pRttMs(), relayRttMs(), p2pPeerClass());
    },
    startUdpProbe() {
      p2pMeshState.set("parallel_direct_probe");
      p2pRttMs.set(null);
      p2pHistory.update((h) => [...h, "parallel_direct_probe"]);
    },
    promoteDirectP2p(rttMs = 4.8) {
      p2pMeshState.set("direct_p2p_promoted");
      p2pRttMs.set(rttMs);
      p2pHistory.update((h) => [...h, "direct_p2p_promoted"]);
    },
    triggerZeroDropFailover() {
      p2pMeshState.set("zero_drop_wss_failover");
      p2pRttMs.set(null);
      p2pHistory.update((h) => [...h, "zero_drop_wss_failover"]);
    },
    settleRelayWss() {
      p2pMeshState.set("relay_wss_active");
      p2pRttMs.set(null);
      p2pHistory.update((h) => [...h, "relay_wss_active"]);
    },
    async syncFromDaemon() {
      const syncSeq = issueSeq();
      let status: DaemonStatusResult;
      try {
        status = await ipcClient.call("daemon.status", {});
      } catch (err) {
        reduceKillSwitchResponse({
          kind: "error",
          seq: syncSeq,
          source: "sync",
          message: err instanceof Error ? err.message : String(err),
        });
        return;
      }

      const ksRes = reduceKillSwitchResponse({
        kind: "ok",
        seq: syncSeq,
        source: "sync",
        rawInstanceId: status?.daemon_instance_id,
        rawEpoch: status?.kill_switch_epoch,
        rawEngaged: status?.kill_switch_engaged,
      });
      if (!ksRes.accepted) {
        return;
      }
      if (syncSeq === latestIssuedSeq && syncSeq >= instanceAdoptedAtReqSeq) {
        p2pMeshState.set(status.active_p2p_state);
        p2pRttMs.set(status.p2p_rtt_ms);
        p2pPeerClass.set(typeof status.p2p_peer_class === "string" ? status.p2p_peer_class : null);
        relayRttMs.set(typeof status.relay_rtt_ms === "number" ? status.relay_rtt_ms : null);
        activeRegion.set(status.active_region ?? null);
      }

      try {
        const list = await ipcClient.call("computers.list", {});
        const pendingRes = await ipcClient.call("guard.list_pending", {});
        const ent = await ipcClient.call("entitlement.status", {});
        if (syncSeq !== latestIssuedSeq || syncSeq < instanceAdoptedAtReqSeq) {
          return;
        }
        computers.set(
          list.computers.map((c) => ({
            id: c.device_id,
            name: c.name,
            routeLabel: c.rtt_ms != null ? `${c.route} ${c.rtt_ms}ms` : c.route,
            online: c.online,
          })),
        );
        applyApprovals(pendingRes.pending, syncSeq);
        planTier.set(ent.tier);
        setSyncOk(
          syncSeq,
          "daemon.status + computers.list + guard.list_pending + entitlement.status",
        );
      } catch (err) {
        setSyncDegraded(syncSeq, err instanceof Error ? err.message : String(err));
      }
    },
    applyTraySnapshot(snapshot: TraySnapshot) {
      const seq = issueSeq();
      const status = snapshot.status;
      const result = reduceKillSwitchResponse({
        kind: "ok", seq, source: "sync", rawInstanceId: status.daemon_instance_id,
        rawEpoch: status.kill_switch_epoch, rawEngaged: status.kill_switch_engaged,
      });
      if (!result.accepted) return;
      if (trayInstance !== status.daemon_instance_id) {
        trayInstance = status.daemon_instance_id;
        recentApprovals.set([]);
      }
      applyApprovals(snapshot.pending, seq);
      authorizedFolders.set(snapshot.authorized_folders);
      trustedFolders.set(snapshot.trusted_folders);
      trayTasks.set(snapshot.tasks);
      p2pMeshState.set(status.active_p2p_state);
      p2pRttMs.set(status.p2p_rtt_ms);
      p2pPeerClass.set(typeof status.p2p_peer_class === "string" ? status.p2p_peer_class : null);
      activeRegion.set(status.active_region ?? null);
      fullAccessEnabled.set(Boolean(status.full_access_enabled) && !status.kill_switch_engaged);
      relayRttMs.set(typeof status.relay_rtt_ms === "number" ? status.relay_rtt_ms : null);
      setSyncOk(seq, "tray.subscribe");
    },
    trayDisconnected() {
      approvalQueue.set([]);
      pendingApproval.set(null);
      trayTasks.set([]);
      trustedFolders.set([]);
      killSwitchState.set("unknown");
      setSyncErr(issueSeq(), "Local service disconnected");
    },
    async revokeAllTrust() {
      try {
        const receipt = await ipcClient.call("guard.revoke_all_trust", {});
        trustedFolders.set(receipt.folders);
      } catch (error) {
        setSyncErr(issueSeq(), String(error));
      }
    },
    async addFolderViaIpc(path: string, sessionTrust: boolean) {
      if (sessionTrust) {
        await ipcClient.call("tray.trust_folder", { path });
        ipcLastMethod.set("tray.trust_folder");
        return;
      }
      const res = await ipcClient.call("workspaces.add", { path });
      authorizedFolders.set(res.authorized_workspaces);
      ipcLastMethod.set("workspaces.add");
    },
    async removeFolderViaIpc(path: string) {
      const res = await ipcClient.call("workspaces.revoke", { path });
      authorizedFolders.set(res.authorized_workspaces);
      ipcLastMethod.set("workspaces.revoke");
    },
    async setKillSwitchViaIpc(engaged: boolean) {
      const reqSeq = issueSeq();
      mutationCounter += 1;
      const mutationId = `ks_mut_${mutationCounter}`;
      const runMutation = async (): Promise<boolean> => {
        killSwitchBusy.set(true);
        try {
          const res = await ipcClient.call("guard.set_kill_switch", {
            engaged,
            mutation_id: mutationId,
          });
          if (typeof res?.engaged !== "boolean" || res.engaged !== engaged) {
            throw new Error(
              `kill switch receipt mismatch: expected engaged=${engaged}, got ${String(res?.engaged)}`,
            );
          }
          const ksRes = reduceKillSwitchResponse({
            kind: "ok",
            seq: reqSeq,
            source: "mutation",
            rawInstanceId: res.daemon_instance_id,
            rawEpoch: res.kill_switch_epoch,
            rawEngaged: res.engaged,
          });
          if (
            ksRes.accepted
            && (reqSeq >= instanceAdoptedAtReqSeq || ksRes.epochAdvanced === true)
            && (reqSeq === latestIssuedSeq || ksRes.epochAdvanced === true)
          ) {
            killSwitchMutationError.set(null);
            ipcLastMethod.set("guard.set_kill_switch");
            setSyncOk(reqSeq, "guard.set_kill_switch");
            return true;
          }
          // Mutation receipt could not be applied (retired/stale/conflicting):
          // route through reducer and trigger immediate readback rather than clobbering.
          const rejectMsg = `kill switch mutation receipt not applied (${ksRes.reason ?? "rejected"})`;
          killSwitchMutationError.set(rejectMsg);
          reduceKillSwitchResponse({
            kind: "error",
            seq: reqSeq,
            source: "mutation",
            message: rejectMsg,
          });
          const readbackSeq = issueSeq();
          try {
            const live = await ipcClient.call("daemon.status", {});
            reduceKillSwitchResponse({
              kind: "ok",
              seq: readbackSeq,
              source: "sync",
              rawInstanceId: live?.daemon_instance_id,
              rawEpoch: live?.kill_switch_epoch,
              rawEngaged: live?.kill_switch_engaged,
            });
          } catch (readbackErr) {
            reduceKillSwitchResponse({
              kind: "error",
              seq: readbackSeq,
              source: "sync",
              message:
                readbackErr instanceof Error ? readbackErr.message : String(readbackErr),
            });
          }
          return false;
        } catch (err) {
          const errMsg = err instanceof Error ? err.message : String(err);
          killSwitchMutationError.set(errMsg);
          reduceKillSwitchResponse({
            kind: "error",
            seq: reqSeq,
            source: "mutation",
            message: errMsg,
          });
          const readbackSeq = issueSeq();
          try {
            const live = await ipcClient.call("daemon.status", {});
            reduceKillSwitchResponse({
              kind: "ok",
              seq: readbackSeq,
              source: "sync",
              rawInstanceId: live?.daemon_instance_id,
              rawEpoch: live?.kill_switch_epoch,
              rawEngaged: live?.kill_switch_engaged,
            });
          } catch (readbackErr) {
            reduceKillSwitchResponse({
              kind: "error",
              seq: readbackSeq,
              source: "sync",
              message:
                readbackErr instanceof Error ? readbackErr.message : String(readbackErr),
            });
          }
          return false;
        } finally {
          killSwitchBusy.set(false);
        }
      };
      const chained = mutationQueue.then(runMutation, runMutation);
      mutationQueue = chained;
      return chained;
    },
    async submitDecisionViaIpc(decision: ApprovalDecisionWire, expectedApprovalId?: string) {
      if (approvalBusy()) return false;
      const apr = approvalQueue().find((item) => item.approvalId === expectedApprovalId) ?? pendingApproval();
      const targetId = expectedApprovalId ?? apr?.approvalId;
      if (!targetId) return false;
      if (trayInstance && apr?.approvalId !== targetId) return false;
      let shouldRefresh = false;
      let decisionError: string | null = null;
      try {
        approvalBusy.set(true);
        const reqSeq = issueSeq();
        const trustFolderPath = decision === "TrustFolderSession" && apr && apr.approvalId === targetId
          ? (apr.targetFolder ?? undefined)
          : undefined;
        const res = await ipcClient.call("guard.submit_decision", {
          approval_id: targetId,
          decision,
          ...(trayInstance ? { daemon_instance_id: trayInstance } : {}),
          ...(trustFolderPath ? { trust_folder_path: trustFolderPath } : {}),
        });
        if (
          res?.accepted !== true
          || res.approval_id !== targetId
          || res.decision !== decision
        ) {
          shouldRefresh = true;
          decisionError = `approval '${targetId}' receipt mismatch or rejected by mmmuxd`;
          ipcSyncState.set("error");
          ipcErrorMessage.set(decisionError);
          return false;
        }
        let confirmedFolder: string | null = null;
        if (decision === "TrustFolderSession") {
          const rawConfirmed = typeof res.trusted_folder === "string"
            ? res.trusted_folder.trim()
            : "";
          const hasTrustError = typeof res.trust_error === "string" && res.trust_error.trim().length > 0;
          if (!rawConfirmed || res.folder_trusted === false || hasTrustError) {
            shouldRefresh = true;
            decisionError = hasTrustError
              ? `TrustFolderSession failed for '${targetId}': ${res.trust_error}`
              : `TrustFolderSession for '${targetId}' did not return confirmed trusted_folder`;
            ipcSyncState.set("error");
            ipcErrorMessage.set(decisionError);
            return false;
          }
          if (trustFolderPath && rawConfirmed !== trustFolderPath) {
            shouldRefresh = true;
            decisionError = `TrustFolderSession trusted_folder mismatch for '${targetId}': expected '${trustFolderPath}', got '${rawConfirmed}'`;
            ipcSyncState.set("error");
            ipcErrorMessage.set(decisionError);
            return false;
          }
          confirmedFolder = rawConfirmed;
        }
        lastApprovalSeq = Math.max(lastApprovalSeq, reqSeq);
        const mapped: ApprovalStatus =
          decision === "AllowOnce"
            ? "allowed_once"
            : decision === "TrustFolderSession"
              ? "trusted_folder"
              : "denied";
        pendingApproval.update((cur) =>
          cur && cur.approvalId === targetId
            ? {
                ...cur,
                status: mapped,
                ...(confirmedFolder ? { targetFolder: confirmedFolder } : {}),
              }
            : cur,
        );
        if (apr?.approvalId === targetId) {
          recentApprovals.update((rows) => [{ ...apr, status: mapped }, ...rows.filter((r) => r.approvalId !== targetId)].slice(0, 32));
          approvalQueue.update((rows) => rows.filter((r) => r.approvalId !== targetId));
        }
        if (confirmedFolder && !trustedFolders().includes(confirmedFolder)) {
          trustedFolders.update((list) => [...list, confirmedFolder]);
          // Older embedded IPC bridges report their legacy authorization here.
          if (!trayInstance && !authorizedFolders().includes(confirmedFolder)) authorizedFolders.update((list) => [...list, confirmedFolder]);
        }
        ipcSyncState.set("synced");
        ipcErrorMessage.set(null);
        ipcLastMethod.set("guard.submit_decision");
        return true;
      } catch (err) {
        shouldRefresh = true;
        decisionError = err instanceof Error ? err.message : String(err);
        ipcSyncState.set("error");
        ipcErrorMessage.set(decisionError);
        return false;
      } finally {
        approvalBusy.set(false);
        if (shouldRefresh) {
          await this.syncFromDaemon();
          if (decisionError) {
            ipcSyncState.set("error");
            ipcErrorMessage.set(decisionError);
          }
        }
      }
    },
    addDemoFolder() {
      const next = "~/Projects/new-workspace";
      if (!authorizedFolders().includes(next)) {
        authorizedFolders.update((list) => [...list, next]);
      }
    },
    toggleKillSwitch() {
      killSwitchEngaged.update((v) => !v);
    },
    upgradePlan(tier: PlanTier) {
      planTier.set(tier);
    },
    resolveApproval(status: ApprovalStatus) {
      pendingApproval.update((cur) => (cur ? { ...cur, status } : cur));
    },
    resetApproval() {
      pendingApproval.update((cur) => (cur ? { ...cur, status: "pending" } : cur));
    },
    async syncWakeEvents() {
      try {
        const res = await ipcClient.call("wake.list", {});
        wakeEvents.set(res.events ?? []);
      } catch (_) {
        // Keep existing wake list untouched if daemon does not implement wake.list yet.
      }
    },
    async resolveBlockedWakeInTray(eventId: string, decision: ApprovalDecisionWire) {
      await ipcClient.call("wake.ack", { event_id: eventId, decision });
      wakeEvents.update((list) => list.filter((ev) => ev.event_id !== eventId));
      ipcLastMethod.set("wake.ack");
    },
    async copyCompactWakeReceipt(eventId: string) {
      const target = wakeEvents().find((ev) => ev.event_id === eventId);
      if (!target) return null;
      const line = target.compact_receipt
        ?? `[mmmux wake] event=${target.event_id} run=${target.run_id} task=${target.task_id} pane=${target.pane_id} outcome=${target.outcome} | ${target.compact_summary}`;
      lastCopiedWakeReceipt.set(line);
      await ipcClient.call("wake.ack", { event_id: eventId, decision: "copied" });
      return line;
    },
    async syncTaskEvents(sinceSeq = 0) {
      const res = await ipcClient.call("events.list", { since_seq: sinceSeq });
      return res;
    },
    async ackTaskEvent(eventId: string) {
      const res = await ipcClient.call("events.ack", { event_id: eventId });
      ipcLastMethod.set("events.ack");
      return res;
    },
    fullAccessEnabled,
    relayRttMs,
  };
}
