//! Weak-LLM Reliability Engine (Harness-Maxxing v6.2):
//! 1. Hashline Anchor Mode (`42#K7M| <code>`) — stale-safe line editing inspired by oh-my-pi.
//! 2. 4-tier Fuzzy Search/Replace — exact -> ws_normalized -> indent_normalized -> fuzzy.
//! 3. Post-edit instant syntax guard — `.json` (in-memory), `.py` (`ast.parse`), `.js`/`.mjs`, `.sh`.
//! 4. Smart error locator — attaches ±10-line snippets for failing `file:line` references.

use crate::py_worker;
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const HASH_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const FUZZY_MIN_SCORE: f64 = 0.85;
const FUZZY_UNIQUE_MARGIN: f64 = 0.08;
const SYNTAX_TIMEOUT: Duration = Duration::from_secs(3);

/// Deterministic 3-character anchor hash for a line (ignores leading/trailing whitespace).
pub fn line_hash3(line: &str) -> String {
    let trimmed = line.trim();
    let mut h: u32 = 2166136261;
    for b in trimmed.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    let c0 = HASH_ALPHABET[(h & 0x1F) as usize] as char;
    let c1 = HASH_ALPHABET[((h >> 5) & 0x1F) as usize] as char;
    let c2 = HASH_ALPHABET[((h >> 10) & 0x1F) as usize] as char;
    let mut s = String::with_capacity(3);
    s.push(c0);
    s.push(c1);
    s.push(c2);
    s
}

/// Format a slice of lines with hashline anchors (`42#K7M| <code>`).
pub fn format_with_hashlines(lines: &[&str], start_line: usize) -> String {
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let ln = start_line + idx;
        let h = line_hash3(line);
        out.push_str(&format!("{ln}#{h}| {line}\n"));
    }
    out
}

/// Parse an anchor reference such as `"42#K7M"` or `"L42#K7M"`.
pub fn parse_hashline_ref(raw: &str) -> Result<(usize, String), String> {
    let cleaned = raw.trim().strip_prefix('L').or_else(|| raw.trim().strip_prefix('l')).unwrap_or(raw.trim());
    let (num_s, hash_s) = cleaned
        .split_once('#')
        .ok_or_else(|| format!("Invalid hashline ref '{raw}': expected format '<line>#<HASH>' (e.g. '42#K7M')."))?;
    let line_no = num_s
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("Invalid line number in hashline ref '{raw}'."))?;
    if line_no == 0 {
        return Err(format!("Line number in hashline ref '{raw}' must be >= 1."));
    }
    let hash = hash_s.trim().to_uppercase();
    if hash.len() != 3 {
        return Err(format!("Invalid hash length in hashline ref '{raw}': expected 3 characters."));
    }
    Ok((line_no, hash))
}

fn fresh_hashline_context(lines: &[&str], center_line: usize) -> String {
    if lines.is_empty() {
        return "(file is empty)".to_string();
    }
    let start = center_line.saturating_sub(3).max(1);
    let end = (center_line + 3).min(lines.len());
    format_with_hashlines(&lines[(start - 1)..end], start)
}

