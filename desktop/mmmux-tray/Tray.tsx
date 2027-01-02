import { LayoutAnimation, Notifications, Scroll, Storage, Text, UrlScheme, View, effect, mount, reduceMotion, signal } from "nsh";
import { Input } from "nsh/base";
import { Application, Tray, Window } from "nsh/desktop";
import { ApprovalPanel, createNoticeRouter, locateApproval, motionTokens, queueGroups } from "./approval-panel";
import { TerminalCanvas } from "./components/TerminalCanvas";
import { formatCommunicationAge, porcelainTheme, translate, type MessageKey, type Palette } from "./i18n";
import { callBridge, launchBrowser, streamBridge } from "./native";
import { createOnboarding, nativeOnboarding, recovery, type DetectedAgent } from "./onboarding";
import { createPreferencesStore } from "./preferences";
import { createTrayStore, type TraySnapshot } from "./state";
import {
  ApprovalCard as StdApprovalCard,
  Badge,
  Button as StdButton,
  Card,
  SessionRow,
  SessionStatusBadge,
  Switch as StdSwitch,
  kernelDisplayLabel,
} from "./ui/components";
import { neutralTokens } from "./ui/tokens";
import {
  createWorkbenchStore,
  dispatchMmmuxDeepLink,
  type CenterMode,
  type KernelFilter,
  type SessionNodeRecord,
} from "./workbench";

export { porcelainTheme };

type MainTab = "workbench" | "guard" | "permissions" | "agents" | "settings" | "setup";

interface CloudDevice {
  id: string;
  name: string;
  device_name?: string;
  platform?: string;
  client_version?: string | null;
  latency_ms?: number | null;
  status: string;
  full_access_enabled?: boolean;
}

interface CloudOAuthClient {
  client_id: string;
  client_name: string;
  scope?: string;
  profile?: string;
  active_tokens?: number;
  calls_24h?: number;
  last_tool?: string;
}

interface CloudSnapshot {
  ok?: boolean;
  user_email?: string;
  tenant_id?: string;
  device_id?: string;
  plan_id?: string;
  tier_label?: string;
  max_devices?: number;
  devices?: CloudDevice[];
  authorized_clients?: CloudOAuthClient[];
}

const GITHUB_REPO_URL = "https://github.com/mmmux/mmmux";
const WEB_DEVICES_URL = "https://app.mmmux.com/devices";
const WEB_CONNECTIONS_URL = "https://app.mmmux.com/devices#/connections";

const store = createTrayStore();
const workbench = createWorkbenchStore();
const prefs = createPreferencesStore();
const open = signal(true);
const focused = signal<string | null>(null);
const activeTab = signal<MainTab>("workbench");
const showWelcomeStep = signal(true);
const badge = signal(0);
const connected = signal(false);
const notificationHelp = signal<string | null>(null);
const folderBusy = signal(false);
const folderError = signal<string | null>(null);
const cloudSnapshot = signal<CloudSnapshot | null>(null);
const cloudBusy = signal(false);
const nowMs = signal(Date.now());
const revokingClientId = signal<string | null>(null);
let daemonInstance: string | undefined;
let stopStream: (() => void) | undefined;
let streamGeneration = 0;
let deepLinkNavigated = false;

const t = (key: MessageKey, vars?: Record<string, string | number>) => translate(prefs.language(), key, vars);
const pal = (): Palette => porcelainTheme[prefs.theme()];

async function refreshCloudSnapshot(): Promise<void> {
  if (cloudBusy()) return;
  cloudBusy.set(true);
  try {
    const res = await callBridge("cloud-snapshot");
    const snap = (res.snapshot ?? null) as CloudSnapshot | null;
    if (snap && snap.ok !== false) {
      cloudSnapshot.set(snap);
    }
  } catch {
    // Non-fatal when offline or cloud hub has not rolled out device snapshot yet.
  } finally {
    cloudBusy.set(false);
  }
}

async function revokeCloudClient(clientId: string): Promise<void> {
  if (revokingClientId()) return;
  revokingClientId.set(clientId);
  try {
    await callBridge("cloud-revoke-oauth", JSON.stringify({ client_id: clientId }));
    await refreshCloudSnapshot();
  } catch {
    // Keep existing list on transient failure.
  } finally {
    revokingClientId.set(null);
  }
}

const takeoverBusyId = signal<string | null>(null);

async function runClientTakeover(clientId: string, restore: boolean): Promise<void> {
  if (takeoverBusyId()) return;
  takeoverBusyId.set(clientId);
  try {
    await callBridge(
      restore ? "mcp-restore" : "mcp-takeover",
      JSON.stringify({ client_id: clientId }),
    );
    await flow.discover();
  } catch {
    // Keep existing state on failure.
  } finally {
    takeoverBusyId.set(null);
  }
}

function shortId(id?: string | null): string {
  const s = String(id ?? "").trim();
  if (!s) return "—";
  return s.length > 10 ? "…" + s.slice(-6) : s;
}

const flow = createOnboarding(nativeOnboarding((path, trust) => store.addFolderViaIpc(path, trust), connect));
const notices = createNoticeRouter({
  show(id, title, body) { void Notifications.show({ id, title, body }).catch(() => {}); },
  close(id) { void Notifications.close(id).catch(() => {}); },
  badge: badge.set,
});
const machine = (id?: string) => store.computers().find(computer => computer.id === id)?.name
  ?? flow.result()?.account?.device_name
  ?? flow.result()?.machine
  ?? id
  ?? "This Mac";

function showGuard(id: string) {
  deepLinkNavigated = true;
  focused.set(id);
  activeTab.set("guard");
  open.set(true);
  Window.get("main")?.focus();
}

function showWorkbench(sessionId?: string | null) {
  if (sessionId !== undefined) {
    deepLinkNavigated = true;
  }
  activeTab.set("workbench");
  open.set(true);
  Window.get("main")?.focus();
  if (sessionId) {
    workbench.openSessionDeepLink(sessionId);
  } else {
    void workbench.refresh();
  }
}

export function handleDeepLinkUrl(url: string) {
  return dispatchMmmuxDeepLink(url, {
    onGuard: (id) => showGuard(id),
    onWorkbench: (sessionId) => showWorkbench(sessionId),
  });
}

let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let reconnectDelayMs = 2000;

function clearReconnectTimer() {
  if (reconnectTimer !== undefined) {
    clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
  }
}

function scheduleReconnect(generation: number) {
  clearReconnectTimer();
  const delay = reconnectDelayMs;
  reconnectDelayMs = Math.min(reconnectDelayMs * 2, 15000);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = undefined;
    if (generation !== streamGeneration) return;
    void connect(false).catch(() => {});
  }, delay);
}

function connect(startService = false): Promise<void> {
  const generation = ++streamGeneration;
  clearReconnectTimer();
  stopStream?.();
  connected.set(false);
  return new Promise((resolve, reject) => {
    let settled = false;
    try {
      stopStream = streamBridge(startService ? "watch-or-serve" : "watch", undefined, (message) => {
        if (generation !== streamGeneration) return;
        const snapshot = message.result as TraySnapshot | undefined;
        if (!snapshot?.status || !Array.isArray(snapshot.pending)) return;
        const wasConnected = connected();
        if (daemonInstance !== snapshot.status.daemon_instance_id) {
          daemonInstance = snapshot.status.daemon_instance_id;
          notices.reset();
        }
        const before = store.approvalQueue().map(item => item.approvalId).join("|");
        const after = snapshot.pending.map(item => item.approval_id).join("|");
        if (before && before !== after && open() && !reduceMotion()) {
          const shift = motionTokens["queue-shift"];
          try { LayoutAnimation.configureNext({ duration: shift.duration_ms, update: { type: "bezier", bezier: [...shift.easing] } }); }
          catch (_) { /* Apply the state regardless of the motion backend. */ }
        }
        store.applyTraySnapshot(snapshot);
        connected.set(true);
        reconnectDelayMs = 2000;
        if (!wasConnected) {
          void refreshCloudSnapshot();
        }
        if (!settled) {
          settled = true;
          resolve();
        }
        notices.update(store.approvalQueue(), queueGroups(store.trayTasks()).done, machine);
      }, (error) => {
        if (generation !== streamGeneration) return;
        connected.set(false);
        store.trayDisconnected();
        notices.update([], [], machine);
        scheduleReconnect(generation);
        if (!settled) {
          settled = true;
          reject(error ?? new Error("daemon_unreachable"));
        }
      });
    } catch (error) {
      scheduleReconnect(generation);
      reject(error);
    }
  });
}

