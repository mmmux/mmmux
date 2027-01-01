//! Local SQLite WAL Event Ledger (`event_id` UUIDv7, `local_seq`, `at-least-once`
//! offline replay, and idempotent deduplication) using system `libsqlite3` on Unix
//! (zero new Cargo dependencies).

use crate::secret_redactor::redact_and_truncate_summary;
use mmmux_proto::orchestration::TaskStatusEvent;
#[cfg(all(unix, not(target_env = "musl")))]
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

/// Node kind for directed `SessionGraph` edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionNodeKind {
    Session,
    Webchat,
    OnlineBot,
    LocalBot,
    Human,
}

impl SessionNodeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Webchat => "webchat",
            Self::OnlineBot => "online_bot",
            Self::LocalBot => "local_bot",
            Self::Human => "human",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw {
            "webchat" => Self::Webchat,
            "online_bot" => Self::OnlineBot,
            "local_bot" => Self::LocalBot,
            "human" => Self::Human,
            _ => Self::Session,
        }
    }
}

/// Directed edge kind connecting actors and sessions in `SessionGraph`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEdgeKind {
    SpawnedBy,
    ControlledBy,
    CommunicatesWith,
}

impl SessionEdgeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SpawnedBy => "spawned_by",
            Self::ControlledBy => "controlled_by",
            Self::CommunicatesWith => "communicates_with",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw {
            "controlled_by" => Self::ControlledBy,
            "communicates_with" => Self::CommunicatesWith,
            _ => Self::SpawnedBy,
        }
    }
}

/// Persistent row in `session_nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionNodeRecord {
    pub session_id: String,
    pub device_id: String,
    pub kernel: String,
    pub native_id: String,
    #[serde(default = "default_enrollment_mode")]
    pub enrollment_mode: String,
    #[serde(default = "default_provenance")]
    pub provenance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub lifecycle_state: String,
    pub exec_status: String,
    pub status_confidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_gate_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_summary: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
}

fn default_enrollment_mode() -> String {
    "direct_enrolled".to_owned()
}

fn default_provenance() -> String {
    "managed".to_owned()
}

/// Persistent row in `session_edges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEdgeRecord {
    pub edge_id: String,
    pub from_node_id: String,
    pub from_node_kind: SessionNodeKind,
    pub to_node_id: String,
    pub to_node_kind: SessionNodeKind,
    pub edge_kind: SessionEdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_json: Option<String>,
    pub created_at_ms: u64,
    pub last_active_at_ms: u64,
}

/// A cursor-bearing event in the local graph stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphPushEvent {
    pub cursor: u64,
    pub event: String,
    pub payload: Value,
}

const GRAPH_EVENT_RETENTION: usize = 4096;

pub(crate) fn communication_edge(
    from: &str,
    to: &str,
    char_len: usize,
    now: u64,
    previous: Option<&SessionEdgeRecord>,
) -> SessionEdgeRecord {
    let now = previous.map_or(now, |edge| now.max(edge.last_active_at_ms));
    let previous_count = previous
        .and_then(|edge| edge.metadata_json.as_deref())
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|meta| meta["msg_count"].as_u64())
        .unwrap_or_default();
    SessionEdgeRecord {
        edge_id: previous.map_or_else(|| generate_uuid_v7(now), |e| e.edge_id.clone()),
        from_node_id: from.to_owned(),
        from_node_kind: if from == "cli" {
            SessionNodeKind::Human
        } else {
            SessionNodeKind::Session
        },
        to_node_id: to.to_owned(),
        to_node_kind: SessionNodeKind::Session,
        edge_kind: SessionEdgeKind::CommunicatesWith,
        metadata_json: Some(
            json!({
                "last_msg_at_ms": now,
                "msg_count": previous_count.saturating_add(1),
                "char_len": char_len,
            })
            .to_string(),
        ),
        created_at_ms: previous.map_or(now, |edge| edge.created_at_ms),
        last_active_at_ms: now,
    }
}

pub(crate) fn communication_payload(edge: &SessionEdgeRecord, kernel: &str) -> Value {
    let metadata = edge
        .metadata_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or_default();
    json!({
        "from_session_id": redact_and_truncate_summary(&edge.from_node_id).0,
        "to_session_id": redact_and_truncate_summary(&edge.to_node_id).0,
        "kernel": kernel,
        "last_msg_at_ms": metadata["last_msg_at_ms"],
        "msg_count": metadata["msg_count"],
        "char_len": metadata["char_len"],
    })
}

/// Persistent row in `session_comms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCommRecord {
    pub comm_id: String,
    pub local_seq: u64,
    pub from_node_id: String,
    pub to_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_comm_id: Option<String>,
    pub delivery_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt_redacted: Option<String>,
    pub payload_sha256: String,
    pub created_at_ms: u64,
}

/// Snapshot of the `SessionGraph` persisted in SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphSnapshot {
    pub cursor: u64,
    pub nodes: Vec<SessionNodeRecord>,
    pub edges: Vec<SessionEdgeRecord>,
}

fn sanitize_opt_summary(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| redact_and_truncate_summary(s).0)
        .filter(|s| !s.is_empty())
}

const SESSION_GRAPH_SCHEMA_VERSION: u64 = 2;
#[cfg_attr(any(not(unix), target_env = "musl"), allow(dead_code))]
const META_SESSION_GRAPH_SCHEMA_VERSION: &str = "session_graph_schema_version";

