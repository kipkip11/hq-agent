use crate::config::ProviderKind;
use crate::providers::{LlmMessage, LlmToolCall};
use crate::storage::{EpisodeRecord, Storage};
use crate::tools;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Normalize a workspace path so `/Users/foo/proj/` and `/Users/foo/proj` match consistently.
pub fn normalize_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed == "/" || (trimmed.len() == 3 && trimmed.ends_with(":\\")) {
        return trimmed.to_string();
    }
    trimmed.trim_end_matches(|c| c == '/' || c == '\\').to_string()
}

/// Extract file paths referenced by a tool call's arguments so episodes track exact files touched.
pub fn extract_files_from_tool_call(tool_name: &str, args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(obj) = args.as_object() else {
        return out;
    };

    for key in [
        "path",
        "file_path",
        "target_path",
        "output_path",
        "source_path",
        "file",
    ] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = s.trim();
            if !clean.is_empty() && clean.len() <= 240 {
                out.push(clean.to_string());
            }
        }
    }

    if let Some(arr) = obj.get("files").and_then(|v| v.as_array()) {
        for item in arr.iter().take(12) {
            if let Some(s) = item.as_str() {
                let clean = s.trim();
                if !clean.is_empty() && clean.len() <= 240 {
                    out.push(clean.to_string());
                }
            }
        }
    }

    if let Some(edits) = obj.get("edits").and_then(|v| v.as_array()) {
        for item in edits.iter().take(12) {
            if let Some(s) = item.get("path").and_then(|v| v.as_str()) {
                let clean = s.trim();
                if !clean.is_empty() && clean.len() <= 240 {
                    out.push(clean.to_string());
                }
            }
        }
    }

    if tool_name == "run_command" {
        if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
            // Capture short explicit script/file tokens if present (e.g., cargo test, pytest ...)
            let trimmed = cmd.trim();
            if !trimmed.is_empty() && out.is_empty() {
                // Do not pollute files_touched with arbitrary shell commands; those go into actions_summary.
                let _ = trimmed;
            }
        }
    }

    out
}

/// Format a concise 1-line description of a tool action for the episode log.
pub fn format_tool_action(tool_name: &str, args: &Value, succeeded: bool) -> String {
    let status = if succeeded { "" } else { " [ERR]" };
    let detail = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("output_path"))
        .or_else(|| args.get("command"))
        .or_else(|| args.get("action"))
        .or_else(|| args.get("query"))
        .or_else(|| args.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| tools::truncate_chars(s.trim(), 56))
        .unwrap_or_default();
    if detail.is_empty() {
        format!("{tool_name}{status}")
    } else {
        format!("{tool_name}({detail}){status}")
    }
}

/// Deterministically record a structured work episode at the end of a turn (0 extra LLM tokens!).
#[allow(clippy::too_many_arguments)]
pub fn record_turn_episode(
    storage: &Storage,
    session_id: &str,
    workspace_cwd: &str,
    provider_id: &str,
    model_name: &str,
    user_prompt: &str,
    actions: &[String],
    files_touched: &[String],
    assistant_reply: &str,
) {
    let clean_prompt = user_prompt.trim();
    let clean_reply = assistant_reply.trim();
    if clean_prompt.is_empty() && actions.is_empty() && clean_reply.is_empty() {
        return;
    }

    let norm_cwd = normalize_cwd(workspace_cwd);
    let user_intent = tools::truncate_chars(
        &clean_prompt
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        280,
    );

    let mut dedup_actions = Vec::new();
    let mut seen_a = HashSet::new();
    for a in actions {
        let t = a.trim();
        if !t.is_empty() && seen_a.insert(t.to_string()) {
            dedup_actions.push(t.to_string());
            if dedup_actions.len() >= 10 {
                break;
            }
        }
    }
    let actions_summary = tools::truncate_chars(&dedup_actions.join(", "), 420);

    let mut dedup_files = Vec::new();
    let mut seen_f = HashSet::new();
    for f in files_touched {
        let t = f.trim();
        if !t.is_empty() && seen_f.insert(t.to_string()) {
            dedup_files.push(t.to_string());
            if dedup_files.len() >= 12 {
                break;
            }
        }
    }
    let files_str = tools::truncate_chars(&dedup_files.join(", "), 360);

    let outcome_summary = tools::truncate_chars(
        &clean_reply
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        420,
    );

    let _ = storage.insert_episode(
        session_id,
        &norm_cwd,
        provider_id,
        model_name,
        &user_intent,
        &actions_summary,
        &files_str,
        &outcome_summary,
    );
}

