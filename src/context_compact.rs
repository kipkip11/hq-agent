//! Structured Context Compaction & Overflow Auto-Recovery (P0 v6.2):
//! - Replaces naive 240-char truncation with structured sections (Goal, Files Touched,
//!   Commands/Errors, Key Decisions/Replies) at 0 extra LLM tokens.
//! - Tightens compaction threshold automatically for small/local models (e.g. Qwen 9B/14B).
//! - Detects upstream context-window overflow errors so `acp.rs` can emergency-compact & retry.

use crate::providers::{self, LlmMessage};
use crate::storage::StoredMessage;
use crate::tools::truncate_chars;
use regex::Regex;
use std::collections::BTreeSet;

const MAX_SUMMARY_CHARS: usize = 8_000;
const WEAK_MODEL_COMPACT_CHARS: usize = 48_000;

/// Compute the effective compaction threshold in chars, automatically tightening for
/// small/free/local models that have smaller context windows (e.g. 8k-32k tokens).
pub fn effective_compact_threshold(cfg_threshold_chars: usize, model_name: &str) -> usize {
    if providers::is_compact_or_weak_model(model_name) {
        cfg_threshold_chars.min(WEAK_MODEL_COMPACT_CHARS)
    } else {
        cfg_threshold_chars
    }
}

/// Detect context-length / token-overflow errors returned by OpenAI, Anthropic, Gemini,
/// Ollama, LM Studio, or proxies.
pub fn is_context_overflow_error(err: &str) -> bool {
    let low = err.to_lowercase();
    low.contains("context_length_exceeded")
        || low.contains("maximum context length")
        || low.contains("context window")
        || low.contains("context length")
        || low.contains("prompt is too long")
        || low.contains("too many tokens")
        || low.contains("exceeds the maximum")
        || low.contains("exceeds the context")
        || low.contains("request entity too large")
        || low.contains("http 413")
        || low.contains("status 413")
        || (low.contains("token") && low.contains("limit") && low.contains("exceed"))
}

