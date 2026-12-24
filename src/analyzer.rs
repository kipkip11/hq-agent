use crate::config::state_dir;
use crate::security;
use crate::tools::truncate_chars;
use chrono::Utc;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use walkdir::WalkDir;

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
            | ".gradle"
            | "Pods"
            | ".idea"
            | ".vscode"
            | "DerivedData"
            | ".pytest_cache"
            | "coverage"
    )
}

fn detect_lang(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    match ext.as_str() {
        "rs" => Some("Rust"),
        "py" | "pyw" => Some("Python"),
        "dart" => Some("Dart/Flutter"),
        "ts" | "tsx" => Some("TypeScript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("JavaScript"),
        "go" => Some("Go"),
        "java" => Some("Java"),
        "kt" | "kts" => Some("Kotlin"),
        "swift" => Some("Swift"),
        "cs" => Some("C#"),
        "c" | "h" => Some("C"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("C++"),
        "rb" => Some("Ruby"),
        "php" => Some("PHP"),
        "sql" => Some("SQL"),
        "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" => Some("Shell/Script"),
        "html" | "htm" => Some("HTML"),
        "css" | "scss" | "less" => Some("CSS"),
        "json" => Some("JSON"),
        "yaml" | "yml" => Some("YAML"),
        "toml" => Some("TOML"),
        "xml" | "plist" => Some("XML"),
        "md" | "markdown" => Some("Markdown"),
        "csv" | "tsv" => Some("CSV/Data"),
        "pdf" | "docx" | "xlsx" | "pptx" => Some("Office/PDF"),
        _ => None,
    }
}

fn resolve_root(cwd: &str, args: &Value) -> Result<PathBuf, String> {
    let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let trimmed = raw.trim();
    let p = if trimmed.is_empty() || trimmed == "." {
        PathBuf::from(cwd)
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(rest)
    } else if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        PathBuf::from(cwd).join(trimmed)
    };
    if !p.exists() {
        return Err(format!("Project path does not exist: {}", p.display()));
    }
    Ok(p)
}

fn collect_project_files(root: &Path, max_files: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walker = WalkDir::new(root)
        .follow_links(false)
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
        if entry.file_type().is_file() {
            files.push(entry.into_path());
            if files.len() >= max_files {
                break;
            }
        }
    }
    files
}

fn detect_stacks(root: &Path, files: &[PathBuf]) -> Vec<String> {
    let mut stacks = Vec::new();
    let has = |rel: &str| root.join(rel).exists();
    if has("Cargo.toml") {
        stacks.push("Rust (Cargo)".to_string());
    }
    if has("pubspec.yaml") {
        stacks.push("Flutter / Dart".to_string());
    }
    if has("package.json") {
        stacks.push("Node.js / JS / TS".to_string());
    }
    if has("pyproject.toml") || has("requirements.txt") || has("setup.py") {
        stacks.push("Python".to_string());
    }
    if has("go.mod") {
        stacks.push("Go".to_string());
    }
    if has("pom.xml") || has("build.gradle") || has("build.gradle.kts") {
        stacks.push("Java / Kotlin".to_string());
    }
    if has("Dockerfile") || has("docker-compose.yml") || has("docker-compose.yaml") {
        stacks.push("Docker".to_string());
    }
    if root.join(".github").join("workflows").is_dir() {
        stacks.push("GitHub Actions CI/CD".to_string());
    }
    if files.iter().any(|f| {
        matches!(
            f.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str(),
            "pdf" | "docx" | "xlsx" | "pptx" | "csv"
        )
    }) {
        stacks.push("Business Docs / Spreadsheets".to_string());
    }
    if stacks.is_empty() {
        stacks.push("General / Mixed Project".to_string());
    }
    stacks
}

