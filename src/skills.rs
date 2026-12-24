use crate::config::state_dir;
use crate::security;
use crate::tools::truncate_chars;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub source: String, // "hq" | "agents" | "hermes"
    pub path: String,
    pub editable: bool,
}

pub fn hq_skills_dir() -> PathBuf {
    state_dir().join("hq_skills")
}

/// Seed 3 built-in Master Workflow Skills (Deep Project Audit, Executive Report Studio, Deep Research STORM)
/// into `~/.agent-command/hq_skills/` if not already present (never overwrites user edits).
pub fn ensure_builtin_master_skills() {
    let builtins: &[(&str, &str)] = &[
        (
            "deep-project-audit",
            "---\n\
name: deep-project-audit\n\
description: Quy trình phân tích toàn diện mọi dự án (Codebase, Mobile, Web, Backend, Data/Docs) lấy cảm hứng từ Repomix + Aider RepoMap + Tokei.\n\
---\n\
# Deep Project Audit Workflow\n\n\
Khi người dùng yêu cầu phân tích một dự án bất kỳ:\n\
1. **Lập kế hoạch (`task_planner`)**: Tạo kế hoạch 4–5 bước rõ ràng.\n\
2. **Tổng quan & Bản đồ kiến trúc (`project_analyzer`)**: Chạy `overview` (tech stack, LOC, cây thư mục), `repomap` (symbol index), `dependencies` (gói phụ thuộc + quét lộ secret), và `git_insights` (hotspots + lịch sử).\n\
3. **Đọc tài liệu & dữ liệu đính kèm (`document_reader`, `data_analyzer`)**: Nếu dự án có PDF/DOCX/XLSX/CSV/PPTX, đọc và phân tích số liệu thực tế.\n\
4. **Đánh giá đa góc nhìn (dùng `delegate_task` nếu dự án lớn)**:\n\
   - Kiến trúc & khả năng mở rộng\n\
   - Bảo mật & nợ kỹ thuật\n\
   - Hiệu năng & độ ổn định\n\
   - Đề xuất lộ trình cải tiến có thứ tự ưu tiên (P0/P1/P2)\n\
5. **Xuất báo cáo chuyên nghiệp (`report_generator`)**: Nếu người dùng cần file nộp/trình bày, xuất báo cáo HTML / PDF / DOCX / XLSX kèm biểu đồ & KPI.\n",
        ),
        (
            "executive-report-studio",
            "---\n\
name: executive-report-studio\n\
description: Quy trình viết báo cáo điều hành chuyên nghiệp đa định dạng (HTML, PDF A4, Word DOCX, Excel XLSX, PowerPoint PPTX, Biểu đồ Chart) lấy cảm hứng từ DeerFlow & GPT-Researcher.\n\
---\n\
# Executive Report Studio Workflow\n\n\
Khi người dùng yêu cầu viết báo cáo:\n\
1. **Thu thập bằng chứng thực tế**: Không bịa số liệu; luôn trích xuất số liệu thật bằng `project_analyzer`, `document_reader`, `data_analyzer`, `web_search` / `web_fetch`.\n\
2. **Cấu trúc chuẩn điều hành**:\n\
   - Tóm tắt điều hành (Executive Summary + 3–5 KPI nổi bật)\n\
   - Bối cảnh & Phương pháp phân tích\n\
   - Phát hiện chi tiết (có bảng số liệu, sơ đồ Mermaid hoặc biểu đồ PNG tạo bằng `report_generator(format='chart')`)\n\
   - Phân tích rủi ro & Cơ hội\n\
   - Khuyến nghị hành động theo lộ trình (Ngắn hạn / Trung hạn / Dài hạn)\n\
   - Nguồn trích dẫn & Phụ lục\n\
3. **Xuất đúng định dạng người dùng cần**: Gọi `report_generator` với `format='pdf'` (hoặc `html`, `docx`, `xlsx`, `pptx`) và trả đường dẫn tệp rõ ràng.\n",
        ),
        (
            "deep-research-storm",
            "---\n\
name: deep-research-storm\n\
description: Quy trình nghiên cứu sâu đa nguồn & đối chiếu chéo lấy cảm hứng từ Stanford STORM & GPT-Researcher.\n\
---\n\
# Deep Research STORM Workflow\n\n\
Khi người dùng yêu cầu nghiên cứu một chủ đề, công nghệ hoặc thị trường:\n\
1. **Phân rã câu hỏi (`task_planner`)**: Chia chủ đề thành 3–5 góc nhìn độc lập (Kỹ thuật, Chi phí/Kinh doanh, Rủi ro, Đối thủ/Giải pháp thay thế).\n\
2. **Thu thập đa nguồn**: Kết hợp `web_search`, `web_fetch`, `browser_control` (cho trang động) và `document_reader` (nếu có tài liệu nội bộ).\n\
3. **Kiểm chứng chéo**: So sánh ít nhất 2 nguồn độc lập cho các con số quan trọng; ghi rõ ngày cập nhật và URL nguồn.\n\
4. **Tổng hợp & Xuất báo cáo**: Trình bày rõ ràng, bảng so sánh phương án, khuyến nghị tối ưu, và xuất PDF/DOCX/HTML bằng `report_generator` nếu người dùng yêu cầu.\n",
        ),
    ];

    let root = hq_skills_dir();
    let _ = fs::create_dir_all(&root);
    for (slug, content) in builtins {
        let dir = root.join(slug);
        let file = dir.join("SKILL.md");
        if !file.is_file() {
            let _ = fs::create_dir_all(&dir);
            let _ = fs::write(&file, content);
        }
    }
}

