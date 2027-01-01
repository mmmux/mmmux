import { open, type OpenOptions } from "nsh/test";

export function openTray(options: OpenOptions = {}) {
  if (process.env.MMMUX_SOCKET !== undefined) return open("./Tray.tsx", options);

  return open("./Tray.tsx", {
    ...options,
    host: {
      ...options.host,
      params: {
        ...options.host?.params,
        MMMUX_SOCKET: "/tmp/mmmux-nsh-unit-test-nonexistent.sock",
      },
    },
  });
}
