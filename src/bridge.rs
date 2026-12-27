use crate::browser::BrowserManager;
use crate::config::{BridgeConfig, HqAgentConfig};
use crate::mcp::McpManager;
use crate::process_mgr::ProcessManager;
use crate::security::validate_outbound_url_strict;
use crate::storage::Storage;
use crate::subagent;
use crate::tools::truncate_chars;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::time::{sleep, Duration};

pub async fn send_telegram_message(
    http: &reqwest::Client,
    token: &str,
    chat_id: &str,
    text: &str,
) -> Result<(), String> {
    let clean_tok = token.trim();
    if clean_tok.is_empty() {
        return Err("Telegram bot token is not configured.".to_string());
    }
    let url = format!("https://api.telegram.org/bot{clean_tok}/sendMessage");
    // Chunk cleanly at 3900 chars to respect Telegram's 4096-char limit
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(3900) {
        let piece: String = chunk.iter().collect();
        let resp = http
            .post(&url)
            .json(&json!({
                "chat_id": chat_id,
                "text": piece,
            }))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("Telegram sendMessage failed: {e}"))?;
        let st = resp.status();
        if !st.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("Telegram HTTP {st}: {}", truncate_chars(&body, 220)));
        }
    }
    Ok(())
}

pub async fn send_discord_webhook(
    http: &reqwest::Client,
    webhook_url: &str,
    text: &str,
) -> Result<(), String> {
    let url = webhook_url.trim();
    if url.is_empty() {
        return Err("Discord webhook URL is not configured.".to_string());
    }
    // SSRF guard: webhook_url comes from tool arguments (LLM-controlled).
    validate_outbound_url_strict(url)?;
    let resp = http
        .post(url)
        .json(&json!({
            "content": truncate_chars(text, 1950),
        }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Discord webhook failed: {e}"))?;
    let st = resp.status();
    if !st.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Discord HTTP {st}: {}", truncate_chars(&body, 220)));
    }
    Ok(())
}

pub async fn send_custom_webhook(
    http: &reqwest::Client,
    webhook_url: &str,
    payload: Value,
) -> Result<String, String> {
    let url = webhook_url.trim();
    if url.is_empty() {
        return Err("Custom webhook URL is not configured.".to_string());
    }
    // SSRF guard: webhook_url comes from tool arguments (LLM-controlled).
    validate_outbound_url_strict(url)?;
    let resp = http
        .post(url)
        .json(&payload)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Webhook POST failed: {e}"))?;
    let st = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !st.is_success() {
        return Err(format!("Webhook HTTP {st}: {}", truncate_chars(&body, 220)));
    }
    Ok(format!("HTTP {st}: {}", truncate_chars(&body, 400)))
}

pub async fn exec_chat_bridge(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let cfg = HqAgentConfig::load_or_create();
    let b = &cfg.bridges;
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "status" => Ok(format!(
            "Chat Bridges Status:\n- Telegram Polling: {} (token_set={}, allowed_users={})\n- Discord Webhook: {}\n- Custom Webhook: {}",
            if b.telegram_enabled { "ENABLED" } else { "DISABLED" },
            !b.telegram_bot_token.trim().is_empty(),
            b.telegram_allowed_users.len(),
            if b.discord_webhook_url.trim().is_empty() { "not set" } else { "configured" },
            if b.custom_webhook_url.trim().is_empty() { "not set" } else { "configured" },
        )),
        "send_telegram" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' for send_telegram.")?;
            let chat_id = args
                .get("chat_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .or_else(|| b.telegram_allowed_users.first().cloned())
                .ok_or("Provide 'chat_id' or configure telegram_allowed_users in HQ Agent Settings.")?;
            send_telegram_message(http, &b.telegram_bot_token, &chat_id, text).await?;
            Ok(format!("Sent Telegram message to chat_id '{chat_id}'."))
        }
        "send_discord" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' for send_discord.")?;
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&b.discord_webhook_url);
            send_discord_webhook(http, url, text).await?;
            Ok("Sent Discord webhook message successfully.".to_string())
        }
        "send_webhook" => {
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&b.custom_webhook_url);
            let payload = args
                .get("payload")
                .cloned()
                .unwrap_or_else(|| json!({ "text": args.get("text").and_then(|v| v.as_str()).unwrap_or("") }));
            send_custom_webhook(http, url, payload).await
        }
        _ => Err(format!(
            "Unsupported chat_bridge action '{action}'. Use: status, send_telegram, send_discord, send_webhook."
        )),
    }
}

