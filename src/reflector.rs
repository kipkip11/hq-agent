//! HQ Agent v7.1 Background Self-Improving Reflector (Chặng 2 — surpasses Hermes Agent):
//! Runs asynchronously after non-trivial sessions with ZERO added response latency:
//! 1. Deterministic Zero-Token User Persona Extraction -> persists recurring language,
//!    stack, style, and explicit user rules into SQLite `user_profile`.
//! 2. Autonomous Closed-Loop Skill Synthesis & Surgical Patching -> inspects complex
//!    successful trajectories (verified edits or error recoveries), optionally synthesizes
//!    a reusable `SKILL.md` OR surgically appends a verified tip into an existing skill,
//!    strictly gated by `review_engine::lint_skill_markdown` (>= 75) & secret redaction!

use crate::config::ProviderConfig;
use crate::providers::{self, LlmMessage, LlmStreamEvent};
use crate::review_engine;
use crate::security;
use crate::skills;
use crate::storage::Storage;
use crate::tools::truncate_chars;
use chrono::Utc;
use serde_json::Value;
use std::fs;
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ReflectionInput {
    pub session_id: String,
    pub cwd: String,
    pub user_prompt: String,
    pub actions: Vec<String>,
    pub files: Vec<String>,
    pub outcome_reply: String,
    pub ran_verification: bool,
    pub recovered_from_error: bool,
}

fn has_vietnamese_diacritics(text: &str) -> bool {
    const VI_CHARS: &str = "àáảãạăằắẳẵặâầấẩẫậèéẻẽẹêềếểễệìíỉĩịòóỏõọôồốổỗộơờớởỡợùúủũụưừứửữựỳýỷỹỵđ";
    text.to_lowercase().chars().any(|c| VI_CHARS.contains(c))
}

/// Deterministic zero-token User Persona & Preference extractor (runs locally in < 1ms).
pub fn extract_and_save_user_persona(storage: &Storage, input: &ReflectionInput) -> usize {
    let mut updates = 0usize;
    let prompt = input.user_prompt.trim();
    if prompt.is_empty() {
        return 0;
    }

    // 1. Preferred communication language
    if has_vietnamese_diacritics(prompt) {
        if storage
            .upsert_user_profile(
                "preferred_language",
                "language",
                "Tiếng Việt tự nhiên, súc tích, có dẫn link tệp cụ thể",
                0.80,
            )
            .is_ok()
        {
            updates += 1;
        }
    }

    // 2. Active engineering stacks observed from edited/inspected files
    let joined_files = input.files.join(" ").to_lowercase();
    let stack_signals: &[(&str, &str, &str)] = &[
        (".rs", "stack_rust", "Phát triển dự án Rust / Cargo (ưu tiên cargo test & release LTO)"),
        (".dart", "stack_flutter", "Phát triển app Flutter / Dart đa nền tảng (iOS/macOS/Windows/Ubuntu)"),
        (".py", "stack_python", "Phát triển dịch vụ Python / FastAPI (kiểm thử bằng pytest)"),
        (".swift", "stack_apple", "Phát triển ứng dụng Apple macOS/iOS (tuân thủ Apple HIG)"),
    ];
    for (ext, key, desc) in stack_signals {
        if joined_files.contains(ext) {
            if storage.upsert_user_profile(key, "stack", desc, 0.72).is_ok() {
                updates += 1;
            }
        }
    }

    // 3. Explicit user preference / style statements ("tôi muốn...", "luôn dùng...", "ưu tiên...")
    let low = prompt.to_lowercase();
    if low.contains("ngắn gọn") || low.contains("súc tích") {
        let _ = storage.upsert_user_profile("reply_style", "style", "Ưu tiên câu trả lời ngắn gọn, súc tích, đi thẳng vào giải pháp", 0.85);
        updates += 1;
    }
    if low.contains("apple hig") || low.contains("chuyên nghiệp và đẹp") {
        let _ = storage.upsert_user_profile("ui_standard", "style", "Giao diện chuẩn Apple HIG / studio cao cấp, sạch và sắc nét", 0.82);
        updates += 1;
    }
    if low.contains("test tới khi chạy được") || low.contains("kiểm thử thật") {
        let _ = storage.upsert_user_profile("qa_bar", "workflow", "Luôn chạy build/test thật đến khi xanh hoàn toàn mới bàn giao", 0.88);
        updates += 1;
    }
    updates
}