/// Deterministically capture a reusable failure-to-fix lesson (0 extra LLM tokens!)
/// whenever a failed tool call is successfully overcome later in the same turn.
pub fn record_recovery_lesson(
    storage: &Storage,
    workspace_cwd: &str,
    failed_tool: &str,
    error_summary: &str,
    recovery_action: &str,
) {
    let err_clean = tools::truncate_chars(
        &error_summary
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        180,
    );
    let rec_clean = tools::truncate_chars(recovery_action.trim(), 180);
    if err_clean.len() < 8 || rec_clean.is_empty() {
        return;
    }
    let norm_cwd = normalize_cwd(workspace_cwd);
    let _ = storage.insert_lesson(&norm_cwd, failed_tool, &err_clean, &rec_clean);
}

fn format_episode_line(ep: &EpisodeRecord, current_session_id: &str) -> String {
    let ts_short = ep.created_at.get(..16).unwrap_or(&ep.created_at).replace('T', " ");
    let prov = if ep.provider_id.is_empty() {
        ep.model_name.clone()
    } else if ep.model_name.is_empty() {
        ep.provider_id.clone()
    } else {
        format!("{}/{}", ep.provider_id, ep.model_name)
    };
    let scope_tag = if ep.session_id == current_session_id {
        "cùng phiên"
    } else {
        "phiên trước"
    };

    let mut parts = Vec::new();
    if !ep.user_intent.is_empty() {
        parts.push(format!("Yêu cầu: {}", tools::truncate_chars(&ep.user_intent, 120)));
    }
    if !ep.actions_summary.is_empty() {
        parts.push(format!("Hành động: {}", tools::truncate_chars(&ep.actions_summary, 140)));
    }
    if !ep.files_touched.is_empty() {
        parts.push(format!("File: {}", tools::truncate_chars(&ep.files_touched, 120)));
    }
    if !ep.outcome_summary.is_empty() {
        parts.push(format!("Kết quả: {}", tools::truncate_chars(&ep.outcome_summary, 160)));
    }

    format!("- [{ts_short} | {prov} | {scope_tag}] {}", parts.join(" | "))
}

/// Tokenize multilingual Vietnamese/English text into normalized terms for offline cosine similarity.
pub fn tokenize_semantic(text: &str) -> HashMap<String, f64> {
    let mut tf: HashMap<String, f64> = HashMap::new();
    let mut buf = String::new();
    let push_tok = |tok: &str, map: &mut HashMap<String, f64>| {
        if tok.chars().count() < 2 {
            return;
        }
        const STOP: &[&str] = &[
            "the", "and", "for", "with", "that", "this", "from", "have", "your",
            "của", "cho", "với", "các", "một", "này", "được", "không", "bạn", "tôi", "hãy", "làm",
        ];
        if STOP.contains(&tok) {
            return;
        }
        *map.entry(tok.to_string()).or_insert(0.0) += 1.0;
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            for lc in ch.to_lowercase() {
                buf.push(lc);
            }
        } else if !buf.is_empty() {
            push_tok(&buf, &mut tf);
            buf.clear();
        }
    }
    if !buf.is_empty() {
        push_tok(&buf, &mut tf);
    }
    tf
}

/// Compute offline TF cosine similarity in [0.0, 1.0] (0 external API latency).
pub fn cosine_similarity(a: &HashMap<String, f64>, b: &HashMap<String, f64>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    for (k, va) in a {
        if let Some(vb) = b.get(k) {
            dot += va * vb;
        }
    }
    if dot <= 0.0 {
        return 0.0;
    }
    let norm_a = a.values().map(|v| v * v).sum::<f64>().sqrt();
    let norm_b = b.values().map(|v| v * v).sum::<f64>().sqrt();
    if norm_a <= 0.0 || norm_b <= 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b)).clamp(0.0, 1.0)
}

/// Extract mentioned filenames/basenames (e.g. `acp.rs`, `freefall_controller.dart`) for File-Graph affinity.
fn extract_mentioned_filenames(prompt: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for raw in prompt.split_whitespace() {
        let cleaned = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '_' && c != '-' && c != '/');
        if let Some(dot) = cleaned.rfind('.') {
            let ext = &cleaned[dot + 1..];
            if !ext.is_empty() && ext.len() <= 6 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
                let base = cleaned.rsplit('/').next().unwrap_or(cleaned).to_lowercase();
                if base.len() >= 4 {
                    out.insert(base);
                }
            }
        }
    }
    out
}