/// Generate an RFC 9562 UUIDv7 string using `now_ms` + CSPRNG random bits.
pub fn generate_uuid_v7(now_ms: u64) -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    let ts_bytes = now_ms.to_be_bytes();
    bytes[0..6].copy_from_slice(&ts_bytes[2..8]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

#[cfg(all(unix, not(target_env = "musl")))]
mod sqlite_ffi {
    use super::*;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::ptr;

    #[repr(C)]
    struct sqlite3 {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct sqlite3_stmt {
        _private: [u8; 0],
    }

    const SQLITE_OK: c_int = 0;
    const SQLITE_BUSY: c_int = 5;
    const SQLITE_LOCKED: c_int = 6;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_DONE: c_int = 101;
    const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
    const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

    pub const STORAGE_MAINTENANCE_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
    const META_LAST_STORAGE_MAINTENANCE_MS: &str = "last_storage_maintenance_ms";

    #[link(name = "sqlite3")]
    unsafe extern "C" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            pp_db: *mut *mut sqlite3,
            flags: c_int,
            z_vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close(db: *mut sqlite3) -> c_int;
        fn sqlite3_errmsg(db: *mut sqlite3) -> *const c_char;
        fn sqlite3_exec(
            db: *mut sqlite3,
            sql: *const c_char,
            cb: *const c_void,
            arg: *mut c_void,
            errmsg: *mut *mut c_char,
        ) -> c_int;
        fn sqlite3_free(ptr: *mut c_void);
        fn sqlite3_prepare_v2(
            db: *mut sqlite3,
            z_sql: *const c_char,
            n_byte: c_int,
            pp_stmt: *mut *mut sqlite3_stmt,
            pz_tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_finalize(stmt: *mut sqlite3_stmt) -> c_int;
        fn sqlite3_step(stmt: *mut sqlite3_stmt) -> c_int;
        fn sqlite3_bind_text(
            stmt: *mut sqlite3_stmt,
            idx: c_int,
            val: *const c_char,
            n_bytes: c_int,
            destructor: isize,
        ) -> c_int;
        fn sqlite3_bind_int64(stmt: *mut sqlite3_stmt, idx: c_int, val: i64) -> c_int;
        fn sqlite3_bind_null(stmt: *mut sqlite3_stmt, idx: c_int) -> c_int;
        fn sqlite3_column_type(stmt: *mut sqlite3_stmt, col: c_int) -> c_int;
        fn sqlite3_column_text(stmt: *mut sqlite3_stmt, col: c_int) -> *const u8;
        fn sqlite3_column_bytes(stmt: *mut sqlite3_stmt, col: c_int) -> c_int;
        fn sqlite3_column_int64(stmt: *mut sqlite3_stmt, col: c_int) -> i64;
    }

    const SQLITE_TRANSIENT: isize = -1;
    const SQLITE_NULL: c_int = 5;

    struct Stmt(*mut sqlite3_stmt);
    impl Drop for Stmt {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    sqlite3_finalize(self.0);
                }
            }
        }
    }

    /// Persistent local SQLite WAL ledger for `TaskStatusEvent` records.
    pub struct SqliteEventLedger {
        db: *mut sqlite3,
        is_on_disk: bool,
    }

    unsafe impl Send for SqliteEventLedger {}

    impl Drop for SqliteEventLedger {
        fn drop(&mut self) {
            if !self.db.is_null() {
                unsafe {
                    sqlite3_close(self.db);
                }
                self.db = ptr::null_mut();
            }
        }
    }

    impl SqliteEventLedger {
        pub fn open(path: &Path) -> Result<Self, String> {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create ledger dir {}: {e}", parent.display()))?;
            }
            if path.as_os_str() != ":memory:"
                && let Ok(meta) = std::fs::symlink_metadata(path)
                && meta.file_type().is_symlink()
            {
                return Err(format!(
                    "refusing symlinked event ledger path {}",
                    path.display()
                ));
            }
            let c_path = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| "ledger path contains NUL byte".to_owned())?;
            let mut db: *mut sqlite3 = ptr::null_mut();
            let rc = unsafe {
                sqlite3_open_v2(
                    c_path.as_ptr(),
                    &mut db,
                    SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                    ptr::null(),
                )
            };
            if rc != SQLITE_OK || db.is_null() {
                let msg = if !db.is_null() {
                    let s = unsafe { CStr::from_ptr(sqlite3_errmsg(db)) }
                        .to_string_lossy()
                        .into_owned();
                    unsafe {
                        sqlite3_close(db);
                    }
                    s
                } else {
                    format!("sqlite3_open_v2 code {rc}")
                };
                return Err(format!("open local event ledger: {msg}"));
            }
            let is_on_disk = path.as_os_str() != ":memory:";
            if is_on_disk {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("chmod 0600 ledger {}: {e}", path.display()))?;
            }
            let ledger = Self { db, is_on_disk };
            ledger.exec_batch("PRAGMA busy_timeout=5000; PRAGMA cache_size=-2000;")?;
            if is_on_disk
                && ledger.query_pragma_i64("PRAGMA auto_vacuum;")? == 0
                && ledger.query_pragma_i64("SELECT COUNT(*) FROM sqlite_master;")? == 0
            {
                ledger.exec_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
            }
            ledger.exec_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 CREATE TABLE IF NOT EXISTS local_task_events (
                     event_id TEXT PRIMARY KEY,
                     device_id TEXT NOT NULL,
                     local_seq INTEGER NOT NULL UNIQUE,
                     cloud_cursor INTEGER,
                     task_id TEXT NOT NULL,
                     parent_session TEXT,
                     turn_id TEXT,
                     dispatch_id TEXT,
                     channel TEXT NOT NULL,
                     target TEXT NOT NULL,
                     prev_status TEXT NOT NULL,
                     status TEXT NOT NULL,
                     status_confidence TEXT NOT NULL,
                     payload_mode TEXT NOT NULL,
                     summary TEXT,
                     summary_sha256 TEXT,
                     encrypted_payload_b64 TEXT,
                     completed_at_ms INTEGER NOT NULL,
                     acked INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS ledger_meta (
                     key TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_local_task_events_seq
                     ON local_task_events (local_seq);
                 CREATE INDEX IF NOT EXISTS idx_local_task_events_unacked
                     ON local_task_events (acked, local_seq);",
            )?;
            ledger.exec_batch(
                "CREATE TABLE IF NOT EXISTS session_nodes (
                     session_id          TEXT PRIMARY KEY,
                     device_id           TEXT NOT NULL,
                     kernel              TEXT NOT NULL,
                     native_id           TEXT NOT NULL,
                     enrollment_mode     TEXT NOT NULL DEFAULT 'direct_enrolled',
                     provenance          TEXT NOT NULL DEFAULT 'managed',
                     workspace_path_hash TEXT,
                     workspace_label     TEXT,
                     agent_kind          TEXT,
                     title               TEXT,
                     lifecycle_state     TEXT NOT NULL,
                     exec_status         TEXT NOT NULL,
                     status_confidence   TEXT NOT NULL,
                     decision_gate_kind  TEXT,
                     compact_summary     TEXT,
                     created_at_ms       INTEGER NOT NULL,
                     updated_at_ms       INTEGER NOT NULL,
                     ended_at_ms         INTEGER,
                     UNIQUE (kernel, native_id)
                 );
                 CREATE TABLE IF NOT EXISTS session_edges (
                     edge_id           TEXT PRIMARY KEY,
                     from_node_id      TEXT NOT NULL,
                     from_node_kind    TEXT NOT NULL,
                     to_node_id        TEXT NOT NULL,
                     to_node_kind      TEXT NOT NULL,
                     edge_kind         TEXT NOT NULL,
                     metadata_json     TEXT,
                     created_at_ms     INTEGER NOT NULL,
                     last_active_at_ms INTEGER NOT NULL,
                     UNIQUE (from_node_id, to_node_id, edge_kind)
                 );
                 CREATE TABLE IF NOT EXISTS session_comms (
                     comm_id          TEXT PRIMARY KEY,
                     local_seq        INTEGER NOT NULL UNIQUE,
                     from_node_id     TEXT NOT NULL,
                     to_session_id    TEXT NOT NULL,
                     reply_to_comm_id TEXT,
                     delivery_status  TEXT NOT NULL,
                     excerpt_redacted TEXT,
                     payload_sha256   TEXT NOT NULL,
                     created_at_ms    INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS local_graph_events (
                     cursor  INTEGER PRIMARY KEY AUTOINCREMENT,
                     event   TEXT NOT NULL,
                     payload TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_session_nodes_state
                     ON session_nodes (lifecycle_state, exec_status, updated_at_ms DESC);
                 CREATE INDEX IF NOT EXISTS idx_session_edges_to
                     ON session_edges (to_node_id, edge_kind);
                 CREATE INDEX IF NOT EXISTS idx_session_edges_from
                     ON session_edges (from_node_id, edge_kind);
                 CREATE INDEX IF NOT EXISTS idx_session_comms_target
                     ON session_comms (to_session_id, local_seq DESC);",
            )?;
            ledger.ensure_session_graph_enrollment_column()?;
            let _ = ledger.exec_batch(
                "ALTER TABLE session_nodes ADD COLUMN provenance TEXT NOT NULL DEFAULT 'managed';",
            );
            ledger.write_meta_u64(
                META_SESSION_GRAPH_SCHEMA_VERSION,
                SESSION_GRAPH_SCHEMA_VERSION,
            )?;
            if is_on_disk {
                ledger.exec_batch("PRAGMA wal_autocheckpoint=250;")?;
            }
            let wal_mode = ledger.query_journal_mode()?;
            if wal_mode != "wal" && wal_mode != "memory" {
                return Err(format!("unexpected sqlite journal_mode: {wal_mode}"));
            }
            Ok(ledger)
        }

        fn query_journal_mode(&self) -> Result<String, String> {
            let stmt = self.prepare("PRAGMA journal_mode;")?;
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_ROW {
                return Err(format!("read journal_mode: {}", self.last_err()));
            }
            Ok(Self::col_str(&stmt, 0).to_ascii_lowercase())
        }

        fn query_pragma_i64(&self, sql: &str) -> Result<i64, String> {
            let stmt = self.prepare(sql)?;
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_ROW {
                return Err(format!("query '{sql}': {}", self.last_err()));
            }
            Ok(unsafe { sqlite3_column_int64(stmt.0, 0) })
        }

        pub fn storage_pragmas(&self) -> Result<(i64, i64, i64), String> {
            Ok((
                self.query_pragma_i64("PRAGMA auto_vacuum;")?,
                self.query_pragma_i64("PRAGMA cache_size;")?,
                self.query_pragma_i64("PRAGMA wal_autocheckpoint;")?,
            ))
        }

        fn exec_sql_rc(&self, sql: &str) -> Result<(), (c_int, String)> {
            let c_sql = CString::new(sql).map_err(|_| (1, "sql contains NUL".to_owned()))?;
            let mut errmsg: *mut c_char = ptr::null_mut();
            let rc = unsafe {
                sqlite3_exec(
                    self.db,
                    c_sql.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    &mut errmsg,
                )
            };
            if rc != SQLITE_OK {
                let msg = if !errmsg.is_null() {
                    let s = unsafe { CStr::from_ptr(errmsg) }
                        .to_string_lossy()
                        .into_owned();
                    unsafe {
                        sqlite3_free(errmsg.cast());
                    }
                    s
                } else {
                    self.last_err()
                };
                return Err((rc, msg));
            }
            Ok(())
        }

        fn read_meta_u64(&self, key: &str) -> Result<Option<u64>, String> {
            let stmt = self.prepare("SELECT value FROM ledger_meta WHERE key = ?1")?;
            Self::bind_text(&stmt, 1, key)?;
            match unsafe { sqlite3_step(stmt.0) } {
                SQLITE_ROW => Ok(Self::col_str(&stmt, 0).parse::<u64>().ok()),
                SQLITE_DONE => Ok(None),
                _ => Err(format!("read ledger_meta({key}): {}", self.last_err())),
            }
        }

        fn write_meta_u64(&self, key: &str, value: u64) -> Result<(), String> {
            let stmt = self.prepare(
                "INSERT INTO ledger_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            Self::bind_text(&stmt, 1, key)?;
            Self::bind_text(&stmt, 2, &value.to_string())?;
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_DONE {
                return Err(format!("write ledger_meta({key}): {}", self.last_err()));
            }
            Ok(())
        }

        fn exec_sql_rc_pragma_busy_check(&self, sql: &str) -> Result<bool, (c_int, String)> {
            let c_sql = CString::new(sql).map_err(|_| (1, "sql contains NUL".to_owned()))?;
            let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
            let rc = unsafe {
                sqlite3_prepare_v2(self.db, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
            };
            if rc != SQLITE_OK || stmt.is_null() {
                return Err((rc, self.last_err()));
            }
            let stmt = Stmt(stmt);
            let step_rc = unsafe { sqlite3_step(stmt.0) };
            match step_rc {
                SQLITE_ROW => Ok(unsafe { sqlite3_column_int64(stmt.0, 0) } != 0),
                SQLITE_DONE => Ok(false),
                _ => Err((step_rc, self.last_err())),
            }
        }

        /// Daily SQLite space & memory hygiene:
        /// - prune acked events older than `TASK_EVENT_RETENTION_MS` (preserving unacked events for replay)
        /// - one-time `PRAGMA auto_vacuum = INCREMENTAL; VACUUM;` on legacy `auto_vacuum = 0` DBs
        /// - `PRAGMA incremental_vacuum(512);` + `PRAGMA wal_checkpoint(TRUNCATE);` + `PRAGMA shrink_memory;`
        /// - `malloc_zone_pressure_relief` on macOS
        pub fn run_storage_maintenance(&mut self, now_ms: u64) -> Result<bool, String> {
            if let Some(last_ms) = self.read_meta_u64(META_LAST_STORAGE_MAINTENANCE_MS)?
                && now_ms.saturating_sub(last_ms) < STORAGE_MAINTENANCE_INTERVAL_MS
            {
                return Ok(false);
            }

            let cutoff_ms =
                now_ms.saturating_sub(mmmux_proto::orchestration::TASK_EVENT_RETENTION_MS);
            let del_stmt = self.prepare(
                "DELETE FROM local_task_events WHERE acked = 1 AND completed_at_ms < ?1",
            )?;
            unsafe { sqlite3_bind_int64(del_stmt.0, 1, cutoff_ms as i64) };
            let rc = unsafe { sqlite3_step(del_stmt.0) };
            if rc != SQLITE_DONE {
                return Err(format!("prune acked task events: {}", self.last_err()));
            }

            if self.is_on_disk {
                let auto_vacuum = self.query_pragma_i64("PRAGMA auto_vacuum;")?;
                let vacuum_res = if auto_vacuum == 0 {
                    self.exec_sql_rc("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
                } else if auto_vacuum == 2 {
                    self.exec_sql_rc("PRAGMA incremental_vacuum(512);")
                } else {
                    Ok(())
                };
                if let Err((code, msg)) = vacuum_res {
                    if code == SQLITE_BUSY || code == SQLITE_LOCKED {
                        return Ok(false);
                    }
                    return Err(format!("reclaim sqlite freelist: {msg}"));
                }
                match self.exec_sql_rc_pragma_busy_check("PRAGMA wal_checkpoint(TRUNCATE);") {
                    Ok(true) => return Ok(false),
                    Ok(false) => {}
                    Err((code, _msg)) if code == SQLITE_BUSY || code == SQLITE_LOCKED => {
                        return Ok(false);
                    }
                    Err((_, msg)) => return Err(format!("checkpoint WAL: {msg}")),
                }
            }
            self.exec_batch("PRAGMA shrink_memory;")?;
            self.write_meta_u64(META_LAST_STORAGE_MAINTENANCE_MS, now_ms)?;
            release_allocator_pressure();
            Ok(true)
        }

        pub fn checkpoint_wal_truncate(&self) {
            let _ = self.exec_sql_rc_pragma_busy_check("PRAGMA wal_checkpoint(TRUNCATE);");
        }

        fn last_err(&self) -> String {
            unsafe { CStr::from_ptr(sqlite3_errmsg(self.db)) }
                .to_string_lossy()
                .into_owned()
        }

        fn exec_batch(&self, sql: &str) -> Result<(), String> {
            let c_sql = CString::new(sql).map_err(|_| "sql contains NUL".to_owned())?;
            let mut errmsg: *mut c_char = ptr::null_mut();
            let rc = unsafe {
                sqlite3_exec(
                    self.db,
                    c_sql.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    &mut errmsg,
                )
            };
            if rc != SQLITE_OK {
                let msg = if !errmsg.is_null() {
                    let s = unsafe { CStr::from_ptr(errmsg) }
                        .to_string_lossy()
                        .into_owned();
                    unsafe {
                        sqlite3_free(errmsg.cast());
                    }
                    s
                } else {
                    self.last_err()
                };
                return Err(format!("sqlite exec: {msg}"));
            }
            Ok(())
        }

        fn prepare(&self, sql: &str) -> Result<Stmt, String> {
            let c_sql = CString::new(sql).map_err(|_| "sql contains NUL".to_owned())?;
            let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
            let rc = unsafe {
                sqlite3_prepare_v2(self.db, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
            };
            if rc != SQLITE_OK || stmt.is_null() {
                return Err(format!("sqlite prepare: {}", self.last_err()));
            }
            Ok(Stmt(stmt))
        }

        fn bind_text(stmt: &Stmt, idx: c_int, val: &str) -> Result<(), String> {
            let byte_len = c_int::try_from(val.len())
                .map_err(|_| "sqlite text exceeds i32::MAX".to_owned())?;
            let rc = unsafe {
                sqlite3_bind_text(stmt.0, idx, val.as_ptr().cast(), byte_len, SQLITE_TRANSIENT)
            };
            if rc != SQLITE_OK {
                return Err(format!("sqlite bind_text({idx}) failed: {rc}"));
            }
            Ok(())
        }

        fn bind_opt_text(stmt: &Stmt, idx: c_int, val: Option<&str>) -> Result<(), String> {
            match val {
                Some(s) => Self::bind_text(stmt, idx, s),
                None => {
                    let rc = unsafe { sqlite3_bind_null(stmt.0, idx) };
                    if rc != SQLITE_OK {
                        return Err(format!("sqlite bind_null({idx}) failed: {rc}"));
                    }
                    Ok(())
                }
            }
        }

        fn col_opt_str(stmt: &Stmt, col: c_int) -> Option<String> {
            let typ = unsafe { sqlite3_column_type(stmt.0, col) };
            if typ == SQLITE_NULL {
                return None;
            }
            let ptr = unsafe { sqlite3_column_text(stmt.0, col) };
            let len = unsafe { sqlite3_column_bytes(stmt.0, col) };
            if ptr.is_null() || len < 0 {
                return None;
            }
            let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            Some(String::from_utf8_lossy(slice).into_owned())
        }

        fn col_str(stmt: &Stmt, col: c_int) -> String {
            Self::col_opt_str(stmt, col).unwrap_or_default()
        }

        fn decode_row(stmt: &Stmt) -> TaskStatusEvent {
            let cloud_cursor_opt = if unsafe { sqlite3_column_type(stmt.0, 3) } == SQLITE_NULL {
                None
            } else {
                Some(unsafe { sqlite3_column_int64(stmt.0, 3) } as u64)
            };
            TaskStatusEvent {
                event_id: Self::col_str(stmt, 0),
                device_id: Self::col_str(stmt, 1),
                local_seq: unsafe { sqlite3_column_int64(stmt.0, 2) } as u64,
                cloud_cursor: cloud_cursor_opt,
                task_id: Self::col_str(stmt, 4),
                parent_session: Self::col_opt_str(stmt, 5),
                turn_id: Self::col_opt_str(stmt, 6),
                dispatch_id: Self::col_opt_str(stmt, 7),
                channel: match Self::col_str(stmt, 8).as_str() {
                    "herdr" => TaskChannelKind::Herdr,
                    "hc" => TaskChannelKind::Hc,
                    "rex" => TaskChannelKind::Rex,
                    "tmux" => TaskChannelKind::Tmux,
                    "exec" => TaskChannelKind::Exec,
                    "mm_native" => TaskChannelKind::MmNative,
                    _ => TaskChannelKind::DirectModelFuture,
                },
                target: Self::col_str(stmt, 9),
                prev_status: str_to_status(&Self::col_str(stmt, 10)),
                status: str_to_status(&Self::col_str(stmt, 11)),
                status_confidence: if Self::col_str(stmt, 12) == "exact" {
                    StatusConfidence::Exact
                } else {
                    StatusConfidence::Inferred
                },
                payload_mode: match Self::col_str(stmt, 13).as_str() {
                    "encrypted_envelope" => TaskEventPayloadMode::EncryptedEnvelope,
                    "compact_summary_redacted" => TaskEventPayloadMode::CompactSummaryRedacted,
                    _ => TaskEventPayloadMode::MetadataOnly,
                },
                summary: Self::col_opt_str(stmt, 14),
                summary_sha256: Self::col_opt_str(stmt, 15),
                encrypted_payload_b64: Self::col_opt_str(stmt, 16),
                completed_at_ms: unsafe { sqlite3_column_int64(stmt.0, 17) } as u64,
            }
        }

        /// Idempotently insert an event by `event_id` while failing loudly on `local_seq` collisions.
        pub fn append_event(&mut self, event: &TaskStatusEvent) -> Result<bool, String> {
            event.validate()?;
            let stmt = self.prepare(
                "INSERT INTO local_task_events (
                    event_id, device_id, local_seq, cloud_cursor, task_id, parent_session,
                    turn_id, dispatch_id, channel, target, prev_status, status,
                    status_confidence, payload_mode, summary, summary_sha256,
                    encrypted_payload_b64, completed_at_ms, acked
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, 0)
                 ON CONFLICT(event_id) DO NOTHING",
            )?;
            Self::bind_text(&stmt, 1, &event.event_id)?;
            Self::bind_text(&stmt, 2, &event.device_id)?;
            unsafe { sqlite3_bind_int64(stmt.0, 3, event.local_seq as i64) };
            match event.cloud_cursor {
                Some(c) => unsafe { sqlite3_bind_int64(stmt.0, 4, c as i64) },
                None => unsafe { sqlite3_bind_null(stmt.0, 4) },
            };
            Self::bind_text(&stmt, 5, &event.task_id)?;
            Self::bind_opt_text(&stmt, 6, event.parent_session.as_deref())?;
            Self::bind_opt_text(&stmt, 7, event.turn_id.as_deref())?;
            Self::bind_opt_text(&stmt, 8, event.dispatch_id.as_deref())?;
            Self::bind_text(&stmt, 9, event.channel.as_str())?;
            Self::bind_text(&stmt, 10, &event.target)?;
            Self::bind_text(&stmt, 11, event.prev_status.as_str())?;
            Self::bind_text(&stmt, 12, event.status.as_str())?;
            Self::bind_text(
                &stmt,
                13,
                match event.status_confidence {
                    StatusConfidence::Exact => "exact",
                    StatusConfidence::Inferred => "inferred",
                },
            )?;
            Self::bind_text(
                &stmt,
                14,
                match event.payload_mode {
                    TaskEventPayloadMode::MetadataOnly => "metadata_only",
                    TaskEventPayloadMode::EncryptedEnvelope => "encrypted_envelope",
                    TaskEventPayloadMode::CompactSummaryRedacted => "compact_summary_redacted",
                },
            )?;
            Self::bind_opt_text(&stmt, 15, event.summary.as_deref())?;
            Self::bind_opt_text(&stmt, 16, event.summary_sha256.as_deref())?;
            Self::bind_opt_text(&stmt, 17, event.encrypted_payload_b64.as_deref())?;
            unsafe { sqlite3_bind_int64(stmt.0, 18, event.completed_at_ms as i64) };

            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_DONE {
                return Err(format!("insert local_task_events: {}", self.last_err()));
            }
            let changes = self.changes_count()?;
            Ok(changes > 0)
        }

        fn changes_count(&self) -> Result<i64, String> {
            let stmt = self.prepare("SELECT changes()")?;
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_ROW {
                return Err(format!("select changes(): {}", self.last_err()));
            }
            Ok(unsafe { sqlite3_column_int64(stmt.0, 0) })
        }

        pub fn max_local_seq(&self) -> Result<u64, String> {
            let stmt = self.prepare("SELECT COALESCE(MAX(local_seq), 0) FROM local_task_events")?;
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_ROW {
                return Err(format!("max_local_seq: {}", self.last_err()));
            }
            Ok(unsafe { sqlite3_column_int64(stmt.0, 0) }.max(0) as u64)
        }

        /// Fetch unacked events in ascending `local_seq` order for `at-least-once` replay.
        pub fn unacked_events(&self, limit: usize) -> Result<Vec<TaskStatusEvent>, String> {
            let stmt = self.prepare(
                "SELECT event_id, device_id, local_seq, cloud_cursor, task_id, parent_session,
                        turn_id, dispatch_id, channel, target, prev_status, status,
                        status_confidence, payload_mode, summary, summary_sha256,
                        encrypted_payload_b64, completed_at_ms
                 FROM local_task_events
                 WHERE acked = 0
                 ORDER BY local_seq ASC
                 LIMIT ?1",
            )?;
            unsafe { sqlite3_bind_int64(stmt.0, 1, limit.clamp(1, 500) as i64) };
            let mut out = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => out.push(Self::decode_row(&stmt)),
                    SQLITE_DONE => break,
                    _ => return Err(format!("unacked_events step: {}", self.last_err())),
                }
            }
            Ok(out)
        }

        pub fn query_since(
            &self,
            since_seq: u64,
            limit: usize,
        ) -> Result<Vec<TaskStatusEvent>, String> {
            let stmt = self.prepare(
                "SELECT event_id, device_id, local_seq, cloud_cursor, task_id, parent_session,
                        turn_id, dispatch_id, channel, target, prev_status, status,
                        status_confidence, payload_mode, summary, summary_sha256,
                        encrypted_payload_b64, completed_at_ms
                 FROM local_task_events
                 WHERE local_seq > ?1
                 ORDER BY local_seq ASC
                 LIMIT ?2",
            )?;
            unsafe {
                sqlite3_bind_int64(stmt.0, 1, since_seq as i64);
                sqlite3_bind_int64(stmt.0, 2, limit.clamp(1, 500) as i64);
            }
            let mut out = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => out.push(Self::decode_row(&stmt)),
                    SQLITE_DONE => break,
                    _ => return Err(format!("query_since step: {}", self.last_err())),
                }
            }
            Ok(out)
        }

        pub fn ack_up_to(&mut self, max_local_seq: u64) -> Result<(), String> {
            let stmt = self.prepare(
                "UPDATE local_task_events SET acked = 1 WHERE local_seq <= ?1 AND acked = 0",
            )?;
            unsafe { sqlite3_bind_int64(stmt.0, 1, max_local_seq as i64) };
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_DONE {
                return Err(format!("ack_up_to: {}", self.last_err()));
            }
            Ok(())
        }

        fn ensure_session_graph_enrollment_column(&self) -> Result<(), String> {
            let stmt = self.prepare("PRAGMA table_info(session_nodes);")?;
            let mut has_col = false;
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => {
                        if Self::col_str(&stmt, 1) == "enrollment_mode" {
                            has_col = true;
                        }
                    }
                    SQLITE_DONE => break,
                    _ => return Err(format!("table_info session_nodes: {}", self.last_err())),
                }
            }
            if !has_col {
                self.exec_batch(
                    "ALTER TABLE session_nodes ADD COLUMN enrollment_mode TEXT NOT NULL DEFAULT 'direct_enrolled';",
                )?;
            }
            Ok(())
        }

        pub fn session_graph_schema_version(&self) -> Result<Option<u64>, String> {
            self.read_meta_u64(META_SESSION_GRAPH_SCHEMA_VERSION)
        }

        fn decode_session_node(stmt: &Stmt) -> SessionNodeRecord {
            let ended_at_ms = if unsafe { sqlite3_column_type(stmt.0, 17) } == SQLITE_NULL {
                None
            } else {
                Some(unsafe { sqlite3_column_int64(stmt.0, 17) } as u64)
            };
            let provenance = Self::col_str(stmt, 5);
            SessionNodeRecord {
                session_id: Self::col_str(stmt, 0),
                device_id: Self::col_str(stmt, 1),
                kernel: Self::col_str(stmt, 2),
                native_id: Self::col_str(stmt, 3),
                enrollment_mode: Self::col_str(stmt, 4),
                provenance: if provenance.is_empty() {
                    "managed".to_owned()
                } else {
                    provenance
                },
                workspace_path_hash: Self::col_opt_str(stmt, 6),
                workspace_label: Self::col_opt_str(stmt, 7),
                agent_kind: Self::col_opt_str(stmt, 8),
                title: Self::col_opt_str(stmt, 9),
                lifecycle_state: Self::col_str(stmt, 10),
                exec_status: Self::col_str(stmt, 11),
                status_confidence: Self::col_str(stmt, 12),
                decision_gate_kind: Self::col_opt_str(stmt, 13),
                compact_summary: Self::col_opt_str(stmt, 14),
                created_at_ms: unsafe { sqlite3_column_int64(stmt.0, 15) } as u64,
                updated_at_ms: unsafe { sqlite3_column_int64(stmt.0, 16) } as u64,
                ended_at_ms,
            }
        }

        fn decode_session_edge(stmt: &Stmt) -> SessionEdgeRecord {
            SessionEdgeRecord {
                edge_id: Self::col_str(stmt, 0),
                from_node_id: Self::col_str(stmt, 1),
                from_node_kind: SessionNodeKind::from_db_str(&Self::col_str(stmt, 2)),
                to_node_id: Self::col_str(stmt, 3),
                to_node_kind: SessionNodeKind::from_db_str(&Self::col_str(stmt, 4)),
                edge_kind: SessionEdgeKind::from_db_str(&Self::col_str(stmt, 5)),
                metadata_json: Self::col_opt_str(stmt, 6),
                created_at_ms: unsafe { sqlite3_column_int64(stmt.0, 7) } as u64,
                last_active_at_ms: unsafe { sqlite3_column_int64(stmt.0, 8) } as u64,
            }
        }

        fn decode_session_comm(stmt: &Stmt) -> SessionCommRecord {
            SessionCommRecord {
                comm_id: Self::col_str(stmt, 0),
                local_seq: unsafe { sqlite3_column_int64(stmt.0, 1) } as u64,
                from_node_id: Self::col_str(stmt, 2),
                to_session_id: Self::col_str(stmt, 3),
                reply_to_comm_id: Self::col_opt_str(stmt, 4),
                delivery_status: Self::col_str(stmt, 5),
                excerpt_redacted: Self::col_opt_str(stmt, 6),
                payload_sha256: Self::col_str(stmt, 7),
                created_at_ms: unsafe { sqlite3_column_int64(stmt.0, 8) } as u64,
            }
        }

        /// Upsert a session node in `session_nodes`. `compact_summary` is always redacted and capped to <= 280B.
        pub fn upsert_session_node(&mut self, node: &SessionNodeRecord) -> Result<(), String> {
            let safe_summary = sanitize_opt_summary(node.compact_summary.as_deref());
            let enrollment_mode = if node.enrollment_mode.trim().is_empty() {
                "direct_enrolled"
            } else {
                node.enrollment_mode.trim()
            };
            let provenance = match node.provenance.trim() {
                "discovered" => "discovered",
                _ => "managed",
            };
            let stmt = self.prepare(
                "INSERT INTO session_nodes (
                    session_id, device_id, kernel, native_id, enrollment_mode, provenance,
                    workspace_path_hash, workspace_label, agent_kind, title,
                    lifecycle_state, exec_status, status_confidence,
                    decision_gate_kind, compact_summary,
                    created_at_ms, updated_at_ms, ended_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(session_id) DO UPDATE SET
                    device_id = excluded.device_id,
                    kernel = excluded.kernel,
                    native_id = excluded.native_id,
                    enrollment_mode = excluded.enrollment_mode,
                    provenance = CASE
                        WHEN session_nodes.provenance = 'managed' THEN 'managed'
                        ELSE excluded.provenance
                    END,
                    workspace_path_hash = excluded.workspace_path_hash,
                    workspace_label = excluded.workspace_label,
                    agent_kind = COALESCE(excluded.agent_kind, session_nodes.agent_kind),
                    title = COALESCE(excluded.title, session_nodes.title),
                    lifecycle_state = excluded.lifecycle_state,
                    exec_status = excluded.exec_status,
                    status_confidence = excluded.status_confidence,
                    decision_gate_kind = excluded.decision_gate_kind,
                    compact_summary = excluded.compact_summary,
                    updated_at_ms = excluded.updated_at_ms,
                    ended_at_ms = excluded.ended_at_ms",
            )?;
            Self::bind_text(&stmt, 1, &node.session_id)?;
            Self::bind_text(&stmt, 2, &node.device_id)?;
            Self::bind_text(&stmt, 3, &node.kernel)?;
            Self::bind_text(&stmt, 4, &node.native_id)?;
            Self::bind_text(&stmt, 5, enrollment_mode)?;
            Self::bind_text(&stmt, 6, provenance)?;
            Self::bind_opt_text(&stmt, 7, node.workspace_path_hash.as_deref())?;
            Self::bind_opt_text(&stmt, 8, node.workspace_label.as_deref())?;
            Self::bind_opt_text(&stmt, 9, node.agent_kind.as_deref())?;
            Self::bind_opt_text(&stmt, 10, node.title.as_deref())?;
            Self::bind_text(&stmt, 11, &node.lifecycle_state)?;
            Self::bind_text(&stmt, 12, &node.exec_status)?;
            Self::bind_text(&stmt, 13, &node.status_confidence)?;
            Self::bind_opt_text(&stmt, 14, node.decision_gate_kind.as_deref())?;
            Self::bind_opt_text(&stmt, 15, safe_summary.as_deref())?;
            unsafe {
                sqlite3_bind_int64(stmt.0, 16, node.created_at_ms as i64);
                sqlite3_bind_int64(stmt.0, 17, node.updated_at_ms as i64);
                match node.ended_at_ms {
                    Some(ms) => sqlite3_bind_int64(stmt.0, 18, ms as i64),
                    None => sqlite3_bind_null(stmt.0, 18),
                };
            }
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_DONE {
                return Err(format!("upsert session_nodes: {}", self.last_err()));
            }
            Ok(())
        }

        pub fn get_session_node(
            &self,
            session_id: &str,
        ) -> Result<Option<SessionNodeRecord>, String> {
            let stmt = self.prepare(
                "SELECT session_id, device_id, kernel, native_id, enrollment_mode, provenance,
                        workspace_path_hash, workspace_label, agent_kind, title,
                        lifecycle_state, exec_status, status_confidence,
                        decision_gate_kind, compact_summary,
                        created_at_ms, updated_at_ms, ended_at_ms
                 FROM session_nodes WHERE session_id = ?1",
            )?;
            Self::bind_text(&stmt, 1, session_id)?;
            match unsafe { sqlite3_step(stmt.0) } {
                SQLITE_ROW => Ok(Some(Self::decode_session_node(&stmt))),
                SQLITE_DONE => Ok(None),
                _ => Err(format!("get_session_node: {}", self.last_err())),
            }
        }

        pub fn list_session_nodes(
            &self,
            kernel_filter: Option<&str>,
            state_filter: Option<&str>,
        ) -> Result<Vec<SessionNodeRecord>, String> {
            let stmt = self.prepare(
                "SELECT session_id, device_id, kernel, native_id, enrollment_mode, provenance,
                        workspace_path_hash, workspace_label, agent_kind, title,
                        lifecycle_state, exec_status, status_confidence,
                        decision_gate_kind, compact_summary,
                        created_at_ms, updated_at_ms, ended_at_ms
                 FROM session_nodes
                 WHERE (?1 IS NULL OR kernel = ?1)
                   AND (?2 IS NULL OR lifecycle_state = ?2 OR exec_status = ?2)
                 ORDER BY updated_at_ms DESC",
            )?;
            Self::bind_opt_text(&stmt, 1, kernel_filter)?;
            Self::bind_opt_text(&stmt, 2, state_filter)?;
            let mut out = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => out.push(Self::decode_session_node(&stmt)),
                    SQLITE_DONE => break,
                    _ => return Err(format!("list_session_nodes: {}", self.last_err())),
                }
            }
            Ok(out)
        }

        pub fn upsert_session_edge(&mut self, edge: &SessionEdgeRecord) -> Result<(), String> {
            let stmt = self.prepare(
                "INSERT INTO session_edges (
                    edge_id, from_node_id, from_node_kind, to_node_id, to_node_kind,
                    edge_kind, metadata_json, created_at_ms, last_active_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(from_node_id, to_node_id, edge_kind) DO UPDATE SET
                    metadata_json = excluded.metadata_json,
                    last_active_at_ms = excluded.last_active_at_ms",
            )?;
            Self::bind_text(&stmt, 1, &edge.edge_id)?;
            Self::bind_text(&stmt, 2, &edge.from_node_id)?;
            Self::bind_text(&stmt, 3, edge.from_node_kind.as_str())?;
            Self::bind_text(&stmt, 4, &edge.to_node_id)?;
            Self::bind_text(&stmt, 5, edge.to_node_kind.as_str())?;
            Self::bind_text(&stmt, 6, edge.edge_kind.as_str())?;
            Self::bind_opt_text(&stmt, 7, edge.metadata_json.as_deref())?;
            unsafe {
                sqlite3_bind_int64(stmt.0, 8, edge.created_at_ms as i64);
                sqlite3_bind_int64(stmt.0, 9, edge.last_active_at_ms as i64);
            }
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_DONE {
                return Err(format!("upsert session_edges: {}", self.last_err()));
            }
            Ok(())
        }

        pub fn list_session_edges(
            &self,
            node_id: Option<&str>,
            edge_kind: Option<SessionEdgeKind>,
        ) -> Result<Vec<SessionEdgeRecord>, String> {
            let stmt = self.prepare(
                "SELECT edge_id, from_node_id, from_node_kind, to_node_id, to_node_kind,
                        edge_kind, metadata_json, created_at_ms, last_active_at_ms
                 FROM session_edges
                 WHERE (?1 IS NULL OR from_node_id = ?1 OR to_node_id = ?1)
                   AND (?2 IS NULL OR edge_kind = ?2)
                 ORDER BY last_active_at_ms DESC",
            )?;
            Self::bind_opt_text(&stmt, 1, node_id)?;
            Self::bind_opt_text(&stmt, 2, edge_kind.map(SessionEdgeKind::as_str))?;
            let mut out = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => out.push(Self::decode_session_edge(&stmt)),
                    SQLITE_DONE => break,
                    _ => return Err(format!("list_session_edges: {}", self.last_err())),
                }
            }
            Ok(out)
        }

        pub fn append_graph_event(&mut self, event: &str, payload: &Value) -> Result<(), String> {
            let stmt =
                self.prepare("INSERT INTO local_graph_events (event, payload) VALUES (?1, ?2)")?;
            Self::bind_text(&stmt, 1, event)?;
            Self::bind_text(&stmt, 2, &payload.to_string())?;
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_DONE {
                return Err(format!("append graph event: {}", self.last_err()));
            }
            self.exec_batch(&format!(
                "DELETE FROM local_graph_events WHERE cursor <= last_insert_rowid() - {GRAPH_EVENT_RETENTION}"
            ))
        }

        pub fn graph_event_cursor(&self) -> Result<u64, String> {
            Ok(
                self.query_pragma_i64("SELECT COALESCE(MAX(cursor), 0) FROM local_graph_events")?
                    as u64,
            )
        }

        pub fn query_graph_events(
            &self,
            since: u64,
            limit: usize,
        ) -> Result<Vec<GraphPushEvent>, String> {
            let stmt = self.prepare(
                "SELECT cursor, event, payload FROM local_graph_events WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
            )?;
            unsafe {
                sqlite3_bind_int64(stmt.0, 1, since.min(i64::MAX as u64) as i64);
                sqlite3_bind_int64(stmt.0, 2, limit as i64);
            }
            let mut events = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => events.push(GraphPushEvent {
                        cursor: unsafe { sqlite3_column_int64(stmt.0, 0) } as u64,
                        event: Self::col_str(&stmt, 1),
                        payload: serde_json::from_str(&Self::col_str(&stmt, 2))
                            .map_err(|e| e.to_string())?,
                    }),
                    SQLITE_DONE => return Ok(events),
                    _ => return Err(format!("query graph events: {}", self.last_err())),
                }
            }
        }

        pub fn record_communication(
            &mut self,
            from: &str,
            to: &str,
            kernel: &str,
            char_len: usize,
            now: u64,
        ) -> Result<SessionEdgeRecord, String> {
            self.exec_batch("BEGIN IMMEDIATE")?;
            let result = self
                .record_communication_inner(from, to, kernel, char_len, now)
                .and_then(|edge| self.exec_batch("COMMIT").map(|()| edge));
            if result.is_err() {
                let _ = self.exec_batch("ROLLBACK");
            }
            result
        }

        /// Upsert a spawned session node and, if `parent_session_id` is provided,
        /// automatically create a `spawned_by` edge (`parent -> child`).
        pub fn record_spawned_session(
            &mut self,
            node: &SessionNodeRecord,
            parent_session_id: Option<&str>,
            now_ms: u64,
        ) -> Result<Option<SessionEdgeRecord>, String> {
            self.upsert_session_node(node)?;
            let Some(parent) = parent_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            let edge = SessionEdgeRecord {
                edge_id: generate_uuid_v7(now_ms),
                from_node_id: parent.to_owned(),
                from_node_kind: SessionNodeKind::Session,
                to_node_id: node.session_id.clone(),
                to_node_kind: SessionNodeKind::Session,
                edge_kind: SessionEdgeKind::SpawnedBy,
                metadata_json: None,
                created_at_ms: now_ms,
                last_active_at_ms: now_ms,
            };
            self.upsert_session_edge(&edge)?;
            Ok(Some(edge))
        }

        pub fn append_session_comm(&mut self, comm: &SessionCommRecord) -> Result<bool, String> {
            let safe_excerpt = sanitize_opt_summary(comm.excerpt_redacted.as_deref());
            let stmt = self.prepare(
                "INSERT INTO session_comms (
                    comm_id, local_seq, from_node_id, to_session_id, reply_to_comm_id,
                    delivery_status, excerpt_redacted, payload_sha256, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(comm_id) DO NOTHING",
            )?;
            Self::bind_text(&stmt, 1, &comm.comm_id)?;
            unsafe { sqlite3_bind_int64(stmt.0, 2, comm.local_seq as i64) };
            Self::bind_text(&stmt, 3, &comm.from_node_id)?;
            Self::bind_text(&stmt, 4, &comm.to_session_id)?;
            Self::bind_opt_text(&stmt, 5, comm.reply_to_comm_id.as_deref())?;
            Self::bind_text(&stmt, 6, &comm.delivery_status)?;
            Self::bind_opt_text(&stmt, 7, safe_excerpt.as_deref())?;
            Self::bind_text(&stmt, 8, &comm.payload_sha256)?;
            unsafe { sqlite3_bind_int64(stmt.0, 9, comm.created_at_ms as i64) };
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_DONE {
                return Err(format!("insert session_comms: {}", self.last_err()));
            }
            Ok(self.changes_count()? > 0)
        }

        pub fn query_session_comms_since(
            &self,
            since_seq: u64,
            limit: usize,
        ) -> Result<Vec<SessionCommRecord>, String> {
            let stmt = self.prepare(
                "SELECT comm_id, local_seq, from_node_id, to_session_id, reply_to_comm_id,
                        delivery_status, excerpt_redacted, payload_sha256, created_at_ms
                 FROM session_comms
                 WHERE local_seq > ?1
                 ORDER BY local_seq ASC
                 LIMIT ?2",
            )?;
            unsafe {
                sqlite3_bind_int64(stmt.0, 1, since_seq as i64);
                sqlite3_bind_int64(stmt.0, 2, limit.clamp(1, 500) as i64);
            }
            let mut out = Vec::new();
            loop {
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => out.push(Self::decode_session_comm(&stmt)),
                    SQLITE_DONE => break,
                    _ => return Err(format!("query_session_comms_since: {}", self.last_err())),
                }
            }
            Ok(out)
        }

        pub fn max_session_comm_seq(&self) -> Result<u64, String> {
            let stmt = self.prepare("SELECT COALESCE(MAX(local_seq), 0) FROM session_comms")?;
            if unsafe { sqlite3_step(stmt.0) } != SQLITE_ROW {
                return Err(format!("max_session_comm_seq: {}", self.last_err()));
            }
            Ok(unsafe { sqlite3_column_int64(stmt.0, 0) }.max(0) as u64)
        }

        pub fn graph_snapshot(&self) -> Result<SessionGraphSnapshot, String> {
            let cursor = self.max_local_seq()?.max(self.max_session_comm_seq()?);
            let mut nodes = self.list_session_nodes(None, None)?;
            for n in &mut nodes {
                if matches!(n.lifecycle_state.as_str(), "ended" | "destroyed")
                    && matches!(
                        n.exec_status.as_str(),
                        "working" | "running" | "active" | "blocked"
                    )
                {
                    n.exec_status = "done".to_owned();
                }
            }
            let edges = self.list_session_edges(None, None)?;
            Ok(SessionGraphSnapshot {
                cursor,
                nodes,
                edges,
            })
        }

        pub fn ack_event(&mut self, event_id: &str) -> Result<bool, String> {
            let stmt =
                self.prepare("UPDATE local_task_events SET acked = 1 WHERE event_id = ?1")?;
            Self::bind_text(&stmt, 1, event_id)?;
            let rc = unsafe { sqlite3_step(stmt.0) };
            if rc != SQLITE_DONE {
                return Err(format!("ack_event: {}", self.last_err()));
            }
            Ok(self.changes_count()? > 0)
        }
    }
}

