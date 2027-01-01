use crate::providers::{LlmMessage, LlmToolDef};
use regex::Regex;
use std::collections::HashSet;

/// Core always-on tools (~900 tokens vs ~6,800 tokens for all tools -> keeps small/proxy models sharp).
pub const CORE_TOOL_NAMES: &[&str] = &[
    "read_file",
    "edit_file",
    "write_file",
    "search_files",
    "list_dir",
    "run_command",
    "desktop_control",
    "process_manage",
    "tool_search",
    "ask_user",
];

pub struct ToolGroupSpec {
    pub id: &'static str,
    pub summary: &'static str,
    pub tools: &'static [&'static str],
    pub keywords: &'static [&'static str],
}

pub const TOOL_GROUPS: &[ToolGroupSpec] = &[
    ToolGroupSpec {
        id: "desktop",
        summary: "GUI desktop control across Windows/macOS/Ubuntu (screenshot, UIA/AX tree, click, hotkey, focus_window, clipboard, system_info) + background processes",
        tools: &["desktop_control", "process_manage"],
        keywords: &[
            "desktop", "window", "cửa sổ", "màn hình", "screenshot", "chụp ảnh", "click", "bấm",
            "gõ phím", "hotkey", "phím tắt", "clipboard", "mở app", "open_app", "focus", "scroll",
            "system_info", "cpu", "ram", "process", "tiến trình", "windows", "macos", "ubuntu",
            "gui", "ui automation", "accessibility", "agent-desktop", "set_value", "snapshot",
        ],
    },
    ToolGroupSpec {
        id: "browser",
        summary: "Real Chrome/Edge CDP automation & Live UI Auditor (audit_page: console errors, uncaught JS exceptions, failed requests, DOM/CSS metrics + screenshot; persistent profiles, click, type, eval_js) + web search & fetch",
        tools: &["browser_control", "web_search", "web_fetch"],
        keywords: &[
            "browser", "trình duyệt", "chrome", "edge", "http://", "https://", "localhost", "website", "trang web",
            "giao diện", "ui ", " ux", "ui/ux", "web ", "css", "html", "frontend", "trang trắng",
            "không hiển thị", "không thấy", "lỗi hiển thị", "render", "console", "audit_page",
            "tìm trên mạng", "search web", "lên mạng", "github.com", "crawl", "scrape", "snapshot_dom",
            "scrapling", "css selector", "cào dữ liệu", "trích xuất web", "obscura",
        ],
    },
    ToolGroupSpec {
        id: "reports",
        summary: "Codebase/project deep analyzer (Repomix/RepoMap/Tokei/Git), universal document reader (PDF/DOCX/XLSX/PPTX/Audio), executive report/chart generator (HTML/PDF/DOCX/XLSX/PPTX), & OfficeCLI native DOM/batch/validate/visual QA studio",
        tools: &["project_analyzer", "document_reader", "report_generator", "office_studio"],
        keywords: &[
            "báo cáo", "report", ".pdf", " pdf", ".docx", "word ", "word.", "tạo file word", ".xlsx", "excel", ".pptx", "slide", "powerpoint",
            "thuyết trình", "làm slide", "bảng tính", "financial model", "pitch deck", "officecli", "tracked changes", "template word",
            "chart", "biểu đồ", "phân tích dự án", "repomap", "repomix", "kiểm toán", "audit dự án",
            "tài liệu", "audio", ".mp3", ".wav", "whisper", "transcribe", "gỡ băng", "git_insights", "pack_context",
            "graphify", "graph_map", "impact_trace", "blast radius", "đồ thị", "bán kính ảnh hưởng", "god node",
            "kiến trúc dự án", "phụ thuộc", "codebase",
        ],
    },
    ToolGroupSpec {
        id: "data",
        summary: "Data Science & Analytics Lab (CSV/Excel/SQLite profile, SQL query, anomaly detection, trend forecast) + on-demand Python worker",
        tools: &["data_analyzer", "python_exec"],
        keywords: &[
            "dữ liệu", ".csv", " csv", ".tsv", "sqlite", "pandas", "numpy", "scipy", "sklearn",
            "python_exec", "anomaly", "bất thường", "forecast", "dự báo", "thống kê", "pillow",
        ],
    },
    ToolGroupSpec {
        id: "media_bridges",
        summary: "AI image & video generation (OpenAI/fal.ai), Vietnamese Neural TTS (edge_tts), and Telegram/Discord/Webhook chat bridges",
        tools: &["media_generate", "chat_bridge"],
        keywords: &[
            "tts", "giọng nói", "đọc văn bản", "tạo ảnh", "generate_image", "vẽ ảnh", "video",
            "fal.ai", "telegram", "discord", "webhook", "bridge", "gửi tin nhắn", "media",
        ],
    },
    ToolGroupSpec {
        id: "skills_plugins",
        summary: "Self-learning Skills, SOUL.md, Plugins, Checkpoints/Rollback, Long-term Memory, & Session Search",
        tools: &["skill_manager", "plugin_manager", "checkpoint_manager", "session_search", "memory_read", "memory_write", "handoff_manager", "multi_edit", "code_intel"],
        keywords: &[
            "skill", "plugin", "soul", "checkpoint", "rollback", "khôi phục", "bảo mật", "security",
            "session_search", "lịch sử", "nhớ lại", "tự học", "hub", "ponytail", "superpowers", "matt pocock",
            "repo", "kho repo", "vault", "github repo", "memory", "ghi nhớ", "multi_edit", "code_intel",
            "refactor", "symbol", "kiến trúc",
        ],
    },
    ToolGroupSpec {
        id: "automation",
        summary: "AI-OS PRO Orchestrator, Persistent SQLite Task Planner, Cron Scheduler (24/7 jobs), 6-Role Subagent delegation, Parallel Swarm (delegate_swarm) & Multi-Machine Fleet/Omni Commander (fleet_control)",
        tools: &["aios_control", "task_planner", "schedule_task", "delegate_task", "delegate_swarm", "run_workflow", "fleet_control"],
        keywords: &[
            "kế hoạch", "plan", "planner", "cron", "lịch", "định kỳ", "schedule", "subagent",
            "delegate", "chia việc", "song song", "swarm", "parallel", "fan-out", "fleet", "đa máy",
            "windows", "ubuntu", "admin-pc", "remote", "omni", "/goal", "hẹn giờ", "ai-os", "aios", "qc gate", "evidence",
            "bằng chứng", "ngân sách", "budget", "proposal", "nghiệm thu", "state machine", "dlq",
            "backup", "dead letter", "usage report", "báo cáo token",
            "corel", "coreldraw", ".cdr", "freefall", "in ấn", "cmyk", "standee", "backdrop", "tem nhãn",
            "vector", "vecter", "tách vector", "tách vecter", "tách đối tượng", "tách logo", "tách nền",
            "trace", "powertrace", ".svg", "svg", "cnc", "laser", "khắc dấu", "silhouette", "lineart",
        ],
    },
    ToolGroupSpec {
        id: "design",
        summary: "HQ Design Studio Pro — Web, Mobile App (iOS/Android/Flutter/SwiftUI) & Graphic/Brand Design (DESIGN.md, multi-platform tokens, WCAG 2.2 audit, Retina 2x CDP visual preview & SVG asset/icon kits)",
        tools: &["design_studio"],
        keywords: &[
            "thiết kế", "design", "giao diện", "ui ", " ux", "ui/ux", "mockup", "wireframe",
            "prototype", "landing page", "trang chủ", "mobile app", "app di động", "flutter",
            "swiftui", "liquid glass", "poster", "banner", "logo", "svg", "brand", "thương hiệu",
            "name card", "danh thiếp", "social card", "bảng màu", "palette", "typography",
            "font", "wcag", "contrast", "tương phản", "design.md", "design token", "theme",
            "brochure", "packaging", "bao bì", "pitch deck", "app icon", "favicon", "thẩm mỹ",
            "critique", "đánh bóng ui", "bố cục", "layout",
        ],
    },
    ToolGroupSpec {
        id: "verify_network",
        summary: "Cross-platform build/test/device verifier (Flutter, iOS/Xcode, Android/Gradle/ADB, Next.js/Vite, Python, Rust, Go, .NET, CMake) + Hybrid Network/Router Automation (TCP probe, IPv4 CIDR, REST API, Netmiko SSH backup/diff/apply, Serial console)",
        tools: &["verify_project", "network_ops"],
        keywords: &[
            "router", "switch", "cisco", "mikrotik", "routeros", "juniper", "huawei", "fortigate",
            "aruba", "unifi", "openwrt", "vlan", "bgp", "ospf", "firewall", "tường lửa", "nat ",
            "subnet", "cidr", "netmiko", "snmp", "serial", "console", "cấu hình mạng", "thiết bị mạng",
            "ssh", "backup config", "running-config", "proxmox", "pfsense", "opnsense", "probe port",
            "verify_project", "xcode", "xcodebuild", "simctl", "android", "adb", "gradle", "apk",
            "dotnet", "cmake", "build app", "kiểm thử dự án", "chạy test", "verify build",
        ],
    },
];

