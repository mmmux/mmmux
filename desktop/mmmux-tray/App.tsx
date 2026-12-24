import { mount, Text, View } from "nsh";
import { createTrayStore, type NavTab } from "./state";

const store = createTrayStore();

function NavButton(props: { tab: NavTab; label: string }) {
  const selected = () => store.activeTab() === props.tab;
  return (
    <View
      role="button"
      onPress={() => store.activeTab.set(props.tab)}
      class={
        selected()
          ? "flex-1 rounded-md bg-primary px-3 py-2 items-center"
          : "flex-1 rounded-md bg-secondary px-3 py-2 items-center"
      }
    >
      <Text class={selected() ? "text-xs font-semibold text-primary-foreground" : "text-xs text-foreground"}>
        {props.label}
      </Text>
    </View>
  );
}

function ComputersView() {
  return (
    <View class="gap-3">
      <View class="rounded-lg border border-border bg-card p-3 gap-2">
        <View class="flex-row justify-between items-center">
          <Text class="text-xs font-semibold text-foreground">
            mmmuxd.sock · {store.ipcSyncState()}
          </Text>
          <Text class="text-xs font-medium text-primary">
            {store.activeRegion() ? `${store.p2pIndicator()} · ${store.activeRegion()}` : store.p2pIndicator()}
          </Text>
        </View>
        {store.ipcErrorMessage() ? (
          <Text class="text-xs text-destructive">IPC Error: {store.ipcErrorMessage()}</Text>
        ) : null}
        <Text class="text-xs text-muted-foreground">Last IPC: {store.ipcLastMethod()}</Text>
        <View class="flex-row gap-2">
          <View
            role="button"
            onPress={() => {
              void store.syncFromDaemon();
            }}
            class="flex-1 rounded-md bg-secondary px-2 py-1 items-center"
          >
            <Text class="text-xs text-foreground">Sync IPC</Text>
          </View>
          <View
            role="button"
            onPress={() => store.startUdpProbe()}
            class="flex-1 rounded-md bg-secondary px-2 py-1 items-center"
          >
            <Text class="text-xs text-foreground">Probe UDP</Text>
          </View>
          <View
            role="button"
            onPress={() => store.promoteDirectP2p(4.8)}
            class="flex-1 rounded-md bg-secondary px-2 py-1 items-center"
          >
            <Text class="text-xs text-foreground">Promote P2P</Text>
          </View>
          <View
            role="button"
            onPress={() => store.triggerZeroDropFailover()}
            class="flex-1 rounded-md bg-secondary px-2 py-1 items-center"
          >
            <Text class="text-xs text-foreground">Simulate 1.5s Failover</Text>
          </View>
        </View>
      </View>

      <Text class="text-sm font-semibold text-foreground">Fleet Computers</Text>
      {store.computers().map((c) => (
        <View class="rounded-lg border border-border bg-card p-3 gap-1">
          <View class="flex-row justify-between items-center">
            <Text class="text-sm font-medium text-foreground">{c.name}</Text>
            <Text class="text-xs text-muted-foreground">
              {store.killSwitchState() === "engaged"
                ? "Paused"
                : store.killSwitchState() === "unknown"
                  ? "Unconfirmed"
                  : c.routeLabel}
            </Text>
          </View>
        </View>
      ))}

      <View class="flex-row justify-between items-center pt-2">
        <Text class="text-sm font-semibold text-foreground">Authorized Folders</Text>
        <View
          role="button"
          onPress={() => store.addDemoFolder()}
          class="rounded-md bg-secondary px-3 py-1"
        >
          <Text class="text-xs font-medium text-foreground">Add Folder</Text>
        </View>
      </View>
      {store.authorizedFolders().map((folder) => (
        <View class="rounded-md border border-border bg-card px-3 py-2">
          <Text class="text-xs text-foreground">{folder}</Text>
        </View>
      ))}
    </View>
  );
}