function togglePublishDevice(next: boolean) {
  prefs.setPublishDevice(next);
  if (connected()) {
    void store.setKillSwitchViaIpc(!next);
  }
}

async function addFolderFromFinder() {
  if (folderBusy()) return;
  folderBusy.set(true);
  folderError.set(null);
  try {
    const picked = (await callBridge("folder")).folder as string | null;
    if (picked) {
      await store.addFolderViaIpc(picked, false);
    }
  } catch (error) {
    folderError.set(error instanceof Error ? error.message : String(error));
  } finally {
    folderBusy.set(false);
  }
}

async function removeAuthorizedFolder(path: string) {
  if (folderBusy()) return;
  folderBusy.set(true);
  folderError.set(null);
  try {
    await store.removeFolderViaIpc(path);
  } catch (error) {
    folderError.set(error instanceof Error ? error.message : String(error));
  } finally {
    folderBusy.set(false);
  }
}

function ActionButton(props: { label: string; press(): void; primary?: boolean; danger?: boolean; compact?: boolean; inactive?: boolean; singleLine?: boolean }) {
  return (
    <StdButton
      label={props.label}
      onPress={props.press}
      variant={props.primary ? "primary" : props.danger ? "danger" : "secondary"}
      size={props.compact ? "sm" : "md"}
      disabled={Boolean(props.inactive)}
      theme={prefs.theme()}
      minHeight={props.compact ? 34 : 42}
      singleLine={props.singleLine}
    />
  );
}

function SwitchRow(props: { title: string; desc: string; value: boolean; onToggle(next: boolean): void; tone?: "brand" | "danger" }) {
  return (
    <StdSwitch
      label={props.title}
      description={props.desc}
      checked={props.value}
      tone={props.tone ?? "brand"}
      theme={prefs.theme()}
      onChange={props.onToggle}
    />
  );
}

