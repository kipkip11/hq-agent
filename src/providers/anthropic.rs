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
        // Native Anthropic Prompt Caching: mark static system prefix as ephemeral cache breakpoint (up to 90% cheaper!)
        let sys_blocks: Vec<Value> = system_parts
            .iter()
            .enumerate()
            .map(|(idx, part)| {
                if idx == 0 {
                    json!({
                        "type": "text",
                        "text": part,
                        "cache_control": { "type": "ephemeral" }
                    })
                } else {
                    json!({
                        "type": "text",
                        "text": part
                    })
                }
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
        let last_tool_idx = tools.len() - 1;
        let wire_tools: Vec<Value> = tools
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let mut obj = json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                });
                if idx == last_tool_idx {
                    obj["cache_control"] = json!({ "type": "ephemeral" });
                }
                obj
            })
            .collect();
        payload["tools"] = Value::Array(wire_tools);
    }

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
            if let Some(obj) = adapted.as_object_mut() {
                obj.remove("temperature");
                if let Some(sys) = obj.get_mut("system").and_then(|v| v.as_array_mut()) {
                    for b in sys {
                        if let Some(bo) = b.as_object_mut() {
                            bo.remove("cache_control");
                        }
                    }
                }
                if let Some(ts) = obj.get_mut("tools").and_then(|v| v.as_array_mut()) {
                    for t in ts {
                        if let Some(to) = t.as_object_mut() {
                            to.remove("cache_control");
                        }
                    }
                }
            }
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
