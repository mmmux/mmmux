---
name: mmmux
version: 26.1228.21
description: Unified mmmux middleware orchestration skill for Run / Task / Dispatch / Decision Gate / SessionStream across hc, rex, and tmux backends, with upper Web Chat, IDE/ADE, Bot, and passthrough MCP support.
---

# mmmux Orchestration Skill (`26.1228.21`)

`mmmux` is the **middleware control plane** between any upper orchestrator (Web Chat, IDE/ADE, Bot, or Webhook) and local or remote execution backends (`hc`, `rex`, `tmux`). Keep this entrypoint compact; load `references/*.md` on demand.

## 1. Middleware Mental Model & Capability Matrix

- Normalize heterogeneous backends (`hc` / `rex` / `tmux` / `direct_model_future`) behind one `SessionStream` and `Run / Task / Dispatch / Decision Gate` abstraction.
- Take each backend's native strengths (`hc` structured panes, `rex` session tree, `tmux` ubiquitous headless panes) while `mmmux` fills the gaps:
  - Cross-network encrypted Relay / tun-less UDP P2P
  - Interactive **Decision Gate** cards (option select, folder trust, Tier 3 command approval)
  - Per-pane **Auto-Continue** & **Queued Follow-ups**
  - Zero-plaintext metadata audit (`content_retained: false`)

## 2. Upper Client & Tool Passthrough

- **Web Chats & Bots**: Claude, ChatGPT, Gemini, Grok, Perplexity, Grokbot, Muse, ChatGPT-dots, custom Webhooks.
- **IDE / ADE Clients**: Cursor, Antigravity, Trae, Qoder, Orca, T3 Code, BB.
- **Passthrough**: Forward user-owned skills and external MCP toolchains unchanged; `mmmux` adds cross-machine routing, guardrails, and supervision without replacing your primary chat.

## 3. Run / Task / Dispatch / Decision Gate

1. **Run & Task**: Assign one scoped `run_id` and `task_id` per deliverable; avoid overlapping write scopes across parallel workers.
2. **Worker Pre-Dispatch Contract**: Every dispatched worker MUST:
   - Report terminal completion once via `worker_done` (include `run_id`, `task_id`, `dispatch_id`, `turn_id`).
   - Emit structured `ask` / Decision Gate prompts instead of stalling silently in raw TUI.
   - Return a concise `final_excerpt` (changed paths, verification command + pass/fail counts, blocker if any).
3. **Terminal Lifecycle States**:
   - `Settled`: Deliverable verified and accepted; queued follow-up may auto-advance.
   - `Ended`: Stopped cleanly or timed out; no further background mutations.
   - `Destroyed`: Pane/lease torn down (revoked or Kill Switch engaged); fail closed.

## 4. Wake Router & Harness / Loop / Graph Rules

- **Wake Router (`[mmmux wake]`)**: Consume compact `[mmmux wake] event=... run=... task=... pane=... outcome=... sha=... | <summary>` receipts pushed via Extension DOM (`SemiAutoDraft` default / idle-only `AutoSendWhenIdle`), Desktop Tray, or signed Webhooks instead of polling workers.
- **Harness (Externalized Contract & State)**: Keep contracts, DAG state, and verification receipts in external files, not chat memory.
- **Loop (Bounded Repair & Honest Terminal States)**: Fix from exact file/line defect lists with `max_attempts`; terminate strictly as `accepted`, `blocked`, or `exhausted` (never mark exhausted as accepted).
- **Graph (Minimal DAG & `HEAD SHA` Pinning)**: Run deterministic verifiers first; invalidate only affected downstream nodes; bind every `accepted` verdict to exact `HEAD SHA`.
- **Token-Value Maximization**: Read `final_excerpt` / `[mmmux wake]` first; dispatch-and-yield with zero spin-polling; strip ANSI; resolve interactive blocks in `/supervisor` or tray; triage routine checks to fast models.
- **Step-Budget Conservation (10–14 Turn Cap)**: Prefer scoped `mmmux_inspect(targets/status_filter)` over unfiltered snapshots, batch file reads into one `mmmux_fs_read(reads=[...])` call (up to 32 slices), issue independent read-only probes in parallel, offload multi-step build/deploy pipelines to `mmmux_exec_start` → `task_wait(timeout_ms<=45000)` → `mmmux_exec_read(offset/max_bytes)`, and yield to `[mmmux wake]` instead of spin-polling.

## On-Demand References (Server `26.1228.21`)

- `references/middleware-backends.md` — `hc` / `rex` / `tmux` normalization matrix & `SessionStream`
- `references/orchestration-protocol.md` — `Run / Task / Dispatch / Decision Gate`, `worker_done`, `Settled/Ended/Destroyed`
- `references/upper-clients-and-mcp.md` — Web Chat, ADE, Bot/Webhook ingress & user Skill/MCP passthrough