/// Surgically append a verified tip/rule into an existing SKILL.md without rewriting the file.
/// Returns `Ok(Some(path))` if patched, `Ok(None)` if duplicate/already present.
pub fn apply_surgical_skill_patch(
    skill_name: &str,
    section_title: &str,
    bullet_lines: &[String],
) -> Result<Option<String>, String> {
    let info = skills::find_skill(skill_name)
        .ok_or_else(|| format!("Skill '{skill_name}' not found for surgical patch."))?;
    let path = std::path::PathBuf::from(&info.path);
    let existing = fs::read_to_string(&path).map_err(|e| format!("Read skill failed: {e}"))?;

    let clean_bullets: Vec<String> = bullet_lines
        .iter()
        .map(|b| security::redact_secrets(b.trim()))
        .filter(|b| !b.is_empty() && !existing.contains(b.as_str()))
        .take(5)
        .collect();
    if clean_bullets.is_empty() {
        return Ok(None);
    }

    let date_tag = Utc::now().format("%Y-%m-%d");
    let mut patch_block = format!("\n\n## {} (Auto-Learned {})\n", section_title.trim(), date_tag);
    for b in &clean_bullets {
        let line = if b.starts_with('-') { b.clone() } else { format!("- {b}") };
        patch_block.push_str(&line);
        patch_block.push('\n');
    }

    let updated = format!("{}{}", existing.trim_end(), patch_block);
    let lint = review_engine::lint_skill_markdown(skill_name, &updated);
    if lint.score < 75 || lint.risk_level == "high" {
        return Err(format!(
            "Skill patch rejected by linter (score={}, risk={}): {}",
            lint.score,
            lint.risk_level,
            lint.issues.join("; ")
        ));
    }

    fs::write(&path, updated).map_err(|e| format!("Write patched skill failed: {e}"))?;
    Ok(Some(path.display().to_string()))
}

fn extract_json_from_llm(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
}

