# Orchestration Protocol (`Run / Task / Dispatch / Decision Gate`)

## 1. Core Primitives

- **Run**: Top-level objective coordinated by the user's primary Chat, Bot, or ADE client.
- **Task**: Bounded unit of work with explicit writable paths and verification criteria.
- **Dispatch**: Binding a Task to a pane (`hc`, `rex`, or `tmux`) with `WorkerDispatchContract { run_id, task_id, dispatch_id, turn_id, backend, require_worker_done, structured_ask_enabled, prefer_final_excerpt }`.
- **Decision Gate**: Interactive pause (`OptionSelect`, `FolderTrust`, `CommandApproval`, `AutoContinue`) surfaced in `/supervisor` so the user clicks once instead of burning primary Chat tokens.

## 2. Terminal States

- `Active`: Worker turn in progress; orchestrator yields without polling.
- `Blocked`: Paused on a Decision Gate or transient API/rate-limit error (same turn can still transition `blocked` -> `done`).
- `Settled`: Task verified and accepted; head of `queued_followups` may auto-advance.
- `Ended`: Stopped via `Stop / Esc` or completed without further queued steps.
- `Destroyed`: Lease/device revoked or Kill Switch engaged; fail closed (`403 kill_switch_engaged`).

## 3. Harness / Loop / Graph & Token-Value Hard Rules

1. **Harness**: Externalize contract, DAG state, and verification receipts (`ArtifactVerificationReceipt`) rather than relying on conversation history.
2. **Loop**: Every failure yields an exact `(file, line, invariant)` defect item; cap retries (`max_attempts`) and emit only honest `accepted`, `blocked`, or `exhausted` outcomes.
3. **Graph**: On failure, invalidate only the failed node and its direct downstream dependents; bind every `accepted` verdict to the exact `HEAD SHA`.
4. **Compact Inbox & Secret Redactor**: Inspect structured status + `final_excerpt` first; opt-in external AI compact summaries pass through the local **Secret Redactor** (`<= 280` bytes) while full terminal history stays local on demand.
5. **Dispatch-and-Yield (`task_wait` / `task_events`)**: Never write shell polling loops or tight `exec_read` loops. Use `task_wait(task_ids, timeout_ms<=60000)` (25–45s default, server-clamped `<= 45000ms`, early return on terminal state, or structured `still_running` + `cloud_cursor` on timeout) and `task_events(since_cursor, task_ids?, limit?)` (`>= 5` min sweep fallback) paired with `status_confidence (exact | inferred)`.
6. **Background Exec Channel (`channel: "exec"`)**: Without a multiplexer, run `mmmux_exec_start(command, cwd)` -> `task_wait(task_ids=[run_id], timeout_ms<=45000)` -> `mmmux_exec_read(run_id, offset, max_bytes)`. Completed job cache is bounded (32 entries, 15m TTL, 256 KiB output cap) and cleared if its workspace is revoked.
7. **Approval & Tier Resume Protocol**:
   - `approval_pending`: present `device_name`, `guard_deeplink`, and `expires_in_seconds` to the human, then retry the original tool call in-place with single-use `approval_id`.
   - `upgrade_required`: stop retrying and clearly communicate the missing plan/capability to the human.
8. **Human-in-the-Loop Offload**: Route interactive TUI prompts (`Allow/Deny`, numbered menus) to `/supervisor` rather than pasting terminal dumps into the primary Web Chat.