#[cfg(any(not(unix), target_env = "musl"))]
mod sqlite_ffi {
    use super::*;
    use std::collections::BTreeSet;

    pub const STORAGE_MAINTENANCE_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

    pub struct SqliteEventLedger {
        events: Vec<(TaskStatusEvent, bool)>,
        seen: BTreeSet<String>,
        last_maintenance_ms: Option<u64>,
        nodes: std::collections::BTreeMap<String, SessionNodeRecord>,
        edges: Vec<SessionEdgeRecord>,
        comms: Vec<SessionCommRecord>,
        seen_comms: BTreeSet<String>,
        graph_events: std::collections::VecDeque<GraphPushEvent>,
    }

    impl SqliteEventLedger {
        pub fn open(_path: &Path) -> Result<Self, String> {
            Ok(Self {
                events: Vec::new(),
                seen: BTreeSet::new(),
                last_maintenance_ms: None,
                nodes: std::collections::BTreeMap::new(),
                edges: Vec::new(),
                comms: Vec::new(),
                seen_comms: BTreeSet::new(),
                graph_events: Default::default(),
            })
        }

        pub fn session_graph_schema_version(&self) -> Result<Option<u64>, String> {
            Ok(Some(SESSION_GRAPH_SCHEMA_VERSION))
        }

