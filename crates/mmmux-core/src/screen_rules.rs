//! Dual-track terminal status perception engine.
//!
//! Precedence pipeline:
//! 1. **Track A (Native)**: exact OSC 7501 semantic status sequences
//!    (`KernelStatusConfidence::Native`).
//! 2. **Track B (Heuristic)**: declarative TOML screen manifests for
//!    `codex`, `agy`, `claude`, `opencode`, `pi`, and `shell`, with user
//!    overrides loaded from `~/.config/mmmux/screen-rules.toml`
//!    (`KernelStatusConfidence::Heuristic`).
//! 3. **Track C (Quiescence Debounce)**: prevents premature `working -> idle`
//!    flicker before `quiescence_ms` (default `DEFAULT_TMUX_QUIESCENCE_MS` =
//!    15s), then settles stale `working` panes to `done`.

use crate::channel_adapter::DEFAULT_TMUX_QUIESCENCE_MS;
use crate::secret_redactor::{redact_and_truncate_summary, strip_ansi_sequences};
use crate::session_kernel::{KernelStatusConfidence, parse_osc7501_events};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Default user override manifest filename under `~/.config/mmmux/`.
pub const DEFAULT_SCREEN_RULES_FILENAME: &str = "screen-rules.toml";

/// Built-in declarative TOML manifests for the 6 supported Agent/Shell classes.
pub const BUILTIN_SCREEN_RULES_TOML: &str = r##"
[[rules]]
agent = "codex"
enabled = true
quiescence_ms = 15000
working = ["thinking", "working", "running", "esc to interrupt", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
blocked = ["approve", "allow", "yes, proceed", "select an option", "confirm", "permission required"]
done = ["task complete", "completed", "finished"]
idle = ["›", "codex>"]

[[rules]]
agent = "agy"
enabled = true
quiescence_ms = 15000
working = ["thinking", "working", "running tool", "executing", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
blocked = ["approval required", "approve", "allow once", "always allow", "confirm"]
done = ["completed", "done", "finished"]
idle = ["agy>", "> "]

[[rules]]
agent = "claude"
enabled = true
quiescence_ms = 15000
working = ["thinking", "working", "esc to interrupt", "running", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
blocked = ["do you want to", "yes, allow", "trust this folder", "allow", "approve"]
done = ["done", "completed"]
idle = ["❯", "claude>"]

[[rules]]
agent = "opencode"
enabled = true
quiescence_ms = 15000
working = ["thinking", "generating", "running", "working", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
blocked = ["permission required", "allow", "approve", "confirm"]
done = ["completed", "finished"]
idle = ["opencode>", "> "]

[[rules]]
agent = "pi"
enabled = true
quiescence_ms = 15000
working = ["working", "thinking", "streaming", "running", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
blocked = ["approve", "allow", "confirm", "permission"]
done = ["completed", "done", "finished"]
idle = ["pi>", "> "]

[[rules]]
agent = "shell"
enabled = true
quiescence_ms = 15000
working = ["compiling", "building", "installing", "downloading"]
blocked = ["[y/n]", "(y/n)", "password:", "passphrase", "continue?"]
done = ["exited with status 0", "done"]
idle = ["$ ", "% ", "# ", "❯ ", "zsh", "bash"]
"##;

/// Declarative screen pattern manifest for a single agent or shell class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentScreenRule {
    pub agent: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_quiescence_ms")]
    pub quiescence_ms: u64,
    #[serde(default)]
    pub working: Vec<String>,
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub done: Vec<String>,
    #[serde(default)]
    pub idle: Vec<String>,
}

const fn default_enabled() -> bool {
    true
}

const fn default_quiescence_ms() -> u64 {
    DEFAULT_TMUX_QUIESCENCE_MS
}

impl AgentScreenRule {
    fn new_default(agent: String) -> Self {
        Self {
            agent,
            enabled: true,
            quiescence_ms: DEFAULT_TMUX_QUIESCENCE_MS,
            working: Vec::new(),
            blocked: Vec::new(),
            done: Vec::new(),
            idle: Vec::new(),
        }
    }
}

/// Ordered collection of screen pattern manifests with override merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenRuleSet {
    rules: Vec<AgentScreenRule>,
}

impl Default for ScreenRuleSet {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ScreenRuleSet {
    /// Parse and return the 6 built-in manifests.
    pub fn builtin() -> Self {
        Self::from_toml(BUILTIN_SCREEN_RULES_TOML).unwrap_or_else(|_| Self { rules: Vec::new() })
    }

    /// Zero-dependency parser for declarative `[[rules]]` TOML manifests.
    ///
    /// Supports `#` line comments, `[[rules]]` table arrays, `agent = "..."`,
    /// `enabled = true|false`, `quiescence_ms = <u64>`, and single- or
    /// multi-line string arrays `working|blocked|done|idle = ["...", ...]`.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let mut rules: Vec<AgentScreenRule> = Vec::new();
        let mut current: Option<AgentScreenRule> = None;
        let mut pending_array: Option<(String, String)> = None;

        for (idx, raw_line) in raw.lines().enumerate() {
            let line_no = idx + 1;
            let stripped = strip_toml_comment(raw_line);
            let trimmed = stripped.trim();

            if let Some((key, mut buf)) = pending_array.take() {
                buf.push('\n');
                buf.push_str(trimmed);
                if trimmed.contains(']') {
                    let values = parse_toml_string_array(&buf)
                        .map_err(|e| format!("line {line_no}: {e}"))?;
                    let rule = current
                        .as_mut()
                        .ok_or_else(|| format!("line {line_no}: key '{key}' outside [[rules]]"))?;
                    assign_rule_array(rule, &key, values)
                        .map_err(|e| format!("line {line_no}: {e}"))?;
                } else {
                    pending_array = Some((key, buf));
                }
                continue;
            }

            if trimmed.is_empty() {
                continue;
            }

            if trimmed == "[[rules]]" {
                if let Some(rule) = current.take() {
                    if rule.agent.trim().is_empty() {
                        return Err(format!("line {line_no}: previous [[rules]] missing agent"));
                    }
                    rules.push(rule);
                }
                current = Some(AgentScreenRule::new_default(String::new()));
                continue;
            }

            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                return Err(format!(
                    "line {line_no}: unsupported TOML table '{trimmed}'"
                ));
            }

            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(format!("line {line_no}: expected key = value"));
            };
            let key = raw_key.trim();
            let val = raw_val.trim();

            let rule = current
                .as_mut()
                .ok_or_else(|| format!("line {line_no}: key '{key}' outside [[rules]]"))?;

            match key {
                "agent" => {
                    rule.agent = parse_toml_string(val)
                        .map_err(|e| format!("line {line_no}: {e}"))?
                        .trim()
                        .to_ascii_lowercase();
                }
                "enabled" => {
                    rule.enabled = match val {
                        "true" => true,
                        "false" => false,
                        _ => return Err(format!("line {line_no}: invalid boolean '{val}'")),
                    };
                }
                "quiescence_ms" => {
                    let clean_num = val.replace('_', "");
                    rule.quiescence_ms = clean_num
                        .parse::<u64>()
                        .map_err(|_| format!("line {line_no}: invalid quiescence_ms '{val}'"))?;
                }
                "working" | "blocked" | "done" | "idle" => {
                    if !val.starts_with('[') {
                        return Err(format!(
                            "line {line_no}: '{key}' must be an array of strings"
                        ));
                    }
                    if val.contains(']') {
                        let values = parse_toml_string_array(val)
                            .map_err(|e| format!("line {line_no}: {e}"))?;
                        assign_rule_array(rule, key, values)
                            .map_err(|e| format!("line {line_no}: {e}"))?;
                    } else {
                        pending_array = Some((key.to_owned(), val.to_owned()));
                    }
                }
                other => {
                    return Err(format!("line {line_no}: unknown rule key '{other}'"));
                }
            }
        }

        if let Some((key, _)) = pending_array {
            return Err(format!("unterminated array for key '{key}'"));
        }
        if let Some(rule) = current.take() {
            if rule.agent.trim().is_empty() {
                return Err("trailing [[rules]] block missing agent".to_owned());
            }
            rules.push(rule);
        }

        Ok(Self { rules })
    }

    /// Merge override rules by case-insensitive `agent` name; appends custom agents.
    pub fn merge_override(&mut self, overrides: ScreenRuleSet) {
        for next in overrides.rules {
            let needle = next.agent.trim().to_ascii_lowercase();
            if needle.is_empty() {
                continue;
            }
            if let Some(existing) = self
                .rules
                .iter_mut()
                .find(|r| r.agent.eq_ignore_ascii_case(&needle))
            {
                *existing = next;
            } else {
                self.rules.push(next);
            }
        }
    }

    /// Load built-in rules and merge `<config_dir>/screen-rules.toml` when present.
    pub fn load_with_user_override(config_dir: &Path) -> Self {
        let mut set = Self::builtin();
        let override_path = config_dir.join(DEFAULT_SCREEN_RULES_FILENAME);
        if let Ok(raw) = std::fs::read_to_string(&override_path)
            && let Ok(parsed) = Self::from_toml(&raw)
        {
            set.merge_override(parsed);
        }
        set
    }

    /// Load built-in rules and merge `~/.config/mmmux/screen-rules.toml` when present.
    pub fn load_default() -> Self {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let dir = Path::new(&home).join(".config").join("mmmux");
            return Self::load_with_user_override(&dir);
        }
        Self::builtin()
    }

    pub fn rules(&self) -> &[AgentScreenRule] {
        &self.rules
    }

    pub fn rule_for(&self, agent_kind: Option<&str>) -> Option<&AgentScreenRule> {
        let needle = agent_kind?.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.rules
            .iter()
            .find(|r| r.agent.eq_ignore_ascii_case(&needle))
    }
}