fn exec_overview(root: &Path, max_depth: usize) -> Result<String, String> {
    let files = collect_project_files(root, 8000);
    let stacks = detect_stacks(root, &files);

    #[derive(Default)]
    struct LangStat {
        files: usize,
        lines: usize,
        code: usize,
        bytes: u64,
    }

    let mut stats: BTreeMap<&'static str, LangStat> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    let mut total_lines: usize = 0;
    let mut total_code: usize = 0;
    let mut largest: Vec<(u64, usize, String)> = Vec::new();

    for f in &files {
        let meta = match fs::metadata(f) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let sz = meta.len();
        total_bytes += sz;
        let lang = detect_lang(f).unwrap_or("Other");
        let entry = stats.entry(lang).or_default();
        entry.files += 1;
        entry.bytes += sz;

        if sz <= 512 * 1024 && lang != "Office/PDF" && lang != "Other" {
            if let Ok(txt) = fs::read_to_string(f) {
                let mut l_cnt = 0usize;
                let mut c_cnt = 0usize;
                for line in txt.lines() {
                    l_cnt += 1;
                    let t = line.trim();
                    if !t.is_empty()
                        && !t.starts_with("//")
                        && !t.starts_with('#')
                        && !t.starts_with("/*")
                        && !t.starts_with('*')
                    {
                        c_cnt += 1;
                    }
                }
                entry.lines += l_cnt;
                entry.code += c_cnt;
                total_lines += l_cnt;
                total_code += c_cnt;
                let rel = f.strip_prefix(root).unwrap_or(f).display().to_string();
                largest.push((sz, l_cnt, rel));
            }
        }
    }

    largest.sort_by(|a, b| b.0.cmp(&a.0));
    let mut lang_rows: Vec<(&str, &LangStat)> = stats.iter().map(|(k, v)| (*k, v)).collect();
    lang_rows.sort_by(|a, b| b.1.code.cmp(&a.1.code).then(b.1.files.cmp(&a.1.files)));

    let est_tokens = (total_bytes as f64 / 4.0).round() as u64;

    let mut out = format!(
        "# Project Overview: {}\n\n\
         - **Detected Stack**: {}\n\
         - **Total Files Scanned**: {} | **Total Size**: {:.2} MB\n\
         - **Total Lines**: {} (Code lines: {}) | **Estimated Raw Tokens**: ~{}\n\n\
         ## Language Breakdown (tokei-style)\n\
         | Language | Files | Total Lines | Code Lines | Size (KB) |\n\
         |---|---:|---:|---:|---:|\n",
        root.display(),
        stacks.join(", "),
        files.len(),
        total_bytes as f64 / (1024.0 * 1024.0),
        total_lines,
        total_code,
        est_tokens
    );

    for (lang, st) in lang_rows.iter().take(18) {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {:.1} |\n",
            lang,
            st.files,
            st.lines,
            st.code,
            st.bytes as f64 / 1024.0
        ));
    }

    out.push_str("\n## Top Largest Source Files\n");
    for (sz, lines, rel) in largest.iter().take(15) {
        out.push_str(&format!(
            "- `{}` — {} lines ({:.1} KB)\n",
            rel,
            lines,
            *sz as f64 / 1024.0
        ));
    }

    // Compact directory tree
    out.push_str(&format!("\n## Directory Tree (depth <= {max_depth})\n```\n"));
    let mut tree_count = 0usize;
    let walker = WalkDir::new(root)
        .max_depth(max_depth.clamp(1, 4))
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
        let indent = "  ".repeat(entry.depth() - 1);
        let name = entry.file_name().to_string_lossy();
        let slash = if entry.file_type().is_dir() { "/" } else { "" };
        out.push_str(&format!("{indent}{name}{slash}\n"));
        tree_count += 1;
        if tree_count >= 140 {
            out.push_str("… (truncated at 140 entries)\n");
            break;
        }
    }
    out.push_str("```\n");
    Ok(truncate_chars(&out, 24_000))
}

