use crate::checkpoint;
use crate::edit_engine;
use crate::token_opt;
use crate::tools::truncate_chars;
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use walkdir::WalkDir;

fn resolve_path(cwd: &str, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return PathBuf::from(cwd);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest);
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        p
    } else {
        PathBuf::from(cwd).join(p)
    }
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "build"
            | ".dart_tool"
            | ".next"
            | "dist"
            | "Pods"
            | ".gradle"
            | ".pytest_cache"
    )
}

/// Atomic Multi-Edit across 1 or multiple files in a SINGLE tool call:
/// - Validates EVERY target match in-memory first (all-or-nothing, zero partial corruption!)
/// - Automatically creates file checkpoints before writing
/// - Saves 3-5 full LLM roundtrips (tens of thousands of tokens) on real coding tasks!
pub fn exec_multi_edit(args: &Value, cwd: &str) -> Result<String, String> {
    let edits = args
        .get("edits")
        .and_then(|v| v.as_array())
        .ok_or("Missing 'edits' array: [{path, target, replacement, replace_all?}].")?;
    if edits.is_empty() {
        return Err("'edits' array must not be empty.".to_string());
    }
    if edits.len() > 60 {
        return Err("Too many edits in one call (max 60).".to_string());
    }

    let default_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");

    // Phase 1: load affected files into memory & validate all replacements sequentially
    let mut buffers: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut edit_counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut tier_notes: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for (idx, item) in edits.iter().enumerate() {
        let raw_path = item
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_path);
        if raw_path.trim().is_empty() {
            errors.push(format!("Edit #{}: missing 'path'", idx + 1));
            continue;
        }
        let target = match item.get("target").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s,
            _ => {
                errors.push(format!("Edit #{}: missing or empty 'target'", idx + 1));
                continue;
            }
        };
        let replacement = item
            .get("replacement")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let replace_all = item
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let path = resolve_path(cwd, raw_path);
        if !buffers.contains_key(&path) {
            match fs::read_to_string(&path) {
                Ok(text) => {
                    buffers.insert(path.clone(), text);
                }
                Err(e) => {
                    errors.push(format!("Edit #{} ({}): cannot read file: {e}", idx + 1, path.display()));
                    continue;
                }
            }
        }

        if let Some(buf) = buffers.get_mut(&path) {
            match edit_engine::apply_fuzzy_replace(buf, target, replacement, replace_all) {
                Ok((updated, tier, count)) => {
                    *buf = updated;
                    *edit_counts.entry(path).or_insert(0) += count;
                    if tier != "exact" {
                        tier_notes.push(format!("#{} ({tier})", idx + 1));
                    }
                }
                Err(reason) => {
                    errors.push(format!(
                        "Edit #{} ({}): {reason}",
                        idx + 1,
                        path.display()
                    ));
                    continue;
                }
            }
        }
    }

    if !errors.is_empty() {
        return Err(format!(
            "Atomic multi_edit ABORTED (0 files written) due to {} error(s):\n- {}",
            errors.len(),
            errors.join("\n- ")
        ));
    }

    // Phase 2: snapshot checkpoints & write all validated files
    let tier_suffix = if tier_notes.is_empty() {
        String::new()
    } else {
        format!(" [fuzzy tiers: {}]", tier_notes.join(", "))
    };
    let mut summary = format!(
        "Applied {} surgical edit(s) across {} file(s) atomically{tier_suffix}:\n",
        edits.len(),
        buffers.len()
    );
    let mut syntax_warnings: Vec<String> = Vec::new();
    for (path, content) in buffers {
        let cp_id = checkpoint::auto_snapshot_before_modify(&path, "auto:multi_edit");
        fs::write(&path, &content)
            .map_err(|e| format!("Failed writing '{}': {e}", path.display()))?;
        let reps = edit_counts.get(&path).copied().unwrap_or(0);
        let cp_note = cp_id.map(|id| format!(" [backup: {id}]")).unwrap_or_default();
        summary.push_str(&format!(
            "- {} ({} replacement(s), {} lines){}\n",
            path.display(),
            reps,
            content.lines().count(),
            cp_note
        ));
        if let Some(warn) = edit_engine::quick_syntax_check(&path) {
            syntax_warnings.push(warn);
        }
    }
    if !syntax_warnings.is_empty() {
        summary.push('\n');
        summary.push_str(&syntax_warnings.join("\n"));
        summary.push('\n');
    }
    Ok(summary)
}