function WorkbenchView() {
  const mode = () => prefs.theme();
  const nt = () => neutralTokens[mode()];
  const steerDraft = signal("");
  const paused = () => store.killSwitchState() === "engaged";
  const kernels: KernelFilter[] = ["all", "hc", "rex", "tmux", "mm_native"];

  const renderCommunications = (sessionId: string, limit?: number) => {
    const relations = workbench.sessionCommunications(sessionId).slice(0, limit);
    if (!relations.length) return null;
    return (
      <View class="flex-row gap-1 flex-wrap">
        {relations.map((relation) => {
          const peer = t(relation.direction === "outbound" ? "wbOutgoingMessage" : "wbIncomingMessage", { peer: relation.peerLabel });
          const count = relation.messageCount === null ? null : t("wbCommunicationCount", { n: relation.messageCount });
          const age = formatCommunicationAge(prefs.language(), relation.lastMessageAtMs, nowMs());
          const label = [peer, count, age].filter(Boolean).join(" · ");
          return (
            <View
              role={relation.peerInTree ? "button" : undefined}
              onPress={relation.peerInTree ? () => workbench.locateInTree(relation.peerId) : undefined}
              class={relation.peerInTree ? "active:opacity-70" : undefined}
              testID={`communication-${sessionId}-${relation.edgeId}`}
            >
              <Badge label={label} singleLine theme={mode()} />
            </View>
          );
        })}
      </View>
    );
  };

  const renderRadarGroup = (title: string, tone: "blocked" | "working" | "done" | "neutral", rows: SessionNodeRecord[]) => {
    if (!rows.length) return null;
    return (
      <View class="gap-1.5">
        <View class="flex-row items-center justify-between px-1">
          <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{title}</Text>
          <Badge label={String(rows.length)} tone={tone} theme={mode()} />
        </View>
        {rows.map((node) => (
          <SessionRow
            sessionId={node.session_id}
            title={node.title || node.native_id}
            kernel={node.kernel}
            enrollmentMode={node.enrollment_mode}
            deviceLabel={node.device_id}
            agentKind={node.agent_kind}
            status={node.exec_status}
            language={prefs.language()}
            summary={node.compact_summary}
            selected={workbench.selectedSession()?.session_id === node.session_id}
            attachLabel={t("wbAttach")}
            theme={mode()}
            onSelect={() => workbench.selectedSessionId.set(node.session_id)}
            onAttach={() => workbench.openWorkerReadOnly(node.session_id)}
          />
        ))}
      </View>
    );
  };

  const renderModeTab = (tab: CenterMode, label: string) => (
    <StdButton
      label={label}
      variant={workbench.centerMode() === tab ? "primary" : "secondary"}
      size="sm"
      theme={mode()}
      onPress={() => workbench.centerMode.set(tab)}
    />
  );

  const sendSteer = async () => {
    const target = workbench.selectedSession();
    const text = steerDraft().trim();
    if (!target || !text || paused()) return;
    steerDraft.set("");
    await workbench.actOnSession({
      session_id: target.session_id,
      action: "steer",
      payload: { text },
    });
  };

  const groups = () => workbench.radarGroups();
  const hasAnyRadar = () => {
    const g = groups();
    return g.needsInput.length + g.working.length + g.done.length + g.idle.length > 0;
  };
  const selected = () => workbench.selectedSession();
  const nowSec = () => Math.floor(Date.now() / 1000);

  return (
    <View class="flex-1 gap-3">
      <View class="flex-row justify-between items-center gap-3 flex-wrap">
        <View class="gap-0.5 flex-1">
          <Text class="text-lg font-semibold" style={{ color: nt().textPrimary }}>{t("wbTitle")}</Text>
          <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbSub")}</Text>
        </View>
        <View class="flex-row items-center gap-2">
          <View
            class="flex-row items-center gap-1.5 rounded-lg px-2.5 py-1"
            style={{
              backgroundColor: nt().chrome,
              borderColor: nt().borderSubtle,
              borderWidth: 1,
            }}
          >
            <Badge
              label={store.transportPath().label}
              tone={store.transportPath().tone}
              dot
              theme={mode()}
            />
            <Text
              class="font-mono text-xs"
              style={{ color: nt().textSecondary, fontVariant: ["tabular-nums"] }}
            >
              {store.transportPath().rttText}
            </Text>
          </View>
          <StdButton
            label={t("wbRefresh")}
            variant="secondary"
            size="sm"
            loading={workbench.loading()}
            theme={mode()}
            onPress={() => { void workbench.refresh(); }}
          />
        </View>
      </View>

      {workbench.error() ? (
        <Card surface="subtle" padding="sm" theme={mode()}>
          <Badge label={workbench.error()!} tone="alert" dot theme={mode()} />
        </Card>
      ) : null}

      <View class="flex-row gap-3 items-start">
        {/* Left Radar Rail (260px) */}
        <View style={{ width: 260, flexShrink: 0 }} class="gap-2">
          <Card surface="subtle" padding="sm" theme={mode()}>
            <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{t("wbKernelFilter")}</Text>
            <View class="flex-row gap-1">
              {kernels.map((k) => (
                <StdButton
                  label={k === "all" ? t("wbFilterAll") : k === "mm_native" ? "mm" : k}
                  accessibilityLabel={k === "mm_native" ? k : undefined}
                  variant={workbench.kernelFilter() === k ? "primary" : "ghost"}
                  size="sm"
                  minHeight={26}
                  horizontalPadding={8}
                  singleLine
                  theme={mode()}
                  onPress={() => workbench.kernelFilter.set(k)}
                />
              ))}
            </View>
            {workbench.deviceIds().length > 1 ? (
              <View class="gap-1 pt-1">
                <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{t("wbDeviceFilter")}</Text>
                <View class="flex-row gap-1 flex-wrap">
                  <StdButton
                    label={t("wbFilterAll")}
                    variant={workbench.deviceFilter() === "all" ? "primary" : "ghost"}
                    size="sm"
                    minHeight={26}
                    theme={mode()}
                    onPress={() => workbench.deviceFilter.set("all")}
                  />
                  {workbench.deviceIds().map((dev) => (
                    <StdButton
                      label={dev}
                      variant={workbench.deviceFilter() === dev ? "primary" : "ghost"}
                      size="sm"
                      minHeight={26}
                      theme={mode()}
                      onPress={() => workbench.deviceFilter.set(dev)}
                    />
                  ))}
                </View>
              </View>
            ) : null}
          </Card>

          <View class="gap-2.5">
            {renderRadarGroup(t("wbRadarNeedsInput"), "blocked", groups().needsInput)}
            {renderRadarGroup(t("wbRadarWorking"), "working", groups().working)}
            {renderRadarGroup(t("wbRadarDone"), "done", groups().done)}
            {renderRadarGroup(t("wbRadarIdle"), "neutral", groups().idle)}
            {!hasAnyRadar() ? (
              <Card surface="default" padding="sm" theme={mode()}>
                <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbRadarEmpty")}</Text>
              </Card>
            ) : null}
          </View>
        </View>

        {/* Center Stage */}
        <View class="flex-1 gap-2.5">
          <View class="flex-row items-center gap-2 flex-wrap">
            {renderModeTab("graph", t("wbModeGraph"))}
            {renderModeTab("approvals", t("wbModeApprovals"))}
            {renderModeTab("terminal", t("wbModeTerminal"))}
          </View>

          {workbench.centerMode() === "graph" ? (
            <Card surface="default" padding="sm" theme={mode()}>
              {workbench.graphTree().length ? (
                <View class="gap-2">
                  {workbench.graphTree().map((entry) => (
                    <SessionRow
                      sessionId={entry.node.session_id}
                      title={entry.node.title || entry.node.native_id}
                      kernel={entry.node.kernel}
                      enrollmentMode={entry.node.enrollment_mode}
                      deviceLabel={entry.node.device_id}
                      agentKind={entry.node.agent_kind}
                      status={entry.node.exec_status}
                      language={prefs.language()}
                      summary={entry.node.compact_summary}
                      depth={entry.depth}
                      edgeLabel={entry.incomingEdgeKind ? `${entry.incomingEdgeKind}` : null}
                      selected={selected()?.session_id === entry.node.session_id}
                      attachLabel={t("wbAttach")}
                      theme={mode()}
                      onSelect={() => workbench.selectedSessionId.set(entry.node.session_id)}
                      onAttach={() => workbench.openWorkerReadOnly(entry.node.session_id)}
                    >
                      {renderCommunications(entry.node.session_id, 2)}
                    </SessionRow>
                  ))}
                </View>
              ) : (
                <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbNoSessions")}</Text>
              )}
            </Card>
          ) : null}

          {workbench.centerMode() === "approvals" ? (
            <View class="gap-2.5">
              {workbench.pendingApprovals().length ? (
                workbench.pendingApprovals().map((apr) => (
                  <StdApprovalCard
                    approvalId={apr.approval_id}
                    gateKind={apr.tool}
                    deviceName={apr.device_id}
                    sessionLabel={selected()?.session_id ?? apr.target}
                    riskLevel="medium"
                    summary={apr.target}
                    targetFolder={apr.target_folder}
                    expiresInSec={Math.max(0, Math.ceil(apr.expires_at_unix - nowSec()))}
                    paused={paused()}
                    theme={mode()}
                    labels={{ allowOnce: t("approvalAllowOnce"), deny: t("approvalDeny") }}
                    onApprove={() => {
                      void workbench.actOnSession({
                        session_id: selected()?.session_id ?? apr.target,
                        action: "approve",
                        payload: { approval_id: apr.approval_id },
                      });
                    }}
                    onDeny={() => {
                      void workbench.actOnSession({
                        session_id: selected()?.session_id ?? apr.target,
                        action: "deny",
                        payload: { approval_id: apr.approval_id },
                      });
                    }}
                  />
                ))
              ) : (
                <Card surface="default" padding="sm" theme={mode()}>
                  <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbNoPendingApprovals")}</Text>
                </Card>
              )}

              <Card surface="default" padding="md" theme={mode()}>
                <Text class="text-sm font-semibold" style={{ color: nt().textPrimary }}>{t("wbSteerTitle")}</Text>
                <Input
                  value={steerDraft()}
                  onChange={(e) => steerDraft.set(e.value)}
                  onSubmit={() => { void sendSteer(); }}
                  placeholder={t("wbSteerPlaceholder")}
                  class="rounded-lg px-3 py-2 text-xs"
                  style={{
                    backgroundColor: nt().chrome,
                    color: nt().textPrimary,
                    borderColor: nt().borderSubtle,
                    borderWidth: 1,
                  }}
                />
                <View class="flex-row gap-2 flex-wrap">
                  <StdButton
                    label={t("wbSendSteer")}
                    variant="primary"
                    size="sm"
                    disabled={!selected() || !steerDraft().trim() || paused()}
                    theme={mode()}
                    onPress={() => { void sendSteer(); }}
                  />
                  <StdButton
                    label={t("wbInterrupt")}
                    variant="secondary"
                    size="sm"
                    disabled={!selected() || paused()}
                    theme={mode()}
                    onPress={() => {
                      const s = selected();
                      if (s) void workbench.actOnSession({ session_id: s.session_id, action: "interrupt" });
                    }}
                  />
                  <StdButton
                    label={t("wbStopSession")}
                    variant="danger"
                    size="sm"
                    disabled={!selected()}
                    theme={mode()}
                    onPress={() => {
                      const s = selected();
                      if (s) void workbench.actOnSession({ session_id: s.session_id, action: "stop" });
                    }}
                  />
                </View>
                {workbench.actionMessage() ? (
                  <Text class="font-mono text-xs" style={{ color: nt().textMuted }}>{workbench.actionMessage()}</Text>
                ) : null}
              </Card>
            </View>
          ) : null}

          {workbench.centerMode() === "terminal" ? (
            <TerminalCanvas
              sessionId={workbench.attachedSessionId() ?? selected()?.session_id ?? "—"}
              kernel={kernelDisplayLabel(selected()?.kernel ?? "mm_native")}
              enrollmentMode={selected()?.enrollment_mode}
              buffer={workbench.terminalBuffer()}
              attachStatus={workbench.attachStatus()}
              writerLeaseHeld={workbench.writerLeaseHeld()}
              lastExternalCommand={workbench.lastExternalCommand()}
              theme={mode()}
              language={prefs.language()}
              labels={{
                title: t("wbTermTitle"),
                leaseWriter: t("wbLeaseWriter"),
                leaseReadOnly: t("wbLeaseReadOnly"),
                acquireLease: t("wbAcquireLease"),
                releaseLease: t("wbReleaseLease"),
                detach: t("wbDetach"),
                openExternal: t("wbOpenExternal"),
                inputPlaceholder: t("wbTermInputPlaceholder"),
                send: t("wbTermSend"),
                interrupt: t("wbInterrupt"),
                externalHint: t("wbTermExternalHint"),
                idleHint: t("wbTermIdleHint"),
              }}
              onAcquireLease={() => workbench.acquireWriterLease(selected()?.session_id)}
              onReleaseLease={() => { void workbench.releaseWriterLease(); }}
              onDetach={() => { void workbench.detachTerminal(); }}
              onOpenExternal={() => { workbench.openExternalTerminal(selected()); }}
              onInput={(text) => { void workbench.sendTerminalInput(text); }}
              onResize={(cols, rows) => { void workbench.resizeTerminal(cols, rows); }}
            />
          ) : null}
        </View>

        {/* Right Inspector Drawer (260px) */}
        <View style={{ width: 250 }} class="gap-2">
          <Card surface="default" padding="sm" theme={mode()}>
            <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{t("wbInspectorTitle")}</Text>
            {selected() ? (
              <View class="gap-2">
                <Text class="text-sm font-semibold" style={{ color: nt().textPrimary }}>
                  {selected()!.title || selected()!.native_id}
                </Text>
                <Text class="font-mono text-xs" style={{ color: nt().textMuted }}>{selected()!.session_id}</Text>
                <View class="flex-row gap-1.5 flex-wrap">
                  <Badge label={kernelDisplayLabel(selected()!.kernel)} tone="neutral" mono theme={mode()} />
                  <Badge
                    label={selected()!.enrollment_mode === "bridged_via_hc" ? "bridged_via_hc" : "direct_enrolled"}
                    tone="neutral"
                    mono
                    theme={mode()}
                  />
                  <SessionStatusBadge status={selected()!.exec_status} language={prefs.language()} theme={mode()} />
                </View>
                <View class="gap-1.5 pt-1">
                  <StdButton
                    label={t("wbAcquireLease")}
                    variant="primary"
                    size="sm"
                    theme={mode()}
                    onPress={() => workbench.acquireWriterLease(selected()!.session_id)}
                  />
                  <StdButton
                    label={t("wbOpenExternal")}
                    variant="secondary"
                    size="sm"
                    theme={mode()}
                    onPress={() => { workbench.openExternalTerminal(selected()); }}
                  />
                </View>
                {workbench.sessionCommunications(selected()!.session_id).length ? (
                  <View class="gap-1 pt-1">
                    <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{t("wbCommunications")}</Text>
                    {renderCommunications(selected()!.session_id)}
                  </View>
                ) : null}
                <View class="gap-1 pt-1">
                  <Text class="text-xs font-semibold" style={{ color: nt().textSecondary }}>{t("wbAncestryHeading")}</Text>
                  {workbench.selectedSessionEdges().length ? (
                    workbench.selectedSessionEdges().map((edge) => (
                      <Text class="font-mono text-xs" style={{ color: nt().textMuted }}>
                        {edge.from_node_id} --{edge.edge_kind}--&gt; {edge.to_node_id}
                      </Text>
                    ))
                  ) : (
                    <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbNoEdges")}</Text>
                  )}
                </View>
              </View>
            ) : (
              <Text class="text-xs" style={{ color: nt().textMuted }}>{t("wbRadarEmpty")}</Text>
            )}
          </Card>

          <StdSwitch
            label={t("wbKillSwitchTitle")}
            description={t("wbKillSwitchDesc")}
            checked={paused()}
            tone="danger"
            theme={mode()}
            onChange={(next) => {
              prefs.setPublishDevice(!next);
              void store.setKillSwitchViaIpc(next);
            }}
          />
        </View>
      </View>
    </View>
  );
}

