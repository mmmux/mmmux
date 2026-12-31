# MMMux Phase 1 M1 Architecture Specification: Multi-Kernel Control Plane & NSH Workbench

> **Status**: Signed Off by Chief Architect (Phase 1 · M1, decisions locked & amendments applied)
> **Scope**: `mmmux` local runtime (`crates/mmmux-proto`, `crates/mmmux-core`, `crates/mmmux`), NSH Desktop Workbench (`desktop/mmmux-tray` → `mmmux.app`), Cross-Surface Design Tokens (`DESIGN.md` / NSH / Web Console / Extension), and Cloud-to-Local Supervisor Action Dispatch Protocol.
> **Boundary**: Open-core architecture specification. Legacy `1.x` repositories are strictly out of scope.

---

## 0. Locked Architectural Principles

1. **Single Native Desktop Stack (`NSH`)**: Evolve `desktop/mmmux-tray` (`nsh` + `nsh/base` + `nsh/desktop`) into `mmmux.app` hosting both `<Tray>` (always-on Kill Switch & quick approval) and `<Window id="main">` (multi-kernel supervisor workbench, `nsh.json` already enables `"windows": true`), connected to `mmmuxd.sock` via `mmmux-bridge`. No Tauri/Electron/WebView wrapper; no custom GPU rendering engine.
2. **Neutral-First Semantic Design System**: Eliminate green-tinted large surfaces (such as `#f4f7f5`, `#eaf1ee`, `#0a1512`). Converge on pure neutral palettes (Light: light gray + pure white; Dark: dark gray + near-black). Brand green is restrained strictly to Primary CTA and key active states; status colors (`working` / `done` / `blocked` amber / `alert` red) represent state indicators only and never flood container backgrounds or borders.
3. **Optional Multi-Kernel with Priority Fallback**: Users may install any subset of external multiplexers—or none at all (`mm-native` built-in PTY/Exec fallback). Support explicit default spawn kernel in `config.toml` plus simultaneous discovery and lossless takeover of existing sessions across all running kernels on the same machine.
4. **Zero-Plaintext Cloud & Fail-Closed Local Security**: Preserve `openat(O_DIRECTORY | O_NOFOLLOW)`, `env_clear()`, isolated `0700` temp dirs, monotonic `(daemon_instance_id, kill_switch_epoch)`, fail-closed cross-transport deduplication (`InFlight` / `UnknownPostSend`), and `<= 280B` `SecretRedactor` cloud summary boundaries.

---

## 1. `SessionKernel` Trait & 4-Tier Kernel Priority / Capability Matrix

### 1.1 Unified `SessionKernel` Trait (`crates/mmmux-core/src/session_kernel.rs`)

Replaces the 3-method `ChannelAdapter` (`dispatch` / `poll_status` / `read_tail`) with a full-lifecycle async trait while keeping `ChannelAdapter` as a thin compatibility shim during migration:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelKind {
    HerdrCore, // "hc"
    Rex,       // "rex"
    Tmux,      // "tmux"
    MmNative,  // "mm_native"
}

/// Namespaced cross-kernel session identifier: `<kernel>:<native_id>`
/// Example: `hc:t2m2`, `rex:blk_01`, `tmux:%14`, `mm_native:pty_0195...`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CanonicalSessionId(pub String);

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct KernelCapabilities: u32 {
        const NATIVE_SOCKET_API   = 1 << 0; // Direct Unix socket RPC (no CLI spawn polling)
        const NATIVE_EVENT_STREAM = 1 << 1; // Push lifecycle/status events
        const NATIVE_OSC7501      = 1 << 2; // Emits/parses OSC 7501 semantic status
        const NATIVE_HIERARCHY    = 1 << 3; // Tracks parent/child session ancestry natively
        const NATIVE_LAYOUT_TREE  = 1 << 4; // Workspace/Tab/Split pane tree
        const NATIVE_PTY_STREAM   = 1 << 5; // Direct raw PTY byte stream for PtyAttachV2
        const PERSIST_ACROSS_EXIT = 1 << 6; // Survives mmmuxd restart
    }
}

#[async_trait::async_trait]
pub trait SessionKernel: Send + Sync {
    fn kind(&self) -> KernelKind;
    fn capabilities(&self) -> KernelCapabilities;

    async fn health_check(&self) -> Result<KernelHealth, KernelError>;
    async fn list_sessions(&self) -> Result<Vec<KernelSessionSnapshot>, KernelError>;

    async fn spawn(&self, req: SpawnSessionRequest) -> Result<KernelSessionSnapshot, KernelError>;
    async fn split(&self, parent: &CanonicalSessionId, req: SplitSessionRequest)
        -> Result<KernelSessionSnapshot, KernelError>;
    async fn kill(&self, id: &CanonicalSessionId, force: bool) -> Result<(), KernelError>;

