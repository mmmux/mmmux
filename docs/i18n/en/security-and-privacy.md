# Security & Privacy

`mmmux` enforces deterministic local boundaries regardless of which AI model or transport calls it.

## 1. Workspace & Execution Containment

- **Root-to-Leaf `openat`**: Filesystem tools (`fs_list`, `fs_grep`, `fs_read`, `fs_write`, `fs_edit`) open directories with `O_DIRECTORY | O_NOFOLLOW` and parent `(dev, ino)` mutation locks to prevent symlink/TOCTOU escapes.
- **Sandboxed Execution**: Command execution clears inherited secrets (`env_clear()`), isolates temporary directories (`0700`), isolates process groups (`process_group(0)`), and applies macOS `/usr/bin/sandbox-exec` single-workspace containment.

## 2. 3-Tier Local Guard & Kill Switch

- **Tier 1**: Fast-pass inside authorized workspace roots.
- **Tier 2**: Unattended `Scoped Automation Rules` bound to path globs, verbs, and expiry/use budgets.
- **Tier 3**: Native `NSH` approval card (`20s` `approval_hold_v2`, `5`-minute single-use canonical-args grant) plus an instant **Kill Switch** tracked by `(daemon_instance_id, kill_switch_epoch)`.

## 3. Credential Boundaries

Web pages and browser extensions never hold long-lived workstation bearer credentials. Local IPC sockets use `0600` permissions, and remote WSS connections require TLS (`wss://`).

## 4. Chrome Extension Permissions

The optional Chrome MV3 extension declares only the permissions needed for Side Panel Control Center, local Native IPC fallback, and owned WebChat tab routing:

- `storage`: persist extension options, endpoint mode, and local session state.
- `scripting`: inject and coordinate content scripts on supported WebChat origins.
- `alarms`: schedule periodic wake/reconnect and queue health checks in the MV3 service worker.
- `nativeMessaging`: bridge local IPC to the workstation `mmmuxd` native messaging host.
- `debugger`: attach DevTools protocol commands strictly to mmmux-owned pages with a fixed set of commands without reading unrelated navigation history.
- `sidePanel`: render the mmmux Side Panel Control Center UI.

## 5. Managed Cloud Relay vs. DIY Cloudflare Worker

| Dimension | Managed Cloud Relay (`app.mmmux.com`) | DIY Cloudflare Worker (`edge/cloudflare/`) |
| --- | --- | --- |
| **What it sees** | Device IDs, `conn_epoch`, byte/latency counters, plan tier, redacted `<=280`B task transition metadata | Same minimal routing metadata inside your own Cloudflare account |
| **Never retained** | File bodies, diffs, command arguments, prompts, raw terminal history | File bodies, diffs, command arguments, prompts, raw terminal history |
| **Write & exec gate** | Read-only free; Personal/Pro ticket required for write/exec | Full write & exec free on Cloudflare Workers Free (single-tenant) |
| **P2P & hosted push** | Multi-region relay, P2P UDP signaling, hosted SSE/WebSocket push & webhook wake | Single-tenant outbound WSS only; no multi-region managed P2P rendezvous or hosted push |
