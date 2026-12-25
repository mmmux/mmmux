import { openUrl } from "nsh";
import { spawn } from "process";

const executable = "asset:/@app/mmmux-bridge";

export function streamBridge(
  operation: string,
  input: string | undefined,
  onValue: (value: Record<string, unknown>) => void,
  onExit: (error: Error | null) => void,
  timeoutMs?: number,
): () => void {
  const child = spawn(executable, ["__tray-bridge", operation], {
    lines: true, stdin: input === undefined ? "null" : "pipe", timeoutMs,
  });
  let stopped = false;
  let error: Error | null = null;
  child.on("stdout", (line) => {
    if (stopped) return;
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
    stopped = true;
    onExit(error ?? (result.code === 0 ? null : new Error(result.errorCode ?? "bridge_unavailable")));
  });
  if (input !== undefined) {
    child.write(input);
    child.end();
  }
  return () => {
    if (stopped) return;
    stopped = true;
    child.kill();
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
