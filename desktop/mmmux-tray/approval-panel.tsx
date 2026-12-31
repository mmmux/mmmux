import { Animated, Text, View, createAnimatedValue, createMotion, effect, reduceMotion, signal } from "nsh";
import { translate, type Language } from "./i18n";
import type { ApprovalDecisionWire, PendingApproval, TrayTask } from "./state";
import { approvalAmber, motionTokens, neutralTokens } from "./ui/tokens";

export { approvalAmber, motionTokens };

export function locateApproval(url: string): string | null {
  return /^mmmux:\/\/guard\?approval_id=(apr_[1-9][0-9]{0,19})$/.exec(url)?.[1] ?? null;
}

export function approvalCountdown(row: PendingApproval, nowUnix: number) {
  const expiry = row.expiresAtUnix ?? 0;
  const hold = row.holdUntilUnix ?? 0;
  const live = nowUnix < hold;
  return { live, seconds: Math.max(0, Math.ceil((live ? hold : expiry) - nowUnix)) };
}

export function queueGroups(tasks: TrayTask[]) {
  const latest = new Map<string, TrayTask>();
  for (const event of tasks) {
    const key = (event.device_id ?? "") + ":" + event.task_id;
    if ((latest.get(key)?.local_seq ?? -1) <= event.local_seq) latest.set(key, event);
  }
  const rows = [...latest.values()].sort((a, b) => b.local_seq - a.local_seq);
  return {
    waiting: rows.filter(row => row.status === "blocked"),
    working: rows.filter(row => row.status === "working"),
    done: rows.filter(row => row.status === "done" || row.status === "failed"),
  };
}

export function createNoticeRouter(effects: {
  show(id: string, title: string, body: string): void;
  close(id: string): void;
  badge(count: number): void;
}) {
  let approvals = new Set<string>();
  const sent = new Set<string>();
  const machines = new Set<string>();
  const folders = new Set<string>();
  let lastCount = -1;
  const toggle = (set: Set<string>, id: string) => { if (set.has(id)) set.delete(id); else set.add(id); };
  return {
    muteMachine: (id: string) => toggle(machines, id),
    muteFolder: (path: string) => toggle(folders, path),
    machineMuted: (id: string) => machines.has(id),
    folderMuted: (path: string) => folders.has(path),
    update(pending: PendingApproval[], done: TrayTask[], machine: (id?: string) => string) {
      const next = new Set(pending.map(item => item.approvalId));
      for (const id of approvals) if (!next.has(id)) effects.close(id);
      for (const item of pending) if (!approvals.has(item.approvalId)) {
        effects.show(item.approvalId, "mmmux needs approval", "Open Guard on " + machine(item.deviceId) + ".");
      }
      approvals = next;
      if (lastCount !== next.size) { lastCount = next.size; effects.badge(next.size); }
      for (const item of done) {
        const id = ["task", item.device_id, item.task_id, item.local_seq].join(":");
        if (sent.has(id)) continue;
        if (sent.size === 128) sent.delete(sent.values().next().value!);
        sent.add(id);
        if ((item.device_id && machines.has(item.device_id)) || (item.target && folders.has(item.target))) continue;
        effects.show(id, item.status === "failed" ? "mmmux task failed" : "mmmux task finished", machine(item.device_id));
      }
    },
    reset() {
      for (const id of approvals) effects.close(id);
      approvals.clear();
      sent.clear();
      lastCount = -1;
    },
  };
}

export type NoticeRouter = ReturnType<typeof createNoticeRouter>;
const labels: Record<string, string> = {
  mmmux_fs_list: "List files", mmmux_fs_read: "Read files", mmmux_fs_grep: "Search files",
  mmmux_fs_write: "Write files", mmmux_fs_edit: "Edit files", mmmux_fs_patch: "Apply a patch",
  mmmux_exec: "Run a command", run_command: "Run a command", dispatch_agent: "Dispatch an agent",
  read_files: "Read files", browse_files: "Browse files", write_file: "Write files",
};