    async fn send_text(&self, id: &CanonicalSessionId, text: &str, submit: bool)
        -> Result<(), KernelError>;
    async fn send_input(&self, id: &CanonicalSessionId, bytes: &[u8]) -> Result<(), KernelError>;
    async fn interrupt(&self, id: &CanonicalSessionId) -> Result<(), KernelError>;
    async fn resize(&self, id: &CanonicalSessionId, cols: u16, rows: u16) -> Result<(), KernelError>;
    async fn read_tail(&self, id: &CanonicalSessionId, lines: usize) -> Result<String, KernelError>;

    /// Bridge to existing `PtyAttachHostManager` single-writer lease & credit flow control.
    async fn attach_pty(&self, id: &CanonicalSessionId)
        -> Result<Box<dyn PtyStreamHandle>, KernelError>;

    /// Subscribe to real-time kernel events; kernels without `NATIVE_EVENT_STREAM`
    /// return a middleware-synthesized stream backed by adaptive polling + screen rules.
    async fn subscribe_events(&self)
        -> Result<tokio::sync::broadcast::Receiver<KernelEvent>, KernelError>;
}
```

> **Wire compatibility (`crates/mmmux-proto`)**: Append `MmNative` to `BackendAdapterKind` (`#[serde(rename = "mm_native")]`) and `TaskChannelKind` without altering existing `hc` / `rex` / `tmux` / `exec` variants.

### 1.2 4-Tier Priority, Detection & Capability Matrix

Default auto-detection and spawn recommendation order: **`herdr-core` → `rex` → `tmux` → `mm-native`**.

| Priority | Kernel | Transport & Discovery | `NATIVE_SOCKET_API` | `NATIVE_EVENT_STREAM` | `NATIVE_OSC7501` | `NATIVE_HIERARCHY` | `NATIVE_LAYOUT_TREE` | `PERSIST_ACROSS_EXIT` | Middleware Gap-Fillers |
| --- | --- | --- | :---: | :---: | :---: | :---: | :---: | :---: | --- |
| **1** | `herdr-core` (`hc`) | Direct local Unix socket (`HC_SOCKET` / default socket) + JSON Schema RPC + event stream | Yes | Yes | Yes | Yes | Yes | Yes | Unifies into `SessionGraph` & `PtyAttachV2`; CLI fallback only if socket absent |
| **2** | `rex` | Local Server API Unix socket (`rex api call`) + `rex events` stream + OSC 7501 | Yes | Yes | Yes | Partial (env) | Yes | Yes | Env-var ancestry (`MMMUX_PARENT_SESSION_ID`) + `SessionGraph` edges |
| **3** | `tmux` (3.3+) | Persistent `tmux -CC` Control Mode channel (`%output`, `%window-*`, `%session-*`) | Partial (`-CC`) | Partial (`-CC`) | Passthrough (`allow-passthrough`) | No | Yes | Yes | Dual-track status engine (**OSC 7501 → TOML Screen Manifests → 15s quiescence debounce**) + env ancestry |
| **4** | `mm-native` | Built-in `mmmuxd` lightweight PTY/Exec host (evolves `LocalPtySessionRegistry` + `PtyAttachHostManager`) | In-process | In-process | Built-in VT/OSC parser | Yes | Optional (flat/split) | M1: in-daemon (`mmmuxd`); M2: detached `mmmux-pty-sidecar` | Zero external dependency fallback; sessions survive NSH window/CLI close in M1, independent sidecar persistence in M2 |

### 1.3 Dual-Track Status Perception & Coexistence Rules

1. **Signal Precedence**:
   - **Track A (Exact)**: Native kernel status event (`herdr-core` / `rex`) or parsed **OSC 7501** sequence (`working` / `blocked` / `done` / `idle`) → `StatusConfidence::Native`.
   - **Track B (Fallback)**: Declarative **TOML Screen Manifests** (`~/.config/mmmux/screen-rules.toml` + built-in rules for `codex`, `agy`, `claude`, `opencode`, `pi`, interactive shells) matching prompt/spinner/permission-card patterns + foreground process inspection + **quiescence debounce** (default `15_000 ms`, matching `DEFAULT_TMUX_QUIESCENCE_MS`) → `StatusConfidence::Heuristic`.
2. **Configuration & Coexistence (`~/.config/mmmux/config.toml`)**:
   ```toml
   [runtime]
   # "auto" (follows hc -> rex -> tmux -> mm_native) or explicit kernel name
   default_spawn_kernel = "auto"
   # Discovery scans all enabled kernels concurrently so pre-existing sessions
   # from hc, rex, and tmux appear together in one unified radar.
   discover_kernels = ["hc", "rex", "tmux", "mm_native"]
   ```