fn is_allowed_telegram_user(b: &BridgeConfig, user_id: &str, username: &str) -> bool {
    if b.telegram_allowed_users.is_empty() {
        return true;
    }
    let uname_lower = username.trim().trim_start_matches('@').to_lowercase();
    b.telegram_allowed_users.iter().any(|allowed| {
        let a = allowed.trim().trim_start_matches('@').to_lowercase();
        !a.is_empty() && (a == user_id || (!uname_lower.is_empty() && a == uname_lower))
    })
}

/// Fault-tolerant background Telegram Bot long-polling loop.
/// Invalid/revoked tokens NEVER crash HQ Agent (backs off cleanly and retries only if config changes).
pub fn spawn_telegram_bridge(
    storage: Arc<Storage>,
    http: reqwest::Client,
    mcp: Arc<McpManager>,
    procs: Arc<ProcessManager>,
    browser: Arc<BrowserManager>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut offset: i64 = 0;
        let mut bad_token_cache = String::new();

        loop {
            let cfg = HqAgentConfig::load_or_create();
            let b = &cfg.bridges;
            let token = b.telegram_bot_token.trim().to_string();

            if !b.telegram_enabled || token.is_empty() || token == bad_token_cache {
                sleep(Duration::from_secs(15)).await;
                continue;
            }

            let url = format!(
                "https://api.telegram.org/bot{token}/getUpdates?timeout=25&offset={offset}"
            );
            let resp = match http.get(&url).timeout(Duration::from_secs(35)).send().await {
                Ok(r) => r,
                Err(_) => {
                    sleep(Duration::from_secs(15)).await;
                    continue;
                }
            };

            if resp.status().as_u16() == 401 || resp.status().as_u16() == 404 {
                // Token invalid/revoked: isolate cleanly, never crash agent!
                bad_token_cache = token;
                eprintln!("[hq-agent:telegram] Bot token rejected (HTTP {}). Pausing Telegram bridge without affecting HQ Agent.", resp.status());
                sleep(Duration::from_secs(30)).await;
                continue;
            }

            let Ok(val) = resp.json::<Value>().await else {
                sleep(Duration::from_secs(10)).await;
                continue;
            };
            let Some(updates) = val.get("result").and_then(|v| v.as_array()) else {
                sleep(Duration::from_secs(5)).await;
                continue;
            };

            for upd in updates {
                if let Some(uid) = upd.get("update_id").and_then(|v| v.as_i64()) {
                    offset = uid + 1;
                }
                let Some(msg) = upd.get("message") else {
                    continue;
                };
                let Some(text) = msg.get("text").and_then(|v| v.as_str()) else {
                    continue;
                };
                let chat_id = msg
                    .pointer("/chat/id")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let from_id = msg
                    .pointer("/from/id")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let username = msg
                    .pointer("/from/username")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                if chat_id.is_empty() || !is_allowed_telegram_user(b, &from_id, username) {
                    continue;
                }

                let default_cwd = std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".to_string());
                let reply = match subagent::run_subagent_task(
                    &json!({
                        "task": text,
                        "context": format!("Tin nhắn đến từ Telegram user '{}' (chat_id={}). Hãy trả lời ngắn gọn, hữu ích.", username, chat_id),
                        "cwd": default_cwd,
                        "max_turns": 8
                    }),
                    &default_cwd,
                    &storage,
                    &http,
                    &mcp,
                    &procs,
                    &browser,
                )
                .await
                {
                    Ok(out) => out
                        .strip_prefix("[Subagent Report]\n")
                        .unwrap_or(&out)
                        .to_string(),
                    Err(e) => format!("⚠️ HQ Agent gặp lỗi: {e}"),
                };
                let _ = send_telegram_message(&http, &token, &chat_id, &reply).await;
            }
        }
    })
}
