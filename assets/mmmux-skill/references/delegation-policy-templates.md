# Optional Project Delegation Policy Templates

Copy one of the snippets below into your project's `AGENTS.md` / `CLAUDE.md` / `.cursorrules` depending on how you want coding agents to delegate subtasks.

## Option A: Client Default (Conservative)

```markdown
## Subagent Delegation Policy (Client Default)
- Use your client's built-in subagent mechanism for short, ephemeral local tasks.
- Use `mmmux_spawn` when you need a **visible, persistent terminal worker** (e.g. `codex`, `claude`, `agy`, `pi`, `opencode`, `shell`) that survives client restarts, can be attached from the `mmmux` Workbench (`mmmux://workbench?session_id=...`), or runs on another enrolled machine (`computer`).
- Use `mmmux_stop` to interrupt or terminate a spawned worker, and `task_wait(timeout_ms<=45000)` or `[mmmux wake]` instead of shell `sleep` polling.
```

## Option B: Prefer `mmmux` (Persistent Multi-Machine Task Tree)

```markdown
## Subagent Delegation Policy (Prefer mmmux)
- Prefer `mmmux_spawn({ agent, task, workspace?, parent_session_id?, name?, kernel?, computer? })` when delegating coding subtasks so every worker is visible, persistent, attached to the `SessionGraph` parent-child task tree (`spawned_by` + `controlled_by`), and inspectable in the NSH Workbench or `/supervisor`.
- Use `mmmux_tell({ target, message, from_session_id, computer?, reply_to?, wait_ms? })` for lateral handoffs. Send the commit or file paths, review scope, and expected verdict to the reviewer. Use `reply_to` for an existing handoff reference and `approval_id` when resuming the same approved call. A timed-out wait still means the message was delivered, so use `task_wait` or `[mmmux wake]` to track completion. The Workbench shows message direction, count, and last activity through `communicates_with` metadata.
- Always pass scoped `task` instructions with clear verification commands; do not overlap write scopes across parallel workers.
- Wait for completion via `task_wait(timeout_ms<=45000)` or yield to `[mmmux wake]`; stop stuck or obsolete workers with `mmmux_stop({ target, force? })`.
```
