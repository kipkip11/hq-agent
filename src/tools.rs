use crate::mcp::McpManager;
use crate::providers::{LlmImageAttachment, LlmToolDef};
use crate::storage::Storage;
use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use walkdir::WalkDir;

const MAX_TOOL_OUTPUT_CHARS: usize = 24_000;

pub fn builtin_tool_defs() -> Vec<LlmToolDef> {
    vec![
        LlmToolDef {
            name: "read_file".to_string(),
            description: "Read text contents of a file with optional 1-indexed line range.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path (absolute or relative to workspace cwd)" },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line (inclusive)" }
                },
                "required": ["path"]
            }),
        },
        LlmToolDef {
            name: "write_file".to_string(),
            description: "Create or overwrite a file with UTF-8 content (creates parent directories automatically).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Destination file path" },
                    "content": { "type": "string", "description": "Full text content to write" }
                },
                "required": ["path", "content"]
            }),
        },
        LlmToolDef {
            name: "edit_file".to_string(),
            description: "Perform an exact surgical text replacement inside an existing file.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to file to edit" },
                    "target": { "type": "string", "description": "Exact existing text to replace" },
                    "replacement": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default false)" }
                },
                "required": ["path", "target", "replacement"]
            }),
        },
        LlmToolDef {
            name: "list_dir".to_string(),
            description: "List files and directories under a path (skips .git, node_modules, target, .venv, build).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory path (defaults to workspace cwd)" },
                    "max_depth": { "type": "integer", "description": "Maximum recursion depth (1..4, default 2)" }
                }
            }),
        },
        LlmToolDef {
            name: "search_files".to_string(),
            description: "Fast regex search across text files in a directory tree.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regex or literal pattern to search for" },
                    "path": { "type": "string", "description": "Directory or file to search (defaults to cwd)" },
                    "max_results": { "type": "integer", "description": "Max matching lines to return (default 60)" }
                },
                "required": ["pattern"]
            }),
        },
        LlmToolDef {
            name: "run_command".to_string(),
            description: "Run a shell command in the workspace and return stdout, stderr, and exit code.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command line to execute" },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "timeout_secs": { "type": "integer", "description": "Timeout in seconds (default 60, max 300)" }
                },
                "required": ["command"]
            }),
        },
        LlmToolDef {
            name: "web_fetch".to_string(),
            description: "Fetch readable text content from an HTTP/HTTPS URL.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP or HTTPS URL to fetch" },
                    "max_chars": { "type": "integer", "description": "Maximum characters to return (default 12000)" }
                },
                "required": ["url"]
            }),
        },
        LlmToolDef {
            name: "memory_read".to_string(),
            description: "Read saved long-term memory entries from HQ Agent persistent SQLite store.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional substring filter on memory keys" }
                }
            }),
        },
        LlmToolDef {
            name: "memory_write".to_string(),
            description: "Save or update a persistent long-term memory fact by key.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Unique memory key (e.g. 'project.deploy_url')" },
                    "value": { "type": "string", "description": "Fact/value to remember" }
                },
                "required": ["key", "value"]
            }),
        },
        LlmToolDef {
            name: "list_skills".to_string(),
            description: "List installed local agent skills (~/.agents/skills) or read a specific skill's SKILL.md.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Optional skill directory name to read its SKILL.md" }
                }
            }),
        },
    ]
}

pub fn tool_needs_permission(tool_name: &str) -> bool {
    matches!(tool_name, "run_command" | "write_file" | "edit_file")
}

pub fn tool_kind(tool_name: &str) -> &'static str {
    match tool_name {
        "read_file" | "list_dir" | "search_files" | "memory_read" | "list_skills" => "read",
        "write_file" | "edit_file" | "memory_write" => "edit",
        "run_command" => "execute",
        "web_fetch" => "fetch",
        _ => "other",
    }
}