/// Multi-Signal Hybrid Auto-Recall v7.1 (Workspace Recency + FTS5 BM25 + Cosine Semantic Similarity
/// + File-Graph Affinity + Self-Learned User Persona).
/// Injected into the dynamic system block so HQ Agent NEVER suffers amnesia across
/// provider switches, model switches, restarts, or brand-new sessions (~380-560 tokens max).
pub fn build_auto_recall_block(
    storage: &Storage,
    workspace_cwd: &str,
    user_prompt: &str,
    current_session_id: &str,
) -> String {
    let norm_cwd = normalize_cwd(workspace_cwd);
    let mut candidates: Vec<(EpisodeRecord, f64)> = Vec::new();
    let mut seen_ids: HashSet<i64> = HashSet::new();

    let query_tf = tokenize_semantic(user_prompt);
    let mentioned_files = extract_mentioned_filenames(user_prompt);

    let score_episode = |ep: &EpisodeRecord, base_bonus: f64| -> f64 {
        let doc_text = format!(
            "{} {} {} {}",
            ep.user_intent, ep.actions_summary, ep.files_touched, ep.outcome_summary
        );
        let sim = cosine_similarity(&query_tf, &tokenize_semantic(&doc_text));
        let mut score = base_bonus + sim * 2.2;
        if !norm_cwd.is_empty() && ep.workspace_cwd == norm_cwd {
            score += 0.65;
        }
        // Signal 4: File-Graph Affinity (huge boost when episode touched a file named in prompt!)
        if !mentioned_files.is_empty() && !ep.files_touched.is_empty() {
            let low_files = ep.files_touched.to_lowercase();
            if mentioned_files.iter().any(|f| low_files.contains(f)) {
                score += 1.6;
            }
        }
        score
    };

    // Signal 1: Most recent episodes in this exact workspace
    if !norm_cwd.is_empty() {
        if let Ok(recent) = storage.recent_episodes_for_workspace(&norm_cwd, 8) {
            for (rank, ep) in recent.into_iter().enumerate() {
                if seen_ids.insert(ep.id) {
                    let recency_bonus = 1.0 - (rank as f64 * 0.08);
                    let sc = score_episode(&ep, recency_bonus);
                    candidates.push((ep, sc));
                }
            }
        }
    }

    // Signal 2: BM25 FTS5 keyword recall across workspace & global history
    if !user_prompt.trim().is_empty() {
        if let Ok(hits) = storage.search_episodes(user_prompt, None, 8) {
            for (rank, ep) in hits.into_iter().enumerate() {
                if seen_ids.insert(ep.id) {
                    let bm25_bonus = 1.25 - (rank as f64 * 0.08);
                    let sc = score_episode(&ep, bm25_bonus);
                    candidates.push((ep, sc));
                }
            }
        }
    }

    // Signal 3: Global recent pool for cross-workspace semantic hits
    if let Ok(global_recent) = storage.recent_episodes_global(6) {
        for ep in global_recent {
            if seen_ids.insert(ep.id) {
                let sc = score_episode(&ep, 0.25);
                if candidates.len() < 4 || sc >= 0.75 {
                    candidates.push((ep, sc));
                }
            }
        }
    }

    candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut picked: Vec<EpisodeRecord> = candidates.into_iter().take(6).map(|(e, _)| e).collect();
    picked.sort_by_key(|e| e.id);

    // Signal 5: Self-Learned User Persona & Preferences (Hermes Honcho-style)
    let mut profile_block = String::new();
    if let Ok(traits) = storage.list_user_profile(8) {
        let high_conf: Vec<_> = traits.into_iter().filter(|t| t.confidence >= 0.55).take(6).collect();
        if !high_conf.is_empty() {
            profile_block.push_str("[Hồ sơ & Gu làm việc của người dùng (User Persona — tự học):]\n");
            for t in high_conf {
                profile_block.push_str(&format!(
                    "- [{}] {}: {}\n",
                    t.category,
                    t.key,
                    tools::truncate_chars(&t.value, 110)
                ));
            }
        }
    }

    let mut lessons_block = String::new();
    if let Ok(lessons) = storage.search_lessons(user_prompt, Some(&norm_cwd), 4) {
        if !lessons.is_empty() {
            lessons_block.push_str("\n[Bài học kinh nghiệm tự học (Auto-Lesson Memory — tránh lặp lỗi cũ):]\n");
            for l in lessons {
                lessons_block.push_str(&format!(
                    "- Khi `{}` lỗi ({}) → Đã khắc phục bằng: {}\n",
                    l.tool_name,
                    tools::truncate_chars(&l.error_pattern, 110),
                    tools::truncate_chars(&l.resolution, 130)
                ));
            }
        }
    }

    let mut extra_block = String::new();
    if let Ok(models) = storage.list_mental_models(None, 5) {
        let strong: Vec<_> = models.into_iter().filter(|m| m.confidence >= 0.65).take(4).collect();
        if !strong.is_empty() {
            extra_block.push_str("\n[Mô hình nhận thức & Sự kiện cốt lõi (Hindsight Memory):]\n");
            for m in strong {
                extra_block.push_str(&format!(
                    "- [{} | ev={} | {:.0}%] {}: {}\n",
                    m.kind,
                    m.evidence_count,
                    m.confidence * 100.0,
                    m.topic,
                    tools::truncate_chars(&m.statement, 130)
                ));
            }
        }
    }
    if let Ok(handoffs) = storage.list_handoffs(Some(&norm_cwd), Some("open"), 3) {
        if !handoffs.is_empty() {
            extra_block.push_str("\n[Handoff đang mở giữa các Agent (ai-memory):]\n");
            for h in handoffs {
                extra_block.push_str(&format!(
                    "- `{}` ({} → {}): {} | Fail trước đó: {}\n",
                    h.id,
                    h.from_agent,
                    h.to_agent,
                    tools::truncate_chars(&h.summary, 110),
                    tools::truncate_chars(&h.failed_approaches, 90)
                ));
            }
        }
    }

    if picked.is_empty() && profile_block.is_empty() && extra_block.is_empty() {
        return lessons_block;
    }

    let mut block = String::new();
    if !profile_block.is_empty() {
        block.push_str(&profile_block);
        if !picked.is_empty() {
            block.push('\n');
        }
    }
    if !picked.is_empty() {
        block.push_str(
            "[Trí nhớ công việc gần đây & liên quan (Auto-Recall Hybrid: Recency + BM25 + Semantic + File-Graph — đồng bộ mọi Provider/Model/Phiên):]\n",
        );
        let max_chars = 2300usize;
        for ep in &picked {
            let line = format_episode_line(ep, current_session_id);
            if block.len() + line.len() + 2 > max_chars {
                break;
            }
            block.push_str(&line);
            block.push('\n');
        }
    }
    if !lessons_block.is_empty() {
        block.push_str(&lessons_block);
    }
    if !extra_block.is_empty() {
        block.push_str(&extra_block);
    }
    block
}