function AccountCard() {
  const c = pal();
  const acct = () => flow.result()?.account ?? null;
  const snap = () => cloudSnapshot();
  const email = () => snap()?.user_email?.trim() || "";
  const tier = () => snap()?.tier_label?.trim() || "";
  return (
    <View class="p-4 rounded-xl gap-3" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
      <View class="flex-row justify-between items-center gap-2">
        <View class="gap-0.5 flex-1">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("accountHeading")}</Text>
          <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>
            {email() || acct()?.device_name || machine()}
          </Text>
          <Text class="text-xs" style={{ color: c.muted }}>
            {[acct()?.device_name ?? machine(), tier()].filter(Boolean).join(" · ")}
          </Text>
        </View>
        <View
          class="rounded-full px-2.5 py-1"
          style={{ backgroundColor: c.raised, borderColor: c.border, borderWidth: 1 }}
        >
          <Text class="text-xs font-semibold" style={{ color: acct()?.paired ? c.done : c.warn }}>
            {acct()?.paired ? t("accountPaired") : t("accountUnpaired")}
          </Text>
        </View>
      </View>

      <View class="flex-row gap-2">
        {acct()?.paired ? (
          <ActionButton
            label={t("accountManageWeb")}
            compact
            press={() => { void launchBrowser(flow.result()?.devices_url ?? WEB_DEVICES_URL).catch(() => {}); }}
          />
        ) : (
          <ActionButton
            label={t("accountPairNow")}
            compact
            primary
            press={() => {
              showWelcomeStep.set(false);
              activeTab.set("setup");
              void flow.discover();
            }}
          />
        )}
      </View>
    </View>
  );
}

function AgentRow(props: { agent: DetectedAgent }) {
  const c = pal();
  return (
    <View
      class="flex-row justify-between items-center gap-3 px-3 py-2.5 rounded-lg"
      style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
    >
      <View class="flex-1 gap-0.5">
        <Text class="text-sm font-medium" style={{ color: c.onSurface }}>{props.agent.name}</Text>
        {props.agent.path ? <Text class="text-xs" style={{ color: c.muted }}>{props.agent.path}</Text> : null}
      </View>
      <View
        class="rounded-full px-2.5 py-1"
        style={{ backgroundColor: props.agent.available ? c.raised : c.surface, borderColor: c.border, borderWidth: 1 }}
      >
        <Text class="text-xs font-medium" style={{ color: props.agent.available ? c.done : c.muted }}>
          {props.agent.available ? t("agentInstalled") : t("agentNotInstalled")}
        </Text>
      </View>
    </View>
  );
}

