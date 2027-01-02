---
name: mmmux
version: 27.102.2
description: Unified mmmux middleware orchestration skill for Run / Task / Dispatch / Decision Gate / SessionStream across hc, rex, and tmux backends, with self-check, multi-client onboarding, cross-machine routing, and 10-14 step budget rules.
---

# mmmux Orchestration Skill (`27.102.2`)

`mmmux` is the **middleware control plane** between any upper orchestrator (Web Chat, IDE/ADE, Bot, or Webhook) and local or remote execution backends (`hc`, `rex`, `tmux`). Keep this entrypoint compact; load `references/*.md` on demand via `mmmux_skill(action="load", name="references/<file>.md")`.

## 1. First-Call Bootstrap & Self-Check

- **MCP start**: Call `mmmux_skill(action="load")` once on complex or multi-machine tasks, then run `mmmux_devices` to inspect online computers, `guard_mode` (`read_only` | `sandbox` | `full_access`), and `kill_switch`.
- **Local CLI health**: `mm --version && mm status --json && mm computers --json && mm native-host status --json`.
- **Client onboarding**: Run `mm mcp --print-config` for ready-to-use Claude Code, Codex, Cursor, and remote OAuth (`https://app.mmmux.com/mcp`) templates. Scope PATs to least privilege (`allowed_devices`, `allowed_tools`, `allowed_workspace_prefixes`).

## 2. Middleware Mental Model & Multi-Kernel Routing

- Normalize heterogeneous backends (`hc` / `rex` / `tmux` / `direct_model_future`) behind one `SessionStream` and `Run / Task / Dispatch / Decision Gate` abstraction.
- **Routing rule**:
  - `direct_enrolled` computer: pass `computer` explicitly whenever >1 device is online.
  - `hc_remote` forwarded pane: pass `target="<machine>/<pane>"` (do not confuse with `direct_enrolled` device IDs).
- Take each backend's native strengths (`hc` structured panes, `rex` session tree, `tmux` ubiquitous headless panes) while `mmmux` adds encrypted Relay/P2P, `/supervisor` Decision Gate cards, Auto-Continue, Queued Follow-ups, and zero-plaintext metadata audit (`content_retained: false`).

## 3. Upper Client & Tool Passthrough

- **Web Chats & Bots**: Claude, ChatGPT, Gemini, Grok, Perplexity, Grokbot, Muse, ChatGPT-dots, custom Webhooks.
- **IDE / ADE Clients**: Cursor, Antigravity, Trae, Qoder, T3 Code, BB.
- **Passthrough**: Keep user-owned skills and external MCP toolchains unchanged; `mmmux` supplies cross-machine routing, guardrails, and supervision.

## 4. Run / Task / Dispatch / Decision Gate

1. **Run & Task**: Assign one scoped `run_id` and `task_id` per deliverable; avoid overlapping write scopes across parallel workers.
2. **Worker Pre-Dispatch Contract**: Every dispatched worker MUST:
   - Report terminal completion once via `worker_done` (include `run_id`, `task_id`, `dispatch_id`, `turn_id`).
   - Emit structured `ask` / Decision Gate prompts instead of stalling silently in raw TUI.
   - Return a concise `final_excerpt` (changed paths, verification command + pass/fail counts, blocker if any).
3. **Approval & Tier Handoff**:
   - On `approval_pending`: show the ticket (`device_name`, `guard_deeplink`, `expires_in_seconds`) to the human, then retry the same tool call in-place with `approval_id`.
   - On `upgrade_required`: explain the required plan/capability clearly to the human and stop retrying blindly.
4. **Terminal Lifecycle States**:
   - `Settled`: Deliverable verified and accepted; queued follow-up may auto-advance.
   - `Ended`: Stopped cleanly or timed out; no further background mutations.
   - `Destroyed`: Pane/lease torn down (revoked or Kill Switch engaged); fail closed.

## 5. Wake Router & Harness / Loop / Graph Rules

- **Worker handoffs and reviews**: Use `mmmux_tell(target, message, from_session_id?, reply_to?, computer?, wait_ms?)` to pass a patch, request a review, or return findings across workers. Use canonical session IDs and name the sending worker when known. A delivery receipt confirms submission. A bounded wait can return a redacted completion summary. Follow `[mmmux wake]` or `task_wait` for longer work.
- **Wake Router (`[mmmux wake]`)**: Consume compact `[mmmux wake] event=... run=... task=... pane=... outcome=... sha=... | <summary>` receipts pushed via Extension DOM (`SemiAutoDraft` default / idle-only `AutoSendWhenIdle`), Desktop Tray, or signed Webhooks instead of polling workers.
- **Harness (Externalized Contract & State)**: Keep contracts, DAG state, and verification receipts in external files, not chat memory.
- **Loop (Bounded Repair & Honest Terminal States)**: Fix from exact file/line defect lists with `max_attempts`; terminate strictly as `accepted`, `blocked`, or `exhausted` (never mark exhausted as accepted).
- **Graph (Minimal DAG & `HEAD SHA` Pinning)**: Run deterministic verifiers first; invalidate only affected downstream nodes; bind every `accepted` verdict to exact `HEAD SHA`.
- **10–14 Step Budget Rules**:
  - Replace multi-step inspect/read/git calls with one scoped `mmmux_inspect(targets, status_filter, local_only, include_tail_lines, include_git)`.
  - Batch file reads into one `mmmux_fs_read(reads=[...])` call (up to 32 slices; Consumer `read_files` up to 10 paths).
  - Issue independent read-only probes in parallel; strip ANSI; resolve interactive blocks in `/supervisor` or tray.
  - Offload long tasks to `mmmux_spawn` / `mmmux_prompt` / `mmmux_exec_start` -> `task_wait(task_ids, timeout_ms<=45000)` -> `mmmux_exec_read(run_id, offset, max_bytes)` or `task_events(since_cursor)`; stop workers via `mmmux_stop`. Never run shell `sleep` polling loops; yield to `[mmmux wake]`.

## On-Demand References (Server `27.102.2`)

- `references/bootstrap-and-self-optimization.md` — Self-install/health check, multi-client & PAT setup, cross-machine routing, 10–14 step budget playbook
- `references/middleware-backends.md` — `hc` / `rex` / `tmux` normalization matrix, `direct_enrolled` vs `hc_remote`, and `SessionStream`
- `references/orchestration-protocol.md` — `Run / Task / Dispatch / Decision Gate`, `exec` task lifecycle, `approval_id` resume, `Settled/Ended/Destroyed`
- `references/upper-clients-and-mcp.md` — Web Chat, ADE, Bot/Webhook ingress, client config snippets & user Skill/MCP passthrough
- `references/delegation-policy-templates.md` — Optional `Client default` vs `Prefer mmmux` project delegation rule snippets