pub fn tool_display_title(tool_name: &str, args: &Value) -> String {
    match tool_name {
        "run_command" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            format!("Run: {}", truncate_chars(cmd, 72))
        }
        "read_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            format!("Read: {}", short_path(p))
        }
        "write_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            format!("Write: {}", short_path(p))
        }
        "edit_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            format!("Edit: {}", short_path(p))
        }
        "search_files" => {
            let pat = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            format!("Search: {}", truncate_chars(pat, 50))
        }
        "list_dir" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            format!("List: {}", short_path(p))
        }
        "web_fetch" => {
            let u = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            format!("Fetch: {}", truncate_chars(u, 60))
        }
        _ => tool_name.to_string(),
    }
}

fn short_path(p: &str) -> String {
    let trimmed = p.trim();
    if trimmed.len() <= 56 {
        return trimmed.to_string();
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| format!("…/{n}"))
        .unwrap_or_else(|| truncate_chars(trimmed, 56))
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn resolve_path(cwd: &str, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return PathBuf::from(cwd);
    }
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        PathBuf::from(cwd).join(expanded)
    }
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | "target" | ".venv" | "venv" | "__pycache__" | "build" | ".dart_tool" | ".next" | "dist"
    )
}

pub async fn execute_tool(
    name: &str,
    args: &Value,
    cwd: &str,
    storage: &Storage,
    http: &reqwest::Client,
    mcp: &McpManager,
) -> Result<String, String> {
    if name.starts_with("mcp__") {
        let out = mcp.call_tool(name, args.clone()).await?;
        return Ok(truncate_chars(&out, MAX_TOOL_OUTPUT_CHARS));
    }

    let raw_out = match name {
        "read_file" => exec_read_file(args, cwd),
        "write_file" => exec_write_file(args, cwd),
        "edit_file" => exec_edit_file(args, cwd),
        "list_dir" => exec_list_dir(args, cwd),
        "search_files" => exec_search_files(args, cwd),
        "run_command" => exec_run_command(args, cwd).await,
        "web_fetch" => exec_web_fetch(args, http).await,
        "memory_read" => exec_memory_read(args, storage),
        "memory_write" => exec_memory_write(args, storage),
        "list_skills" => exec_list_skills(args, cwd),
        _ => Err(format!("Unknown tool: {name}")),
    }?;
    Ok(truncate_chars(&raw_out, MAX_TOOL_OUTPUT_CHARS))
}

fn exec_read_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path'")?;
    let path = resolve_path(cwd, raw_path);
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = args
        .get("start_line")
        .and_then(|v| v.as_u64())
        .map(|n| n.max(1) as usize)
        .unwrap_or(1);
    let end = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or_else(|| (start + 399).min(total.max(1)));

    if total == 0 {
        return Ok(format!("File '{}' is empty (0 lines).", path.display()));
    }
    let s_idx = (start - 1).min(total);
    let e_idx = end.min(total);
    let mut out = format!("File: {} (lines {}-{} of {})\n", path.display(), start, e_idx, total);
    for (idx, line) in lines[s_idx..e_idx].iter().enumerate() {
        out.push_str(&format!("{:>5}: {}\n", s_idx + idx + 1, line));
    }
    Ok(out)
}

fn exec_write_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path'")?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'content'")?;
    let path = resolve_path(cwd, raw_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating parent dir: {e}"))?;
    }
    fs::write(&path, content).map_err(|e| format!("Failed writing '{}': {e}", path.display()))?;
    Ok(format!(
        "Wrote {} bytes ({} lines) to {}",
        content.len(),
        content.lines().count(),
        path.display()
    ))
}

fn exec_edit_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path'")?;
    let target = args
        .get("target")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'target'")?;
    let replacement = args
        .get("replacement")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'replacement'")?;
    let replace_all = args
        .get("replace_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if target.is_empty() {
        return Err("'target' must not be empty".to_string());
    }
    let path = resolve_path(cwd, raw_path);
    let original = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let count = original.matches(target).count();
    if count == 0 {
        return Err(format!("Target text not found in '{}'", path.display()));
    }
    let updated = if replace_all {
        original.replace(target, replacement)
    } else {
        original.replacen(target, replacement, 1)
    };
    fs::write(&path, &updated).map_err(|e| format!("Failed saving '{}': {e}", path.display()))?;
    Ok(format!(
        "Edited {} (replaced {} of {} match(es))",
        path.display(),
        if replace_all { count } else { 1 },
        count
    ))
}