/// Zero-roundtrip bilingual intent detector: pre-activates only relevant tool groups for turn 1.
pub fn detect_intent_groups(prompt: &str) -> HashSet<String> {
    let low = prompt.to_lowercase();
    let mut active = HashSet::new();
    for g in TOOL_GROUPS {
        if g.keywords.iter().any(|kw| low.contains(kw)) {
            active.insert(g.id.to_string());
        }
    }
    active
}

/// Filter the full tool list to Core Tools + active groups + bounded MCP/Plugin tools.
///
/// v5.5 Tool Schema Explosion Guard:
/// - Compact MCP servers (<= 12 tools, e.g. `mcp__hq_studio_vault__*` = 5 tools) are kept
///   available on every turn so Repo/Plugin Vault works immediately without extra roundtrips.
/// - `plugin__*` schemas are NEVER bulk-dumped when there are > 3 plugins (e.g. 52 compiled
///   plugins would bloat the LLM payload to 70+ schemas and crush tool-calling accuracy!).
///   Instead, large plugin libraries are invoked cleanly via `mcp__hq_studio_vault__vault_run_plugin`
///   or `plugin_manager`.
pub fn filter_tools_for_groups(
    all_tools: &[LlmToolDef],
    active_groups: &HashSet<String>,
) -> Vec<LlmToolDef> {
    let mut allowed: HashSet<&str> = CORE_TOOL_NAMES.iter().copied().collect();
    for g in TOOL_GROUPS {
        if active_groups.contains(g.id) {
            for t in g.tools {
                allowed.insert(*t);
            }
        }
    }
    let include_all = active_groups.contains("all");
    let other_mcp_count = all_tools
        .iter()
        .filter(|t| {
            t.name.starts_with("mcp__")
                && !t.name.starts_with("mcp__hq_studio_vault__")
                && !t.name.starts_with("mcp__hq_studio_aios__")
                && !t.name.starts_with("mcp__hq_second_brain__")
        })
        .count();
    let plugin_count = all_tools
        .iter()
        .filter(|t| t.name.starts_with("plugin__"))
        .count();

    // Always keep compact HQ Studio Vault tools (5 tools) and Second Brain tools (7 tools)
    // available on every turn so agents never lose Repo Vault or Second Brain visibility when
    // additional large MCP servers (e.g. cua-driver or 16-tool AI-OS) are enabled.
    let include_aios_mcp = include_all
        || active_groups.contains("automation")
        || active_groups.contains("skills_plugins");
    let include_desktop_mcp = include_all || active_groups.contains("desktop");
    let include_other_mcp =
        include_all || other_mcp_count <= 12 || active_groups.contains("skills_plugins");
    let include_plugins = if include_all {
        plugin_count <= 8
    } else {
        plugin_count <= 3
    };

    all_tools
        .iter()
        .filter(|t| {
            if t.name.starts_with("plugin__") {
                return include_plugins;
            }
            if t.name.starts_with("mcp__hq_studio_vault__")
                || t.name.starts_with("mcp__hq_second_brain__")
            {
                return true;
            }
            if t.name.starts_with("mcp__hq_studio_aios__") {
                return include_aios_mcp;
            }
            if t.name.starts_with("mcp__cua_driver__") || t.name.starts_with("mcp__freefall__") {
                return include_desktop_mcp || include_other_mcp;
            }
            if t.name.starts_with("mcp__") {
                return include_other_mcp;
            }
            include_all || allowed.contains(t.name.as_str())
        })
        .cloned()
        .collect()
}