fn exec_repomap(root: &Path, max_files: usize) -> Result<String, String> {
    let files = collect_project_files(root, 4000);
    let sym_re = Regex::new(
        r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:fn|struct|enum|trait|impl|class|interface|type|def|func|export\s+(?:default\s+)?(?:async\s+)?(?:function|class|interface|const)|@(?:app|router)\.(?:get|post|put|delete|patch|websocket)\b)[^\n]{0,110}",
    )
    .map_err(|e| e.to_string())?;

    let mut ranked: Vec<(usize, String, Vec<String>)> = Vec::new();
    for f in files {
        let Some(lang) = detect_lang(&f) else { continue };
        if matches!(
            lang,
            "JSON" | "YAML" | "TOML" | "XML" | "Markdown" | "CSV/Data" | "Office/PDF" | "HTML" | "CSS"
        ) {
            continue;
        }
        let Ok(meta) = fs::metadata(&f) else { continue };
        if meta.len() > 400 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&f) else { continue };
        let mut syms = Vec::new();
        for m in sym_re.find_iter(&content).take(32) {
            let clean = m.as_str().trim().replace('\t', " ");
            if !clean.is_empty() {
                syms.push(clean);
            }
        }
        if !syms.is_empty() {
            let rel = f.strip_prefix(root).unwrap_or(&f).display().to_string();
            ranked.push((syms.len(), rel, syms));
        }
    }

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let limit = max_files.clamp(5, 80);
    let mut out = format!(
        "# RepoMap (Aider-style Symbol Index) for {}\nMapped {} source files (showing top {}):\n\n",
        root.display(),
        ranked.len(),
        ranked.len().min(limit)
    );
    for (_, rel, syms) in ranked.into_iter().take(limit) {
        out.push_str(&format!("### `{rel}`\n"));
        for s in syms.into_iter().take(20) {
            out.push_str(&format!("  - `{s}`\n"));
        }
    }
    Ok(truncate_chars(&out, 24_000))
}

fn exec_dependencies(root: &Path) -> Result<String, String> {
    let manifests = [
        "Cargo.toml",
        "pubspec.yaml",
        "package.json",
        "pyproject.toml",
        "requirements.txt",
        "go.mod",
        "docker-compose.yml",
        "Dockerfile",
    ];
    let mut out = format!("# Dependencies & Security Scan: {}\n\n", root.display());
    let mut found_any = false;
    for m in manifests {
        let p = root.join(m);
        if p.is_file() {
            found_any = true;
            let txt = fs::read_to_string(&p).unwrap_or_default();
            out.push_str(&format!("## `{m}`\n```\n{}\n```\n\n", truncate_chars(&txt, 3200)));
        }
    }
    if !found_any {
        out.push_str("_No standard package manifest found at project root._\n\n");
    }

    // Secret & risky pattern scan across project files (Repomix-style security check)
    let files = collect_project_files(root, 2000);
    let mut findings = Vec::new();
    for f in files {
        let Ok(meta) = fs::metadata(&f) else { continue };
        if meta.len() > 256 * 1024 {
            continue;
        }
        let Ok(txt) = fs::read_to_string(&f) else { continue };
        let rel = f.strip_prefix(root).unwrap_or(&f).display().to_string();
        let rep = security::audit_content(&rel, &txt);
        if !rep.findings.is_empty() {
            findings.extend(rep.findings);
            if findings.len() >= 30 {
                break;
            }
        }
    }
    out.push_str("## Static Security & Secret Findings\n");
    if findings.is_empty() {
        out.push_str("- No hardcoded API keys or high-risk destructive patterns detected.\n");
    } else {
        for f in findings {
            out.push_str(&format!("- {f}\n"));
        }
    }
    Ok(truncate_chars(&out, 24_000))
}