3. **Lossless Takeover**: Existing sessions discovered from any kernel are imported read-only into `SessionGraph` without restarting or mutating their PTY; user/bot actions attach via `PtyAttachV2` single-writer lease (`generation`-fenced) and detach cleanly on release.

---

## 2. `SessionGraph` SQLite Schema & Local Bot Event Stream Protocol

### 2.1 SQLite Schema Extension (Same WAL Database as `SqliteEventLedger`)

Extended inside `crates/mmmux-core/src/event_ledger.rs` (system `libsqlite3`, `PRAGMA journal_mode=WAL`, `0600` file mode, zero new Cargo dependencies). All columns storing text destined for cloud sync remain strictly redacted (`<= 280B`) via `redact_and_truncate_summary`.

```sql
-- Active & recently ended sessions across all kernels on this device
CREATE TABLE IF NOT EXISTS session_nodes (
    session_id         TEXT PRIMARY KEY,       -- CanonicalSessionId, e.g. "hc:t2m2", "tmux:%14"
    device_id          TEXT NOT NULL,
    kernel             TEXT NOT NULL,          -- hc | rex | tmux | mm_native | exec
    native_id          TEXT NOT NULL,          -- Kernel-local address
    workspace_path_hash TEXT,                  -- SHA-256 of canonical workspace path (no raw path to cloud)
    workspace_label    TEXT,                   -- Local display basename only
    agent_kind         TEXT,                   -- codex | agy | claude | opencode | pi | shell | exec
    title              TEXT,                   -- Local human-readable label
    lifecycle_state    TEXT NOT NULL,          -- active | blocked | settled | ended | destroyed
    exec_status        TEXT NOT NULL,          -- working | blocked | done | idle | failed
    status_confidence  TEXT NOT NULL,          -- native | heuristic
    decision_gate_kind TEXT,                   -- option_select | folder_trust | command_approval | auto_continue
    compact_summary    TEXT,                   -- SecretRedactor output, <= 280B
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL,
    ended_at_ms        INTEGER,
    UNIQUE (kernel, native_id)
);

-- Directed topology edges: spawned_by | controlled_by | communicates_with
CREATE TABLE IF NOT EXISTS session_edges (
    edge_id            TEXT PRIMARY KEY,       -- UUIDv7
    from_node_id       TEXT NOT NULL,          -- session_id or external actor ("webchat:gemini:...", "bot:local-1")
    from_node_kind     TEXT NOT NULL,          -- session | webchat | online_bot | local_bot | human
    to_node_id         TEXT NOT NULL,          -- target session_id
    to_node_kind       TEXT NOT NULL,          -- session | webchat | online_bot | local_bot | human
    edge_kind          TEXT NOT NULL,          -- spawned_by | controlled_by | communicates_with
    metadata_json      TEXT,                   -- Bounded structured metadata (no secrets/raw prompts)
    created_at_ms      INTEGER NOT NULL,
    last_active_at_ms  INTEGER NOT NULL,
    UNIQUE (from_node_id, to_node_id, edge_kind)
);

-- Cross-kernel agent/bot communication log (metadata + redacted excerpt for local replay)
CREATE TABLE IF NOT EXISTS session_comms (
    comm_id            TEXT PRIMARY KEY,       -- UUIDv7
    local_seq          INTEGER NOT NULL UNIQUE,
    from_node_id       TEXT NOT NULL,
    to_session_id      TEXT NOT NULL,
    reply_to_comm_id   TEXT,
    delivery_status    TEXT NOT NULL,          -- queued | delivered | skipped_busy | failed
    excerpt_redacted   TEXT,                   -- <= 280B redacted summary
    payload_sha256     TEXT NOT NULL,
    created_at_ms      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_nodes_state
    ON session_nodes (lifecycle_state, exec_status, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_session_edges_to
    ON session_edges (to_node_id, edge_kind);
CREATE INDEX IF NOT EXISTS idx_session_edges_from
    ON session_edges (from_node_id, edge_kind);
CREATE INDEX IF NOT EXISTS idx_session_comms_target
    ON session_comms (to_session_id, local_seq DESC);
```

### 2.2 Process Environment Injection (Cross-Kernel Ancestry)

Whenever `mmmuxd` spawns a session or command through **any** kernel (`hc`, `rex`, `tmux`, `mm-native`, `exec`), it injects exactly three non-secret coordination variables (explicitly allow-listed on top of `env_clear()`):

- `MMMUX_SESSION_ID`: canonical ID of the spawned session (e.g. `tmux:%14` or `mm_native:pty_0195...`)
- `MMMUX_PARENT_SESSION_ID`: canonical ID of the spawning session/actor (if any); automatically creates a `spawned_by` edge in `session_edges`
- `MMMUX_SOCKET`: path to the local `mmmuxd.sock` Unix domain socket (`0600` owner-only)