/// Inputs for a single dual-track status evaluation pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenEvaluationInput<'a> {
    pub pane_key: &'a str,
    pub agent_kind: Option<&'a str>,
    pub raw_screen: &'a str,
    pub now_ms: u64,
    pub fallback_status: &'a str,
}

/// Outcome of the dual-track status pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenEvaluationResult {
    pub status: String,
    pub confidence: KernelStatusConfidence,
    pub compact_summary: Option<String>,
    pub matched_rule: Option<String>,
    pub quiescence_elapsed_ms: u64,
}

#[derive(Debug, Clone)]
struct PaneTrackState {
    last_output_hash: u64,
    last_change_ms: u64,
    last_status: String,
    last_confidence: KernelStatusConfidence,
    last_summary: Option<String>,
}

/// Per-pane output-hash and quiescence state used for 15s debounce.
#[derive(Debug, Default)]
pub struct QuiescenceTracker {
    panes: BTreeMap<String, PaneTrackState>,
}

impl QuiescenceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remove_pane(&mut self, pane_key: &str) {
        self.panes.remove(pane_key);
    }

    pub fn last_status(&self, pane_key: &str) -> Option<&str> {
        self.panes.get(pane_key).map(|s| s.last_status.as_str())
    }

    pub fn last_confidence(&self, pane_key: &str) -> Option<KernelStatusConfidence> {
        self.panes.get(pane_key).map(|s| s.last_confidence)
    }
}

