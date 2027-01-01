use crate::config::ProviderConfig;
use crate::providers::{
    LlmMessage, LlmStreamEvent, LlmToolCall, LlmToolDef, LlmTurnResult,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio::sync::mpsc;
use uuid::Uuid;

fn endpoint_url(base_url: &str, suffix: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with(suffix) {
        return trimmed.to_string();
    }
    if trimmed.ends_with("/v1") {
        return format!("{trimmed}{suffix}");
    }
    format!("{trimmed}/v1{suffix}")
}

pub async fn fetch_models(
    client: &reqwest::Client,
    provider: &ProviderConfig,
) -> Result<Vec<String>, String> {
    let url = endpoint_url(&provider.base_url, "/models");
    let mut req = client
        .get(&url)
        .header("anthropic-version", "2023-06-01");
    if !provider.api_key.trim().is_empty() {
        req = req.header("x-api-key", provider.api_key.trim());
    }
    for (k, v) in &provider.headers {
        if !k.trim().is_empty() {
            req = req.header(k.trim(), v.trim());
        }
    }
    let resp = req
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    if !resp.status().is_success() {
        return Ok(vec![
            "claude-sonnet-4-20250514".to_string(),
            "claude-3-7-sonnet-latest".to_string(),
            "claude-3-5-haiku-latest".to_string(),
        ]);
    }
    let body = resp.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let mut models = Vec::new();
    if let Some(arr) = parsed.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                models.push(id.to_string());
            }
        }
    }
    if models.is_empty() {
        models = vec![
            "claude-sonnet-4-20250514".to_string(),
            "claude-3-7-sonnet-latest".to_string(),
            "claude-3-5-haiku-latest".to_string(),
        ];
    }
    Ok(models)
}

#[derive(Default)]
struct PartialAnthropicTool {
    id: String,
    name: String,
    input_buf: String,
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
    let url = endpoint_url(&provider.base_url, "/messages");

    let mut system_parts = Vec::new();
    let mut wire_messages: Vec<Value> = Vec::new();