function ConnectAiView() {
  return (
    <View class="gap-3">
      <Text class="text-sm font-semibold text-foreground">Dual-Engine 30s Connect</Text>
      <View class="rounded-lg border border-border bg-card p-3 gap-2">
        <Text class="text-xs font-semibold text-foreground">Engine 1: Remote MCP (OAuth 2.1)</Text>
        <Text class="text-xs text-muted-foreground">https://app.mmmux.com/mcp</Text>
        <View
          role="button"
          onPress={() => store.copiedMcpEndpoint.set(true)}
          class="rounded-md bg-primary px-3 py-2 items-center"
        >
          <Text class="text-xs font-semibold text-primary-foreground">
            {store.copiedMcpEndpoint() ? "Copied MCP URL" : "Copy MCP Endpoint"}
          </Text>
        </View>
      </View>

      <View class="rounded-lg border border-border bg-card p-3 gap-1">
        <Text class="text-xs font-semibold text-foreground">Engine 2: mmmux Browser Extension</Text>
        <Text class="text-xs text-muted-foreground">
          Full-duplex bridge for Personal ChatGPT Web, Gemini, DeepSeek &amp; Doubao.
        </Text>
      </View>

      <View class="rounded-lg border border-border bg-card p-3 gap-2">
        <Text class="text-xs font-semibold text-foreground">Tool Profile</Text>
        <View class="flex-row gap-2">
          <View
            role="button"
            onPress={() => store.toolProfile.set("consumer6")}
            class={
              store.toolProfile() === "consumer6"
                ? "flex-1 rounded-md bg-primary px-2 py-2 items-center"
                : "flex-1 rounded-md bg-secondary px-2 py-2 items-center"
            }
          >
            <Text class={store.toolProfile() === "consumer6" ? "text-xs text-primary-foreground" : "text-xs text-foreground"}>
              Consumer 6-Tool
            </Text>
          </View>
          <View
            role="button"
            onPress={() => store.toolProfile.set("pro18")}
            class={
              store.toolProfile() === "pro18"
                ? "flex-1 rounded-md bg-primary px-2 py-2 items-center"
                : "flex-1 rounded-md bg-secondary px-2 py-2 items-center"
            }
          >
            <Text class={store.toolProfile() === "pro18" ? "text-xs text-primary-foreground" : "text-xs text-foreground"}>
              Pro 18-Tool
            </Text>
          </View>
        </View>
      </View>
    </View>
  );
}

function GuardView() {
  const planLabel = () => {
    const t = store.planTier();
    if (t === "personal") return "Personal · Write & Agent Unlocked";
    if (t === "pro") return "Pro Fleet · P2P & Multi-Machine";
    return "Free Read-Only Starter";
  };

  const apr = () => store.pendingApproval();

  return (
    <View class="gap-3">
      <View class="rounded-lg border border-border bg-card p-3 gap-2">
        <Text class="text-xs font-semibold text-foreground">{planLabel()}</Text>
        {store.planTier() === "free_starter" ? (
          <View class="flex-row gap-2">
            <View
              role="button"
              onPress={() => store.upgradePlan("personal")}
              class="flex-1 rounded-md bg-primary px-2 py-2 items-center"
            >
              <Text class="text-xs font-semibold text-primary-foreground">Enable Personal</Text>
            </View>
            <View
              role="button"
              onPress={() => store.upgradePlan("pro")}
              class="flex-1 rounded-md bg-secondary px-2 py-2 items-center"
            >
              <Text class="text-xs font-semibold text-foreground">Enable Pro</Text>
            </View>
          </View>
        ) : (
          <Text class="text-xs text-muted-foreground">Hot-unlock active across connected AI sessions.</Text>
        )}
      </View>

      {apr() ? (
        <View class="rounded-lg border border-border bg-card p-3 gap-2">
          <Text class="text-xs font-semibold text-foreground">
            Tier 3 Approval ({apr()!.holdSeconds}s Hold) · {apr()!.approvalId}
          </Text>
          <Text class="text-xs text-muted-foreground">
            {apr()!.tool} → {apr()!.target} [{apr()!.status}]
          </Text>
          {store.ipcErrorMessage() ? (
            <Text class="text-xs text-destructive">IPC Error: {store.ipcErrorMessage()}</Text>
          ) : null}
          <View class="flex-row gap-2">
            <View
              role="button"
              onPress={() => {
                const id = apr()?.approvalId;
                if (id) void store.submitDecisionViaIpc("AllowOnce", id);
              }}
              class="flex-1 rounded-md bg-primary px-2 py-2 items-center"
            >
              <Text class="text-xs font-semibold text-primary-foreground">Allow Once</Text>
            </View>
            <View
              role="button"
              onPress={() => {
                const id = apr()?.approvalId;
                if (id) void store.submitDecisionViaIpc("TrustFolderSession", id);
              }}
              class="flex-1 rounded-md bg-secondary px-2 py-2 items-center"
            >
              <Text class="text-xs font-medium text-foreground">Trust Folder</Text>
            </View>
            <View
              role="button"
              onPress={() => {
                const id = apr()?.approvalId;
                if (id) void store.submitDecisionViaIpc("Deny", id);
              }}
              class="flex-1 rounded-md bg-destructive px-2 py-2 items-center"
            >
              <Text class="text-xs font-semibold text-primary-foreground">Deny</Text>
            </View>
          </View>
        </View>
      ) : (
        <View class="rounded-lg border border-border bg-card p-3">
          <Text class="text-xs text-muted-foreground">No pending Tier 3 approvals</Text>
        </View>
      )}

      <Text class="text-xs font-semibold text-foreground">Wake Router Inbox</Text>
      {store.wakeEvents().length > 0 ? (
        store.wakeEvents().map((ev) => (
          <View class="rounded-lg border border-border bg-card p-3 gap-2">
            <View class="flex-row justify-between items-center">
              <Text class="text-xs font-semibold text-foreground">
                {ev.pane_id} · {ev.outcome}
              </Text>
              <Text class="text-xs text-muted-foreground">{ev.event_id}</Text>
            </View>
            <Text class="text-xs text-muted-foreground">{ev.compact_summary}</Text>
            <View class="flex-row gap-2">
              {ev.outcome === "blocked" ? (
                <View
                  role="button"
                  onPress={() => {
                    void store.resolveBlockedWakeInTray(ev.event_id, "AllowOnce");
                  }}
                  class="flex-1 rounded-md bg-primary px-2 py-1 items-center"
                >
                  <Text class="text-xs font-semibold text-primary-foreground">Resolve In Tray</Text>
                </View>
              ) : null}
              <View
                role="button"
                onPress={() => {
                  void store.copyCompactWakeReceipt(ev.event_id);
                }}
                class="flex-1 rounded-md bg-secondary px-2 py-1 items-center"
              >
                <Text class="text-xs text-foreground">Copy [mmmux wake]</Text>
              </View>
            </View>
          </View>
        ))
      ) : (
        <View class="rounded-lg border border-border bg-card p-3">
          <Text class="text-xs text-muted-foreground">No pending Wake notifications</Text>
        </View>
      )}
      {store.lastCopiedWakeReceipt() ? (
        <Text class="text-xs text-primary">Copied: {store.lastCopiedWakeReceipt()}</Text>
      ) : null}

      <Text class="text-xs font-semibold text-foreground">Tier 2 Scoped Automation Rules</Text>
      {store.automationRules().map((r) => (
        <View class="rounded-md border border-border bg-card px-3 py-2 flex-row justify-between items-center">
          <Text class="text-xs text-foreground">{r.label} ({r.scope})</Text>
          <Text class="text-xs text-muted-foreground">{r.remainingUses} left</Text>
        </View>
      ))}
    </View>
  );
}