pub fn soul_path() -> PathBuf {
    state_dir().join("hq_soul.md")
}

pub fn read_soul_md() -> String {
    let p = soul_path();
    if let Ok(text) = fs::read_to_string(&p) {
        if !text.trim().is_empty() {
            return text;
        }
    }
    String::new()
}

pub fn write_soul_md(content: &str) -> Result<String, String> {
    let p = soul_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&p, content).map_err(|e| format!("Failed writing SOUL.md: {e}"))?;
    Ok(p.display().to_string())
}

fn validate_skill_slug(raw: &str) -> Result<String, String> {
    let slug = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else if c.is_whitespace() {
                '-'
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches(|c| c == '-' || c == '_')
        .to_string();
    if slug.len() < 2 || slug.len() > 64 {
        return Err("Skill name must be 2..64 alphanumeric/-/_ characters.".to_string());
    }
    if slug.contains("..") || slug.contains('/') || slug.contains('\\') {
        return Err("Invalid skill name.".to_string());
    }
    Ok(slug)
}

fn parse_frontmatter_meta(content: &str, fallback_name: &str) -> (String, String) {
    let mut name = fallback_name.to_string();
    let mut desc = String::new();
    let trimmed = content.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end_idx) = rest.find("\n---") {
            let fm = &rest[..end_idx];
            for line in fm.lines() {
                let s = line.trim();
                if let Some(v) = s.strip_prefix("name:") {
                    let clean = v.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        name = clean.to_string();
                    }
                } else if let Some(v) = s.strip_prefix("description:") {
                    let clean = v.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        desc = clean.to_string();
                    }
                }
            }
        }
    }
    if desc.is_empty() {
        // Take first non-heading non-empty line as description
        for line in trimmed.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with("---") || s.starts_with('#') {
                continue;
            }
            desc = truncate_chars(s, 140);
            break;
        }
    }
    (name, desc)
}