/// Evaluate pane status using OSC 7501 -> TOML screen rules -> 15s quiescence debounce.
pub fn evaluate_dual_track_status(
    rules: &ScreenRuleSet,
    tracker: &mut QuiescenceTracker,
    input: ScreenEvaluationInput<'_>,
) -> ScreenEvaluationResult {
    // Track A: exact OSC 7501 sequences always win with Native confidence.
    let osc_events = parse_osc7501_events(input.raw_screen);
    if let Some(latest) = osc_events.last() {
        let stripped = strip_ansi_sequences(input.raw_screen);
        let tail_hash = fnv1a_hash(normalized_tail_text(&stripped).as_bytes());
        let summary = latest.summary.clone();
        tracker.panes.insert(
            input.pane_key.to_owned(),
            PaneTrackState {
                last_output_hash: tail_hash,
                last_change_ms: input.now_ms,
                last_status: latest.status.clone(),
                last_confidence: KernelStatusConfidence::Native,
                last_summary: summary.clone(),
            },
        );
        return ScreenEvaluationResult {
            status: latest.status.clone(),
            confidence: KernelStatusConfidence::Native,
            compact_summary: summary,
            matched_rule: Some("osc7501".to_owned()),
            quiescence_elapsed_ms: 0,
        };
    }

    // Track B: declarative TOML screen manifests on ANSI-stripped tail lines.
    let stripped = strip_ansi_sequences(input.raw_screen);
    let non_empty_lines: Vec<&str> = stripped
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let tail_start = non_empty_lines.len().saturating_sub(16);
    let tail_lines = &non_empty_lines[tail_start..];
    let tail_hash = fnv1a_hash(tail_lines.join("\n").as_bytes());

    let (output_changed, prev_state) = match tracker.panes.get(input.pane_key) {
        Some(prev) => (prev.last_output_hash != tail_hash, Some(prev.clone())),
        None => (true, None),
    };
    let effective_change_ms = if output_changed {
        input.now_ms
    } else {
        prev_state
            .as_ref()
            .map(|p| p.last_change_ms)
            .unwrap_or(input.now_ms)
    };
    let quiescence_elapsed_ms = input.now_ms.saturating_sub(effective_change_ms);

    let active_rule_quiescence = rules
        .rule_for(input.agent_kind)
        .filter(|r| r.enabled)
        .or_else(|| rules.rule_for(Some("shell")).filter(|r| r.enabled))
        .map(|r| r.quiescence_ms)
        .unwrap_or(DEFAULT_TMUX_QUIESCENCE_MS);

    let matched = match_screen_rules(rules, input.agent_kind, tail_lines);
    let prev_was_working = prev_state
        .as_ref()
        .is_some_and(|p| p.last_status == "working");

    // Track C: 15s quiescence debounce for panes previously observed working.
    let (status, compact_summary, matched_rule) = match matched {
        Some((st, rule_name, line)) if st == "blocked" || st == "done" => {
            (st.to_owned(), redact_line(line), Some(rule_name.to_owned()))
        }
        Some(("working", rule_name, line)) => {
            if prev_was_working
                && !output_changed
                && quiescence_elapsed_ms >= active_rule_quiescence
            {
                (
                    "done".to_owned(),
                    redact_line(line),
                    Some("quiescence_debounce".to_owned()),
                )
            } else {
                (
                    "working".to_owned(),
                    redact_line(line),
                    Some(rule_name.to_owned()),
                )
            }
        }
        Some((_idle, rule_name, line)) => {
            if prev_was_working {
                if quiescence_elapsed_ms < active_rule_quiescence {
                    (
                        "working".to_owned(),
                        prev_state.as_ref().and_then(|p| p.last_summary.clone()),
                        Some("quiescence_hold".to_owned()),
                    )
                } else {
                    (
                        "done".to_owned(),
                        redact_line(line),
                        Some("quiescence_debounce".to_owned()),
                    )
                }
            } else {
                (
                    "idle".to_owned(),
                    redact_line(line),
                    Some(rule_name.to_owned()),
                )
            }
        }
        None => {
            if prev_was_working {
                if quiescence_elapsed_ms < active_rule_quiescence {
                    (
                        "working".to_owned(),
                        prev_state.as_ref().and_then(|p| p.last_summary.clone()),
                        Some("quiescence_hold".to_owned()),
                    )
                } else {
                    (
                        "done".to_owned(),
                        tail_lines.last().copied().and_then(redact_line),
                        Some("quiescence_debounce".to_owned()),
                    )
                }
            } else {
                let fallback = if input.fallback_status.trim().is_empty() {
                    "idle"
                } else {
                    input.fallback_status.trim()
                };
                (
                    fallback.to_owned(),
                    tail_lines.last().copied().and_then(redact_line),
                    None,
                )
            }
        }
    };

    tracker.panes.insert(
        input.pane_key.to_owned(),
        PaneTrackState {
            last_output_hash: tail_hash,
            last_change_ms: effective_change_ms,
            last_status: status.clone(),
            last_confidence: KernelStatusConfidence::Heuristic,
            last_summary: compact_summary.clone(),
        },
    );

    ScreenEvaluationResult {
        status,
        confidence: KernelStatusConfidence::Heuristic,
        compact_summary,
        matched_rule,
        quiescence_elapsed_ms,
    }
}