fn sanitize_tool_id(raw: &str, kind: &ProviderKind, counter: &mut usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    let base = if trimmed.is_empty() {
        *counter += 1;
        format!("call_{}", *counter)
    } else {
        trimmed.chars().take(48).collect::<String>()
    };
    match kind {
        ProviderKind::Anthropic => {
            if base.starts_with("toolu_") {
                base
            } else {
                format!("toolu_{base}")
            }
        }
        ProviderKind::OpenaiCompat | ProviderKind::Gemini => base,
    }
}

fn sanitize_tool_name(raw: Option<&str>) -> String {
    let s = raw.unwrap_or("tool").trim();
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "tool".to_string()
    } else {
        cleaned.chars().take(64).collect()
    }
}

/// Sanitize wire message history when switching between OpenAI-compat (DeepSeek/OpenAI/Ollama),
/// Anthropic Claude, and Google Gemini mid-session:
/// - Rewrites tool_call IDs into provider-safe identifiers (`toolu_*` for Anthropic) consistently across pairs.
/// - Repairs orphaned `tool_use` (missing `tool_result`) or orphaned `tool_result` (missing `tool_use`)
///   so strict APIs never throw HTTP 400 and never drop prior conversation memory.
/// - Ensures valid non-empty `tool_name` for Gemini `functionResponse`.
/// - Injects a concise handoff notice when provider/model changed mid-session.
pub fn sanitize_history_for_provider(
    messages: &[LlmMessage],
    target_kind: &ProviderKind,
    prev_model_tag: Option<&str>,
    current_model_tag: &str,
) -> Vec<LlmMessage> {
    let mut out: Vec<LlmMessage> = Vec::with_capacity(messages.len() + 2);
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut id_counter: usize = 0;

    // Pending tool calls from the immediately preceding assistant message that still expect tool results.
    let mut pending_expected: Vec<(String, String)> = Vec::new(); // (mapped_id, tool_name)

    let model_switched = prev_model_tag
        .map(|p| !p.trim().is_empty() && p.trim() != current_model_tag.trim())
        .unwrap_or(false);
    let mut handoff_injected = false;

    for m in messages {
        // Flush any unclosed tool_calls before starting a non-tool message
        if m.role != "tool" && !pending_expected.is_empty() {
            for (missing_id, missing_name) in pending_expected.drain(..) {
                out.push(LlmMessage {
                    role: "tool".to_string(),
                    content: "[Hệ thống] Công cụ này bị ngắt hoặc đã được tóm tắt trước khi đổi phiên/model.".to_string(),
                    images: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some(missing_id),
                    tool_name: Some(missing_name),
                });
            }
        }

        match m.role.as_str() {
            "system" => {
                let mut cloned = m.clone();
                // Append handoff notice to the second system message (dynamic block) so the first
                // static system message stays byte-identical for Anthropic/OpenAI prefix caching!
                let is_second_system = out.iter().any(|x| x.role == "system");
                if model_switched && is_second_system && !handoff_injected {
                    let prev = prev_model_tag.unwrap_or("model trước");
                    cloned.content.push_str(&format!(
                        "\n[Chuyển đổi Provider/Model liền mạch: phiên vừa chuyển từ `{prev}` sang `{current_model_tag}`. Toàn bộ lịch sử & kết quả công cụ trong hội thoại là công việc đã làm trước đó — tiếp tục mạch việc ngay, không hỏi lại hay quên ngữ cảnh.]\n"
                    ));
                    handoff_injected = true;
                }
                out.push(cloned);
            }
            "assistant" => {
                let mut new_calls: Vec<LlmToolCall> = Vec::with_capacity(m.tool_calls.len());
                for tc in &m.tool_calls {
                    let safe_id = sanitize_tool_id(&tc.id, target_kind, &mut id_counter);
                    let safe_name = sanitize_tool_name(Some(&tc.name));
                    id_map.insert(tc.id.clone(), safe_id.clone());
                    pending_expected.push((safe_id.clone(), safe_name.clone()));
                    new_calls.push(LlmToolCall {
                        id: safe_id,
                        name: safe_name,
                        arguments: tc.arguments.clone(),
                    });
                }
                out.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: m.content.clone(),
                    images: Vec::new(),
                    tool_calls: new_calls,
                    tool_call_id: None,
                    tool_name: None,
                });
            }
            "tool" => {
                let raw_id = m.tool_call_id.as_deref().unwrap_or("");
                let mapped_id = id_map.get(raw_id).cloned();
                let is_expected = mapped_id
                    .as_deref()
                    .map(|mid| pending_expected.iter().any(|(pid, _)| pid == mid))
                    .unwrap_or(false);

                if is_expected {
                    let mid = mapped_id.unwrap();
                    let mut resolved_name = sanitize_tool_name(m.tool_name.as_deref());
                    if let Some(pos) = pending_expected.iter().position(|(pid, _)| pid == &mid) {
                        let (_, expected_name) = pending_expected.remove(pos);
                        if m.tool_name.as_deref().unwrap_or("").trim().is_empty() {
                            resolved_name = expected_name;
                        }
                    }
                    out.push(LlmMessage {
                        role: "tool".to_string(),
                        content: m.content.clone(),
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(mid),
                        tool_name: Some(resolved_name),
                    });
                } else {
                    // Orphaned tool result (e.g. after history compaction or provider switch):
                    // preserve its knowledge safely as a user context note instead of causing HTTP 400!
                    let tname = sanitize_tool_name(m.tool_name.as_deref());
                    let summary = tools::truncate_chars(m.content.trim(), 600);
                    out.push(LlmMessage {
                        role: "user".to_string(),
                        content: format!("[Ngữ cảnh kết quả công cụ trước đó `{tname}`]: {summary}"),
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        tool_name: None,
                    });
                }
            }
            _ => {
                out.push(m.clone());
            }
        }
    }

    // Close any trailing unmatched tool calls at end of message list
    if !pending_expected.is_empty() {
        for (missing_id, missing_name) in pending_expected.drain(..) {
            out.push(LlmMessage {
                role: "tool".to_string(),
                content: "[Hệ thống] Công cụ này bị ngắt trước khi có kết quả.".to_string(),
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: Some(missing_id),
                tool_name: Some(missing_name),
            });
        }
    }

    // If model switched and there was only 1 system message (or none), append handoff notice safely
    if model_switched && !handoff_injected {
        let prev = prev_model_tag.unwrap_or("model trước");
        let notice = format!(
            "[Chuyển đổi Provider/Model liền mạch: phiên vừa chuyển từ `{prev}` sang `{current_model_tag}`. Toàn bộ lịch sử & kết quả công cụ trong hội thoại là công việc đã làm trước đó — tiếp tục mạch việc ngay.]"
        );
        if let Some(sys) = out.iter_mut().rev().find(|x| x.role == "system") {
            sys.content.push('\n');
            sys.content.push_str(&notice);
        } else {
            out.insert(
                0,
                LlmMessage {
                    role: "system".to_string(),
                    content: notice,
                    images: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                },
            );
        }
    }

    out
}