async fn run_git(root: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match timeout(Duration::from_secs(12), cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

async fn exec_git_insights(root: &Path) -> Result<String, String> {
    if !root.join(".git").exists() && run_git(root, &["rev-parse", "--is-inside-work-tree"]).await != "true" {
        return Ok(format!("'{}' is not a Git repository.", root.display()));
    }
    let branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).await;
    let status = run_git(root, &["status", "--short"]).await;
    let recent = run_git(root, &["log", "-n", "18", "--pretty=format:%h %ad %an — %s", "--date=short"]).await;
    let authors = run_git(root, &["shortlog", "-sn", "--no-merges", "HEAD"]).await;
    let churn_raw = run_git(root, &["log", "-n", "100", "--name-only", "--pretty=format:"]).await;

    let mut freq: HashMap<String, usize> = HashMap::new();
    for line in churn_raw.lines() {
        let s = line.trim();
        if !s.is_empty() {
            *freq.entry(s.to_string()).or_insert(0) += 1;
        }
    }
    let mut hotspots: Vec<(usize, String)> = freq.into_iter().map(|(k, v)| (v, k)).collect();
    hotspots.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

    let mut out = format!(
        "# Git Insights: {}\n- **Current Branch**: `{}`\n\n## Working Tree Status\n```\n{}\n```\n\n\
         ## Contributors\n```\n{}\n```\n\n\
         ## Top Hotspot Files (last 100 commits)\n",
        root.display(),
        branch,
        if status.is_empty() { "(clean)" } else { &status },
        truncate_chars(&authors, 1500)
    );
    for (cnt, file) in hotspots.iter().take(15) {
        out.push_str(&format!("- `{file}` — {cnt} commits\n"));
    }
    out.push_str(&format!(
        "\n## Recent Commits\n```\n{}\n```\n",
        truncate_chars(&recent, 4000)
    ));
    Ok(truncate_chars(&out, 20_000))
}

fn exec_pack_context(root: &Path, args: &Value) -> Result<String, String> {
    let max_bytes = args
        .get("max_bytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(600_000)
        .clamp(20_000, 4_000_000) as usize;
    let ext_filter: Vec<String> = args
        .get("extensions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let reports_dir = state_dir().join("reports");
    let _ = fs::create_dir_all(&reports_dir);
    let out_path = args
        .get("output_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let name = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project");
            reports_dir.join(format!("repomix_{}_{}.md", name, Utc::now().format("%Y%m%d_%H%M%S")))
        });

    let files = collect_project_files(root, 4000);
    let mut bundle = format!(
        "# Packed Repository Context: {}\nGenerated: {}\n\n",
        root.display(),
        Utc::now().to_rfc3339()
    );
    let mut packed_files = 0usize;
    for f in files {
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !ext_filter.is_empty() && !ext_filter.contains(&ext) {
            continue;
        }
        let Some(lang) = detect_lang(&f) else { continue };
        if lang == "Office/PDF" {
            continue;
        }
        let Ok(meta) = fs::metadata(&f) else { continue };
        if meta.len() > 150 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&f) else { continue };
        let rel = f.strip_prefix(root).unwrap_or(&f).display().to_string();
        let chunk = format!("## File: `{rel}`\n```{ext}\n{content}\n```\n\n");
        if bundle.len() + chunk.len() > max_bytes {
            break;
        }
        bundle.push_str(&chunk);
        packed_files += 1;
    }

    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&out_path, &bundle).map_err(|e| format!("Failed writing packed context: {e}"))?;
    let est_tokens = (bundle.len() as f64 / 4.0).round() as u64;
    Ok(format!(
        "Packed {} files ({} bytes, ~{} tokens) into {}",
        packed_files,
        bundle.len(),
        est_tokens,
        out_path.display()
    ))
}

struct CodeGraph {
    nodes: Vec<String>,
    edges: BTreeMap<String, Vec<String>>,     // file -> dependencies it imports
    rev_edges: BTreeMap<String, Vec<String>>, // file -> dependents that import it
}

