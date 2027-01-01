//! Spill Storage (ported from DeepSeek Harness `dsh-spill` / `dsh-spill-local`):
//! When a tool returns output larger than the context limit, persist the COMPLETE verbatim
//! text to disk under `~/.agent-command/spills/<session>/` instead of destroying data via
//! truncation. The model receives a crisp head+tail preview plus the exact file locator and
//! retrieval instructions (`read_file` with line ranges or `search_files`).

use crate::config::state_dir;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const SPILL_HEAD_CHARS: usize = 8_000;
const SPILL_TAIL_CHARS: usize = 4_000;
const SPILL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Directory holding spilled tool outputs for a given session (sanitized).
pub fn spills_dir(session_id: &str) -> PathBuf {
    let safe = sanitize_segment(if session_id.trim().is_empty() {
        "default"
    } else {
        session_id.trim()
    });
    state_dir().join("spills").join(safe)
}

fn sanitize_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').trim_matches('_');
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Remove spill files older than 7 days (best-effort, zero panic).
pub fn prune_old_spills() {
    let root = state_dir().join("spills");
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let now = SystemTime::now();
    for dir_entry in entries.flatten() {
        let p = dir_entry.path();
        if p.is_dir() {
            if let Ok(files) = fs::read_dir(&p) {
                for f in files.flatten() {
                    let fp = f.path();
                    if let Ok(meta) = fp.metadata() {
                        if let Ok(modified) = meta.modified() {
                            if now.duration_since(modified).unwrap_or_default() > SPILL_MAX_AGE {
                                let _ = fs::remove_file(&fp);
                            }
                        }
                    }
                }
            }
            // Remove empty session directories
            if fs::read_dir(&p).map(|mut it| it.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(&p);
            }
        }
    }
}

/// Spill `content` to disk if its char length exceeds `max_chars`; otherwise return it unchanged.
/// Returns the model-facing output (either original text or head+tail preview + locator).
pub fn maybe_spill_output(
    session_id: &str,
    tool_name: &str,
    content: &str,
    max_chars: usize,
) -> String {
    maybe_spill_output_in_dir(&spills_dir(session_id), tool_name, content, max_chars)
}

pub(crate) fn maybe_spill_output_in_dir(
    dir: &std::path::Path,
    tool_name: &str,
    content: &str,
    max_chars: usize,
) -> String {
    let char_count = content.chars().count();
    if char_count <= max_chars {
        return content.to_string();
    }

    let head_budget = SPILL_HEAD_CHARS.min(max_chars / 2);
    let tail_budget = SPILL_TAIL_CHARS.min(max_chars / 3);
    let head: String = content.chars().take(head_budget).collect();
    let tail_rev: Vec<char> = content.chars().rev().take(tail_budget).collect();
    let tail: String = tail_rev.into_iter().rev().collect();
    let omitted_chars = char_count.saturating_sub(head_budget + tail_budget);
    let total_lines = content.lines().count();

    if fs::create_dir_all(dir).is_ok() {
        let tool_seg = sanitize_segment(tool_name);
        let id = Uuid::new_v4().simple().to_string();
        let file_name = format!("{tool_seg}_{}.txt", &id[..8]);
        let full_path = dir.join(&file_name);
        if fs::write(&full_path, content).is_ok() {
            return format!(
                "{head}\n\n... [SPILL STORAGE: omitted {omitted_chars} chars / total {total_lines} lines, {} bytes] ...\n\
                 Full verbatim output saved to: {}\n\
                 Retrieve specific sections with `read_file(path=\"{}\", start_line=..., end_line=...)` or search with `run_command(command=\"rg -n <pattern> '{}'\")`.\n\n{tail}",
                content.len(),
                full_path.display(),
                full_path.display(),
                full_path.display()
            );
        }
    }

    // Fallback when disk write fails: still preserve head + tail rather than losing the tail error!
    format!(
        "{head}\n\n... [truncated {omitted_chars} chars; total {total_lines} lines] ...\n\n{tail}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_output_passes_through_unchanged() {
        let out = maybe_spill_output("sess_small", "read_file", "hello world", 100);
        assert_eq!(out, "hello world");
    }

    #[test]
    fn large_output_spills_verbatim_and_returns_locator() {
        let tmp_dir = std::env::temp_dir().join(format!("hq_spill_test_{}", Uuid::new_v4().simple()));
        let lines: Vec<String> = (1..=600)
            .map(|i| format!("line-{i:04}: payload-data-for-spill-test-marker-{i}"))
            .collect();
        let content = lines.join("\n");
        let preview = maybe_spill_output_in_dir(&tmp_dir, "run_command", &content, 4_000);

        assert!(preview.contains("SPILL STORAGE"));
        assert!(preview.contains("line-0001"));
        assert!(preview.contains("line-0600"));
        assert!(preview.contains("read_file(path="));

        let line_path = preview
            .lines()
            .find_map(|l| l.strip_prefix("Full verbatim output saved to: "))
            .expect("spill locator line missing");
        let saved = fs::read_to_string(line_path).expect("saved spill file unreadable");
        assert_eq!(saved, content);
        assert!(saved.contains("line-0300"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
