import { LayoutAnimation, Notifications, Scroll, Storage, Text, UrlScheme, View, effect, mount, reduceMotion, signal } from "nsh";
import { Button, Input, Switch } from "nsh/base";
import { Application, Tray, Window } from "nsh/desktop";
import { ApprovalPanel, createNoticeRouter, locateApproval, motionTokens, queueGroups } from "./approval-panel";
import { porcelainTheme, translate, type MessageKey, type Palette } from "./i18n";
import { callBridge, launchBrowser, streamBridge } from "./native";
import { createOnboarding, nativeOnboarding, recovery, type DetectedAgent } from "./onboarding";
import { createPreferencesStore, type TrayPreferencesData } from "./preferences";
import { createTrayStore, type TraySnapshot } from "./state";

export { porcelainTheme };

type MainTab = "guard" | "permissions" | "agents" | "settings" | "setup";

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
const prefs = createPreferencesStore();
const open = signal(true);
const focused = signal<string | null>(null);
const activeTab = signal<MainTab>("guard");
const showWelcomeStep = signal(true);
const badge = signal(0);
const connected = signal(false);
const notificationHelp = signal<string | null>(null);
const folderBusy = signal(false);
const folderError = signal<string | null>(null);
const cloudSnapshot = signal<CloudSnapshot | null>(null);
const cloudBusy = signal(false);
const revokingClientId = signal<string | null>(null);
let daemonInstance: string | undefined;
let stopStream: (() => void) | undefined;
let streamGeneration = 0;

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
  focused.set(id);
  activeTab.set("guard");
  open.set(true);
  Window.get("mmmux")?.focus();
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

function ActionButton(props: { label: string; press(): void; primary?: boolean; danger?: boolean; compact?: boolean; inactive?: boolean }) {
  const c = pal();
  const bg = props.primary ? c.primary : props.danger ? c.alert : c.raised;
  const fg = props.primary || props.danger ? c.onPrimary : c.onSurface;
  return (
    <Button
      disabled={Boolean(props.inactive)}
      onPress={() => { if (!props.inactive) props.press(); }}
      class={props.compact
        ? "rounded-lg px-3 py-2 items-center justify-center active:opacity-80"
        : "rounded-xl px-4 py-3 items-center justify-center active:opacity-80"}
      style={{
        minHeight: props.compact ? 34 : 42,
        backgroundColor: bg,
        borderColor: props.primary || props.danger ? bg : c.border,
        borderWidth: 1,
        opacity: props.inactive ? 0.5 : 1,
      }}
    >
      <Text class={props.compact ? "text-xs font-semibold" : "text-sm font-semibold"} style={{ color: fg }}>
        {props.label}
      </Text>
    </Button>
  );
}

function SwitchRow(props: { title: string; desc: string; value: boolean; onToggle(next: boolean): void }) {
  const c = pal();
  return (
    <View
      class="flex-row justify-between items-center gap-3 p-3.5 rounded-xl"
      style={{ backgroundColor: c.panel, borderColor: c.border, borderWidth: 1 }}
    >
      <View class="flex-1 gap-1">
        <Text class="text-sm font-semibold" style={{ color: c.onSurface }}>{props.title}</Text>
        <Text class="text-xs" style={{ color: c.muted }}>{props.desc}</Text>
      </View>
      <Switch
        checked={props.value}
        accessibilityLabel={props.title}
        onChange={(e) => props.onToggle(e.checked)}
        trackClass="w-11 h-6 rounded-full p-0.5 justify-center"
        trackStyle={{ backgroundColor: props.value ? c.primary : c.border }}
        thumbClass="w-5 h-5 rounded-full"
        thumbStyle={{
          backgroundColor: c.panel,
          transform: [{ translateX: props.value ? 20 : 0 }],
        }}
      />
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
    activeTab.set("guard");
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
          <Button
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
          </Button>
          <Button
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
          </Button>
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
          <Button onPress={() => flow.readAllowed.update(value => !value)} class="py-2 items-start">
            <Text class="text-sm" style={{ color: c.onSurface }}>{flow.readAllowed() ? "☑" : "☐"} {t("allowReadLabel")}</Text>
          </Button>
          {flow.readAllowed() ? (
            <Button onPress={() => flow.sessionTrust.update(value => !value)} class="py-2 items-start">
              <Text class="text-sm" style={{ color: c.onSurface }}>{flow.sessionTrust() ? "☑" : "☐"} {t("sessionTrustLabel")}</Text>
            </Button>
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
        <Button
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
        </Button>
        <Button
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
        </Button>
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
  const oauthClients = () => cloudSnapshot()?.authorized_clients ?? [];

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
            {t("cloudClientsHeading")} ({oauthClients().length})
          </Text>
          <Text class="text-xs" style={{ color: c.muted }}>{t("cloudClientsSub")}</Text>
        </View>
        {oauthClients().length ? (
          <View class="gap-1.5">
            {oauthClients().map((client) => {
              const revoking = revokingClientId() === client.client_id;
              const meta = [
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
                    {meta ? <Text class="text-xs" style={{ color: c.muted }}>{meta}</Text> : null}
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
    <Button
      selected={selected()}
      onPress={() => activeTab.set(props.tab)}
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
        <View class="rounded-full px-2 py-0.5" style={{ backgroundColor: c.alert }}>
          <Text class="text-xs font-semibold" style={{ color: c.onPrimary }}>{props.badgeText}</Text>
        </View>
      ) : null}
    </Button>
  );
}

export function TrayApp() {
  effect(() => {
    Application.setQuitMode("explicit");
    const stopOpen = UrlScheme.on("open", ({ url }) => { const id = locateApproval(url); if (id) showGuard(id); });
    const stopNotice = Notifications.on("press", ({ id }) => { if (/^apr_[1-9][0-9]{0,19}$/.test(id)) showGuard(id); });
    Promise.resolve().then(async () => {
      await prefs.hydrate();
      void connect().catch(() => {});
      await flow.discover();
      const disc = flow.result();
      if (disc?.paired) {
        void refreshCloudSnapshot();
      }
      if (!prefs.onboardingCompleted() && !disc?.paired) {
        showWelcomeStep.set(true);
        activeTab.set("setup");
      } else {
        showWelcomeStep.set(false);
        activeTab.set("guard");
      }
    });
    const cloudTimer = setInterval(() => {
      if (flow.result()?.paired) {
        void refreshCloudSnapshot();
      }
    }, 30000);
    return () => { clearInterval(cloudTimer); clearReconnectTimer(); stopOpen(); stopNotice(); streamGeneration++; stopStream?.(); flow.cancel(); notices.reset(); };
  });

  effect(() => {
    const c = pal();
    const reveal = () => { open.set(true); Window.get("mmmux")?.focus(); };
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
      id="mmmux"
      title="MMmux"
      open={open()}
      onOpenChange={event => open.set(event.open)}
      defaultSize={{ width: 780, height: 580 }}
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
