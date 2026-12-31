use crate::config::ProviderConfig;
use crate::providers::{
    LlmMessage, LlmStreamEvent, LlmToolCall, LlmToolDef, LlmTurnResult, LlmUsage,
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
    format!("{trimmed}{suffix}")
}

pub async fn fetch_models(
    client: &reqwest::Client,
    provider: &ProviderConfig,
) -> Result<Vec<String>, String> {
    let url = endpoint_url(&provider.base_url, "/models");
    let mut req = client.get(&url);
    if !provider.api_key.trim().is_empty() {
        req = req.bearer_auth(provider.api_key.trim());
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
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("HTTP {status}: {}", &body[..body.len().min(300)]));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid /models JSON: {e}"))?;
    let mut models = Vec::new();
    if let Some(arr) = parsed.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                let s = id.trim();
                if !s.is_empty() && !models.iter().any(|m| m == s) {
                    models.push(s.to_string());
                }
            }
        }
    } else if let Some(arr) = parsed.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
            {
                let s = id.trim();
                if !s.is_empty() && !models.iter().any(|m| m == s) {
                    models.push(s.to_string());
                }
            }
        }
    }
    models.sort();
    Ok(models)
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    args_buf: String,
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
    let url = endpoint_url(&provider.base_url, "/chat/completions");

    let mut wire_messages = Vec::with_capacity(messages.len());
    // Merge consecutive leading `system` messages into ONE `system` message:
    // many OpenAI-compatible proxies, Ollama/vLLM, Mistral, and Gemma reject or mis-handle
    // multiple consecutive system messages.
    let mut sys_parts: Vec<&str> = Vec::new();
    let mut idx_msg = 0usize;
    while idx_msg < messages.len() && messages[idx_msg].role == "system" {
        let s = messages[idx_msg].content.trim();
        if !s.is_empty() {
            sys_parts.push(s);
        }
        idx_msg += 1;
    }
    if !sys_parts.is_empty() {
        wire_messages.push(json!({
            "role": "system",
            "content": sys_parts.join("\n\n"),
        }));
    }

    for m in &messages[idx_msg..] {
        match m.role.as_str() {
            "tool" => {
                wire_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": m.tool_call_id.clone().unwrap_or_else(|| "call_0".to_string()),
                    "content": m.content,
                }));
            }
            "assistant" => {
                let mut obj = json!({
                    "role": "assistant",
                    "content": if m.content.is_empty() && !m.tool_calls.is_empty() { Value::Null } else { json!(m.content) },
                });
                if !m.tool_calls.is_empty() {
                    let tcs: Vec<Value> = m
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_string()),
                                }
                            })
                        })
                        .collect();
                    obj["tool_calls"] = Value::Array(tcs);
                }
                wire_messages.push(obj);
            }
            "user" if !m.images.is_empty() => {
                let mut parts = Vec::new();
                if !m.content.is_empty() {
                    parts.push(json!({"type": "text", "text": m.content}));
                }
                for img in &m.images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", img.mime_type, img.base64_data)
                        }
                    }));
                }
                wire_messages.push(json!({
                    "role": "user",
                    "content": parts,
                }));
            }
            _ => {
                wire_messages.push(json!({
                    "role": m.role,
                    "content": m.content,
                }));
            }
        }
    }

    let is_reasoning = crate::providers::is_openai_reasoning_model(model);
    let is_local = crate::providers::is_local_openai_endpoint(&provider.base_url);
    let effort = crate::providers::current_reasoning_effort();
    let mut payload = json!({
        "model": model,
        "messages": wire_messages,
        "stream": true,
    });
    if !is_reasoning {
        if let Some(t) = temperature {
            // Local small models (e.g. Qwen 9B/14B in LM Studio/Ollama) are markedly more reliable
            // at tool-call JSON formatting when temperature is capped low.
            let eff_t = if is_local && !tools.is_empty() { t.min(0.15) } else { t };
            payload["temperature"] = json!(eff_t);
        }
    } else if !effort.is_empty() {
        payload["reasoning_effort"] = json!(effort);
    }
    if let Some(mt) = max_tokens {
        if is_reasoning {
            payload["max_completion_tokens"] = json!(mt);
        } else {
            payload["max_tokens"] = json!(mt);
        }
    }
    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        payload["tools"] = Value::Array(wire_tools);
        payload["tool_choice"] = json!("auto");
    }

    let send_once = |body: &Value| {
        let mut req = client.post(&url).json(body);
        if !provider.api_key.trim().is_empty() {
            req = req.bearer_auth(provider.api_key.trim());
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
        send_once(&payload),
    )
    .await
    .map_err(|_| {
        format!(
            "Request timeout ({}s) waiting for initial response from {}",
            crate::providers::LLM_TTFB_TIMEOUT_SECS,
            url
        )
    })?
    .map_err(|e| format!("Request to {url} failed: {e}"))?;
    let mut status = resp.status();

    // v5.6 Universal Wire Compatibility Retry on HTTP 400 (reasoning/proxy parameter quirks):
    if status.as_u16() == 400 {
        let body = resp.text().await.unwrap_or_default();
        let low = body.to_lowercase();
        let mut adapted = payload.clone();
        let mut changed = false;
        if low.contains("max_tokens") && !low.contains("max_completion_tokens") {
            if let Some(v) = adapted.as_object_mut().and_then(|o| o.remove("max_tokens")) {
                adapted["max_completion_tokens"] = v;
                changed = true;
            }
        } else if low.contains("max_completion_tokens") {
            if let Some(v) = adapted.as_object_mut().and_then(|o| o.remove("max_completion_tokens")) {
                adapted["max_tokens"] = v;
                changed = true;
            }
        }
        if low.contains("temperature") {
            if adapted.as_object_mut().and_then(|o| o.remove("temperature")).is_some() {
                changed = true;
            }
        }
        if low.contains("tool_choice") {
            if adapted.as_object_mut().and_then(|o| o.remove("tool_choice")).is_some() {
                changed = true;
            }
        }
        if low.contains("reasoning_effort") {
            if adapted.as_object_mut().and_then(|o| o.remove("reasoning_effort")).is_some() {
                changed = true;
            }
        }
        if changed {
            payload = adapted;
            resp = tokio::time::timeout(
                std::time::Duration::from_secs(crate::providers::LLM_TTFB_TIMEOUT_SECS),
                send_once(&payload),
            )
            .await
            .map_err(|_| {
                format!(
                    "Retry request timeout ({}s) from {}",
                    crate::providers::LLM_TTFB_TIMEOUT_SECS,
                    url
                )
            })?
            .map_err(|e| format!("Retry request to {url} failed: {e}"))?;
            status = resp.status();
        } else {
            return Err(format!(
                "Provider '{}' returned HTTP 400: {}",
                provider.name,
                &body[..body.len().min(400)]
            ));
        }
    }

    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Provider '{}' returned HTTP {}: {}",
            provider.name,
            status.as_u16(),
            &body[..body.len().min(400)]
        ));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    // Handle non-streaming JSON response if an upstream proxy ignores stream=true
    if content_type.contains("application/json") && !content_type.contains("event-stream") {
        let body = resp.text().await.map_err(|e| e.to_string())?;
        let val: Value = serde_json::from_str(&body)
            .map_err(|e| format!("Malformed JSON response: {e}"))?;
        let mut out = LlmTurnResult::default();
        if let Some(choice) = val.get("choices").and_then(|v| v.as_array()).and_then(|a| a.first()) {
            let msg = choice.get("message").unwrap_or(&Value::Null);
            if let Some(r) = msg
                .get("reasoning_content")
                .or_else(|| msg.get("reasoning"))
                .and_then(|v| v.as_str())
            {
                if !r.is_empty() {
                    out.thought.push_str(r);
                    let _ = tx.send(LlmStreamEvent::ThoughtDelta(r.to_string()));
                }
            }
            if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                if !c.is_empty() {
                    out.text.push_str(c);
                    let _ = tx.send(LlmStreamEvent::TextDelta(c.to_string()));
                }
            }
            if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tcs {
                    let id = tc
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                    let func = tc.get("function").unwrap_or(&Value::Null);
                    let name = func
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let args_str = func
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");
                    let args = crate::providers::parse_json_lenient(args_str)
                        .unwrap_or_else(|| json!({}));
                    if !name.is_empty() {
                        out.tool_calls.push(LlmToolCall { id, name, arguments: args });
                    }
                }
            }
            out.finish_reason = choice
                .get("finish_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("stop")
                .to_string();
        }
        if let Some(u) = val.get("usage") {
            out.usage = parse_usage(u);
        }
        return Ok(out);
    }

    let mut stream = resp.bytes_stream();
    let mut line_buf = String::new();
    let mut result = LlmTurnResult::default();
    let mut partial_tools: BTreeMap<usize, PartialToolCall> = BTreeMap::new();

    loop {
        let next_item = match tokio::time::timeout(
            std::time::Duration::from_secs(crate::providers::LLM_STREAM_CHUNK_TIMEOUT_SECS),
            stream.next(),
        )
        .await
        {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                // If we already received substantial text or tool calls before the proxy stalled on EOF,
                // return what we have cleanly instead of hanging forever; otherwise surface timeout for failover!
                if !result.text.trim().is_empty() || !partial_tools.is_empty() || !result.tool_calls.is_empty() {
                    if result.finish_reason.is_empty() {
                        result.finish_reason = "stream_idle_eof".to_string();
                    }
                    break;
                }
                return Err(format!(
                    "Stream read error: timed out after {}s with no SSE chunk from {}",
                    crate::providers::LLM_STREAM_CHUNK_TIMEOUT_SECS,
                    provider.name
                ));
            }
        };
        let chunk_res = next_item;
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                // If an upstream proxy drops/corrupts SSE chunks before returning tool calls,
                // transparently retry once with stream=false so long multi-step turns survive.
                if partial_tools.is_empty() && result.tool_calls.is_empty() {
                    let mut fallback_payload = payload.clone();
                    fallback_payload["stream"] = json!(false);
                    if let Ok(fb_resp) = send_once(&fallback_payload).await {
                        if fb_resp.status().is_success() {
                            if let Ok(body) = fb_resp.text().await {
                                if let Ok(val) = serde_json::from_str::<Value>(&body) {
                                    let mut out = LlmTurnResult::default();
                                    if let Some(choice) = val.get("choices").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                                        let msg = choice.get("message").unwrap_or(&Value::Null);
                                        if let Some(r) = msg
                                            .get("reasoning_content")
                                            .or_else(|| msg.get("reasoning"))
                                            .and_then(|v| v.as_str())
                                        {
                                            if !r.is_empty() {
                                                out.thought.push_str(r);
                                                let _ = tx.send(LlmStreamEvent::ThoughtDelta(r.to_string()));
                                            }
                                        }
                                        if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                                            if !c.is_empty() {
                                                out.text.push_str(c);
                                                let _ = tx.send(LlmStreamEvent::TextDelta(c.to_string()));
                                            }
                                        }
                                        if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                                            for tc in tcs {
                                                let id = tc
                                                    .get("id")
                                                    .and_then(|v| v.as_str())
                                                    .map(String::from)
                                                    .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                                                let func = tc.get("function").unwrap_or(&Value::Null);
                                                let name = func.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                                let args_str = func.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}");
                                                let args = crate::providers::parse_json_lenient(args_str)
                                                    .unwrap_or_else(|| json!({}));
                                                if !name.is_empty() {
                                                    out.tool_calls.push(LlmToolCall { id, name, arguments: args });
                                                }
                                            }
                                        }
                                        out.finish_reason = choice
                                            .get("finish_reason")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("stop")
                                            .to_string();
                                    }
                                    if let Some(u) = val.get("usage") {
                                        out.usage = parse_usage(u);
                                    }
                                    return Ok(out);
                                }
                            }
                        }
                    }
                }
                return Err(format!("Stream read error: {e}"));
            }
        };
        let text = String::from_utf8_lossy(&chunk);
        line_buf.push_str(&text);

        while let Some(nl_idx) = line_buf.find('\n') {
            let line = line_buf[..nl_idx].trim().to_string();
            line_buf.drain(..=nl_idx);
            if line.is_empty() || line.starts_with(':') {
                continue;
            }
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = val.get("error") {
                let emsg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                return Err(format!("Upstream API error: {emsg}"));
            }
            if let Some(u) = val.get("usage") {
                if !u.is_null() {
                    result.usage = parse_usage(u);
                }
            }
            if let Some(choices) = val.get("choices").and_then(|v| v.as_array()) {
                for choice in choices {
                    if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                        if !fr.is_empty() {
                            result.finish_reason = fr.to_string();
                        }
                    }
                    let Some(delta) = choice.get("delta") else {
                        continue;
                    };
                    if let Some(r) = delta
                        .get("reasoning_content")
                        .or_else(|| delta.get("reasoning"))
                        .and_then(|v| v.as_str())
                    {
                        if !r.is_empty() {
                            result.thought.push_str(r);
                            let _ = tx.send(LlmStreamEvent::ThoughtDelta(r.to_string()));
                        }
                    }
                    if let Some(c) = delta.get("content").and_then(|v| v.as_str()) {
                        if !c.is_empty() {
                            result.text.push_str(c);
                            let _ = tx.send(LlmStreamEvent::TextDelta(c.to_string()));
                        }
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        for (pos, tc) in tcs.iter().enumerate() {
                            let idx = tc
                                .get("index")
                                .and_then(|v| v.as_u64())
                                .map(|n| n as usize)
                                .unwrap_or(pos);
                            let entry = partial_tools.entry(idx).or_default();
                            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                if !id.is_empty() {
                                    entry.id = id.to_string();
                                }
                            }
                            if let Some(func) = tc.get("function") {
                                if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                    if !name.is_empty() {
                                        entry.name.push_str(name);
                                    }
                                }
                                if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                                    entry.args_buf.push_str(args);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for (_, pt) in partial_tools {
        if pt.name.trim().is_empty() {
            continue;
        }
        let id = if pt.id.is_empty() {
            format!("call_{}", Uuid::new_v4().simple())
        } else {
            pt.id
        };
        let args = if pt.args_buf.trim().is_empty() {
            json!({})
        } else {
            crate::providers::parse_json_lenient(&pt.args_buf)
                .unwrap_or_else(|| json!({ "raw": pt.args_buf }))
        };
        result.tool_calls.push(LlmToolCall {
            id,
            name: pt.name.trim().to_string(),
            arguments: args,
        });
    }

    // v5.6 Stream=False Auto-Fallback when SSE stream drops both text & tool_calls (e.g. reasoning-only proxy bug)
    if result.text.trim().is_empty() && result.tool_calls.is_empty() {
        let mut non_stream_payload = payload.clone();
        non_stream_payload["stream"] = json!(false);
        if let Ok(ns_resp) = send_once(&non_stream_payload).await {
            if ns_resp.status().is_success() {
                if let Ok(ns_body) = ns_resp.text().await {
                    if let Ok(val) = serde_json::from_str::<Value>(&ns_body) {
                        if let Some(choice) = val.get("choices").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                            let msg = choice.get("message").unwrap_or(&Value::Null);
                            if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                                if !c.trim().is_empty() {
                                    result.text.push_str(c);
                                    let _ = tx.send(LlmStreamEvent::TextDelta(c.to_string()));
                                }
                            }
                            if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                                for tc in tcs {
                                    let id = tc
                                        .get("id")
                                        .and_then(|v| v.as_str())
                                        .map(String::from)
                                        .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                                    let func = tc.get("function").unwrap_or(&Value::Null);
                                    let name = func.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                    let args_val = match func.get("arguments") {
                                        Some(Value::String(s)) => crate::providers::parse_json_lenient(s).unwrap_or_else(|| json!({})),
                                        Some(other) => other.clone(),
                                        None => json!({}),
                                    };
                                    if !name.is_empty() {
                                        result.tool_calls.push(LlmToolCall { id, name, arguments: args_val });
                                    }
                                }
                            }
                        }
                        if let Some(u) = val.get("usage") {
                            result.usage = parse_usage(u);
                        }
                    }
                }
            }
        }
    }

    // v5.6 Universal Text-Embedded Tool Call Fallback for open-source / local / free LLMs
    if result.tool_calls.is_empty() && !tools.is_empty() {
        let (cleaned, extracted) = crate::providers::extract_text_tool_calls(&result.text, tools);
        if !extracted.is_empty() {
            result.text = cleaned;
            result.tool_calls = extracted;
        }
    }

    if result.finish_reason.is_empty() {
        result.finish_reason = if result.tool_calls.is_empty() {
            "stop".to_string()
        } else {
            "tool_calls".to_string()
        };
    }
    Ok(result)
}

fn parse_usage(u: &Value) -> LlmUsage {
    let input = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total = u
        .get("total_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(input + output);
    LlmUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total,
    }
}