// Samples along the Oklab line from the dim edge to blocked amber. The native graph paints them.
const stops = [0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1];
function oklab(hex: string): number[] {
  const [r, g, b] = hex.match(/.{2}/g)!.map(value => {
    const x = parseInt(value, 16) / 255;
    return x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
  });
  const l = Math.cbrt(0.4122214708*r + 0.5363325363*g + 0.0514459929*b);
  const m = Math.cbrt(0.2119034982*r + 0.6806995451*g + 0.1073969566*b);
  const s = Math.cbrt(0.0883024619*r + 0.2817188376*g + 0.6299787005*b);
  return [0.2104542553*l + 0.793617785*m - 0.0040720468*s,
    1.9779984951*l - 2.428592205*m + 0.4505937099*s,
    0.0259040371*l + 0.7827717662*m - 0.808675766*s];
}
const from = oklab(neutralTokens.dark.textMuted.slice(1));
const to = oklab(approvalAmber.slice(1));
const colors = stops.map(t => "oklab(" + from.map((c, i) => (c + (to[i] - c) * t).toFixed(6)).join(" ") + ")");

export function ApprovalCard(props: {
  row: PendingApproval; machine: string; focused: boolean; paused: boolean; busy: boolean;
  language: Language;
  decide(decision: ApprovalDecisionWire, id: string): void;
}) {
  const now = signal(Math.floor(Date.now() / 1000));
  const countdown = () => approvalCountdown(props.row, now());
  effect(() => {
    const expiry = props.row.expiresAtUnix;
    if (!expiry || expiry <= Date.now() / 1000) return;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    function tick() {
      const ms = Date.now();
      now.set(Math.floor(ms / 1000));
      if (expiry! > ms / 1000) timeout = setTimeout(tick, 1000 - ms % 1000);
    }
    tick();
    return () => { if (timeout !== undefined) clearTimeout(timeout); };
  });

  const motion = createMotion();
  const tint = createAnimatedValue(1);
  let edge: ReturnType<typeof tint.interpolate> | string = approvalAmber;
  try { edge = tint.interpolate({ inputRange: stops, outputRange: colors }); } catch (_) { /* use the static token */ }
  effect(() => {
    if (reduceMotion()) { motion.reset(); tint.set(1); return; }
    try {
      const token = motionTokens["approval-enter"];
      void motion.play({ keyframes: { translateY: [-8, 0], opacity: [0.86, 1] },
        duration: token.duration_ms, easing: [...token.easing] }).catch(() => {});
      tint.set(0);
      const status = motionTokens["status-color"];
      void Animated.timing(tint, { toValue: 1, duration: status.duration_ms, easing: [...status.easing] }).start().catch(() => {});
    } catch (_) { /* Paint failure has no effect on decision handlers. */ }
    return () => motion.stop();
  });
  function decision(label: string, value: ApprovalDecisionWire) {
    const disabled = () => props.busy || countdown().seconds === 0 || (value !== "Deny" && props.paused)
      || (value === "TrustFolderSession" && !props.row.targetFolder);
    return <View role="button" onPress={() => { if (!disabled()) props.decide(value, props.row.approvalId); }}
      class="rounded-md bg-secondary px-3 py-3 items-center justify-center"
      style={{ minHeight: 48, width: "max-content", flexShrink: 0, opacity: disabled() ? 0.48 : 1 }}>
      <Text class="text-xs font-medium text-foreground" style={{ numberOfLines: 1 }}>{label}</Text>
    </View>;
  }
  return <View class="rounded-xl border bg-card p-3 gap-2" style={{ ...motion.style, borderColor: approvalAmber, borderLeftWidth: props.focused ? 4 : 2 }}>
    <View class="flex-row justify-between gap-2">
      <Text class="font-mono text-xs text-foreground">{props.machine}</Text>
      <Text class="font-mono text-xs" style={{ color: reduceMotion() ? approvalAmber : edge }}>
        {countdown().seconds === 0 ? "Expired" : (countdown().live ? "Live hold · " : "One-time ticket · ") + countdown().seconds + "s"}
      </Text>
    </View>
    <Text class="text-sm font-semibold text-foreground">{labels[props.row.tool] ?? "Review tool request"}</Text>
    {props.row.targetFolder ? <Text class="text-xs text-muted-foreground">{props.row.targetFolder}</Text> : null}
    <View class="flex-row gap-2 flex-wrap">
      {decision(translate(props.language, "approvalAllowOnce"), "AllowOnce")}
      {decision(translate(props.language, "approvalTrustFolder"), "TrustFolderSession")}
      {decision(translate(props.language, "approvalDeny"), "Deny")}
    </View>
    {props.row.targetFolder ? <Text class="text-xs text-muted-foreground">{translate(props.language, "approvalTrustScope")}</Text> : null}
  </View>;
}