pub fn discover_all_skills() -> Vec<SkillInfo> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let roots: Vec<(PathBuf, &str, bool, usize)> = vec![
        (hq_skills_dir(), "hq", true, 3),
        (home.join(".agents").join("skills"), "agents", false, 3),
        (home.join(".hermes").join("skills"), "hermes", false, 4),
    ];

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<SkillInfo> = Vec::new();

    for (root, source, editable, max_depth) in roots {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root)
            .follow_links(true)
            .max_depth(max_depth)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.file_name().to_string_lossy() != "SKILL.md" {
                continue;
            }
            let Some(parent_dir) = entry.path().parent() else {
                continue;
            };
            let folder_name = parent_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("skill")
                .to_string();
            let key = folder_name.to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            let Ok(content) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let (fm_name, desc) = parse_frontmatter_meta(&content, &folder_name);
            let final_name = if fm_name.trim().is_empty() {
                folder_name
            } else {
                fm_name
            };
            seen.insert(key);
            out.push(SkillInfo {
                name: final_name,
                description: desc,
                source: source.to_string(),
                path: entry.path().display().to_string(),
                editable,
            });
        }
    }

    out.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "hq" => 0,
            "agents" => 1,
            _ => 2,
        };
        rank(&a.source)
            .cmp(&rank(&b.source))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

pub fn find_skill(name: &str) -> Option<SkillInfo> {
    let needle = name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let all = discover_all_skills();
    if let Some(exact) = all.iter().find(|s| s.name.to_lowercase() == needle) {
        return Some(exact.clone());
    }
    all.into_iter().find(|s| {
        Path::new(&s.path)
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|f| f.to_lowercase() == needle)
            .unwrap_or(false)
    })
}

pub fn create_or_update_skill(
    raw_name: &str,
    description: &str,
    body: &str,
    extra_files: Option<&serde_json::Map<String, Value>>,
) -> Result<SkillInfo, String> {
    let slug = validate_skill_slug(raw_name)?;
    let dir = hq_skills_dir().join(&slug);
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create skill dir: {e}"))?;

    let clean_body = body.trim();
    let final_md = if clean_body.starts_with("---") {
        format!("{clean_body}\n")
    } else {
        let desc_clean = description.trim().replace('\n', " ");
        format!(
            "---\nname: {slug}\ndescription: \"{}\"\n---\n\n{}\n",
            desc_clean.replace('"', "\\\""),
            clean_body
        )
    };
    let skill_file = dir.join("SKILL.md");
    fs::write(&skill_file, &final_md).map_err(|e| format!("Failed writing SKILL.md: {e}"))?;

    if let Some(files) = extra_files {
        for (rel_name, val) in files {
            let rel = rel_name.trim();
            if rel.is_empty() || rel.contains("..") || rel.starts_with('/') || rel.starts_with('\\') {
                continue;
            }
            if let Some(text) = val.as_str() {
                let target = dir.join(rel);
                if let Some(p) = target.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let _ = fs::write(&target, text);
            }
        }
    }

    let (nm, desc) = parse_frontmatter_meta(&final_md, &slug);
    Ok(SkillInfo {
        name: nm,
        description: desc,
        source: "hq".to_string(),
        path: skill_file.display().to_string(),
        editable: true,
    })
}

pub fn delete_hq_skill(raw_name: &str) -> Result<String, String> {
    let slug = validate_skill_slug(raw_name)?;
    let dir = hq_skills_dir().join(&slug);
    if !dir.is_dir() {
        return Err(format!("HQ skill '{slug}' does not exist in {}", hq_skills_dir().display()));
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("Failed deleting skill '{slug}': {e}"))?;
    Ok(format!("Deleted HQ skill '{slug}'."))
}

