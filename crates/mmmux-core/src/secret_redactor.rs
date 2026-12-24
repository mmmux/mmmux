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