fn exec_outline(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' for code_intel(outline).")?;
    let path = resolve_path(cwd, raw_path);
    if path.is_dir() {
        return Err(format!(
            "'{}' is a directory, not a file. Use list_dir or search_files instead of code_intel(outline).",
            path.display()
        ));
    }
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let sym_re = Regex::new(
        r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|impl|mod|class|interface|type|def|func|export\s+(?:default\s+)?(?:async\s+)?(?:function|class|interface|const|type)|@(?:app|router)\.(?:get|post|put|delete|patch|websocket)\b)",
    )
    .map_err(|e| e.to_string())?;

    let lines: Vec<&str> = content.lines().collect();
    let mut hits = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if sym_re.is_match(line) {
            hits.push(format!("  L{:>4}: {}", idx + 1, truncate_chars(line.trim(), 110)));
        }
    }
    let mut out = format!(
        "Outline of {} ({} lines, {} symbols):\n",
        path.display(),
        lines.len(),
        hits.len()
    );
    if hits.is_empty() {
        out.push_str("  (No top-level symbols matched; use read_file with start_line/end_line.)\n");
    } else {
        for h in hits.iter().take(120) {
            out.push_str(h);
            out.push('\n');
        }
    }
    Ok(out)
}

fn exec_symbol_search(args: &Value, cwd: &str, defs_only: bool) -> Result<String, String> {
    let symbol = args
        .get("symbol")
        .or_else(|| args.get("query"))
        .and_then(|v| v.as_str())
        .ok_or("Missing 'symbol' name for code_intel.")?
        .trim();
    if symbol.is_empty() {
        return Err("'symbol' must not be empty.".to_string());
    }
    let root = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(cwd, p))
        .unwrap_or_else(|| PathBuf::from(cwd));

    let escaped = regex::escape(symbol);
    let pat = if defs_only {
        format!(
            r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|class|interface|type|def|func|const|static|let|var|export\s+(?:default\s+)?(?:async\s+)?(?:function|class|interface|const|type))\s+{escaped}\b"
        )
    } else {
        format!(r"\b{escaped}\b")
    };
    let re = Regex::new(&pat).map_err(|e| e.to_string())?;

    let mut matches = Vec::new();
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !(e.file_type().is_dir() && is_ignored_dir(&name))
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let p = entry.path();
        let Ok(meta) = fs::metadata(p) else { continue };
        if meta.len() > 512 * 1024 {
            continue;
        }
        let Ok(txt) = fs::read_to_string(p) else { continue };
        let rel = p.strip_prefix(&root).unwrap_or(p).display().to_string();
        for (idx, line) in txt.lines().enumerate() {
            if re.is_match(line) {
                matches.push(format!("{rel}:{}: {}", idx + 1, truncate_chars(line.trim(), 120)));
                if matches.len() >= 55 {
                    break;
                }
            }
        }
        if matches.len() >= 55 {
            break;
        }
    }

    let label = if defs_only { "Definitions" } else { "References" };
    if matches.is_empty() {
        return Ok(format!("No {label} found for `{symbol}` under {}.", root.display()));
    }
    Ok(format!(
        "{label} for `{symbol}` ({} hit(s)):\n{}",
        matches.len(),
        matches.join("\n")
    ))
}

async fn run_verify_cmd(program: &str, cmd_args: &[&str], dir: &Path, timeout_secs: u64) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(cmd_args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("Verification command `{program}` timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed spawning `{program}`: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!(
        "Verify `{program} {}` -> Exit code: {code}\n{stdout}\n{stderr}",
        cmd_args.join(" ")
    );
    Ok(token_opt::compress_cli_output(&combined, 8_000))
}