/// Compact ~180-token catalog appended to workspace context so the LLM knows every available group.
pub fn build_tool_catalog_hint(active_groups: &HashSet<String>) -> String {
    let mut out = String::from("[On-Demand Toolsets — gọi `tool_search(enable_groups=[...])` nếu cần thêm:]\n");
    for g in TOOL_GROUPS {
        let state = if active_groups.contains(g.id) || active_groups.contains("all") {
            "ACTIVE"
        } else {
            "deferred"
        };
        out.push_str(&format!(
            "- `{}` [{}]: {} (tools: {})\n",
            g.id,
            state,
            g.summary,
            g.tools.join(", ")
        ));
    }
    out
}

/// Execute `tool_search`: dynamically activates requested groups or searches tool descriptions.
pub fn exec_tool_search(
    args: &serde_json::Value,
    all_tools: &[LlmToolDef],
    active_groups: &mut HashSet<String>,
) -> Result<String, String> {
    let mut newly_enabled = Vec::new();
    if let Some(arr) = args.get("enable_groups").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(gid) = item.as_str() {
                let clean = gid.trim().to_lowercase();
                if clean == "all" || TOOL_GROUPS.iter().any(|g| g.id == clean) {
                    if active_groups.insert(clean.clone()) {
                        newly_enabled.push(clean);
                    }
                }
            }
        }
    }
    if let Some(single) = args.get("group").and_then(|v| v.as_str()) {
        let clean = single.trim().to_lowercase();
        if clean == "all" || TOOL_GROUPS.iter().any(|g| g.id == clean) {
            if active_groups.insert(clean.clone()) {
                newly_enabled.push(clean);
            }
        }
    }

    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let mut matched_tools = Vec::new();
    if !query.is_empty() {
        for g in TOOL_GROUPS {
            let group_hit = g.id.contains(&query)
                || g.summary.to_lowercase().contains(&query)
                || g.tools.iter().any(|t| t.contains(&query));
            if group_hit {
                if active_groups.insert(g.id.to_string()) {
                    newly_enabled.push(g.id.to_string());
                }
            }
        }
        for t in all_tools {
            if t.name.to_lowercase().contains(&query)
                || t.description.to_lowercase().contains(&query)
            {
                matched_tools.push(format!("- `{}`: {}", t.name, t.description));
            }
        }
    }

    let active_list: Vec<String> = {
        let mut v: Vec<String> = active_groups.iter().cloned().collect();
        v.sort();
        v
    };
    let mut out = format!(
        "Toolsets updated. Newly enabled: [{}]. Currently active groups: [{}].\n",
        newly_enabled.join(", "),
        active_list.join(", ")
    );
    if !matched_tools.is_empty() {
        out.push_str("Matched tools (now loaded and callable immediately):\n");
        for line in matched_tools.iter().take(15) {
            out.push_str(line);
            out.push('\n');
        }
    } else if newly_enabled.is_empty() && query.is_empty() {
        out.push_str(&build_tool_catalog_hint(active_groups));
    } else {
        out.push_str("Enabled tool schemas are now loaded for your next tool call.\n");
    }
    Ok(out)
}

