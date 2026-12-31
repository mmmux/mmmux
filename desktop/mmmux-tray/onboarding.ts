import { signal } from "nsh";
import { callBridge, launchBrowser, streamBridge } from "./native";

export const funnelStages = ["install", "device_registered", "folder_selected", "oauth_completed", "first_read_success"] as const;
export type FunnelStage = typeof funnelStages[number];

export interface DetectedAgent {
  id: string;
  name: string;
  kind: "cli" | "desktop" | "extension";
  available: boolean;
  path?: string | null;
}

export interface AccountInfo {
  paired: boolean;
  device_id: string;
  device_name: string;
  tenant_id: string;
  region: string;
  hub_url: string;
}

export interface McpTakeoverCandidate {
  id: string;
  name: string;
  config_path: string;
  exists: boolean;
  current_mode: "cloud_url" | "local_superset" | "unconfigured" | string;
  upgrade_recommended: boolean;
  has_backup: boolean;
}

export interface Discovery {
  clients: string[];
  detected_agents?: DetectedAgent[];
  mcp_takeover_candidates?: McpTakeoverCandidate[];
  machine: string;
  paired: boolean;
  account?: AccountInfo | null;
  daemon_running: boolean;
  connections_url: string;
  devices_url?: string;
  github_url?: string;
  preferences?: Record<string, unknown>;
}
export type OAuthProgress = "oauth_completed" | "first_read_success";
type OAuthTiming = { stage_elapsed_ms: number[]; onboarding_elapsed_ms: number; uploaded_stages: number };
export interface OnboardingPort {
  discover(): Promise<Discovery>;
  pair?(token: string): Promise<void>;
  pick(): Promise<string | null>;
  add(folder: string, sessionTrust: boolean): Promise<void>;
  beginOAuth(folder: string, progress: (event: OAuthProgress) => void, end: (error: Error | null) => void,
    timing: OAuthTiming, uploaded: (count: number) => void): () => void;
  openBrowser(url: string): Promise<void>;
  startService?(): Promise<void>;
}

export const recovery = {
  device_unpaired: { message: "Create a setup token in Connections and enter it to pair this computer.", action: "Open Connections" },
  pairing_invalid: { message: "The saved pairing could not be read. Check your local pairing settings.", action: "Check again" },
  pairing_failed: { message: "Pairing failed. Check the setup token and your cloud connection, then try again.", action: "Open Connections" },
  daemon_unreachable: { message: "The local mmmux service is unavailable. Start mmmuxd and check again.", action: "Start local service" },
  no_clients: { message: "No supported AI app or browser extension was found. Choose a client or continue with a browser you already use.", action: "Continue with browser" },
  folder_denied: { message: "This folder cannot be shared. Choose a different folder.", action: "Choose another folder" },
  folder_picker_unavailable: { message: "The system folder picker could not open.", action: "Choose folder" },
  oauth_denied: { message: "Browser authorization was declined.", action: "Authorize again" },
  oauth_timed_out: { message: "Browser authorization timed out.", action: "Authorize again" },
  oauth_registration_failed: { message: "The cloud sign-in service could not register this app.", action: "Authorize again" },
  oauth_exchange_failed: { message: "The browser sign-in could not be confirmed.", action: "Authorize again" },
  oauth_listener_unavailable: { message: "The app could not receive the browser sign-in. Try opening a new authorization.", action: "Authorize again" },
  browser_unavailable: { message: "The default browser could not open the authorization page.", action: "Authorize again" },
  first_read_failed: { message: "Authorization succeeded. The first read failed. Check that this computer is online and the selected folder is shared.", action: "Retry connection" },
  bridge_unavailable: { message: "The native bridge is unavailable. Open the packaged mmmux app and check again.", action: "Check connection" },
} as const;
export type RecoveryCode = keyof typeof recovery;

