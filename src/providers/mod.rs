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

/// Detect small, free, local, or lightweight models that benefit from compact action-first guidance.
pub fn is_compact_or_weak_model(model: &str) -> bool {
    let low = model.trim().to_lowercase();
    let tail = low.rsplit(|c| c == '/' || c == ':').next().unwrap_or(&low);
    tail == "ai"
        || tail == "ai2"
        || low.contains(":free")
        || low.contains("-free")
        || low.contains("free ")
        || low.contains("mini")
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
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| serde_json::json!({}))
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
        let v: Value = serde_json::from_str(raw_json.trim()).ok()?;
        parse_value_obj(&v, allowed)
    };

    let parse_obj_or_array = |raw_json: &str, allowed: &std::collections::HashSet<&str>| -> Vec<LlmToolCall> {
        let Ok(v) = serde_json::from_str::<Value>(raw_json.trim()) else {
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

    // Pattern 2: <function=NAME> { ... } </function>
    if calls.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)<function=([A-Za-z0-9_.-]+)>\s*(.*?)\s*</function>") {
            let mut to_remove = Vec::new();
            for cap in re.captures_iter(&cleaned) {
                let name = cap[1].trim();
                if allowed.contains(name) {
                    let args = serde_json::from_str::<Value>(cap[2].trim())
                        .unwrap_or_else(|_| serde_json::json!({}));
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