        pub fn upsert_session_node(&mut self, node: &SessionNodeRecord) -> Result<(), String> {
            let mut sanitized = node.clone();
            sanitized.compact_summary = sanitize_opt_summary(node.compact_summary.as_deref());
            if sanitized.enrollment_mode.trim().is_empty() {
                sanitized.enrollment_mode = "direct_enrolled".to_owned();
            }
            if sanitized.provenance.trim() != "discovered" {
                sanitized.provenance = "managed".to_owned();
            }
            if let Some(existing) = self.nodes.get(&sanitized.session_id)
                && existing.provenance == "managed"
            {
                sanitized.provenance = "managed".to_owned();
            }
            self.nodes.insert(sanitized.session_id.clone(), sanitized);
            Ok(())
        }

        pub fn get_session_node(
            &self,
            session_id: &str,
        ) -> Result<Option<SessionNodeRecord>, String> {
            Ok(self.nodes.get(session_id).cloned())
        }

        pub fn list_session_nodes(
            &self,
            kernel_filter: Option<&str>,
            state_filter: Option<&str>,
        ) -> Result<Vec<SessionNodeRecord>, String> {
            let mut out: Vec<SessionNodeRecord> = self
                .nodes
                .values()
                .filter(|n| kernel_filter.is_none_or(|k| n.kernel == k))
                .filter(|n| {
                    state_filter.is_none_or(|s| n.lifecycle_state == s || n.exec_status == s)
                })
                .cloned()
                .collect();
            out.sort_by_key(|b| std::cmp::Reverse(b.updated_at_ms));
            Ok(out)
        }

