//! HQ Agent v7.0 Adaptive Cognitive Router (Chặng 1):
//! Classifies incoming prompts in < 0.1ms (0 LLM tokens) into 3 execution tiers:
//! - `FastChat`: Pure greetings / short social acknowledgments -> 0 tool schemas,
//!   lightweight system prompt, low reasoning effort (~85% token savings, < 1s latency).
//! - `Standard`: Everyday coding, file edits, office reports, browser/desktop tasks.
//! - `DeepReasoning`: Multi-file architecture, complex refactors, security audits,
//!   root-cause debugging -> auto-escalates to `reasoning_model` (if configured),
//!   high reasoning effort, and injects Parallel Swarm strategy guidance.

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CognitiveTier {
    FastChat,
    Standard,
    DeepReasoning,
}

impl CognitiveTier {
    #[allow(dead_code)]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FastChat => "fast_chat",
            Self::Standard => "standard",
            Self::DeepReasoning => "deep_reasoning",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CognitiveRoute {
    pub tier: CognitiveTier,
    pub skip_tools: bool,
    pub escalate_to_reasoning_model: bool,
    pub is_persistent_goal: bool,
    pub suggested_reasoning_effort: Option<&'static str>,
    pub max_tokens_override: Option<u32>,
    pub strategy_hint: &'static str,
}

/// Strip injected gateway/system headers (`[Kho Công Cụ ...]`, `[AI-OS PRO ...]`, `<system-reminder>`)
/// so the router classifies the user's true latest message accurately.
pub fn extract_clean_user_intent(raw: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut in_injected_block = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[Kho Công Cụ")
            || trimmed.starts_with("[AI-OS PRO")
            || trimmed.starts_with("<system-reminder>")
            || trimmed.starts_with("<ADDITIONAL_METADATA>")
        {
            in_injected_block = true;
            continue;
        }
        if in_injected_block {
            if trimmed.is_empty()
                || trimmed.starts_with("</system-reminder>")
                || trimmed.starts_with("</ADDITIONAL_METADATA>")
            {
                in_injected_block = false;
            }
            continue;
        }
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
    }
    let joined = lines.join(" ");
    if joined.trim().is_empty() {
        raw.trim().to_string()
    } else {
        joined
    }
}

fn is_pure_fast_chat(clean: &str) -> bool {
    let trimmed = clean.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 48 {
        return false;
    }
    // Never fast-chat if there are file paths, URLs, code blocks, or technical commands
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("```")
        || trimmed.contains("http")
        || trimmed.contains('.')
    {
        // Allow trailing punctuation like "hi!" or "ok."
        let without_trailing = trimmed.trim_end_matches(|c: char| matches!(c, '.' | '!' | '?' | ','));
        if without_trailing.contains('.') || without_trailing.contains('/') || without_trailing.contains('\\') {
            return false;
        }
    }
    let normalized = trimmed
        .to_lowercase()
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ' ' | '\t'))
        .to_string();

    const EXACT_GREETINGS: &[&str] = &[
        "hi",
        "hello",
        "hey",
        "helo",
        "yo",
        "alo",
        "alô",
        "chào",
        "xin chào",
        "chào bạn",
        "chào em",
        "chào anh",
        "ok",
        "oke",
        "okay",
        "okie",
        "được",
        "tốt",
        "cảm ơn",
        "cảm ơn bạn",
        "thanks",
        "thank you",
        "tks",
        "ty",
        "bye",
        "tạm biệt",
        "test",
        "ping",
        "bạn khỏe không",
        "có đó không",
    ];
    EXACT_GREETINGS.contains(&normalized.as_str())
}

fn is_deep_reasoning_prompt(clean: &str) -> bool {
    let low = clean.to_lowercase();
    let explicit_markers = [
        "/boost",
        "/plan",
        "/swarm",
        "tái cấu trúc",
        "refactor toàn bộ",
        "kiến trúc hệ thống",
        "architecture review",
        "security audit",
        "kiểm toán bảo mật",
        "phân tích sâu",
        "nghiên cứu nâng cấp",
        "siêu agent",
        "root cause",
        "nguyên nhân gốc rễ",
        "toàn diện",
        "multi-agent",
        "song song nhiều",
        "so sánh kiến trúc",
        "thiết kế lại toàn bộ",
    ];
    if explicit_markers.iter().any(|m| low.contains(m)) {
        return true;
    }

    // Long, dense multi-requirement prompts (>= 380 chars with multiple verbs/clauses)
    let char_len = clean.chars().count();
    if char_len >= 380 {
        let tech_re = Regex::new(
            r"(?i)\b(refactor|architect|migrate|optimize|security|benchmark|concurrent|distributed|swarm|pipeline|database|schema|concurrency|deadlock)\b",
        )
        .ok();
        if tech_re.map(|r| r.is_match(&low)).unwrap_or(false) {
            return true;
        }
    }
    false
}

fn is_persistent_goal_prompt(clean: &str) -> bool {
    let low = clean.to_lowercase();
    let markers = [
        "/goal",
        "chạy tới khi xong",
        "làm đến khi xong",
        "test tới khi chạy được",
        "làm đến khi pass",
        "đừng dừng cho đến khi",
        "không dừng cho đến khi",
        "overnight goal",
        "until all tests pass",
    ];
    markers.iter().any(|m| low.contains(m))
}