fn build_code_graph(root: &Path, max_files: usize) -> CodeGraph {
    let files = collect_project_files(root, max_files.clamp(10, 1500));
    let mut rel_files: Vec<String> = Vec::new();
    let mut stem_to_files: HashMap<String, Vec<String>> = HashMap::new();
    let mut rel_set: std::collections::HashSet<String> = std::collections::HashSet::new();

    for f in &files {
        let Some(lang) = detect_lang(f) else { continue };
        if matches!(
            lang,
            "Rust" | "Python" | "Dart/Flutter" | "TypeScript" | "JavaScript" | "Go" | "Swift" | "Kotlin" | "Java"
        ) {
            let rel = f
                .strip_prefix(root)
                .unwrap_or(f)
                .display()
                .to_string()
                .replace('\\', "/");
            if let Some(stem) = f.file_stem().and_then(|s| s.to_str()) {
                let s_low = stem.to_lowercase();
                if s_low != "index" && s_low != "mod" && s_low != "__init__" && s_low != "main" {
                    stem_to_files.entry(s_low).or_default().push(rel.clone());
                }
            }
            rel_set.insert(rel.clone());
            rel_files.push(rel);
        }
    }

    let re_rust_mod = Regex::new(r"(?m)^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;").ok();
    let re_rust_use = Regex::new(r"(?m)\b(?:crate|super)::([A-Za-z_][A-Za-z0-9_]*)").ok();
    let re_py_imp = Regex::new(r"(?m)^\s*(?:from\s+\.?([A-Za-z0-9_\.]+)\s+import|import\s+([A-Za-z0-9_\.]+))").ok();
    let re_js_imp = Regex::new(r#"(?m)(?:from\s+['"]([^'"]+)['"]|require\(\s*['"]([^'"]+)['"]\s*\)|import\s+['"]([^'"]+)['"])"#).ok();

    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut rev_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in &rel_files {
        edges.entry(n.clone()).or_default();
        rev_edges.entry(n.clone()).or_default();
    }

    for rel in &rel_files {
        let full = root.join(rel);
        let Ok(meta) = fs::metadata(&full) else { continue };
        if meta.len() > 256 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&full) else { continue };
        let mut targets: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let parent_dir = Path::new(rel)
            .parent()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .unwrap_or_default();

        let add_by_stem = |name: &str, out_targets: &mut std::collections::BTreeSet<String>| {
            let clean = name.trim().to_lowercase();
            if let Some(cands) = stem_to_files.get(&clean) {
                for c in cands {
                    if c != rel {
                        out_targets.insert(c.clone());
                    }
                }
            }
        };

        if rel.ends_with(".rs") {
            if let Some(re) = &re_rust_mod {
                for cap in re.captures_iter(&content) {
                    add_by_stem(&cap[1], &mut targets);
                }
            }
            if let Some(re) = &re_rust_use {
                for cap in re.captures_iter(&content) {
                    add_by_stem(&cap[1], &mut targets);
                }
            }
        } else if rel.ends_with(".py") {
            if let Some(re) = &re_py_imp {
                for cap in re.captures_iter(&content) {
                    let raw = cap.get(1).or_else(|| cap.get(2)).map(|m| m.as_str()).unwrap_or("");
                    if let Some(last) = raw.split('.').last() {
                        add_by_stem(last, &mut targets);
                    }
                }
            }
        } else if let Some(re) = &re_js_imp {
            for cap in re.captures_iter(&content) {
                let raw = cap
                    .get(1)
                    .or_else(|| cap.get(2))
                    .or_else(|| cap.get(3))
                    .map(|m| m.as_str())
                    .unwrap_or("");
                if raw.starts_with('.') {
                    // Resolve relative path cleanly
                    let norm = if parent_dir.is_empty() {
                        raw.trim_start_matches("./").to_string()
                    } else {
                        format!("{parent_dir}/{}", raw.trim_start_matches("./"))
                    };
                    for ext in ["", ".ts", ".tsx", ".js", ".jsx", ".dart", "/index.ts", "/index.js"] {
                        let cand = format!("{norm}{ext}");
                        if rel_set.contains(&cand) && &cand != rel {
                            targets.insert(cand);
                        }
                    }
                }
                if let Some(last_seg) = raw.rsplit('/').next() {
                    let stem = last_seg
                        .split('.')
                        .next()
                        .unwrap_or(last_seg);
                    add_by_stem(stem, &mut targets);
                }
            }
        }

        for t in targets {
            edges.entry(rel.clone()).or_default().push(t.clone());
            rev_edges.entry(t).or_default().push(rel.clone());
        }
    }

    CodeGraph {
        nodes: rel_files,
        edges,
        rev_edges,
    }
}