    for m in messages {
        match m.role.as_str() {
            "system" => {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.clone());
                }
            }
            "tool" => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_else(|| "toolu_0".to_string()),
                    "content": m.content,
                });
                // Merge consecutive tool_results into one user message per Anthropic spec
                let merged = if let Some(last) = wire_messages.last_mut() {
                    if last.get("role").and_then(|v| v.as_str()) == Some("user")
                        && last
                            .get("content")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|b| b.get("type"))
                            .and_then(|v| v.as_str())
                            == Some("tool_result")
                    {
                        if let Some(arr) = last.get_mut("content").and_then(|v| v.as_array_mut()) {
                            arr.push(block.clone());
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !merged {
                    wire_messages.push(json!({
                        "role": "user",
                        "content": [block],
                    }));
                }
            }
            "assistant" => {
                let mut blocks = Vec::new();
                if !m.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": m.content}));
                }
                for tc in &m.tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.arguments,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": ""}));
                }
                wire_messages.push(json!({
                    "role": "assistant",
                    "content": blocks,
                }));
            }
            _ => {
                let mut blocks = Vec::new();
                for img in &m.images {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": img.mime_type,
                            "data": img.base64_data,
                        }
                    }));
                }
                if !m.content.is_empty() || blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": m.content}));
                }
                wire_messages.push(json!({
                    "role": "user",
                    "content": blocks,
                }));
            }
        }
    }

    let effort = crate::providers::current_reasoning_effort();
    let thinking_budget = crate::providers::reasoning_budget_tokens(&effort);
    let mut effective_max_tokens = max_tokens.unwrap_or(8192);
    if let Some(b) = thinking_budget {
        if effective_max_tokens <= b {
            effective_max_tokens = b + 2048;
        }
    }
    let mut payload = json!({
        "model": model,
        "messages": wire_messages,
        "max_tokens": effective_max_tokens,
        "stream": true,
    });
    if !system_parts.is_empty() {
        let sys_blocks: Vec<Value> = system_parts
            .iter()
            .map(|part| {
                json!({
                    "type": "text",
                    "text": part
                })
            })
            .collect();
        payload["system"] = Value::Array(sys_blocks);
    }
    if let Some(b) = thinking_budget {
        payload["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": b
        });
    } else if let Some(t) = temperature {
        payload["temperature"] = json!(t);
    }
    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        payload["tools"] = Value::Array(wire_tools);
    }
    apply_four_breakpoint_cache(&mut payload);

    let send_anth = |body: &Value| {
        let mut req = client
            .post(&url)
            .header("anthropic-version", "2023-06-01")
            .json(body);
        if !provider.api_key.trim().is_empty() {
            req = req.header("x-api-key", provider.api_key.trim());
        }
        for (k, v) in &provider.headers {
            if !k.trim().is_empty() {
                req = req.header(k.trim(), v.trim());
            }
        }
        req.send()
    };

    let mut resp = tokio::time::timeout(
        std::time::Duration::from_secs(crate::providers::LLM_TTFB_TIMEOUT_SECS),
        send_anth(&payload),
    )
    .await
    .map_err(|_| {
        format!(
            "Anthropic request timed out after {}s",
            crate::providers::LLM_TTFB_TIMEOUT_SECS
        )
    })?
    .map_err(|e| format!("Anthropic request failed: {e}"))?;
    let mut status = resp.status();
    if status.as_u16() == 400 {
        let body = resp.text().await.unwrap_or_default();
        let low = body.to_lowercase();
        if low.contains("cache_control") || low.contains("temperature") || low.contains("thinking") {
            let mut adapted = payload.clone();
            strip_cache_and_temperature(&mut adapted);
            resp = tokio::time::timeout(
                std::time::Duration::from_secs(crate::providers::LLM_TTFB_TIMEOUT_SECS),
                send_anth(&adapted),
            )
            .await
            .map_err(|_| {
                format!(
                    "Anthropic retry timed out after {}s",
                    crate::providers::LLM_TTFB_TIMEOUT_SECS
                )
            })?
            .map_err(|e| format!("Anthropic retry failed: {e}"))?;
            status = resp.status();
        } else {
            return Err(format!(
                "Anthropic provider '{}' returned HTTP 400: {}",
                provider.name,
                &body[..body.len().min(400)]
            ));
        }
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Anthropic provider '{}' returned HTTP {}: {}",
            provider.name,
            status.as_u16(),
            &body[..body.len().min(400)]
        ));
    }

    let mut stream = resp.bytes_stream();
    let mut line_buf = String::new();
    let mut result = LlmTurnResult::default();
    let mut partial_tools: BTreeMap<usize, PartialAnthropicTool> = BTreeMap::new();

    loop {
        let chunk_res = match tokio::time::timeout(
            std::time::Duration::from_secs(crate::providers::LLM_STREAM_CHUNK_TIMEOUT_SECS),
            stream.next(),
        )
        .await
        {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                if !result.text.trim().is_empty() || !partial_tools.is_empty() || !result.tool_calls.is_empty() {
                    break;
                }
                return Err(format!(
                    "Anthropic stream read error: timed out after {}s with no SSE chunk",
                    crate::providers::LLM_STREAM_CHUNK_TIMEOUT_SECS
                ));
            }
        };
        let chunk = chunk_res.map_err(|e| format!("Anthropic stream error: {e}"))?;
        line_buf.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(nl) = line_buf.find('\n') {
            let line = line_buf[..nl].trim().to_string();
            line_buf.drain(..=nl);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match ev_type {
                "message_start" => {
                    if let Some(u) = val.pointer("/message/usage") {
                        result.usage.input_tokens =
                            u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    }
                }
                "content_block_start" => {
                    let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    if let Some(cb) = val.get("content_block") {
                        if cb.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
                            let id = cb
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                            let name = cb
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            partial_tools.insert(
                                idx,
                                PartialAnthropicTool {
                                    id,
                                    name,
                                    input_buf: String::new(),
                                },
                            );
                        }
                    }
                }
                "content_block_delta" => {
                    let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    if let Some(delta) = val.get("delta") {
                        match delta.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "text_delta" => {
                                if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                    result.text.push_str(t);
                                    let _ = tx.send(LlmStreamEvent::TextDelta(t.to_string()));
                                }
                            }
                            "thinking_delta" => {
                                if let Some(t) = delta.get("thinking").and_then(|v| v.as_str()) {
                                    result.thought.push_str(t);
                                    let _ = tx.send(LlmStreamEvent::ThoughtDelta(t.to_string()));
                                }
                            }
                            "input_json_delta" => {
                                if let Some(pj) = delta.get("partial_json").and_then(|v| v.as_str()) {
                                    if let Some(entry) = partial_tools.get_mut(&idx) {
                                        entry.input_buf.push_str(pj);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "message_delta" => {
                    if let Some(sr) = val.pointer("/delta/stop_reason").and_then(|v| v.as_str()) {
                        result.finish_reason = sr.to_string();
                    }
                    if let Some(out_tok) = val.pointer("/usage/output_tokens").and_then(|v| v.as_u64()) {
                        result.usage.output_tokens = out_tok;
                    }
                }
                "error" => {
                    let emsg = val
                        .pointer("/error/message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Anthropic stream error");
                    return Err(emsg.to_string());
                }
                _ => {}
            }
        }
    }

    for (_, pt) in partial_tools {
        if pt.name.trim().is_empty() {
            continue;
        }
        let args = if pt.input_buf.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&pt.input_buf).unwrap_or_else(|_| json!({}))
        };
        result.tool_calls.push(LlmToolCall {
            id: pt.id,
            name: pt.name,
            arguments: args,
        });
    }
    if result.tool_calls.is_empty() && !tools.is_empty() {
        let (cleaned, extracted) = crate::providers::extract_text_tool_calls(&result.text, tools);
        if !extracted.is_empty() {
            result.text = cleaned;
            result.tool_calls = extracted;
        }
    }
    result.usage.total_tokens = result.usage.input_tokens + result.usage.output_tokens;
    if result.finish_reason.is_empty() {
        result.finish_reason = "end_turn".to_string();
    }
    Ok(result)
}