fn collect_paths_from_tool_json(raw_json: &str, files_out: &mut BTreeSet<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return;
    };
    let Some(arr) = val.as_array() else {
        return;
    };
    for tc in arr {
        let name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let args = tc.get("arguments").unwrap_or(&serde_json::Value::Null);
        match name {
            "read_file" | "write_file" | "edit_file" | "document_reader" => {
                if let Some(p) = args
                    .get("path")
                    .or_else(|| args.get("file_path"))
                    .and_then(|v| v.as_str())
                {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() {
                        let tag = if name == "read_file" || name == "document_reader" {
                            format!("read:{trimmed}")
                        } else {
                            format!("mod:{trimmed}")
                        };
                        files_out.insert(tag);
                    }
                }
            }
            "multi_edit" => {
                if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
                    if !p.trim().is_empty() {
                        files_out.insert(format!("mod:{}", p.trim()));
                    }
                }
                if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                    for e in edits {
                        if let Some(p) = e.get("path").and_then(|v| v.as_str()) {
                            if !p.trim().is_empty() {
                                files_out.insert(format!("mod:{}", p.trim()));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_paths_from_llm_calls(calls: &[providers::LlmToolCall], files_out: &mut BTreeSet<String>) {
    for tc in calls {
        match tc.name.as_str() {
            "read_file" | "write_file" | "edit_file" | "document_reader" => {
                if let Some(p) = tc
                    .arguments
                    .get("path")
                    .or_else(|| tc.arguments.get("file_path"))
                    .and_then(|v| v.as_str())
                {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() {
                        let tag = if tc.name == "read_file" || tc.name == "document_reader" {
                            format!("read:{trimmed}")
                        } else {
                            format!("mod:{trimmed}")
                        };
                        files_out.insert(tag);
                    }
                }
            }
            "multi_edit" => {
                if let Some(p) = tc.arguments.get("path").and_then(|v| v.as_str()) {
                    if !p.trim().is_empty() {
                        files_out.insert(format!("mod:{}", p.trim()));
                    }
                }
                if let Some(edits) = tc.arguments.get("edits").and_then(|v| v.as_array()) {
                    for e in edits {
                        if let Some(p) = e.get("path").and_then(|v| v.as_str()) {
                            if !p.trim().is_empty() {
                                files_out.insert(format!("mod:{}", p.trim()));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_error_tool_output(content: &str) -> bool {
    let low = content.to_lowercase();
    low.contains("tool error:")
        || low.contains("exit code: 1")
        || low.contains("exit code: 2")
        || low.contains("syntax_error")
        || low.contains("verification_fail")
        || low.contains("traceback (most recent call last)")
        || low.contains("stale_hash")
        || low.starts_with("error:")
}

fn bound_utf8_tail(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let tail: String = s.chars().skip(count - max_chars).collect();
    format!("…(truncated earlier summary)\n{tail}")
}

/// Build a structured deterministic summary from compacted `StoredMessage` rows.
/// Zero LLM calls, safe during emergency context-overflow recovery, UTF-8 char-boundary safe.
pub fn build_structured_summary(existing: &str, older: &[StoredMessage]) -> String {
    let mut goals: Vec<String> = Vec::new();
    let mut replies: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let re_exit = Regex::new(r"(?m)^Exit code:\s*(\d+)").ok();

    for m in older {
        match m.role.as_str() {
            "user" => {
                let t = m.content.trim();
                if !t.is_empty() {
                    goals.push(truncate_chars(t, 260));
                }
            }
            "assistant" => {
                if let Some(ref tc_json) = m.tool_calls_json {
                    collect_paths_from_tool_json(tc_json, &mut files);
                }
                let t = m.content.trim();
                if !t.is_empty() {
                    replies.push(truncate_chars(t, 260));
                }
            }
            "tool" => {
                let t = m.content.trim();
                let non_zero_exit = re_exit
                    .as_ref()
                    .and_then(|r| r.captures(t))
                    .and_then(|c| c[1].parse::<i32>().ok())
                    .map(|code| code != 0)
                    .unwrap_or(false);
                if non_zero_exit || is_error_tool_output(t) {
                    let tool_lbl = m.tool_name.as_deref().unwrap_or("tool");
                    let first_line = t
                        .lines()
                        .find(|l| {
                            let ll = l.to_lowercase();
                            ll.contains("error")
                                || ll.contains("fail")
                                || ll.contains("exception")
                                || ll.contains("syntax_error")
                                || ll.contains("stale_hash")
                        })
                        .or_else(|| t.lines().next())
                        .unwrap_or(t);
                    errors.push(format!("[{tool_lbl}] {}", truncate_chars(first_line.trim(), 180)));
                }
            }
            _ => {}
        }
    }

    let mut section = String::new();
    if !existing.trim().is_empty() {
        section.push_str(existing.trim());
        section.push_str("\n\n");
    }
    section.push_str("## Compacted History Snapshot\n");
    if !goals.is_empty() {
        section.push_str("### User Requests\n");
        for g in goals.iter().rev().take(6).rev() {
            section.push_str(&format!("- {g}\n"));
        }
    }
    if !files.is_empty() {
        let modified: Vec<&str> = files
            .iter()
            .filter_map(|f| f.strip_prefix("mod:"))
            .collect();
        let read: Vec<&str> = files
            .iter()
            .filter_map(|f| f.strip_prefix("read:"))
            .collect();
        section.push_str("### Files Touched\n");
        if !modified.is_empty() {
            section.push_str(&format!("- Modified: {}\n", modified.join(", ")));
        }
        if !read.is_empty() {
            section.push_str(&format!("- Read: {}\n", read.join(", ")));
        }
    }
    if !errors.is_empty() {
        section.push_str("### Notable Errors / Failures\n");
        for e in errors.iter().rev().take(6).rev() {
            section.push_str(&format!("- {e}\n"));
        }
    }
    if !replies.is_empty() {
        section.push_str("### Recent Outcomes\n");
        for r in replies.iter().rev().take(4).rev() {
            section.push_str(&format!("- {r}\n"));
        }
    }
    let pins = extract_pinned_constraints(older, 6);
    if !pins.is_empty() {
        section.push_str("### Pinned Constraints\n");
        for p in pins {
            section.push_str(&format!("- {p}\n"));
        }
    }

    bound_utf8_tail(section.trim(), MAX_SUMMARY_CHARS)
}

/// Emergency in-memory compaction for mid-turn context overflow errors.
/// Keeps system prompts + compact structured snapshot + most recent `keep_tail` messages.
pub fn emergency_compact_messages(messages: &[LlmMessage], keep_tail: usize) -> Vec<LlmMessage> {
    if messages.len() <= keep_tail + 2 {
        return messages.to_vec();
    }
    let sys_end = messages
        .iter()
        .take_while(|m| m.role == "system")
        .count();
    let body = &messages[sys_end..];
    if body.len() <= keep_tail + 1 {
        return messages.to_vec();
    }
    let mut split_at = body.len().saturating_sub(keep_tail);
    // Avoid starting the kept tail with an orphaned "tool" message whose assistant tool_call was dropped
    while split_at < body.len() && body[split_at].role == "tool" {
        split_at += 1;
    }
    if split_at == 0 || split_at >= body.len() {
        return messages.to_vec();
    }
    let dropped = &body[..split_at];
    let kept = &body[split_at..];

    let mut files = BTreeSet::new();
    let mut user_reqs = Vec::new();
    let mut errs = Vec::new();
    for m in dropped {
        match m.role.as_str() {
            "user" if !m.content.trim().is_empty() => {
                user_reqs.push(truncate_chars(m.content.trim(), 200));
            }
            "assistant" => {
                collect_paths_from_llm_calls(&m.tool_calls, &mut files);
            }
            "tool" if is_error_tool_output(&m.content) => {
                errs.push(truncate_chars(m.content.trim(), 140));
            }
            _ => {}
        }
    }

    let mut note = String::from("[Emergency Context Compaction — older turns summarized to stay within context window]\n");
    if !user_reqs.is_empty() {
        note.push_str("Earlier user goals:\n");
        for u in user_reqs.iter().rev().take(4).rev() {
            note.push_str(&format!("- {u}\n"));
        }
    }
    if !files.is_empty() {
        let joined: Vec<&str> = files.iter().map(|s| s.as_str()).take(20).collect();
        note.push_str(&format!("Files touched: {}\n", joined.join(", ")));
    }
    if !errs.is_empty() {
        note.push_str("Earlier errors:\n");
        for e in errs.iter().rev().take(3).rev() {
            note.push_str(&format!("- {e}\n"));
        }
    }

    let mut out = Vec::with_capacity(sys_end + 1 + kept.len());
    out.extend_from_slice(&messages[..sys_end]);
    out.push(LlmMessage {
        role: "user".to_string(),
        content: note,
        images: Vec::new(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        tool_name: None,
    });
    out.extend_from_slice(kept);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_msg(id: i64, role: &str, content: &str, tc_json: Option<&str>, tool_name: Option<&str>) -> StoredMessage {
        StoredMessage {
            id,
            session_id: "s1".to_string(),
            role: role.to_string(),
            content: content.to_string(),
            thought: None,
            tool_calls_json: tc_json.map(String::from),
            tool_call_id: None,
            tool_name: tool_name.map(String::from),
            created_at: "2026-12-26T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn detects_overflow_errors_across_providers() {
        assert!(is_context_overflow_error("HTTP 400: context_length_exceeded"));
        assert!(is_context_overflow_error("This model's maximum context length is 32768 tokens"));
        assert!(is_context_overflow_error("prompt is too long: 210000 tokens > 200000"));
        assert!(is_context_overflow_error("Provider returned HTTP 413 Request Entity Too Large"));
        assert!(!is_context_overflow_error("HTTP 429 rate limit exceeded"));
        assert!(!is_context_overflow_error("Connection refused"));
    }

    #[test]
    fn tightens_threshold_for_weak_local_models() {
        assert_eq!(effective_compact_threshold(120_000, "qwen/qwen3.5-9b"), 48_000);
        assert_eq!(effective_compact_threshold(30_000, "qwen/qwen3.5-9b"), 30_000);
        assert_eq!(effective_compact_threshold(120_000, "claude-opus-4"), 120_000);
    }

    #[test]
    fn structured_summary_preserves_files_and_errors_utf8_safe() {
        let msgs = vec![
            mk_msg(1, "user", "Sửa lỗi tính thuế trong calc.py và chạy pytest", None, None),
            mk_msg(
                2,
                "assistant",
                "Đang sửa calc.py",
                Some(r#"[{"id":"1","name":"edit_file","arguments":{"path":"src/calc.py","replacement":"x"}}]"#),
                None,
            ),
            mk_msg(3, "tool", "Exit code: 1\nAssertionError: expected 165 got 135", None, Some("run_command")),
            mk_msg(4, "assistant", "Đã sửa và test xanh 2/2", None, None),
        ];
        let s = build_structured_summary("", &msgs);
        assert!(s.contains("User Requests"));
        assert!(s.contains("Modified: src/calc.py"));
        assert!(s.contains("AssertionError"));
        assert!(s.contains("test xanh 2/2"));
        // Verify UTF-8 safety on long Vietnamese truncation
        let long_vi = "Tiếng Việt có dấu ".repeat(1000);
        let bounded = bound_utf8_tail(&long_vi, 200);
        assert!(bounded.chars().count() <= 240);
    }

    #[test]
    fn emergency_compact_never_orphans_tool_message() {
        let mk = |role: &str, content: &str| LlmMessage {
            role: role.to_string(),
            content: content.to_string(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: if role == "tool" { Some("c1".into()) } else { None },
            tool_name: if role == "tool" { Some("read_file".into()) } else { None },
        };
        let msgs = vec![
            mk("system", "SYS"),
            mk("user", "Goal 1"),
            mk("assistant", "Call 1"),
            mk("tool", "Result 1"),
            mk("user", "Goal 2"),
            mk("assistant", "Reply 2"),
        ];
        let out = emergency_compact_messages(&msgs, 3);
        assert_eq!(out[0].role, "system");
        assert!(out[1].content.contains("Emergency Context Compaction"));
        // Must not have an orphaned tool message immediately after summary
        assert_ne!(out[2].role, "tool");
    }

    #[test]
    fn pinned_constraints_and_usage_anchor_preserve_critical_rules() {
        let msgs = vec![
            mk_msg(1, "user", "[PIN] Không bao giờ xóa bảng users\nMUST keep API backward compatible\nhello normal line", None, None),
            mk_msg(2, "assistant", "Ok tôi nhớ. TUYỆT ĐỐI không force-push main.", None, None),
        ];
        let pins = extract_pinned_constraints(&msgs, 6);
        assert!(pins.iter().any(|l| l.contains("bảng users")));
        assert!(pins.iter().any(|l| l.contains("backward compatible")));
        assert!(pins.iter().any(|l| l.contains("force-push main")));

        assert!(should_compact_by_usage(180_000, 200_000, 0.80));
        assert!(!should_compact_by_usage(100_000, 200_000, 0.80));
        assert_eq!(estimate_model_context_tokens("claude-sonnet-4"), 200_000);
        assert_eq!(estimate_model_context_tokens("qwen3-9b-local"), 32_768);
    }
}

/// Extract pinned/critical constraint lines (Hermes `context_pin.py`) so they survive compaction.
pub fn extract_pinned_constraints(messages: &[StoredMessage], max_items: usize) -> Vec<String> {
    let markers = ["[pin]", "must ", "never ", "do not ", "tuyệt đối", "không được", "không bao giờ", "critical:"];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for m in messages {
        if m.role != "user" && m.role != "assistant" {
            continue;
        }
        for line in m.content.lines() {
            let trimmed = line.trim();
            if trimmed.len() < 8 || trimmed.len() > 260 {
                continue;
            }
            let low = trimmed.to_lowercase();
            if markers.iter().any(|mk| low.contains(mk)) {
                let norm = truncate_chars(trimmed, 180);
                if seen.insert(norm.clone()) {
                    out.push(norm);
                    if out.len() >= max_items {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// Estimate nominal context window tokens for usage-anchored compaction (DSH `token-meter`).
pub fn estimate_model_context_tokens(model_name: &str) -> u64 {
    let low = model_name.to_lowercase();
    if providers::is_compact_or_weak_model(&low) {
        32_768
    } else if low.contains("gemini") {
        1_000_000
    } else if low.contains("claude") {
        200_000
    } else if low.contains("gpt-4.1") || low.contains("gpt-5") {
        400_000
    } else if low.contains("deepseek") || low.contains("o3") || low.contains("o4") || low.contains("gpt-4o") {
        128_000
    } else {
        128_000
    }
}

/// Returns true when the last real provider `input_tokens` crosses `ratio` of the context window.
pub fn should_compact_by_usage(last_input_tokens: u64, context_window_tokens: u64, ratio: f64) -> bool {
    if last_input_tokens == 0 || context_window_tokens == 0 {
        return false;
    }
    (last_input_tokens as f64) >= (context_window_tokens as f64) * ratio.clamp(0.4, 0.95)
}