/// Cascading subdirectory `AGENTS.md` / `CLAUDE.md` loader (Hermes `subdirectory_hints.py` + OpenCode):
/// When the agent touches files inside nested directories, automatically inject the nearest
/// directory-local rules/instructions (bounded & deduplicated, skips workspace root already loaded).
pub fn load_subdirectory_hints(cwd: &str, touched_files: &[String], max_chars: usize) -> String {
    let root = std::path::Path::new(cwd);
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut visited_dirs: HashSet<std::path::PathBuf> = HashSet::new();
    let mut sections: Vec<String> = Vec::new();
    let mut used_chars = 0usize;

    for raw in touched_files {
        let p = std::path::Path::new(raw);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let mut cur = if abs.is_dir() {
            abs
        } else {
            match abs.parent() {
                Some(par) => par.to_path_buf(),
                None => continue,
            }
        };
        let mut steps = 0usize;
        while steps < 5 {
            let cur_canon = cur.canonicalize().unwrap_or_else(|_| cur.clone());
            if cur_canon == root_canon || !cur_canon.starts_with(&root_canon) {
                break;
            }
            if visited_dirs.insert(cur_canon.clone()) {
                for fname in ["AGENTS.md", "CLAUDE.md"] {
                    let cand = cur_canon.join(fname);
                    if cand.is_file() {
                        if let Ok(text) = std::fs::read_to_string(&cand) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                let remaining = max_chars.saturating_sub(used_chars);
                                if remaining < 80 {
                                    return sections.join("\n\n");
                                }
                                let rel = cur_canon
                                    .strip_prefix(&root_canon)
                                    .unwrap_or(&cur_canon)
                                    .display()
                                    .to_string();
                                let snippet = crate::tools::truncate_chars(trimmed, remaining.min(600));
                                used_chars += snippet.chars().count();
                                sections.push(format!("[Local Rules: {rel}/{fname}]\n{snippet}"));
                            }
                        }
                        break;
                    }
                }
            }
            match cur.parent() {
                Some(par) => cur = par.to_path_buf(),
                None => break,
            }
            steps += 1;
        }
    }
    sections.join("\n\n")
}

#[cfg(test)]
mod sub_hint_tests {
    use super::*;

    #[test]
    fn loads_nested_agents_md_and_skips_root() {
        let tmp = std::env::temp_dir().join(format!("hq_subhint_{}", uuid::Uuid::new_v4().simple()));
        let nested = tmp.join("packages/api");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(tmp.join("AGENTS.md"), "ROOT RULE SHOULD SKIP").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "Always validate JWT signatures in api/").unwrap();
        let file = nested.join("auth.rs");
        std::fs::write(&file, "fn ok() {}").unwrap();

        let hints = load_subdirectory_hints(
            &tmp.display().to_string(),
            &[file.display().to_string()],
            1200,
        );
        assert!(hints.contains("Always validate JWT signatures"));
        assert!(!hints.contains("ROOT RULE SHOULD SKIP"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