### 2.3 Zero-Polling Local Bot & Local Agent Event Stream Protocol

Supports all 4 caller classes (`WebChat`, `Online Bot`, `Local Bot`, and `Local Agent` such as Codex/Agy/Claude/Opencode/Pi):

1. **Local Unix Socket (`mmmuxd.sock`, NDJSON JSON-RPC 2.0)**:
   - `graph.snapshot` → `{ cursor, nodes[], edges[], pending_approvals[] }`
   - `graph.subscribe` (`{ since_cursor?, filter?: { kernels?, states?, session_ids? } }`) → continuous NDJSON push frames:
     - `event: "session.upserted"` / `"session.status_changed"` / `"session.ended"`
     - `event: "edge.upserted"` / `"edge.removed"`
     - `event: "approval.pending"` / `"approval.resolved"`
     - `event: "comm.dispatched"`
   - `session.act` (`{ session_id, idempotency_key, action: "steer"|"approve"|"deny"|"select_option"|"interrupt"|"stop", payload }`) → immediate structured execution receipt.
2. **Local Loopback SSE (`http://127.0.0.1:<port>/v2/events/stream`, bearer-authenticated with local daemon token)**:
   - Standard `text/event-stream` with monotonic `id: <local_seq>` and `Last-Event-ID` lossless resume from SQLite WAL (`local_task_events` + `session_comms`), plus `retry: 2000` and `: heartbeat` every `15s`.
   - Local Bots subscribe once and react with zero polling; interventions call `POST /v2/sessions/{session_id}/action` or `mm` MCP tools.
3. **Local Bot Proactive Wake Hook (`mm wake-hook`)**:
   - Layered directly atop `graph.subscribe` / SSE `/v2/events/stream`, `mm wake-hook` provides declarative local callbacks triggered whenever a tracked session transitions to `blocked` or `done` (e.g., invoking a local command or loopback webhook for a client to route back to its own thread).
   - Configured in `~/.config/mmmux/config.toml` (`[[wake_hooks]]` with `on = ["blocked", "done"]`, `kind = "command" | "loopback_webhook"`, bounded timeout, deduplicated by `(event_id, hook_id)`, and redacted `<= 280B` payload).
4. **Cross-Machine Topology Fusion (`direct_enrolled` vs. `bridged_via_hc`)**:
   - `mmmux_inspect`, `SessionGraph`, and NSH `<Window id="main">` explicitly classify every remote node's enrollment mode:
     - `direct_enrolled`: machine running its own enrolled `mmmuxd` (addressed via `computer="<device>"`, full sandbox/PAT/kill-switch enforcement);
     - `bridged_via_hc`: remote host reachable through a local host's `hc` bridge (e.g. `target="<machine>/<pane>"`, read/dispatch proxied via the bridging host).
   - `mm runtime adopt <machine>` provides one-click guided enrollment to promote a `bridged_via_hc` host into a `direct_enrolled` device, eliminating dual-network fragmentation.
5. **Cloud Uplift Boundary**:
   - Only `session_nodes` metadata (`session_id`, `kernel`, `enrollment_mode`, `lifecycle_state`, `exec_status`, `decision_gate_kind`, `compact_summary <= 280B` after `SecretRedactor`) and anonymized edge topology (`from_node_kind -> to_node_kind`, hashed IDs where needed) uplift via `TaskEventsUpliftV2`. Raw terminal buffers, file paths, and unredacted prompts never leave the device.

---

## 3. `mm` CLI 6 Fallback Subcommand Trees

All six command trees operate natively via `mm` / `mmmuxd` even when **zero** external multiplexers (`hc`, `rex`, `tmux`) are installed:

```text
mm
├── 1. doctor [--json] [--fix]
│     Checks: mmmuxd socket/service health, kernel availability (hc/rex/tmux/mm_native),
│     installed Agent CLIs (codex/agy/claude/opencode/pi), sandbox/openat capability,
│     native-host & extension bridge health, and cloud relay connectivity.
│
├── 2. runtime
│     ├── check [--json]                    # Matrix of kernels + Agent CLIs + versions
│     ├── install <hc|rex|tmux> [--yes]     # Guided/automated install (brew/cargo/release)
│     ├── upgrade <hc|rex|tmux|all> [--yes] # Upgrades selected kernel(s); pairs with `mm upgrade`
│     └── adopt <hc-machine>                # One-click enrollment guide promoting `bridged_via_hc` -> `direct_enrolled`
│   (Companions: `mm upgrade [--version <v>]` self-upgrade; `mm wake-hook <list|add|remove|test>` local Bot proactive callback)
│
├── 3. exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]
│     Synchronous sandboxed command execution (or consented full-access) via mmmuxd;
│     zero external kernel dependency.
│
├── 4. command
│     ├── start [--workspace <dir>] [--name <label>] [--json] -- <cmd> [args...]
│     │     Routes to `mmmux_exec_start` -> SQLite `TaskChannelKind::Exec` ledger
│     ├── list  [--active|--all] [--json]
│     ├── read  <exec_id> [--offset <n>] [--tail <lines>] [--follow]
│     └── kill  <exec_id> [--signal <sig>]
│           Routes to `mmmux_exec_kill` with process-group (`-pgid`) cleanup
│
├── 5. skill
│     ├── list    [--builtin|--user|--all] [--json]
│     ├── load    <name> [--raw]             # Prints verified SKILL.md for agent context
│     ├── install <name|path|url>            # Installs/pins skill with SHA-256 manifest check
│     └── sync    [--target <codex|agy|claude|opencode|pi|all>]
│           Synchronizes built-in mmmux orchestration skill + user skills into local Agent homes
│
└── 6. Session Orchestration (kernel-agnostic; works on hc / rex / tmux / mm-native)
      ├── ls     [--kernel <k>] [--state <s|needs-input>] [--json]
      ├── spawn  [--kernel <auto|hc|rex|tmux|mm_native>] [--workspace <dir>]
      │          [--parent <session_id>] [--name <label>] [--] <agent|cmd> [args...]
      ├── send   <session_id> <text> [--no-submit] [--queue] [--idempotency-key <k>]
      ├── wait   <session_id> [--until <done|blocked|any>] [--timeout <sec>] [--json]
      ├── attach <session_id> [--write|--read-only]   # Uses RawTtyGuard + PtyAttachV2 (Ctrl+\ detach)
      ├── stop   <session_id> [--force]               # Interrupt or kill
      └── graph  [--format <tree|json|dot>] [--root <session_id>]
```

---

## 4. Cloud `/api/v2/supervisor/sessions/{pane_id}/action` → Local `mmmuxd` Real WSS Dispatch Protocol

### 4.1 Closing the Existing Stub Gap

Currently, `mmmux-cloud/crates/mmmux-hub/src/console_ui.rs` (`supervisor_action_handler`) validates the tenant Kill Switch, computes an audit digest, **drops `body.instruction`**, and returns `{ "ok": true }` without dispatching to the device.

### 4.2 Wire Protocol Extension (`crates/mmmux-proto/src/frames.rs` ↔ `shared/mmmux-proto/src/frames.rs`)

Append two backward-compatible variants to `ControlFrameV2` (keeping `PROTOCOL_VERSION_V2` and all existing variants untouched):

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionKind {
    Steer,
    Approve,
    Deny,
    SelectOption,
    Interrupt,
    Stop,
    SetAutoContinue,
}

/// Hub -> Relay -> Local `mmmuxd` real-time intervention dispatch frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorActionDispatchV2 {
    pub protocol_version: u16,
    pub action_id: String,               // UUIDv7 generated by Hub
    pub idempotency_key: String,         // Caller-supplied or Hub-derived stable key
    pub tenant_id: String,
    pub device_id: String,
    pub target_session_id: String,       // CanonicalSessionId or legacy pane_id
    pub action_kind: SupervisorActionKind,
    pub kill_switch_epoch_hint: u64,     // Monotonic guard checked by local daemon
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_index: Option<u16>,       // For SelectOption
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,     // For Approve / Deny
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_continue: Option<bool>,     // For SetAutoContinue
    /// Ephemeral E2E-encrypted instruction blob (XChaCha20-Poly1305 / Noise session key);
    /// Hub never stores plaintext in DB/logs and discards immediately after WSS enqueue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_instruction_b64: Option<String>,
    pub instruction_sha256: String,      // Matches audit metadata path_hash/digest
    pub expires_at_unix: u64,            // Hard TTL (default 30s)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionOutcome {
    Executed,
    DuplicateIgnored,
    RejectedKillSwitch,
    RejectedExpired,
    RejectedSessionNotFound,
    RejectedLeaseConflict,
    ExecutionFailed,
}

/// Local `mmmuxd` -> Relay -> Hub execution receipt frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorActionReceiptV2 {
    pub protocol_version: u16,
    pub action_id: String,
    pub idempotency_key: String,
    pub device_id: String,
    pub target_session_id: String,
    pub outcome: SupervisorActionOutcome,
    pub executed_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// SecretRedactor-sanitized <= 280B summary (never raw terminal output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_summary: Option<String>,
}
```

### 4.3 End-to-End Dispatch & Fail-Closed Lifecycle

```text
Web Console / Bot
  │ POST /api/v2/supervisor/sessions/{session_id}/action
  │ Headers: Authorization (OAuth/PAT with `supervisor:write`), Idempotency-Key
  ▼
