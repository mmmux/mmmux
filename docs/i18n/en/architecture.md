# Architecture

*Not a terminal. Beyond terminal, beyond multiplexer.*

`mmmux` (`MM MUX` — Multi-Model × Multi-Machine Multiplexer) separates brand identity into [`brand.toml`](../../../brand.toml) and dispatches a single native binary by `argv[0]`.

## 1. Multi-Call Entrypoints

| Entrypoint | Role | Notes |
| --- | --- | --- |
| `mm` | Primary CLI | Short daily command (`mm status`, `mm ls`, `mm login`) |
| `mmmux` | Full CLI alias | Equivalent to `mm` |
| `mmmuxd` | Background daemon | Serves `~/.config/mmmux/mmmuxd.sock` (`0600`), WSS, and P2P |
| `mmmux.app` | Native `NSH` tray (`com.mmmux.app`) | Connects to `mmmuxd.sock` with instant Kill Switch |
| `mmmux` / `hm` | `1.x` compatibility shims | Prints a 1-line deprecation notice and forwards cleanly |

Platform service identifiers use `dev.mmmux.mmmuxd` (macOS LaunchAgent & Keychain) and `mmmuxd.service` (Linux systemd user unit).

## 2. Transport Planes

- **Local Loopback**: Direct IPC / HTTP MCP on the workstation with zero external network dependency.
- **Tun-less User-Space P2P**: Non-privileged UDP sockets (`zero utun` / `zero WinTun`, no `sudo` or UAC) with `100.64.0.0/10` probing when peer routes are active.
- **Outbound WSS Relay**: Workstations dial outbound to your self-hosted Cloudflare Worker or an optional hosted relay (`https://app.mmmux.com/mcp`) with zero open inbound ports.
- **Fail-Closed Delivery**: All four transports share a unified 5-tuple mutation deduplication registry (`PostSendUnknownFailClosed`) so uncertain writes are never blindly replayed.

## 3. Adaptive Tool Profiles

- **Consumer 8-Tool Profile**: `list_computers`, `browse_files`, `read_files`, `task_events`, `task_wait`, `write_file`, `run_command` (`12s` foreground wait before async handoff), `dispatch_agent` (bridges native `hc`; returns `backend_unavailable` when no local execution backend is installed).
- **Full 20-Tool Catalog (default `/mcp`)**: Full deterministic filesystem, Git, execution, task-event (`task_events`, `task_wait`), and terminal primitives (`mmmux_*` / `herdr_*` aliases) for coding clients; capabilities unlock automatically in-session from your plan or PAT scope.

## 4. Middleware Orchestration Layer & Backend Matrix

`mmmux` acts as the unified middleware between any upper orchestrator (Web Chat, IDE/ADE, Bot, or Webhook) and local terminal multiplexers (`hc`, `rex`, `tmux`), normalizing execution behind `Run / Task / Dispatch / Decision Gate / SessionStream` (`crates/mmmux-proto/src/orchestration.rs`):

| Backend | Native Strengths | `mmmux` Middleware Gap-Fillers |
| --- | --- | --- |
| `hc` (Herdr Core) | Structured pane IPC, `<hc from="...">` routing, native Herdr tabs | Encrypted cross-network Relay/P2P, `/supervisor` Decision Gate cards, Auto-Continue, zero-plaintext audit |
| `rex` | Persistent session tree & fast local PTY multiplexing | Unified `SessionStream`, `/runtimes` non-destructive takeover, Kill Switch & Tier 1–3 guardrails |
| `tmux` | Ubiquitous headless Unix panes & attach/capture | ANSI-stripped structured event stream, queued follow-ups, remote MCP dispatch |
| `direct_model_future` | Future BYOK / subscription-credit streaming | Reuses identical `SessionStream` & Decision Gate UI |

- **Built-in Orchestration Skill (`assets/mmmux-skill/`)**: Lightweight entrypoint (`<= 150` lines, `< 12 KiB`) pinned to server version `26.1228.2`, enforcing `worker_done`, structured `ask`, `Settled / Ended / Destroyed` terminal states, `final_excerpt`-first compact inbox, and zero spin-polling.
- **Harness / Loop / Graph Invariants**: Externalized contracts & DAG state, bounded repair loops terminating strictly as `accepted | blocked | exhausted` (`LoopTerminalOutcome`), incremental downstream invalidation, and `HEAD SHA`-bound verification receipts (`ArtifactVerificationReceipt`).
- **3-Channel Wake Router (`WakeEvent`)**: Pushes `[mmmux wake]` completion/blocker receipts without polling via (1) Engine 2 Browser Extension DOM (`SemiAutoDraft` default + idle-guarded `AutoSendWhenIdle`), (2) Desktop NSH Tray + `mmmuxd.sock` (`wake.publish`/`wake.list`/`wake.ack`), and (3) Cloud Hub headless HMAC-SHA256 Webhooks with strict SSRF, `event_id` idempotency, and Kill Switch fail-closed gating.

