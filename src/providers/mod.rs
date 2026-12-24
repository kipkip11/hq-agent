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
