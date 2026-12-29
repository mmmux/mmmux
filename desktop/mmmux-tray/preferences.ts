import { Storage, signal } from "nsh";
import type { Language, ThemeMode } from "./i18n";
import { callBridge } from "./native";

export interface TrayPreferencesData {
  language: Language;
  theme: ThemeMode;
  publish_device: boolean;
  publish_agent_activity: boolean;
  require_new_device_approval: boolean;
  onboarding_completed: boolean;
  device_mode: "new" | "existing";
  github_star_dismissed: boolean;
}

const STORAGE_KEY = "mmmux-tray-preferences-v1";

export const defaultPreferences: TrayPreferencesData = {
  language: "zh-CN",
  theme: "light",
  publish_device: true,
  publish_agent_activity: true,
  require_new_device_approval: true,
  onboarding_completed: false,
  device_mode: "new",
  github_star_dismissed: false,
};

function sanitize(raw: Partial<TrayPreferencesData> | null | undefined): TrayPreferencesData {
  if (!raw || typeof raw !== "object") return { ...defaultPreferences };
  return {
    language: raw.language === "en" ? "en" : "zh-CN",
    theme: raw.theme === "dark" ? "dark" : "light",
    publish_device: typeof raw.publish_device === "boolean" ? raw.publish_device : true,
    publish_agent_activity: typeof raw.publish_agent_activity === "boolean" ? raw.publish_agent_activity : true,
    require_new_device_approval: typeof raw.require_new_device_approval === "boolean" ? raw.require_new_device_approval : true,
    onboarding_completed: Boolean(raw.onboarding_completed),
    device_mode: raw.device_mode === "existing" ? "existing" : "new",
    github_star_dismissed: Boolean(raw.github_star_dismissed),
  };
}

export function createPreferencesStore(initial?: Partial<TrayPreferencesData>) {
  const init = sanitize(initial);
  const language = signal<Language>(init.language);
  const theme = signal<ThemeMode>(init.theme);
  const publishDevice = signal<boolean>(init.publish_device);
  const publishAgentActivity = signal<boolean>(init.publish_agent_activity);
  const requireNewDeviceApproval = signal<boolean>(init.require_new_device_approval);
  const onboardingCompleted = signal<boolean>(init.onboarding_completed);
  const deviceMode = signal<"new" | "existing">(init.device_mode);
  const githubStarDismissed = signal<boolean>(init.github_star_dismissed);

  function snapshot(): TrayPreferencesData {
    return {
      language: language(),
      theme: theme(),
      publish_device: publishDevice(),
      publish_agent_activity: publishAgentActivity(),
      require_new_device_approval: requireNewDeviceApproval(),
      onboarding_completed: onboardingCompleted(),
      device_mode: deviceMode(),
      github_star_dismissed: githubStarDismissed(),
    };
  }

  function apply(raw: Partial<TrayPreferencesData> | null | undefined) {
    const next = sanitize(raw);
    language.set(next.language);
    theme.set(next.theme);
    publishDevice.set(next.publish_device);
    publishAgentActivity.set(next.publish_agent_activity);
    requireNewDeviceApproval.set(next.require_new_device_approval);
    onboardingCompleted.set(next.onboarding_completed);
    deviceMode.set(next.device_mode);
    githubStarDismissed.set(next.github_star_dismissed);
  }

  function persist() {
    const data = snapshot();
    const json = JSON.stringify(data);
    void Storage.setItem(STORAGE_KEY, json).catch(() => {});
    void callBridge("preferences-set", json).catch(() => {});
  }

  async function hydrate() {
    let hadLocal = false;
    try {
      const saved = await Storage.getItem(STORAGE_KEY);
      if (saved) {
        apply(JSON.parse(saved) as Partial<TrayPreferencesData>);
        hadLocal = true;
      }
    } catch {
      // Ignore storage read failure in headless tests
    }
    try {
      const res = await callBridge("preferences-get");
      if (res && typeof res.preferences === "object" && res.preferences) {
        const remote = res.preferences as Partial<TrayPreferencesData>;
        if (!hadLocal) {
          apply(remote);
        } else if (remote.onboarding_completed && !onboardingCompleted()) {
          apply({ ...snapshot(), ...remote, language: language() });
        }
      }
    } catch {
      // Ignore bridge failure when offline or in tests
    }
  }

  return {
    language,
    theme,
    publishDevice,
    publishAgentActivity,
    requireNewDeviceApproval,
    onboardingCompleted,
    deviceMode,
    githubStarDismissed,
    snapshot,
    apply,
    hydrate,
    setLanguage(val: Language) { language.set(val); persist(); },
    setTheme(val: ThemeMode) { theme.set(val); persist(); },
    setPublishDevice(val: boolean) { publishDevice.set(val); persist(); },
    setPublishAgentActivity(val: boolean) { publishAgentActivity.set(val); persist(); },
    setRequireNewDeviceApproval(val: boolean) { requireNewDeviceApproval.set(val); persist(); },
    setOnboardingCompleted(val: boolean) { onboardingCompleted.set(val); persist(); },
    setDeviceMode(val: "new" | "existing") { deviceMode.set(val); persist(); },
    setGithubStarDismissed(val: boolean) { githubStarDismissed.set(val); persist(); },
  };
}