/// RTK-style (Rust Token Killer) smart CLI output compressor:
/// strips ANSI escape codes, carriage-return progress spam, and collapses repetitive build/download lines
/// while keeping 100% of errors, failures, stack traces, file:line refs, and summary lines.
pub fn compress_cli_output(raw: &str, max_chars: usize) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let ansi_re = Regex::new(r"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07]*\x07").ok();
    let clean = if let Some(re) = &ansi_re {
        re.replace_all(raw, "").into_owned()
    } else {
        raw.to_string()
    };

    let mut out_lines: Vec<String> = Vec::new();
    let mut suppressed_compile = 0usize;
    let mut suppressed_download = 0usize;
    let mut last_line = String::new();
    let mut repeat_count = 0usize;

    let flush_repeats = |out: &mut Vec<String>, count: &mut usize| {
        if *count > 0 {
            out.push(format!("  … (previous line repeated {} more time(s))", *count));
            *count = 0;
        }
    };

    for raw_line in clean.lines() {
        // Take the last segment after '\r' (strips terminal progress bars)
        let seg = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim_end();
        let trimmed = seg.trim();

        let is_important = {
            let low = trimmed.to_lowercase();
            low.contains("error")
                || low.contains("failed")
                || low.contains("panic")
                || low.contains("traceback")
                || low.contains("exception")
                || low.contains("warning:")
                || low.starts_with("exit code:")
                || low.starts_with("test result:")
                || low.contains("passed")
                || low.contains("--> ")
        };

        if !is_important {
            if trimmed.starts_with("Compiling ")
                || trimmed.starts_with("Checking ")
                || trimmed.starts_with("Building ")
                || trimmed.starts_with("Fresh ")
                || trimmed.starts_with("Blocking waiting for file lock")
            {
                suppressed_compile += 1;
                continue;
            }
            if trimmed.starts_with("Downloading ")
                || trimmed.starts_with("Downloaded ")
                || trimmed.starts_with("Collecting ")
                || trimmed.starts_with("Using cached ")
                || trimmed.starts_with("Requirement already satisfied")
                || trimmed.starts_with("Get:")
                || trimmed.starts_with("Unpacking ")
                || trimmed.starts_with("Setting up ")
            {
                suppressed_download += 1;
                continue;
            }
        }

        if !trimmed.is_empty() && seg == last_line {
            repeat_count += 1;
            continue;
        }
        flush_repeats(&mut out_lines, &mut repeat_count);
        last_line = seg.to_string();
        out_lines.push(seg.to_string());
    }
    flush_repeats(&mut out_lines, &mut repeat_count);

    let mut header = String::new();
    if suppressed_compile > 0 || suppressed_download > 0 {
        header.push_str(&format!(
            "[RTK compressed: collapsed {} build line(s), {} download/install line(s)]\n",
            suppressed_compile, suppressed_download
        ));
    }

    let joined = format!("{header}{}", out_lines.join("\n"));
    let total_chars = joined.chars().count();
    if total_chars <= max_chars {
        return joined;
    }
    // Keep head + tail (errors & final summaries are usually at the tail!)
    let head_budget = (max_chars * 45) / 100;
    let tail_budget = (max_chars * 45) / 100;
    let head: String = joined.chars().take(head_budget).collect();
    let tail: String = joined
        .chars()
        .skip(total_chars.saturating_sub(tail_budget))
        .collect();
    format!(
        "{head}\n\n… [RTK omitted {} middle chars for token efficiency] …\n\n{tail}",
        total_chars.saturating_sub(head_budget + tail_budget)
    )
}