fn exec_graph_map(root: &Path, max_files: usize) -> Result<String, String> {
    let mut out = format!("# Code Knowledge Graph (Graphify-Style): {}\n\n", root.display());

    // 1. Surface existing Graphify CLI output immediately if present
    let graphify_report = root.join("graphify-out").join("GRAPH_REPORT.md");
    if graphify_report.is_file() {
        if let Ok(txt) = fs::read_to_string(&graphify_report) {
            out.push_str("## Existing `graphify-out/GRAPH_REPORT.md` Detected\n");
            out.push_str(&truncate_chars(txt.trim(), 3500));
            out.push_str("\n\n---\n\n");
        }
    }

    // 2. Deterministic Pure-Rust Dependency Graph (0ms, works on macOS/Windows/Ubuntu offline)
    let g = build_code_graph(root, max_files);
    let total_edges: usize = g.edges.values().map(|v| v.len()).sum();

    let mut god_nodes: Vec<(&String, usize, usize)> = g
        .nodes
        .iter()
        .map(|n| {
            let in_d = g.rev_edges.get(n).map(|v| v.len()).unwrap_or(0);
            let out_d = g.edges.get(n).map(|v| v.len()).unwrap_or(0);
            (n, in_d, out_d)
        })
        .collect();
    god_nodes.sort_by(|a, b| (b.1 + b.2).cmp(&(a.1 + a.2)).then(b.1.cmp(&a.1)));

    // Community clustering by module/folder
    let mut communities: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for n in &g.nodes {
        let comm = n
            .split('/')
            .take(2)
            .collect::<Vec<_>>()
            .join("/");
        let comm_key = if n.contains('/') {
            Path::new(n)
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or(comm)
        } else {
            "(root)".to_string()
        };
        let entry = communities.entry(comm_key).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += g.edges.get(n).map(|v| v.len()).unwrap_or(0);
    }

    // Detect direct 2-node dependency cycles (A <-> B)
    let mut cycles: Vec<(String, String)> = Vec::new();
    for (a, deps) in &g.edges {
        for b in deps {
            if a < b {
                if let Some(b_deps) = g.edges.get(b) {
                    if b_deps.contains(a) {
                        cycles.push((a.clone(), b.clone()));
                    }
                }
            }
        }
    }

    out.push_str(&format!(
        "- **Code Nodes**: {} | **Directed Import/Module Edges**: {} | **Communities**: {} | **2-Node Cycles**: {}\n\n",
        g.nodes.len(),
        total_edges,
        communities.len(),
        cycles.len()
    ));

    out.push_str("## God Nodes (Highest Architectural Coupling)\n| File | Dependents (In) | Dependencies (Out) | Degree |\n|---|---:|---:|---:|\n");
    for (n, ind, outd) in god_nodes.iter().take(15) {
        if *ind + *outd == 0 {
            continue;
        }
        out.push_str(&format!("| `{n}` | {ind} | {outd} | {} |\n", ind + outd));
    }

    out.push_str("\n## Module Communities\n");
    let mut comm_vec: Vec<_> = communities.into_iter().collect();
    comm_vec.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    for (c, (files_cnt, edge_cnt)) in comm_vec.into_iter().take(15) {
        out.push_str(&format!("- **`{c}`**: {files_cnt} files, {edge_cnt} outgoing edges\n"));
    }

    if !cycles.is_empty() {
        out.push_str("\n## Circular Dependencies Detected\n");
        for (a, b) in cycles.iter().take(12) {
            out.push_str(&format!("- `{a}` ⇄ `{b}`\n"));
        }
    }

    out.push_str("\n> Tip: Run `project_analyzer(action='impact_trace', target='<file_or_module>')` before editing any God Node to inspect its exact 3-hop Blast Radius.\n");
    Ok(truncate_chars(&out, 18_000))
}

