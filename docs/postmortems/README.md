# Engineering Postmortems

Sanitized index of production and integration incidents resolved in `mmmux` v2.x.

## Rule: Read Before Touching Covered Surfaces

Before modifying any of the following surfaces, read the corresponding postmortem entry (and its linked write-up when present):

- **OAuth token lifecycles, WSS entitlement refresh, multi-computer routing, or approval receipts** → PM-001, PM-002, PM-003, PM-004
- **Web Console CSS/layout & split-relay telemetry uplift** → PM-005, PM-006
- **Gemini / WebChat `@`-mention dispatch, MCP server naming, or extension DOM pickers** → [PM-007](2026-12-30-gemini-notebook-mcp-conflict.md)
- **macOS `launchd` agents, locale-sensitive subprocesses, or `tmux` format parsing** → [PM-008](2026-12-30-launchd-c-locale-tmux-delimiter.md)
- **Multi-worktree parallel tracks touching shared host/orchestration entrypoints (`host.rs`, etc.)** → [PM-009](2026-12-30-parallel-worktree-host-wiring.md)

## Incident Index

| ID | Incident Summary | Root Cause | Permanent Invariant & Contract |
| --- | --- | --- | --- |
| **PM-001** | OAuth connectors failed with `401 Unauthorized` after 60 minutes | Short-lived `access_token` (1h) without `refresh_token` rotation | `oauth_refresh_tokens` SHA-256 table; 24h access + 90d atomic rotating `refresh_token`; replay returns `400 invalid_grant` |
| **PM-002** | Long-lived WSS connections hit `entitlement_expired` blocking even read-only tools after 1h | `EntitlementTicket` was minted only at `HelloV2` handshake | Relay emits automatic 30m (`1800s`) `EntitlementPushV2` refreshes; client triggers pre-expiry reconnect fallback |
| **PM-003** | Multi-computer tenants omitting `computer` received raw HTTP `400` without guidance | Missing/ambiguous `computer` threw HTTP error before MCP result formatting | Return HTTP `200` with MCP `result.isError: true`, `computer_selection_required` / `ambiguous_computer_name`, and `online_computers` list |
| **PM-004** | Opaque `approval_pending` errors left users unsure which machine or button to click | Raw error string omitted device name, Guard path, countdown, and resume key | Standardized 10-field `approval_pending` receipt in `contracts/mmmux-v2-shared-contract.json` (`device_name`, `guard_panel_hint`, `20s`/`300s` countdown, `mmmux://guard?approval_id=...`, `approval_id` resume) |
| **PM-005** | Single-line `.mm-input` text inputs stretched vertically to `210px` inside column cards | Global `.mm-input { flex: 1 1 210px; }` applied `flex-basis: 210px` along the vertical main axis in `flex-direction: column` stacks | Default `.mm-input { flex: 0 0 auto; }`; scope `flex: 1 1 210px` strictly to horizontal row toolbars (`.mm-filter-bar > .mm-input`, etc.) |
| **PM-006** | Split regional `mmmux-relayd` (`ap-1`) failed to populate Hub `/supervisor` & `/runtimes` | `HttpHubControlBackend` lacked forwarding implementations for `TaskEventsUpliftV2` and `DeviceInventoryUpliftV2` | Dedicated `/internal/v2/control/{ingest-task-events,report-device-telemetry,report-device-inventory}` RPCs covered by `split_relay_uplift_e2e.rs` |
| **PM-007** | [Gemini same-name Notebook (`MMmux`) vs Custom MCP (`@Mmmux`) tool-injection conflict](2026-12-30-gemini-notebook-mcp-conflict.md) | Sharing a name across a Gemini Notebook and Custom MCP server caused server-side tool injection to bind the Notebook instead of MCP tools | Distinguish Custom MCP targets from Notebooks in `at-mentions-v2` DOM pickers (by item type/section, never display text alone) and document distinct naming |
| **PM-008** | [macOS `launchd` default `C` locale corrupted non-ASCII `tmux` format delimiters](2026-12-30-launchd-c-locale-tmux-delimiter.md) | `launchd` runs with `C`/`POSIX` locale by default; `tmux -F` replaced non-ASCII UTF-8 delimiters with `_` | Use strictly 7-bit ASCII control characters (`\x1f` / `\x1e`) for `tmux` format delimiters and default `LANG`/`LC_ALL` to `en_US.UTF-8` when spawning managed daemons |
| **PM-009** | [Multi-worktree parallel isolation of `host.rs` left helper modules un-wired](2026-12-30-parallel-worktree-host-wiring.md) | Parallel tracks added standalone helper modules without editing shared `host.rs`, passing unit tests while production calls remained un-wired | Mandatory post-merge real-wiring verification checklist: grep call sites in `host.rs`/entrypoints and run an end-to-end integration test exercising the live path |
