# Architecture

*Not a terminal. Beyond terminal, beyond multiplexer.*

`mmmux` (`MM MUX` — Multi-Model × Multi-Machine Multiplexer) separates brand identity into [`brand.toml`](../../../brand.toml), dispatches a single native binary by `argv[0]`, and converges **N AI entry surfaces × M heterogeneous machines and kernels** into one zero-trust control and supervision narrow waist.

## 1. Multi-Call Entrypoints

| Entrypoint | Role | Notes |
| --- | --- | --- |
| `mm` | Primary CLI | Short daily command (`mm status`, `mm ls`, `mm login`) |
| `mmmux` | Full CLI alias | Equivalent to `mm` |
| `mmmuxd` | Background daemon | Serves `~/.config/mmmux/mmmuxd.sock` (`0600`), WSS, P2P, and `SessionGraph` |
| `mmmux.app` | Single native `NSH` app (`com.mmmux.app`) | Dual-surface `<Tray>` (always-on Kill Switch) + `<Window id="main">` (M2 workbench) |

Platform service identifiers use `dev.mmmux.mmmuxd` (macOS LaunchAgent & Keychain) and `mmmuxd.service` (Linux systemd user unit).

## 2. Transport Planes

- **Local Loopback**: Direct IPC / HTTP MCP on the workstation with zero external network dependency.
- **Tun-less User-Space P2P**: Non-privileged UDP sockets (`zero utun` / `zero WinTun`, no `sudo` or UAC) with `100.64.0.0/10` probing when peer routes are active.
- **Outbound WSS Relay**: Workstations dial outbound to your self-hosted Cloudflare Worker or an optional hosted relay (`https://app.mmmux.com/mcp`) with zero open inbound ports.
- **Fail-Closed Delivery**: All transports share a unified 5-tuple mutation deduplication registry (`PostSendUnknownFailClosed`) so uncertain writes are never blindly replayed.

## 3. Adaptive Tool Profiles

- **Consumer 8-Tool Profile**: `list_computers`, `browse_files`, `read_files`, `task_events`, `task_wait`, `write_file`, `run_command` (`12s` foreground wait before async handoff), `dispatch_agent` (bridges native `hc`; returns `backend_unavailable` when no local execution backend is installed).
- **Full 21-Tool Catalog (default `/mcp`)**: Full deterministic filesystem, Git, execution, composite `mmmux_inspect`, task-event (`task_events`, `task_wait`), and terminal primitives (`mmmux_*` / `herdr_*` aliases) for coding clients; capabilities unlock automatically in-session from your plan or PAT scope.

## 4. 4-Tier Multi-Kernel Matrix (`SessionKernel` & `SessionGraph`)

`mmmux` acts as an optional multi-kernel narrow waist with built-in fallback — users can install any subset of external multiplexers or none at all. Auto-detection and spawn priority follow **`hc` → `rex` → `tmux` → `mm-native`**:

| Priority | Kernel | Transport & Discovery | Strengths & Middleware Gap-Fillers |
| --- | --- | --- | --- |
| **1** | `herdr-core` (`hc`) | Direct local Unix socket (`HC_SOCKET` / default) + JSON Schema RPC + event stream | Native socket API, event stream, OSC 7501, ancestry, layout tree & persistence; `mmmux` adds cross-network Relay/P2P, PAT isolation, `/supervisor` cards & zero-plaintext audit |
| **2** | `rex` | Local Server API Unix socket (`rex api call`) + `rex events` stream + OSC 7501 | Persistent layout tree & OSC 7501; `mmmux` fills env-var ancestry (`MMMUX_PARENT_SESSION_ID`), `SessionGraph` edges & unified guardrails |
| **3** | `tmux` (3.3+) | Persistent `tmux -CC` Control Mode (`%output`, `%window-*`, `%session-*`) | Ubiquitous headless Unix panes; `mmmux` adds dual-track status engine (**OSC 7501 → TOML Screen Manifests → `15000` ms quiescence debounce**) & env ancestry |
| **4** | `mm-native` | Built-in `mmmuxd` PTY/Exec host (zero external dependency fallback) | M1: in-daemon persistence inside `mmmuxd` (survives NSH window/CLI close); M2: detached `mmmux-pty-sidecar` |