/// Apply a stale-safe line-range replacement anchored by 3-char line hashes.
pub fn apply_hashline_edit(
    original: &str,
    start_ref: &str,
    end_ref: Option<&str>,
    replacement: &str,
) -> Result<String, String> {
    let (start_line, start_hash) = parse_hashline_ref(start_ref)?;
    let (end_line, end_hash) = match end_ref.map(str::trim).filter(|s| !s.is_empty()) {
        Some(er) => parse_hashline_ref(er)?,
        None => (start_line, start_hash.clone()),
    };
    if end_line < start_line {
        return Err(format!(
            "end_ref line ({end_line}) must be >= start_ref line ({start_line})."
        ));
    }

    let uses_crlf = original.contains("\r\n");
    let had_trailing_nl = original.ends_with('\n');
    let norm = original.replace("\r\n", "\n");
    let mut lines: Vec<&str> = if norm.is_empty() {
        Vec::new()
    } else {
        norm.lines().collect()
    };

    if start_line > lines.len() || end_line > lines.len() {
        return Err(format!(
            "Hashline ref out of range ({start_line}..={end_line}) for file with {} line(s).",
            lines.len()
        ));
    }

    let actual_start = line_hash3(lines[start_line - 1]);
    if actual_start != start_hash {
        let ctx = fresh_hashline_context(&lines, start_line);
        return Err(format!(
            "STALE_HASH at line {start_line}: expected #{start_hash}, actual #{actual_start}.\nRe-read context:\n{ctx}"
        ));
    }
    let actual_end = line_hash3(lines[end_line - 1]);
    if actual_end != end_hash {
        let ctx = fresh_hashline_context(&lines, end_line);
        return Err(format!(
            "STALE_HASH at line {end_line}: expected #{end_hash}, actual #{actual_end}.\nRe-read context:\n{ctx}"
        ));
    }

    let rep_norm = replacement.replace("\r\n", "\n");
    let rep_lines: Vec<&str> = if rep_norm.is_empty() {
        Vec::new()
    } else {
        let trimmed = rep_norm.strip_suffix('\n').unwrap_or(&rep_norm);
        if trimmed.is_empty() && rep_norm == "\n" {
            vec![""]
        } else {
            trimmed.split('\n').collect()
        }
    };

    let mut out_lines: Vec<&str> = Vec::with_capacity(lines.len() + rep_lines.len());
    out_lines.extend_from_slice(&lines[..(start_line - 1)]);
    out_lines.extend_from_slice(&rep_lines);
    out_lines.extend_from_slice(&lines[end_line..]);
    lines.clear();

    let mut result = out_lines.join("\n");
    if had_trailing_nl && !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    if uses_crlf {
        result = result.replace('\n', "\r\n");
    }
    Ok(result)
}