mmmux-hub (console_ui.rs)
  1. Authenticate & enforce PAT/OAuth scope + tenant Kill Switch (allow only `stop`/`deny` when engaged).
  2. Verify target `device_id` has an active WSS relay session; if offline, return HTTP 503 (`device_offline`) — NEVER claim `ok: true`.
  3. Build `SupervisorActionDispatchV2` (TTL = 30s), drop plaintext from memory after WSS send, await `SupervisorActionReceiptV2` up to `10s` (on timeout return HTTP 202 `status: "uncertain_in_flight"` with `action_id` — fail closed, no blind retry).
  ▼
mmmux-relayd (WSS Frame Router)
  4. Forward frame over authenticated device WSS tunnel (zero plaintext inspection/storage).
  ▼
Local mmmuxd (crates/mmmux/src/host.rs)
  5. Check `now <= expires_at_unix` and local Kill Switch epoch (allow only `Stop`/`Deny` when engaged).
  6. Check cross-transport dedup table (`InFlight` / `UnknownPostSend` / `Completed` keyed by `idempotency_key`).
  7. Resolve `target_session_id` in `SessionGraph` -> dispatch to owning `SessionKernel` (`send_text` / `interrupt` / `kill` / approval resolver / `auto_continue` toggle).
  8. Emit `SupervisorActionReceiptV2` back over WSS + push local `SessionGraph` event to NSH app & Local Bots.
  ▼
mmmux-hub
  9. Persist zero-plaintext `AuditMetadataEvent` with real `outcome` + `latency_ms` and return receipt JSON to caller.
```

---

## 5. NSH `<Window id="main">` Workbench & Cross-Surface Neutral Design Token / Component Plan

### 5.1 NSH Single-App Dual-Surface Architecture (`desktop/mmmux-tray` → `mmmux.app`)

Reuse the existing `nsh` (`nsh`, `nsh/base`, `nsh/desktop`) application and `mmmux-bridge` → `mmmuxd.sock` transport:

```text
mmmux.app (NSH Native Process)
├── <Tray>                  # Always-on menu bar companion: Kill Switch, badge count, quick approve, "Open Workbench"
└── <Window id="main">      # Multi-kernel Supervisor Workbench (nsh.json "windows": true)
    ├── Left Rail (260px)   # Needs-Input Pinned Radar (Needs input ↑ -> Working -> Done -> Idle),
    │                       # filterable by Device & Kernel (hc | rex | tmux | mm-native)
    ├── Center Stage        # Mode A: SessionGraph Topology Tree/DAG (WebChat/Bot -> Parent -> Child/Exec)
    │                       # Mode B: Structured Approval / Decision Gate & Steer Card Stack
    │                       # Mode C: Native Terminal Escape Hatch (<Canvas> + dirty-rect VT cell buffer)
    └── Right Drawer (320px)# Selected Session Inspector: metadata, env ancestry, comms log,
                            # "Take Writer Lease" / "Open in External Terminal" / Kill Switch
```

#### Open a delegated worker from its parent task (design target)

A user can expand a task, identify each worker, and open its actual execution even after closing the originating chat. The parent’s summary is optional. The workbench must work before the parent replies.

1. **Launch.** When a client delegates through mmmux and selects hc, start each independently addressable worker in its own retained hc terminal. Record the actual device and native terminal identity on the session node and link it to the originating session with the existing `spawned_by` edge. Preserve nested delegation. A client must expose its delegation hook or supply a verifiable session binding. Private in-process workers without such a binding have no terminal to open.
2. **Organize.** Group by parent task, then show each worker’s purpose, agent, device, state and last activity. Surface blocked children under Needs input with a link back to the same tree node. Keep unlinked sessions separately discoverable. Never infer ancestry from similar prompts, titles or working directories.
3. **Open.** Open the selected worker read-only at its current output, with retained scrollback and an option to follow live output. Detaching leaves the worker running. Input requires a separate authorized writer lease. Reopening resolves the same execution and never spawns another worker.
4. **ACP.** For an Agent Client Protocol worker, run the protocol client in the hc terminal. It owns the agent’s protocol streams and renders session updates, tool activity, results and permission requests for the user. Bind each view to the correct ACP session. Keep the wire stream private. If only a shared transport exists, expose the supported session view and clearly label any unavailable terminal action.
5. **Return later.** Closing the chat or finishing the parent must leave active children reachable. After completion, show retained output while available. Distinguish offline, expired history and denied access. Verify identity on reconnect to avoid opening a reused pane. Keep raw scrollback out of the cloud event ledger.

**Acceptance scenario.** Delegate a test run and an ACP review from one chat. Close the chat while tests stream and the reviewer waits for input. From the workbench, locate both under their parent, open the exact failing command and the reviewer’s pending request, detach and reopen without a second launch. After completion, verify that retained output opens and that a removed terminal is reported as unavailable.

#### Built-In Terminal Escape Hatch (Zero-Engine-Rewrite Design)

- **State owner (`crates/mmmux-core/src/vt_grid.rs`)**: Lightweight VT100/ANSI/OSC-7501 cell grid (`cols × rows`, 16/256/truecolor fg/bg, bold/underline/inverse, cursor, dirty row bitmask) fed directly from `PtyAttachV2` binary stream (`PtyAttachHostManager` single-writer lease).
- **Renderer (`desktop/mmmux-tray/components/TerminalCanvas.tsx`)**: NSH native `<Canvas>` subscribing to dirty-row patches over `mmmux-bridge` at `<= 60fps`, capturing keyboard/paste/resize events when the user acquires the single-writer lease, and releasing the lease cleanly on blur/detach (`Ctrl+\` or button).
- **External Escape Hatch**: Preserves one-click handoff (`Open in Herdr / Rex / Terminal.app / iTerm`) for heavy interactive work.

### 5.2 Neutral-First Color Palette Correction (Replacing Green-Tinted Surfaces)

Replaces the green-tinted Porcelain `2.1.0` backgrounds (`#f4f7f5`, `#eaf1ee`, `#0a1512`, `#10201b`) with pure neutral grayscale surfaces across **all 3 frontends** (`mmmux.app` NSH, `app.mmmux.com` Web Console, `extension/` Side Panel & HUD):

