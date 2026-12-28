import { LayoutAnimation, Notifications, Storage, Text, UrlScheme, View, effect, mount, reduceMotion, signal } from "nsh";
import { Input } from "nsh/base";
import { Application, Tray, Window } from "nsh/desktop";
import { ApprovalPanel, createNoticeRouter, locateApproval, motionTokens, queueGroups } from "./approval-panel";
import { streamBridge } from "./native";
import { createOnboarding, nativeOnboarding, recovery } from "./onboarding";
import { createTrayStore, type TraySnapshot } from "./state";

const store = createTrayStore();
const open = signal(true);
const focused = signal<string | null>(null);
const section = signal<"setup" | "guard">("setup");
const badge = signal(0);
const connected = signal(false);
const notificationHelp = signal<string | null>(null);
let daemonInstance: string | undefined;
let stopStream: (() => void) | undefined;
let streamGeneration = 0;
const flow = createOnboarding(nativeOnboarding((path, trust) => store.addFolderViaIpc(path, trust), connect));
const notices = createNoticeRouter({
  show(id, title, body) { void Notifications.show({ id, title, body }).catch(() => {}); },
  close(id) { void Notifications.close(id).catch(() => {}); },
  badge: badge.set,
});
const machine = (id?: string) => store.computers().find(computer => computer.id === id)?.name
  ?? flow.result()?.machine ?? id ?? "This Mac";

function showGuard(id: string) {
  focused.set(id);
  section.set("guard");
  open.set(true);
  Window.get("mmmux")?.focus();
}

function connect(startService = false): Promise<void> {
  const generation = ++streamGeneration;
  stopStream?.();
  connected.set(false);
  return new Promise((resolve, reject) => {
    try {
      stopStream = streamBridge(startService ? "watch-or-serve" : "watch", undefined, (message) => {
        if (generation !== streamGeneration) return;
        const snapshot = message.result as TraySnapshot | undefined;
        if (!snapshot?.status || !Array.isArray(snapshot.pending)) return;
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
        resolve();
        notices.update(store.approvalQueue(), queueGroups(store.trayTasks()).done, machine);
      }, (error) => {
        if (generation !== streamGeneration) return;
        connected.set(false);
        store.trayDisconnected();
        notices.update([], [], machine);
        reject(error ?? new Error("daemon_unreachable"));
      });
    } catch (error) { reject(error); }
  });
}

export const porcelainTheme = {
  light: {
    surface: "#f4f7f5",
    panel: "#ffffff",
    raised: "#eaf1ee",
    onSurface: "#10201b",
    primary: "#087f5b",
    onPrimary: "#ffffff",
    done: "#16a34a",
    alert: "#dc2626",
  },
  dark: {
    surface: "#0a1512",
    panel: "#10201b",
    raised: "#162a24",
    onSurface: "#edf5f1",
    primary: "#2fbf8f",
    onPrimary: "#0a1512",
    done: "#3ecf8e",
    alert: "#ff6b6b",
  },
} as const;
const palette = porcelainTheme.dark;

function Button(props: { label: string; press(): void; primary?: boolean; inactive?: boolean }) {
  return <View role="button" onPress={() => { if (!props.inactive) props.press(); }} class="rounded-xl px-4 py-3 items-center"
    style={{ minHeight: 48, backgroundColor: props.primary ? palette.primary : palette.raised, opacity: props.inactive ? 0.5 : 1 }}>
    <Text class="text-sm font-semibold" style={{ color: props.primary ? palette.onPrimary : palette.onSurface }}>{props.label}</Text>
  </View>;
}

function Setup() {
  const token = signal("");
  const needsToken = () => flow.failure() === "device_unpaired" || flow.failure() === "pairing_failed";
  function submitToken() {
    if (flow.busy() || !token().trim()) return;
    const input = token();
    token.set("");
    void flow.pair(input);
  }
  const problem = () => { const code = flow.failure(); return code ? recovery[code] : null; };
  return <View class="gap-4 p-4" style={{ backgroundColor: palette.panel, borderRadius: 12 }}>
    <Text class="text-xs text-muted-foreground">Step {flow.step()} of 3</Text>
    <Text class="text-lg font-semibold text-foreground">{flow.step() === 1 ? "Find your AI and local service" : flow.step() === 2 ? "Choose folders AI can access" : "Connect your AI account"}</Text>
    {flow.completed() ? <Text class="text-sm font-semibold" style={{ color: palette.done }}>First read succeeded</Text> : null}
    {flow.step() === 1 && flow.busy() ? <View class="gap-2">
      <View style={{ backgroundColor: palette.raised, height: 16, width: 220, borderRadius: 6 }} />
      <Text class="text-sm text-muted-foreground">Checking installed apps and the local service…</Text>
    </View> : null}
    {flow.step() === 1 ? flow.result()?.clients.map(client => <Text class="text-sm text-foreground">{client}</Text>) : null}
    {flow.step() === 2 ? <>
      <Text class="text-sm text-muted-foreground">Only share a folder you want AI to read. File changes still require approval.</Text>
      <View role="button" onPress={() => flow.readAllowed.update(value => !value)} style={{ minHeight: 48 }} class="justify-center">
        <Text class="text-sm text-foreground">{flow.readAllowed() ? "☑" : "☐"} Allow read-only access inside the folder</Text>
      </View>
      {flow.readAllowed() ? <View role="button" onPress={() => flow.sessionTrust.update(value => !value)} style={{ minHeight: 48 }} class="justify-center">
        <Text class="text-sm text-foreground">{flow.sessionTrust() ? "☑" : "☐"} Trust this folder for the session</Text>
      </View> : null}
      <Text class="text-xs text-muted-foreground">{flow.readAllowed() && flow.sessionTrust()
        ? "Revoke this access any time in Guard. Pausing AI access also ends the trust."
        : flow.readAllowed() ? "The folder stays in the local service’s folder list until it restarts or you remove it."
        : "Approve the first read in Guard when the request appears."}</Text>
    </> : null}
    {flow.step() === 3 && !flow.completed() ? <Text class="text-sm text-muted-foreground">
      {flow.busy() ? "Waiting for browser authorization and the first read…" : "Authorize in your default browser. mmmux will verify access by listing the chosen folder."}
    </Text> : null}
    {problem() ? <>
      <Text class="text-sm text-foreground">{problem()!.message}</Text>
      <Button label={problem()!.action} inactive={flow.busy()} press={() => { void flow.recover(); }} primary />
      {needsToken() ? <>
        <Input value={token()} onChange={event => token.set(event.value)} onSubmit={submitToken} masked
          maxLength={4096} autoCorrect={false} autoComplete="off" autoCapitalize="none" placeholder="Setup token"
          class="rounded-md bg-secondary p-3 text-foreground" />
        <Button label="Pair this computer" inactive={flow.busy() || !token().trim()} press={submitToken} />
        <Button label="Pairing complete · Check again" press={() => { void flow.discover(); }} />
      </> : null}
    </> : !flow.completed() ? <Button primary inactive={flow.busy()}
      label={flow.step() === 1 ? "Check connection" : flow.step() === 2 ? "Choose folder" : "Authorize in browser"}
      press={() => {
        if (flow.step() === 1) void flow.discover();
        else if (flow.step() === 2) void flow.chooseFolder();
        else flow.authorize();
      }} /> : <Button label="Open Guard" press={() => section.set("guard")} primary />}
  </View>;
}