/// Rolling Observation Masking (SWE-agent / JetBrains Research "The Complexity Trap"):
/// keeps the most recent `keep_recent_turns` tool outputs verbatim and collapses older bulky
/// tool outputs (> `min_mask_chars`) into compact 1-line metadata stubs BEFORE sending to the LLM.
/// Returns `(masked_messages, masked_count, saved_chars)`.
pub fn apply_observation_masking(
    messages: &[LlmMessage],
    keep_recent_tool_msgs: usize,
    min_mask_chars: usize,
) -> (Vec<LlmMessage>, usize, usize) {
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "tool")
        .map(|(i, _)| i)
        .collect();

    if tool_indices.len() <= keep_recent_tool_msgs {
        return (messages.to_vec(), 0, 0);
    }

    let cutoff_pos = tool_indices.len() - keep_recent_tool_msgs;
    let mask_set: HashSet<usize> = tool_indices[..cutoff_pos].iter().copied().collect();

    let mut masked_count = 0usize;
    let mut saved_chars = 0usize;
    let mut out = Vec::with_capacity(messages.len());

    for (idx, m) in messages.iter().enumerate() {
        if mask_set.contains(&idx) && m.content.chars().count() > min_mask_chars {
            let orig_len = m.content.chars().count();
            let line_cnt = m.content.lines().count();
            let tname = m.tool_name.as_deref().unwrap_or("tool");
            let first_line: String = m
                .content
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .chars()
                .take(100)
                .collect();
            let stub = format!(
                "[Observation masked: `{tname}` returned {orig_len} chars / {line_cnt} lines — head: \"{first_line}\" (re-run if needed)]"
            );
            saved_chars += orig_len.saturating_sub(stub.chars().count());
            masked_count += 1;
            let mut cloned = m.clone();
            cloned.content = stub;
            out.push(cloned);
        } else {
            out.push(m.clone());
        }
    }

    (out, masked_count, saved_chars)
}

