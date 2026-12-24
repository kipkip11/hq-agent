use crate::browser::BrowserManager;
use crate::config::HqAgentConfig;
use crate::mcp::McpManager;
use crate::process_mgr::ProcessManager;
use crate::providers::{self, LlmMessage, LlmStreamEvent};
use crate::storage::Storage;
use crate::tools::{self, truncate_chars};
use serde_json::Value;
use tokio::sync::mpsc;

/// Runs a focused internal subagent turn inside the same lightweight Rust binary
/// without spawning extra OS processes. Prevents recursion by omitting `delegate_task`.
pub async fn run_subagent_task(
    args: &Value,
    default_cwd: &str,
    storage: &Storage,
    http: &reqwest::Client,
    mcp: &McpManager,
    procs: &ProcessManager,
    browser: &BrowserManager,
) -> Result<String, String> {
    let task = args
        .get("task")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'task' for delegate_task.")?
        .trim();
    let extra_context = args
        .get("context")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_cwd);
    let max_steps = args
        .get("max_turns")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 15) as usize)
        .unwrap_or(8);

    let cfg = HqAgentConfig::load_or_create();
    let (provider, model_name) = cfg
        .resolve_provider_and_model(None)
        .ok_or("No active provider configured for subagent.")?;

    // Give subagent read/write/search/command/skill tools (exclude delegate_task to prevent loops)
    let child_tools: Vec<_> = tools::builtin_tool_defs()
        .into_iter()
        .filter(|t| t.name != "delegate_task" && t.name != "schedule_task")
        .collect();

    let sys = format!(
        "Bạn là Subagent chuyên trách của HQ Agent. Hãy thực hiện chính xác nhiệm vụ được giao bằng các công cụ sẵn có và trả về báo cáo kết quả ngắn gọn, đầy đủ dữ kiện.\nWorkspace CWD: {cwd}"
    );
    let user_msg = if extra_context.is_empty() {
        task.to_string()
    } else {
        format!("[Ngữ cảnh bổ sung]\n{extra_context}\n\n[Nhiệm vụ]\n{task}")
    };

    let mut messages = vec![
        LlmMessage {
            role: "system".to_string(),
            content: sys,
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        },
        LlmMessage {
            role: "user".to_string(),
            content: user_msg,
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        },
    ];

    for _ in 0..max_steps {
        let (tx, mut rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
        let drainer = tokio::spawn(async move {
            while rx.recv().await.is_some() {}
        });
        let turn = providers::stream_chat(
            http,
            &provider,
            &model_name,
            &messages,
            &child_tools,
            cfg.temperature,
            cfg.max_tokens,
            tx,
        )
        .await?;
        let _ = drainer.await;

        messages.push(LlmMessage {
            role: "assistant".to_string(),
            content: turn.text.clone(),
            images: Vec::new(),
            tool_calls: turn.tool_calls.clone(),
            tool_call_id: None,
            tool_name: None,
        });

        if turn.tool_calls.is_empty() {
            return Ok(format!(
                "[Subagent Report]\n{}",
                truncate_chars(turn.text.trim(), 16_000)
            ));
        }

        for tc in &turn.tool_calls {
            let out = match tools::execute_tool(&tc.name, &tc.arguments, cwd, storage, http, mcp, procs, browser).await {
                Ok(s) => s,
                Err(e) => format!("Tool error: {e}"),
            };
            messages.push(LlmMessage {
                role: "tool".to_string(),
                content: out,
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: Some(tc.id.clone()),
                tool_name: Some(tc.name.clone()),
            });
        }
    }

    Ok("[Subagent Report] Reached max_turns limit before final summary.".to_string())
}