fn match_screen_rules<'a>(
    rules: &'a ScreenRuleSet,
    agent_kind: Option<&str>,
    tail_lines: &[&'a str],
) -> Option<(&'static str, String, &'a str)> {
    if tail_lines.is_empty() {
        return None;
    }
    let idle_start = tail_lines.len().saturating_sub(2);
    let idle_lines = &tail_lines[idle_start..];

    if let Some(kind) = agent_kind.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(rule) = rules.rule_for(Some(kind)) {
            if !rule.enabled {
                return None;
            }
            return match_single_rule(rule, tail_lines, idle_lines);
        }
        if let Some(shell) = rules.rule_for(Some("shell")).filter(|r| r.enabled) {
            return match_single_rule(shell, tail_lines, idle_lines);
        }
        return None;
    }

    // No explicit agent hint: prioritize enabled non-shell rules for active signals
    // before falling back to shell patterns and idle prompt matching.
    let mut non_shell_rules = rules
        .rules
        .iter()
        .filter(|r| r.enabled && !r.agent.eq_ignore_ascii_case("shell"));
    for rule in non_shell_rules.by_ref() {
        if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.blocked) {
            return Some(("blocked", format!("{}:blocked", rule.agent), hit));
        }
    }
    for rule in rules
        .rules
        .iter()
        .filter(|r| r.enabled && !r.agent.eq_ignore_ascii_case("shell"))
    {
        if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.working) {
            return Some(("working", format!("{}:working", rule.agent), hit));
        }
    }
    for rule in rules
        .rules
        .iter()
        .filter(|r| r.enabled && !r.agent.eq_ignore_ascii_case("shell"))
    {
        if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.done) {
            return Some(("done", format!("{}:done", rule.agent), hit));
        }
    }
    if let Some(shell) = rules.rule_for(Some("shell")).filter(|r| r.enabled)
        && let Some(hit) = match_single_rule(shell, tail_lines, idle_lines)
    {
        return Some(hit);
    }
    for rule in rules
        .rules
        .iter()
        .filter(|r| r.enabled && !r.agent.eq_ignore_ascii_case("shell"))
    {
        if let Some(hit) = match_patterns_in_lines(idle_lines, &rule.idle) {
            return Some(("idle", format!("{}:idle", rule.agent), hit));
        }
    }
    None
}