/// Hermes-style 4-breakpoint Anthropic Prompt Caching:
/// - Skips one-shot requests (no tools, <=1 message, no assistant/tool turns) to avoid paying
///   1.25x-2x cache write cost with zero readback.
/// - Allocates up to 4 `cache_control: {"type": "ephemeral"}` breakpoints:
///   1. Static system prefix (`system[0]`)
///   2. Dynamic system tail (`system[last]` if len > 1)
///   3. Last tool schema (`tools[last]`)
///   4. Last 1-2 non-system messages (fills remaining budget up to 4 total).
pub(crate) fn apply_four_breakpoint_cache(payload: &mut Value) {
    let has_tools = payload
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let msg_len = payload
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let has_multi_role = payload
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .any(|m| m.get("role").and_then(|v| v.as_str()) == Some("assistant"))
        })
        .unwrap_or(false);
    if !has_tools && !has_multi_role && msg_len <= 1 {
        return;
    }

    let marker = json!({ "type": "ephemeral" });
    let mut budget = 4usize;

    if let Some(sys) = payload.get_mut("system").and_then(|v| v.as_array_mut()) {
        if !sys.is_empty() && budget > 0 {
            if let Some(obj) = sys[0].as_object_mut() {
                obj.insert("cache_control".to_string(), marker.clone());
                budget -= 1;
            }
        }
        if sys.len() > 1 && budget > 0 {
            let last = sys.len() - 1;
            if let Some(obj) = sys[last].as_object_mut() {
                obj.insert("cache_control".to_string(), marker.clone());
                budget -= 1;
            }
        }
    }

    if budget > 0 {
        if let Some(tools) = payload.get_mut("tools").and_then(|v| v.as_array_mut()) {
            if let Some(last_tool) = tools.last_mut().and_then(|v| v.as_object_mut()) {
                last_tool.insert("cache_control".to_string(), marker.clone());
                budget -= 1;
            }
        }
    }

    if budget > 0 {
        if let Some(msgs) = payload.get_mut("messages").and_then(|v| v.as_array_mut()) {
            let target_count = budget.min(2).min(msgs.len());
            let start = msgs.len().saturating_sub(target_count);
            for msg in msgs.iter_mut().skip(start) {
                if budget == 0 {
                    break;
                }
                if let Some(blocks) = msg.get_mut("content").and_then(|v| v.as_array_mut()) {
                    if let Some(last_block) = blocks.last_mut().and_then(|v| v.as_object_mut()) {
                        let btype = last_block
                            .get("type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if btype == "text" || btype == "tool_result" || btype == "tool_use" {
                            last_block.insert("cache_control".to_string(), marker.clone());
                            budget -= 1;
                        }
                    }
                }
            }
        }
    }
}

/// Remove `temperature` and all `cache_control` markers (system, tools, and messages)
/// for strict LiteLLM / proxy fallback on HTTP 400.
pub(crate) fn strip_cache_and_temperature(payload: &mut Value) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    obj.remove("temperature");
    for key in ["system", "tools"] {
        if let Some(arr) = obj.get_mut(key).and_then(|v| v.as_array_mut()) {
            for item in arr {
                if let Some(io) = item.as_object_mut() {
                    io.remove("cache_control");
                }
            }
        }
    }
    if let Some(msgs) = obj.get_mut("messages").and_then(|v| v.as_array_mut()) {
        for msg in msgs {
            if let Some(blocks) = msg.get_mut("content").and_then(|v| v.as_array_mut()) {
                for b in blocks {
                    if let Some(bo) = b.as_object_mut() {
                        bo.remove("cache_control");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn count_markers(v: &Value) -> usize {
        match v {
            Value::Object(map) => {
                let here = usize::from(map.contains_key("cache_control"));
                here + map.values().map(count_markers).sum::<usize>()
            }
            Value::Array(arr) => arr.iter().map(count_markers).sum(),
            _ => 0,
        }
    }

    #[test]
    fn four_breakpoint_cache_caps_at_four_and_strips_cleanly() {
        let mut payload = json!({
            "system": [
                {"type": "text", "text": "static"},
                {"type": "text", "text": "dynamic"}
            ],
            "tools": [{"name": "read_file", "input_schema": {}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
                {"role": "user", "content": [{"type": "text", "text": "check"}]}
            ],
            "temperature": 0.2
        });
        apply_four_breakpoint_cache(&mut payload);
        assert_eq!(count_markers(&payload), 4);
        assert!(payload["system"][0].get("cache_control").is_some());
        assert!(payload["system"][1].get("cache_control").is_some());
        assert!(payload["tools"][0].get("cache_control").is_some());
        assert!(payload["messages"][2]["content"][0].get("cache_control").is_some());

        strip_cache_and_temperature(&mut payload);
        assert_eq!(count_markers(&payload), 0);
        assert!(payload.get("temperature").is_none());
    }

    #[test]
    fn one_shot_request_skips_cache_markers() {
        let mut payload = json!({
            "system": [{"type": "text", "text": "summarize"}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "text"}]}]
        });
        apply_four_breakpoint_cache(&mut payload);
        assert_eq!(count_markers(&payload), 0);
    }
}