fn exec_list_dir(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 4) as usize)
        .unwrap_or(2);
    let root = resolve_path(cwd, raw_path);
    if !root.exists() {
        return Err(format!("Path does not exist: {}", root.display()));
    }

    let mut lines = Vec::new();
    let walker = WalkDir::new(&root)
        .max_depth(max_depth)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !(e.file_type().is_dir() && is_ignored_dir(&name))
        });

    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .display()
            .to_string();
        let suffix = if entry.file_type().is_dir() { "/" } else { "" };
        lines.push(format!("{rel}{suffix}"));
        if lines.len() >= 300 {
            lines.push("… (truncated at 300 entries)".to_string());
            break;
        }
    }
    if lines.is_empty() {
        return Ok(format!("Directory '{}' is empty.", root.display()));
    }
    Ok(format!("Directory: {}\n{}", root.display(), lines.join("\n")))
}

fn exec_search_files(args: &Value, cwd: &str) -> Result<String, String> {
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'pattern'")?;
    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let max_results = args
        .get("max_results")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 200) as usize)
        .unwrap_or(60);

    let re = Regex::new(pattern).or_else(|_| Regex::new(&regex::escape(pattern)))
        .map_err(|e| format!("Invalid regex: {e}"))?;
    let root = resolve_path(cwd, raw_path);

    let mut hits = Vec::new();
    let walker = WalkDir::new(&root)
        .max_depth(8)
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
        if let Ok(meta) = entry.metadata() {
            if meta.len() > 2 * 1024 * 1024 {
                continue;
            }
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let rel = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .display()
            .to_string();
        for (idx, line) in content.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{rel}:{}: {}", idx + 1, truncate_chars(line.trim(), 160)));
                if hits.len() >= max_results {
                    hits.push(format!("… (reached max_results={max_results})"));
                    return Ok(hits.join("\n"));
                }
            }
        }
    }

    if hits.is_empty() {
        return Ok(format!("No matches found for '{}' in {}", pattern, root.display()));
    }
    Ok(hits.join("\n"))
}

async fn exec_run_command(args: &Value, cwd: &str) -> Result<String, String> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'command'")?;
    let eff_cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(cwd, p))
        .unwrap_or_else(|| PathBuf::from(cwd));
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(5, 300))
        .unwrap_or(60);

    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut c = Command::new("cmd.exe");
        c.args(["/d", "/c", command]);
        c.creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-lc", command]);
        c
    };

    cmd.current_dir(&eff_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("Command timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed executing command: {e}"))?;

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut report = format!("Exit code: {code}\n");
    if !stdout.trim().is_empty() {
        report.push_str("--- STDOUT ---\n");
        report.push_str(&stdout);
        if !stdout.ends_with('\n') {
            report.push('\n');
        }
    }
    if !stderr.trim().is_empty() {
        report.push_str("--- STDERR ---\n");
        report.push_str(&stderr);
        if !stderr.ends_with('\n') {
            report.push('\n');
        }
    }
    Ok(report)
}

async fn exec_web_fetch(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'url'")?
        .trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Only http:// and https:// URLs are allowed".to_string());
    }
    let max_chars = args
        .get("max_chars")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(500, 24_000) as usize)
        .unwrap_or(12_000);

    let resp = http
        .get(url)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|e| format!("web_fetch failed: {e}"))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let body = resp.text().await.map_err(|e| e.to_string())?;
    let cleaned = if content_type.contains("html") {
        strip_html(&body)
    } else {
        body
    };
    Ok(format!(
        "URL: {url}\nStatus: {status}\n\n{}",
        truncate_chars(&cleaned, max_chars)
    ))
}