        pub fn upsert_session_edge(&mut self, edge: &SessionEdgeRecord) -> Result<(), String> {
            if let Some(existing) = self.edges.iter_mut().find(|e| {
                e.from_node_id == edge.from_node_id
                    && e.to_node_id == edge.to_node_id
                    && e.edge_kind == edge.edge_kind
            }) {
                existing.metadata_json = edge.metadata_json.clone();
                existing.last_active_at_ms = edge.last_active_at_ms;
            } else {
                self.edges.push(edge.clone());
            }
            Ok(())
        }

        pub fn list_session_edges(
            &self,
            node_id: Option<&str>,
            edge_kind: Option<SessionEdgeKind>,
        ) -> Result<Vec<SessionEdgeRecord>, String> {
            let mut out: Vec<SessionEdgeRecord> = self
                .edges
                .iter()
                .filter(|e| node_id.is_none_or(|id| e.from_node_id == id || e.to_node_id == id))
                .filter(|e| edge_kind.is_none_or(|k| e.edge_kind == k))
                .cloned()
                .collect();
            out.sort_by_key(|b| std::cmp::Reverse(b.last_active_at_ms));
            Ok(out)
        }

        pub fn append_graph_event(&mut self, event: &str, payload: &Value) -> Result<(), String> {
            push_graph_event(&mut self.graph_events, event, payload.clone());
            Ok(())
        }

