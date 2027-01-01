use crate::analyzer;
use crate::bridge;
use crate::browser::BrowserManager;
use crate::checkpoint;
use crate::code_intel;
use crate::config::HqAgentConfig;
use crate::data_lab;
use crate::design_studio;
use crate::desktop;
use crate::docs;
use crate::edit_engine;
use crate::mcp::McpManager;
use crate::media;
use crate::network_ops;
use crate::office_cli;
use crate::planner;
use crate::plugins;
use crate::process_mgr::ProcessManager;
use crate::providers::{LlmImageAttachment, LlmToolDef};
use crate::py_worker;
use crate::reports;
use crate::scheduler;
use crate::skills;
use crate::storage::Storage;
use crate::subagent;
use crate::token_opt;
use crate::verifier;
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
            description: "Read text contents of a file with optional 1-indexed line range. Set hashline=true to prefix lines with 3-char anchor hashes (`42#K7M| <code>`) for stale-safe editing via edit_file(start_ref/end_ref).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path (absolute or relative to workspace cwd)" },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line (inclusive)" },
                    "hashline": { "type": "boolean", "description": "Optional: prefix each line with deterministic anchor hash `line#HASH|` for reliable edit_file anchoring" }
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
            description: "Surgical edit inside an existing file (auto-creates backup checkpoint + instant syntax guard). Supports two modes: (1) 4-tier fuzzy search/replace using `target` (exact -> whitespace -> indent -> unique fuzzy), or (2) stale-safe Hashline anchor mode using `start_ref` (+ optional `end_ref`) copied from `read_file(hashline=true)`.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to file to edit" },
                    "target": { "type": "string", "description": "Existing text to replace (exact, whitespace/indent tolerant, or unique fuzzy). Omit when using start_ref." },
                    "replacement": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default false)" },
                    "start_ref": { "type": "string", "description": "Optional Hashline start anchor (e.g. '42#K7M') from read_file(hashline=true)" },
                    "end_ref": { "type": "string", "description": "Optional Hashline inclusive end anchor (e.g. '45#P2Q'); defaults to start_ref line" }
                },
                "required": ["path", "replacement"]
            }),
        },
        LlmToolDef {
            name: "multi_edit".to_string(),
            description: "Atomic batch surgical edit across 1 or multiple files in ONE call (validates all targets first -> 0 partial corruption, auto-creates backup checkpoints, saves 3-5x LLM turns).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional default file path if omitted inside individual edit items" },
                    "edits": {
                        "type": "array",
                        "description": "Ordered list of surgical edits",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "target": { "type": "string" },
                                "replacement": { "type": "string" },
                                "replace_all": { "type": "boolean" }
                            },
                            "required": ["target", "replacement"]
                        }
                    }
                },
                "required": ["edits"]
            }),
        },
        LlmToolDef {
            name: "code_intel".to_string(),
            description: "Fast Rust code intelligence, LSP semantic navigation & verification: outline, find_def, find_refs, verify, git_diff_summary, plus real stdio LSP queries (lsp_def, lsp_refs, lsp_impl, lsp_hover, lsp_diagnostics with 1-based line/col).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["outline", "find_def", "find_refs", "verify", "git_diff_summary", "lsp_def", "lsp_refs", "lsp_impl", "lsp_hover", "lsp_diagnostics"] },
                    "path": { "type": "string", "description": "File path (outline / LSP) or project directory" },
                    "symbol": { "type": "string", "description": "Symbol name (find_def / find_refs)" },
                    "line": { "type": "integer", "description": "1-based line number (for LSP queries)" },
                    "col": { "type": "integer", "description": "1-based column number (for LSP queries)" },
                    "mode": { "type": "string", "enum": ["auto", "check", "test"], "description": "Verify mode (default auto)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "tool_search".to_string(),
            description: "Dynamically activate on-demand specialized toolsets (desktop, browser, reports, data, media_bridges, skills_plugins, automation, all) or search tools by keyword. Keeps base token usage minimal.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "enable_groups": { "type": "array", "items": { "type": "string" }, "description": "Toolset IDs to enable immediately" },
                    "query": { "type": "string", "description": "Keyword to search & auto-enable matching toolsets" }
                }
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
            description: "Run a shell command in the workspace (default local) or inside a Docker container / remote SSH host, returning stdout, stderr, and exit code. For long-running web servers/daemons, use process_manage(action='start') instead of running foreground here.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command line to execute" },
                    "cwd": { "type": "string", "description": "Optional working directory (for local backend)" },
                    "timeout_secs": { "type": "integer", "description": "Timeout in seconds (default 60, max 300)" },
                    "backend": { "type": "string", "enum": ["local", "docker", "ssh"], "description": "Optional execution backend (default 'local')" },
                    "target": { "type": "string", "description": "Container name/ID (for docker) or user@host (for ssh)" }
                },
                "required": ["command"]
            }),
        },
        LlmToolDef {
            name: "process_manage".to_string(),
            description: "Manage long-running background processes/dev servers: start, list, logs, send_input, stop.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "list", "logs", "send_input", "stop"] },
                    "command": { "type": "string", "description": "Shell command (for start)" },
                    "cwd": { "type": "string", "description": "Working directory (for start)" },
                    "id": { "type": "string", "description": "Process ID (for logs, send_input, stop)" },
                    "input": { "type": "string", "description": "Text to send to stdin (for send_input)" },
                    "tail": { "type": "integer", "description": "Number of recent log lines (default 80)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "desktop_control".to_string(),
            description: "Full Cross-OS Desktop CUA (macOS agent-desktop headless AX Tree with STALE_REF guard + Quartz, Windows UIAutomation, Ubuntu xdotool/wmctrl): status, system_info, screenshot (Vision), snapshot (AX/UIA tree), list_windows, focus_window, click, click_xy, double_click, right_click, type (Unicode-safe), set_value (AX ref), press, hotkey, scroll, open_app, clipboard_read, clipboard_write.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "system_info", "screenshot", "snapshot", "list_windows", "focus_window", "click", "click_xy", "double_click", "right_click", "type", "set_value", "press", "hotkey", "scroll", "open_app", "clipboard_read", "clipboard_write"] },
                    "app": { "type": "string", "description": "Application/window name (for snapshot, focus_window, open_app)" },
                    "ref": { "type": "string", "description": "Accessibility ref (e.g. @snap:e5) or Windows UIA control name" },
                    "target": { "type": "string", "description": "Target window/control name" },
                    "interactive_only": { "type": "boolean", "description": "Only return interactive AX elements in agent-desktop snapshot (-i)" },
                    "x": { "type": "integer", "description": "Screen X coordinate (for click/click_xy/double_click/right_click/scroll)" },
                    "y": { "type": "integer", "description": "Screen Y coordinate" },
                    "delta": { "type": "integer", "description": "Scroll wheel lines (positive up, negative down)" },
                    "text": { "type": "string", "description": "Text to type, set_value, or copy to clipboard" },
                    "key": { "type": "string", "description": "Key or hotkey chord (e.g. Return, cmd+c, ctrl+s, alt+tab)" },
                    "include_hidden": { "type": "boolean", "description": "Include hidden windows in list_windows (default false)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "web_search".to_string(),
            description: "Search the web, GitHub, Reddit, or YouTube (uses agent-reach if installed, or pure-Rust web search fallback).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "channel": { "type": "string", "description": "Optional channel: web, github, youtube, reddit (default web)" }
                },
                "required": ["query"]
            }),
        },
        LlmToolDef {
            name: "web_fetch".to_string(),
            description: "Fetch readable Markdown/text or structured CSS-extracted data from an HTTP/HTTPS URL. Supports pure-Rust HTTP, Obscura headless Rust browser (engine='obscura' for JS-heavy/SPA sites with 0 MB idle RAM), and on-demand Scrapling adaptive extractor (engine='scrapling'|'scrapling_dynamic' with CSS selector & adaptive=true).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP or HTTPS URL to fetch" },
                    "engine": { "type": "string", "enum": ["auto", "http", "obscura", "scrapling", "scrapling_dynamic"], "description": "Extraction engine (default 'auto'; use 'obscura' for JavaScript/SPA pages, 'scrapling' for adaptive CSS selector extraction)" },
                    "selector": { "type": "string", "description": "Optional CSS selector to wait for (obscura) or extract (scrapling)" },
                    "adaptive": { "type": "boolean", "description": "Enable Scrapling adaptive selector memory to survive DOM changes (default false)" },
                    "max_chars": { "type": "integer", "description": "Maximum characters to return (default 12000)" }
                },
                "required": ["url"]
            }),
        },
        LlmToolDef {
            name: "ask_user".to_string(),
            description: "Ask the user a concise clarifying question or present explicit options and IMMEDIATELY end the current turn so the user can reply. Use ONLY when genuine user choice, preference, confirmation, or missing secret is needed.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "Clear, concise question for the user" },
                    "options": { "type": "array", "items": { "type": "string" }, "description": "Optional list of choices for the user to pick from" },
                    "context": { "type": "string", "description": "Optional brief context explaining why the decision is needed" }
                },
                "required": ["question"]
            }),
        },
        LlmToolDef {
            name: "memory_read".to_string(),
            description: "Read saved long-term memory facts AND auto-recorded cross-session/cross-model work episodes (FTS5 search) from HQ Agent persistent SQLite store.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional search query for memory keys and FTS5 episodic work history" },
                    "include_episodes": { "type": "boolean", "description": "Include auto-recorded work episodes across sessions/models (default true)" },
                    "limit": { "type": "integer", "description": "Max episodes to return (default 8)" }
                }
            }),
        },
        LlmToolDef {
            name: "memory_write".to_string(),
            description: "Save or update persistent long-term memory, user profile traits, OR Hindsight typed memory (`scope='world_fact'|'experience'|'observation'|'mental_model'`).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Unique memory key (e.g. 'user.preference.style' or 'repo.build.cmd')" },
                    "value": { "type": "string", "description": "Fact, lesson learned, or synthesized mental model statement" },
                    "scope": { "type": "string", "description": "Optional: memory (default), user_profile, world_fact, experience, observation, mental_model" },
                    "topic": { "type": "string", "description": "Optional topic tag for Hindsight typed memory" },
                    "category": { "type": "string", "description": "Optional category for user_profile" }
                },
                "required": ["key", "value"]
            }),
        },
        LlmToolDef {
            name: "handoff_manager".to_string(),
            description: "ai-memory-style cross-agent typed handoff protocol (single-claim ownership): create, claim, complete, or list handoffs between HQ Agent, Hermes, DeepSeek Harness, and Antigravity.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "claim", "complete", "list"] },
                    "id": { "type": "string", "description": "Handoff ID (for claim / complete)" },
                    "to_agent": { "type": "string", "description": "Target agent (e.g. 'hermes', 'antigravity', 'harness', 'any')" },
                    "owner": { "type": "string", "description": "Claiming agent identity (for claim)" },
                    "summary": { "type": "string", "description": "Current state and what remains" },
                    "failed_approaches": { "type": "string", "description": "Approaches already tried that failed" },
                    "open_questions": { "type": "string", "description": "Open questions or blockers" },
                    "transcript_ref": { "type": "string", "description": "Optional session/log reference" },
                    "status": { "type": "string", "description": "Optional filter for list: open, claimed, completed" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "session_search".to_string(),
            description: "Search past HQ Agent conversation history across all SQLite sessions to recall prior solutions and context.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keyword or phrase to search in past conversations" },
                    "limit": { "type": "integer", "description": "Max hits (default 15)" }
                },
                "required": ["query"]
            }),
        },
        LlmToolDef {
            name: "skill_manager".to_string(),
            description: "Self-learning Skill Studio across hq_skills, ~/.agents/skills, and ~/.hermes/skills (490+ skills): list, search, read, create, edit, delete, install_github, search_hub, audit, lint, read_soul, write_soul.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "search", "read", "create", "edit", "delete", "install_github", "search_hub", "audit", "lint", "read_soul", "write_soul"] },
                    "name": { "type": "string", "description": "Skill slug/name" },
                    "query": { "type": "string", "description": "Search keyword (for search / search_hub)" },
                    "source": { "type": "string", "description": "Optional filter: hq, agents, hermes (for list)" },
                    "description": { "type": "string", "description": "Short skill description (for create/edit)" },
                    "content": { "type": "string", "description": "Full Markdown SKILL.md instructions (or SOUL.md text)" },
                    "url": { "type": "string", "description": "GitHub repo or raw SKILL.md URL (for install_github)" },
                    "force": { "type": "boolean", "description": "Override security audit warning if explicitly trusted" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "browser_control".to_string(),
            description: "Native Rust CDP Browser & Full-Stack UI Auditor (inspired by agent-browser + chrome-devtools-mcp): audit_page (console, JS exceptions, network, culprits w/ selectors & computed styles, contrast, responsive matrix, dark mode, screenshot), audit_diff (before/after metric + pixel diff PNG), inspect_styles, snapshot_a11y (compact AXTree), verify_flow (E2E steps w/ covered/hidden click checks), open, navigate, snapshot_dom, click, type, extract_text, eval_js, screenshot, upload_file, handle_dialog, get_cookies, set_cookie, download_wait, tabs, list_profiles, close.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["audit_page", "audit_diff", "inspect_styles", "snapshot_a11y", "verify_flow", "open", "navigate", "snapshot_dom", "click", "type", "extract_text", "eval_js", "screenshot", "upload_file", "handle_dialog", "get_cookies", "set_cookie", "download_wait", "tabs", "list_profiles", "close"] },
                    "url": { "type": "string", "description": "Target URL (for audit_page/audit_diff/open/navigate/set_cookie)" },
                    "viewport": { "type": "string", "enum": ["desktop", "tablet", "mobile", "matrix"], "description": "Viewport preset ('matrix' audits 1440x900 + 768x1024 + 390x844 in one call)" },
                    "dark_mode": { "type": "boolean", "description": "Emulate prefers-color-scheme: dark during audit_page" },
                    "save_baseline": { "type": "string", "description": "Save audit snapshot under this baseline ID for before/after diffing" },
                    "baseline_id": { "type": "string", "description": "Baseline ID to compare against in audit_diff / compare_baseline" },
                    "steps": { "type": "array", "description": "Ordered E2E flow steps for verify_flow: [{action: navigate|click|type|wait_ms|assert_text|assert_visible, url?, selector?, text?, submit?, ms?}]" },
                    "screenshot": { "type": "boolean", "description": "Capture PNG screenshot during audit_page (default true)" },
                    "profile": { "type": "string", "description": "Optional persistent browser profile name (e.g. 'default', 'work') to preserve cookies & logins across sessions" },
                    "index": { "type": "integer", "description": "Element index from snapshot_dom (for click/type/upload_file)" },
                    "selector": { "type": "string", "description": "CSS selector (for click/type/extract_text/upload_file)" },
                    "text": { "type": "string", "description": "Text to type into input (for type)" },
                    "file_path": { "type": "string", "description": "Local file path to upload (for upload_file)" },
                    "accept": { "type": "boolean", "description": "Accept (true) or dismiss (false) JS alert/confirm dialog" },
                    "prompt_text": { "type": "string", "description": "Optional prompt response text (for handle_dialog)" },
                    "cookie_name": { "type": "string", "description": "Cookie name (for set_cookie)" },
                    "cookie_value": { "type": "string", "description": "Cookie value (for set_cookie)" },
                    "domain": { "type": "string", "description": "Optional cookie domain (for set_cookie)" },
                    "wait_ms": { "type": "integer", "description": "Optional wait time in ms (for navigate/download_wait)" },
                    "submit": { "type": "boolean", "description": "Submit form / press Enter after typing" },
                    "expression": { "type": "string", "description": "JavaScript expression to evaluate (for eval_js)" },
                    "headed": { "type": "boolean", "description": "Show visible browser window instead of headless (default false)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "checkpoint_manager".to_string(),
            description: "Manage automatic & manual file checkpoints for safe rollback (write_file/edit_file auto-snapshot existing files before modifying): list, create, restore, delete.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "restore", "delete"] },
                    "id": { "type": "string", "description": "Checkpoint ID (for restore/delete)" },
                    "path": { "type": "string", "description": "File path (for create or filter in list)" },
                    "target_path": { "type": "string", "description": "Optional alternative restore destination path" },
                    "reason": { "type": "string", "description": "Short label/reason for manual checkpoint" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "project_analyzer".to_string(),
            description: "Ultra-fast pure-Rust codebase & project analyzer (Repomix + Aider RepoMap + Tokei + Graphify Knowledge Graph): overview, repomap, graph_map (God Nodes, Communities, Circular Deps + existing graphify-out/), impact_trace (3-hop Blast Radius for target file/module), dependencies (manifests + secret scan), git_insights, pack_context.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["overview", "repomap", "graph_map", "impact_trace", "dependencies", "git_insights", "pack_context"] },
                    "path": { "type": "string", "description": "Project root directory (default current workspace)" },
                    "target": { "type": "string", "description": "Target file path or module name (for impact_trace / blast radius)" },
                    "max_depth": { "type": "integer", "description": "Directory tree depth for overview (default 3)" },
                    "max_files": { "type": "integer", "description": "Max source files for repomap/graph_map (default 40/600)" },
                    "extensions": { "type": "array", "items": { "type": "string" }, "description": "Optional file extensions filter for pack_context (e.g. ['rs','py'])" },
                    "output_path": { "type": "string", "description": "Optional output file path for pack_context" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "document_reader".to_string(),
            description: "Universal Document-to-Markdown Reader (MarkItDown + Docling + faster-whisper): reads PDF, Word (.docx), Excel (.xlsx/.xls/.csv/.tsv), PowerPoint (.pptx + notes), Audio/Video transcripts (.mp3/.wav/.m4a/.mp4), HTML, JSON/YAML/TOML, ZIP, and Images (Vision).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to local document/file" },
                    "start_page": { "type": "integer", "description": "1-based start page for PDF (default 1)" },
                    "end_page": { "type": "integer", "description": "1-based end page for PDF (default auto)" },
                    "sheet": { "type": "string", "description": "Specific Excel sheet name" },
                    "max_chars": { "type": "integer", "description": "Max output characters (default 20000)" }
                },
                "required": ["path"]
            }),
        },
        LlmToolDef {
            name: "report_generator".to_string(),
            description: "Executive Multi-Format Report & Chart Studio (Design Studio Theme + OfficeCLI QA): generates publication-ready HTML, A4 Unicode PDF (Chrome CDP), styled Word (.docx with cover, KPI cards, inline markdown bold/italic, styled tables, headers/footers & page numbers), formula-driven Excel (.xlsx with live SUM/AVERAGE/custom formulas, number formats, freeze panes, auto-filter, native charts & print setup), 16:9 widescreen PowerPoint (.pptx with 8 curated layouts: cover/section/kpi_cards/two_column/table/content_image/content/closing + speaker notes), and Vietnamese-safe high-DPI charts ('chart' -> PNG returned to Vision). Automatically validates via OfficeCLI when installed; set auto_preview=true to render PNG via [HQ_VISION_IMAGE] for visual self-critique.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["html", "pdf", "docx", "xlsx", "pptx", "chart"] },
                    "title": { "type": "string", "description": "Report or chart title" },
                    "subtitle": { "type": "string", "description": "Optional subtitle" },
                    "author": { "type": "string", "description": "Optional author label" },
                    "theme": { "type": "string", "description": "Optional HQ Design Studio theme id (e.g. corporate-executive, stripe-fintech, apple-liquid-glass, linear-precision, vietnamese-modern-saas, vietnamese-heritage, healthcare-trust, edtech-friendly)" },
                    "auto_preview": { "type": "boolean", "description": "If true and OfficeCLI is installed, render generated docx/xlsx/pptx to PNG via [HQ_VISION_IMAGE] for visual QA" },
                    "content": { "type": "string", "description": "Full Markdown body (supports bold/italic/code, blockquotes, lists, tables, ```mermaid blocks, and ![caption](/path/to/chart.png))" },
                    "kpis": { "type": "array", "items": { "type": "object" }, "description": "Optional KPI summary cards [{label, value, delta}]" },
                    "sheets": { "type": "array", "items": { "type": "object" }, "description": "For xlsx: [{name, title?, columns, rows, number_formats?, auto_totals?, formulas?: [{cell, formula, format?, bold?}], charts?: [{type, title, cat_col, val_cols, anchor?, ylabel?}]}]" },
                    "slides": { "type": "array", "items": { "type": "object" }, "description": "For pptx: [{layout?: 'section'|'kpi_cards'|'two_column'|'table'|'content_image'|'chart'|'content'|'closing', eyebrow?, title, subtitle?, bullets?, kpis?, left?: {title, bullets}, right?: {title, bullets}, table?: {columns, rows}, image_path?, notes?}]" },
                    "chart_type": { "type": "string", "enum": ["bar", "horizontal_bar", "line", "pie"] },
                    "labels": { "type": "array", "items": { "type": "string" }, "description": "Chart X/category labels" },
                    "values": { "type": "array", "items": { "type": "number" }, "description": "Chart numeric values" },
                    "series": { "type": "array", "items": { "type": "object" }, "description": "Optional multi-series chart data [{name, values}]" },
                    "ylabel": { "type": "string", "description": "Optional Y-axis label" },
                    "output_path": { "type": "string", "description": "Optional output file path" }
                },
                "required": ["format", "title"]
            }),
        },
        LlmToolDef {
            name: "office_studio".to_string(),
            description: "OfficeCLI Native Engine (iOfficeAI/OfficeCLI Apache-2.0 — single binary, NO Office/LibreOffice required): inspect, create, edit existing .docx/.xlsx/.pptx files via atomic JSON batch (stdin, zero shell quoting issues), query DOM/CSS selectors, validate OpenXML schema, check formatting/content issues, load specialized skills (word/excel/pptx/pitch-deck/financial-model/data-dashboard/academic-paper/morph-ppt), and render visual QA previews (view html -> Retina 2x PNG via [HQ_VISION_IMAGE]).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "install", "help", "load_skill", "create", "read", "get", "query", "batch", "validate", "preview"] },
                    "path": { "type": "string", "description": "Path to .docx, .xlsx, or .pptx file" },
                    "mode": { "type": "string", "enum": ["outline", "stats", "issues", "text", "annotated", "html"], "description": "For read action" },
                    "node": { "type": "string", "description": "DOM/XPath node for get (e.g. '/slide[1]', '/body/p[2]', '/Sheet1/A1')" },
                    "depth": { "type": "integer", "description": "Expansion depth for get (default 2)" },
                    "selector": { "type": "string", "description": "CSS-like selector for query (e.g. 'paragraph[style=Normal]', 'shape[fill=FF0000]')" },
                    "commands": { "type": "array", "items": { "type": "object" }, "description": "Atomic batch JSON commands [{command|op, path, parent?, type?, props?, after?, before?, selector?}]" },
                    "best_effort": { "type": "boolean", "description": "Keep successful batch items even if some fail (default false = atomic rollback)" },
                    "format": { "type": "string", "description": "Format for help/load_skill: docx|word|xlsx|excel|pptx|ppt" },
                    "element": { "type": "string", "description": "Element name for help (e.g. paragraph, chart, table, shape, pivottable)" },
                    "skill": { "type": "string", "description": "Specialized OfficeCLI skill name for load_skill (word, excel, pptx, pitch-deck, financial-model, data-dashboard, academic-paper, morph-ppt)" },
                    "page": { "type": "integer", "description": "Page number for docx preview" },
                    "start": { "type": "integer", "description": "Start line/slide for read/preview" },
                    "end": { "type": "integer", "description": "End line/slide for read/preview" },
                    "limit": { "type": "integer", "description": "Max items for view issues" },
                    "json": { "type": "boolean", "description": "Return structured JSON output for help/get" },
                    "auto_install": { "type": "boolean", "description": "Automatically download SHA256-verified OfficeCLI if missing" },
                    "version": { "type": "string", "description": "Optional OfficeCLI release tag for install" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "data_analyzer".to_string(),
            description: "Data Science & Business Analytics Lab (pandas/numpy/scipy/scikit-learn): profile CSV/Excel/JSON/SQLite datasets, run read-only SQL queries, detect numeric anomalies (Z-score & IQR), and forecast numeric trends.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["profile", "query", "anomaly", "forecast"] },
                    "path": { "type": "string", "description": "Path to CSV, TSV, XLSX, JSON, or SQLite file" },
                    "sql": { "type": "string", "description": "Read-only SELECT SQL query (table is named 'data' for CSV/Excel/JSON)" },
                    "column": { "type": "string", "description": "Numeric column name (for anomaly/forecast)" },
                    "z_threshold": { "type": "number", "description": "Z-score threshold for anomaly (default 2.5)" },
                    "horizon": { "type": "integer", "description": "Forecast steps ahead (default 5)" }
                },
                "required": ["action", "path"]
            }),
        },
        LlmToolDef {
            name: "aios_control".to_string(),
            description: "AI-OS PRO Orchestration Engine (pure Rust, zero extra LLM calls): formal Task State Machine, Event Bus (idempotent + DLQ), SHA-256 Evidence Store, strict QC Gate (PASS/FAIL/PARTIAL/BLOCKED), untracked-file-aware Git scope check, Token Usage Report (JSON/CSV) & Budget Gate, Error Log, controlled Skill Proposal lifecycle (draft->testing->approved), and SQLite backup/verify.".to_string(),
            parameters: {
                let mut props = serde_json::Map::new();
                props.insert("action".into(), json!({
                    "type": "string",
                    "enum": [
                        "doctor", "health", "roles",
                        "create_task", "list_tasks", "get_task", "transition_task", "recover_tasks",
                        "emit_event", "list_events", "list_dlq",
                        "record_evidence", "list_evidence", "scope_check",
                        "qc_evaluate", "qc_show",
                        "usage_report", "budget_check",
                        "log_error", "list_errors",
                        "propose_skill", "list_proposals", "test_proposal", "approve_proposal",
                        "backup_create", "backup_verify"
                    ]
                }));
                for k in [
                    "task_id", "project_id", "title", "description", "priority", "to_state",
                    "actor", "reason", "idempotency_key", "event_type", "criterion_id",
                    "tool_name", "status", "log_path", "summary", "cwd", "format",
                    "category", "symptom", "root_cause", "evidence_ref", "resolution",
                    "regression_test", "skill_name", "version", "from_error_id", "content",
                    "proposal_id", "path",
                ] {
                    props.insert(k.into(), json!({"type": "string"}));
                }
                for k in ["max_calls", "max_input_tokens", "max_output_tokens", "exit_code", "days"] {
                    props.insert(k.into(), json!({"type": "integer"}));
                }
                for k in ["check_scope", "confirm", "dry_run", "json"] {
                    props.insert(k.into(), json!({"type": "boolean"}));
                }
                for k in ["allowed_write_paths", "forbidden_paths"] {
                    props.insert(k.into(), json!({"type": "array", "items": {"type": "string"}}));
                }
                props.insert("acceptance_criteria".into(), json!({"type": "array", "items": {"type": "object"}}));
                props.insert("payload".into(), json!({"type": "object"}));
                json!({
                    "type": "object",
                    "properties": props,
                    "required": ["action"]
                })
            },
        },
        LlmToolDef {
            name: "task_planner".to_string(),
            description: "Structured persistent multi-step Task Planner (OpenManus PlanningFlow) stored in SQLite: create_plan, update_step, get_plan, list_plans, complete_plan, delete_plan.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create_plan", "update_step", "get_plan", "list_plans", "complete_plan", "delete_plan"] },
                    "plan_id": { "type": "string", "description": "Plan ID" },
                    "title": { "type": "string", "description": "Plan title (for create_plan)" },
                    "goal": { "type": "string", "description": "Overall goal (for create_plan)" },
                    "steps": { "type": "array", "items": { "type": "string" }, "description": "Ordered step titles (for create_plan)" },
                    "step_index": { "type": "integer", "description": "1-based step index (for update_step)" },
                    "status": { "type": "string", "enum": ["pending", "in_progress", "done", "failed", "skipped"] },
                    "notes": { "type": "string", "description": "Optional result notes for the step" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "python_exec".to_string(),
            description: "On-demand lightweight Python worker (reuses Gateway .venv; exits immediately -> 0 MB idle RAM). Pass optional `session_id` to keep a stateful Python kernel alive across turns (variables, DataFrames, SSH/HTTP clients; auto-reaps after 10 min idle).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["run", "list_sessions", "reset_session"], "description": "Default 'run'. Use list_sessions/reset_session to manage stateful kernels." },
                    "code": { "type": "string", "description": "Python 3 source code to run (required for action='run')" },
                    "session_id": { "type": "string", "description": "Optional persistent kernel session ID to preserve variables/imports across calls" },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "timeout_secs": { "type": "integer", "description": "Timeout in seconds (default 60, max 300)" },
                    "install_packages": { "type": "array", "items": { "type": "string" }, "description": "Optional pip packages to install into isolated ~/.agent-command/hq_py_extras" }
                }
            }),
        },
        LlmToolDef {
            name: "media_generate".to_string(),
            description: "Generate AI images (OpenAI-compatible /images/generations or fal.ai -> saved & returned to Vision), generate AI videos (fal.ai), synthesize free Vietnamese/multilingual Neural TTS audio (edge_tts with auto-retry + offline OS fallback), or inspect images (PIL).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["generate_image", "generate_video", "tts", "image_info"] },
                    "prompt": { "type": "string", "description": "Prompt for generate_image or generate_video" },
                    "provider": { "type": "string", "description": "Optional override: openai_compat or fal" },
                    "model": { "type": "string", "description": "Optional model (e.g. gpt-image-1, fal-ai/flux/schnell, fal-ai/wan/v2.1/text-to-video)" },
                    "image_url": { "type": "string", "description": "Optional source image URL for image-to-video" },
                    "size": { "type": "string", "description": "Image size (default 1024x1024)" },
                    "text": { "type": "string", "description": "Text to speak (for tts)" },
                    "voice": { "type": "string", "description": "Edge Neural voice (default vi-VN-HoaiMyNeural)" },
                    "output_path": { "type": "string", "description": "Optional output file path (for tts/generate_video)" },
                    "path": { "type": "string", "description": "Local image path (for image_info)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "chat_bridge".to_string(),
            description: "Send alerts/reports or inspect status of fault-tolerant Chat Bridges (Telegram Bot, Discord Webhook, Custom Webhook).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "send_telegram", "send_discord", "send_webhook"] },
                    "text": { "type": "string", "description": "Message text to send" },
                    "chat_id": { "type": "string", "description": "Optional Telegram chat_id (defaults to first allowed user)" },
                    "url": { "type": "string", "description": "Optional Discord or Custom webhook URL override" },
                    "payload": { "type": "object", "description": "Optional JSON payload (for send_webhook)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "plugin_manager".to_string(),
            description: "Dynamic HQ Plugin Engine (~/.agent-command/hq_plugins): list, read, create, edit, enable, disable, delete. Newly created plugins hot-reload immediately as callable plugin__<id>__<tool> tools in the same turn!".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read", "create", "edit", "enable", "disable", "delete"] },
                    "id": { "type": "string", "description": "Plugin ID slug (e.g. 'weather-api')" },
                    "name": { "type": "string", "description": "Human-friendly plugin name" },
                    "description": { "type": "string", "description": "What this plugin does" },
                    "tools": { "type": "array", "description": "List of tool specs ({name, description, parameters, kind: 'command'|'http', command, args, url, method, headers})" },
                    "script_name": { "type": "string", "description": "Optional companion script filename (e.g. 'run.py' or 'tool.sh')" },
                    "script_content": { "type": "string", "description": "Source code for the companion script" },
                    "enabled": { "type": "boolean" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "schedule_task".to_string(),
            description: "Manage persistent background scheduled tasks (cron/timer stored in SQLite, executed automatically 24/7): list, create, enable, disable, delete.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "enable", "disable", "delete"] },
                    "id": { "type": "string", "description": "Schedule ID" },
                    "name": { "type": "string", "description": "Human name for the schedule" },
                    "prompt": { "type": "string", "description": "Instruction HQ Agent should execute when triggered" },
                    "interval_secs": { "type": "integer", "description": "Repeat interval in seconds (min 60, default 3600)" },
                    "one_shot": { "type": "boolean", "description": "Run once then auto-disable (default false)" },
                    "cwd": { "type": "string", "description": "Working directory for execution" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "delegate_task".to_string(),
            description: "Delegate a focused subtask to a specialized internal lightweight Rust subagent (with role-based cognitive framing, token_opt tool filtering & parallel read execution) and receive its concise report. Set isolate=true to run inside a temporary git worktree so parallel edits never collide.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Clear task description for the subagent" },
                    "role": { "type": "string", "enum": ["architect", "reviewer", "debugger", "researcher", "implementer"], "description": "Optional specialist role (default 'implementer'; 'architect'/'reviewer' automatically use reasoning_model if configured)" },
                    "context": { "type": "string", "description": "Optional background context" },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "model": { "type": "string", "description": "Optional explicit provider::model override for this subagent" },
                    "max_turns": { "type": "integer", "description": "Max tool steps for subagent (1..15, default 8)" },
                    "isolate": { "type": "boolean", "description": "Optional: create an isolated git worktree/branch for this subagent so parallel file edits never touch the main working tree" }
                },
                "required": ["task"]
            }),
        },
        LlmToolDef {
            name: "delegate_swarm".to_string(),
            description: "HQ Agent v7.0 Parallel Subagent Swarm: run 2..6 specialist subagents CONCURRENTLY (fan-out/fan-in via join_all). Parallel mutating workers automatically run in isolated git worktrees (hq-sub/*) so edits never collide. Use action='merge' with branch='hq-sub/...' after QC passes, or action='list_worktrees'.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["run", "merge", "list_worktrees"], "description": "Swarm action (default 'run')" },
                    "workers": {
                        "type": "array",
                        "description": "1..6 concurrent worker specs for action='run'",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Short worker name (e.g. 'arch', 'sec', 'dev-api')" },
                                "role": { "type": "string", "enum": ["architect", "reviewer", "debugger", "researcher", "implementer", "qc", "designer"] },
                                "task": { "type": "string", "description": "Focused assignment for this worker" },
                                "context": { "type": "string" },
                                "model": { "type": "string" },
                                "max_turns": { "type": "integer" },
                                "isolate": { "type": "boolean" }
                            },
                            "required": ["task"]
                        }
                    },
                    "shared_context": { "type": "string", "description": "Optional shared context broadcast to all workers" },
                    "branch": { "type": "string", "description": "Target hq-sub/* branch for action='merge'" },
                    "cwd": { "type": "string" },
                    "max_turns": { "type": "integer", "description": "Default max turns per worker (1..15, default 8)" }
                }
            }),
        },
        LlmToolDef {
            name: "run_workflow".to_string(),
            description: "Dynamic Workflow & RLM Orchestration (Antigravity run_workflow + Prime Agent rlm() + DeepSeek Harness workflow-ptc): run a Python orchestration script with host RPC callbacks `phase(name)`, `log(*args)`, `agent(prompt, role=..., isolate=..., max_turns=..., required_keys=[...])`, `rlm(prompt, role=...)`, `parallel(items, fn)`, `pipeline(items, fn)`, and `hq_memory(query)`. Set `result = ...` to return structured JSON.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "script": { "type": "string", "description": "Python orchestration script body (assign output to `result`)" },
                    "args": { "type": "object", "description": "Optional JSON input dict exposed to the script as `args`" },
                    "max_agents": { "type": "integer", "description": "Hard ceiling on subagents spawned (1..8, default 6)" },
                    "timeout_secs": { "type": "integer", "description": "Wall-clock timeout in seconds (10..300, default 120)" },
                    "cwd": { "type": "string" }
                },
                "required": ["script"]
            }),
        },
        LlmToolDef {
            name: "fleet_control".to_string(),
            description: "HQ Agent v7.3.2 Supreme Fleet, Omni-Gateway, CorelDRAW Triple-Engine & Smart Object-to-Vector Controller: check Hub health ('health'), list online Mac/Windows/Ubuntu fleet machines ('machines'), execute commands remotely ('exec'), trigger the 4-lane Omni-Command engine ('omni_run'), design inside CorelDRAW 2024 on Windows ('corel'), or extract clean editable vectors (.svg + color layers + optional CorelDRAW .cdr) of a specific target object from any raster image ('vector': detect/extract with logo, cnc, silhouette, illustration, lineart presets).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["health", "machines", "exec", "omni_run", "corel", "vector"] },
                    "machine": { "type": "string", "description": "Target machine_id (e.g. 'admin-pc-d102', 'admin-pc-a87e', or omit/'hub' for local Hub)" },
                    "command": { "type": "string", "description": "Command to run on remote machine (for action='exec')" },
                    "cwd": { "type": "string" },
                    "shell": { "type": "string", "enum": ["auto", "powershell", "cmd", "bash", "zsh"] },
                    "timeout_secs": { "type": "integer" },
                    "text": { "type": "string", "description": "Natural-language Omni command (for action='omni_run', e.g. 'Tạo báo cáo Excel doanh thu Q1')" },
                    "mode": { "type": "string", "enum": ["dry-run", "drive"], "description": "Execution mode for omni_run (default 'dry-run')" },
                    "corel_op": { "type": "string", "enum": ["status", "list_fonts", "inspect", "create_design", "import_html", "import_svg", "export", "freefall_control"], "description": "CorelDRAW Triple-Engine Agency operation when action='corel'" },
                    "vector_op": { "type": "string", "enum": ["status", "detect", "extract"], "description": "Smart Object-to-Vector operation when action='vector': 'detect' locates bounding boxes by target description, 'extract' isolates ONLY the target object and outputs layered mm-scaled SVG (+ optional CorelDRAW .cdr)" },
                    "payload": { "type": "object", "description": "JSON payload for action='corel' or action='vector' (e.g. image_path, target, bbox, preset='logo'|'cnc'|'silhouette'|'illustration'|'lineart', mask_mode='auto'|'chroma'|'rembg'|'none', max_colors, target_width_mm, separate_color_layers, send_to_corel)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "verify_project".to_string(),
            description: "Cross-Platform & Multi-Language Project Verifier (Hermes verify engine in pure Rust): detects and runs build/lint/test recipes for Flutter/Dart, Web (Next.js/Vite/SvelteKit/Astro/Nuxt/Node), Python (uv/poetry/Django/FastAPI/Flask/pytest), Rust (Cargo), Go, iOS/macOS (Swift/Xcode), Android (Gradle/ADB), Maven, .NET/C#, CMake/C++, Docker Compose. Also lists toolchains/devices ('devices') and captures real Android/iOS Simulator UI screenshots ('mobile_screenshot' -> [HQ_VISION_IMAGE]).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["detect", "run", "devices", "mobile_screenshot"] },
                    "path": { "type": "string", "description": "Project root directory (default current workspace)" },
                    "phase": { "type": "string", "enum": ["all", "bootstrap", "build", "lint", "test"], "description": "Verification phase for run (default all)" },
                    "command": { "type": "string", "description": "Optional explicit verification command override" },
                    "timeout_secs": { "type": "integer", "description": "Timeout per command in seconds (default 180, max 600)" },
                    "stop_on_fail": { "type": "boolean", "description": "Stop immediately on first failing step (default true)" },
                    "platform": { "type": "string", "enum": ["ios", "android"], "description": "Target platform for mobile_screenshot" },
                    "device": { "type": "string", "description": "Optional ADB serial or iOS Simulator UDID (default booted)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "network_ops".to_string(),
            description: "Hybrid Network & Router Automation Suite (pure Rust + on-demand Netmiko/PySerial): configure & diagnose routers, switches, firewalls, APs & servers (Cisco IOS/XE/NX-OS, MikroTik RouterOS, Juniper, Huawei VRP, FortiGate, Aruba, OpenWrt, UniFi, Proxmox, Linux). Actions: probe (TCP ports/latency), subnet_calc (exact IPv4 CIDR), rest_api (MikroTik v7/UniFi/OpenWrt/Proxmox HTTP API), backup_list, serial_list, serial_cmd, ssh_show (read-only CLI), ssh_backup (save running-config), ssh_apply (SAFETY-FIRST: requires confirm_apply=true, auto-backups before change, returns before/after diff, blocks erase/reload/reset unless allow_dangerous=true). Credentials should be passed via password_env/secret_env/token_env/key_file.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["probe", "subnet_calc", "rest_api", "backup_list", "serial_list", "serial_cmd", "ssh_show", "ssh_backup", "ssh_apply"] },
                    "host": { "type": "string", "description": "IP address or hostname" },
                    "ports": { "type": "array", "items": { "type": "integer" }, "description": "TCP ports for probe" },
                    "timeout_ms": { "type": "integer", "description": "TCP probe timeout in ms (default 1500)" },
                    "cidr": { "type": "string", "description": "IPv4 CIDR for subnet_calc (e.g. '192.168.10.0/24')" },
                    "device_type": { "type": "string", "description": "Netmiko device_type: cisco_ios, cisco_xe, mikrotik_routeros, juniper_junos, huawei, fortinet, hp_procurve, linux, etc." },
                    "port": { "type": "string", "description": "SSH port (integer as string/int, default 22) or Serial port path (e.g. '/dev/tty.usbserial-0001' / 'COM3')" },
                    "baud": { "type": "integer", "description": "Serial baud rate (default 9600)" },
                    "username": { "type": "string", "description": "SSH/API username" },
                    "password_env": { "type": "string", "description": "Environment variable name holding SSH/API password (recommended)" },
                    "secret_env": { "type": "string", "description": "Environment variable name holding enable secret" },
                    "token_env": { "type": "string", "description": "Environment variable name holding Bearer API token" },
                    "key_file": { "type": "string", "description": "Optional SSH private key path" },
                    "commands": { "type": "array", "items": { "type": "string" }, "description": "CLI commands for ssh_show, ssh_apply, or serial_cmd" },
                    "backup_command": { "type": "string", "description": "Optional vendor override for backup command" },
                    "dry_run": { "type": "boolean", "description": "If true, backup and preview planned commands without modifying device" },
                    "confirm_apply": { "type": "boolean", "description": "Must be true to actually push config in ssh_apply" },
                    "allow_dangerous": { "type": "boolean", "description": "Explicit override for erase/reload/reset commands (default false)" },
                    "url": { "type": "string", "description": "HTTP(S) URL for rest_api" },
                    "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"] },
                    "body": { "type": "object", "description": "JSON request body for rest_api" },
                    "insecure_tls": { "type": "boolean", "description": "Allow self-signed router HTTPS cert (default false)" }
                },
                "required": ["action"]
            }),
        },
        LlmToolDef {
            name: "design_studio".to_string(),
            description: "HQ Design Studio Pro — End-to-end UI/UX, Mobile App & Graphic/Brand Design engine: (1) generate_design_system -> 9-section DESIGN.md + platform tokens (CSS/Tailwind/Flutter/SwiftUI/Compose/React Native/JSON) with WCAG 2.2 verification & live ui-ux-pro-max intel; (2) search_intel -> query ui-ux-pro-max across 194 palettes, 89 styles, 141 UX rules, 25 charts & 23 stacks (--domain / --stack); (3) render_preview -> render HTML/SVG/Mobile Mockup/Poster/Banner/Social Card/Brand Board via Chrome CDP at Retina 2x PNG (+ optional PDF) and return [HQ_VISION_IMAGE] for visual self-critique; (4) audit_accessibility -> exact WCAG 2.2 contrast ratio math + UI/Mobile/Anti-Slop static audit; (5) export_svg_asset -> clean SVG + multi-size PNG/App Icon/Favicon kits; (6) list_styles.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["generate_design_system", "search_intel", "render_preview", "audit_accessibility", "export_svg_asset", "list_styles"] },
                    "project_name": { "type": "string", "description": "Project/brand name (for generate_design_system)" },
                    "query": { "type": "string", "description": "Industry, product type, UX concern, or aesthetic description" },
                    "domain": { "type": "string", "description": "ui-ux-pro-max domain for search_intel: style, color, typography, ux, chart, landing, product, icons, react, web, motion" },
                    "stack": { "type": "string", "description": "ui-ux-pro-max tech stack for search_intel: flutter, swiftui, jetpack-compose, react-native, nextjs, shadcn, html-tailwind, vue, svelte, threejs, etc." },
                    "max_results": { "type": "integer", "description": "Max results for search_intel (1..10, default 5)" },
                    "style": { "type": "string", "description": "Optional preset id (e.g. apple-liquid-glass, linear-precision, stripe-fintech, poster-swiss-editorial, vietnamese-heritage)" },
                    "platform": { "type": "string", "description": "Target platform: web, flutter, swiftui, compose, react-native, json, brand, graphic (default web)" },
                    "output_dir": { "type": "string", "description": "Directory to write DESIGN.md / token files / SVG exports" },
                    "write_files": { "type": "boolean", "description": "Write DESIGN.md & platform tokens to disk (default true)" },
                    "preset": { "type": "string", "description": "Preview viewport preset: iphone, android, tablet, desktop, desktop_hd, poster_a4, social_square, social_story, banner_16_9, og_card, business_card, brand_board, logo_square" },
                    "path": { "type": "string", "description": "Local HTML/SVG/code file path (for render_preview, audit_accessibility, or export_svg_asset)" },
                    "html": { "type": "string", "description": "Inline HTML document to render or audit" },
                    "svg": { "type": "string", "description": "Inline SVG markup to render or export" },
                    "output_path": { "type": "string", "description": "Optional PNG output path (for render_preview)" },
                    "width": { "type": "integer", "description": "Custom viewport width in px" },
                    "height": { "type": "integer", "description": "Custom viewport height in px" },
                    "scale": { "type": "number", "description": "Device scale factor 1.0..3.0 (default 2.0 Retina)" },
                    "full_page": { "type": "boolean", "description": "Capture full scrollable page height (default false)" },
                    "device_frame": { "type": "boolean", "description": "Wrap mobile preview in realistic iPhone/Android bezel frame (default false)" },
                    "export_pdf": { "type": "boolean", "description": "Also export print-ready PDF alongside PNG (default false)" },
                    "background": { "type": "string", "description": "Canvas background color for SVG renders (default #FFFFFF or transparent)" },
                    "fg": { "type": "string", "description": "Foreground color (#RRGGBB or rgb()) for WCAG 2.2 check" },
                    "bg": { "type": "string", "description": "Background color (#RRGGBB or rgb()) for WCAG 2.2 check" },
                    "color_pairs": { "type": "array", "description": "List of {fg, bg, label} color pairs to batch-verify WCAG 2.2 contrast" },
                    "name": { "type": "string", "description": "Asset slug name for render_preview / export_svg_asset" },
                    "kit": { "type": "string", "description": "Export preset kit for export_svg_asset: app_icon, favicon, or default [256, 512, 1024]" },
                    "sizes": { "type": "array", "items": { "type": "integer" }, "description": "Custom square PNG export sizes in px" }
                },
                "required": ["action"]
            }),
        },
    ]
}

