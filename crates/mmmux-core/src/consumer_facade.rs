//! Dual Tool Profile detection and Consumer 6-Tool deterministic facade.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

/// Adaptive tool surface exposed to an MCP client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolProfile {
    Consumer6,
    Pro18,
}

/// Detect whether the connecting client should receive `Consumer6` or `Pro18`.
pub fn detect_tool_profile(client_name: Option<&str>, query_profile: Option<&str>) -> ToolProfile {
    if query_profile.is_some_and(|p| p.trim().eq_ignore_ascii_case("pro")) {
        return ToolProfile::Pro18;
    }
    let name = client_name.unwrap_or("").trim().to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "claude-code" | "cursor" | "windsurf" | "zed" | "codex-cli"
    ) {
        ToolProfile::Pro18
    } else {
        ToolProfile::Consumer6
    }
}

/// JSON Schema definition for one Consumer 6-Tool entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub read_only: bool,
    pub description: &'static str,
    pub input_schema: Value,
}

/// Return all 6 Consumer Profile MCP tool definitions.
pub fn consumer_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "list_computers",
            read_only: true,
            description: "List online/offline computers, link latency, and authorized folders.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "browse_files",
            read_only: true,
            description: "Browse folders or search keywords across an authorized directory.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string" },
                    "folder_or_path": { "type": "string" },
                    "search_query": { "type": "string" },
                    "include_git_summary": { "type": "boolean" }
                },
                "required": ["folder_or_path"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "read_files",
            read_only: true,
            description: "Read up to 10 text or image files with automatic context budgeting.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 10 },
                    "line_range": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 }
                },
                "required": ["paths"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "write_file",
            read_only: false,
            description: "Create, overwrite, or safely replace exact text in a file.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string" },
                    "path": { "type": "string" },
                    "mode": { "type": "string", "enum": ["create", "overwrite", "replace_text"] },
                    "content": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "mode"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "run_command",
            read_only: false,
            description: "Run a command or script; short runs return immediately, long runs promote to background.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string" },
                    "cwd": { "type": "string" },
                    "command": { "type": "string" },
                    "continue_run_id": { "type": "string" },
                    "stop_run_id": { "type": "string" }
                },
                "required": ["cwd"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "dispatch_agent",
            read_only: false,
            description: "Dispatch a task to a local Coding Agent and inspect or collect results.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "computer": { "type": "string" },
                    "action": { "type": "string", "enum": ["start", "status", "reply", "stop"] },
                    "agent": { "type": "string", "enum": ["auto", "claude", "codex", "agy", "pi"] },
                    "workspace_path": { "type": "string" },
                    "instruction": { "type": "string" },
                    "task_id": { "type": "string" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
    ]
}

/// Write mode supported by `write_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFileMode<'a> {
    Create {
        content: &'a str,
    },
    Overwrite {
        content: &'a str,
    },
    ReplaceText {
        old_text: &'a str,
        new_text: &'a str,
    },
}

/// Atomically apply `write_file` in the same directory using temp file +
/// `sync_all` + `rename`.
pub fn apply_write_file(target: &Path, mode: WriteFileMode<'_>) -> Result<(), String> {
    let next_content = match mode {
        WriteFileMode::Create { content } => {
            if target.exists() {
                return Err(format!("target already exists: {}", target.display()));
            }
            content.to_owned()
        }
        WriteFileMode::Overwrite { content } => content.to_owned(),
        WriteFileMode::ReplaceText { old_text, new_text } => {
            if old_text.is_empty() {
                return Err("replace_text requires non-empty old_text".to_owned());
            }
            let existing = fs::read_to_string(target)
                .map_err(|e| format!("read {}: {e}", target.display()))?;
            let match_lines: Vec<usize> = existing
                .match_indices(old_text)
                .map(|(byte_idx, _)| {
                    existing[..byte_idx].bytes().filter(|&b| b == b'\n').count() + 1
                })
                .collect();
            match match_lines.len() {
                0 => {
                    return Err(format!(
                        "replace_text found 0 matches for old_text in {}",
                        target.display()
                    ));
                }
                1 => existing.replacen(old_text, new_text, 1),
                n => {
                    let lines_str = match_lines
                        .iter()
                        .map(usize::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(format!(
                        "replace_text matched {n} occurrences at lines [{lines_str}] in {}; provide more surrounding context",
                        target.display()
                    ));
                }
            }
        }
    };

    let parent = target
        .parent()
        .ok_or_else(|| format!("target has no parent directory: {}", target.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;

    let tmp_name = format!(
        ".{}.mmmux.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|e| format!("open temp file {}: {e}", tmp_path.display()))?;
        f.write_all(next_content.as_bytes())
            .map_err(|e| format!("write temp file: {e}"))?;
        f.sync_all().map_err(|e| format!("sync temp file: {e}"))?;
    }
    fs::rename(&tmp_path, target).map_err(|e| format!("atomic rename: {e}"))?;
    Ok(())
}

/// Default synchronous budget (`12s`) before promoting `run_command` to background.
pub const DEFAULT_SYNC_COMMAND_BUDGET: Duration = Duration::from_secs(12);

/// Outcome of `execute_adaptive_command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdaptiveCommandOutcome {
    SyncCompleted {
        exit_code: i32,
        output: String,
    },
    PromotedToBackground {
        continue_run_id: String,
        tail_preview: String,
    },
}

/// Execute an async command future within `sync_budget`, promoting cleanly to
/// background WITHOUT cancelling or killing the in-flight task if `sync_budget` elapses.
pub async fn execute_adaptive_command<F>(
    run_id: String,
    sync_budget: Duration,
    fut: F,
    tail_preview_on_promote: String,
) -> (
    AdaptiveCommandOutcome,
    Option<tokio::task::JoinHandle<(i32, String)>>,
)
where
    F: Future<Output = (i32, String)> + Send + 'static,
{
    let mut handle = tokio::spawn(fut);
    let sleep = tokio::time::sleep(sync_budget);
    tokio::pin!(sleep);

    tokio::select! {
        res = &mut handle => {
            let (exit_code, output) = res.unwrap_or((-1, "command task panicked".to_owned()));
            (AdaptiveCommandOutcome::SyncCompleted { exit_code, output }, None)
        }
        _ = &mut sleep => {
            (
                AdaptiveCommandOutcome::PromotedToBackground {
                    continue_run_id: run_id,
                    tail_preview: tail_preview_on_promote,
                },
                Some(handle),
            )
        }
    }
}