async fn exec_verify(args: &Value, cwd: &str) -> Result<String, String> {
    let root = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(cwd, p))
        .unwrap_or_else(|| PathBuf::from(cwd));
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_lowercase();

    if root.join("Cargo.toml").is_file() {
        let sub = if mode == "check" { &["check"][..] } else { &["test"][..] };
        return run_verify_cmd("cargo", sub, &root, 120).await;
    }
    if root.join("pubspec.yaml").is_file() {
        let flutter = if cfg!(windows) {
            "flutter"
        } else if Path::new("/Users/hoangquoc/Development/flutter/bin/flutter").is_file() {
            "/Users/hoangquoc/Development/flutter/bin/flutter"
        } else {
            "flutter"
        };
        let mut out = run_verify_cmd(flutter, &["analyze", "--no-fatal-infos"], &root, 90).await?;
        if mode != "check" && root.join("test").is_dir() {
            let t = run_verify_cmd(flutter, &["test"], &root, 120).await?;
            out.push_str("\n\n");
            out.push_str(&t);
        }
        return Ok(out);
    }
    if root.join("pyproject.toml").is_file() || root.join("pytest.ini").is_file() || root.join("tests").is_dir() {
        let venv_pytest = if cfg!(windows) {
            root.join(".venv").join("Scripts").join("pytest.exe")
        } else {
            root.join(".venv").join("bin").join("pytest")
        };
        let bin = if venv_pytest.is_file() {
            venv_pytest.display().to_string()
        } else {
            "pytest".to_string()
        };
        return run_verify_cmd(&bin, &["-q"], &root, 120).await;
    }
    if root.join("package.json").is_file() {
        let sub = if mode == "check" {
            &["run", "build"][..]
        } else {
            &["test", "--", "--watchAll=false"][..]
        };
        return run_verify_cmd("npm", sub, &root, 120).await;
    }
    if root.join("go.mod").is_file() {
        let sub = if mode == "check" { &["vet", "./..."][..] } else { &["test", "./..."][..] };
        return run_verify_cmd("go", sub, &root, 120).await;
    }
    Err(format!(
        "Could not auto-detect project toolchain in '{}'. Use run_command directly.",
        root.display()
    ))
}

async fn exec_git_diff_summary(args: &Value, cwd: &str) -> Result<String, String> {
    let root = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(cwd, p))
        .unwrap_or_else(|| PathBuf::from(cwd));
    let st = run_verify_cmd("git", &["status", "--short"], &root, 15).await?;
    let stat = run_verify_cmd("git", &["diff", "--stat"], &root, 15).await?;
    let diff = run_verify_cmd("git", &["diff", "--unified=2"], &root, 15).await?;
    Ok(truncate_chars(
        &format!("{st}\n{stat}\n{diff}"),
        10_000,
    ))
}

pub async fn exec_code_intel(args: &Value, cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("outline")
        .trim()
        .to_lowercase();
    if let Some(op) = crate::lsp::LspOp::from_action(&action) {
        let raw_path = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .and_then(|v| v.as_str())
            .ok_or("Missing 'path' for LSP query")?;
        let file_path = resolve_path(cwd, raw_path);
        let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1).max(1);
        let col = args.get("col").or_else(|| args.get("character")).and_then(|v| v.as_u64()).unwrap_or(1).max(1);
        let ws = PathBuf::from(cwd);
        return crate::lsp::exec_lsp_query(op, &file_path, &ws, line, col).await;
    }
    match action.as_str() {
        "outline" => exec_outline(args, cwd),
        "find_def" => exec_symbol_search(args, cwd, true),
        "find_refs" => exec_symbol_search(args, cwd, false),
        "verify" => exec_verify(args, cwd).await,
        "git_diff_summary" => exec_git_diff_summary(args, cwd).await,
        _ => Err(format!(
            "Unsupported code_intel action '{action}'. Use: outline, find_def, find_refs, verify, git_diff_summary, lsp_def, lsp_refs, lsp_impl, lsp_hover, lsp_diagnostics."
        )),
    }
}