- **Unified `SessionGraph` SQLite WAL Schema**: Extends `SqliteEventLedger` (`0600`) with `session_nodes`, `session_edges` (`spawned_by` / `controlled_by` / `communicates_with`), and `session_comms`. Every spawn injects three non-secret variables on top of `env_clear()`: `MMMUX_SESSION_ID`, `MMMUX_PARENT_SESSION_ID`, and `MMMUX_SOCKET`.
- **Cross-Machine Topology Fusion**: Explicitly classifies remote nodes as `direct_enrolled` (own `mmmuxd`, addressed via `computer="<device>"`) or `bridged_via_hc` (proxied through a local host's `hc` bridge, `target="<machine>/<pane>"`), with `mm runtime adopt <machine>` to guide promotion into `direct_enrolled`.
- **Built-in Orchestration Skill (`assets/mmmux-skill/`)**: Lightweight entrypoint pinned to server version `26.1228.22`, enforcing `worker_done`, structured `ask`, `Settled / Ended / Destroyed` terminal states, `final_excerpt`-first compact inbox, and zero spin-polling.
- **Harness / Loop / Graph Invariants**: Externalized contracts & DAG state, bounded repair loops terminating strictly as `accepted | blocked | exhausted` (`LoopTerminalOutcome`), incremental downstream invalidation, and `HEAD SHA`-bound verification receipts (`ArtifactVerificationReceipt`).
- **3-Channel Wake Router (`WakeEvent`) & `mm wake-hook`**: Pushes `[mmmux wake]` receipts without polling via (1) Engine 2 Browser Extension DOM (`SemiAutoDraft` default + idle-guarded `AutoSendWhenIdle`), (2) Desktop NSH Tray + `mmmuxd.sock` (`graph.subscribe` / `wake.publish` / `wake.ack`) & loopback SSE `/v2/events/stream` + `mm wake-hook` local callbacks (`blocked`/`done`, `<= 280B` redacted), and (3) Cloud Hub headless HMAC-SHA256 Webhooks with strict SSRF, `event_id` idempotency, and Kill Switch fail-closed gating.

## 5. Golden Usage Paradigm & 3-Tier Entry Ladder

The recommended production architecture pairs **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Zero-Trust Control, Multi-Kernel Narrow Waist & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**:

1. **Tier 1 — Autonomous Cloud Agents & Bots (Recommended Primary)**: `Muse`, `GrokBot`, `ChatGPT Dot`, and `Gemini Agent` connect via Engine 1 OAuth 2.1 MCP + signed Webhook Wake + NSH Supervisor so users can orchestrate parallel multi-machine builds from mobile or web with an automatic wake loop.
2. **Tier 2 — Standard Turn-Based Web Chat**: `ChatGPT`, `Grok`, `Gemini`, `Perplexity`, `Notion AI`, `DeepSeek`, and `Doubao` (plus `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, and `Slackbot` in verification) use the Engine 2 Chrome MV3 `26.1228.22` Extension (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle` DOM receipt injection) + NSH Supervisor — explicitly avoiding the wrapper-browser route.
3. **Tier 3 — Local IDEs, ADEs & CLIs**: `Cursor`, `Mira`, `Codex`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, and `Cline` connect to the unified 21-tool `/mcp` catalog across local loopback, tun-less UDP P2P, and outbound WSS relay.

- **Maximizing Token Value**: Combine cursor-based `task_events` with composite `mmmux_inspect` snapshots, `[mmmux wake]` push receipts, and resolving option/approval cards directly in NSH Workbench to cut primary chat turns and token spend by over half.

## 6. Unified Task Status Monitoring & Three-Layer Event Backbone

Converged with the 3-Channel Wake Router, `mmmux` replaces external shell spin-polling and stateless serverless queue bottlenecks with a three-layer task event backbone:

### Layer 1 · Local Daemon (`SessionKernel` + Transition Monitor + SQLite Ledger)
- **Unified Kernel & Adapter Interface**: Normalizes `dispatch(target, text)`, `poll_status(target)`, and `read_tail(target, lines)` alongside the full-lifecycle `SessionKernel` trait across `hc`, `rex`, `tmux`, and `mm-native`.
- **Transition-Only Monitoring & Anti-False-Positive Guards**: Prefers native event hooks with a 5–10s local polling fallback, emitting events only on real state transitions (`working -> done | blocked | failed | idle`; zero steady-state upstream traffic). Attaches `status_confidence (exact | inferred)`, `turn` / `dispatch_id` fencing, and `tmux` quiescence debouncing (`15000` ms default, combining foreground process + prompt + session file `mtime`).
- **Local SQLite Event Ledger**: Persists `event_id` (UUIDv7/ULID), `device_id`, `local_seq`, `task_id`, `parent_session`, `channel`, `target`, `prev_status`, `status`, `status_confidence`, `summary`, and `completed_at_ms` for `at-least-once` offline replay and idempotent deduplication.

### Layer 2 · Persistent Cloud Event Bus (`cloud_cursor` & Zero-Plaintext Boundary)
- **Stateful Long-Connection Relay**: Optional hosted WebSocket/gRPC persistent connections use 30–60s protocol-level `ping`/`pong` keepalive with zero application-layer DB writes, bypassing serverless DO daily quotas and singleton tail-latency queuing.
- **Dual-Sequence Ordering & Replay**: Assigns a strictly monotonic per-tenant `cloud_cursor` on ingest with `UNIQUE(tenant_id, event_id)` deduplication and durable incremental stream retention (e.g. 7 days) so disconnected clients resume without missing terminal events.
- **Zero-Plaintext & Secret Redactor Boundary**: Defaults to structural metadata or E2EE payloads; when opt-in external AI compact summaries are enabled, a local **Secret Redactor** strips credentials and hard-truncates summaries to `<= 280` bytes before upload (`content_retained: false` in cloud memory/DB) while full terminal history stays local on demand.

### Layer 3 · Unified 4-Surface Consumption
- **Active Push Surfaces**: Web UI, NSH Desktop App, and IM bots subscribe directly to the cloud WebSocket/SSE stream (or local `/v2/events/stream` + `mm wake-hook`) for millisecond terminal delivery; turn-based Web Chats receive Engine 2 extension DOM injection (`SemiAutoDraft` / idle `AutoSendWhenIdle`); Bot hosts receive HMAC-SHA256 + SSRF-guarded Webhooks.
- **External AI Read-Only MCP Tools** (for clients without inbound Webhooks such as Gemini):
  1. `task_events(since_cursor, task_ids?, limit?)`: Incrementally pulls unconsumed terminal events (paired with a `>= 5` min safety-net sweep).
  2. `task_wait(task_ids, timeout_ms<=60000)`: Long-polls `25–45s` by default, returns immediately on any terminal transition, or returns structured `still_running` + the latest `cloud_cursor` on timeout without error — eliminating external shell polling loops.

## 7. M1 / M2 Engineering Roadmap

The signed-off specification is maintained in [`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md).

- **M1a (Contracts & Neutral Tokens)**: Bump `DESIGN.md` to `2.2.0-neutral` (Light `#f5f6f7` / `#eef0f2` / `#ffffff`, Dark `#0e1012` / `#14171a` / `#181b1f`, restrained brand green strictly on Primary CTA & key active state; status soft tints `<= 10%` inside `Badge` only) with `scripts/sync-design-tokens.mjs`; add `SupervisorActionDispatchV2` and `SupervisorActionReceiptV2` to `ControlFrameV2`.
- **M1b (Kernel & Graph Core)**: Land `SessionKernel` trait, `SessionGraph` SQLite tables (`session_nodes` / `session_edges` / `session_comms`), `MMMUX_SESSION_ID` / `MMMUX_PARENT_SESSION_ID` / `MMMUX_SOCKET` env injection, `hc` socket & in-daemon `mm-native` adapters, loopback SSE `/v2/events/stream`, `mm wake-hook`, and `direct_enrolled` vs. `bridged_via_hc` topology classification.
- **M1c (Real WSS Action & 6 Fallback CLI Trees)**: Wire real `SupervisorActionDispatchV2` (device-level Noise/Relay session sealing for `Steer` text, `instruction_sha256` & `kill_switch_epoch_hint` verification for enum actions, immediate plaintext drop with `content_retained: false`); deliver the 6 fallback `mm` CLI trees (`doctor`, `runtime`, `exec`, `command`, `skill`, session orchestration).
- **M2 (`rex` / `tmux -CC` & NSH `<Window id="main">`)**: Add `rex` Server API & `tmux -CC` adapters with TOML screen rules; promote `mm-native` to detached `mmmux-pty-sidecar`; ship NSH `<Window id="main">` multi-kernel workbench with 6 standard base components (`Button`, `Switch`, `Card`, `Badge`, `ApprovalCard`, `SessionRow`) and `<Canvas>` VT dirty-rect terminal escape hatch.
