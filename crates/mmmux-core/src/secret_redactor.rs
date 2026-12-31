//! Local Secret Redactor & Compact Summary Truncator (`<= 280` UTF-8 bytes)
//! for opt-in External AI compact summary mode.

use mmmux_proto::orchestration::MAX_EXTERNAL_AI_SUMMARY_BYTES;
use sha2::{Digest, Sha256};

/// Strip ANSI CSI/OSC escape sequences from terminal text.
pub fn strip_ansi_sequences(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=' | '/' | '+')
}

fn redact_prefixed_tokens(input: &str) -> String {
    const PREFIXES: &[&str] = &[
        "sk-", "sk_live_", "sk_test_", "whsec_", "ghp_", "gho_", "ghu_", "ghs_", "xoxb-", "xoxp-",
        "AIza", "AKIA", "ASIA", "mmx_pat_", "mm_pat_",
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let mut earliest: Option<(usize, &str)> = None;
        for &pfx in PREFIXES {
            if let Some(pos) = rest.find(pfx) {
                match earliest {
                    None => earliest = Some((pos, pfx)),
                    Some((best_pos, _)) if pos < best_pos => earliest = Some((pos, pfx)),
                    _ => {}
                }
            }
        }
        let Some((pos, pfx)) = earliest else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let mut tok_len = pfx.len();
        for ch in after[pfx.len()..].chars() {
            if !is_token_char(ch) {
                break;
            }
            tok_len += ch.len_utf8();
        }
        if tok_len >= pfx.len() + 6 {
            out.push_str("[REDACTED]");
            rest = &after[tok_len..];
        } else {
            out.push_str(pfx);
            rest = &after[pfx.len()..];
        }
    }
    out
}

fn is_sensitive_key(key: &str) -> bool {
    let k = key
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .to_ascii_lowercase();
    k.contains("secret")
        || k.contains("token")
        || k.contains("password")
        || k.contains("passwd")
        || k.contains("api_key")
        || k.contains("apikey")
        || k.contains("private_key")
        || k.contains("authorization")
}

fn redact_url_query_params(word: &str) -> String {
    let Some(q_idx) = word.find('?') else {
        return word.to_owned();
    };
    let (base, query) = word.split_at(q_idx + 1);
    let mut parts = Vec::new();
    for pair in query.split('&') {
        if let Some((k, _v)) = pair.split_once('=')
            && is_sensitive_key(k)
        {
            parts.push(format!("{k}=[REDACTED]"));
        } else {
            parts.push(pair.to_owned());
        }
    }
    format!("{base}{}", parts.join("&"))
}

fn redact_key_value_secrets(input: &str) -> String {
    let mut words: Vec<String> = input.split_whitespace().map(str::to_owned).collect();
    let mut i = 0usize;
    while i < words.len() {
        let lower = words[i].to_ascii_lowercase();
        if (lower == "bearer" || lower == "basic") && i + 1 < words.len() {
            words[i + 1] = "[REDACTED]".to_owned();
            i += 2;
            continue;
        }
        // Handle `password = value` or `"token": "value"` spaced patterns
        if (is_sensitive_key(&words[i]) || lower.ends_with(':')) && i + 1 < words.len() {
            let trimmed_cur = words[i].trim_end_matches(':');
            if words[i + 1] == "=" && i + 2 < words.len() && is_sensitive_key(&words[i]) {
                words[i + 2] = "[REDACTED]".to_owned();
                i += 3;
                continue;
            }
            if words[i].ends_with(':') && is_sensitive_key(trimmed_cur) {
                let next_lower = words[i + 1].to_ascii_lowercase();
                if (next_lower == "bearer" || next_lower == "basic") && i + 2 < words.len() {
                    words[i + 2] = "[REDACTED]".to_owned();
                    i += 3;
                } else {
                    words[i + 1] = "[REDACTED]".to_owned();
                    i += 2;
                }
                continue;
            }
        }
        if let Some(eq_idx) = words[i].find('=') {
            let key = &words[i][..eq_idx];
            let val = &words[i][eq_idx + 1..];
            if !val.is_empty() && is_sensitive_key(key) {
                words[i] = format!("{key}=[REDACTED]");
            }
        }
        if let Some(scheme_end) = words[i].find("://") {
            let after_scheme = &words[i][scheme_end + 3..];
            if let Some(at_idx) = after_scheme.find('@') {
                let host_part = &after_scheme[at_idx + 1..];
                words[i] = format!("{}://[REDACTED]@{host_part}", &words[i][..scheme_end]);
            }
            words[i] = redact_url_query_params(&words[i]);
        }
        i += 1;
    }
    words.join(" ")
}

