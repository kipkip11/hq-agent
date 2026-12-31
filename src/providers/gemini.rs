use crate::config::ProviderConfig;
use crate::providers::{
    LlmMessage, LlmStreamEvent, LlmToolCall, LlmToolDef, LlmTurnResult,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

fn base_v1beta(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://generativelanguage.googleapis.com/v1beta".to_string();
    }
    trimmed.to_string()
}

pub async fn fetch_models(
    client: &reqwest::Client,
    provider: &ProviderConfig,
) -> Result<Vec<String>, String> {
    let base = base_v1beta(&provider.base_url);
    let url = format!("{base}/models?key={}", provider.api_key.trim());
    let mut req = client.get(&url);
    for (k, v) in &provider.headers {
        if !k.trim().is_empty() {
            req = req.header(k.trim(), v.trim());
        }
    }
    let resp = req
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Gemini models request failed: {e}"))?;
    if !resp.status().is_success() {
        return Ok(vec![
            "gemini-2.5-pro".to_string(),
            "gemini-2.5-flash".to_string(),
        ]);
    }
    let body = resp.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let mut models = Vec::new();
    if let Some(arr) = parsed.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                let clean = name.strip_prefix("models/").unwrap_or(name);
                if clean.starts_with("gemini-") {
                    models.push(clean.to_string());
                }
            }
        }
    }
    models.sort();
    Ok(models)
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
    let base = base_v1beta(&provider.base_url);
    let clean_model = model.strip_prefix("models/").unwrap_or(model);
    let url = format!(
        "{base}/models/{clean_model}:streamGenerateContent?alt=sse&key={}",
        provider.api_key.trim()
    );

    let mut system_parts = Vec::new();
    let mut contents = Vec::new();

    for m in messages {
        match m.role.as_str() {
            "system" => {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.clone());
                }
            }
            "tool" => {
                let name = m.tool_name.clone().unwrap_or_else(|| "tool".to_string());
                contents.push(json!({
                    "role": "user",
                    "parts": [{
                        "functionResponse": {
                            "name": name,
                            "response": { "output": m.content }
                        }
                    }]
                }));
            }
            "assistant" => {
                let mut parts = Vec::new();
                if !m.content.is_empty() {
                    parts.push(json!({"text": m.content}));
                }
                for tc in &m.tool_calls {
                    parts.push(json!({
                        "functionCall": {
                            "name": tc.name,
                            "args": tc.arguments,
                        }
                    }));
                }
                if !parts.is_empty() {
                    contents.push(json!({"role": "model", "parts": parts}));
                }
            }
            _ => {
                let mut parts = Vec::new();
                for img in &m.images {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": img.mime_type,
                            "data": img.base64_data,
                        }
                    }));
                }
                if !m.content.is_empty() || parts.is_empty() {
                    parts.push(json!({"text": m.content}));
                }
                contents.push(json!({"role": "user", "parts": parts}));
            }
        }
    }

    let effort = crate::providers::current_reasoning_effort();
    let mut gen_cfg = json!({
        "temperature": temperature.unwrap_or(0.2),
        "maxOutputTokens": max_tokens.unwrap_or(8192),
    });
    if let Some(b) = crate::providers::reasoning_budget_tokens(&effort) {
        gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": b });
    }
    let mut payload = json!({
        "contents": contents,
        "generationConfig": gen_cfg,
    });
    if !system_parts.is_empty() {
        payload["systemInstruction"] = json!({
            "parts": [{"text": system_parts.join("\n\n")}]
        });
    }
    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": crate::providers::sanitize_gemini_schema(&t.parameters),
                })
            })
            .collect();
        payload["tools"] = json!([{"functionDeclarations": decls}]);
    }

    let mut req = client.post(&url).json(&payload);
    for (k, v) in &provider.headers {
        if !k.trim().is_empty() {
            req = req.header(k.trim(), v.trim());
        }
    }

    let mut resp = tokio::time::timeout(
        std::time::Duration::from_secs(crate::providers::LLM_TTFB_TIMEOUT_SECS),
        req.send(),
    )
    .await
    .map_err(|_| {
        format!(
            "Gemini request timed out after {}s",
            crate::providers::LLM_TTFB_TIMEOUT_SECS
        )
    })?
    .map_err(|e| format!("Gemini request failed: {e}"))?;
    let mut status = resp.status();
    if status.as_u16() == 400 && payload.pointer("/generationConfig/thinkingConfig").is_some() {
        let _ = resp.text().await;
        if let Some(gc) = payload.get_mut("generationConfig").and_then(|v| v.as_object_mut()) {
            gc.remove("thinkingConfig");
        }
        let mut retry_req = client.post(&url).json(&payload);
        for (k, v) in &provider.headers {
            if !k.trim().is_empty() {
                retry_req = retry_req.header(k.trim(), v.trim());
            }
        }
        resp = tokio::time::timeout(
            std::time::Duration::from_secs(crate::providers::LLM_TTFB_TIMEOUT_SECS),
            retry_req.send(),
        )
        .await
        .map_err(|_| {
            format!(
                "Gemini retry request timed out after {}s",
                crate::providers::LLM_TTFB_TIMEOUT_SECS
            )
        })?
        .map_err(|e| format!("Gemini retry request failed: {e}"))?;
        status = resp.status();
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Gemini provider '{}' returned HTTP {}: {}",
            provider.name,
            status.as_u16(),
            &body[..body.len().min(400)]
        ));
    }

    let mut stream = resp.bytes_stream();
    let mut line_buf = String::new();
    let mut result = LlmTurnResult::default();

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
                if !result.text.trim().is_empty() || !result.tool_calls.is_empty() {
                    break;
                }
                return Err(format!(
                    "Gemini stream read error: timed out after {}s with no SSE chunk",
                    crate::providers::LLM_STREAM_CHUNK_TIMEOUT_SECS
                ));
            }
        };
        let chunk = chunk_res.map_err(|e| format!("Gemini stream error: {e}"))?;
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
            if let Some(u) = val.get("usageMetadata") {
                result.usage.input_tokens = u
                    .get("promptTokenCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(result.usage.input_tokens);
                result.usage.output_tokens = u
                    .get("candidatesTokenCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(result.usage.output_tokens);
                result.usage.total_tokens = u
                    .get("totalTokenCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(result.usage.input_tokens + result.usage.output_tokens);
            }
            if let Some(cands) = val.get("candidates").and_then(|v| v.as_array()) {
                for cand in cands {
                    if let Some(fr) = cand.get("finishReason").and_then(|v| v.as_str()) {
                        result.finish_reason = fr.to_string();
                    }
                    if let Some(parts) = cand.pointer("/content/parts").and_then(|v| v.as_array()) {
                        for part in parts {
                            let is_thought = part
                                .get("thought")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                if is_thought {
                                    result.thought.push_str(t);
                                    let _ = tx.send(LlmStreamEvent::ThoughtDelta(t.to_string()));
                                } else {
                                    result.text.push_str(t);
                                    let _ = tx.send(LlmStreamEvent::TextDelta(t.to_string()));
                                }
                            }
                            if let Some(fc) = part.get("functionCall") {
                                if let Some(name) = fc.get("name").and_then(|v| v.as_str()) {
                                    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                                    result.tool_calls.push(LlmToolCall {
                                        id: format!("gcall_{}", Uuid::new_v4().simple()),
                                        name: name.to_string(),
                                        arguments: args,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if result.tool_calls.is_empty() && !tools.is_empty() {
        let (cleaned, extracted) = crate::providers::extract_text_tool_calls(&result.text, tools);
        if !extracted.is_empty() {
            result.text = cleaned;
            result.tool_calls = extracted;
        }
    }

    if result.finish_reason.is_empty() {
        result.finish_reason = "STOP".to_string();
    }
    Ok(result)
}