fn split_lines_keep_vec(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

fn leading_ws_cols(line: &str) -> usize {
    let mut cols = 0;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn leading_ws_str(line: &str) -> &str {
    let end = line
        .char_indices()
        .find(|(_, c)| *c != ' ' && *c != '\t')
        .map(|(i, _)| i)
        .unwrap_or(line.len());
    &line[..end]
}

fn strip_leading_cols(line: &str, mut cols: usize) -> &str {
    let mut byte_idx = 0;
    for (i, ch) in line.char_indices() {
        if cols == 0 {
            return &line[i..];
        }
        match ch {
            ' ' => {
                cols -= 1;
                byte_idx = i + 1;
            }
            '\t' => {
                if cols >= 4 {
                    cols -= 4;
                } else {
                    cols = 0;
                }
                byte_idx = i + 1;
            }
            _ => return &line[i..],
        }
    }
    &line[byte_idx..]
}

fn common_indent_cols(lines: &[&str]) -> usize {
    lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| leading_ws_cols(l))
        .min()
        .unwrap_or(0)
}

fn reindent_replacement(rep_norm: &str, target_base_cols: usize, match_base_ws: &str) -> String {
    rep_norm
        .split('\n')
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                let stripped = strip_leading_cols(l, target_base_cols);
                format!("{match_base_ws}{stripped}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn join_with_original_eol(lines: &[String], uses_crlf: bool) -> String {
    let joined = lines.join("\n");
    if uses_crlf {
        joined.replace('\n', "\r\n")
    } else {
        joined
    }
}

fn normalized_line_ratio(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    if a_len == 0 && b_len == 0 {
        return 1.0;
    }
    if a_len == 0 || b_len == 0 {
        return 0.0;
    }
    // Fast length bound rejection before computing Dice/Levenshtein
    let max_len = a_len.max(b_len);
    let min_len = a_len.min(b_len);
    if (min_len as f64) / (max_len as f64) < 0.65 {
        return 0.0;
    }

    // For short/medium strings compute exact Levenshtein ratio; for huge blocks use char bigram Dice
    if a_len.saturating_mul(b_len) <= 40_000 {
        let a_chars: Vec<char> = a.chars().collect();
        let b_chars: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
        let mut curr: Vec<usize> = vec![0; b_chars.len() + 1];
        for (i, ca) in a_chars.iter().enumerate() {
            curr[0] = i + 1;
            for (j, cb) in b_chars.iter().enumerate() {
                let cost = if ca == cb { 0 } else { 1 };
                curr[j + 1] = (prev[j + 1] + 1)
                    .min(curr[j] + 1)
                    .min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let dist = prev[b_chars.len()];
        1.0 - (dist as f64) / (max_len as f64)
    } else {
        bigram_dice(a, b)
    }
}

fn bigram_dice(a: &str, b: &str) -> f64 {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len() < 2 || bc.len() < 2 {
        return if a == b { 1.0 } else { 0.0 };
    }
    let mut map = std::collections::HashMap::<(char, char), i32>::new();
    for w in ac.windows(2) {
        *map.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut inter = 0usize;
    for w in bc.windows(2) {
        if let Some(cnt) = map.get_mut(&(w[0], w[1])) {
            if *cnt > 0 {
                *cnt -= 1;
                inter += 1;
            }
        }
    }
    (2.0 * inter as f64) / ((ac.len() - 1 + bc.len() - 1) as f64)
}

fn format_candidate_snippet(lines: &[&str], start_idx: usize, win_len: usize, score: f64) -> String {
    let end_idx = (start_idx + win_len).min(lines.len());
    let mut out = format!("  Lines {}-{} (similarity {:.1}%):\n", start_idx + 1, end_idx, score * 100.0);
    for (offset, l) in lines[start_idx..end_idx].iter().enumerate().take(6) {
        out.push_str(&format!("    {:>4}: {}\n", start_idx + offset + 1, l));
    }
    if end_idx - start_idx > 6 {
        out.push_str("    ...\n");
    }
    out
}

/// 4-tier Search/Replace engine for weak and strong LLMs alike:
/// 1. `exact` — exact substring match
/// 2. `ws_normalized` — CRLF/LF + trailing-whitespace normalized line match
/// 3. `indent_normalized` — common-indent-stripped match preserving original base indent
/// 4. `fuzzy` — sliding-window similarity >= 0.85 with unique margin >= 0.08
pub fn apply_fuzzy_replace(
    original: &str,
    target: &str,
    replacement: &str,
    replace_all: bool,
) -> Result<(String, &'static str, usize), String> {
    if target.is_empty() {
        return Err("'target' must not be empty.".to_string());
    }

    // Tier 1: Exact match
    let exact_count = original.matches(target).count();
    if exact_count > 0 {
        let updated = if replace_all {
            original.replace(target, replacement)
        } else {
            original.replacen(target, replacement, 1)
        };
        let applied = if replace_all { exact_count } else { 1 };
        return Ok((updated, "exact", applied));
    }

    let uses_crlf = original.contains("\r\n");
    let orig_norm = original.replace("\r\n", "\n");
    let targ_norm = target.replace("\r\n", "\n");
    let rep_norm = replacement.replace("\r\n", "\n");

    // Check CRLF-only mismatch first under ws_normalized
    let crlf_count = orig_norm.matches(&targ_norm).count();
    if crlf_count > 0 {
        let updated_norm = if replace_all {
            orig_norm.replace(&targ_norm, &rep_norm)
        } else {
            orig_norm.replacen(&targ_norm, &rep_norm, 1)
        };
        let updated = if uses_crlf {
            updated_norm.replace('\n', "\r\n")
        } else {
            updated_norm
        };
        let applied = if replace_all { crlf_count } else { 1 };
        return Ok((updated, "ws_normalized", applied));
    }

    let orig_lines = split_lines_keep_vec(&orig_norm);
    let targ_trimmed_tail_nl = targ_norm.strip_suffix('\n').unwrap_or(&targ_norm);
    let rep_trimmed_tail_nl = rep_norm.strip_suffix('\n').unwrap_or(&rep_norm);
    let targ_lines = split_lines_keep_vec(targ_trimmed_tail_nl);
    let targ_has_trailing_nl = targ_norm.ends_with('\n');
    let win = targ_lines.len();

    if win == 0 || win > orig_lines.len() {
        return Err(format!(
            "Target text ({win} line(s)) not found in file ({} line(s)).",
            orig_lines.len()
        ));
    }

    // Tier 2: Trailing-whitespace normalized line match
    let orig_rtrim: Vec<&str> = orig_lines.iter().map(|l| l.trim_end()).collect();
    let targ_rtrim: Vec<&str> = targ_lines.iter().map(|l| l.trim_end()).collect();
    let mut ws_hits: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + win <= orig_rtrim.len() {
        if orig_rtrim[i..i + win] == targ_rtrim[..] {
            ws_hits.push(i);
            i += win;
        } else {
            i += 1;
        }
    }
    if !ws_hits.is_empty() {
        let rep_slice: Vec<String> = rep_trimmed_tail_nl.split('\n').map(String::from).collect();
        let hits_to_apply = if replace_all { &ws_hits[..] } else { &ws_hits[..1] };
        let mut out_lines: Vec<String> = Vec::new();
        let mut cursor = 0;
        for &h in hits_to_apply {
            out_lines.extend(orig_lines[cursor..h].iter().map(|s| (*s).to_string()));
            out_lines.extend(rep_slice.iter().cloned());
            cursor = h + win;
        }
        out_lines.extend(orig_lines[cursor..].iter().map(|s| (*s).to_string()));
        let mut updated = join_with_original_eol(&out_lines, uses_crlf);
        if targ_has_trailing_nl && orig_norm.ends_with('\n') && !updated.ends_with('\n') {
            updated.push('\n');
        }
        return Ok((updated, "ws_normalized", hits_to_apply.len()));
    }

    // Tier 3: Common-indent-stripped line match (preserving original base indent)
    let targ_base_cols = common_indent_cols(&targ_lines);
    let targ_dedent: Vec<String> = targ_lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                strip_leading_cols(l, targ_base_cols).trim_end().to_string()
            }
        })
        .collect();

    let mut indent_hits: Vec<(usize, String)> = Vec::new();
    let mut j = 0;
    while j + win <= orig_lines.len() {
        let slice = &orig_lines[j..j + win];
        let base_cols = common_indent_cols(slice);
        let matched = slice.iter().zip(targ_dedent.iter()).all(|(ol, tl)| {
            if ol.trim().is_empty() && tl.is_empty() {
                true
            } else {
                strip_leading_cols(ol, base_cols).trim_end() == tl.as_str()
            }
        });
        if matched {
            let base_ws = slice
                .iter()
                .find(|l| !l.trim().is_empty())
                .map(|l| {
                    let full_ws = leading_ws_str(l);
                    let mut cols = 0;
                    let mut end = 0;
                    for (idx, ch) in full_ws.char_indices() {
                        if cols >= base_cols {
                            break;
                        }
                        cols += if ch == '\t' { 4 } else { 1 };
                        end = idx + ch.len_utf8();
                    }
                    full_ws[..end].to_string()
                })
                .unwrap_or_default();
            indent_hits.push((j, base_ws));
            j += win;
        } else {
            j += 1;
        }
    }
    if !indent_hits.is_empty() {
        let hits_to_apply = if replace_all { &indent_hits[..] } else { &indent_hits[..1] };
        let mut out_lines: Vec<String> = Vec::new();
        let mut cursor = 0;
        for (h, base_ws) in hits_to_apply {
            out_lines.extend(orig_lines[cursor..*h].iter().map(|s| (*s).to_string()));
            let reindented = reindent_replacement(rep_trimmed_tail_nl, targ_base_cols, base_ws);
            out_lines.extend(reindented.split('\n').map(String::from));
            cursor = *h + win;
        }
        out_lines.extend(orig_lines[cursor..].iter().map(|s| (*s).to_string()));
        let mut updated = join_with_original_eol(&out_lines, uses_crlf);
        if targ_has_trailing_nl && orig_norm.ends_with('\n') && !updated.ends_with('\n') {
            updated.push('\n');
        }
        return Ok((updated, "indent_normalized", hits_to_apply.len()));
    }

    // Tier 4: Sliding-window fuzzy match (strict single unique match)
    if replace_all {
        return Err("Target not found exactly/normalized; fuzzy fallback does not allow replace_all=true.".to_string());
    }
    let targ_joined = targ_dedent.join("\n");
    let mut scored: Vec<(usize, f64)> = Vec::new();
    for start in 0..=(orig_lines.len() - win) {
        let slice = &orig_lines[start..start + win];
        let base_cols = common_indent_cols(slice);
        let cand_joined = slice
            .iter()
            .map(|l| {
                if l.trim().is_empty() {
                    ""
                } else {
                    strip_leading_cols(l, base_cols).trim_end()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let score = normalized_line_ratio(&cand_joined, &targ_joined);
        if score >= 0.45 {
            scored.push((start, score));
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Pick best and best non-overlapping second candidate
    let best = scored.first().copied();
    let second = best.and_then(|(bi, _)| {
        scored
            .iter()
            .copied()
            .find(|(idx, _)| idx.abs_diff(bi) >= win.max(1))
    });

    if let Some((best_idx, best_score)) = best {
        let second_score = second.map(|(_, s)| s).unwrap_or(0.0);
        if best_score >= FUZZY_MIN_SCORE && (best_score - second_score) >= FUZZY_UNIQUE_MARGIN {
            let slice = &orig_lines[best_idx..best_idx + win];
            let base_cols = common_indent_cols(slice);
            let base_ws = slice
                .iter()
                .find(|l| !l.trim().is_empty())
                .map(|l| {
                    let full_ws = leading_ws_str(l);
                    let mut cols = 0;
                    let mut end = 0;
                    for (idx, ch) in full_ws.char_indices() {
                        if cols >= base_cols {
                            break;
                        }
                        cols += if ch == '\t' { 4 } else { 1 };
                        end = idx + ch.len_utf8();
                    }
                    full_ws[..end].to_string()
                })
                .unwrap_or_default();
            let mut out_lines: Vec<String> = Vec::new();
            out_lines.extend(orig_lines[..best_idx].iter().map(|s| (*s).to_string()));
            let reindented = reindent_replacement(rep_trimmed_tail_nl, targ_base_cols, &base_ws);
            out_lines.extend(reindented.split('\n').map(String::from));
            out_lines.extend(orig_lines[best_idx + win..].iter().map(|s| (*s).to_string()));
            let mut updated = join_with_original_eol(&out_lines, uses_crlf);
            if targ_has_trailing_nl && orig_norm.ends_with('\n') && !updated.ends_with('\n') {
                updated.push('\n');
            }
            return Ok((updated, "fuzzy", 1));
        }

        let mut err = if best_score >= FUZZY_MIN_SCORE {
            format!(
                "Ambiguous fuzzy match (best={:.1}%, 2nd={:.1}%, need margin >= {:.0}%). Use read_file(hashline=true) + edit_file(start_ref/end_ref).\nClosest candidates:\n",
                best_score * 100.0,
                second_score * 100.0,
                FUZZY_UNIQUE_MARGIN * 100.0
            )
        } else {
            format!(
                "Target not found (best similarity {:.1}% < {:.0}% threshold). Closest candidates:\n",
                best_score * 100.0,
                FUZZY_MIN_SCORE * 100.0
            )
        };
        err.push_str(&format_candidate_snippet(&orig_lines, best_idx, win, best_score));
        if let Some((si, ss)) = second {
            err.push_str(&format_candidate_snippet(&orig_lines, si, win, ss));
        }
        return Err(err);
    }

    Err("Target text not found in file. Use read_file(hashline=true) and edit_file(start_ref/end_ref) for exact editing.".to_string())
}

fn run_with_timeout(mut cmd: Command, limit: Duration) -> Option<(bool, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().ok()?;
                let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if msg.is_empty() {
                    msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
                return Some((out.status.success(), msg));
            }
            Ok(None) => {
                if start.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// Fast local post-edit syntax guard (<= 3s). Returns `Some(warning)` only when syntax is broken.
pub fn quick_syntax_check(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    let p_str = path.display().to_string();

    match ext.as_str() {
        "json" => {
            let content = fs::read_to_string(path).ok()?;
            if let Err(e) = serde_json::from_str::<serde_json::Value>(&content) {
                return Some(format!(
                    "⚠️ SYNTAX_ERROR ({p_str}): invalid JSON — {e}"
                ));
            }
            None
        }
        "py" => {
            let py = py_worker::find_python_binary()?;
            let mut cmd = Command::new(py);
            cmd.args([
                "-c",
                "import ast,sys; p=sys.argv[1]; ast.parse(open(p,'rb').read(), filename=p)",
                &p_str,
            ]);
            let (ok, msg) = run_with_timeout(cmd, SYNTAX_TIMEOUT)?;
            if ok {
                None
            } else {
                Some(format!("⚠️ SYNTAX_ERROR ({p_str}):\n{msg}"))
            }
        }
        "js" | "mjs" | "cjs" => {
            let mut cmd = Command::new("node");
            cmd.args(["--check", &p_str]);
            let (ok, msg) = run_with_timeout(cmd, SYNTAX_TIMEOUT)?;
            if ok {
                None
            } else {
                Some(format!("⚠️ SYNTAX_ERROR ({p_str}):\n{msg}"))
            }
        }
        "sh" => {
            if cfg!(windows) {
                return None;
            }
            let mut cmd = Command::new("sh");
            cmd.args(["-n", &p_str]);
            let (ok, msg) = run_with_timeout(cmd, SYNTAX_TIMEOUT)?;
            if ok {
                None
            } else {
                Some(format!("⚠️ SYNTAX_ERROR ({p_str}):\n{msg}"))
            }
        }
        _ => None,
    }
}

/// Extract up to 2 concise ±10-line code snippets around failing `file:line` references.
pub fn extract_error_context(output: &str, cwd: &Path) -> Option<String> {
    if output.trim().is_empty() {
        return None;
    }
    let cwd_canon = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let re_py = Regex::new(r#"File "([^"]+)", line (\d+)"#).ok()?;
    let re_colon = Regex::new(r"(?m)(?:-->\s*)?([A-Za-z0-9_./\\-]+\.(?:rs|py|js|jsx|ts|tsx|mjs|go|dart|swift|kt|java|c|cpp|h|hpp|cs|sh|json|yaml|yml|toml)):(\d+)(?::\d+)?").ok()?;

    let mut targets: Vec<(PathBuf, usize)> = Vec::new();
    let mut seen: HashSet<(PathBuf, usize)> = HashSet::new();

    let mut push_hit = |raw: &str, line_s: &str| {
        if targets.len() >= 2 {
            return;
        }
        let Ok(line_no) = line_s.parse::<usize>() else {
            return;
        };
        if line_no == 0 {
            return;
        }
        let p = PathBuf::from(raw.trim());
        let resolved = if p.is_absolute() { p } else { cwd.join(p) };
        if !resolved.is_file() {
            return;
        }
        let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
        if !canon.starts_with(&cwd_canon) {
            return;
        }
        if seen.insert((canon.clone(), line_no)) {
            targets.push((canon, line_no));
        }
    };

    for cap in re_py.captures_iter(output) {
        push_hit(&cap[1], &cap[2]);
    }
    for cap in re_colon.captures_iter(output) {
        push_hit(&cap[1], &cap[2]);
    }

    if targets.is_empty() {
        return None;
    }

    let mut out = String::from("\n--- SMART ERROR CONTEXT (±10 lines) ---\n");
    for (path, line_no) in targets {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() || line_no > lines.len() {
            continue;
        }
        let rel = path.strip_prefix(&cwd_canon).unwrap_or(&path);
        let start = line_no.saturating_sub(10).max(1);
        let end = (line_no + 10).min(lines.len());
        out.push_str(&format!("{} (around line {line_no}):\n", rel.display()));
        for ln in start..=end {
            let marker = if ln == line_no { ">>>" } else { "   " };
            let h = line_hash3(lines[ln - 1]);
            out.push_str(&format!("{marker} {ln}#{h}| {}\n", lines[ln - 1]));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_replace_tier1_exact() {
        let orig = "fn a() {\n    let x = 1;\n}\n";
        let (out, tier, count) = apply_fuzzy_replace(orig, "let x = 1;", "let x = 2;", false).unwrap();
        assert_eq!(tier, "exact");
        assert_eq!(count, 1);
        assert!(out.contains("let x = 2;"));
    }

    #[test]
    fn fuzzy_replace_tier2_crlf_and_trailing_ws() {
        let orig = "def f():   \r\n    return 1  \r\n";
        let (out, tier, count) = apply_fuzzy_replace(orig, "def f():\n    return 1", "def f():\n    return 2", false).unwrap();
        assert_eq!(tier, "ws_normalized");
        assert_eq!(count, 1);
        assert!(out.contains("return 2\r\n"));
    }

    #[test]
    fn fuzzy_replace_tier3_indent_normalized_preserves_base() {
        let orig = "class A:\n    def run(self):\n        x = 1\n        return x\n";
        let target = "x = 1\nreturn x";
        let replacement = "x = 42\nreturn x";
        let (out, tier, count) = apply_fuzzy_replace(orig, target, replacement, false).unwrap();
        assert_eq!(tier, "indent_normalized");
        assert_eq!(count, 1);
        assert_eq!(out, "class A:\n    def run(self):\n        x = 42\n        return x\n");
    }

    #[test]
    fn fuzzy_replace_tier4_unique_match() {
        let orig = concat!(
            "fn calculate_total_price(items: &[f64], tax_rate: f64) -> f64 {\n",
            "    let subtotal: f64 = items.iter().sum();\n",
            "    subtotal * (1.0 + tax_rate)\n",
            "}\n",
            "\n",
            "fn unrelated_helper(v: i32) -> i32 {\n",
            "    v + 1\n",
            "}\n",
        );
        // Slightly off identifier/punctuation from weak model
        let target = "fn calculate_total_price(items: &[f64], tax_rate: f64) -> f64 {\n    let subtotal: f64 = items.iter().sum();\n    subtotal * (1.0 + taxRate)\n}";
        let replacement = "fn calculate_total_price(items: &[f64], tax_rate: f64) -> f64 {\n    let subtotal: f64 = items.iter().sum();\n    (subtotal * (1.0 + tax_rate)).round()\n}";
        let (out, tier, count) = apply_fuzzy_replace(orig, target, replacement, false).unwrap();
        assert_eq!(tier, "fuzzy");
        assert_eq!(count, 1);
        assert!(out.contains(".round()"));
    }

    #[test]
    fn fuzzy_replace_tier4_rejects_ambiguous() {
        let orig = concat!(
            "fn handler_one(value: i32) -> i32 {\n",
            "    let result = value * 2;\n",
            "    return result;\n",
            "}\n",
            "fn handler_two(value: i32) -> i32 {\n",
            "    let result = value * 2;\n",
            "    return result;\n",
            "}\n",
        );
        let target = "let result = value * 2;\nreturn result;";
        let (out, tier, _) = apply_fuzzy_replace(orig, target, "let result = value * 3;\nreturn result;", false).unwrap();
        assert_eq!(tier, "indent_normalized");
        assert!(out.contains("handler_one"));

        // Slightly mutated line matching BOTH blocks equally must be rejected as ambiguous
        let ambig_target = "let result = val * 2;\nreturn result;";
        let err = apply_fuzzy_replace(orig, ambig_target, "let result = 0;\nreturn result;", false).unwrap_err();
        assert!(err.contains("Ambiguous fuzzy match") || err.contains("Closest candidates"), "got: {err}");
    }

    #[test]
    fn hashline_edit_success_and_stale_rejection() {
        let orig = "alpha\nbeta\ngamma\ndelta\n";
        let h2 = line_hash3("beta");
        let h3 = line_hash3("gamma");
        let start_ref = format!("2#{h2}");
        let end_ref = format!("3#{h3}");

        let updated = apply_hashline_edit(orig, &start_ref, Some(&end_ref), "BETA\nGAMMA").unwrap();
        assert_eq!(updated, "alpha\nBETA\nGAMMA\ndelta\n");

        // Using old hash after edit must be rejected with fresh context
        let err = apply_hashline_edit(&updated, &start_ref, Some(&end_ref), "FAIL").unwrap_err();
        assert!(err.contains("STALE_HASH"), "got: {err}");
        assert!(err.contains("BETA"), "got: {err}");
    }

    #[test]
    fn quick_syntax_check_catches_invalid_json() {
        let dir = std::env::temp_dir().join(format!("hq_edit_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.json");
        fs::write(&bad, "{ \"a\": 1, }").unwrap();
        let warn = quick_syntax_check(&bad).expect("expected json warning");
        assert!(warn.contains("SYNTAX_ERROR"));

        let good = dir.join("good.json");
        fs::write(&good, "{ \"a\": 1 }").unwrap();
        assert!(quick_syntax_check(&good).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_error_context_finds_file_and_line() {
        let dir = std::env::temp_dir().join(format!("hq_errctx_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let py_file = dir.join("app.py");
        fs::write(&py_file, "x = 1\ny = 0\nz = x / y\nprint(z)\n").unwrap();
        let traceback = format!("Traceback (most recent call last):\n  File \"{}\", line 3, in <module>\nZeroDivisionError: division by zero\n", py_file.display());
        let ctx = extract_error_context(&traceback, &dir).expect("expected error context");
        assert!(ctx.contains("app.py (around line 3)"));
        assert!(ctx.contains(">>> 3#"));
        assert!(ctx.contains("z = x / y"));
        let _ = fs::remove_dir_all(&dir);
    }
}