| Semantic Token | Light Mode (Neutral Gray + Pure White) | Dark Mode (Neutral Dark Gray + Near-Black) | Usage Rule |
| --- | --- | --- | --- |
| `--mm-bg-canvas` | `#f5f6f7` | `#0e1012` | App shell / page background |
| `--mm-bg-chrome` | `#eef0f2` | `#14171a` | Sidebar / toolbar / rail |
| `--mm-bg-surface` | `#ffffff` | `#181b1f` | Cards, panels, modals |
| `--mm-bg-raised` | `#f0f2f4` | `#20242a` | Secondary buttons, hover chips |
| `--mm-bg-raised-hover` | `#e6e9ec` | `#282d35` | Raised hover state |
| `--mm-border-subtle` | `rgba(17, 24, 39, 0.08)` | `rgba(255, 255, 255, 0.08)` | Default hairline dividers & card borders |
| `--mm-border-strong` | `rgba(17, 24, 39, 0.16)` | `rgba(255, 255, 255, 0.16)` | Inputs, focused borders |
| `--mm-text-primary` | `#111315` | `#f3f4f6` | Primary headings & body |
| `--mm-text-secondary` | `#525860` | `#9ca3af` | Secondary labels & metadata |
| `--mm-text-muted` | `#7a828c` | `#6b7280` | Timestamps, placeholders |
| `--mm-brand-primary` | `#087f5b` | `#2fbf8f` | **Restrained**: Primary CTA button fill & key active indicator ONLY |
| `--mm-brand-primary-hover` | `#066a4c` | `#3ad19f` | Primary CTA hover |
| `--mm-brand-on-primary` | `#ffffff` | `#0b1210` | Text/icon on Primary CTA |
| `--mm-status-working` | `#087f5b` | `#2fbf8f` | Active working dot / badge text ONLY |
| `--mm-status-done` | `#16a34a` | `#3ecf8e` | Completed state dot / badge text ONLY |
| `--mm-status-blocked` | `#b45309` | `#f2a33c` | `Needs input` / approval amber dot / badge text ONLY |
| `--mm-status-alert` | `#dc2626` | `#ff6b6b` | Error / Kill Switch red dot / badge text ONLY |

> **Hard Visual Guardrail**: Status soft tints (when used on tiny badges) must stay `<= 10%` opacity and strictly inside `Badge` pills—never applied to full card backgrounds, full row fills, or thick card borders.

### 5.3 Cross-Surface Token Synchronization & 6 Standard Base Components

1. **Single Source of Truth (`DESIGN.md` `2.2.0-neutral`)**:
   - Canonical token schema lives in `DESIGN.md` YAML frontmatter (and mirrored in `contracts/mmmux-v2-shared-contract.json` `design_tokens`).
   - A small deterministic generator/check script (`scripts/sync-design-tokens.mjs`, enforced in CI) emits and verifies zero-drift token files for all three surfaces:
     - **NSH Desktop**: `desktop/mmmux-tray/ui/tokens.ts` (replaces hardcoded colors in `i18n.ts` / `Tray.tsx` / `approval-panel.tsx`)
     - **Web Console**: `mmmux-cloud/web-console/theme/tokens.css` (eliminates green `--craft-*` variables in `components.css`)
     - **Browser Extension**: `extension/theme/tokens.css` (shared by `control-center`, side panel, and in-page HUD)
   - CI lint rule rejects new raw hex/rgba color literals outside token definition files.