pub fn tool_needs_permission(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "run_command"
            | "write_file"
            | "edit_file"
            | "multi_edit"
            | "process_manage"
            | "desktop_control"
            | "browser_control"
            | "python_exec"
            | "plugin_manager"
    ) || tool_name.starts_with("plugin__")
}

pub fn tool_kind(tool_name: &str) -> &'static str {
    match tool_name {
        "read_file" | "list_dir" | "search_files" | "memory_read" | "session_search" => "read",
        "write_file" | "edit_file" | "memory_write" | "skill_manager" | "plugin_manager" | "design_studio" | "office_studio" => "edit",
        "run_command" | "process_manage" | "desktop_control" | "browser_control" | "python_exec" | "schedule_task" | "delegate_task" | "delegate_swarm" | "fleet_control" | "verify_project" | "network_ops" => "execute",
        "web_fetch" | "web_search" | "media_generate" | "chat_bridge" => "fetch",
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
        "web_search" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            format!("Web Search: {}", truncate_chars(q, 54))
        }
        "desktop_control" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
            format!("Desktop: {act}")
        }
        "browser_control" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("snapshot_dom");
            let u = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if u.is_empty() {
                format!("Browser: {act}")
            } else {
                format!("Browser {act}: {}", truncate_chars(u, 48))
            }
        }
        "python_exec" => "Python Worker".to_string(),
        "media_generate" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("generate_image");
            format!("Media: {act}")
        }
        "chat_bridge" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
            format!("Bridge: {act}")
        }
        "skill_manager" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let nm = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if nm.is_empty() {
                format!("Skill: {act}")
            } else {
                format!("Skill {act}: {nm}")
            }
        }
        "plugin_manager" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                format!("Plugin: {act}")
            } else {
                format!("Plugin {act}: {id}")
            }
        }
        "process_manage" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            format!("Process: {act}")
        }
        "multi_edit" => {
            let n = args.get("edits").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            format!("Multi-Edit ({n} edits)")
        }
        "code_intel" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("outline");
            format!("Code Intel: {act}")
        }
        "tool_search" => "Load Toolsets".to_string(),
        "checkpoint_manager" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            format!("Checkpoint: {act}")
        }
        "project_analyzer" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("overview");
            format!("Analyze Project: {act}")
        }
        "document_reader" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            format!("Read Doc: {}", truncate_chars(p, 48))
        }
        "report_generator" => {
            let fmt = args.get("format").and_then(|v| v.as_str()).unwrap_or("html");
            let t = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
            format!("Report ({fmt}): {}", truncate_chars(t, 40))
        }
        "office_studio" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if p.is_empty() {
                format!("Office Studio: {act}")
            } else {
                format!("Office {act}: {}", short_path(p))
            }
        }
        "data_analyzer" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("profile");
            format!("Data Lab: {act}")
        }
        "aios_control" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("doctor");
            format!("AI-OS PRO: {act}")
        }
        "task_planner" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            format!("Plan: {act}")
        }
        "schedule_task" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            format!("Schedule: {act}")
        }
        "delegate_task" => {
            let t = args.get("task").and_then(|v| v.as_str()).unwrap_or("");
            format!("Subagent: {}", truncate_chars(t, 56))
        }
        "delegate_swarm" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("run");
            let cnt = args.get("workers").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            if act == "run" && cnt > 0 {
                format!("Swarm ({cnt} workers parallel)")
            } else {
                format!("Swarm: {act}")
            }
        }
        "fleet_control" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("machines");
            let m = args.get("machine").and_then(|v| v.as_str()).unwrap_or("hub");
            format!("Fleet ({m}): {act}")
        }
        "design_studio" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("list_styles");
            format!("Design Studio: {act}")
        }
        "verify_project" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("detect");
            let ph = args.get("phase").and_then(|v| v.as_str()).unwrap_or("");
            if ph.is_empty() {
                format!("Verify Project: {act}")
            } else {
                format!("Verify Project ({ph}): {act}")
            }
        }
        "network_ops" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("probe");
            let host = args.get("host").or_else(|| args.get("cidr")).and_then(|v| v.as_str()).unwrap_or("");
            if host.is_empty() {
                format!("Network Ops: {act}")
            } else {
                format!("Network {act}: {}", truncate_chars(host, 40))
            }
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
    procs: &ProcessManager,
    browser: &BrowserManager,
) -> Result<String, String> {
    if name.starts_with("mcp__") {
        let out = mcp.call_tool(name, args.clone(), http).await?;
        return Ok(crate::spill::maybe_spill_output("mcp", name, &out, MAX_TOOL_OUTPUT_CHARS));
    }
    if name.starts_with("plugin__") {
        let out = plugins::execute_plugin_tool(name, args, cwd, http).await?;
        return Ok(crate::spill::maybe_spill_output("plugin", name, &out, MAX_TOOL_OUTPUT_CHARS));
    }

    let raw_out = match name {
        "read_file" => exec_read_file(args, cwd),
        "write_file" => exec_write_file(args, cwd),
        "edit_file" => exec_edit_file(args, cwd),
        "multi_edit" => code_intel::exec_multi_edit(args, cwd),
        "code_intel" => code_intel::exec_code_intel(args, cwd).await,
        "list_dir" => exec_list_dir(args, cwd),
        "search_files" => exec_search_files(args, cwd),
        "run_command" => exec_run_command(args, cwd).await,
        "process_manage" => procs.exec_tool(args, cwd).await,
        "desktop_control" => desktop::exec_desktop_control(args).await,
        "browser_control" => {
            let cfg = HqAgentConfig::load_or_create();
            browser
                .exec_tool(args, http, &cfg.browser.cdp_url, cfg.browser.cdp_port)
                .await
        }
        "python_exec" => py_worker::exec_python_tool(args, cwd).await,
        "media_generate" => media::exec_media_generate(args, http).await,
        "chat_bridge" => bridge::exec_chat_bridge(args, http).await,
        "web_search" => desktop::exec_web_search(args, http).await,
        "web_fetch" => exec_web_fetch(args, cwd, http).await,
        "ask_user" => Ok(format_ask_user_prompt(args)),
        "memory_read" => exec_memory_read(args, storage),
        "memory_write" => exec_memory_write(args, storage),
        "handoff_manager" => exec_handoff_manager(args, cwd, storage),
        "session_search" => exec_session_search(args, storage),
        "skill_manager" | "list_skills" => {
            let out = skills::exec_skill_manager(args, http).await?;
            if arg_str(args, &["action"]).unwrap_or("").eq_ignore_ascii_case("read") {
                if let Some(slug) = arg_str(args, &["name"]) {
                    let _ = storage.record_skill_use(slug);
                }
            }
            Ok(out)
        }
        "plugin_manager" => plugins::exec_plugin_manager(args).await,
        "checkpoint_manager" => checkpoint::exec_checkpoint_manager(args, cwd),
        "project_analyzer" => analyzer::exec_project_analyzer(args, cwd).await,
        "document_reader" => docs::exec_document_reader(args, cwd).await,
        "report_generator" => reports::exec_report_generator(args, cwd, http, browser).await,
        "office_studio" => office_cli::exec_office_studio(args, cwd, http, browser).await,
        "data_analyzer" => data_lab::exec_data_analyzer(args, cwd).await,
        "aios_control" => crate::aios::exec_aios_control(args, cwd, storage),
        "task_planner" => planner::exec_task_planner(args, storage),
        "schedule_task" => scheduler::exec_schedule_task(args, cwd, storage),
        "delegate_task" => Box::pin(subagent::run_subagent_task(args, cwd, storage, http, mcp, procs, browser)).await,
        "delegate_swarm" => Box::pin(crate::swarm::exec_delegate_swarm(args, cwd, storage, http, mcp, procs, browser)).await,
        "run_workflow" => Box::pin(crate::workflow::exec_run_workflow(args, cwd, storage, http, mcp, procs, browser)).await,
        "fleet_control" => crate::fleet_tool::exec_fleet_control(args, http).await,
        "design_studio" => design_studio::exec_design_studio(args, cwd, http, browser).await,
        "verify_project" => verifier::exec_verify_project(args, cwd).await,
        "network_ops" => network_ops::exec_network_ops(args, cwd, http).await,
        _ => Err(format!("Unknown tool: {name}")),
    }?;
    Ok(crate::spill::maybe_spill_output("hq", name, &raw_out, MAX_TOOL_OUTPUT_CHARS))
}