export function createOnboarding(port: OnboardingPort, clock = () => Date.now()) {
  const started = clock();
  const events = signal<Array<{ event: FunnelStage; duration_ms: number }>>([{ event: "install", duration_ms: 0 }]);
  const step = signal<1 | 2 | 3>(1);
  const busy = signal(false);
  const result = signal<Discovery | null>(null);
  const failure = signal<RecoveryCode | null>(null);
  const folder = signal<string | null>(null);
  const readAllowed = signal(true);
  const sessionTrust = signal(true);
  const completed = signal(false);
  let generation = 0;
  let stopOAuth: (() => void) | undefined;
  let continueWithoutClient = false;
  let uploadedStages = 0;
  const record = (event: FunnelStage) => {
    if (funnelStages[events().length] === event) {
      events.update((previous) => [...previous, { event, duration_ms: Math.max(0, clock() - started) }]);
    }
  };
  const fail = (error: unknown, fallback: RecoveryCode) => {
    const code = error instanceof Error ? error.message : "";
    failure.set(Object.prototype.hasOwnProperty.call(recovery, code) ? code as RecoveryCode : fallback);
  };

  async function discover() {
    if (busy()) return;
    const attempt = ++generation;
    busy.set(true);
    failure.set(null);
    try {
      const found = await port.discover();
      if (attempt !== generation) return;
      result.set(found);
      if (!found.paired) { failure.set("device_unpaired"); return; }
      record("device_registered");
      if (!found.daemon_running) { failure.set("daemon_unreachable"); return; }
      if (!found.clients.length && !continueWithoutClient) { failure.set("no_clients"); return; }
      step.set(2);
    } catch (error) {
      if (attempt === generation) fail(error, "bridge_unavailable");
    } finally {
      if (attempt === generation) busy.set(false);
    }
  }

  async function chooseFolder() {
    if (busy() || step() !== 2) return;
    const attempt = ++generation;
    busy.set(true);
    failure.set(null);
    try {
      const chosen = await port.pick();
      if (!chosen || attempt !== generation) return;
      if (readAllowed()) await port.add(chosen, sessionTrust());
      if (attempt !== generation) return;
      folder.set(chosen);
      record("folder_selected");
      step.set(3);
    } catch (error) {
      if (attempt === generation) fail(error, "folder_denied");
    } finally {
      if (attempt === generation) busy.set(false);
    }
  }

  async function pair(token: string) {
    if (busy() || step() !== 1 || !port.pair || !token.trim()) return;
    const attempt = ++generation;
    busy.set(true);
    try {
      await port.pair(token);
    } catch (error) {
      if (attempt === generation) fail(error, "pairing_failed");
      return;
    } finally {
      if (attempt === generation) busy.set(false);
    }
    if (attempt === generation) await discover();
  }

  function authorize() {
    const selected = folder();
    if (busy() || completed() || step() !== 3 || !selected) return;
    const attempt = ++generation;
    busy.set(true);
    failure.set(null);
    try {
      stopOAuth = port.beginOAuth(selected, (event) => {
        if (attempt !== generation) return;
        record(event);
        if (event === "first_read_success") completed.set(true);
      }, (error) => {
        if (attempt !== generation) return;
        busy.set(false);
        stopOAuth = undefined;
        if (error && !completed()) fail(error, "oauth_exchange_failed");
      }, { stage_elapsed_ms: events().slice(0, 3).map(item => item.duration_ms), onboarding_elapsed_ms: Math.max(0, clock() - started),
        uploaded_stages: uploadedStages }, (count) => { if (attempt === generation) uploadedStages = count; });
    } catch (error) {
      busy.set(false);
      fail(error, "oauth_exchange_failed");
    }
  }

  async function recover() {
    switch (failure()) {
      case "device_unpaired":
      case "pairing_failed":
        try { await port.openBrowser(result()?.connections_url ?? "https://app.mmmux.com/connections"); }
        catch { failure.set("browser_unavailable"); }
        return;
      case "no_clients": continueWithoutClient = true; await discover(); return;
      case "daemon_unreachable":
        if (port.startService) {
          try { await port.startService(); } catch (error) { fail(error, "daemon_unreachable"); return; }
        }
        await discover();
        return;
      default:
        if (step() === 1) await discover();
        else if (step() === 2) await chooseFolder();
        else authorize();
    }
  }

  return { step, busy, result, failure, folder, readAllowed, sessionTrust, events, completed,
    discover, chooseFolder, pair, authorize, recover,
    cancel() { generation++; stopOAuth?.(); stopOAuth = undefined; busy.set(false); },
  };
}

export function nativeOnboarding(add: OnboardingPort["add"], connect?: (start: boolean) => Promise<void>): OnboardingPort {
  return {
    discover: async () => await callBridge("discover") as unknown as Discovery,
    pair: async (token) => { await callBridge("pair", JSON.stringify(token)); },
    pick: async () => (await callBridge("folder")).folder as string | null,
    add,
    startService: connect ? () => connect(true) : undefined,
    openBrowser: launchBrowser,
    beginOAuth(folder, progress, end, timing, uploaded) {
      let cancelled = false;
      const stop = streamBridge("oauth", JSON.stringify({ folder, ...timing }), (message) => {
        if (message.event === "browser" && typeof message.url === "string") {
          void launchBrowser(message.url).catch(() => {
            cancelled = true;
            stop();
            end(new Error("browser_unavailable"));
          });
        } else if (message.event === "oauth_completed" || message.event === "first_read_success") {
          progress(message.event);
        } else if (message.event === "funnel_uploaded" && typeof message.count === "number") {
          uploaded(message.count);
        }
      }, (error) => { if (!cancelled) end(error); }, 210000);
      return () => { cancelled = true; stop(); };
    },
  };
}
