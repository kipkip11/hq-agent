pub mod anthropic;
pub mod gemini;
pub mod openai_compat;

use crate::config::{ProviderConfig, ProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmImageAttachment {
    pub mime_type: String,
    pub base64_data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: String, // "system" | "user" | "assistant" | "tool"
    pub content: String,
    #[serde(default)]
    pub images: Vec<LlmImageAttachment>,
    #[serde(default)]
    pub tool_calls: Vec<LlmToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum LlmStreamEvent {
    TextDelta(String),
    ThoughtDelta(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct LlmTurnResult {
    pub text: String,
    pub thought: String,
    pub tool_calls: Vec<LlmToolCall>,
    pub usage: LlmUsage,
    pub finish_reason: String,
}

pub fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("HQ-Agent/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("init http client failed: {e}"))
}

pub async fn stream_chat(
    client: &reqwest::Client,
    provider: &ProviderConfig,
    model: &str,
    messages: &[LlmMessage],
    tools: &[LlmToolDef],
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    tx: mpsc::UnboundedSender<LlmStreamEvent>,
) -> Result<LlmTurnResult, String> {
    match provider.kind {
        ProviderKind::OpenaiCompat => {
            openai_compat::stream_chat(client, provider, model, messages, tools, temperature, max_tokens, tx).await
        }
        ProviderKind::Anthropic => {
            anthropic::stream_chat(client, provider, model, messages, tools, temperature, max_tokens, tx).await
        }
        ProviderKind::Gemini => {
            gemini::stream_chat(client, provider, model, messages, tools, temperature, max_tokens, tx).await
        }
    }
}

pub async fn fetch_models(client: &reqwest::Client, provider: &ProviderConfig) -> Result<Vec<String>, String> {
    match provider.kind {
        ProviderKind::OpenaiCompat => openai_compat::fetch_models(client, provider).await,
        ProviderKind::Anthropic => anthropic::fetch_models(client, provider).await,
        ProviderKind::Gemini => gemini::fetch_models(client, provider).await,
    }
}

/// Detect OpenAI-style reasoning models that require `max_completion_tokens` and often reject `temperature`.
pub fn is_openai_reasoning_model(model: &str) -> bool {
    let tail = model
        .trim()
        .to_lowercase()
        .rsplit(|c| c == '/' || c == ':')
        .next()
        .unwrap_or("")
        .to_string();
    tail == "o1"
        || tail.starts_with("o1-")
        || tail == "o3"
        || tail.starts_with("o3-")
        || tail == "o4"
        || tail.starts_with("o4-")
        || tail.starts_with("gpt-5")
}

/// Per-request TTFB timeout and per-chunk SSE idle timeout (prevents infinite hangs on stalled proxies).
pub const LLM_TTFB_TIMEOUT_SECS: u64 = 75;
pub const LLM_STREAM_CHUNK_TIMEOUT_SECS: u64 = 45;

/// Detect small, free, local, or lightweight models that benefit from compact action-first guidance.
pub fn is_compact_or_weak_model(model: &str) -> bool {
    let low = model.trim().to_lowercase();
    let is_mini = low.contains("-mini")
        || low.contains("_mini")
        || low.contains(" mini")
        || (low.ends_with("mini") && !low.contains("gemini"));
    low.contains(":free")
        || low.contains("-free")
        || low.contains("free ")
        || is_mini
        || low.contains("flash-lite")
        || low.contains("nano")
        || low.contains("haiku")
        || low.contains("nemotron")
        || low.contains("gemma")
        || low.contains("llama")
        || low.contains("mistral")
        || low.contains("phi-")
        || low.contains("qwen")
        || low.contains("7b")
        || low.contains("8b")
        || low.contains("9b")
        || low.contains("14b")
        || low.contains("local-model")
}

/// Detect local OpenAI-compatible inference servers (LM Studio, Ollama, llama.cpp, vLLM).
pub fn is_local_openai_endpoint(base_url: &str) -> bool {
    let low = base_url.trim().to_lowercase();
    low.contains("://127.0.0.1")
        || low.contains("://localhost")
        || low.contains("://0.0.0.0")
        || low.contains(":11434")
        || low.contains(":1234")
}

fn reasoning_effort_slot() -> &'static std::sync::RwLock<String> {
    static SLOT: std::sync::OnceLock<std::sync::RwLock<String>> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::RwLock::new(String::new()))
}

/// Set active unified reasoning effort (`"" | "low" | "medium" | "high"`) without breaking
/// existing `stream_chat` call sites.
pub fn set_reasoning_effort(val: &str) {
    let norm = match val.trim().to_lowercase().as_str() {
        "low" => "low",
        "medium" | "med" => "medium",
        "high" | "xhigh" => "high",
        _ => "",
    };
    if let Ok(mut g) = reasoning_effort_slot().write() {
        *g = norm.to_string();
    }
}

pub fn current_reasoning_effort() -> String {
    reasoning_effort_slot()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn reasoning_budget_tokens(effort: &str) -> Option<u32> {
    match effort {
        "low" => Some(2048),
        "medium" => Some(8192),
        "high" => Some(16384),
        _ => None,
    }
}

/// Recursively sanitize JSON Schema for Google Gemini v1beta `functionDeclarations`,
/// stripping keywords Gemini rejects (`additionalProperties`, `$schema`, `default`, `title`, `const`, `examples`).
pub fn sanitize_gemini_schema(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "additionalProperties" | "$schema" | "default" | "title" | "const" | "examples"
                ) {
                    continue;
                }
                out.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        _ => val.clone(),
    }
}

/// Lenient JSON repair for weak/small/local LLMs that emit slightly malformed tool call JSON:
/// - Strips `// ...` line comments outside string literals
/// - Converts single-quoted JSON tokens (`'key': 'val'`) when strict parse fails
/// - Removes trailing commas before `}` or `]`
/// - Closes unclosed `{` or `[` brackets/braces at EOF
pub fn repair_json_lenient(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<Value>(trimmed).is_ok() {
        return trimmed.to_string();
    }

    // Pass 1: strip // line comments outside strings & optionally normalize single-quoted strings
    let chars: Vec<char> = trimmed.chars().collect();
    let mut pass1 = String::with_capacity(trimmed.len() + 8);
    let mut i = 0;
    let mut in_dq = false;
    let mut in_sq = false;
    let mut escaped = false;
    while i < chars.len() {
        let c = chars[i];
        if in_dq {
            pass1.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        if in_sq {
            if escaped {
                if c == '\'' {
                    pass1.push('\'');
                } else {
                    pass1.push('\\');
                    pass1.push(c);
                }
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '\'' {
                pass1.push('"');
                in_sq = false;
            } else if c == '"' {
                pass1.push('\\');
                pass1.push('"');
            } else {
                pass1.push(c);
            }
            i += 1;
            continue;
        }
        // Outside strings
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '"' {
            in_dq = true;
            pass1.push(c);
        } else if c == '\'' {
            in_sq = true;
            pass1.push('"');
        } else {
            pass1.push(c);
        }
        i += 1;
    }
    if in_dq || in_sq {
        pass1.push('"');
    }

    // Pass 2: remove trailing commas before `}` or `]` outside strings
    let p2_chars: Vec<char> = pass1.chars().collect();
    let mut pass2 = String::with_capacity(pass1.len() + 4);
    let mut in_str = false;
    let mut esc = false;
    let mut j = 0;
    while j < p2_chars.len() {
        let c = p2_chars[j];
        if in_str {
            pass2.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            pass2.push(c);
            j += 1;
            continue;
        }
        if c == ',' {
            let mut k = j + 1;
            while k < p2_chars.len() && p2_chars[k].is_whitespace() {
                k += 1;
            }
            if k < p2_chars.len() && (p2_chars[k] == '}' || p2_chars[k] == ']') {
                j += 1;
                continue;
            }
        }
        pass2.push(c);
        j += 1;
    }

    // Pass 3: close unbalanced braces/brackets
    let mut stack: Vec<char> = Vec::new();
    in_str = false;
    esc = false;
    for c in pass2.chars() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.last() == Some(&c) {
                    stack.pop();
                }
            }
            _ => {}
        }
    }
    while let Some(close) = stack.pop() {
        pass2.push(close);
    }
    pass2
}

