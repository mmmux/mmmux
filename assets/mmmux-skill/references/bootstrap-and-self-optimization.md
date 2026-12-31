# Bootstrap, Multi-Client Onboarding, Routing & Self-Optimization

This reference is the end-to-end operational playbook for an AI orchestrator using `mmmux` within a tight **10–14** step budget.

## 1. Self-Install & Health Check

1. Verify binary and daemon health in one shot:
   ```sh
   mm --version && mm status --json && mm computers --json && mm native-host status --json
   ```
2. Over MCP, call `mmmux_devices` (Pro) or `list_computers` (Consumer) to inspect:
   - `online` status and route mode (`direct` / `relay` / `local_stdio`)
   - `guard_mode` (`read_only` | `sandbox` | `full_access`)
   - `kill_switch` (`true` fails closed immediately)
3. If the browser Wake Router extension is expected to deliver `[mmmux wake]` receipts, confirm `mm native-host status --json` reports a healthy host registration.

## 2. Multi-Client Onboarding & Least-Privilege PAT Setup

1. Run `mm mcp --print-config` to obtain ready-to-use JSON/TOML snippets for:
   - **Claude Code** (`claude mcp add mmmux -- mm mcp --workspace /path/to/repo`)
   - **Codex** (`[mcp_servers.mmmux]` TOML entry)
   - **Cursor** (`mcpServers.mmmux` JSON entry)
   - **Local MCP client** (`mm mcp --profile pro --workspace /path/to/repo`)
   - **Remote OAuth 2.1** (`https://app.mmmux.com/mcp`, negotiates Pro 21 tools or Consumer 8 tools automatically)
2. Local `mm mcp` defaults to the full **21 Pro tools** (`--profile consumer` exposes 8 Consumer tools).
3. For unattended or scoped remote automation, prefer a least-privilege **PAT** constrained with:
   - `allowed_devices`: exact computer IDs the agent may touch
   - `allowed_tools`: read-only or task-specific tool allowlist (e.g. `["mmmux_devices", "mmmux_inspect", "mmmux_fs_read", "mmmux_git"]`)
   - `allowed_workspace_prefixes`: component-boundary directory prefixes (rejects `..` traversal and sibling-prefix collisions)

## 3. Cross-Machine & Multi-Kernel Routing Dispatch

| Topology | How to Identify | How to Route |
| --- | --- | --- |
| `direct_enrolled` | Listed directly in `mmmux_devices` / `mm computers --json` | Pass `computer: "<device_id_or_name>"` whenever >1 device is online |
| `hc_remote` | Pane forwarded through `hc` from another machine | Pass `target: "<machine>/<pane>"` to `mmmux_prompt` or `mmmux_call` |
| Local `stdio` | `transport: "local_stdio"` from `mm mcp` | Omit `computer`; authorize directories via `--workspace <path>` |

- Choose the right backend primitive:
  - `hc` for structured multi-agent panes and parent/child pane routing
  - `rex` for persistent session trees
  - `tmux` for headless Unix sessions
  - `mmmux_exec_start` for multiplexer-free background jobs that still emit `task_events` (`channel: "exec"`) and wake `task_wait`
- Handle guard responses cleanly:
  - `approval_pending`: report `device_name`, `guard_deeplink`, and `expires_in_seconds` to the human; once approved, retry the exact tool call with `approval_id`.
  - `upgrade_required`: stop retrying and clearly explain the required plan/capability to the human.

## 4. 10–14 Step Budget Self-Orchestration Rules

1. **Load once**: Call `mmmux_skill(action="load")` at most once when starting complex/multi-machine runs.
2. **Composite inspect over polling chains**: Use one `mmmux_inspect(targets=[...], status_filter=[...], local_only=true, include_tail_lines=30, include_git=true)` instead of separate `list` + `read` + `git` round-trips.
3. **Batch reads**: Combine up to 32 file slices into a single `mmmux_fs_read(reads=[{path, start_line, end_line}, ...])` call (Consumer: up to 10 `paths` in `read_files`).
4. **Parallelize independent probes**: Fire unrelated read-only checks (e.g. `mmmux_devices` + `mmmux_fs_grep` + `mmmux_git`) in the same turn.
5. **Async wait discipline**: After `mmmux_prompt` or `mmmux_exec_start`, call `task_wait(task_ids=[...], timeout_ms<=45000)`. On `still_running`, check `mmmux_exec_read(run_id, offset, max_bytes)` or `task_events(since_cursor)` — never run shell `sleep` polling loops. Prefer yielding to `[mmmux wake]`.
6. **Verify against exact `HEAD SHA`**: Bind every `accepted` verdict to concrete test pass counts and exact commit SHA; report `blocked` or `exhausted` honestly.