fn match_single_rule<'a>(
    rule: &AgentScreenRule,
    tail_lines: &[&'a str],
    idle_lines: &[&'a str],
) -> Option<(&'static str, String, &'a str)> {
    // Priority: blocked -> working -> done -> idle.
    if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.blocked) {
        return Some(("blocked", format!("{}:blocked", rule.agent), hit));
    }
    if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.working) {
        return Some(("working", format!("{}:working", rule.agent), hit));
    }
    if let Some(hit) = match_patterns_in_lines(tail_lines, &rule.done) {
        return Some(("done", format!("{}:done", rule.agent), hit));
    }
    if let Some(hit) = match_patterns_in_lines(idle_lines, &rule.idle) {
        return Some(("idle", format!("{}:idle", rule.agent), hit));
    }
    None
}

fn match_patterns_in_lines<'a>(lines: &[&'a str], patterns: &[String]) -> Option<&'a str> {
    if patterns.is_empty() {
        return None;
    }
    for &line in lines.iter().rev() {
        let lower_line = line.to_ascii_lowercase();
        for pat in patterns {
            if pat.is_empty() {
                continue;
            }
            let pat_lower = pat.to_ascii_lowercase();
            let trimmed_pat = pat_lower.trim();
            if lower_line.contains(&pat_lower)
                || (!trimmed_pat.is_empty() && line.trim_end().eq_ignore_ascii_case(trimmed_pat))
            {
                return Some(line);
            }
        }
    }
    None
}

fn redact_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let red = redact_and_truncate_summary(trimmed).0;
    (!red.is_empty()).then_some(red)
}

fn normalized_tail_text(stripped: &str) -> String {
    let lines: Vec<&str> = stripped
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(16);
    lines[start..].join("\n")
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn assign_rule_array(
    rule: &mut AgentScreenRule,
    key: &str,
    values: Vec<String>,
) -> Result<(), String> {
    match key {
        "working" => rule.working = values,
        "blocked" => rule.blocked = values,
        "done" => rule.done = values,
        "idle" => rule.idle = values,
        _ => return Err(format!("unknown array key '{key}'")),
    }
    Ok(())
}

fn strip_toml_comment(line: &str) -> String {
    let mut in_quote = false;
    let mut escaped = false;
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        if in_quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else if ch == '"' {
            in_quote = true;
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_toml_string(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('"') || !trimmed.ends_with('"') || trimmed.len() < 2 {
        return Err(format!("expected double-quoted string, got '{trimmed}'"));
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    unescape_toml_string(inner)
}

fn unescape_toml_string(inner: &str) -> Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => return Err(format!("unsupported escape '\\{other}'")),
                None => return Err("trailing backslash in string".to_owned()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return Err("expected '[' at start of array".to_owned());
    };
    let Some(inner) = rest.strip_suffix(']') else {
        return Err("expected ']' at end of array".to_owned());
    };
    let mut values = Vec::new();
    let mut chars = inner.chars().peekable();
    loop {
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == ',' {
                chars.next();
            } else {
                break;
            }
        }
        let Some(&next) = chars.peek() else {
            break;
        };
        if next != '"' {
            return Err(format!("expected '\"' in array, got '{next}'"));
        }
        chars.next();
        let mut buf = String::new();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == '\\' {
                let esc = chars
                    .next()
                    .ok_or_else(|| "unterminated escape in array string".to_owned())?;
                buf.push('\\');
                buf.push(esc);
            } else if c == '"' {
                closed = true;
                break;
            } else {
                buf.push(c);
            }
        }
        if !closed {
            return Err("unterminated string inside array".to_owned());
        }
        values.push(unescape_toml_string(&buf)?);
    }
    Ok(values)
}