function SetupView() {
  const c = pal();
  const token = signal("");
  const needsToken = () => flow.failure() === "device_unpaired" || flow.failure() === "pairing_failed";
  const problem = () => { const code = flow.failure(); return code ? recovery[code] : null; };
  const detected = () => (flow.result()?.detected_agents ?? []).filter((a) => a.available);

  function submitToken() {
    if (flow.busy() || !token().trim()) return;
    const input = token();
    token.set("");
    void flow.pair(input);
  }

  function finishOnboarding() {
    prefs.setOnboardingCompleted(true);
    showWelcomeStep.set(false);
    activeTab.set(badge() > 0 ? "guard" : "workbench");
  }

  if (showWelcomeStep()) {
    return (
      <View class="gap-4 p-5 rounded-xl" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
        <View class="gap-1">
          <Text class="text-xs font-semibold" style={{ color: c.primary }}>{t("welcomeBadge")}</Text>
          <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>{t("welcomeTitle")}</Text>
          <Text class="text-xs" style={{ color: c.muted }}>{t("welcomeSub")}</Text>
        </View>

        <View class="gap-2">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("chooseLangLabel")}</Text>
          <View class="flex-row gap-2">
            <View class="flex-1">
              <ActionButton label="中文" primary={prefs.language() === "zh-CN"} compact press={() => prefs.setLanguage("zh-CN")} />
            </View>
            <View class="flex-1">
              <ActionButton label="English" primary={prefs.language() === "en"} compact press={() => prefs.setLanguage("en")} />
            </View>
          </View>
        </View>

        <View class="gap-2">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("chooseDeviceModeLabel")}</Text>
          <View
            role="button"
            onPress={() => prefs.setDeviceMode("new")}
            class="p-3 rounded-xl gap-1 items-start"
            style={{
              backgroundColor: prefs.deviceMode() === "new" ? c.raised : c.surface,
              borderColor: prefs.deviceMode() === "new" ? c.primary : c.border,
              borderWidth: 1,
            }}
          >
            <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>
              {prefs.deviceMode() === "new" ? "● " : "○ "}{t("deviceModeNew")}
            </Text>
            <Text class="text-xs" style={{ color: c.muted }}>{t("deviceModeNewDesc")}</Text>
          </View>
          <View
            role="button"
            onPress={() => prefs.setDeviceMode("existing")}
            class="p-3 rounded-xl gap-1 items-start"
            style={{
              backgroundColor: prefs.deviceMode() === "existing" ? c.raised : c.surface,
              borderColor: prefs.deviceMode() === "existing" ? c.primary : c.border,
              borderWidth: 1,
            }}
          >
            <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>
              {prefs.deviceMode() === "existing" ? "● " : "○ "}{t("deviceModeExisting")}
            </Text>
            <Text class="text-xs" style={{ color: c.muted }}>{t("deviceModeExistingDesc")}</Text>
          </View>
        </View>

        <View class="flex-row gap-2 pt-1">
          <View class="flex-1">
            <ActionButton
              label={t("startSetupBtn")}
              primary
              press={() => {
                showWelcomeStep.set(false);
                void flow.discover();
              }}
            />
          </View>
          <ActionButton label={t("skipToMainBtn")} press={finishOnboarding} />
        </View>
      </View>
    );
  }

  return (
    <View class="gap-4 p-5 rounded-xl" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
      <View class="gap-1">
        <Text class="text-xs font-semibold" style={{ color: c.primary }}>{t("stepProgress", { n: flow.step() })}</Text>
        <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>
          {flow.step() === 1 ? t("step1Title") : flow.step() === 2 ? t("step2Title") : t("step3Title")}
        </Text>
      </View>

      {flow.completed() ? (
        <View class="gap-3">
          <Text class="text-sm font-semibold" style={{ color: c.done }}>{t("setupDoneBadge")}</Text>
          {!prefs.githubStarDismissed() ? (
            <View class="p-3 rounded-xl gap-2" style={{ backgroundColor: c.raised, borderColor: c.border, borderWidth: 1 }}>
              <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>{t("starTitle")}</Text>
              <Text class="text-xs" style={{ color: c.muted }}>{t("starDesc")}</Text>
              <View class="flex-row gap-2">
                <ActionButton
                  label={t("starBtn")}
                  compact
                  press={() => {
                    prefs.setGithubStarDismissed(true);
                    void launchBrowser(flow.result()?.github_url ?? GITHUB_REPO_URL).catch(() => {});
                  }}
                />
              </View>
            </View>
          ) : null}
          <ActionButton label={t("enterAppBtn")} primary press={finishOnboarding} />
        </View>
      ) : null}

      {flow.step() === 1 && prefs.deviceMode() === "existing" ? (
        <View class="p-3 rounded-lg" style={{ backgroundColor: c.raised, borderColor: c.border, borderWidth: 1 }}>
          <Text class="text-xs" style={{ color: c.secondary }}>{t("existingDeviceNotice")}</Text>
        </View>
      ) : null}

      {flow.step() === 1 && flow.busy() ? (
        <View class="gap-2">
          <View style={{ backgroundColor: c.raised, height: 14, width: 220, borderRadius: 6 }} />
          <Text class="text-xs" style={{ color: c.muted }}>{t("checkingEnv")}</Text>
        </View>
      ) : null}

      {flow.step() === 1 && !flow.busy() ? (
        <View class="gap-2">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("detectedAgentsHeading")}</Text>
          {detected().length ? (
            <View class="gap-1.5">
              {detected().slice(0, 6).map((agent) => <AgentRow agent={agent} />)}
            </View>
          ) : (
            <Text class="text-xs" style={{ color: c.muted }}>{t("noAgentsFoundYet")}</Text>
          )}
        </View>
      ) : null}

      {flow.step() === 2 ? (
        <View class="gap-2">
          <Text class="text-xs" style={{ color: c.muted }}>{t("folderHint")}</Text>
          <View role="button" onPress={() => flow.readAllowed.update(value => !value)} class="py-2 items-start">
            <Text class="text-sm" style={{ color: c.onSurface }}>{flow.readAllowed() ? "☑" : "☐"} {t("allowReadLabel")}</Text>
          </View>
          {flow.readAllowed() ? (
            <View role="button" onPress={() => flow.sessionTrust.update(value => !value)} class="py-2 items-start">
              <Text class="text-sm" style={{ color: c.onSurface }}>{flow.sessionTrust() ? "☑" : "☐"} {t("sessionTrustLabel")}</Text>
            </View>
          ) : null}
          <Text class="text-xs" style={{ color: c.muted }}>
            {flow.readAllowed() && flow.sessionTrust()
              ? t("trustNoteSession")
              : flow.readAllowed() ? t("trustNoteKeep") : t("trustNoteGuard")}
          </Text>
        </View>
      ) : null}

      {flow.step() === 3 && !flow.completed() ? (
        <Text class="text-xs" style={{ color: c.muted }}>
          {flow.busy() ? t("authorizingHint") : t("authorizeReadyHint")}
        </Text>
      ) : null}

      {!flow.completed() && problem() ? (
        <View class="gap-2">
          <Text class="text-sm" style={{ color: c.onSurface }}>{problem()!.message}</Text>
          <ActionButton
            label={needsToken() ? t("signInWebBtn") : problem()!.action}
            inactive={flow.busy()}
            press={() => { void flow.recover(); }}
            primary
          />
          {needsToken() ? (
            <View class="gap-2 pt-1">
              <Input
                value={token()}
                onChange={event => token.set(event.value)}
                onSubmit={submitToken}
                masked
                maxLength={4096}
                autoCorrect={false}
                autoComplete="off"
                autoCapitalize="none"
                placeholder={t("pairPlaceholder")}
                class="rounded-lg p-3"
                style={{ backgroundColor: c.surface, color: c.onSurface, borderColor: c.border, borderWidth: 1 }}
              />
              <View class="flex-row gap-2">
                <View class="flex-1">
                  <ActionButton label={t("pairSubmitBtn")} inactive={flow.busy() || !token().trim()} press={submitToken} primary />
                </View>
                <ActionButton label={t("recheckBtn")} press={() => { void flow.discover(); }} />
              </View>
            </View>
          ) : null}
        </View>
      ) : !flow.completed() ? (
        <View class="flex-row gap-2">
          <View class="flex-1">
            <ActionButton
              primary
              inactive={flow.busy()}
              label={flow.step() === 1 ? t("recheckBtn") : flow.step() === 2 ? t("chooseFolderBtn") : t("authorizeBtn")}
              press={() => {
                if (flow.step() === 1) void flow.discover();
                else if (flow.step() === 2) void flow.chooseFolder();
                else flow.authorize();
              }}
            />
          </View>
          <ActionButton label={t("skipToMainBtn")} press={finishOnboarding} />
        </View>
      ) : null}
    </View>
  );
}