pub async fn exec_skill_manager(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "list" => {
            let source_filter = args
                .get("source")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty());
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n.clamp(1, 200) as usize)
                .unwrap_or(80);
            let all = discover_all_skills();
            let filtered: Vec<SkillInfo> = all
                .into_iter()
                .filter(|s| source_filter.as_deref().map(|f| s.source == f).unwrap_or(true))
                .collect();
            let total = filtered.len();
            let mut out = format!("Total skills found: {total} (showing up to {limit})\n");
            for s in filtered.into_iter().take(limit) {
                out.push_str(&format!(
                    "- [{}] {}: {}\n",
                    s.source,
                    s.name,
                    truncate_chars(&s.description, 110)
                ));
            }
            Ok(out)
        }
        "search" => {
            let query = args
                .get("query")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if query.is_empty() {
                return Err("Missing 'query' for skill search.".to_string());
            }
            let all = discover_all_skills();
            let mut hits = Vec::new();
            for s in all {
                if s.name.to_lowercase().contains(&query)
                    || s.description.to_lowercase().contains(&query)
                {
                    hits.push(s);
                    continue;
                }
                if hits.len() < 30 {
                    if let Ok(txt) = fs::read_to_string(&s.path) {
                        if txt.to_lowercase().contains(&query) {
                            hits.push(s);
                        }
                    }
                }
            }
            if hits.is_empty() {
                return Ok(format!("No skills matched '{query}'."));
            }
            let mut out = format!("Matched {} skill(s) for '{query}':\n", hits.len());
            for s in hits.into_iter().take(40) {
                out.push_str(&format!(
                    "- [{}] {} ({}): {}\n",
                    s.source,
                    s.name,
                    s.path,
                    truncate_chars(&s.description, 110)
                ));
            }
            Ok(out)
        }
        "read" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'name' to read skill.")?;
            let Some(skill) = find_skill(name) else {
                return Err(format!("Skill '{name}' not found in hq/agents/hermes skills."));
            };
            let content = fs::read_to_string(&skill.path)
                .map_err(|e| format!("Failed reading {}: {e}", skill.path))?;
            Ok(format!(
                "Skill: {} [{}]\nPath: {}\n\n{}",
                skill.name,
                skill.source,
                skill.path,
                truncate_chars(&content, 20_000)
            ))
        }
        "create" | "edit" | "update" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'name' for skill create/edit.")?;
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("Reusable procedural skill created by HQ Agent");
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'content' (Markdown instructions) for skill.")?;
            let extra = args.get("files").and_then(|v| v.as_object());
            let saved = create_or_update_skill(name, description, content, extra)?;
            Ok(format!(
                "Saved HQ Skill '{}' at {}.\nIt is immediately active and reusable in future sessions.",
                saved.name, saved.path
            ))
        }
        "delete" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'name' to delete.")?;
            delete_hq_skill(name)
        }
        "install_github" | "install_url" => {
            let raw_url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'url' (GitHub repo or raw SKILL.md URL).")?
                .trim();
            let raw_md_url = normalize_github_skill_url(raw_url);
            let resp = http
                .get(&raw_md_url)
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
                .map_err(|e| format!("Download skill failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {} fetching {raw_md_url}", resp.status()));
            }
            let text = resp.text().await.map_err(|e| e.to_string())?;
            if text.trim().is_empty() {
                return Err("Downloaded SKILL.md is empty.".to_string());
            }
            let inferred_name = args
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .unwrap_or_else(|| infer_skill_name_from_url(raw_url));
            let audit = security::audit_content(&inferred_name, &text);
            let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            if audit.risk_level == "high" && !force {
                return Err(format!(
                    "Security audit BLOCKED installing skill '{}' (risk=high):\n{}\nPass force=true only if you explicitly trust this source.",
                    inferred_name,
                    audit.findings.join("\n")
                ));
            }
            let saved = create_or_update_skill(&inferred_name, "", &text, None)?;
            Ok(format!(
                "Installed skill '{}' (security={}) from {} into {}",
                saved.name, audit.risk_level, raw_md_url, saved.path
            ))
        }
        "audit" => {
            if let Some(name) = args.get("name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                let Some(skill) = find_skill(name) else {
                    return Err(format!("Skill '{name}' not found."));
                };
                let txt = fs::read_to_string(&skill.path).map_err(|e| e.to_string())?;
                let rep = security::audit_content(&skill.name, &txt);
                return Ok(format!(
                    "Security Audit for '{}' [{}]: risk_level={}\n{}",
                    skill.name,
                    skill.source,
                    rep.risk_level,
                    if rep.findings.is_empty() { "No issues found.".to_string() } else { rep.findings.join("\n") }
                ));
            }
            let hq_only: Vec<_> = discover_all_skills().into_iter().filter(|s| s.source == "hq").collect();
            if hq_only.is_empty() {
                return Ok("No HQ custom skills to audit yet.".to_string());
            }
            let mut lines = Vec::new();
            for s in hq_only {
                let txt = fs::read_to_string(&s.path).unwrap_or_default();
                let rep = security::audit_content(&s.name, &txt);
                lines.push(format!("- {}: {} ({} finding(s))", s.name, rep.risk_level, rep.findings.len()));
                for f in rep.findings {
                    lines.push(format!("    {f}"));
                }
            }
            Ok(lines.join("\n"))
        }
        "search_hub" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'query' for search_hub.")?
                .trim();
            let resp = http
                .get("https://api.github.com/search/repositories")
                .query(&[
                    ("q", format!("{query} agent skill SKILL.md")),
                    ("sort", "stars".to_string()),
                    ("per_page", "8".to_string()),
                ])
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
                .map_err(|e| format!("GitHub skill hub search failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("GitHub API HTTP {}", resp.status()));
            }
            let val: Value = resp.json().await.map_err(|e| e.to_string())?;
            let items = val.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            if items.is_empty() {
                return Ok(format!("No GitHub skill repos matched '{query}'."));
            }
            let mut out = format!("Top GitHub Skill repos for '{query}':\n");
            for item in items {
                let full = item.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
                let stars = item.get("stargazers_count").and_then(|v| v.as_u64()).unwrap_or(0);
                let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
                let url = item.get("html_url").and_then(|v| v.as_str()).unwrap_or("");
                out.push_str(&format!("- {full} ({stars}★) — {}\n  {url}\n", truncate_chars(desc, 110)));
            }
            Ok(out)
        }
        "read_soul" => {
            let s = read_soul_md();
            if s.is_empty() {
                Ok("SOUL.md is currently empty. Use action='write_soul' to save persistent rules/identity/learned preferences.".to_string())
            } else {
                Ok(s)
            }
        }
        "write_soul" => {
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'content' for write_soul.")?;
            let path = write_soul_md(content)?;
            Ok(format!("Updated SOUL.md at {path} ({} chars).", content.len()))
        }
        _ => Err(format!(
            "Unsupported skill_manager action '{action}'. Use: list, search, read, create, edit, delete, install_github, search_hub, audit, read_soul, write_soul."
        )),
    }
}