/// Flexible string argument extractor with alias fallback (tolerates LLM parameter naming drift).
pub fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s);
        }
    }
    None
}

/// Flexible unsigned integer argument extractor (coerces JSON int, float, AND stringified `"2"`).
pub fn arg_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(f) = v.as_f64() {
                if f.is_finite() && f >= 0.0 {
                    return Some(f as u64);
                }
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Flexible boolean argument extractor (coerces JSON bool AND `"true"`/`"1"`/`"false"`/`"0"`).
pub fn arg_bool(args: &Value, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(b) = v.as_bool() {
                return Some(b);
            }
            if let Some(s) = v.as_str() {
                match s.trim().to_lowercase().as_str() {
                    "true" | "1" | "yes" => return Some(true),
                    "false" | "0" | "no" => return Some(false),
                    _ => {}
                }
            }
            if let Some(n) = v.as_u64() {
                return Some(n != 0);
            }
        }
    }
    None
}

fn exec_read_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = arg_str(args, &["path", "file_path", "file"])
        .ok_or("Missing 'path'")?;
    let path = resolve_path(cwd, raw_path);
    if path.is_dir() {
        return Err(format!(
            "'{}' is a directory, not a file. Use list_dir or search_files instead of read_file.",
            path.display()
        ));
    }
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = arg_u64(args, &["start_line", "from_line", "offset"])
        .map(|n| n.max(1) as usize)
        .unwrap_or(1);
    let end = arg_u64(args, &["end_line", "to_line"])
        .map(|n| n as usize)
        .unwrap_or_else(|| (start + 399).min(total.max(1)));

    if total == 0 {
        return Ok(format!("File '{}' is empty (0 lines).", path.display()));
    }
    let s_idx = (start - 1).min(total);
    let e_idx = end.min(total);
    if s_idx >= total || s_idx >= e_idx {
        return Ok(format!(
            "File '{}' has {} lines; requested range {}-{} is out of bounds or empty.",
            path.display(),
            total,
            start,
            end
        ));
    }
    let hashline = arg_bool(args, &["hashline", "hash_lines", "anchors"]).unwrap_or(false);
    let mut out = format!(
        "File: {} (lines {}-{} of {}{})\n",
        path.display(),
        start,
        e_idx,
        total,
        if hashline { ", hashline mode" } else { "" }
    );
    if hashline {
        out.push_str(&edit_engine::format_with_hashlines(&lines[s_idx..e_idx], s_idx + 1));
    } else {
        for (idx, line) in lines[s_idx..e_idx].iter().enumerate() {
            out.push_str(&format!("{:>5}: {}\n", s_idx + idx + 1, line));
        }
    }
    Ok(out)
}