        pub fn graph_event_cursor(&self) -> Result<u64, String> {
            Ok(self.graph_events.back().map_or(0, |ev| ev.cursor))
        }

        pub fn query_graph_events(
            &self,
            since: u64,
            limit: usize,
        ) -> Result<Vec<GraphPushEvent>, String> {
            Ok(self
                .graph_events
                .iter()
                .filter(|ev| ev.cursor > since)
                .take(limit)
                .cloned()
                .collect())
        }

        pub fn record_communication(
            &mut self,
            from: &str,
            to: &str,
            kernel: &str,
            char_len: usize,
            now: u64,
        ) -> Result<SessionEdgeRecord, String> {
            self.record_communication_inner(from, to, kernel, char_len, now)
        }

        pub fn record_spawned_session(
            &mut self,
            node: &SessionNodeRecord,
            parent_session_id: Option<&str>,
            now_ms: u64,
        ) -> Result<Option<SessionEdgeRecord>, String> {
            self.upsert_session_node(node)?;
            let Some(parent) = parent_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            let edge = SessionEdgeRecord {
                edge_id: generate_uuid_v7(now_ms),
                from_node_id: parent.to_owned(),
                from_node_kind: SessionNodeKind::Session,
                to_node_id: node.session_id.clone(),
                to_node_kind: SessionNodeKind::Session,
                edge_kind: SessionEdgeKind::SpawnedBy,
                metadata_json: None,
                created_at_ms: now_ms,
                last_active_at_ms: now_ms,
            };
            self.upsert_session_edge(&edge)?;
            Ok(Some(edge))
        }

