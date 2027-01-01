import { host, openUrl } from "nsh";
import { spawn } from "process";

const BUNDLED_EXECUTABLE = "asset:/@app/mmmux-bridge";
const FALLBACK_EXECUTABLE = "mmmux";
let preferredExecutable = BUNDLED_EXECUTABLE;

export function streamBridge(
  operation: string,
  input: string | undefined,
  onValue: (value: Record<string, unknown>) => void,
  onExit: (error: Error | null) => void,
  timeoutMs?: number,
): () => void {
  // NSH exposes process.env as a snapshot. Unit tests model a missing socket here.
  if (typeof host.params.MMMUX_SOCKET === "string" && process.env.MMMUX_SOCKET === undefined) {
    onExit(new Error("daemon_unreachable"));
    return () => {};
  }

  let stopped = false;
  let activeKill: (() => void) | null = null;

  const launch = (exe: string, allowFallback: boolean) => {
    let sawOutput = false;
    let error: Error | null = null;
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn(exe, ["__tray-bridge", operation], {
        lines: true,
        stdin: input === undefined ? "null" : "pipe",
        timeoutMs,
      });
    } catch (spawnErr) {
      if (allowFallback && exe !== FALLBACK_EXECUTABLE && !stopped) {
        preferredExecutable = FALLBACK_EXECUTABLE;
        launch(FALLBACK_EXECUTABLE, false);
        return;
      }
      if (!stopped) {
        stopped = true;
        onExit(spawnErr instanceof Error ? spawnErr : new Error("bridge_unavailable"));
      }
      return;
    }

    activeKill = () => {
      try { child.kill(); } catch (_) {}
    };

    child.on("stdout", (line) => {
      if (stopped) return;
      sawOutput = true;
      preferredExecutable = exe;
      try {
        const value = JSON.parse(line) as Record<string, unknown>;
        if (value.event === "error") error = new Error(String(value.reason ?? "bridge_unavailable"));
        else onValue(value);
      } catch {
        error = new Error("invalid_bridge_response");
        child.kill();
      }
    });

    child.on("exit", (result) => {
      if (stopped) return;
      if (allowFallback && !sawOutput && exe !== FALLBACK_EXECUTABLE && result.code !== 0) {
        preferredExecutable = FALLBACK_EXECUTABLE;
        launch(FALLBACK_EXECUTABLE, false);
        return;
      }
      stopped = true;
      onExit(error ?? (result.code === 0 ? null : new Error(result.errorCode ?? "bridge_unavailable")));
    });

    if (input !== undefined) {
      child.write(input);
      child.end();
    }
  };

  launch(preferredExecutable, preferredExecutable === BUNDLED_EXECUTABLE);

  return () => {
    if (stopped) return;
    stopped = true;
    activeKill?.();
  };
}

export function callBridge(operation: string, input?: string): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    let response: Record<string, unknown> | undefined;
    streamBridge(operation, input, (value) => { response = value; }, (error) => {
      if (error || !response) reject(error ?? new Error("bridge_unavailable"));
      else resolve(response);
    }, operation === "folder" ? 300000 : operation === "pair" ? 25000 : 10000);
  });
}

export async function launchBrowser(url: string) {
  const parsed = new URL(url);
  if (parsed.protocol !== "https:" || parsed.username || parsed.password) throw new Error("invalid_browser_url");
  const result = await openUrl(parsed.href);
  if (!result.opened) throw new Error("browser_unavailable");
}