fn exec_write_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = arg_str(args, &["path", "file_path", "file"])
        .ok_or("Missing 'path'")?;
    let content = arg_str(args, &["content", "text"])
        .ok_or("Missing 'content'")?;
    let path = resolve_path(cwd, raw_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating parent dir: {e}"))?;
    }
    let cp_id = checkpoint::auto_snapshot_before_modify(&path, "auto:write_file");
    fs::write(&path, content).map_err(|e| format!("Failed writing '{}': {e}", path.display()))?;
    let cp_note = cp_id
        .map(|id| format!(" (backup checkpoint: {id})"))
        .unwrap_or_default();
    Ok(format!(
        "Wrote {} bytes ({} lines) to {}{}",
        content.len(),
        content.lines().count(),
        path.display(),
        cp_note
    ))
}

fn exec_edit_file(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = arg_str(args, &["path", "file_path", "file"])
        .ok_or("Missing 'path'")?;
    let replacement = arg_str(args, &["replacement", "new_text", "new_str", "replace"])
        .ok_or("Missing 'replacement'")?;
    let start_ref = arg_str(args, &["start_ref", "start_anchor"])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let end_ref = arg_str(args, &["end_ref", "end_anchor"])
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let path = resolve_path(cwd, raw_path);
    if path.is_dir() {
        return Err(format!(
            "'{}' is a directory, not a file. Provide a file path to edit_file.",
            path.display()
        ));
    }
    let original = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;

    let (updated, mode_label, count) = if let Some(sref) = start_ref {
        let out = edit_engine::apply_hashline_edit(&original, sref, end_ref, replacement)?;
        (out, "hashline", 1usize)
    } else {
        let target = arg_str(args, &["target", "old_text", "old_str", "search"])
            .ok_or("Missing 'target' (or provide 'start_ref' from read_file(hashline=true))")?;
        let replace_all = arg_bool(args, &["replace_all", "all"]).unwrap_or(false);
        edit_engine::apply_fuzzy_replace(&original, target, replacement, replace_all)?
    };

    let cp_id = checkpoint::auto_snapshot_before_modify(&path, "auto:edit_file");
    fs::write(&path, &updated).map_err(|e| format!("Failed saving '{}': {e}", path.display()))?;
    let cp_note = cp_id
        .map(|id| format!(" (backup checkpoint: {id})"))
        .unwrap_or_default();
    let mut msg = format!(
        "Edited {} via {mode_label} ({count} replacement(s)){cp_note}",
        path.display()
    );
    if let Some(warn) = edit_engine::quick_syntax_check(&path) {
        msg.push('\n');
        msg.push_str(&warn);
    }
    Ok(msg)
}