## 5. Golden Usage Paradigm & 3-Tier Entry Ladder

The recommended production architecture pairs **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Secure Middleware, Multi-Machine Orchestration & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**:

1. **Tier 1 — Autonomous Cloud Agents & Bots (Recommended Primary)**: `Muse`, `GrokBot`, `ChatGPT Dot`, and `Gemini Agent` connect via Engine 1 OAuth 2.1 MCP + signed Webhook Wake + Desktop Supervisor so users can orchestrate parallel multi-machine builds from mobile or web with an automatic wake loop.
2. **Tier 2 — Standard Turn-Based Web Chat**: `ChatGPT`, `Grok`, `Gemini`, `Perplexity`, `Notion AI`, `DeepSeek`, and `Doubao` (plus `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, and `Slackbot` in verification) use the Engine 2 Chrome MV3 Extension (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle` DOM receipt injection) + Desktop Supervisor — explicitly avoiding the wrapper-browser route.
3. **Tier 3 — Local IDEs, ADEs & CLIs**: `Cursor`, `Codex`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, and `BB` connect to the Pro 20-Tool profile across local loopback, tun-less UDP P2P, and outbound WSS relay.

- **Maximizing Token Value**: Your existing cloud monthly subscriptions focus on planning, decomposition, and arbitration, while local coding agents and local models execute in parallel and cross-audit. Compact inbox summaries, `[mmmux wake]` push receipts, and resolving option/approval cards directly in the Desktop Supervisor dramatically reduce primary chat context consumption.

## 6. Unified Task Status Monitoring & Three-Layer Event Backbone

Converged with the 3-Channel Wake Router, `mmmux` replaces external shell spin-polling and stateless serverless queue bottlenecks with a three-layer task event backbone:

### Layer 1 · Local Daemon (`Channel Adapter` + Transition Monitor + SQLite Ledger)
- **Unified `Channel Adapter` Interface**: Normalizes `dispatch(target, text)`, `poll_status(target)`, and `read_tail(target, lines)` across `herdr` (native socket), `hc` (CLI/API), `rex`, and `tmux`.
- **Transition-Only Monitoring & Anti-False-Positive Guards**: Prefers native event hooks with a 5–10s local polling fallback, emitting events only on real state transitions (`working -> done | blocked | failed | idle`; zero steady-state upstream traffic). Attaches `status_confidence (exact | inferred)`, `turn` / `dispatch_id` fencing, and `tmux` quiescence debouncing (foreground process + prompt + session file `mtime`) to eliminate premature or stale-turn completions.
- **Local SQLite Event Ledger**: Persists `event_id` (UUIDv7/ULID), `device_id`, `local_seq`, `task_id`, `parent_session`, `channel`, `target`, `prev_status`, `status`, `status_confidence`, `summary`, and `completed_at_ms` for `at-least-once` offline replay and idempotent deduplication.

### Layer 2 · Persistent Cloud Event Bus (`cloud_cursor` & Zero-Plaintext Boundary)
- **Stateful Long-Connection Relay**: Optional hosted WebSocket/gRPC persistent connections use 30–60s protocol-level `ping`/`pong` keepalive with zero application-layer DB writes, bypassing serverless DO daily quotas and singleton tail-latency queuing.
- **Dual-Sequence Ordering & Replay**: Assigns a strictly monotonic per-tenant `cloud_cursor` on ingest with `UNIQUE(tenant_id, event_id)` deduplication and durable incremental stream retention (e.g. 7 days) so disconnected clients resume without missing terminal events.
- **Zero-Plaintext & Secret Redactor Boundary**: Defaults to structural metadata or E2EE payloads; when opt-in external AI compact summaries are enabled, a local **Secret Redactor** strips credentials and hard-truncates summaries to `<= 280` bytes before upload while full terminal history stays local on demand.

### Layer 3 · Unified 4-Surface Consumption
- **Active Push Surfaces**: Web UI, Desktop App, and IM bots subscribe directly to the cloud WebSocket/SSE stream for millisecond terminal delivery; turn-based Web Chats receive Engine 2 extension DOM injection (`SemiAutoDraft` / idle `AutoSendWhenIdle`); Bot hosts receive HMAC-SHA256 + SSRF-guarded Webhooks.
- **External AI Read-Only MCP Tools** (for clients without inbound Webhooks such as Gemini):
  1. `task_events(since_cursor, task_ids?, limit?)`: Incrementally pulls unconsumed terminal events (paired with a `>= 5` min safety-net sweep).
  2. `task_wait(task_ids, timeout_ms<=60000)`: Long-polls `25–45s` by default, returns immediately on any terminal transition, or returns structured `still_running` + the latest `cloud_cursor` on timeout without error — eliminating external shell polling loops.