fn exec_impact_trace(root: &Path, target: &str) -> Result<String, String> {
    let needle = target.trim().to_lowercase();
    if needle.is_empty() {
        return Err("Missing 'target' (file path or module name) for impact_trace.".to_string());
    }
    let g = build_code_graph(root, 1200);
    let matched: Vec<String> = g
        .nodes
        .iter()
        .filter(|n| n.to_lowercase() == needle || n.to_lowercase().contains(&needle))
        .cloned()
        .collect();
    if matched.is_empty() {
        return Err(format!(
            "No code node matched '{target}' in {} ({} files indexed).",
            root.display(),
            g.nodes.len()
        ));
    }

    let focus = matched
        .iter()
        .min_by_key(|n| n.len())
        .cloned()
        .unwrap_or_else(|| matched[0].clone());

    // BFS upstream dependents (Blast Radius up to depth 3)
    let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut queue: std::collections::VecDeque<(String, usize)> = std::collections::VecDeque::new();
    let mut by_hop: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    visited.insert(focus.clone());
    queue.push_back((focus.clone(), 0));
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= 3 {
            continue;
        }
        if let Some(parents) = g.rev_edges.get(&cur) {
            for p in parents {
                if visited.insert(p.clone()) {
                    by_hop.entry(depth + 1).or_default().push(p.clone());
                    queue.push_back((p.clone(), depth + 1));
                }
            }
        }
    }

    let direct_deps = g.edges.get(&focus).cloned().unwrap_or_default();
    let total_blast: usize = by_hop.values().map(|v| v.len()).sum();
    let risk = match total_blast {
        0..=2 => "LOW (isolated change)",
        3..=7 => "MEDIUM (check direct callers & tests)",
        _ => "HIGH (God Node — verify full caller chain & run full test suite)",
    };

    let mut out = format!(
        "# Impact Trace & Blast Radius: `{focus}`\n\
         - **Total Blast Radius (≤3 hops)**: {total_blast} dependent file(s) — **Risk: {risk}**\n\
         - **Direct Dependencies (Imports)**: {}\n\n",
        if direct_deps.is_empty() {
            "none".to_string()
        } else {
            direct_deps.iter().map(|d| format!("`{d}`")).collect::<Vec<_>>().join(", ")
        }
    );

    if by_hop.is_empty() {
        out.push_str("## Upstream Dependents (Callers)\n- No other files directly import this module.\n");
    } else {
        out.push_str("## Upstream Dependents (Blast Radius)\n");
        for (hop, list) in by_hop {
            out.push_str(&format!("- **Hop {hop}** ({}): {}\n", list.len(), list.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ")));
        }
    }
    Ok(out)
}

pub async fn exec_project_analyzer(args: &Value, cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("overview")
        .trim()
        .to_lowercase();
    let root = resolve_root(cwd, args)?;

    match action.as_str() {
        "overview" => {
            let depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
            exec_overview(&root, depth)
        }
        "repomap" => {
            let max_files = args.get("max_files").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            exec_repomap(&root, max_files)
        }
        "dependencies" => exec_dependencies(&root),
        "git_insights" => exec_git_insights(&root).await,
        "pack_context" => exec_pack_context(&root, args),
        "graph_map" | "graph" => {
            let max_files = args.get("max_files").and_then(|v| v.as_u64()).unwrap_or(600) as usize;
            exec_graph_map(&root, max_files)
        }
        "impact_trace" | "blast_radius" => {
            let target = args
                .get("target")
                .or_else(|| args.get("file"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            exec_impact_trace(&root, target)
        }
        _ => Err(format!(
            "Unsupported project_analyzer action '{action}'. Use: overview, repomap, dependencies, git_insights, pack_context, graph_map, impact_trace."
        )),
    }
}