fn redact_pem_blocks(input: &str) -> String {
    if !input.contains("BEGIN") || !input.contains("PRIVATE KEY") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        if let Some(end_rel) = rest[start..].find("-----END ") {
            let after_end = &rest[start + end_rel..];
            if let Some(end_dash) = after_end[9..].find("-----") {
                out.push_str("[REDACTED_PRIVATE_KEY]");
                rest = &after_end[9 + end_dash + 5..];
                continue;
            }
        }
        out.push_str("[REDACTED_PRIVATE_KEY]");
        return out;
    }
    out.push_str(rest);
    out
}

/// Truncate UTF-8 string cleanly at character boundaries so `out.len() <= max_bytes`.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    if max_bytes <= 3 {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_owned();
    }
    let budget = max_bytes - 3;
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

fn redact_single_line_preserving_indent(line: &str) -> String {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return String::new();
    }
    let indent_len = line.len() - trimmed.len();
    let indent = &line[..indent_len];
    let no_tok = redact_prefixed_tokens(trimmed);
    let no_kv = redact_key_value_secrets(&no_tok);
    format!("{indent}{no_kv}")
}

/// Strip ANSI escape sequences, redact secrets (PEM blocks, prefixed tokens,
/// key-value secrets, URL credentials/query secrets) while preserving newline
/// structure, keep up to `max_lines` trailing lines, and cap total UTF-8 bytes
/// at `max_bytes`.
pub fn redact_terminal_tail(raw: &str, max_lines: usize, max_bytes: usize) -> String {
    if max_lines == 0 || max_bytes == 0 {
        return String::new();
    }
    let no_ansi = strip_ansi_sequences(raw);
    let normalized = no_ansi.replace("\r\n", "\n").replace('\r', "\n");
    let no_pem = redact_pem_blocks(&normalized);
    let mut lines: Vec<&str> = no_pem.split('\n').collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let limit = max_lines.clamp(1, 200);
    let start = lines.len().saturating_sub(limit);
    let redacted_lines: Vec<String> = lines[start..]
        .iter()
        .map(|l| redact_single_line_preserving_indent(l))
        .collect();
    let joined = redacted_lines.join("\n");
    if joined.len() <= max_bytes {
        return joined;
    }
    if max_bytes <= 4 {
        let mut start_idx = joined.len().saturating_sub(max_bytes);
        while start_idx < joined.len() && !joined.is_char_boundary(start_idx) {
            start_idx += 1;
        }
        return joined[start_idx..].to_owned();
    }
    let budget = max_bytes - 4;
    let mut start_idx = joined.len().saturating_sub(budget);
    while start_idx < joined.len() && !joined.is_char_boundary(start_idx) {
        start_idx += 1;
    }
    if let Some(nl_rel) = joined[start_idx..].find('\n') {
        let after_nl = start_idx + nl_rel + 1;
        if after_nl < joined.len() {
            start_idx = after_nl;
        }
    }
    format!("...\n{}", &joined[start_idx..])
}

fn is_tui_footer_chrome(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("› ask codex")
        || lower.starts_with("> ask codex")
        || lower.starts_with("← for agents")
        || lower.starts_with("? for shortcuts")
        || lower.contains("? for shortcuts")
        || lower.contains("f2 to view")
        || lower.contains("routing group ")
        || lower.contains("bypass permissions")
        || lower.contains("esc to interrupt")
        || lower.starts_with("⎿ tip:")
        || lower.starts_with("└ tip:")
        || lower.starts_with("tip:")
        || lower.contains("context left")
        || (lower.contains(" · ")
            && (lower.starts_with("gpt-")
                || lower.starts_with("claude ")
                || lower.starts_with("gemini ")
                || lower.starts_with("grok ")))
}

/// Extract up to the last 3 meaningful (alphanumeric-containing) lines from
/// raw terminal output, strip ANSI sequences, filter Coding Agent TUI footer
/// chrome, redact secrets, and truncate to `<= MAX_EXTERNAL_AI_SUMMARY_BYTES` (280 bytes).
pub fn extract_meaningful_tail_snippet(raw: &str) -> Option<String> {
    let no_ansi = strip_ansi_sequences(raw);
    let normalized = no_ansi.replace("\r\n", "\n").replace('\r', "\n");
    let no_pem = redact_pem_blocks(&normalized);
    let meaningful: Vec<&str> = no_pem
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.chars().any(|c| c.is_alphanumeric()))
        .collect();
    if meaningful.is_empty() {
        return None;
    }
    let filtered: Vec<&str> = meaningful
        .iter()
        .copied()
        .filter(|line| !is_tui_footer_chrome(line))
        .collect();
    let pool = if filtered.is_empty() {
        &meaningful
    } else {
        &filtered
    };
    let start = pool.len().saturating_sub(3);
    let joined = pool[start..].join(" | ");
    let (redacted, _) = redact_and_truncate_summary(&joined);
    if redacted.trim().is_empty() {
        None
    } else {
        Some(redacted)
    }
}