/// Spawn detached Background Reflector after a completed turn (0ms added to user latency).
pub fn spawn_background_reflection(
    storage: Arc<Storage>,
    http: reqwest::Client,
    provider: ProviderConfig,
    model_name: String,
    input: ReflectionInput,
) {
    tokio::spawn(async move {
        // Phase A: Always run zero-token deterministic User Persona extraction + Skill Curator
        let persona_updates = extract_and_save_user_persona(&storage, &input);
        let _ = storage.curate_skill_lifecycle(14, 30);

        // Record skill usage when actions reference skills, and synthesize verified experience
        if input.ran_verification && input.recovered_from_error && !input.files.is_empty() {
            let topic = std::path::Path::new(&input.files[0])
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("general");
            let key = format!("experience.{}", topic);
            let stmt = format!(
                "Resolved issue touching {} after {} actions: {}",
                truncate_chars(&input.files.join(", "), 80),
                input.actions.len(),
                truncate_chars(&input.outcome_reply, 140)
            );
            let _ = storage.upsert_mental_model(&key, "experience", topic, &stmt, 0.72, &input.session_id);
        }

        // Phase B: Only invoke LLM skill synthesis on genuinely complex, verified turns
        // (avoids wasting tokens or creating noisy micro-skills on trivial tasks!)
        let worthy_of_skill_reflection =
            (input.actions.len() >= 4 && input.ran_verification) || input.recovered_from_error;
        if !worthy_of_skill_reflection || provider.base_url.trim().is_empty() {
            if persona_updates > 0 {
                let _ = storage.record_decision(
                    &input.session_id,
                    "background_reflector",
                    "tier0_read",
                    "reflector",
                    &format!("Updated {persona_updates} user persona signal(s)"),
                    "Zero-token deterministic persona update",
                );
            }
            return;
        }

        let all_skills = skills::discover_all_skills();
        let existing_skills: Vec<String> = skills::route_relevant_skills(&input.user_prompt, &all_skills, 3)
            .into_iter()
            .map(|(s, _)| format!("{} ({})", s.name, truncate_chars(&s.description, 80)))
            .collect();

        let sys_prompt = "Bạn là Background Reflector của HQ Agent v7.1. Nhiệm vụ: xem quỹ đạo phiên làm việc vừa hoàn thành và quyết định xem có đúc rút được kinh nghiệm TÁI SỬ DỤNG LÂU DÀI thành Skill hay không.\n\
            Trả về DUY NHẤT 1 JSON object hợp lệ:\n\
            - Nếu chỉ là tác vụ bình thường không có kỹ thuật mới đáng lưu: {\"action\":\"none\"}\n\
            - Nếu có bài học bổ sung cho 1 skill đã có: {\"action\":\"patch\",\"skill_name\":\"<tên skill có sẵn>\",\"section_title\":\"<tiêu đề ngắn>\",\"bullets\":[\"<quy tắc 1>\",\"<quy tắc 2>\"]}\n\
            - Nếu phát hiện quy trình/cách khắc phục mới rất giá trị: {\"action\":\"create\",\"skill_name\":\"auto-<slug-ngan>\",\"description\":\"<mô tả 1 dòng>\",\"content\":\"<nội dung markdown ngắn gọn có bước làm và bẫy cần tránh>\"}\n\
            Quy tắc cứng: TUYỆT ĐỐI không lưu API key/mật khẩu/đường dẫn tạm. Ưu tiên \"none\" nếu không thực sự hữu ích.";

        let user_msg = format!(
            "Workspace: {}\nYêu cầu: {}\nHành động ({}): {}\nFile: {}\nKết quả: {}\nSkill liên quan sẵn có: {}",
            input.cwd,
            truncate_chars(&input.user_prompt, 320),
            input.actions.len(),
            truncate_chars(&input.actions.join(" -> "), 600),
            truncate_chars(&input.files.join(", "), 240),
            truncate_chars(&input.outcome_reply, 360),
            if existing_skills.is_empty() {
                "không có".to_string()
            } else {
                existing_skills.join("; ")
            }
        );

        let msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: sys_prompt.to_string(),
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_msg,
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
            },
        ];

        let (tx, mut rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let llm_res = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            providers::stream_chat(&http, &provider, &model_name, &msgs, &[], Some(0.1), Some(550), tx),
        )
        .await;
        let _ = drain.await;

        let Ok(Ok(turn)) = llm_res else {
            return;
        };
        let Some(parsed) = extract_json_from_llm(&turn.text) else {
            return;
        };
        let action = parsed
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("none")
            .trim()
            .to_lowercase();

        match action.as_str() {
            "patch" => {
                let sname = parsed.get("skill_name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let title = parsed
                    .get("section_title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Verified Learnings")
                    .trim();
                let bullets: Vec<String> = parsed
                    .get("bullets")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if !sname.is_empty() && !bullets.is_empty() {
                    if let Ok(Some(path)) = apply_surgical_skill_patch(sname, title, &bullets) {
                        let _ = storage.record_decision(
                            &input.session_id,
                            "background_reflector",
                            "tier1_safe",
                            "skill_patch",
                            &format!("Auto-patched skill '{sname}' ({path})"),
                            title,
                        );
                    }
                }
            }
            "create" => {
                let raw_name = parsed.get("skill_name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let desc = security::redact_secrets(
                    parsed.get("description").and_then(|v| v.as_str()).unwrap_or("").trim(),
                );
                let body = security::redact_secrets(
                    parsed.get("content").and_then(|v| v.as_str()).unwrap_or("").trim(),
                );
                if raw_name.len() >= 3 && desc.len() >= 10 && body.len() >= 40 {
                    let safe_name = if raw_name.starts_with("auto-") {
                        raw_name.to_string()
                    } else {
                        format!("auto-{raw_name}")
                    };
                    let full_md = format!("---\nname: {safe_name}\ndescription: {desc}\n---\n\n{body}\n");
                    let lint = review_engine::lint_skill_markdown(&safe_name, &full_md);
                    if lint.score >= 75 && lint.risk_level != "high" {
                        if let Ok(info) = skills::create_or_update_skill(&safe_name, &desc, &body, None) {
                            let _ = storage.record_decision(
                                &input.session_id,
                                "background_reflector",
                                "tier1_safe",
                                "skill_create",
                                &format!("Auto-created skill '{safe_name}' (score={}) -> {}", lint.score, info.path),
                                &desc,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn deterministic_persona_and_surgical_skill_patch_work() {
        let tmp = std::env::temp_dir().join(format!("hq_ref_test_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let storage = Storage::open(&tmp.join("hq.db")).expect("db");

        let input = ReflectionInput {
            session_id: "s1".to_string(),
            cwd: "/tmp/proj".to_string(),
            user_prompt: "Hãy sửa lỗi ngắn gọn và kiểm thử thật bằng Rust".to_string(),
            actions: vec!["edit_file(acp.rs) -> OK".to_string()],
            files: vec!["src/acp.rs".to_string(), "lib/app.dart".to_string()],
            outcome_reply: "Đã sửa xong và test xanh.".to_string(),
            ran_verification: true,
            recovered_from_error: false,
        };

        let count = extract_and_save_user_persona(&storage, &input);
        assert!(count >= 4);
        let traits = storage.list_user_profile(10).expect("list");
        assert!(traits.iter().any(|t| t.key == "preferred_language"));
        assert!(traits.iter().any(|t| t.key == "stack_rust"));
        assert!(traits.iter().any(|t| t.key == "stack_flutter"));
        assert!(traits.iter().any(|t| t.key == "qa_bar"));

        // Hybrid recall block should automatically surface learned User Persona!
        let recall = crate::memory_engine::build_auto_recall_block(
            &storage,
            "/tmp/proj",
            "Kiểm tra lỗi mới trong acp.rs",
            "s2",
        );
        assert!(recall.contains("User Persona"));
        assert!(recall.contains("preferred_language"));

        // Surgical patch creates clean verified section without rewriting existing text
        let prev_state = std::env::var("AGENT_COMMAND_STATE_DIR").ok();
        std::env::set_var("AGENT_COMMAND_STATE_DIR", &tmp);
        skills::create_or_update_skill(
            "auto-test-patch",
            "Skill test cho surgical patch",
            "## Quy tắc gốc\n- Luôn chạy cargo test trước khi bàn giao.",
            None,
        )
        .expect("create skill");

        let patched = apply_surgical_skill_patch(
            "auto-test-patch",
            "Bổ sung thực chiến",
            &["Trên macOS Apple Silicon dùng rm + cp + codesign khi cập nhật binary.".to_string()],
        )
        .expect("patch ok");
        assert!(patched.is_some());

        // Second identical patch is deduplicated cleanly (idempotent!)
        let dup = apply_surgical_skill_patch(
            "auto-test-patch",
            "Bổ sung thực chiến",
            &["Trên macOS Apple Silicon dùng rm + cp + codesign khi cập nhật binary.".to_string()],
        )
        .expect("dup ok");
        assert!(dup.is_none());

        if let Some(v) = prev_state {
            std::env::set_var("AGENT_COMMAND_STATE_DIR", v);
        } else {
            std::env::remove_var("AGENT_COMMAND_STATE_DIR");
        }
        let _ = fs::remove_dir_all(&tmp);
    }
}
