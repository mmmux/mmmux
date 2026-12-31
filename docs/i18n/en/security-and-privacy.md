# Security & Privacy

`mmmux` enforces deterministic local zero-trust boundaries regardless of which AI model, kernel, or transport calls it.

## 1. Workspace & Execution Containment

- **Root-to-Leaf `openat`**: Filesystem tools (`fs_list`, `fs_grep`, `fs_read`, `fs_write`, `fs_edit`) open directories with `O_DIRECTORY | O_NOFOLLOW` and parent `(dev, ino)` mutation locks to prevent symlink/TOCTOU escapes.
- **Sandboxed Execution**: Command execution clears inherited secrets (`env_clear()`), isolates temporary directories (`0700`), isolates process groups (`process_group(0)`), and applies macOS `/usr/bin/sandbox-exec` single-workspace containment.

## 2. 3-Tier Local Guard & Kill Switch

- **Tier 1**: Fast-pass inside authorized workspace roots.
- **Tier 2**: Unattended `Scoped Automation Rules` bound to path globs, verbs, and expiry/use budgets.
- **Tier 3**: Native `NSH` approval card (`20s` `approval_hold_v2`, `5`-minute / `300s` single-use canonical-args grant) plus an instant **Kill Switch** tracked by `(daemon_instance_id, kill_switch_epoch)`.

## 3. Credential Boundaries

Web pages and browser extensions never hold long-lived workstation bearer credentials. Local IPC sockets use `0600` permissions, and remote WSS connections require TLS (`wss://`). Fine-grained PATs restrict allowed devices, directory scopes, and MCP tools per caller.

## 4. Chrome Extension Permissions

The optional Chrome MV3 `26.1228.36` extension declares only the permissions needed for Side Panel Control Center, local Native IPC fallback, and owned WebChat tab routing:

- `storage`: persist extension options, endpoint mode, and local session state.
- `scripting`: inject and coordinate content scripts on supported WebChat origins.
- `alarms`: schedule periodic wake/reconnect and queue health checks in the MV3 service worker.
- `nativeMessaging`: bridge local IPC to the workstation `mmmuxd` native messaging host.
- `debugger`: attach DevTools protocol commands strictly to mmmux-owned pages with a fixed set of commands without reading unrelated navigation history.
- `sidePanel`: render the mmmux Side Panel Control Center UI.

## 5. Security Whitepaper: Local vs. Managed Relay vs. DIY Cloudflare

| Dimension | Local Device (`mmmuxd`) | Managed Cloud Relay (`app.mmmux.com`, Zero Plaintext) | DIY Cloudflare Worker (`edge/cloudflare/`) |
| --- | --- | --- | --- |
| **Data residency** | Workstation only (`~/.config/mmmux/`, IPC `0600`, SQLite WAL `SessionGraph`) | Multi-region relay + OAuth 2.1 Hub with `content_retained: false` | Your own Cloudflare Durable Object account (Workers Free, no card required) |
| **Visible metadata** | Full files, PTY buffers, local audit ledger & redacted summaries | Device IDs, `conn_epoch`, byte/latency counters, redacted `<= 280B` `SecretRedactor` transitions | Same minimal routing metadata inside your own Cloudflare account |
| **Never retained in cloud** | N/A (stays strictly on device) | File bodies, diffs, command arguments, prompts, raw terminal history | File bodies, diffs, command arguments, prompts, raw terminal history |
| **Access & isolation** | `openat`, `env_clear()`, `sandbox-exec`, Kill Switch epoch | Fine-grained PATs (device/path/tool), approval holds & instant revocation push | Single-tenant outbound WSS (`device_rank = 1`) + full local `mmmuxd` guardrails |
| **Transport & wake** | Local UDS (`mmmuxd.sock`), loopback SSE (`/v2/events/stream`) & `mm wake-hook` | Multi-region relay, tun-less UDP P2P signaling, hosted SSE/WS push & HMAC webhooks | Single-tenant outbound WSS only; no managed multi-region P2P rendezvous or hosted push |

### Encryption Rollout & Honest Non-E2E Boundaries

- **M1 Supervisor Action Protocol (`SupervisorActionDispatchV2`)**: Freeform `Steer` text is sealed with the device-level Noise/Relay session key while enum actions (`Approve`, `Deny`, `Stop`, `Interrupt`, `SelectOption`, `SetAutoContinue`) traverse authenticated WSS/TLS verified by `instruction_sha256` and `kill_switch_epoch_hint`. The Hub immediately drops plaintext from memory on enqueue (`content_retained: false`).
- **4 Honest Non-E2E Boundaries**: (1) The AI model you explicitly authorize sees the tool inputs/outputs it requests; (2) local audit ledgers stored inside `~/.config/mmmux/` remain on your workstation; (3) third-party cloud OAuth MCP connectors terminating HTTPS at `/mcp` require in-memory gateway routing (zero disk retention, distinct from relay-blind device ciphertext); (4) routing metadata (device IDs, online timestamps, byte counts, and RTT) remains visible to the transport layer.

## 6. Default Sandboxed Mode vs. Explicit Consented Full Access Mode

- **Default Sandboxed Mode**: Active out of the box. Every filesystem and shell tool stays fenced inside authorized workspaces with `openat(O_DIRECTORY | O_NOFOLLOW)`, `SensitivePathGuard`, `env_clear()`, `/usr/bin/sandbox-exec`, and Tier 3 approval holds.
- **Explicit Consented Full Access Mode**: Optional unsandboxed host mode unlocked only when a human explicitly acknowledges the risk disclosure in the Web Console (`ENABLE FULL ACCESS`) or passes `--full-access --i-accept-full-access-risk` locally:
  > Attackers may attempt to steal your data or trick the model into taking unintended actions, including destroying data.
- **Instant Revocation**: Enabling Kill Switch, revoking all trust, or downgrading to `free_starter` immediately strips `full_host_access` and pushes a downgraded `EntitlementPushV2` ticket to all online devices.