function GuardView() {
  const c = pal();
  const kill = () => store.killSwitchState();
  const acct = () => flow.result()?.account ?? null;
  const snap = () => cloudSnapshot();
  const email = () => snap()?.user_email?.trim() || "";
  const cloudDevices = () => (snap()?.devices ?? []).filter((d) => d.status !== "revoked");
  const currentDeviceId = () => snap()?.device_id ?? acct()?.device_id ?? "";
  const installedAgents = () => (flow.result()?.detected_agents ?? []).filter((a) => a.available).length;
  const folderCount = () => store.authorizedFolders().length;
  const subtitleParts = () => [
    email(),
    "macOS",
    store.relayRttMs() !== null ? `${store.relayRttMs()} ms` : "",
  ].filter(Boolean).join(" · ");

  return (
    <View class="gap-4">
      <View class="gap-1">
        <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>{t("guardTitle")}</Text>
        <Text class="text-xs" style={{ color: c.muted }}>{t("guardSub")}</Text>
      </View>

      {flow.failure() === "bridge_unavailable" ? (
        <View class="p-3 rounded-xl" style={{ backgroundColor: c.raised, borderColor: c.warn, borderWidth: 1 }}>
          <Text class="text-xs" style={{ color: c.onSurface }}>{t("bridgeMissingHint")}</Text>
        </View>
      ) : null}

      <View class="p-4 rounded-xl gap-3" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
        <View class="flex-row justify-between items-center gap-3">
          <View class="gap-1 flex-1">
            <View class="flex-row items-center gap-2">
              <Text class="text-base font-semibold" style={{ color: c.onSurface }}>{machine()}</Text>
              <View
                class="rounded-full px-2 py-0.5"
                style={{ backgroundColor: c.raised, borderColor: c.border, borderWidth: 1 }}
              >
                <Text class="text-xs font-medium" style={{ color: acct()?.paired ? c.done : c.warn }}>
                  {acct()?.paired ? t("accountPaired") : t("accountUnpaired")}
                </Text>
              </View>
            </View>
            <Text class="text-xs" style={{ color: c.muted }}>
              {connected() ? subtitleParts() : t("statusDisconnected")}
            </Text>
          </View>
          <ActionButton
            label={kill() === "engaged" ? t("resumeAll") : t("pauseAll")}
            compact
            danger={kill() !== "engaged"}
            primary={kill() === "engaged"}
            inactive={store.killSwitchBusy()}
            press={() => {
              const nextEngaged = kill() !== "engaged";
              prefs.setPublishDevice(!nextEngaged);
              void store.setKillSwitchViaIpc(nextEngaged);
            }}
          />
        </View>
        <View class="flex-row justify-between items-center gap-2">
          {store.fullAccessEnabled() ? (
            <Text class="text-xs font-medium" style={{ color: c.alert }}>{t("fullAccessActive")}</Text>
          ) : (
            <Text class="text-xs font-medium" style={{ color: c.done }}>{t("sandboxActive")}</Text>
          )}
          {!acct()?.paired ? (
            <ActionButton
              label={t("accountPairNow")}
              compact
              primary
              press={() => {
                showWelcomeStep.set(false);
                activeTab.set("setup");
                void flow.discover();
              }}
            />
          ) : null}
        </View>
        {store.killSwitchMutationError() ? <Text class="text-xs" style={{ color: c.alert }}>{store.killSwitchMutationError()}</Text> : null}
      </View>

      <View class="flex-row gap-3">
        <View
          role="button"
          onPress={() => activeTab.set("permissions")}
          class="flex-1 p-3.5 rounded-xl gap-1 items-start"
          style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
        >
          <Text class="text-xs font-medium" style={{ color: c.muted }}>
            {prefs.language() === "zh-CN" ? "已授权文件夹" : "Authorized Folders"}
          </Text>
          <Text class="text-base font-semibold" style={{ color: c.onSurface }}>
            {prefs.language() === "zh-CN" ? `${folderCount()} 个目录` : `${folderCount()} folders`}
          </Text>
        </View>
        <View
          role="button"
          onPress={() => activeTab.set("agents")}
          class="flex-1 p-3.5 rounded-xl gap-1 items-start"
          style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
        >
          <Text class="text-xs font-medium" style={{ color: c.muted }}>
            {prefs.language() === "zh-CN" ? "本机已装 Agent" : "Detected Agents"}
          </Text>
          <Text class="text-base font-semibold" style={{ color: c.onSurface }}>
            {prefs.language() === "zh-CN" ? `${installedAgents()} 个已安装` : `${installedAgents()} installed`}
          </Text>
        </View>
      </View>

      {cloudDevices().length ? (
        <View class="gap-2">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>
            {t("accountDevicesHeading")} ({cloudDevices().length})
          </Text>
          <View class="gap-1.5">
            {cloudDevices().map((dev) => {
              const isCurrent = dev.id === currentDeviceId();
              const isOnline = dev.status === "online";
              const meta = [
                dev.platform || "macOS",
                dev.client_version ? `v${dev.client_version}` : "",
                isOnline && typeof dev.latency_ms === "number" ? `${dev.latency_ms} ms` : "",
              ].filter(Boolean).join(" · ");
              return (
                <View
                  class="flex-row justify-between items-center gap-3 px-3 py-2.5 rounded-lg"
                  style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
                >
                  <View class="flex-1 gap-0.5">
                    <View class="flex-row items-center gap-2">
                      <Text class="text-sm font-medium" style={{ color: c.onSurface }}>
                        {dev.device_name || dev.name}
                      </Text>
                      {isCurrent ? (
                        <View class="rounded-full px-2 py-0.5" style={{ backgroundColor: c.raised, borderColor: c.border, borderWidth: 1 }}>
                          <Text class="text-xs font-medium" style={{ color: c.primary }}>{t("currentDeviceBadge")}</Text>
                        </View>
                      ) : null}
                    </View>
                    <Text class="text-xs" style={{ color: c.muted }}>{meta}</Text>
                  </View>
                  <View
                    class="rounded-full px-2.5 py-1"
                    style={{ backgroundColor: isOnline ? c.raised : c.surface, borderColor: c.border, borderWidth: 1 }}
                  >
                    <Text class="text-xs font-medium" style={{ color: isOnline ? c.done : c.muted }}>
                      ● {isOnline ? t("deviceOnline") : t("deviceOffline")}
                    </Text>
                  </View>
                </View>
              );
            })}
          </View>
        </View>
      ) : null}

      <View class="flex-row gap-2">
        <ActionButton
          label={t("enableNotifyBtn")}
          compact
          press={() => {
            void Notifications.requestPermission().then(permission => {
              notificationHelp.set(permission === "granted" ? t("notifyGranted") : t("notifyDenied"));
            }, () => notificationHelp.set(t("notifyUnavailable")));
          }}
        />
      </View>
      {notificationHelp() ? <Text class="text-xs" style={{ color: c.muted }}>{notificationHelp()}</Text> : null}

      <ApprovalPanel
        language={prefs.language()}
        pending={store.approvalQueue()}
        settled={store.recentApprovals()}
        tasks={store.trayTasks()}
        trusted={store.trustedFolders()}
        focused={focused()}
        paused={kill() !== "resumed"}
        busy={store.approvalBusy()}
        machine={machine}
        notices={notices}
        decide={(decision, id) => { void store.submitDecisionViaIpc(decision, id); }}
        revoke={() => { void store.revokeAllTrust(); }}
      />
      {store.ipcErrorMessage() ? (
        <Text class="text-xs" style={{ color: c.alert }}>
          {store.ipcErrorMessage() === "Local service disconnected" || store.ipcErrorMessage() === "daemon_unreachable"
            ? t("statusDisconnected")
            : store.ipcErrorMessage()}
        </Text>
      ) : null}
    </View>
  );
}

function PermissionsView() {
  const c = pal();
  return (
    <View class="gap-4">
      <View class="gap-1">
        <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>{t("permTitle")}</Text>
        <Text class="text-xs" style={{ color: c.muted }}>{t("permSub")}</Text>
      </View>

      <View class="gap-2">
        <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("permSwitchesHeading")}</Text>
        <SwitchRow
          title={t("swPublishDeviceTitle")}
          desc={t("swPublishDeviceDesc")}
          value={prefs.publishDevice()}
          onToggle={togglePublishDevice}
        />
        <SwitchRow
          title={t("swPublishActivityTitle")}
          desc={t("swPublishActivityDesc")}
          value={prefs.publishAgentActivity()}
          onToggle={(next) => prefs.setPublishAgentActivity(next)}
        />
        <SwitchRow
          title={t("swNewDeviceApprovalTitle")}
          desc={t("swNewDeviceApprovalDesc")}
          value={prefs.requireNewDeviceApproval()}
          onToggle={(next) => prefs.setRequireNewDeviceApproval(next)}
        />
      </View>

      <View class="p-4 rounded-xl flex-row justify-between items-center gap-3" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
        <View class="gap-1 flex-1">
          <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>{t("securityModeHeading")}</Text>
          <Text class="text-xs" style={{ color: store.fullAccessEnabled() ? c.alert : c.done }}>
            {store.fullAccessEnabled() ? t("fullAccessActive") : t("sandboxActive")}
          </Text>
        </View>
        <ActionButton
          label={t("manageInWebBtn")}
          compact
          press={() => { void launchBrowser(flow.result()?.devices_url ?? WEB_DEVICES_URL).catch(() => {}); }}
        />
      </View>

      <View class="gap-2">
        <View class="flex-row justify-between items-center">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>
            {t("foldersHeading")} ({store.authorizedFolders().length})
          </Text>
          <ActionButton label={t("addFolderBtn")} compact primary inactive={folderBusy()} press={() => { void addFolderFromFinder(); }} />
        </View>
        {folderError() ? <Text class="text-xs" style={{ color: c.alert }}>{folderError()}</Text> : null}
        {store.authorizedFolders().length ? (
          <View class="gap-1.5">
            {store.authorizedFolders().map((folder) => (
              <View
                class="flex-row justify-between items-center gap-2 px-3 py-2 rounded-lg"
                style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
              >
                <Text class="text-xs flex-1" style={{ color: c.onSurface }}>{folder}</Text>
                <ActionButton
                  label={t("removeFolderBtn")}
                  compact
                  inactive={folderBusy()}
                  press={() => { void removeAuthorizedFolder(folder); }}
                />
              </View>
            ))}
          </View>
        ) : (
          <View class="p-3 rounded-lg" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
            <Text class="text-xs" style={{ color: c.muted }}>{t("noFoldersYet")}</Text>
          </View>
        )}
      </View>
    </View>
  );
}