pub fn parse_json_lenient(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let repaired = repair_json_lenient(trimmed);
    serde_json::from_str::<Value>(&repaired).ok()
}

/// Universal Text-Embedded Tool Call Parser for open-source / local / reasoning / proxy LLMs
/// that emit tool calls inside text instead of structured `delta.tool_calls`:
/// - `<tool_call>{"name": "list_dir", "arguments": {"path": "."}}</tool_call>`
/// - `<function=list_dir>{"path": "."}</function>`
/// - Fenced ```json {"name": "list_dir", "arguments": {"path": "."}} ```
/// Only accepts tool names present in `allowed_tools` so ordinary code snippets are never mis-executed.
pub fn extract_text_tool_calls(
    text: &str,
    allowed_tools: &[LlmToolDef],
) -> (String, Vec<LlmToolCall>) {
    if text.trim().is_empty() || allowed_tools.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let allowed: std::collections::HashSet<&str> =
        allowed_tools.iter().map(|t| t.name.as_str()).collect();
    let mut calls: Vec<LlmToolCall> = Vec::new();
    let mut cleaned = text.to_string();

    let parse_value_obj = |v: &Value, allowed: &std::collections::HashSet<&str>| -> Option<LlmToolCall> {
        let name = v
            .get("name")
            .or_else(|| v.get("tool"))
            .or_else(|| v.get("function"))
            .and_then(|x| x.as_str())?
            .trim();
        if !allowed.contains(name) {
            return None;
        }
        let args = v
            .get("arguments")
            .or_else(|| v.get("args"))
            .or_else(|| v.get("parameters"))
            .or_else(|| v.get("input"))
            .cloned()
            .map(|a| {
                if let Some(s) = a.as_str() {
                    parse_json_lenient(s).unwrap_or_else(|| serde_json::json!({}))
                } else {
                    a
                }
            })
            .unwrap_or_else(|| serde_json::json!({}));
        Some(LlmToolCall {
            id: format!("txtcall_{}", uuid::Uuid::new_v4().simple()),
            name: name.to_string(),
            arguments: args,
        })
    };

    let parse_obj = |raw_json: &str, allowed: &std::collections::HashSet<&str>| -> Option<LlmToolCall> {
        let v: Value = parse_json_lenient(raw_json)?;
        parse_value_obj(&v, allowed)
    };

    let parse_obj_or_array = |raw_json: &str, allowed: &std::collections::HashSet<&str>| -> Vec<LlmToolCall> {
        let Some(v) = parse_json_lenient(raw_json) else {
            return Vec::new();
        };
        if let Some(arr) = v.as_array() {
            arr.iter()
                .filter_map(|item| parse_value_obj(item, allowed))
                .collect()
        } else {
            parse_value_obj(&v, allowed).into_iter().collect()
        }
    };

    // Pattern 0: <sg_tool_calls>[...]</sg_tool_calls> or <tool_calls>[...]</tool_calls>
    // (emitted by Switch-Google / OpenAI-compat proxy wrappers for batched parallel tool calls)
    if let Ok(re) = regex::Regex::new(r"(?s)<(?:sg_)?tool_calls>\s*(.*?)\s*</(?:sg_)?tool_calls>") {
        let mut to_remove = Vec::new();
        for cap in re.captures_iter(&cleaned) {
            let batch = parse_obj_or_array(&cap[1], &allowed);
            if !batch.is_empty() {
                calls.extend(batch);
                to_remove.push(cap[0].to_string());
            }
        }
        for seg in to_remove {
            cleaned = cleaned.replace(&seg, "");
        }
    }

    // Pattern 1: <tool_call> ... </tool_call>
    if calls.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)<tool_call>\s*(.*?)\s*</tool_call>") {
            let mut to_remove = Vec::new();
            for cap in re.captures_iter(&cleaned) {
                let batch = parse_obj_or_array(&cap[1], &allowed);
                if !batch.is_empty() {
                    calls.extend(batch);
                    to_remove.push(cap[0].to_string());
                }
            }
            for seg in to_remove {
                cleaned = cleaned.replace(&seg, "");
            }
        }
    }

    // Pattern 1b: Unclosed <tool_call> / <sg_tool_calls> / <tool_calls> at EOF (common on small LLMs)
    if calls.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)<(?:sg_)?tool_calls?>\s*(.+)$") {
            if let Some(cap) = re.captures(&cleaned) {
                let batch = parse_obj_or_array(&cap[1], &allowed);
                if !batch.is_empty() {
                    let full = cap[0].to_string();
                    calls.extend(batch);
                    cleaned = cleaned.replace(&full, "");
                }
            }
        }
    }

    // Pattern 2: <function=NAME> { ... } </function>
    if calls.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)<function=([A-Za-z0-9_.-]+)>\s*(.*?)\s*</function>") {
            let mut to_remove = Vec::new();
            for cap in re.captures_iter(&cleaned) {
                let name = cap[1].trim();
                if allowed.contains(name) {
                    let args = parse_json_lenient(&cap[2])
                        .unwrap_or_else(|| serde_json::json!({}));
                    calls.push(LlmToolCall {
                        id: format!("txtcall_{}", uuid::Uuid::new_v4().simple()),
                        name: name.to_string(),
                        arguments: args,
                    });
                    to_remove.push(cap[0].to_string());
                }
            }
            for seg in to_remove {
                cleaned = cleaned.replace(&seg, "");
            }
        }
    }

    // Pattern 3: Fenced ```json { "name": "...", "arguments": {...} } ```
    if calls.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)```(?:json|tool_call)?\s*(\{.*?\})\s*```") {
            let mut to_remove = Vec::new();
            for cap in re.captures_iter(&cleaned) {
                if let Some(tc) = parse_obj(&cap[1], &allowed) {
                    calls.push(tc);
                    to_remove.push(cap[0].to_string());
                }
            }
            for seg in to_remove {
                cleaned = cleaned.replace(&seg, "");
            }
        }
    }

    (cleaned.trim().to_string(), calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_json_lenient_fixes_common_weak_llm_mistakes() {
        // Trailing comma + // comment + single quotes
        let messy = "{\n  // comment\n  'path': 'app.py',\n  'start_line': 10,\n}";
        let v = parse_json_lenient(messy).expect("should parse repaired JSON");
        assert_eq!(v["path"], "app.py");
        assert_eq!(v["start_line"], 10);

        // Missing closing brace
        let truncated = r#"{"name": "read_file", "arguments": {"path": "README.md""#;
        let v2 = parse_json_lenient(truncated).expect("should close braces");
        assert_eq!(v2["name"], "read_file");
        assert_eq!(v2["arguments"]["path"], "README.md");

        // Preserves URLs containing // inside strings
        let url_json = r#"{"url": "https://example.com/a//b",}"#;
        let v3 = parse_json_lenient(url_json).expect("should preserve // inside string");
        assert_eq!(v3["url"], "https://example.com/a//b");
    }

    #[test]
    fn extract_text_tool_calls_handles_unclosed_and_trailing_comma() {
        let allowed = vec![LlmToolDef {
            name: "read_file".to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        }];
        let raw = "Đang đọc file...\n<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"main.py\",}";
        let (cleaned, calls) = extract_text_tool_calls(raw, &allowed);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments["path"], "main.py");
        assert!(!cleaned.contains("<tool_call>"));
    }

    #[test]
    fn reasoning_effort_and_local_endpoint_detection() {
        assert!(is_local_openai_endpoint("http://127.0.0.1:1234/v1"));
        assert!(is_local_openai_endpoint("http://localhost:11434/v1"));
        assert!(!is_local_openai_endpoint("https://api.openai.com/v1"));

        set_reasoning_effort("HIGH");
        assert_eq!(current_reasoning_effort(), "high");
        assert_eq!(reasoning_budget_tokens("high"), Some(16384));
        assert_eq!(reasoning_budget_tokens("low"), Some(2048));
        set_reasoning_effort("");
        assert_eq!(current_reasoning_effort(), "");
        assert_eq!(reasoning_budget_tokens(""), None);

        assert!(!is_compact_or_weak_model("AI"));
        assert!(!is_compact_or_weak_model("switch-google::AI"));
        assert!(!is_compact_or_weak_model("gemini-2.5-pro"));
        assert!(is_compact_or_weak_model("qwen2.5-coder:14b"));
        assert!(is_compact_or_weak_model("gpt-4.1-mini"));
    }
}