fn strip_html(html: &str) -> String {
    let script_re = Regex::new(r"(?is)<(script|style|noscript)[^>]*>.*?</(script|style|noscript)>").ok();
    let tag_re = Regex::new(r"(?s)<[^>]+>").ok();
    let ws_re = Regex::new(r"[ \t\r\f\v]+").ok();
    let nl_re = Regex::new(r"\n{3,}").ok();

    let mut s = html.to_string();
    if let Some(re) = script_re {
        s = re.replace_all(&s, " ").to_string();
    }
    if let Some(re) = tag_re {
        s = re.replace_all(&s, "\n").to_string();
    }
    if let Some(re) = ws_re {
        s = re.replace_all(&s, " ").to_string();
    }
    if let Some(re) = nl_re {
        s = re.replace_all(&s, "\n\n").to_string();
    }
    s.trim().to_string()
}

fn exec_memory_read(args: &Value, storage: &Storage) -> Result<String, String> {
    let q = args.get("query").and_then(|v| v.as_str());
    let rows = storage.memory_read(q)?;
    if rows.is_empty() {
        return Ok("No matching memory entries found.".to_string());
    }
    let mut out = String::new();
    for (k, v, ts) in rows {
        out.push_str(&format!("- [{k}] ({ts}): {v}\n"));
    }
    Ok(out)
}

fn exec_memory_write(args: &Value, storage: &Storage) -> Result<String, String> {
    let key = args.get("key").and_then(|v| v.as_str()).ok_or("Missing 'key'")?;
    let value = args
        .get("value")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'value'")?;
    storage.memory_write(key, value)?;
    Ok(format!("Saved memory key '{key}'."))
}

fn exec_list_skills(args: &Value, cwd: &str) -> Result<String, String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let skills_root = home.join(".agents").join("skills");
    if let Some(name) = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = skills_root.join(name).join("SKILL.md");
        if p.is_file() {
            let content = fs::read_to_string(&p).map_err(|e| e.to_string())?;
            return Ok(truncate_chars(&content, 16_000));
        }
        return Err(format!("Skill '{name}' not found at {}", p.display()));
    }

    let mut out = Vec::new();
    let agents_md = PathBuf::from(cwd).join("AGENTS.md");
    if agents_md.is_file() {
        out.push(format!("Workspace AGENTS.md: {}", agents_md.display()));
    }
    if skills_root.is_dir() {
        if let Ok(entries) = fs::read_dir(&skills_root) {
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().join("SKILL.md").is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            for n in names {
                out.push(format!("- {n}"));
            }
        }
    }
    if out.is_empty() {
        return Ok("No local skills found in ~/.agents/skills.".to_string());
    }
    Ok(out.join("\n"))
}

pub fn build_workspace_context(cwd: &str, load_skills: bool) -> String {
    let mut ctx = format!(
        "Môi trường thực thi:\n- OS: {} ({})\n- Workspace CWD: {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cwd
    );
    if load_skills {
        let agents_md = PathBuf::from(cwd).join("AGENTS.md");
        if agents_md.is_file() {
            if let Ok(text) = fs::read_to_string(&agents_md) {
                let snippet = truncate_chars(text.trim(), 4000);
                if !snippet.is_empty() {
                    ctx.push_str("\n[Workspace AGENTS.md]\n");
                    ctx.push_str(&snippet);
                    ctx.push('\n');
                }
            }
        }
    }
    ctx
}

/// Detect local image file paths embedded by Gateway attachment prompts and encode them for Vision APIs.
pub fn extract_attached_images(prompt: &str) -> Vec<LlmImageAttachment> {
    let mut images = Vec::new();
    let re = Regex::new(r"((?:/|[A-Za-z]:\\)[^\s\r\n\)\]]+\.(?:png|jpg|jpeg|webp|gif))").ok();
    let Some(re) = re else {
        return images;
    };
    let mut seen = Vec::new();
    for cap in re.captures_iter(prompt) {
        if images.len() >= 4 {
            break;
        }
        let raw_path = cap[1].trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':' | '"' | '\''));
        if seen.iter().any(|s| s == raw_path) {
            continue;
        }
        let path = Path::new(raw_path);
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > 5 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_lowercase();
        let mime = match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            _ => "image/png",
        };
        seen.push(raw_path.to_string());
        images.push(LlmImageAttachment {
            mime_type: mime.to_string(),
            base64_data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    images
}