function AgentsView() {
  const c = pal();
  const allAgents = () => flow.result()?.detected_agents ?? [];
  const cliAgents = () => allAgents().filter((a) => a.kind === "cli");
  const desktopAgents = () => allAgents().filter((a) => a.kind !== "cli");
  const takeoverCandidates = () => flow.result()?.mcp_takeover_candidates ?? [];
  const oauthClients = () => cloudSnapshot()?.authorized_clients ?? [];
  const clientNameKey = (name: string) => name.trim().toLowerCase().replace(/[\s_-]+/g, "-");

  return (
    <View class="gap-4">
      <View class="flex-row justify-between items-center gap-2">
        <View class="gap-1 flex-1">
          <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>{t("agentsTitle")}</Text>
          <Text class="text-xs" style={{ color: c.muted }}>{t("agentsSub")}</Text>
        </View>
        <ActionButton
          label={t("rescanAgentsBtn")}
          compact
          inactive={flow.busy() || cloudBusy()}
          press={() => {
            void flow.discover();
            void refreshCloudSnapshot();
          }}
        />
      </View>

      <View class="gap-2">
        <View class="gap-0.5">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>
            {t("takeoverHeading")} ({takeoverCandidates().length})
          </Text>
          <Text class="text-xs" style={{ color: c.muted }}>{t("takeoverSub")}</Text>
        </View>
        {takeoverCandidates().length ? (
          <View class="gap-1.5">
            {takeoverCandidates().map((cand) => {
              const busy = takeoverBusyId() === cand.id;
              const modeLabel = cand.current_mode === "cloud_url"
                ? t("takeoverModeCloud")
                : cand.current_mode === "local_superset"
                  ? t("takeoverModeLocal")
                  : t("takeoverModeNone");
              const agent = allAgents().find((agent) => agent.id === cand.id);
              const names = [cand.id, cand.name, agent?.name ?? cand.name].map(clientNameKey);
              const authorized = oauthClients().some((client) =>
                client.client_id === cand.id || names.includes(clientNameKey(client.client_name ?? "")),
              );
              const status = [
                agent?.available ? t("agentInstalled") : "",
                authorized ? t("cloudClientAuthorized") : "",
                modeLabel,
              ].filter(Boolean).join(" · ");
              return (
                <View
                  class="flex-row flex-wrap justify-between items-center gap-3 px-3 py-2.5 rounded-lg"
                  style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
                >
                  <View class="flex-1 gap-0.5" style={{ minWidth: 160, flexShrink: 1 }}>
                    <Text class="text-sm font-medium" style={{ color: c.onSurface }}>
                      {cand.name}
                    </Text>
                    <Text class="text-xs" style={{ color: cand.upgrade_recommended ? c.secondary : c.muted }}>
                      {status}
                    </Text>
                  </View>
                  <View class="flex-row flex-wrap justify-end items-center gap-1.5" style={{ flexShrink: 0, minWidth: 112, maxWidth: "100%" }}>
                    {cand.has_backup ? (
                      <ActionButton
                        label={busy ? t("takeoverRestoringBtn") : t("takeoverRestoreBtn")}
                        compact
                        singleLine
                        inactive={Boolean(takeoverBusyId())}
                        press={() => { void runClientTakeover(cand.id, true); }}
                      />
                    ) : null}
                    {cand.current_mode !== "local_superset" ? (
                      <ActionButton
                        label={busy ? t("takeoverBusyBtn") : t("takeoverBtn")}
                        compact
                        singleLine
                        primary={cand.upgrade_recommended}
                        inactive={Boolean(takeoverBusyId())}
                        press={() => { void runClientTakeover(cand.id, false); }}
                      />
                    ) : null}
                  </View>
                </View>
              );
            })}
          </View>
        ) : null}
      </View>

      <View class="gap-2">
        <View class="gap-0.5">
          <Text class="text-xs font-semibold" style={{ color: c.secondary }}>
            {t("cloudClientsHeading")} ({oauthClients().length})
          </Text>
          <Text class="text-xs" style={{ color: c.muted }}>{t("cloudClientsSub")}</Text>
        </View>
        {oauthClients().length ? (
          <View class="gap-1.5">
            {oauthClients().map((client) => {
              const revoking = revokingClientId() === client.client_id;
              const meta = [
                t("cloudClientAuthorized"),
                client.profile || "",
                typeof client.calls_24h === "number" ? t("calls24h", { n: client.calls_24h }) : "",
                client.last_tool || "",
              ].filter(Boolean).join(" · ");
              return (
                <View
                  class="flex-row justify-between items-center gap-3 px-3 py-2.5 rounded-lg"
                  style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
                >
                  <View class="flex-1 gap-0.5">
                    <Text class="text-sm font-medium" style={{ color: c.onSurface }}>
                      {client.client_name || client.client_id}
                    </Text>
                    <Text class="text-xs" style={{ color: c.muted }}>{meta}</Text>
                  </View>
                  <ActionButton
                    label={revoking ? t("revokingBtn") : t("revokeBtn")}
                    compact
                    danger
                    inactive={Boolean(revokingClientId())}
                    press={() => { void revokeCloudClient(client.client_id); }}
                  />
                </View>
              );
            })}
          </View>
        ) : (
          <View class="p-3 rounded-lg" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
            <Text class="text-xs" style={{ color: c.muted }}>{t("noCloudClientsYet")}</Text>
          </View>
        )}
      </View>

      <View class="gap-2">
        <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("cliAgentsHeading")}</Text>
        {cliAgents().length ? (
          <View class="gap-1.5">{cliAgents().map((agent) => <AgentRow agent={agent} />)}</View>
        ) : (
          <Text class="text-xs" style={{ color: c.muted }}>{t("noAgentsFoundYet")}</Text>
        )}
      </View>

      <View class="gap-2">
        <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("desktopAppsHeading")}</Text>
        {desktopAgents().length ? (
          <View class="gap-1.5">{desktopAgents().map((agent) => <AgentRow agent={agent} />)}</View>
        ) : null}
      </View>

      <View class="pt-1">
        <ActionButton
          label={t("openWebConnectionsBtn")}
          press={() => { void launchBrowser(flow.result()?.connections_url ?? WEB_CONNECTIONS_URL).catch(() => {}); }}
        />
      </View>
    </View>
  );
}

