# Engineering Postmortems

Sanitized index of production and integration incidents resolved in `mmmux` v2.x. Read the relevant entry before modifying OAuth token lifecycles, WSS entitlement pushes, multi-computer MCP routing, or approval receipts.

| ID | Incident Summary | Root Cause | Permanent Invariant & Contract |
| --- | --- | --- | --- |
| **PM-001** | OAuth connectors failed with `401 Unauthorized` after 60 minutes | Short-lived `access_token` (1h) without `refresh_token` rotation | `oauth_refresh_tokens` SHA-256 table; 24h access + 90d atomic rotating `refresh_token`; replay returns `400 invalid_grant` |
| **PM-002** | Long-lived WSS connections hit `entitlement_expired` blocking even read-only tools after 1h | `EntitlementTicket` was minted only at `HelloV2` handshake | Relay emits automatic 30m (`1800s`) `EntitlementPushV2` refreshes; client triggers pre-expiry reconnect fallback |
| **PM-003** | Multi-computer tenants omitting `computer` received raw HTTP `400` without guidance | Missing/ambiguous `computer` threw HTTP error before MCP result formatting | Return HTTP `200` with MCP `result.isError: true`, `computer_selection_required` / `ambiguous_computer_name`, and `online_computers` list |
| **PM-004** | Opaque `approval_pending` errors left users unsure which machine or button to click | Raw error string omitted device name, Guard path, countdown, and resume key | Standardized 10-field `approval_pending` receipt in `contracts/mmmux-v2-shared-contract.json` (`device_name`, `guard_panel_hint`, `20s`/`300s` countdown, `mmmux://guard?approval_id=...`, `approval_id` resume) |
| **PM-005** | Single-line `.mm-input` text inputs stretched vertically to `210px` inside column cards | Global `.mm-input { flex: 1 1 210px; }` applied `flex-basis: 210px` along the vertical main axis in `flex-direction: column` stacks | Default `.mm-input { flex: 0 0 auto; }`; scope `flex: 1 1 210px` strictly to horizontal row toolbars (`.mm-filter-bar > .mm-input`, etc.) |
| **PM-006** | Split regional `mmmux-relayd` (`ap-1`) failed to populate Hub `/supervisor` & `/runtimes` | `HttpHubControlBackend` lacked forwarding implementations for `TaskEventsUpliftV2` and `DeviceInventoryUpliftV2` | Dedicated `/internal/v2/control/{ingest-task-events,report-device-telemetry,report-device-inventory}` RPCs covered by `split_relay_uplift_e2e.rs` |