fn exec_list_dir(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = arg_str(args, &["path", "dir", "directory"]).unwrap_or(".");
    let max_depth = arg_u64(args, &["max_depth", "depth"])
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
    let pattern = arg_str(args, &["pattern", "query", "regex"])
        .ok_or("Missing 'pattern'")?;
    let raw_path = arg_str(args, &["path", "dir", "directory"]).unwrap_or(".");
    let max_results = arg_u64(args, &["max_results", "limit"])
        .map(|n| n.clamp(1, 200) as usize)
        .unwrap_or(60);

    let re = Regex::new(pattern)
        .or_else(|_| Regex::new(&regex::escape(pattern)))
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
                hits.push(format!(
                    "{rel}:{}: {}",
                    idx + 1,
                    truncate_chars(line.trim(), 160)
                ));
                if hits.len() >= max_results {
                    hits.push(format!("… (reached max_results={max_results})"));
                    return Ok(hits.join("\n"));
                }
            }
        }
    }

    if hits.is_empty() {
        return Ok(format!(
            "No matches found for '{}' in {}",
            pattern,
            root.display()
        ));
    }
    Ok(hits.join("\n"))
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `powershell.exe -EncodedCommand`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn encode_powershell_command(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Returns `true` when `s` starts with `quote` and its matching closing quote is the final char
/// (ignoring backslash-escaped `\"` inside double quotes).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_single_quoted_wrapper(s: &str, quote: char) -> bool {
    let mut chars = s.char_indices();
    if chars.next().map(|(_, c)| c) != Some(quote) {
        return false;
    }
    let mut prev_backslash = false;
    for (idx, c) in chars {
        if c == quote && !(quote == '"' && prev_backslash) {
            return idx + c.len_utf8() == s.len();
        }
        prev_backslash = c == '\\' && !prev_backslash;
    }
    false
}