/// Read-only tools that can execute concurrently via `futures_util::future::join_all`
/// whenever the LLM emits multiple tool calls in a single turn.
pub fn is_parallel_safe_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_dir"
            | "search_files"
            | "code_intel"
            | "project_analyzer"
            | "document_reader"
            | "data_analyzer"
            | "web_search"
            | "web_fetch"
            | "memory_read"
            | "session_search"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_design_group_bilingual_and_zero_false_positive() {
        assert!(detect_intent_groups("Hãy thiết kế giao diện app di động Flutter chuẩn Liquid Glass").contains("design"));
        assert!(detect_intent_groups("Design a Swiss poster and logo SVG with WCAG contrast audit").contains("design"));
        assert!(!detect_intent_groups("Fix the SQLite connection leak in storage.rs").contains("design"));
        assert!(detect_intent_groups("Sửa dự án tonghoptintuc bị lỗi giao diện không thấy gì").contains("browser"));
        assert!(detect_intent_groups("Kiểm tra trang web localhost:8090 bị trang trắng").contains("browser"));
    }

    #[test]
    fn core_tools_include_desktop_control() {
        assert!(CORE_TOOL_NAMES.contains(&"desktop_control"));
        assert!(CORE_TOOL_NAMES.contains(&"process_manage"));
    }

    #[test]
    fn desktop_group_exposes_cua_and_freefall_mcp_even_above_cap() {
        let mut all_tools = Vec::new();
        for i in 0..20 {
            all_tools.push(LlmToolDef {
                name: format!("mcp__cua_driver__tool_{i}"),
                description: "cua".to_string(),
                parameters: serde_json::json!({}),
            });
        }
        all_tools.push(LlmToolDef {
            name: "mcp__freefall__freefall_act".to_string(),
            description: "ff".to_string(),
            parameters: serde_json::json!({}),
        });
        let empty = HashSet::new();
        assert!(filter_tools_for_groups(&all_tools, &empty).is_empty());
        let mut desk = HashSet::new();
        desk.insert("desktop".to_string());
        let exposed = filter_tools_for_groups(&all_tools, &desk);
        assert!(exposed.iter().any(|t| t.name == "mcp__cua_driver__tool_0"));
        assert!(exposed.iter().any(|t| t.name == "mcp__freefall__freefall_act"));
    }

    #[test]
    fn second_brain_mcp_always_exposed_even_above_cap() {
        let mut all_tools = Vec::new();
        for i in 0..20 {
            all_tools.push(LlmToolDef {
                name: format!("mcp__cua_driver__tool_{i}"),
                description: "cua".to_string(),
                parameters: serde_json::json!({}),
            });
        }
        all_tools.push(LlmToolDef {
            name: "mcp__hq_second_brain__brain_search".to_string(),
            description: "search".to_string(),
            parameters: serde_json::json!({}),
        });
        let empty = HashSet::new();
        let exposed = filter_tools_for_groups(&all_tools, &empty);
        assert!(exposed.iter().any(|t| t.name == "mcp__hq_second_brain__brain_search"));
        assert!(!exposed.iter().any(|t| t.name == "mcp__cua_driver__tool_0"));
    }

    #[test]
    fn minimal_core_profile_keeps_schema_lean() {
        assert!(is_minimal_core_intent("đọc file Cargo.toml", &HashSet::new()));
        assert!(!is_minimal_core_intent("chụp màn hình desktop", &HashSet::from(["desktop".to_string()])));
        let long_prompt = "x".repeat(260);
        assert!(!is_minimal_core_intent(&long_prompt, &HashSet::new()));
        assert!(MINIMAL_CORE_TOOL_NAMES.len() <= 8);
    }
}

/// Pi-inspired minimal core toolset (~600 tokens) for tiny single-step lookups/edits.
pub const MINIMAL_CORE_TOOL_NAMES: &[&str] = &[
    "read_file",
    "edit_file",
    "write_file",
    "search_files",
    "list_dir",
    "run_command",
    "tool_search",
];

/// Returns true when the prompt is a short, focused coding/inspection request with no
/// specialized toolset keywords activated — safe to use the lean 7-tool Pi profile.
pub fn is_minimal_core_intent(prompt: &str, active_groups: &HashSet<String>) -> bool {
    active_groups.is_empty() && prompt.trim().chars().count() <= 180
}