export function TrayApp() {
  effect(() => {
    Application.setQuitMode("explicit");
    const stopOpen = UrlScheme.on("open", ({ url }) => { const id = locateApproval(url); if (id) showGuard(id); });
    const stopNotice = Notifications.on("press", ({ id }) => { if (/^apr_[1-9][0-9]{0,19}$/.test(id)) showGuard(id); });
    Promise.resolve().then(() => { void connect().catch(() => {}); void flow.discover(); });
    return () => { stopOpen(); stopNotice(); streamGeneration++; stopStream?.(); flow.cancel(); notices.reset(); };
  });
  effect(() => {
    const reveal = () => { open.set(true); Window.get("mmmux")?.focus(); };
    Tray.set({ title: badge() ? [{ text: "mmmux " }, { text: "●", color: palette.alert }] : [{ text: "mmmux" }],
      tooltip: badge() ? "mmmux approvals waiting" : "mmmux", onClick: reveal,
      menu: [{ label: "Open mmmux", onSelect: reveal }, { role: "quit" }],
    });
  });
  effect(() => { void Storage.setItem("onboarding-funnel-v2", JSON.stringify(flow.events())).catch(() => {}); });
  const kill = () => store.killSwitchState();
  return <Window id="mmmux" title="mmmux" open={open()} onOpenChange={event => open.set(event.open)} defaultSize={{ width: 480, height: 650 }}>
    <View class="flex-1 gap-3 p-4" style={{ backgroundColor: palette.surface }}>
      <View class="flex-row justify-between items-center">
        <View>
          <Text class="text-lg font-semibold text-foreground">mmmux</Text>
          <Text class="text-xs text-muted-foreground">{kill() === "engaged" ? "AI access paused" : kill() === "unknown" ? "Access unconfirmed" : "Local service connected"}</Text>
        </View>
        <Button label={kill() === "engaged" ? "Resume AI access" : "Pause all AI access"}
          inactive={store.killSwitchBusy()} press={() => { void store.setKillSwitchViaIpc(kill() !== "engaged"); }} />
      </View>
      {store.relayRttMs() !== null ? <Text class="text-xs text-muted-foreground">Relay RTT: {store.relayRttMs()} ms</Text> : null}
      {store.fullAccessEnabled() ? <Text class="text-xs font-medium text-destructive">Full Access (Unsandboxed) Active</Text> : null}
      {store.killSwitchMutationError() ? <Text class="text-xs text-destructive">{store.killSwitchMutationError()}</Text> : null}
      <View class="flex-row gap-2">
        <Button label="Setup" primary={section() === "setup"} press={() => section.set("setup")} />
        <Button label={badge() ? "Guard · " + badge() : "Guard"} primary={section() === "guard"} press={() => section.set("guard")} />
        {!connected() ? <Button label="Reconnect" press={() => { void connect().catch(() => {}); }} /> : null}
      </View>
      {section() === "setup" ? <Setup /> : <>
        <Button label="Enable system notifications" press={() => {
          void Notifications.requestPermission().then(permission => {
            notificationHelp.set(permission === "granted" ? "System notifications enabled" : "Review mmmux notifications in System Settings.");
          }, () => notificationHelp.set("System notifications unavailable. Guard and the menu bar still show approvals."));
        }} />
        {notificationHelp() ? <Text class="text-xs text-muted-foreground">{notificationHelp()}</Text> : null}
        <ApprovalPanel pending={store.approvalQueue()} settled={store.recentApprovals()} tasks={store.trayTasks()} trusted={store.trustedFolders()}
          focused={focused()} paused={kill() !== "resumed"} busy={store.approvalBusy()} machine={machine} notices={notices}
          decide={(decision, id) => { void store.submitDecisionViaIpc(decision, id); }} revoke={() => { void store.revokeAllTrust(); }} />
        {store.ipcErrorMessage() ? <Text class="text-xs text-destructive">{store.ipcErrorMessage()}</Text> : null}
      </>}
    </View>
  </Window>;
}

mount(TrayApp);