2. **6 Standard Base Components (Identical Prop & Semantic Contract Across NSH / Web / Extension)**:

| Component | Variants / States | Semantic Responsibility |
| --- | --- | --- |
| `Button` | `primary` (brand green), `secondary` (neutral), `ghost`, `danger` (alert); `sm` / `md`; `loading` / `disabled` | Single source for all clickable actions; brand green appears ONLY on `variant="primary"` |
| `Switch` | `checked`, `disabled`, `tone="brand"|"danger"` | Auto-Continue, Kill Switch, Full Access, and preference toggles |
| `Card` | `surface="default"|"subtle"`, `padding="sm"|"md"`, `interactive` | Neutral container with hairline `--mm-border-subtle`; zero colored borders or tinted backgrounds |
| `Badge` | `tone="neutral"|"working"|"done"|"blocked"|"alert"`, `dot` | Compact kernel tag (`hc`/`rex`/`tmux`/`native`), status pill, count indicator |
| `ApprovalCard` | `gateKind`, `deviceName`, `sessionLabel`, `riskLevel`, `expiresInSec`, `onApprove`, `onDeny`, `onSelectOption` | Unified Decision Gate & Tier-3 command/folder approval card (replaces ad-hoc approval markup) |
| `SessionRow` | `sessionId`, `kernel`, `agentKind`, `status`, `summary`, `depth` (tree indent), `selected`, `onSelect`, `onAttach` | Unified list/tree row for Left Radar, `SessionGraph`, Web Console `/supervisor`, and Extension sidebar |

---

## 6. M1 → M2 Implementation Sequence & Open Review Items

### Proposed Execution Milestones

1. **M1a (Contracts & Tokens)**: Merge this spec → update `DESIGN.md` (`2.2.0-neutral`) + `scripts/sync-design-tokens.mjs` + `ControlFrameV2` (`SupervisorActionDispatchV2`/`ReceiptV2`) in `mmmux-proto` (0-diff across `mmmux` & `mmmux-cloud`).
2. **M1b (Kernel & Graph Core)**: Land `SessionKernel` Trait + `SessionGraph` SQLite tables + `MMMUX_SESSION_ID`/`MMMUX_PARENT_SESSION_ID`/`MMMUX_SOCKET` injection + `herdr-core` socket & `mm-native` adapters + Local SSE event stream.
3. **M1c (Real WSS Action & CLI Fallback)**: Wire real `SupervisorActionDispatchV2` in `mmmux-cloud` + `mmmuxd`; land `mm doctor`, `mm runtime`, `mm exec`, `mm command`, `mm skill`, and `mm ls|spawn|send|wait|attach|graph`.
4. **M2 (Rex/Tmux Adapters & NSH `<Window id="main">`)**: Add `rex` Server API & `tmux -CC` + TOML screen rules; build NSH `<Window id="main">` + 6 base components + `<Canvas>` VT escape hatch.

### Locked Chief Architect Decisions (Applied)

1. **`SupervisorActionDispatchV2` Encryption Strategy (Locked)**: In M1, `Steer` freeform text is sealed with the device-level Noise/Relay session key, while body-less enum actions (`Approve`, `Deny`, `Stop`, `Interrupt`, `SelectOption`, `SetAutoContinue`) traverse authenticated WSS/TLS verified by `instruction_sha256` and `kill_switch_epoch_hint`. M1 does not require a browser-side WebCrypto key ceremony, and the Hub must immediately `drop` plaintext from memory upon WSS enqueue (`content_retained: false`).
2. **`mm-native` M1 Persistence Scope (Locked)**: In M1, `mm-native` runs in-process inside the `mmmuxd` daemon (sessions survive NSH window close and CLI exit; reset only on `mmmuxd` restart). The independent detached `mmmux-pty-sidecar` daemon is scheduled for M2.
3. **Neutral Palette & `DESIGN.md` Rollout (Locked)**: Confirmed Light `#f5f6f7 / #eef0f2 / #ffffff`, Dark `#0e1012 / #14171a / #181b1f`, restrained brand green (Primary CTA & key active state only; status soft tints `<= 10%` opacity strictly inside `Badge`). Bump `DESIGN.md` to `2.2.0-neutral` and land `scripts/sync-design-tokens.mjs` first in M1a.
4. **Additional M1/M2 Scope Locked**: Added `mm wake-hook` (local Bot proactive callback bridge atop UDS/SSE) and explicit cross-machine topology fusion (`direct_enrolled` vs. `bridged_via_hc` + `mm runtime adopt`).