fn is_advisory_only_prompt(clean: &str) -> bool {
    let low = clean.to_lowercase();
    let markers = [
        "đừng làm gì vội",
        "đừng sửa vội",
        "chưa cần sửa",
        "không sửa code",
        "chỉ hỏi tôi",
        "chỉ cần hỏi",
        "hãy hỏi tôi",
        "đừng chạy lệnh",
        "don't edit yet",
        "do not modify",
        "just ask me",
    ];
    markers.iter().any(|m| low.contains(m))
}

/// Route an incoming prompt to the optimal cognitive tier before building the LLM wire payload.
pub fn route_prompt(raw_prompt: &str) -> CognitiveRoute {
    let clean = extract_clean_user_intent(raw_prompt);
    if is_pure_fast_chat(&clean) {
        return CognitiveRoute {
            tier: CognitiveTier::FastChat,
            skip_tools: true,
            escalate_to_reasoning_model: false,
            is_persistent_goal: false,
            suggested_reasoning_effort: Some("low"),
            max_tokens_override: Some(256),
            strategy_hint: "Trả lời ngắn gọn, tự nhiên trong 1-2 câu. Không gọi công cụ.",
        };
    }

    if is_advisory_only_prompt(&clean) {
        return CognitiveRoute {
            tier: CognitiveTier::FastChat,
            skip_tools: true,
            escalate_to_reasoning_model: false,
            is_persistent_goal: false,
            suggested_reasoning_effort: Some("low"),
            max_tokens_override: Some(1024),
            strategy_hint: "Người dùng yêu cầu KHÔNG thực thi hay sửa file vội. Hãy trả lời / hỏi lại đúng trọng tâm, ngắn gọn và chờ xác nhận.",
        };
    }

    if is_persistent_goal_prompt(&clean) {
        return CognitiveRoute {
            tier: CognitiveTier::DeepReasoning,
            skip_tools: false,
            escalate_to_reasoning_model: true,
            is_persistent_goal: true,
            suggested_reasoning_effort: Some("high"),
            max_tokens_override: None,
            strategy_hint: "[Chế độ Mục tiêu Bền bỉ (/goal) — HQ Agent v7.2]\n\
                - Bước 1: Tạo kế hoạch kiểm thử được bằng `task_planner(action='create')` nêu rõ các tiêu chí nghiệm thu.\n\
                - Bước 2: Chia việc song song bằng `delegate_swarm` hoặc điều phối sang máy khác bằng `fleet_control` khi cần.\n\
                - Bước 3: Chạy kiểm chứng thật (`verify_project` / `run_command`), tự sửa mọi lỗi cho tới khi TẤT CẢ tiêu chí PASS và cập nhật toàn bộ bước `done` trước khi kết thúc.",
        };
    }

    if is_deep_reasoning_prompt(&clean) {
        return CognitiveRoute {
            tier: CognitiveTier::DeepReasoning,
            skip_tools: false,
            escalate_to_reasoning_model: true,
            is_persistent_goal: false,
            suggested_reasoning_effort: Some("high"),
            max_tokens_override: None,
            strategy_hint: "[Chế độ Suy luận Sâu & Swarm Song song — HQ Agent v7.2]\n\
                - Với bài toán nhiều module/nhiều góc độ độc lập (khảo sát + phân tích bảo mật + triển khai nhiều tệp), ưu tiên gọi `delegate_swarm` để chạy song song nhiều chuyên gia trên `git worktree` cô lập rồi hợp nhất kết quả.\n\
                - Luôn kiểm chứng bằng lệnh thật (`verify_project` / `run_command`) và đối chiếu nguyên nhân gốc rễ trước khi kết luận.",
        };
    }

    CognitiveRoute {
        tier: CognitiveTier::Standard,
        skip_tools: false,
        escalate_to_reasoning_model: false,
        is_persistent_goal: false,
        suggested_reasoning_effort: None,
        max_tokens_override: None,
        strategy_hint: "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_greetings_to_fast_chat_even_with_injected_headers() {
        let injected = "[AI-OS PRO | task=TASK-123 | policy=standard v1]\n- Không tự chuyển COMPLETED.\n\nhi!";
        let r = route_prompt(injected);
        assert_eq!(r.tier, CognitiveTier::FastChat);
        assert_eq!(r.tier.as_str(), "fast_chat");
        assert!(r.skip_tools);
        assert_eq!(r.max_tokens_override, Some(256));

        assert_eq!(route_prompt("chào bạn").tier, CognitiveTier::FastChat);
        assert_eq!(route_prompt("cảm ơn").tier, CognitiveTier::FastChat);
    }

    #[test]
    fn never_misroutes_technical_commands_to_fast_chat() {
        assert_eq!(route_prompt("sửa file main.rs").tier, CognitiveTier::Standard);
        assert_eq!(route_prompt("chạy cargo test").tier, CognitiveTier::Standard);
    }

    #[test]
    fn routes_complex_prompts_to_deep_reasoning() {
        let r = route_prompt("Hãy phân tích sâu và tái cấu trúc kiến trúc hệ thống authentication");
        assert_eq!(r.tier, CognitiveTier::DeepReasoning);
        assert!(!r.skip_tools);
        assert!(r.escalate_to_reasoning_model);
        assert!(!r.is_persistent_goal);
        assert_eq!(r.suggested_reasoning_effort, Some("high"));

        let g = route_prompt("/goal Sửa toàn bộ lỗi test tới khi chạy được mới dừng");
        assert_eq!(g.tier, CognitiveTier::DeepReasoning);
        assert!(g.is_persistent_goal);
    }
}
