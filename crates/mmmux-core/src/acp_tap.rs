//! Read-only ACP (Agent Client Protocol) NDJSON Protocol Tap.
//!
//! Strictly respects `contracts/mmmux-v2-shared-contract.json`'s
//! `non_goals: ["agent_harness"]`: this module performs zero-intrusion,
//! read-only event ingestion, mapping subagent turn/status notifications into
//! `SessionGraph` (`session_nodes` + `spawned_by` edges) and
//! `SqliteEventLedger` without hosting or mutating an agent harness.

use crate::event_ledger::{SessionNodeRecord, SqliteEventLedger, generate_uuid_v7};
use crate::secret_redactor::redact_and_truncate_summary;
use mmmux_proto::orchestration::{
    StatusConfidence, TaskChannelKind, TaskEventPayloadMode, TaskExecutionStatus, TaskStatusEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Normalized read-only ACP event extracted from a single NDJSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpTapEvent {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub event_type: String,
    pub status: TaskExecutionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Parse one read-only ACP NDJSON line into a normalized [`AcpTapEvent`].
/// Returns `Ok(None)` for non-status or blank lines so callers can stream safely.
pub fn parse_acp_ndjson_line(line: &str) -> Result<Option<AcpTapEvent>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|e| format!("invalid ACP JSON: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Ok(None);
    };

    let event_type = obj
        .get("type")
        .or_else(|| obj.get("method"))
        .or_else(|| obj.get("event"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if event_type.is_empty() {
        return Ok(None);
    }

    let params = obj.get("params").and_then(Value::as_object).unwrap_or(obj);
    let Some(session_id) = params
        .get("session_id")
        .or_else(|| params.get("sessionId"))
        .or_else(|| obj.get("session_id"))
        .or_else(|| obj.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };

    let parent_session_id = params
        .get("parent_session_id")
        .or_else(|| params.get("parentSessionId"))
        .or_else(|| obj.get("parent_session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let agent_kind = params
        .get("agent_kind")
        .or_else(|| params.get("agent"))
        .or_else(|| obj.get("agent_kind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let turn_id = params
        .get("turn_id")
        .or_else(|| params.get("turnId"))
        .or_else(|| obj.get("turn_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let explicit_status = params
        .get("status")
        .or_else(|| params.get("state"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());

    let status = match explicit_status.as_deref() {
        Some("working" | "running" | "in_progress" | "active") => TaskExecutionStatus::Working,
        Some("blocked" | "needs_input" | "waiting_approval" | "waiting_permission") => {
            TaskExecutionStatus::Blocked
        }
        Some("done" | "completed" | "finished" | "settled") => TaskExecutionStatus::Done,
        Some("failed" | "error" | "errored") => TaskExecutionStatus::Failed,
        Some("idle" | "ready") => TaskExecutionStatus::Idle,
        _ => match event_type.to_ascii_lowercase().as_str() {
            "turn_started" | "turn/start" | "session/prompt" | "subagent_spawned" | "tool_call" => {
                TaskExecutionStatus::Working
            }
            "turn_blocked" | "permission/request" | "decision_gate" => TaskExecutionStatus::Blocked,
            "turn_completed" | "turn/complete" | "turn/end" => TaskExecutionStatus::Done,
            "turn_failed" | "turn/error" | "error" => TaskExecutionStatus::Failed,
            "status_update" | "session/update" => TaskExecutionStatus::Idle,
            _ => return Ok(None),
        },
    };

    let raw_summary = params
        .get("summary")
        .or_else(|| params.get("message"))
        .or_else(|| params.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let summary = raw_summary
        .map(|s| redact_and_truncate_summary(s).0)
        .filter(|s| !s.is_empty());

    Ok(Some(AcpTapEvent {
        session_id: session_id.to_owned(),
        parent_session_id,
        agent_kind,
        turn_id,
        event_type: event_type.to_owned(),
        status,
        summary,
    }))
}

/// Ingest a single read-only ACP NDJSON line into `SessionGraph` (`session_nodes` +
/// `spawned_by` edge) and `SqliteEventLedger` (`local_task_events`).
pub fn ingest_acp_ndjson_line(
    ledger: &mut SqliteEventLedger,
    device_id: &str,
    line: &str,
    local_seq: u64,
    now_ms: u64,
) -> Result<Option<AcpTapEvent>, String> {
    let Some(ev) = parse_acp_ndjson_line(line)? else {
        return Ok(None);
    };

    let (kernel, native_id) = ev
        .session_id
        .split_once(':')
        .map(|(k, n)| (k.to_owned(), n.to_owned()))
        .unwrap_or_else(|| ("acp_tap".to_owned(), ev.session_id.clone()));
    let exec_status = match ev.status {
        TaskExecutionStatus::Working => "working",
        TaskExecutionStatus::Blocked => "blocked",
        TaskExecutionStatus::Done => "done",
        TaskExecutionStatus::Failed => "failed",
        TaskExecutionStatus::Idle => "idle",
    };
    let lifecycle_state = match ev.status {
        TaskExecutionStatus::Blocked => "blocked",
        TaskExecutionStatus::Failed => "ended",
        _ => "active",
    };

    let node = SessionNodeRecord {
        session_id: ev.session_id.clone(),
        device_id: device_id.to_owned(),
        kernel,
        native_id,
        enrollment_mode: "direct_enrolled".to_owned(),
        provenance: "discovered".to_owned(),
        workspace_path_hash: None,
        workspace_label: None,
        agent_kind: ev.agent_kind.clone(),
        title: ev.summary.clone(),
        lifecycle_state: lifecycle_state.to_owned(),
        exec_status: exec_status.to_owned(),
        status_confidence: "native".to_owned(),
        decision_gate_kind: (ev.status == TaskExecutionStatus::Blocked)
            .then(|| "acp_permission".to_owned()),
        compact_summary: ev.summary.clone(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        ended_at_ms: matches!(
            ev.status,
            TaskExecutionStatus::Done | TaskExecutionStatus::Failed
        )
        .then_some(now_ms),
    };
    ledger.record_spawned_session(&node, ev.parent_session_id.as_deref(), now_ms)?;

    let task_ev = TaskStatusEvent {
        event_id: generate_uuid_v7(now_ms),
        local_seq,
        cloud_cursor: None,
        device_id: device_id.to_owned(),
        channel: TaskChannelKind::Hc,
        target: ev.session_id.clone(),
        task_id: ev.session_id.clone(),
        parent_session: ev.parent_session_id.clone(),
        turn_id: ev.turn_id.clone(),
        dispatch_id: None,
        prev_status: TaskExecutionStatus::Idle,
        status: ev.status,
        status_confidence: StatusConfidence::Exact,
        payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
        summary: ev.summary.clone(),
        summary_sha256: None,
        encrypted_payload_b64: None,
        completed_at_ms: now_ms,
    };
    let _ = ledger.append_event(&task_ev)?;
    Ok(Some(ev))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_ledger::SessionEdgeKind;
    use std::path::Path;

    #[test]
    fn acp_ndjson_tap_ingests_subagent_tree_and_redacts_secrets() {
        let mut ledger = SqliteEventLedger::open(Path::new(":memory:")).unwrap();
        let line1 = r#"{"type":"subagent_spawned","session_id":"hc:t901","parent_session_id":"hc:t2m2","agent_kind":"claude","turn_id":"turn_1","summary":"fix auth token=sk-live1234567890abcdef"}"#;
        let ev1 = ingest_acp_ndjson_line(&mut ledger, "dev_acp", line1, 1, 1_700_000_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(ev1.status, TaskExecutionStatus::Working);
        assert_eq!(ev1.parent_session_id.as_deref(), Some("hc:t2m2"));
        assert!(
            !ev1.summary
                .as_deref()
                .unwrap_or("")
                .contains("sk-live1234567890abcdef")
        );

        let line2 = r#"{"type":"turn_completed","session_id":"hc:t901","turn_id":"turn_1","summary":"all tests green"}"#;
        let ev2 = ingest_acp_ndjson_line(&mut ledger, "dev_acp", line2, 2, 1_700_000_001_000)
            .unwrap()
            .unwrap();
        assert_eq!(ev2.status, TaskExecutionStatus::Done);

        let node = ledger.get_session_node("hc:t901").unwrap().unwrap();
        assert_eq!(node.exec_status, "done");
        assert_eq!(node.provenance, "discovered");
        let edges = ledger
            .list_session_edges(Some("hc:t901"), Some(SessionEdgeKind::SpawnedBy))
            .unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from_node_id, "hc:t2m2");
        assert_eq!(edges[0].to_node_id, "hc:t901");

        let events = ledger.query_since(0, 10).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].status, TaskExecutionStatus::Done);
    }
}