/// Detects whether a Windows `run_command` should run directly via `powershell.exe -EncodedCommand`
/// (preventing `cmd.exe` + MSVC `\"` quote-escaping failures and supporting bare PowerShell cmdlets).
/// Commands with outer shell redirection/pipes outside PowerShell quotes return `None` so
/// `cmd.exe /d /s /c "..."` handles them verbatim via `raw_arg`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn extract_powershell_script(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_lowercase();

    if low.starts_with("powershell ")
        || low.starts_with("powershell.exe ")
        || low.starts_with("pwsh ")
        || low.starts_with("pwsh.exe ")
    {
        let re = Regex::new(
            r"(?is)^(?:powershell|pwsh)(?:\.exe)?\s+(?:-(?:noprofile|noninteractive|nologo|sta|mta)\s+|-(?:executionpolicy|windowstyle)\s+\S+\s+)*-(?:command|c)\s+(.+)$",
        )
        .ok()?;
        let caps = re.captures(trimmed)?;
        let body = caps[1].trim();
        let is_outer_quoted_redirect = Regex::new(
            r#"^"[^"]*"\s*(?:>>?|2>&1|\|\||&&)\s*"[^"]*"$"#,
        )
        .map(|re_r| re_r.is_match(body))
        .unwrap_or(false);
        if body.len() >= 2
            && body.starts_with('"')
            && body.ends_with('"')
            && !is_outer_quoted_redirect
        {
            let inner = &body[1..body.len() - 1];
            return Some(inner.replace("\\\"", "\""));
        }
        if is_single_quoted_wrapper(body, '\'') {
            return Some(body[1..body.len() - 1].to_string());
        }
        // Only bypass cmd.exe if there is no unquoted cmd redirection/chaining
        if !body.contains('"') && !body.contains('>') && !body.contains("&&") && !body.contains("||") {
            return Some(body.to_string());
        }
        return None;
    }

    const PS_PREFIXES: &[&str] = &[
        "get-", "set-", "new-", "remove-", "test-", "select-", "where-", "foreach-",
        "out-", "write-", "start-", "stop-", "restart-", "invoke-", "add-type",
        "convertto-", "convertfrom-", "import-", "export-", "format-", "measure-",
        "sort-object", "group-object", "compare-object", "resolve-path", "join-path",
        "split-path", "[io.", "[system.", "[math]", "[text.", "[environment]",
        "([io.", "([system.", "([math]", "([text.", "([environment]",
        "$env:", "$ps", "$_", "gci ", "gc ",
    ];
    if PS_PREFIXES.iter().any(|p| low.starts_with(p)) {
        return Some(trimmed.to_string());
    }
    None
}

async fn exec_run_command(args: &Value, cwd: &str) -> Result<String, String> {
    let command = arg_str(args, &["command", "cmd"])
        .ok_or("Missing 'command'")?;
    let eff_cwd = arg_str(args, &["cwd", "working_dir", "dir"])
        .map(|p| resolve_path(cwd, p))
        .unwrap_or_else(|| PathBuf::from(cwd));
    let timeout_secs = arg_u64(args, &["timeout_secs", "timeout"])
        .map(|n| n.clamp(5, 300))
        .unwrap_or(60);
    let backend = arg_str(args, &["backend"])
        .unwrap_or("local")
        .trim()
        .to_lowercase();
    let target = arg_str(args, &["target", "container", "host"])
        .map(str::trim)
        .unwrap_or("");

    let mut cmd = match backend.as_str() {
        "docker" => {
            if target.is_empty() {
                return Err("Missing 'target' (Docker container name/ID) for backend='docker'.".to_string());
            }
            let mut c = Command::new("docker");
            c.args(["exec", target, "sh", "-lc", command]);
            c
        }
        "ssh" => {
            if target.is_empty() {
                return Err("Missing 'target' (user@host) for backend='ssh'.".to_string());
            }
            let mut c = Command::new("ssh");
            c.args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                target,
                command,
            ]);
            c
        }
        _ => {
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                if let Some(ps_script) = extract_powershell_script(command) {
                    let encoded = encode_powershell_command(&ps_script);
                    let mut c = Command::new("powershell.exe");
                    c.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
                    c.creation_flags(CREATE_NO_WINDOW);
                    c
                } else {
                    let mut c = Command::new("cmd.exe");
                    // Pass via raw_arg so Rust does NOT apply MSVC `\"` escaping, which breaks cmd.exe.
                    c.raw_arg(format!("/d /s /c \"{command}\""));
                    c.creation_flags(CREATE_NO_WINDOW);
                    c
                }
            }
            #[cfg(not(windows))]
            {
                let mut c = Command::new("/bin/sh");
                c.args(["-lc", command]);
                c
            }
        }
    };

    cmd.current_dir(&eff_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Enrich PATH safely: project-local .venv first (if present), Gateway .venv as fallback at end
    // so tools like `pytest` / `ruff` work on turn 1 without shadowing system python unexpectedly.
    {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let venv_sub = if cfg!(windows) { "Scripts" } else { "bin" };
        let existing_path = std::env::var("PATH").unwrap_or_default();
        let mut parts: Vec<String> = Vec::new();
        let local_venv = eff_cwd.join(".venv").join(venv_sub);
        if local_venv.is_dir() {
            parts.push(local_venv.display().to_string());
        }
        if !existing_path.is_empty() {
            parts.push(existing_path);
        }
        if let Some(home) = dirs::home_dir() {
            let st_venv = crate::config::state_dir()
                .join("runtime")
                .join("gateway")
                .join(".venv")
                .join(venv_sub);
            let dev_venv = home
                .join("Development")
                .join("agent_command_ios")
                .join("gateway")
                .join(".venv")
                .join(venv_sub);
            for fb in [st_venv, dev_venv] {
                if fb.is_dir() {
                    parts.push(fb.display().to_string());
                }
            }
        }
        if !parts.is_empty() {
            cmd.env("PATH", parts.join(sep));
        }
    }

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
    if code != 0 {
        let combined = format!("{stdout}\n{stderr}");
        if let Some(ctx) = edit_engine::extract_error_context(&combined, &eff_cwd) {
            report.push_str(&ctx);
        }
    }
    Ok(token_opt::compress_cli_output(&report, 14_000))
}

async fn exec_web_fetch(args: &Value, cwd: &str, http: &reqwest::Client) -> Result<String, String> {
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'url'")?
        .trim();
    crate::security::validate_safe_url(url, false)?;
    let max_chars = args
        .get("max_chars")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(500, 24_000) as usize)
        .unwrap_or(12_000);
    let engine = args
        .get("engine")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_lowercase();
    let selector = args
        .get("selector")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let adaptive = args
        .get("adaptive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Explicit Obscura Rust headless browser mode (JS/SPA rendering -> clean Markdown, 0 MB idle RAM)
    if engine == "obscura" {
        return exec_obscura_fetch(url, selector, max_chars).await;
    }

    // Explicit Scrapling mode or CSS selector extraction -> on-demand Python worker (0 MB idle RAM)
    if engine == "scrapling" || engine == "scrapling_dynamic" || !selector.is_empty() {
        if let Ok(scrap_out) =
            exec_scrapling_fetch(url, &engine, selector, adaptive, max_chars, cwd).await
        {
            return Ok(scrap_out);
        } else if engine == "scrapling" || engine == "scrapling_dynamic" {
            // Fall through with note if scrapling isn't installed on this host
        }
    }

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
        body.clone()
    };

    // Auto-upgrade in `auto` mode if standard reqwest gets 403/429 or an empty JS/SPA shell
    let looks_like_js_shell = content_type.contains("html")
        && cleaned.trim().len() < 320
        && body.to_lowercase().contains("<script");
    if engine == "auto" && (status.as_u16() == 403 || status.as_u16() == 429 || looks_like_js_shell) {
        if let Ok(obs_out) = exec_obscura_fetch(url, selector, max_chars).await {
            return Ok(obs_out);
        }
        if let Ok(scrap_out) =
            exec_scrapling_fetch(url, "scrapling", selector, adaptive, max_chars, cwd).await
        {
            return Ok(scrap_out);
        }
    }

    Ok(format!(
        "URL: {url}\nEngine: http (Rust reqwest)\nStatus: {status}\n\n{}",
        truncate_chars(&cleaned, max_chars)
    ))
}

fn resolve_obscura_bin() -> Option<String> {
    let home = dirs::home_dir()?;
    let bin_name = if cfg!(windows) { "obscura.exe" } else { "obscura" };
    let candidates = [
        home.join(".local").join("bin").join(bin_name),
        home.join(".agent-command").join("bin").join(bin_name),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c.to_string_lossy().to_string());
        }
    }
    Some(bin_name.to_string())
}

