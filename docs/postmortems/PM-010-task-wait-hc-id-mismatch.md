# PM-010: `task_wait` Silent Timeout on `hc` Coding Workers (`hc:<addr>` vs `task_<addr>` ID Mismatch & `working -> idle` Convergence)

- **Date**: 2026-12-31
- **Affected Versions**: `<= v26.1228.34`
- **Fixed In**: `v26.1228.35` (Phase 7B / M7b)
- **Discovery Path**: First live dogfooding run of `mmmux_spawn` + `task_wait` during Phase 7A (`hc:t2ny` / `hc:t2nz`).

## Symptom

When an orchestrator launched a visible `hc` coding worker via `mmmux_spawn` (which returns `task_id: "hc:t2ny"`), calling `task_wait(task_ids=["hc:t2ny"], timeout_ms=45000)` repeatedly timed out with `outcome: "still_running", events: []` even after the worker completed its turn and returned to the CLI prompt.

## Root Causes

1. **ID prefix mismatch between spawn & monitor**:
   - `execute_mmmux_spawn_tool` returned the canonical session ID `hc:<addr>` (e.g. `hc:t2ny`) as `task_id`.
   - `hc_monitor` in `crates/mmmux/src/host.rs:7802` and `mmmux_prompt` in `host.rs:8559` emitted `ChannelSample.task_id` as `format!("task_{}", t.address)` (`task_t2ny`).
   - Both local `query_local_task_events` (`crates/mmmux-core/src/ipc.rs`) and cloud `event_bus.rs` compared `task_id` by exact string equality, so `hc:t2ny` never matched `task_t2ny`.
2. **`working -> idle` not treated as turn completion**:
   - Interactive coding agents (`codex`, `claude`) frequently transition from `working` back to `idle` (prompt visible) rather than emitting an explicit `done` status.
   - `TaskTransitionMonitor::observe` (`crates/mmmux-core/src/channel_adapter.rs`) kept `effective_status = TaskExecutionStatus::Idle`, for which `is_terminal()` is `false`, so `task_wait` filtered the transition out.

## Fix

1. Updated `hc_monitor` and `mmmux_prompt` to emit canonical `hc:<addr>` as `task_id`.
2. Added canonical equivalence matching (`task_ids_equivalent`) in both local `mmmux-core/src/ipc.rs` and cloud `mmmux-hub/src/event_bus.rs` so `"hc:t2ny"`, `"task_t2ny"`, and `"t2ny"` match interchangeably without colliding across distinct kernel namespaces (`tmux:`, `rex:`, `mm_native:`, `cloud:`).
3. Promoted `Working -> Idle` transitions on interactive agent channels (`Hc`, `Rex`, `Tmux`, `MmNative`) to `TaskExecutionStatus::Done` in `TaskTransitionMonitor::observe`, ensuring immediate millisecond-level `task_wait` wakeup.

## Guardrails & Verification

- Added unit tests for `task_ids_equivalent` and `Working -> Idle` -> `Done` promotion in `mmmux-core` and `mmmux-hub`.
- Verified live end-to-end on `v26.1228.35`: `mmmux_spawn` + `task_wait(task_ids=["hc:..."])` wakes immediately with `outcome: "terminal"` on turn completion.

## Layer-2 Follow-Up (`v26.1228.36`, M7c)

Live dogfooding probe `hc:t2p5` on `v26.1228.35` exposed two remaining state-machine interaction defects:
1. `emit_working_dispatch_event` (`crates/mmmux/src/host.rs`) passed `target_id = "hc:t2p5"` directly into `mon.observe(channel, target_id, ...)`, causing `TaskTransitionMonitor` to key the slot as `"hc:hc:t2p5"` (double prefix) while `refresh_hc_transitions` polled `"t2p5"` under key `"hc:t2p5"`.
2. `TaskTransitionMonitor::observe` (`crates/mmmux-core/src/channel_adapter.rs`) unconditionally reset `entry.last_status = TaskExecutionStatus::Idle` when `active_turn` transitioned from a synthetic dispatch fence (`disp_*`) to a real turn fence (`turn_*`), preventing the subsequent `Working -> Idle => Done` promotion.

### Layer-2 Fix
- Stripped `<kernel>:` prefix into `monitor_key` inside `emit_working_dispatch_event` while preserving canonical `sample.task_id` (`"hc:<addr>"`), and shortened `hc_sampler_task` tick interval from `8s` to `2s` for ~1–2s wakeup latency.
- Preserved `entry.last_status = Working` across `disp_* -> turn_*` fence transitions in `channel_adapter.rs`, with regression unit test and live `v26.1228.36` `task_wait` wakeup verification (`outcome: "terminal"`, `timed_out: false`).