export function ApprovalPanel(props: {
  pending: PendingApproval[]; settled: PendingApproval[]; tasks: TrayTask[]; trusted: string[];
  focused: string | null; paused: boolean; busy: boolean; machine(id?: string): string; notices: NoticeRouter;
  language: Language;
  decide(decision: ApprovalDecisionWire, id: string): void; revoke(): void;
}) {
  const groups = () => queueGroups(props.tasks);
  const muteVersion = signal(0);
  const rows = () => [...props.pending].sort((a, b) => Number(b.approvalId === props.focused) - Number(a.approvalId === props.focused));
  const taskLabel = (item: TrayTask, fallback: string) => props.machine(item.device_id) + " · " + (item.summary ?? fallback);
  return (
    <View class="gap-3 pb-3">
      <Text class="text-sm font-semibold text-foreground">Needs input</Text>
      {props.focused && !props.pending.some(item => item.approvalId === props.focused) ? <Text class="text-xs text-muted-foreground">This approval is no longer pending.</Text> : null}
      {rows().length ? rows().map(row => <ApprovalCard row={row} machine={props.machine(row.deviceId)}
        focused={props.focused === row.approvalId} paused={props.paused} busy={props.busy} language={props.language} decide={props.decide} />)
        : <Text class="text-xs text-muted-foreground">No approvals waiting</Text>}
      {groups().waiting.map(item => <Text class="text-xs text-foreground">{taskLabel(item, "Task needs input")}</Text>)}
      <Text class="text-sm font-semibold text-foreground">Working</Text>
      {groups().working.map(item => <Text class="text-xs text-foreground">{taskLabel(item, "Task running")}</Text>)}
      {!groups().working.length ? <Text class="text-xs text-muted-foreground">No active tasks</Text> : null}
      <Text class="text-sm font-semibold text-foreground">Done</Text>
      {props.settled.map(item => <Text class="text-xs text-foreground">{labels[item.tool] ?? "Request"} · {item.status === "allowed_once" ? "Allowed once" : item.status === "trusted_folder" ? "Folder trusted" : "Denied"}</Text>)}
      {groups().done.map(item => <View class="gap-1">
        <Text class="text-xs text-foreground">{taskLabel(item, item.status === "failed" ? "Task failed" : "Task finished")}</Text>
        <View class="flex-row gap-2">
          {item.device_id ? <View role="button" onPress={() => { props.notices.muteMachine(item.device_id!); muteVersion.update(n => n + 1); }} class="rounded-md bg-secondary p-2">
            <Text class="text-xs text-foreground">{(muteVersion(), props.notices.machineMuted(item.device_id)) ? "Unmute computer" : "Mute computer updates"}</Text>
          </View> : null}
          {item.target?.startsWith("/") ? <View role="button" onPress={() => { props.notices.muteFolder(item.target!); muteVersion.update(n => n + 1); }} class="rounded-md bg-secondary p-2">
            <Text class="text-xs text-foreground">{(muteVersion(), props.notices.folderMuted(item.target)) ? "Unmute folder" : "Mute folder updates"}</Text>
          </View> : null}
        </View>
      </View>)}
      <Text class="text-sm font-semibold text-foreground">Trusted for this session</Text>
      {props.trusted.map(folder => <Text class="text-xs text-foreground">{folder}</Text>)}
      {props.trusted.length ? <View role="button" onPress={props.revoke} class="rounded-md bg-secondary p-3" style={{ minHeight: 48 }}>
        <Text class="text-xs text-foreground">Revoke all trust</Text>
      </View> : <Text class="text-xs text-muted-foreground">No session folders trusted</Text>}
    </View>
  );
}