async fn exec_obscura_fetch(
    url: &str,
    selector: &str,
    max_chars: usize,
) -> Result<String, String> {
    let bin = resolve_obscura_bin().ok_or("Obscura binary not found")?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("fetch")
        .arg(url)
        .arg("--dump")
        .arg("markdown")
        .arg("--quiet")
        .arg("--timeout")
        .arg("25");
    if !selector.is_empty() {
        cmd.arg("--selector").arg(selector);
    }
    let output = tokio::time::timeout(Duration::from_secs(35), cmd.output())
        .await
        .map_err(|_| "obscura fetch timed out (35s)".to_string())?
        .map_err(|e| format!("Failed to launch obscura ({bin}): {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "obscura fetch failed (exit {:?}): {}",
            output.status.code(),
            truncate_chars(stderr.trim(), 400)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return Err("obscura fetch returned empty body".to_string());
    }
    Ok(format!(
        "URL: {url}\nEngine: obscura (Rust headless browser, JS rendered Markdown)\n\n{}",
        truncate_chars(&stdout, max_chars)
    ))
}

async fn exec_scrapling_fetch(
    url: &str,
    engine: &str,
    selector: &str,
    adaptive: bool,
    max_chars: usize,
    cwd: &str,
) -> Result<String, String> {
    let payload = json!({
        "url": url,
        "engine": engine,
        "selector": selector,
        "adaptive": adaptive,
        "max_chars": max_chars,
        "storage_path": crate::config::state_dir().join("scrapling_adaptive.db").display().to_string(),
    });
    let py_code = format!(
        r#"
import json, sys
cfg = json.loads({payload_str})
try:
    from scrapling.fetchers import Fetcher
except Exception as e:
    print("SCRAPLING_MISSING:" + str(e), file=sys.stderr)
    sys.exit(42)

url = cfg["url"]
eng = cfg["engine"]
sel = cfg["selector"].strip()
adaptive = bool(cfg["adaptive"])
max_chars = int(cfg["max_chars"])

if eng == "scrapling_dynamic":
    try:
        from scrapling.fetchers import DynamicFetcher
        page = DynamicFetcher.fetch(url, headless=True, network_idle=True)
    except Exception:
        page = Fetcher.get(url, stealthy_headers=True)
else:
    page = Fetcher.get(url, stealthy_headers=True)

status = getattr(page, "status", 200)
if sel:
    try:
        items = page.css(sel, adaptive=adaptive) if adaptive else page.css(sel)
    except TypeError:
        items = page.css(sel)
    lines = []
    for i, el in enumerate(items[:80], 1):
        txt = " ".join(str(el.get_all_text() if hasattr(el, "get_all_text") else el.text or "").split())
        href = el.attrib.get("href", "") if hasattr(el, "attrib") and isinstance(el.attrib, dict) else ""
        if txt or href:
            lines.append(f"{{i}}. {{txt}}" + (f" [{{href}}]" if href else ""))
    body = f"Matched {{len(items)}} element(s) for CSS selector `{{sel}}` (adaptive={{adaptive}}):\n" + "\n".join(lines)
else:
    title = ""
    try:
        t = page.css("title::text").get()
        if t:
            title = str(t).strip()
    except Exception:
        pass
    try:
        text = page.get_all_text(ignore_tags=("script", "style", "noscript", "svg"))
    except Exception:
        text = str(getattr(page, "text", "") or "")
    text = "\n".join(line.strip() for line in text.splitlines() if line.strip())
    body = (f"Title: {{title}}\n\n" if title else "") + text

print(f"URL: {{url}}\nEngine: scrapling ({{eng}})\nStatus: {{status}}\n\n" + body[:max_chars])
"#,
        payload_str = serde_json::to_string(&payload.to_string()).unwrap_or_else(|_| "\"{}\"".to_string())
    );
    py_worker::run_python_snippet(&py_code, cwd, 35, &[]).await
}

fn strip_html(html: &str) -> String {
    let script_re =
        Regex::new(r"(?is)<(script|style|noscript)[^>]*>.*?</(script|style|noscript)>").ok();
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

pub fn format_ask_user_prompt(args: &Value) -> String {
    let q = args
        .get("question")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let ctx = args
        .get("context")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let opts: Vec<String> = args
        .get("options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut out = String::new();
    if !ctx.is_empty() {
        out.push_str(ctx);
        out.push_str("\n\n");
    }
    if !q.is_empty() {
        out.push_str(q);
    }
    if !opts.is_empty() {
        out.push('\n');
        for (i, opt) in opts.iter().enumerate() {
            out.push_str(&format!("\n{}. {}", i + 1, opt));
        }
    }
    out.trim().to_string()
}

fn exec_memory_read(args: &Value, storage: &Storage) -> Result<String, String> {
    let q = arg_str(args, &["query", "q"]);
    let include_episodes = arg_bool(args, &["include_episodes"]).unwrap_or(true);
    let limit = arg_u64(args, &["limit"])
        .map(|n| n.clamp(1, 30) as usize)
        .unwrap_or(8);

    let rows = storage.memory_read(q)?;
    let profile_rows = storage.list_user_profile(12).unwrap_or_default();
    let episodes = if include_episodes {
        if let Some(query_str) = q.map(str::trim).filter(|s| !s.is_empty()) {
            storage.search_episodes(query_str, None, limit).unwrap_or_default()
        } else {
            storage.recent_episodes_global(limit).unwrap_or_default()
        }
    } else {
        Vec::new()
    };

    if rows.is_empty() && profile_rows.is_empty() && episodes.is_empty() {
        return Ok("No matching memory entries or work episodes found.".to_string());
    }
    let mut out = String::new();
    if !profile_rows.is_empty() {
        out.push_str("[User Persona & Preferences (Self-Learned)]\n");
        for p in profile_rows {
            out.push_str(&format!(
                "- [{} | conf={:.2} | hits={}] {}: {}\n",
                p.category, p.confidence, p.hits, p.key, p.value
            ));
        }
    }
    if !rows.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[Long-Term Memory Facts]\n");
        for (k, v, ts) in rows {
            out.push_str(&format!("- [{k}] ({ts}): {v}\n"));
        }
    }
    if !episodes.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[Auto-Recorded Work Episodes (Cross-Session / Cross-Model)]\n");
        for ep in episodes {
            let ts_short = ep.created_at.get(..16).unwrap_or(&ep.created_at).replace('T', " ");
            out.push_str(&format!(
                "- [{} | {}/{} | cwd={}] Yêu cầu: {} | Hành động: {} | File: {} | Kết quả: {}\n",
                ts_short,
                ep.provider_id,
                ep.model_name,
                ep.workspace_cwd,
                truncate_chars(&ep.user_intent, 120),
                truncate_chars(&ep.actions_summary, 140),
                truncate_chars(&ep.files_touched, 120),
                truncate_chars(&ep.outcome_summary, 180),
            ));
        }
    }
    if let Ok(models) = storage.list_mental_models(None, 12) {
        if !models.is_empty() {
            out.push_str("\n--- Hindsight Mental Models & Facts ---\n");
            for m in models {
                out.push_str(&format!(
                    "- [{} | {} | ev={} | {:.0}%] {}: {}\n",
                    m.kind, m.topic, m.evidence_count, m.confidence * 100.0, m.key, m.statement
                ));
            }
        }
    }
    if let Ok(handoffs) = storage.list_handoffs(None, Some("open"), 5) {
        if !handoffs.is_empty() {
            out.push_str("\n--- Open Cross-Agent Handoffs ---\n");
            for h in handoffs {
                out.push_str(&format!("- `{}` ({} → {}): {}\n", h.id, h.from_agent, h.to_agent, h.summary));
            }
        }
    }
    Ok(out)
}

fn exec_handoff_manager(args: &Value, cwd: &str, storage: &Storage) -> Result<String, String> {
    let action = arg_str(args, &["action"]).unwrap_or("list").trim().to_lowercase();
    match action.as_str() {
        "create" => {
            let summary = arg_str(args, &["summary"]).ok_or("Missing 'summary'")?;
            let ho = storage.create_handoff(
                cwd,
                "hq-agent",
                arg_str(args, &["to_agent"]).unwrap_or("any"),
                summary,
                arg_str(args, &["failed_approaches"]).unwrap_or(""),
                arg_str(args, &["open_questions"]).unwrap_or(""),
                arg_str(args, &["transcript_ref"]).unwrap_or(""),
            )?;
            Ok(format!("Created handoff `{}` (open) → `{}`: {}", ho.id, ho.to_agent, ho.summary))
        }
        "claim" => {
            let id = arg_str(args, &["id"]).ok_or("Missing 'id'")?;
            let owner = arg_str(args, &["owner"]).unwrap_or("hq-agent");
            if storage.claim_handoff(id, owner)? {
                Ok(format!("Claimed handoff `{id}` exclusively for `{owner}`."))
            } else {
                Err(format!("Handoff `{id}` could not be claimed (missing or already claimed)."))
            }
        }
        "complete" => {
            let id = arg_str(args, &["id"]).ok_or("Missing 'id'")?;
            if storage.complete_handoff(id)? {
                Ok(format!("Completed handoff `{id}`."))
            } else {
                Err(format!("Handoff `{id}` not found."))
            }
        }
        "list" => {
            let items = storage.list_handoffs(Some(cwd), arg_str(args, &["status"]), 20)?;
            if items.is_empty() {
                return Ok("No handoffs found for this workspace.".to_string());
            }
            let lines: Vec<String> = items
                .into_iter()
                .map(|h| {
                    format!(
                        "- `{}` [{}] {} → {} (owner={}): {} | failed={} | open={}",
                        h.id, h.status, h.from_agent, h.to_agent, h.owner, h.summary, h.failed_approaches, h.open_questions
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        _ => Err(format!("Unknown handoff action '{action}'. Use: create, claim, complete, list.")),
    }
}

fn exec_memory_write(args: &Value, storage: &Storage) -> Result<String, String> {
    let key = args
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'key'")?;
    let value = args
        .get("value")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'value'")?;
    let scope = args
        .get("scope")
        .and_then(|v| v.as_str())
        .unwrap_or("memory")
        .trim()
        .to_lowercase();
    if scope == "user_profile" || scope == "persona" {
        let cat = args
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("style");
        storage.upsert_user_profile(key, cat, value, 0.90)?;
        return Ok(format!("Saved user profile trait '{key}' (category={cat})."));
    }
    if matches!(scope.as_str(), "world_fact" | "fact" | "experience" | "observation" | "mental_model" | "belief") {
        let topic = args
            .get("topic")
            .and_then(|v| v.as_str())
            .unwrap_or("general");
        storage.upsert_mental_model(key, &scope, topic, value, 0.80, "")?;
        return Ok(format!("Saved Hindsight '{scope}' memory '{key}' (topic={topic})."));
    }
    storage.memory_write(key, value)?;
    Ok(format!("Saved memory key '{key}'."))
}

fn exec_session_search(args: &Value, storage: &Storage) -> Result<String, String> {
    let query = arg_str(args, &["query", "q"])
        .ok_or("Missing 'query'")?;
    let limit = arg_u64(args, &["limit"])
        .map(|n| n.clamp(1, 50) as usize)
        .unwrap_or(15);
    let hits = storage.search_sessions(query, limit)?;
    if hits.is_empty() {
        return Ok(format!("No prior conversation messages matched '{query}'."));
    }
    let mut out = format!("Found {} match(es) across past sessions:\n", hits.len());
    for (sid, title, role, content, ts) in hits {
        out.push_str(&format!(
            "- [{} | {} | {} | {}]: {}\n",
            sid,
            if title.is_empty() { "Untitled" } else { &title },
            role,
            ts,
            truncate_chars(content.trim(), 220)
        ));
    }
    Ok(out)
}

pub fn build_workspace_context(
    cwd: &str,
    load_skills: bool,
    storage: &Storage,
    user_prompt: &str,
) -> String {
    let mut ctx = format!(
        "Môi trường thực thi:\n- OS: {} ({})\n- Workspace CWD: {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cwd
    );

    // v5.5 Compact Top-Level Workspace Map (~80 tokens) so HQ Agent immediately sees sibling
    // projects & files on Turn 1 instead of guessing or refusing.
    if let Ok(read_dir) = fs::read_dir(cwd) {
        let mut entries: Vec<String> = read_dir
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || is_ignored_dir(&name) {
                    return None;
                }
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                Some(if is_dir { format!("{name}/") } else { name })
            })
            .collect();
        entries.sort();
        if !entries.is_empty() {
            let total = entries.len();
            let shown: Vec<String> = entries.into_iter().take(25).collect();
            let suffix = if total > 25 {
                format!(" … (+{} mục)", total - 25)
            } else {
                String::new()
            };
            ctx.push_str(&format!(
                "- Thư mục/tệp cấp 1 trong Workspace: {}{}\n",
                shown.join(", "),
                suffix
            ));
        }
    }

    // Inject persistent SOUL.md (self-learning personality, preferences, learned rules)
    let soul = skills::read_soul_md();
    if !soul.trim().is_empty() {
        ctx.push_str("\n[HQ Agent SOUL.md — Quy tắc & Bản sắc tự học]\n");
        ctx.push_str(&truncate_chars(soul.trim(), 3000));
        ctx.push('\n');
    }

    // Prime Agent `/refine`: inject adaptive rules overlay kept separate from immutable base prompt
    let adaptive = crate::workflow::read_adaptive_rules();
    if !adaptive.trim().is_empty() {
        ctx.push_str("\n[Adaptive Rules (/refine — Quy tắc thích ứng)]\n");
        ctx.push_str(&truncate_chars(adaptive.trim(), 1200));
        ctx.push('\n');
    }

    // Inject active Task Plans so long autonomous runs resist context rot (Ralph/PEV pattern)
    if let Ok(plans) = storage.list_plans() {
        let active: Vec<_> = plans.into_iter().filter(|p| p.status == "active").take(2).collect();
        if !active.is_empty() {
            ctx.push_str("\n[Kế hoạch đang dang dở (Active Plans — ưu tiên hoàn tất)]\n");
            for p in active {
                let done = p.steps.iter().filter(|s| s.status == "done" || s.status == "skipped").count();
                ctx.push_str(&format!("- Plan `{}` ({}/{}): {}\n", p.id, done, p.steps.len(), p.title));
                for s in p.steps.iter().filter(|s| s.status == "in_progress" || s.status == "pending").take(4) {
                    let ic = if s.status == "in_progress" { "[~]" } else { "[ ]" };
                    ctx.push_str(&format!("  {}. {} {}\n", s.index, ic, truncate_chars(&s.title, 100)));
                }
            }
        }
    }

    // Auto-inject top long-term memories so HQ Agent remembers facts across sessions without asking
    if let Ok(mems) = storage.memory_read(None) {
        if !mems.is_empty() {
            ctx.push_str("\n[Bộ nhớ dài hạn (SQLite Memory)]\n");
            for (k, v, _) in mems.into_iter().take(20) {
                ctx.push_str(&format!("- {k}: {}\n", truncate_chars(&v, 220)));
            }
        }
    }

    if load_skills {
        let agents_md = PathBuf::from(cwd).join("AGENTS.md");
        if agents_md.is_file() {
            if let Ok(text) = fs::read_to_string(&agents_md) {
                let snippet = truncate_chars(text.trim(), 3500);
                if !snippet.is_empty() {
                    ctx.push_str("\n[Workspace AGENTS.md]\n");
                    ctx.push_str(&snippet);
                    ctx.push('\n');
                }
            }
        }
        let all_skills = skills::discover_all_skills();
        let routed = skills::route_relevant_skills(user_prompt, &all_skills, 5);
        ctx.push_str(&format!(
            "\n[Skills: {} total (hq={}, agents={}, hermes={}) — gọi `skill_manager(action='read', name=...)` để đọc chi tiết khi cần]\n",
            all_skills.len(),
            all_skills.iter().filter(|s| s.source == "hq").count(),
            all_skills.iter().filter(|s| s.source == "agents").count(),
            all_skills.iter().filter(|s| s.source == "hermes").count(),
        ));
        if !routed.is_empty() {
            ctx.push_str("[Smart Skill Router — Top kỹ năng khớp nhất với yêu cầu hiện tại:]\n");
            for (s, sc) in &routed {
                ctx.push_str(&format!(
                    "  * [{}] {} (score={}): {}\n",
                    s.source,
                    s.name,
                    sc,
                    truncate_chars(&s.description, 110)
                ));
            }
            // Active Skill Playbook Injection: auto-embed concise actionable playbook for high-confidence
            // top 1-2 matches (score >= 40) so HQ Agent applies expert workflows on Turn 1 with 0 extra calls!
            let mut injected_chars = 0usize;
            let mut injected_count = 0usize;
            for (s, sc) in &routed {
                if *sc < 40 || injected_count >= 2 || injected_chars >= 1200 {
                    break;
                }
                let playbook = skills::extract_skill_playbook(&s.path, 600);
                if !playbook.is_empty() {
                    if injected_count == 0 {
                        ctx.push_str("\n[Active Skill Playbook — Áp dụng ngay cho lượt này:]\n");
                    }
                    ctx.push_str(&format!("### Playbook: `{}`\n{}\n", s.name, playbook));
                    injected_chars += playbook.len();
                    injected_count += 1;
                }
            }
        } else {
            for s in all_skills.iter().filter(|s| s.source == "hq").take(5) {
                ctx.push_str(&format!("  * {}: {}\n", s.name, truncate_chars(&s.description, 90)));
            }
        }
    }

    let plugs = plugins::load_all_plugins();
    let enabled_plugs: Vec<_> = plugs.iter().filter(|(_, m)| m.enabled).collect();
    if !enabled_plugs.is_empty() {
        let invoke_hint = if enabled_plugs.len() > 3 {
            "gọi qua `mcp__hq_studio_vault__vault_list_plugins` / `vault_run_plugin` hoặc `plugin_manager`"
        } else {
            "dùng `plugin_manager` để tạo/nạp nóng plugin mới"
        };
        let prompt_low = user_prompt.to_lowercase();
        let prompt_tokens: Vec<&str> = prompt_low
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
            .filter(|w| w.chars().count() >= 3)
            .collect();
        let mut scored_plugs: Vec<(usize, &plugins::PluginManifest)> = enabled_plugs
            .iter()
            .map(|(_, m)| {
                let id_low = m.id.to_lowercase();
                let base = id_low.strip_prefix("skill-").unwrap_or(&id_low);
                let spaced = base.replace(['-', '_'], " ");
                let desc_low = m.description.to_lowercase();
                let mut sc = 0usize;
                if base.len() >= 4 && (prompt_low.contains(base) || (spaced != base && prompt_low.contains(&spaced))) {
                    sc += 50;
                }
                for tok in &prompt_tokens {
                    if base.contains(tok) {
                        sc += 12;
                    } else if desc_low.contains(tok) {
                        sc += 4;
                    }
                }
                (sc, m)
            })
            .collect();
        scored_plugs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        let matched_plugs: Vec<_> = scored_plugs.iter().filter(|(sc, _)| *sc >= 12).take(6).collect();
        if !matched_plugs.is_empty() {
            ctx.push_str(&format!(
                "\n[HQ Plugins khớp mục tiêu ({} / {} đang bật) — {}]\n",
                matched_plugs.len(),
                enabled_plugs.len(),
                invoke_hint
            ));
            for (_, m) in matched_plugs {
                ctx.push_str(&format!("  * {}: {}\n", m.id, truncate_chars(&m.description, 100)));
            }
        } else {
            ctx.push_str(&format!(
                "\n[HQ Plugins đang bật: {} — {}]\n",
                enabled_plugs.len(),
                invoke_hint
            ));
            for (_, m) in enabled_plugs.into_iter().take(5) {
                ctx.push_str(&format!("  * {}: {}\n", m.id, truncate_chars(&m.description, 100)));
            }
        }
    }

    // Compact Repo Vault catalog (~120 tokens) so HQ Agent immediately knows every indexed repo
    // and searches it via `mcp__hq_studio_vault__repo_search` / `repo_read_file` without asking back.
    if let Some(repos_dir) = skills::studio_vault_skills_dir().parent().map(|p| p.join("repos")) {
        if let Ok(rd) = fs::read_dir(&repos_dir) {
            let mut repo_slugs: Vec<String> = rd
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    let is_dir = e.path().is_dir();
                    if is_dir { Some(name) } else { None }
                })
                .collect();
            repo_slugs.sort();
            if !repo_slugs.is_empty() {
                let total = repo_slugs.len();
                let shown: Vec<String> = repo_slugs.into_iter().take(80).collect();
                let suffix = if total > 80 {
                    format!(" … (+{} repo)", total - 80)
                } else {
                    String::new()
                };
                ctx.push_str(&format!(
                    "\n[Kho Repo Vault ({} repos): {}{} — Khi người dùng nhắc bất kỳ repo nào ở đây, gọi ngay `mcp__hq_studio_vault__repo_search` / `repo_read_file` (hoặc đọc trực tiếp tại `{}`/<slug>), TUYỆT ĐỐI không hỏi lại repo đó là gì]\n",
                    total,
                    shown.join(", "),
                    suffix,
                    repos_dir.display(),
                ));
            }
        }
    }

    ctx
}

/// Detect local image file paths (from Gateway attachments OR `[HQ_VISION_IMAGE:...]` desktop screenshots)
/// and encode them as base64 for Vision models.
/// Supports case-insensitive extensions (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.heic`, `.heif`),
/// paths containing spaces (from attachment lines or `[HQ_VISION_IMAGE:...]`), and macOS HEIC -> JPEG conversion.
pub fn extract_attached_images(text: &str) -> Vec<LlmImageAttachment> {
    let mut images = Vec::new();
    let mut candidate_paths: Vec<String> = Vec::new();

    // 1. Explicit [HQ_VISION_IMAGE:/path/with possible spaces.png] markers
    if let Ok(re_marker) = Regex::new(r"\[HQ_VISION_IMAGE:([^\]]+)\]") {
        for cap in re_marker.captures_iter(text) {
            candidate_paths.push(cap[1].trim().to_string());
        }
    }
    // 2. Gateway attachment lines: `- name (image/..., N bytes): /abs/path/with spaces.HEIC`
    if let Ok(re_att) = Regex::new(r"(?im)^-\s+[^:\r\n]+\([^)]*\):\s+((?:/|[A-Za-z]:\\)[^\r\n]+?\.(?:png|jpg|jpeg|webp|gif|heic|heif))\s*$") {
        for cap in re_att.captures_iter(text) {
            candidate_paths.push(cap[1].trim().to_string());
        }
    }
    // 3. Fallback inline absolute image paths (case-insensitive, including .heic/.heif)
    if let Ok(re_inline) = Regex::new(r"(?i)((?:/|[A-Za-z]:\\)[^\s\r\n\)\]]+\.(?:png|jpg|jpeg|webp|gif|heic|heif))") {
        for cap in re_inline.captures_iter(text) {
            let raw = cap[1].trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':' | '"' | '\'' | ']'));
            candidate_paths.push(raw.to_string());
        }
    }

    let mut seen: Vec<String> = Vec::new();
    for raw_path in candidate_paths {
        if images.len() >= 4 {
            break;
        }
        if seen.iter().any(|s| s == &raw_path) {
            continue;
        }
        let path = Path::new(&raw_path);
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > 15 * 1024 * 1024 {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_lowercase();

        let (bytes, mime) = if matches!(ext.as_str(), "heic" | "heif") && cfg!(target_os = "macos") {
            let tmp_jpg = std::env::temp_dir().join(format!(
                "hq_heic_{}_{}.jpg",
                std::process::id(),
                seen.len()
            ));
            let ok = std::process::Command::new("/usr/bin/sips")
                .args(["-s", "format", "jpeg", "-Z", "1920"])
                .arg(path)
                .arg("--out")
                .arg(&tmp_jpg)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let converted = if ok { fs::read(&tmp_jpg).ok() } else { None };
            let _ = fs::remove_file(&tmp_jpg);
            if let Some(b) = converted.filter(|b| !b.is_empty()) {
                (b, "image/jpeg")
            } else {
                continue;
            }
        } else {
            let Ok(b) = fs::read(path) else {
                continue;
            };
            let m = match ext.as_str() {
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                "gif" => "image/gif",
                "heic" | "heif" => "image/heic",
                _ => "image/png",
            };
            (b, m)
        };

        seen.push(raw_path);
        images.push(LlmImageAttachment {
            mime_type: mime.to_string(),
            base64_data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    images
}

#[cfg(test)]
mod image_extract_tests {
    use super::*;

    #[test]
    fn extract_attached_images_supports_uppercase_spaces_and_markers() {
        let dir = std::env::temp_dir().join(format!("hq_img_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p_space = dir.join("Screen Shot 1.PNG");
        let p_mark = dir.join("chart_preview.jpg");
        // Tiny valid 1x1 PNG bytes
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
            0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89,
        ];
        fs::write(&p_space, png_bytes).unwrap();
        fs::write(&p_mark, png_bytes).unwrap();

        let text = format!(
            "Kiểm tra giúp tôi\n- Screen Shot 1.PNG (image/png, 33 bytes): {}\n[HQ_VISION_IMAGE:{}]",
            p_space.display(),
            p_mark.display()
        );
        let found = extract_attached_images(&text);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(found.len(), 2);
        assert_eq!(found[0].mime_type, "image/jpeg");
        assert_eq!(found[1].mime_type, "image/png");
    }

    #[test]
    fn windows_powershell_extraction_and_encoding_handles_nested_quotes() {
        let cmd = r#"powershell -NoProfile -Command "([IO.File]::ReadAllText('C:\Users\Admin\Desktop\ext_types_final.txt')) -replace \"`r`n\", \"\"" "#;
        let ps = extract_powershell_script(cmd).expect("should extract powershell script");
        assert_eq!(
            ps,
            r#"([IO.File]::ReadAllText('C:\Users\Admin\Desktop\ext_types_final.txt')) -replace "`r`n", """#
        );

        let bare = "Get-ChildItem 'G:\\hethongquanlymang' -Recurse | Select-Object -First 10";
        assert_eq!(extract_powershell_script(bare).as_deref(), Some(bare));

        // Exact pattern from serverdata #491: unescaped inner double quotes inside -Command "..."
        let unescaped = r#"powershell -NoProfile -Command "([IO.File]::ReadAllText('C:\Users\Admin\Desktop\ext_types_final.txt')) -replace "`r`n", "|" > C:\Users\Admin\Desktop\ext_types_out.txt""#;
        assert_eq!(
            extract_powershell_script(unescaped).as_deref(),
            Some(r#"([IO.File]::ReadAllText('C:\Users\Admin\Desktop\ext_types_final.txt')) -replace "`r`n", "|" > C:\Users\Admin\Desktop\ext_types_out.txt"#)
        );

        // Outer cmd redirection must fall through to cmd.exe /d /s /c raw_arg
        let redir = r#"powershell -NoProfile -Command "Get-Item 'a'" > C:\out.txt"#;
        assert!(extract_powershell_script(redir).is_none());
        let redir_quoted = r#"powershell -NoProfile -Command "Get-Item 'a'" > "C:\out.txt""#;
        assert!(extract_powershell_script(redir_quoted).is_none());

        assert!(extract_powershell_script("dir /b").is_none());

        let enc = encode_powershell_command("Write-Output 'ok'");
        let decoded = base64::engine::general_purpose::STANDARD.decode(&enc).unwrap();
        let u16s: Vec<u16> = decoded
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&u16s).unwrap(), "Write-Output 'ok'");
    }

    #[tokio::test]
    async fn read_file_and_code_intel_report_directory_clearly() {
        let dir = std::env::temp_dir();
        let err = exec_read_file(&json!({"path": dir.display().to_string()}), ".").unwrap_err();
        assert!(err.contains("is a directory"), "unexpected err: {err}");
        let err2 = code_intel::exec_code_intel(
            &json!({"action": "outline", "path": dir.display().to_string()}),
            ".",
        )
        .await
        .unwrap_err();
        assert!(err2.contains("is a directory"), "unexpected err: {err2}");
    }
}