function ActivityView() {
  return (
    <View class="gap-3">
      <Text class="text-sm font-semibold text-foreground">Local Audit Stream</Text>
      {store.activities().map((a) => (
        <View class="rounded-lg border border-border bg-card p-3 gap-1">
          <View class="flex-row justify-between items-center">
            <Text class="text-xs font-semibold text-foreground">{a.tool}</Text>
            <Text class="text-xs text-muted-foreground">{a.status}</Text>
          </View>
          <Text class="text-xs text-muted-foreground">
            {a.route} · {a.sourceDevice}
          </Text>
        </View>
      ))}
    </View>
  );
}

export function App() {
  const headerSubtitle = () => {
    const state = store.killSwitchState();
    if (state === "engaged") return "Kill Switch Engaged";
    if (state === "unknown") return "Kill Switch Unknown · Unconfirmed";
    return "MM MUX · Connected";
  };

  const killSwitchButtonLabel = () => {
    const state = store.killSwitchState();
    if (state === "engaged") return "Resume Connection";
    if (state === "unknown") return "Retry Pause (Unconfirmed)";
    return "Pause All AI Access";
  };

  return (
    <View class="flex-1 bg-background p-4 gap-3">
      {/* Persistent Header + Global Kill Switch */}
      <View class="flex-row justify-between items-center">
        <View>
          <Text class="text-base font-bold text-foreground">mmmux</Text>
          <Text class="text-xs text-muted-foreground">{headerSubtitle()}</Text>
        </View>
        <View
          role="button"
          onPress={() => {
            const next = store.killSwitchState() !== "engaged";
            void store.setKillSwitchViaIpc(next);
          }}
          class={
            store.killSwitchState() === "engaged"
              ? "rounded-md bg-primary px-3 py-2"
              : "rounded-md bg-destructive px-3 py-2"
          }
        >
          <Text class="text-xs font-semibold text-primary-foreground">
            {killSwitchButtonLabel()}
          </Text>
        </View>
      </View>

      {store.killSwitchState() === "unknown"
        || store.killSwitchMutationError() !== null
        || store.ipcSyncState() === "error"
        || store.ipcSyncState() === "degraded" ? (
        <View class="rounded-md border border-destructive bg-card px-3 py-2">
          <Text class="text-xs text-destructive">
            IPC Error: {store.killSwitchMutationError() ?? store.ipcErrorMessage() ?? "Kill switch state unconfirmed"}
          </Text>
        </View>
      ) : null}

      {/* 4 Minimalist Navigation Tabs */}
      <View class="flex-row gap-2">
        <NavButton tab="computers" label="Computers" />
        <NavButton tab="connect" label="Connect AI" />
        <NavButton tab="guard" label="Guard" />
        <NavButton tab="activity" label="Activity" />
      </View>

      {/* Active Tab Content */}
      {store.activeTab() === "computers" ? <ComputersView /> : null}
      {store.activeTab() === "connect" ? <ConnectAiView /> : null}
      {store.activeTab() === "guard" ? <GuardView /> : null}
      {store.activeTab() === "activity" ? <ActivityView /> : null}
    </View>
  );
}

mount(App);