        pub fn append_session_comm(&mut self, comm: &SessionCommRecord) -> Result<bool, String> {
            if !self.seen_comms.insert(comm.comm_id.clone()) {
                return Ok(false);
            }
            let mut sanitized = comm.clone();
            sanitized.excerpt_redacted = sanitize_opt_summary(comm.excerpt_redacted.as_deref());
            self.comms.push(sanitized);
            self.comms.sort_by_key(|c| c.local_seq);
            Ok(true)
        }

        pub fn query_session_comms_since(
            &self,
            since_seq: u64,
            limit: usize,
        ) -> Result<Vec<SessionCommRecord>, String> {
            Ok(self
                .comms
                .iter()
                .filter(|c| c.local_seq > since_seq)
                .take(limit.clamp(1, 500))
                .cloned()
                .collect())
        }

        pub fn max_session_comm_seq(&self) -> Result<u64, String> {
            Ok(self.comms.iter().map(|c| c.local_seq).max().unwrap_or(0))
        }

        pub fn graph_snapshot(&self) -> Result<SessionGraphSnapshot, String> {
            let cursor = self.max_local_seq()?.max(self.max_session_comm_seq()?);
            let mut nodes = self.list_session_nodes(None, None)?;
            for n in &mut nodes {
                if matches!(n.lifecycle_state.as_str(), "ended" | "destroyed")
                    && matches!(
                        n.exec_status.as_str(),
                        "working" | "running" | "active" | "blocked"
                    )
                {
                    n.exec_status = "done".to_owned();
                }
            }
            let edges = self.list_session_edges(None, None)?;
            Ok(SessionGraphSnapshot {
                cursor,
                nodes,
                edges,
            })
        }