fn normalize_github_skill_url(url: &str) -> String {
    if url.contains("raw.githubusercontent.com") {
        return url.to_string();
    }
    // Convert https://github.com/owner/repo/blob/branch/path/SKILL.md -> raw
    if let Ok(re) = Regex::new(r"^https?://github\.com/([^/]+)/([^/]+)/blob/([^/]+)/(.+)$") {
        if let Some(cap) = re.captures(url) {
            return format!(
                "https://raw.githubusercontent.com/{}/{}/{}/{}",
                &cap[1], &cap[2], &cap[3], &cap[4]
            );
        }
    }
    // Convert https://github.com/owner/repo -> raw main SKILL.md
    if let Ok(re) = Regex::new(r"^https?://github\.com/([^/]+)/([^/]+)/?$") {
        if let Some(cap) = re.captures(url) {
            return format!(
                "https://raw.githubusercontent.com/{}/{}/main/SKILL.md",
                &cap[1], &cap[2]
            );
        }
    }
    url.to_string()
}

fn infer_skill_name_from_url(url: &str) -> String {
    let parts: Vec<&str> = url
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != "SKILL.md" && *s != "main" && *s != "blob")
        .collect();
    parts
        .last()
        .copied()
        .unwrap_or("imported-skill")
        .to_string()
}