function SettingsView() {
  const c = pal();
  return (
    <View class="gap-4">
      <View class="gap-1">
        <Text class="text-lg font-semibold" style={{ color: c.onSurface }}>{t("settingsTitle")}</Text>
        <Text class="text-xs" style={{ color: c.muted }}>{t("settingsSub")}</Text>
      </View>

      <AccountCard />

      <View class="p-4 rounded-xl gap-3" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
        <Text class="text-xs font-semibold" style={{ color: c.secondary }}>{t("chooseLangLabel")}</Text>
        <View class="flex-row gap-2">
          <View class="flex-1">
            <ActionButton label="中文" compact primary={prefs.language() === "zh-CN"} press={() => prefs.setLanguage("zh-CN")} />
          </View>
          <View class="flex-1">
            <ActionButton label="English" compact primary={prefs.language() === "en"} press={() => prefs.setLanguage("en")} />
          </View>
        </View>

        <Text class="text-xs font-semibold pt-1" style={{ color: c.secondary }}>{t("themeLabel")}</Text>
        <View class="flex-row gap-2">
          <View class="flex-1">
            <ActionButton label={t("themeLight")} compact primary={prefs.theme() === "light"} press={() => prefs.setTheme("light")} />
          </View>
          <View class="flex-1">
            <ActionButton label={t("themeDark")} compact primary={prefs.theme() === "dark"} press={() => prefs.setTheme("dark")} />
          </View>
        </View>
      </View>

      <View class="gap-2">
        <ActionButton
          label={t("rerunOnboardingBtn")}
          press={() => {
            showWelcomeStep.set(true);
            activeTab.set("setup");
          }}
        />
        <ActionButton
          label={t("openWebConsoleBtn")}
          press={() => { void launchBrowser(flow.result()?.devices_url ?? WEB_DEVICES_URL).catch(() => {}); }}
        />
        <ActionButton
          label={t("githubRepoBtn")}
          primary
          press={() => { void launchBrowser(flow.result()?.github_url ?? GITHUB_REPO_URL).catch(() => {}); }}
        />
      </View>

      <Text class="text-xs" style={{ color: c.muted }}>
        {t("versionLabel")} {(() => {
          const snap = cloudSnapshot();
          const cur = snap?.devices?.find((d) => d.id === snap.device_id);
          return cur?.client_version ? `v${cur.client_version}` : "—";
        })()}
      </Text>
    </View>
  );
}

function SidebarItem(props: { tab: MainTab; label: string; badgeText?: string }) {
  const c = pal();
  const selected = () => activeTab() === props.tab;
  return (
    <View
      role="button"
      onPress={() => {
        activeTab.set(props.tab);
        if (props.tab === "workbench") void workbench.refresh();
      }}
      class="flex-row justify-between items-center px-3 py-2.5 rounded-lg active:opacity-80"
      style={{
        backgroundColor: selected() ? c.panel : "transparent",
        borderColor: selected() ? c.border : "transparent",
        borderWidth: 1,
      }}
    >
      <Text class="text-sm font-medium" style={{ color: selected() ? c.onSurface : c.secondary }}>
        {props.label}
      </Text>
      {props.badgeText ? (
        <Badge label={props.badgeText} tone="alert" theme={prefs.theme()} />
      ) : null}
    </View>
  );
}

export function TrayApp() {
  effect(() => {
    Application.setQuitMode("explicit");
    const stopOpen = UrlScheme.on("open", ({ url }) => {
      handleDeepLinkUrl(url);
    });
    const stopNotice = Notifications.on("press", ({ id }) => { if (/^apr_[1-9][0-9]{0,19}$/.test(id)) showGuard(id); });
    Promise.resolve().then(async () => {
      await prefs.hydrate();
      void connect().catch(() => {});
      await flow.discover();
      const disc = flow.result();
      if (disc?.paired) {
        void refreshCloudSnapshot();
      }
      if (!deepLinkNavigated) {
        if (!prefs.onboardingCompleted() && !disc?.paired) {
          showWelcomeStep.set(true);
          activeTab.set("setup");
        } else {
          showWelcomeStep.set(false);
          activeTab.set(badge() > 0 ? "guard" : "workbench");
        }
      }
    });
    const cloudTimer = setInterval(() => {
      nowMs.set(Date.now());
      if (flow.result()?.paired) {
        void refreshCloudSnapshot();
      }
    }, 30000);
    return () => { clearInterval(cloudTimer); clearReconnectTimer(); stopOpen(); stopNotice(); streamGeneration++; stopStream?.(); flow.cancel(); notices.reset(); };
  });

  effect(() => {
    const c = pal();
    const reveal = () => { open.set(true); Window.get("main")?.focus(); };
    const paused = !prefs.publishDevice() || store.killSwitchState() === "engaged";
    Tray.set({
      title: badge()
        ? [{ text: "mmmux " }, { text: "●", color: c.alert }]
        : paused
          ? [{ text: "mmmux · " }, { text: prefs.language() === "zh-CN" ? "暂停" : "paused", color: c.muted }]
          : [{ text: "mmmux" }],
      tooltip: badge() ? t("trayApprovalsWaiting") : "mmmux",
      onClick: reveal,
      menu: [
        { label: t("trayOpenWorkbench"), onSelect: () => showWorkbench() },
        { label: t("trayOpen"), onSelect: reveal },
        {
          label: prefs.publishDevice() ? t("trayPausePublish") : t("trayResumePublish"),
          onSelect: () => togglePublishDevice(!prefs.publishDevice()),
        },
        {
          label: t("trayOpenWeb"),
          onSelect: () => { void launchBrowser(WEB_DEVICES_URL).catch(() => {}); },
        },
        { role: "quit" },
      ],
    });
  });

  effect(() => { void Storage.setItem("onboarding-funnel-v2", JSON.stringify(flow.events())).catch(() => {}); });

  const c = pal();
  return (
    <Window
      id="main"
      title="MMmux"
      open={open()}
      onOpenChange={event => open.set(event.open)}
      defaultSize={{ width: 1120, height: 720 }}
    >
      <View class="flex-1 flex-row" style={{ backgroundColor: c.surface }}>
        <View
          class="p-3 justify-between"
          style={{ width: 212, backgroundColor: c.chrome, borderRightColor: c.border, borderRightWidth: 1 }}
        >
          <View class="gap-4">
            <View class="px-2 pt-1 gap-1">
              <Text class="text-base font-bold" style={{ color: c.onSurface }}>{t("appName")}</Text>
              <Text class="text-xs" style={{ color: connected() && prefs.publishDevice() ? c.done : c.muted }}>
                ● {connected() ? (prefs.publishDevice() ? t("statusOnline") : t("statusUnpublished")) : t("statusDisconnected")}
              </Text>
            </View>
            <View class="gap-1">
              <SidebarItem tab="workbench" label={t("navWorkbench")} />
              <SidebarItem tab="guard" label={t("navGuard")} badgeText={badge() ? String(badge()) : undefined} />
              <SidebarItem tab="permissions" label={t("navPermissions")} />
              <SidebarItem tab="agents" label={t("navAgents")} />
              <SidebarItem tab="settings" label={t("navSettings")} />
              {activeTab() === "setup" ? <SidebarItem tab="setup" label={t("navSetup")} /> : null}
            </View>
          </View>

          <View class="gap-2">
            {flow.result()?.account ? (
              <View class="px-2.5 py-2 rounded-lg gap-0.5" style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}>
                <Text class="text-xs font-semibold" style={{ color: c.onSurface }}>
                  {cloudSnapshot()?.user_email?.trim() || flow.result()!.account!.device_name}
                </Text>
                <Text class="text-xs" style={{ color: flow.result()!.account!.paired ? c.done : c.warn }}>
                  {flow.result()!.account!.paired ? t("accountPaired") : t("accountUnpaired")}
                </Text>
              </View>
            ) : null}
            {!connected() ? (
              <ActionButton label={t("reconnect")} compact press={() => { void connect(true).catch(() => {}); }} />
            ) : null}
            <ActionButton
              label={t("trayOpenWeb")}
              compact
              press={() => { void launchBrowser(WEB_DEVICES_URL).catch(() => {}); }}
            />
          </View>
        </View>

        <Scroll class="flex-1">
          <View class="p-5">
            {activeTab() === "workbench" ? <WorkbenchView /> : null}
            {activeTab() === "setup" ? <SetupView /> : null}
            {activeTab() === "guard" ? <GuardView /> : null}
            {activeTab() === "permissions" ? <PermissionsView /> : null}
            {activeTab() === "agents" ? <AgentsView /> : null}
            {activeTab() === "settings" ? <SettingsView /> : null}
          </View>
        </Scroll>
      </View>
    </Window>
  );
}

mount(TrayApp);