        pub fn storage_pragmas(&self) -> Result<(i64, i64, i64), String> {
            Ok((2, -2000, 250))
        }

        pub fn run_storage_maintenance(&mut self, now_ms: u64) -> Result<bool, String> {
            if let Some(last) = self.last_maintenance_ms
                && now_ms.saturating_sub(last) < STORAGE_MAINTENANCE_INTERVAL_MS
            {
                return Ok(false);
            }
            let cutoff = now_ms.saturating_sub(mmmux_proto::orchestration::TASK_EVENT_RETENTION_MS);
            self.events
                .retain(|(ev, acked)| !*acked || ev.completed_at_ms >= cutoff);
            self.seen = self
                .events
                .iter()
                .map(|(ev, _)| ev.event_id.clone())
                .collect();
            self.last_maintenance_ms = Some(now_ms);
            Ok(true)
        }

        pub fn checkpoint_wal_truncate(&self) {}

        pub fn append_event(&mut self, event: &TaskStatusEvent) -> Result<bool, String> {
            event.validate()?;
            if !self.seen.insert(event.event_id.clone()) {
                return Ok(false);
            }
            self.events.push((event.clone(), false));
            Ok(true)
        }

        pub fn max_local_seq(&self) -> Result<u64, String> {
            Ok(self
                .events
                .iter()
                .map(|(e, _)| e.local_seq)
                .max()
                .unwrap_or(0))
        }

        pub fn unacked_events(&self, limit: usize) -> Result<Vec<TaskStatusEvent>, String> {
            Ok(self
                .events
                .iter()
                .filter(|(_, acked)| !*acked)
                .map(|(e, _)| e.clone())
                .take(limit.clamp(1, 500))
                .collect())
        }

        pub fn query_since(
            &self,
            since_seq: u64,
            limit: usize,
        ) -> Result<Vec<TaskStatusEvent>, String> {
            Ok(self
                .events
                .iter()
                .filter(|(e, _)| e.local_seq > since_seq)
                .map(|(e, _)| e.clone())
                .take(limit.clamp(1, 500))
                .collect())
        }

        pub fn ack_up_to(&mut self, max_local_seq: u64) -> Result<(), String> {
            for (ev, acked) in &mut self.events {
                if ev.local_seq <= max_local_seq {
                    *acked = true;
                }
            }
            Ok(())
        }

        pub fn ack_event(&mut self, event_id: &str) -> Result<bool, String> {
            let mut changed = false;
            for (ev, acked) in &mut self.events {
                if ev.event_id == event_id && !*acked {
                    *acked = true;
                    changed = true;
                }
            }
            Ok(changed)
        }
    }
}

#[cfg(all(unix, not(target_env = "musl")))]
fn str_to_status(s: &str) -> TaskExecutionStatus {
    match s {
        "working" => TaskExecutionStatus::Working,
        "done" => TaskExecutionStatus::Done,
        "blocked" => TaskExecutionStatus::Blocked,
        "failed" => TaskExecutionStatus::Failed,
        _ => TaskExecutionStatus::Idle,
    }
}

#[cfg(target_os = "macos")]
fn release_allocator_pressure() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: passing NULL relieves pressure across all default macOS malloc zones.
    unsafe {
        let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(all(unix, not(target_env = "musl"), not(target_os = "macos")))]
fn release_allocator_pressure() {}

pub use sqlite_ffi::SqliteEventLedger;

impl SqliteEventLedger {
    fn record_communication_inner(
        &mut self,
        from: &str,
        to: &str,
        kernel: &str,
        char_len: usize,
        now: u64,
    ) -> Result<SessionEdgeRecord, String> {
        let existing =
            self.list_session_edges(Some(to), Some(SessionEdgeKind::CommunicatesWith))?;
        let prior = existing
            .iter()
            .find(|edge| edge.from_node_id == from && edge.to_node_id == to);
        let edge = communication_edge(from, to, char_len, now, prior);
        self.upsert_session_edge(&edge)?;
        self.append_graph_event("communicates_with", &communication_payload(&edge, kernel))?;
        Ok(edge)
    }
}

pub(crate) fn push_graph_event(
    queue: &mut std::collections::VecDeque<GraphPushEvent>,
    event: &str,
    payload: Value,
) {
    let cursor = queue.back().map_or(1, |ev| ev.cursor + 1);
    if queue.len() >= GRAPH_EVENT_RETENTION {
        queue.pop_front();
    }
    queue.push_back(GraphPushEvent {
        cursor,
        event: event.to_owned(),
        payload,
    });
}