/// Redact secrets, strip ANSI escape sequences, collapse whitespace, and enforce
/// `<= MAX_EXTERNAL_AI_SUMMARY_BYTES` (280 bytes). Returns `(redacted, sha256_hex)`.
pub fn redact_and_truncate_summary(raw: &str) -> (String, String) {
    let no_ansi = strip_ansi_sequences(raw);
    let no_pem = redact_pem_blocks(&no_ansi);
    let no_tok = redact_prefixed_tokens(&no_pem);
    let no_kv = redact_key_value_secrets(&no_tok);
    let truncated = truncate_utf8_bytes(&no_kv, MAX_EXTERNAL_AI_SUMMARY_BYTES);
    let digest = Sha256::digest(truncated.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    (truncated, hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_terminal_tail_strips_ansi_redacts_secrets_and_preserves_newlines() {
        let raw = concat!(
            "\x1b[32mstep 1 ok\x1b[0m\r\n",
            "  export OPENAI_KEY=sk-1234567890abcdefghijklmnop\n",
            "  gh token: ghp_CanarySecret1234567890abcdef\n",
            "password=hunter2\n",
            "-----BEGIN PRIVATE KEY-----\nMIIEvgIBADAN\n-----END PRIVATE KEY-----\n",
            "final status: ready\n\n"
        );
        let out = redact_terminal_tail(raw, 5, 4096);
        assert!(!out.contains('\x1b'));
        assert!(!out.contains("sk-1234567890"));
        assert!(!out.contains("ghp_CanarySecret1234567890abcdef"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("MIIEvgIBADAN"));
        assert!(out.contains("final status: ready"));
        assert!(out.contains('\n'));
        assert!(out.contains("  export OPENAI_KEY=[REDACTED]"));
        assert!(out.lines().count() <= 5);
    }

    #[test]
    fn redact_terminal_tail_enforces_utf8_byte_cap_from_tail() {
        let raw = "第一行中文输出\n第二行中文输出\n第三行中文输出\n最后一行 OK";
        let out = redact_terminal_tail(raw, 10, 32);
        assert!(out.len() <= 32, "len={} out={out:?}", out.len());
        assert!(out.contains("OK"));
    }

    #[test]
    fn extract_meaningful_tail_snippet_skips_separators_and_redacts() {
        let raw = concat!(
            "older line\n",
            "────────────────────────\n",
            "  build passed\n",
            "  allow tool with token=ghp_SecretToken9876543210?\n",
            "  waiting for user input\n",
            "╰──────────────────────╯\n",
            "   \n"
        );
        let snippet = extract_meaningful_tail_snippet(raw).expect("snippet");
        assert!(!snippet.contains("ghp_SecretToken9876543210"));
        assert!(!snippet.contains("────"));
        assert!(snippet.contains("build passed"));
        assert!(snippet.contains("waiting for user input"));
        assert!(snippet.len() <= MAX_EXTERNAL_AI_SUMMARY_BYTES);
        assert!(extract_meaningful_tail_snippet("────\n   \n\x1b[31m...\x1b[0m").is_none());
    }

    #[test]
    fn extract_meaningful_tail_snippet_filters_codex_and_claude_tui_footers() {
        let codex_tail = concat!(
            "• Ran cargo test --workspace\n",
            "M7E_CLEAN_ANSWER_OK\n",
            "  └ Tip: Press ⌥. to increase reasoning effort or ⌥, to decrease it.\n",
            "\n",
            "› Ask Codex to do anything\n",
            "\n",
            "  GPT-6.2 Sol · routing group high · /private/tmp\n",
            "  ← for agents · ? for shortcuts ⚠ 4 warnings · f2 to view\n"
        );
        let snippet = extract_meaningful_tail_snippet(codex_tail).expect("codex snippet");
        assert!(snippet.contains("M7E_CLEAN_ANSWER_OK"), "got: {snippet}");
        assert!(!snippet.contains("routing group"), "got: {snippet}");
        assert!(!snippet.contains("f2 to view"), "got: {snippet}");
        assert!(!snippet.contains("Ask Codex"), "got: {snippet}");

        let claude_tail = concat!(
            "All 42 tests passed.\n",
            "⎿ Tip: Use /compact to free context\n",
            "⏵⏵ bypass permissions on · 78% context left · esc to interrupt\n"
        );
        let c_snip = extract_meaningful_tail_snippet(claude_tail).expect("claude snippet");
        assert_eq!(c_snip, "All 42 tests passed.");

        // Fallback if all lines are TUI chrome so we never drop non-empty output unexpectedly.
        let chrome_only = "› Ask Codex to do anything\n  ← for agents · ? for shortcuts\n";
        assert!(extract_meaningful_tail_snippet(chrome_only).is_some());
    }
}
