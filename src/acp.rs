use crate::autonomy::{self, LoopSignal, NudgeKind, PermissionAction, RiskAssessment, RiskTier};
use crate::bridge;
use crate::browser::BrowserManager;
use crate::config::HqAgentConfig;
use crate::context_compact;
use crate::mcp::McpManager;
use crate::memory_engine;
use crate::plugins;
use crate::process_mgr::ProcessManager;
use crate::providers::{self, LlmMessage, LlmStreamEvent, LlmToolCall, LlmToolDef, LlmUsage};
use crate::review_engine;
use crate::security;
use crate::storage::Storage;
use crate::subagent;
use crate::token_opt;
use crate::tools;
use chrono::{Duration, Utc};
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use uuid::Uuid;

pub struct AcpServer {
    storage: Arc<Storage>,
    http: reqwest::Client,
    mcp: Arc<McpManager>,
    procs: Arc<ProcessManager>,
    browser: Arc<BrowserManager>,
    stdout_tx: mpsc::UnboundedSender<String>,
    pending_client_reqs: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_server_req_id: Arc<AtomicU64>,
    cancel_channels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    approved_sessions: Arc<Mutex<HashSet<String>>>,
    session_last_models: Arc<Mutex<HashMap<String, String>>>,
}

impl AcpServer {
    pub fn new(storage: Storage) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<String>), String> {
        let http = providers::build_http_client()?;
        let (stdout_tx, stdout_rx) = mpsc::unbounded_channel();
        tokio::spawn(async {
            crate::spill::prune_old_spills();
        });
        let srv = Arc::new(Self {
            storage: Arc::new(storage),
            http,
            mcp: Arc::new(McpManager::new()),
            procs: Arc::new(ProcessManager::new()),
            browser: Arc::new(BrowserManager::new()),
            stdout_tx,
            pending_client_reqs: Arc::new(Mutex::new(HashMap::new())),
            next_server_req_id: Arc::new(AtomicU64::new(100_000)),
            cancel_channels: Arc::new(Mutex::new(HashMap::new())),
            approved_sessions: Arc::new(Mutex::new(HashSet::new())),
            session_last_models: Arc::new(Mutex::new(HashMap::new())),
        });
        Ok((srv, stdout_rx))
    }

    fn send_json(&self, val: &Value) {
        if let Ok(line) = serde_json::to_string(val) {
            let _ = self.stdout_tx.send(line);
        }
    }

    fn send_result(&self, id: &Value, result: Value) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
    }

    fn send_error(&self, id: &Value, code: i64, message: &str) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            }
        }));
    }

    fn send_session_update(&self, session_id: &str, update: Value) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update,
            }
        }));
    }

    async fn request_permission(
        &self,
        session_id: &str,
        tool_call_id: &str,
        title: &str,
        raw_input: &Value,
    ) -> bool {
        {
            let approved = self.approved_sessions.lock().await;
            if approved.contains(session_id) || approved.contains("*") {
                return true;
            }
        }

        let req_id = self.next_server_req_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_client_reqs.lock().await;
            pending.insert(req_id, tx);
        }

        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {
                    "toolCallId": tool_call_id,
                    "title": title,
                    "rawInput": raw_input,
                },
                "options": [
                    { "optionId": "allow-once", "kind": "allow_once", "name": "Allow Once" },
                    { "optionId": "allow-session", "kind": "allow_session", "name": "Allow Session" },
                    { "optionId": "allow-always", "kind": "allow_always", "name": "Always Allow" },
                    { "optionId": "deny", "kind": "reject_once", "name": "Deny" }
                ]
            }
        }));

        let resp = match tokio::time::timeout(std::time::Duration::from_secs(600), rx).await {
            Ok(Ok(v)) => v,
            _ => {
                let mut pending = self.pending_client_reqs.lock().await;
                pending.remove(&req_id);
                return false;
            }
        };

        let outcome_obj = resp.get("outcome").unwrap_or(&Value::Null);
        let outcome = outcome_obj
            .get("outcome")
            .and_then(|v| v.as_str())
            .unwrap_or("cancelled");
        if outcome != "selected" {
            return false;
        }
        let opt_id = outcome_obj
            .get("optionId")
            .and_then(|v| v.as_str())
            .unwrap_or("deny");
        match opt_id {
            "allow-always" => {
                self.approved_sessions.lock().await.insert("*".to_string());
                true
            }
            "allow-session" => {
                self.approved_sessions
                    .lock()
                    .await
                    .insert(session_id.to_string());
                true
            }
            "allow-once" => true,
            _ => false,
        }
    }

    fn spawn_background_scheduler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let storage = Arc::clone(&self.storage);
        let http = self.http.clone();
        let mcp = Arc::clone(&self.mcp);
        let procs = Arc::clone(&self.procs);
        let browser = Arc::clone(&self.browser);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
            ticker.tick().await; // skip immediate first tick
            loop {
                ticker.tick().await;
                let now_iso = Utc::now().to_rfc3339();
                let due = match storage.due_schedules(&now_iso) {
                    Ok(list) => list,
                    Err(_) => continue,
                };
                for job in due {
                    let next_run =
                        (Utc::now() + Duration::seconds(job.interval_secs.max(60))).to_rfc3339();
                    // Advance next_run immediately to avoid duplicate firing
                    let _ = storage.record_schedule_run(
                        &job.id,
                        "running",
                        "Executing scheduled job…",
                        &next_run,
                        job.one_shot,
                    );
                    let res = subagent::run_subagent_task(
                        &json!({
                            "task": job.prompt,
                            "cwd": job.cwd,
                            "max_turns": 8,
                        }),
                        &job.cwd,
                        &storage,
                        &http,
                        &mcp,
                        &procs,
                        &browser,
                    )
                    .await;
                    match res {
                        Ok(out) => {
                            let _ = storage.record_schedule_run(
                                &job.id,
                                "ok",
                                &tools::truncate_chars(&out, 600),
                                &next_run,
                                job.one_shot,
                            );
                        }
                        Err(err) => {
                            let _ = storage.record_schedule_run(
                                &job.id,
                                "error",
                                &tools::truncate_chars(&err, 400),
                                &next_run,
                                job.one_shot,
                            );
                        }
                    }
                }
            }
        })
    }

    pub async fn run_stdio(self: Arc<Self>, mut stdout_rx: mpsc::UnboundedReceiver<String>) {
        let sched_handle = self.spawn_background_scheduler();
        let tg_handle = bridge::spawn_telegram_bridge(
            Arc::clone(&self.storage),
            self.http.clone(),
            Arc::clone(&self.mcp),
            Arc::clone(&self.procs),
            Arc::clone(&self.browser),
        );
        let writer_handle = tokio::spawn(async move {
            let mut stdout = tokio::io::stdout();
            while let Some(line) = stdout_rx.recv().await {
                if stdout.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdout.write_all(b"\n").await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        });

        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();

        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };

                    if msg.get("method").is_none() && msg.get("id").is_some() {
                        if let Some(id_num) = msg.get("id").and_then(|v| v.as_u64()) {
                            let tx = self.pending_client_reqs.lock().await.remove(&id_num);
                            if let Some(tx) = tx {
                                let res = msg.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(res);
                            }
                        }
                        continue;
                    }

                    let method = msg
                        .get("method")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                    let id = msg.get("id").cloned();

                    match method.as_str() {
                        "initialize" => {
                            if let Some(id) = id {
                                self.send_result(
                                    &id,
                                    json!({
                                        "protocolVersion": 1,
                                        "agentInfo": {
                                            "name": "hq-agent",
                                            "version": env!("CARGO_PKG_VERSION"),
                                        },
                                        "agentCapabilities": {
                                            "loadSession": true,
                                            "promptCapabilities": {
                                                "image": true,
                                                "embeddedContext": true
                                            }
                                        },
                                        "authMethods": []
                                    }),
                                );
                            }
                        }
                        "authenticate" => {
                            if let Some(id) = id {
                                self.send_result(&id, json!({ "authenticated": true }));
                            }
                        }
                        "session/list" => {
                            if let Some(id) = id {
                                let cwd = params.get("cwd").and_then(|v| v.as_str());
                                match self.storage.list_sessions(cwd, 100) {
                                    Ok(recs) => {
                                        let items: Vec<Value> = recs
                                            .into_iter()
                                            .map(|r| {
                                                json!({
                                                    "sessionId": r.session_id,
                                                    "title": if r.title.is_empty() { format!("HQ Agent ({})", r.session_id.chars().take(8).collect::<String>()) } else { r.title },
                                                    "cwd": r.cwd,
                                                    "updatedAt": r.updated_at,
                                                })
                                            })
                                            .collect();
                                        self.send_result(&id, json!({ "sessions": items }));
                                    }
                                    Err(e) => self.send_error(&id, -32000, &e),
                                }
                            }
                        }
                        "session/new" => {
                            if let Some(id) = id {
                                let cwd = params
                                    .get("cwd")
                                    .and_then(|v| v.as_str())
                                    .map(String::from)
                                    .unwrap_or_else(|| {
                                        std::env::current_dir()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|_| ".".to_string())
                                    });
                                let sid = format!("hq_{}", Uuid::new_v4().simple());
                                let cfg = HqAgentConfig::load_or_create();
                                let default_model = if !cfg.active_model.is_empty() {
                                    Some(cfg.active_model.as_str())
                                } else {
                                    None
                                };
                                let _ = self.storage.upsert_session(&sid, "", &cwd, default_model);
                                self.send_result(
                                    &id,
                                    build_session_models_payload(&sid, &cfg, default_model),
                                );
                            }
                        }
                        "session/resume" | "session/load" => {
                            if let Some(id) = id {
                                let sid = params
                                    .get("sessionId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let cwd = params
                                    .get("cwd")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if sid.is_empty() {
                                    self.send_error(&id, -32602, "Missing sessionId");
                                    continue;
                                }
                                let cfg = HqAgentConfig::load_or_create();
                                let rec = match self.storage.get_session(&sid) {
                                    Ok(Some(existing)) => existing,
                                    _ => {
                                        let eff_cwd = if cwd.is_empty() {
                                            std::env::current_dir()
                                                .map(|p| p.display().to_string())
                                                .unwrap_or_else(|_| ".".to_string())
                                        } else {
                                            cwd
                                        };
                                        self.storage
                                            .upsert_session(
                                                &sid,
                                                "",
                                                &eff_cwd,
                                                Some(&cfg.active_model),
                                            )
                                            .unwrap_or_else(|_| crate::storage::SessionRecord {
                                                session_id: sid.clone(),
                                                title: String::new(),
                                                cwd: eff_cwd,
                                                model: Some(cfg.active_model.clone()),
                                                summary: String::new(),
                                                created_at: String::new(),
                                                updated_at: String::new(),
                                            })
                                    }
                                };
                                self.send_result(
                                    &id,
                                    build_session_models_payload(&sid, &cfg, rec.model.as_deref()),
                                );
                            }
                        }
                        "session/set_config_option" | "session/set_model" => {
                            if let Some(id) = id {
                                let sid = params
                                    .get("sessionId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let config_id = params
                                    .get("configId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("model");
                                let val = params
                                    .get("value")
                                    .or_else(|| params.get("modelId"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                if !sid.is_empty() && config_id == "model" && !val.is_empty() {
                                    let _ = self.storage.upsert_session(sid, "", "", Some(val));
                                }
                                self.send_result(&id, json!({ "ok": true }));
                            }
                        }
                        "session/cancel" => {
                            let sid = params
                                .get("sessionId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if let Some(tx) = self.cancel_channels.lock().await.get(sid) {
                                let _ = tx.send(true);
                            }
                            if let Some(id) = id {
                                self.send_result(&id, json!({ "cancelled": true }));
                            }
                        }
                        "session/prompt" => {
                            if let Some(id) = id {
                                let srv = Arc::clone(&self);
                                tokio::spawn(async move {
                                    srv.handle_prompt(id, params).await;
                                });
                            }
                        }
                        _ => {
                            if let Some(id) = id {
                                self.send_error(
                                    &id,
                                    -32601,
                                    &format!("Unsupported method: {method}"),
                                );
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }

        sched_handle.abort();
        tg_handle.abort();
        drop(self.stdout_tx.clone());
        let _ = writer_handle.await;
    }

    async fn handle_prompt(self: Arc<Self>, req_id: Value, params: Value) {
        let session_id = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if session_id.is_empty() {
            self.send_error(&req_id, -32602, "Missing sessionId");
            return;
        }

        let prompt_text = extract_prompt_text(params.get("prompt"));
        if prompt_text.trim().is_empty() {
            self.send_error(&req_id, -32602, "Prompt is empty");
            return;
        }

        // Hermes-style `/btw <question>`: context-aware read-only side question (zero history pollution)
        if let Some(side_q) = prompt_text.trim().strip_prefix("/btw ") {
            let q = side_q.trim();
            if !q.is_empty() {
                match self.run_side_question(&session_id, q).await {
                    Ok(usage) => {
                        self.send_result(
                            &req_id,
                            json!({
                                "stopReason": "end_turn",
                                "sideQuestion": true,
                                "usage": {
                                    "inputTokens": usage.input_tokens,
                                    "outputTokens": usage.output_tokens,
                                    "totalTokens": usage.total_tokens,
                                }
                            }),
                        );
                    }
                    Err(e) => self.send_error(&req_id, -32000, &e),
                }
                return;
            }
        }

        // Prime Agent `/refine`: manage adaptive rules overlay without touching immutable base prompt
        if prompt_text.trim() == "/refine" || prompt_text.trim().starts_with("/refine ") {
            let arg = prompt_text.trim().strip_prefix("/refine").unwrap_or("").trim();
            let msg = match crate::workflow::handle_refine_command(arg) {
                Ok(ok) => ok,
                Err(e) => format!("Lỗi `/refine`: {e}"),
            };
            self.send_session_update(
                &session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": msg }
                }),
            );
            self.send_result(&req_id, json!({ "stopReason": "end_turn", "refine": true }));
            return;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_channels
            .lock()
            .await
            .insert(session_id.clone(), cancel_tx);

        let result = self
            .run_agent_loop(&session_id, &prompt_text, &mut cancel_rx)
            .await;

        self.cancel_channels.lock().await.remove(&session_id);

        match result {
            Ok((stop_reason, usage)) => {
                self.send_result(
                    &req_id,
                    json!({
                        "stopReason": stop_reason,
                        "usage": {
                            "inputTokens": usage.input_tokens,
                            "outputTokens": usage.output_tokens,
                            "totalTokens": usage.total_tokens,
                        }
                    }),
                );
            }
            Err(err_msg) => {
                self.send_error(&req_id, -32000, &err_msg);
            }
        }
    }

    async fn assemble_tools(&self, cfg: &HqAgentConfig) -> Vec<LlmToolDef> {
        let mut all_tools = tools::builtin_tool_defs();
        all_tools.extend(plugins::collect_enabled_plugin_tools());
        if !cfg.mcp_servers.is_empty() {
            let mcp_tools = self.mcp.sync_servers(&cfg.mcp_servers, &self.http).await;
            all_tools.extend(mcp_tools);
        }
        all_tools
    }

    async fn run_agent_loop(
        &self,
        session_id: &str,
        user_prompt: &str,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(String, LlmUsage), String> {
        let cfg = HqAgentConfig::load_or_create();
        let rec = match self.storage.get_session(session_id)? {
            Some(r) => r,
            None => {
                let cwd = std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".to_string());
                self.storage
                    .upsert_session(session_id, "", &cwd, Some(&cfg.active_model))?
            }
        };

        let cwd = if rec.cwd.trim().is_empty() {
            std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| ".".to_string())
        } else {
            rec.cwd.clone()
        };

        if rec.title.trim().is_empty() {
            let clean_title = user_prompt
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or(user_prompt)
                .trim();
            let title = tools::truncate_chars(clean_title, 72);
            let _ = self.storage.upsert_session(session_id, &title, &cwd, None);
            self.send_session_update(
                session_id,
                json!({
                    "sessionUpdate": "session_info_update",
                    "title": title,
                }),
            );
        }

        let (mut provider, mut model_name) = cfg
            .resolve_provider_and_model(rec.model.as_deref())
            .ok_or_else(|| {
                "HQ Agent chưa có Provider nào được cấu hình. Hãy mở Cài đặt HQ Agent để thêm Custom API / Provider.".to_string()
            })?;

        if provider.base_url.trim().is_empty() {
            return Err(format!(
                "Provider '{}' chưa có Base URL. Hãy cập nhật trong Cài đặt HQ Agent.",
                provider.name
            ));
        }

        // v5.6 Proactive Missing-Key Guard: if the selected cloud provider has an empty API key,
        // automatically switch to the first configured fallback provider that HAS a real key
        // instead of failing with HTTP 401!
        let is_local_url =
            provider.base_url.contains("127.0.0.1") || provider.base_url.contains("localhost");
        if provider.api_key.trim().is_empty() && !is_local_url {
            if let Some((fb_p, fb_m)) = cfg.resolve_fallback_providers(&provider.id).into_iter().next() {
                provider = fb_p;
                model_name = fb_m;
            } else {
                return Err(format!(
                    "Provider '{}' ({}) chưa có API Key. Hãy mở Cài đặt HQ Agent để nhập API Key hoặc bấm Đồng bộ Provider.",
                    provider.name, provider.base_url
                ));
            }
        }

        // v7.0 Adaptive Cognitive Router (Chặng 1):
        // Fast-Path (0 tools, minimal prompt, low effort) for greetings/short acks;
        // DeepReasoning (auto-escalate to reasoning_model + high effort + Swarm strategy) for complex tasks.
        let cognitive_route = crate::cognitive_router::route_prompt(user_prompt);
        if cognitive_route.escalate_to_reasoning_model && !cfg.reasoning_model.trim().is_empty() {
            if let Some((rp, rm)) = cfg.resolve_provider_and_model(Some(cfg.reasoning_model.trim())) {
                provider = rp;
                model_name = rm;
            }
        }
        let eff_reasoning_effort = cognitive_route
            .suggested_reasoning_effort
            .unwrap_or(&cfg.reasoning_effort);
        providers::set_reasoning_effort(eff_reasoning_effort);
        let eff_max_tokens = cognitive_route.max_tokens_override.or(cfg.max_tokens);

        self.storage
            .append_message(session_id, "user", user_prompt, None, None, None, None)?;
        let eff_compact = context_compact::effective_compact_threshold(
            cfg.compact_threshold_chars,
            &model_name,
        );
        self.maybe_compact_session(session_id, eff_compact)?;

        let mut all_tools = if cognitive_route.skip_tools {
            Vec::new()
        } else {
            self.assemble_tools(&cfg).await
        };
        let mut active_groups = if cognitive_route.skip_tools {
            HashSet::new()
        } else {
            let mut g = token_opt::detect_intent_groups(user_prompt);
            if cognitive_route.tier == crate::cognitive_router::CognitiveTier::DeepReasoning {
                g.insert("automation".to_string());
            }
            g
        };
        let mut active_tools = if cognitive_route.skip_tools {
            Vec::new()
        } else {
            let filtered = token_opt::filter_tools_for_groups(&all_tools, &active_groups);
            if token_opt::is_minimal_core_intent(user_prompt, &active_groups) {
                filtered
                    .into_iter()
                    .filter(|t| {
                        token_opt::MINIMAL_CORE_TOOL_NAMES.contains(&t.name.as_str())
                            || t.name.starts_with("mcp__hq_second_brain__")
                    })
                    .collect()
            } else {
                filtered
            }
        };

        let refreshed_rec = self.storage.get_session(session_id)?.unwrap_or(rec);
        let mut dynamic_system = if cognitive_route.skip_tools {
            cognitive_route.strategy_hint.to_string()
        } else {
            let ws_ctx = tools::build_workspace_context(&cwd, cfg.load_workspace_skills, &self.storage, user_prompt);
            let catalog_hint = token_opt::build_tool_catalog_hint(&active_groups);
            let mut s = format!("{ws_ctx}\n{catalog_hint}");
            s.push('\n');
            s.push_str(&autonomy::build_autonomy_prompt_block(&cfg.autonomy));
            if !cognitive_route.strategy_hint.is_empty() {
                s.push('\n');
                s.push_str(cognitive_route.strategy_hint);
            }
            s
        };
        let auto_recall = if cognitive_route.skip_tools {
            String::new()
        } else {
            memory_engine::build_auto_recall_block(
                &self.storage,
                &cwd,
                user_prompt,
                session_id,
            )
        };
        // v5.6 Model-Tier Adaptive Execution Boost:
        // Small/free/local LLMs perform dramatically better when given a crisp 3-line operational
        // protocol reminding them to call real tools first rather than chatting passively.
        if providers::is_compact_or_weak_model(&model_name) {
            dynamic_system.push_str(
                "\n[Chế độ Tối ưu Đa-Model (Action-First + Hashline + Live UI Boost)]\n\
                - Bước 1: Gọi ngay tool (`list_dir`, `search_files`, `read_file`, `run_command`) để kiểm tra sự thật trước khi trả lời.\n\
                - Bước 2: Với lỗi giao diện / web server (localhost), KHÔNG chỉ curl API JSON — bắt buộc gọi `browser_control(action='audit_page', url='http://localhost:<port>')` để kiểm tra console errors, JS exceptions, network 4xx/5xx, DOM/CSS metrics và ảnh chụp thật.\n\
                - Bước 3: Khi sửa code có sẵn, ưu tiên `read_file(hashline=true)` rồi gọi `edit_file(path, start_ref='LINE#HASH', end_ref='LINE#HASH', replacement='...')`. Server chạy nền dùng `process_manage(action='start')`.\n\
                - Bước 4: Sau khi sửa, chạy kiểm tra (`verify_project`, `browser_control(action='audit_page')` hoặc `run_command`) và đọc kỹ cảnh báo `SYNTAX_ERROR` / `UI_FAIL` trước khi kết luận.\n",
            );
            // P0 v6.2 Architect–Editor Auto-Split (opt-in when user configures `reasoning_model`):
            // For non-trivial prompts on a weak/local model (e.g. Qwen 9B/14B), ask `reasoning_model`
            // for a concise 1-shot execution blueprint before the local model edits files.
            if !cfg.reasoning_model.trim().is_empty() && user_prompt.chars().count() >= 100 {
                if let Some((arch_prov, arch_model)) =
                    cfg.resolve_provider_and_model(Some(cfg.reasoning_model.trim()))
                {
                    if arch_model != model_name || arch_prov.id != provider.id {
                        let (a_tx, mut a_rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
                        let drain = tokio::spawn(async move { while a_rx.recv().await.is_some() {} });
                        let arch_msgs = vec![
                            LlmMessage {
                                role: "system".to_string(),
                                content: "Bạn là Architect. Hãy viết kế hoạch thực thi cực ngắn (tối đa 6 gạch đầu dòng, nêu rõ các bước kiểm tra → sửa → test) để một coding agent nhỏ thực thi chính xác. Không hỏi lại.".to_string(),
                                images: Vec::new(),
                                tool_calls: Vec::new(),
                                tool_call_id: None,
                                tool_name: None,
                            },
                            LlmMessage {
                                role: "user".to_string(),
                                content: format!("Workspace: {cwd}\nYêu cầu:\n{user_prompt}"),
                                images: Vec::new(),
                                tool_calls: Vec::new(),
                                tool_call_id: None,
                                tool_name: None,
                            },
                        ];
                        if let Ok(Ok(arch_turn)) = tokio::time::timeout(
                            std::time::Duration::from_secs(30),
                            providers::stream_chat(
                                &self.http,
                                &arch_prov,
                                &arch_model,
                                &arch_msgs,
                                &[],
                                Some(0.1),
                                Some(512),
                                a_tx,
                            ),
                        )
                        .await
                        {
                            let plan = arch_turn.text.trim();
                            if !plan.is_empty() {
                                dynamic_system.push_str("\n[Architect Blueprint (từ ");
                                dynamic_system.push_str(&arch_model);
                                dynamic_system.push_str(")]\n");
                                dynamic_system.push_str(&tools::truncate_chars(plan, 1200));
                                dynamic_system.push('\n');
                            }
                        }
                        let _ = drain.await;
                    }
                }
            }
        }
        if !auto_recall.trim().is_empty() {
            dynamic_system.push('\n');
            dynamic_system.push_str(&auto_recall);
        }
        if !refreshed_rec.summary.trim().is_empty() {
            dynamic_system.push_str("\n[Tóm tắt ngữ cảnh các lượt trước:]\n");
            dynamic_system.push_str(&refreshed_rec.summary);
        }

        dynamic_system.push_str(
            "\n[Live Reporting — Trực quan & Minh bạch]\n\
            - Trước khi gọi tool trong tác vụ nhiều bước, hãy viết 1 dòng ngắn nêu rõ bạn sắp làm gì và vì sao.\n\
            - Nếu gặp lỗi hoặc bị lặp, nói rõ nguyên nhân thật (exit code / stderr / file bị thiếu) và cách bạn đổi hướng.\n\
            - Khi hoàn tất hoặc bị chặn, luôn kết thúc bằng tóm tắt ngắn gọn: **Trạng thái** · **Đã làm** · **Kiểm chứng** · **Lỗi/Việc còn lại**.\n",
        );

        let max_dyn_chars = if providers::is_compact_or_weak_model(&model_name) {
            3600
        } else {
            6000
        };
        if dynamic_system.chars().count() > max_dyn_chars {
            dynamic_system = tools::truncate_chars(&dynamic_system, max_dyn_chars);
        }

        let stored = self.storage.get_messages(session_id, 120)?;
        let mut messages: Vec<LlmMessage> = Vec::with_capacity(stored.len() + 3);
        // Keep static system prompt separate first so Anthropic/OpenAI/DeepSeek prefix caches hit 75-90%!
        messages.push(LlmMessage {
            role: "system".to_string(),
            content: cfg.system_prompt.clone(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        });
        messages.push(LlmMessage {
            role: "system".to_string(),
            content: dynamic_system,
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        });

        let last_idx = stored.len().saturating_sub(1);
        for (idx, m) in stored.into_iter().enumerate() {
            let tool_calls: Vec<LlmToolCall> = m
                .tool_calls_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let images = if idx == last_idx && m.role == "user" {
                tools::extract_attached_images(&m.content)
            } else {
                Vec::new()
            };
            messages.push(LlmMessage {
                role: m.role,
                content: m.content,
                images,
                tool_calls,
                tool_call_id: m.tool_call_id,
                tool_name: m.tool_name,
            });
        }

        let current_model_tag = format!("{}::{}", provider.id, model_name);
        let prev_model_tag = {
            let guard = self.session_last_models.lock().await;
            guard.get(session_id).cloned()
        };

        let mut total_usage = LlmUsage::default();
        let max_turns = if cognitive_route.is_persistent_goal {
            cfg.max_turns.max(45).clamp(1, 150)
        } else {
            cfg.max_turns.clamp(1, 150)
        };
        let eff_max_plan_nudges = if cognitive_route.is_persistent_goal {
            cfg.autonomy.max_plan_nudges.max(5).clamp(1, 8)
        } else {
            cfg.autonomy.max_plan_nudges.clamp(0, 6)
        };
        let mut turn_actions: Vec<String> = Vec::new();
        let mut turn_files: Vec<String> = Vec::new();
        let mut last_assistant_reply = String::new();
        // v5.4 Cognitive Self-Verification, v5.5 Action-First & v6.0 Autonomy Engine State
        let mut edited_code_files: Vec<String> = Vec::new();
        let mut last_audited_url: Option<String> = None;
        let mut ran_ui_verify_after_edit = true;
        let mut ran_verification = false;
        let mut verification_nudged = false;
        let mut repetition_nudged = false;
        let mut empty_retries_in_streak: usize = 0;
        let mut autonomy_nudges: usize = 0;
        let mut plan_nudges: usize = 0;
        let mut hit_tier3_block = false;
        let mut turn_touched_plan_ids: HashSet<String> = HashSet::new();
        let mut turn_baseline_checkpoints: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut self_heal_debugger_ran = false;
        let mut recovered_from_error_in_turn = false;
        let mut loop_detector = autonomy::LoopDetector::new(&cfg.autonomy);
        let mut last_failed_tool: Option<(String, String)> = None;
        let mut last_any_error: Option<(String, String)> = None;
        let mut consecutive_file_shell_calls: usize = 0;
        let mut last_read_path = String::new();
        let mut consecutive_same_file_reads: usize = 0;
        let mut seen_subhint_dirs: HashSet<String> = HashSet::new();
        let mut wrap_up_nudged = false;
        let mut active_provider = provider.clone();
        let mut active_model = model_name.clone();

        for _step in 0..max_turns {
            if *cancel_rx.borrow() {
                if !turn_actions.is_empty() || !last_assistant_reply.trim().is_empty() {
                    memory_engine::record_turn_episode(
                        &self.storage,
                        session_id,
                        &cwd,
                        &provider.id,
                        &model_name,
                        user_prompt,
                        &turn_actions,
                        &turn_files,
                        &last_assistant_reply,
                    );
                }
                return Ok(("cancelled".to_string(), total_usage));
            }

            // Live Step Progress (Hermes-class UI telemetry)
            if _step > 0 {
                let last_act = turn_actions.last().map(String::as_str).unwrap_or("đang xử lý");
                self.send_session_update(
                    session_id,
                    json!({
                        "sessionUpdate": "autonomy_decision",
                        "kind": "step_progress",
                        "step": _step + 1,
                        "maxSteps": max_turns,
                        "summary": format!("Bước {}/{max_turns} · Gần nhất: {}", _step + 1, tools::truncate_chars(last_act, 100)),
                    }),
                );
            }

            // Wrap-up budget warning: nudge once with 5 turns left so agent summarizes cleanly
            if !wrap_up_nudged && max_turns >= 10 && _step + 5 == max_turns && !turn_actions.is_empty() {
                wrap_up_nudged = true;
                self.send_session_update(
                    session_id,
                    json!({
                        "sessionUpdate": "autonomy_decision",
                        "kind": "budget_warning",
                        "step": _step + 1,
                        "maxSteps": max_turns,
                        "summary": format!("Còn 5/{max_turns} lượt thực thi — đang chuẩn bị chốt báo cáo kết quả."),
                    }),
                );
                messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "[Budget Guard — Còn 5 lượt cuối ({}/{max_turns})] KHÔNG đọc thêm lan man nữa. Hãy hoàn tất kiểm chứng cần thiết và xuất báo cáo rõ ràng: Trạng thái · Đã làm · Đã kiểm chứng · Lỗi/Việc còn lại.",
                        _step + 1
                    ),
                    images: Vec::new(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                });
            }

            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
            let sid_stream = session_id.to_string();
            let out_tx = self.stdout_tx.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let update = match ev {
                        LlmStreamEvent::TextDelta(t) => json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": t }
                        }),
                        LlmStreamEvent::ThoughtDelta(t) => json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": t }
                        }),
                    };
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": sid_stream,
                            "update": update
                        }
                    });
                    if let Ok(line) = serde_json::to_string(&payload) {
                        let _ = out_tx.send(line);
                    }
                }
            });

            // Apply Rolling Observation Masking + Cross-Provider History Sanitizer before sending to LLM
            // (cuts long-session tokens by ~50% AND guarantees zero wire errors / zero amnesia when
            // switching between OpenAI-compat/DeepSeek, Anthropic Claude, Gemini, or Ollama mid-session!)
            let (keep_full, stub_chars) = if providers::is_compact_or_weak_model(&active_model) {
                (2, 400)
            } else {
                (4, 600)
            };
            let (masked_messages, _, _) =
                token_opt::apply_observation_masking(&messages, keep_full, stub_chars);
            let wire_messages = memory_engine::sanitize_history_for_provider(
                &masked_messages,
                &active_provider.kind,
                prev_model_tag.as_deref(),
                &current_model_tag,
            );

            let chat_fut = providers::stream_chat(
                &self.http,
                &active_provider,
                &active_model,
                &wire_messages,
                &active_tools,
                cfg.temperature,
                eff_max_tokens,
                ev_tx,
            );

            let mut turn_res = tokio::select! {
                res = chat_fut => res,
                _ = cancel_rx.changed() => {
                    forwarder.abort();
                    return Ok(("cancelled".to_string(), total_usage));
                }
            };
            let _ = forwarder.await;

            // P0 v6.2 Mid-Turn Context Overflow Auto-Recovery:
            // If an upstream provider or local 9B/14B model rejects with context_length_exceeded / HTTP 413,
            // emergency-compact older turns, tighten observation masking (keep_full=1, stub=250), and retry up to 2 times.
            if let Err(ref ov_err) = turn_res {
                if context_compact::is_context_overflow_error(ov_err) {
                    let mut compacted_live = messages.clone();
                    for attempt in 0..2 {
                        let keep_tail = if attempt == 0 { 6 } else { 3 };
                        compacted_live =
                            context_compact::emergency_compact_messages(&compacted_live, keep_tail);
                        let (tight_masked, _, _) =
                            token_opt::apply_observation_masking(&compacted_live, 1, 250);
                        let retry_wire = memory_engine::sanitize_history_for_provider(
                            &tight_masked,
                            &active_provider.kind,
                            prev_model_tag.as_deref(),
                            &current_model_tag,
                        );
                        self.send_session_update(
                            session_id,
                            json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "content": {
                                    "type": "text",
                                    "text": format!("[Auto-Compact Recovery #{}: ngữ cảnh vượt giới hạn, đã nén lịch sử cũ để tiếp tục...]\n", attempt + 1)
                                }
                            }),
                        );
                        let (ov_tx, mut ov_rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
                        let sid_ov = session_id.to_string();
                        let out_ov = self.stdout_tx.clone();
                        let ov_fwd = tokio::spawn(async move {
                            while let Some(ev) = ov_rx.recv().await {
                                let update = match ev {
                                    LlmStreamEvent::TextDelta(t) => json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": t }
                                    }),
                                    LlmStreamEvent::ThoughtDelta(t) => json!({
                                        "sessionUpdate": "agent_thought_chunk",
                                        "content": { "type": "text", "text": t }
                                    }),
                                };
                                if let Ok(line) = serde_json::to_string(&json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": { "sessionId": sid_ov, "update": update }
                                })) {
                                    let _ = out_ov.send(line);
                                }
                            }
                        });
                        let retry_res = providers::stream_chat(
                            &self.http,
                            &active_provider,
                            &active_model,
                            &retry_wire,
                            &active_tools,
                            cfg.temperature,
                            eff_max_tokens,
                            ov_tx,
                        )
                        .await;
                        let _ = ov_fwd.await;
                        match retry_res {
                            Ok(ok_turn) => {
                                messages = compacted_live;
                                turn_res = Ok(ok_turn);
                                break;
                            }
                            Err(e) if !context_compact::is_context_overflow_error(&e) => {
                                turn_res = Err(e);
                                break;
                            }
                            Err(e) => {
                                turn_res = Err(e);
                            }
                        }
                    }
                }
            }

            // v5.4 Automatic Provider Failover on transient 429/5xx/quota/timeout errors
            if let Err(ref primary_err) = turn_res {
                if is_failover_eligible_error(primary_err) {
                    let backups = cfg.resolve_fallback_providers(&active_provider.id);
                    for (fb_prov, fb_model) in backups {
                        let fb_wire = memory_engine::sanitize_history_for_provider(
                            &masked_messages,
                            &fb_prov.kind,
                            Some(&format!("{}::{}", active_provider.id, active_model)),
                            &format!("{}::{}", fb_prov.id, fb_model),
                        );
                        let (fb_tx, mut fb_rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
                        let sid_fb = session_id.to_string();
                        let out_fb = self.stdout_tx.clone();
                        let fb_fwd = tokio::spawn(async move {
                            while let Some(ev) = fb_rx.recv().await {
                                let update = match ev {
                                    LlmStreamEvent::TextDelta(t) => json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": t }
                                    }),
                                    LlmStreamEvent::ThoughtDelta(t) => json!({
                                        "sessionUpdate": "agent_thought_chunk",
                                        "content": { "type": "text", "text": t }
                                    }),
                                };
                                if let Ok(line) = serde_json::to_string(&json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": { "sessionId": sid_fb, "update": update }
                                })) {
                                    let _ = out_fb.send(line);
                                }
                            }
                        });
                        let fb_res = providers::stream_chat(
                            &self.http,
                            &fb_prov,
                            &fb_model,
                            &fb_wire,
                            &active_tools,
                            cfg.temperature,
                            eff_max_tokens,
                            fb_tx,
                        )
                        .await;
                        let _ = fb_fwd.await;
                        if fb_res.is_ok() {
                            active_provider = fb_prov;
                            active_model = fb_model;
                            turn_res = fb_res;
                            break;
                        }
                    }
                    // If still failing with a transient stream/decode/timeout error (e.g. proxy SSE drop),
                    // retry the active provider once cleanly after a short pause.
                    if let Err(ref still_err) = turn_res {
                        let low = still_err.to_lowercase();
                        if low.contains("stream read error")
                            || low.contains("error decoding response body")
                            || low.contains("timed out")
                            || low.contains("unexpected eof")
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                            let (r_tx, mut r_rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
                            let sid_r = session_id.to_string();
                            let out_r = self.stdout_tx.clone();
                            let r_fwd = tokio::spawn(async move {
                                while let Some(ev) = r_rx.recv().await {
                                    let update = match ev {
                                        LlmStreamEvent::TextDelta(t) => json!({
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": t }
                                        }),
                                        LlmStreamEvent::ThoughtDelta(t) => json!({
                                            "sessionUpdate": "agent_thought_chunk",
                                            "content": { "type": "text", "text": t }
                                        }),
                                    };
                                    if let Ok(line) = serde_json::to_string(&json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": { "sessionId": sid_r, "update": update }
                                    })) {
                                        let _ = out_r.send(line);
                                    }
                                }
                            });
                            let retry_same = providers::stream_chat(
                                &self.http,
                                &active_provider,
                                &active_model,
                                &wire_messages,
                                &active_tools,
                                cfg.temperature,
                                eff_max_tokens,
                                r_tx,
                            )
                            .await;
                            let _ = r_fwd.await;
                            if retry_same.is_ok() {
                                turn_res = retry_same;
                            }
                        }
                    }
                }
            }

            let turn = turn_res?;
            total_usage.input_tokens += turn.usage.input_tokens;
            total_usage.output_tokens += turn.usage.output_tokens;
            total_usage.total_tokens += turn.usage.total_tokens;

            // DSH token-meter pattern: anchor compaction on real provider input_tokens
            let ctx_win = context_compact::estimate_model_context_tokens(&active_model);
            if context_compact::should_compact_by_usage(turn.usage.input_tokens, ctx_win, 0.80) {
                let _ = self.maybe_compact_session(session_id, 1);
            }

            if turn.usage.total_tokens > 0 {
                let _ = crate::aios::record_usage(
                    &self.storage,
                    "default",
                    session_id,
                    session_id,
                    "assistant",
                    &active_provider.id,
                    &active_model,
                    turn.usage.input_tokens,
                    turn.usage.output_tokens,
                    None,
                    None,
                    0,
                    0,
                    "ok",
                );
                self.send_session_update(
                    session_id,
                    json!({
                        "sessionUpdate": "usage_update",
                        "inputTokens": total_usage.input_tokens,
                        "outputTokens": total_usage.output_tokens,
                        "totalTokens": total_usage.total_tokens,
                    }),
                );
            }

            let tc_json = if turn.tool_calls.is_empty() {
                None
            } else {
                serde_json::to_string(&turn.tool_calls).ok()
            };
            let thought_opt = if turn.thought.trim().is_empty() {
                None
            } else {
                Some(turn.thought.as_str())
            };
            self.storage.append_message(
                session_id,
                "assistant",
                &turn.text,
                thought_opt,
                tc_json.as_deref(),
                None,
                None,
            )?;

            messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: turn.text.clone(),
                images: Vec::new(),
                tool_calls: turn.tool_calls.clone(),
                tool_call_id: None,
                tool_name: None,
            });

            if !turn.text.trim().is_empty() {
                last_assistant_reply = turn.text.clone();
                empty_retries_in_streak = 0;
            }

            if turn.tool_calls.is_empty() {
                // v5.5/v6.6 Empty-Response Recovery Guard:
                // Some reasoning/proxy models occasionally emit only `reasoning_content` and finish
                // with empty text + 0 tool_calls. Retry up to 2 times per streak (reset on tool progress).
                if turn.text.trim().is_empty()
                    && empty_retries_in_streak < 2
                    && _step + 1 < max_turns
                {
                    empty_retries_in_streak += 1;
                    let nudge_text = if empty_retries_in_streak == 1 {
                        "[Empty-Response Recovery] Phản hồi vừa rồi bị rỗng (chưa có văn bản và chưa có tool call). Hãy thực thi ngay bằng công cụ phù hợp (`list_dir`, `search_files`, `read_file`, `run_command`) hoặc trả lời rõ ràng cho người dùng."
                    } else {
                        "[Empty-Response Recovery 2/2] Phản hồi vẫn rỗng. KHÔNG suy nghĩ im lặng nữa — hãy xuất thẳng văn bản kết quả hoặc 1 tool call cụ thể ngay lập tức."
                    };
                    messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: nudge_text.to_string(),
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        tool_name: None,
                    });
                    continue;
                }

                // v7.4.0 Action-First Guard (capped at 1 nudge; NEVER suppresses legitimate user questions):
                if autonomy_nudges < cfg.autonomy.max_autonomy_nudges.clamp(0, 1)
                    && _step + 1 < max_turns
                {
                    if let Some(kind) = autonomy::needs_autonomy_nudge(
                        user_prompt,
                        &turn.text,
                        turn_actions.len(),
                        &cfg.autonomy,
                        hit_tier3_block,
                    ) {
                        autonomy_nudges += 1;
                        let nudge_msg = match kind {
                            NudgeKind::ActionFirst => {
                                "[Action-First Execution Guard] Bạn chưa gọi bất kỳ công cụ nào nhưng lại đang trả lời thụ động/thoái thác hoặc yêu cầu người dùng tự chạy lệnh. Bạn CÓ ĐỦ công cụ thật (`list_dir`, `search_files`, `read_file`, `run_command`). Hãy lập tức dùng công cụ để kiểm tra thực tế trên Workspace/hệ thống và thực hiện đúng yêu cầu của người dùng thay vì giải thích lý thuyết.".to_string()
                            }
                            NudgeKind::AskUserDeflection => {
                                let _ = self.storage.record_decision(
                                    session_id,
                                    "ask_user_suppressed",
                                    "tier1_workspace",
                                    "agent_loop",
                                    "Suppressed unnecessary confirmation/choice question",
                                    &tools::truncate_chars(&turn.text, 180),
                                );
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": "ask_user_suppressed",
                                        "summary": "Tự động suy luận logic thay vì hỏi lại người dùng",
                                    }),
                                );
                                "[Autonomy Logic Guard] Chế độ AUTONOMOUS đang bật — KHÔNG dừng lại hỏi người dùng các lựa chọn hoặc xác nhận có thể tự suy luận hợp lý. Hãy tự áp dụng Ambiguity Resolution Heuristic: (1) tuân theo convention/tests sẵn có của repo, (2) chọn phương án tối giản, an toàn và đảo ngược được, (3) THỰC THI NGAY bằng tool và ghi ngắn gọn giả định đã chọn trong báo cáo cuối.".to_string()
                            }
                        };
                        messages.push(LlmMessage {
                            role: "user".to_string(),
                            content: nudge_msg,
                            images: Vec::new(),
                            tool_calls: Vec::new(),
                            tool_call_id: None,
                            tool_name: None,
                        });
                        continue;
                    }
                }

                // P1 v6.3 Repetition Guard (catches degenerate line/block loops on small local LLMs):
                if !repetition_nudged && _step + 1 < max_turns {
                    if let Some(reason) = review_engine::detect_repetitive_output(&turn.text) {
                        repetition_nudged = true;
                        messages.push(LlmMessage {
                            role: "user".to_string(),
                            content: format!(
                                "[Repetition Guard] Câu trả lời vừa rồi bị lặp ({reason}). Hãy dừng lặp và trình bày ngắn gọn, trực tiếp kết quả cuối cùng trong 5-10 dòng."
                            ),
                            images: Vec::new(),
                            tool_calls: Vec::new(),
                            tool_call_id: None,
                            tool_name: None,
                        });
                        continue;
                    }
                }

                // v5.4 Cognitive Post-Edit Verification Guard + P1 v6.3 Unbacked Pass-Claim Gate:
                // If agent modified source code files but tried to finish without a passing
                // verification run (or explicitly claimed tests passed with zero verification),
                // nudge ONCE before allowing completion.
                let unbacked_claim = review_engine::detect_unbacked_pass_claim(
                    &turn.text,
                    ran_verification,
                    &edited_code_files,
                );
                let needs_ui_recheck = !ran_ui_verify_after_edit && last_audited_url.is_some();
                if ((!edited_code_files.is_empty() && !ran_verification) || unbacked_claim || needs_ui_recheck)
                    && !verification_nudged
                    && _step + 1 < max_turns
                {
                    verification_nudged = true;
                    let sample: Vec<String> = edited_code_files.iter().take(5).cloned().collect();
                    let prefix = if needs_ui_recheck {
                        format!(
                            "Bạn vừa sửa file giao diện nhưng CHƯA chạy lại `browser_control(action='audit_page', url='{}')` đạt `UI_PASS` (curl API không đủ để xác nhận giao diện).",
                            last_audited_url.as_deref().unwrap_or("")
                        )
                    } else if unbacked_claim {
                        "Bạn vừa khẳng định test/build đã pass nhưng CHƯA có lượt kiểm chứng PASS nào trong phiên này.".to_string()
                    } else {
                        "Bạn vừa chỉnh sửa file mã nguồn nhưng chưa có lượt kiểm chứng PASS nào (`verify_project` hoặc `run_command` exit code 0).".to_string()
                    };
                    messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: format!(
                            "[Cognitive Verification Guard] {prefix} Files: ({}). Hãy chạy kiểm chứng thực tế trước khi chốt kết quả cuối.",
                            sample.join(", ")
                        ),
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                        tool_name: None,
                    });
                    continue;
                }

                // v6.0 Plan-Completion Guard (Ralph/PEV pattern):
                // If this turn created or updated a task_planner plan that still has pending/in_progress steps,
                // keep executing until the plan finishes (bounded by max_plan_nudges).
                if !turn_touched_plan_ids.is_empty()
                    && !hit_tier3_block
                    && plan_nudges < eff_max_plan_nudges
                    && _step + 1 < max_turns
                {
                    let mut remaining_desc = Vec::new();
                    for pid in &turn_touched_plan_ids {
                        if let Ok(Some(plan)) = self.storage.get_plan(pid) {
                            if plan.status == "active" {
                                let open_steps: Vec<String> = plan
                                    .steps
                                    .iter()
                                    .filter(|s| s.status == "pending" || s.status == "in_progress")
                                    .take(4)
                                    .map(|s| format!("#{}: {}", s.index, s.title))
                                    .collect();
                                if !open_steps.is_empty() {
                                    remaining_desc.push(format!(
                                        "Plan `{}` ({}) còn bước: {}",
                                        plan.id,
                                        plan.title,
                                        open_steps.join("; ")
                                    ));
                                }
                            }
                        }
                    }
                    if !remaining_desc.is_empty() {
                        plan_nudges += 1;
                        messages.push(LlmMessage {
                            role: "user".to_string(),
                            content: format!(
                                "[Plan-Completion Guard {}/{}] Kế hoạch bạn đang thực hiện vẫn còn bước chưa hoàn tất: {}. Hãy tiếp tục thực thi các bước còn lại và cập nhật trạng thái bằng `task_planner` trước khi kết thúc.",
                                plan_nudges,
                                eff_max_plan_nudges,
                                remaining_desc.join(" | ")
                            ),
                            images: Vec::new(),
                            tool_calls: Vec::new(),
                            tool_call_id: None,
                            tool_name: None,
                        });
                        continue;
                    }
                }

                // Zero-silence completion guarantee: if the model still returned empty text after
                // recovery retries, emit a structured Hermes-style receipt so the user is never left hanging.
                if turn.text.trim().is_empty() && last_assistant_reply.trim().is_empty() {
                    let receipt = autonomy::format_completion_receipt(
                        if last_any_error.is_some() { "CÓ LỖI / CHƯA HOÀN TẤT" } else { "ĐÃ DỪNG" },
                        "Model không trả về văn bản tổng kết cuối cùng.",
                        turn_actions.len(),
                        &turn_files,
                        last_any_error.as_ref(),
                        "",
                        "Thử gửi 'tiếp tục' hoặc đổi model nếu model hiện tại trả phản hồi rỗng.",
                    );
                    last_assistant_reply = receipt.clone();
                    self.send_session_update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": receipt }
                        }),
                    );
                    let _ = self.storage.append_message(
                        session_id,
                        "assistant",
                        &receipt,
                        None,
                        None,
                        None,
                        None,
                    );
                }

                memory_engine::record_turn_episode(
                    &self.storage,
                    session_id,
                    &cwd,
                    &active_provider.id,
                    &active_model,
                    user_prompt,
                    &turn_actions,
                    &turn_files,
                    &last_assistant_reply,
                );
                // v7.1 Background Self-Improving Reflector (Chặng 2):
                // Runs completely detached (0ms added user latency) to update User Persona
                // and autonomously create/patch verified SKILL.md entries on complex turns.
                if cognitive_route.tier != crate::cognitive_router::CognitiveTier::FastChat {
                    crate::reflector::spawn_background_reflection(
                        Arc::clone(&self.storage),
                        self.http.clone(),
                        active_provider.clone(),
                        active_model.clone(),
                        crate::reflector::ReflectionInput {
                            session_id: session_id.to_string(),
                            cwd: cwd.clone(),
                            user_prompt: user_prompt.to_string(),
                            actions: turn_actions.clone(),
                            files: turn_files.clone(),
                            outcome_reply: last_assistant_reply.clone(),
                            ran_verification,
                            recovered_from_error: recovered_from_error_in_turn,
                        },
                    );
                }
                self.session_last_models
                    .lock()
                    .await
                    .insert(session_id.to_string(), format!("{}::{}", active_provider.id, active_model));
                return Ok(("end_turn".to_string(), total_usage));
            }

            empty_retries_in_streak = 0;

            // v7.4.0 Explicit `ask_user` Immediate Turn-Release (Hermes/Antigravity parity):
            // If the LLM calls `ask_user`, stream the formatted question/options directly to the UI
            // and IMMEDIATELY end the turn (`end_turn`) so the user can reply right away without waiting!
            if let Some(ask_tc) = turn.tool_calls.iter().find(|tc| tc.name == "ask_user") {
                let prompt_md = tools::format_ask_user_prompt(&ask_tc.arguments);
                let needs_stream = !prompt_md.is_empty() && !turn.text.contains(&prompt_md);
                if needs_stream {
                    let prefix = if turn.text.trim().is_empty() { "" } else { "\n\n" };
                    let chunk = format!("{prefix}{prompt_md}");
                    self.send_session_update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": chunk }
                        }),
                    );
                    let _ = self.storage.append_message(
                        session_id,
                        "tool",
                        "Question delivered to user; waiting for user reply.",
                        None,
                        None,
                        Some(&ask_tc.id),
                        Some("ask_user"),
                    );
                    let _ = self.storage.append_message(
                        session_id,
                        "assistant",
                        &prompt_md,
                        None,
                        None,
                        None,
                        None,
                    );
                    last_assistant_reply = prompt_md;
                } else {
                    let _ = self.storage.append_message(
                        session_id,
                        "tool",
                        "Question delivered to user; waiting for user reply.",
                        None,
                        None,
                        Some(&ask_tc.id),
                        Some("ask_user"),
                    );
                }
                // Zero-silence completion guarantee: if the model still returned empty text after
                // recovery retries, emit a structured Hermes-style receipt so the user is never left hanging.
                if turn.text.trim().is_empty() && last_assistant_reply.trim().is_empty() {
                    let receipt = autonomy::format_completion_receipt(
                        if last_any_error.is_some() { "CÓ LỖI / CHƯA HOÀN TẤT" } else { "ĐÃ DỪNG" },
                        "Model không trả về văn bản tổng kết cuối cùng.",
                        turn_actions.len(),
                        &turn_files,
                        last_any_error.as_ref(),
                        "",
                        "Thử gửi 'tiếp tục' hoặc đổi model nếu model hiện tại trả phản hồi rỗng.",
                    );
                    last_assistant_reply = receipt.clone();
                    self.send_session_update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": receipt }
                        }),
                    );
                    let _ = self.storage.append_message(
                        session_id,
                        "assistant",
                        &receipt,
                        None,
                        None,
                        None,
                        None,
                    );
                }

                memory_engine::record_turn_episode(
                    &self.storage,
                    session_id,
                    &cwd,
                    &active_provider.id,
                    &active_model,
                    user_prompt,
                    &turn_actions,
                    &turn_files,
                    &last_assistant_reply,
                );
                self.session_last_models
                    .lock()
                    .await
                    .insert(session_id.to_string(), format!("{}::{}", active_provider.id, active_model));
                return Ok(("end_turn".to_string(), total_usage));
            }

            let mut plugins_mutated = false;
            let mut toolsets_mutated = false;
            let mut pending_vision_images = Vec::new();

            // Parallel Tool Execution: when LLM calls multiple independent read-only tools in 1 turn,
            // execute them concurrently via `join_all` for 2-3x faster response latency!
            let can_parallel = turn.tool_calls.len() > 1
                && turn
                    .tool_calls
                    .iter()
                    .all(|tc| token_opt::is_parallel_safe_tool(&tc.name) && !tools::tool_needs_permission(&tc.name));

            if can_parallel {
                for tc in &turn.tool_calls {
                    let title = tools::tool_display_title(&tc.name, &tc.arguments);
                    let kind = tools::tool_kind(&tc.name);
                    self.send_session_update(
                        session_id,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": tc.id,
                            "title": title,
                            "status": "running",
                            "kind": kind,
                            "rawInput": tc.arguments,
                        }),
                    );
                }

                let futs = turn.tool_calls.iter().map(|tc| {
                    let cwd_ref = &cwd;
                    let storage_ref = &self.storage;
                    let http_ref = &self.http;
                    let mcp_ref = &self.mcp;
                    let procs_ref = &self.procs;
                    let browser_ref = &self.browser;
                    async move {
                        tools::execute_tool(
                            &tc.name,
                            &tc.arguments,
                            cwd_ref,
                            storage_ref,
                            http_ref,
                            mcp_ref,
                            procs_ref,
                            browser_ref,
                        )
                        .await
                    }
                });
                let parallel_started = std::time::Instant::now();
                let results = join_all(futs).await;
                let parallel_ms = parallel_started.elapsed().as_millis() as u64;

                for (tc, res) in turn.tool_calls.iter().zip(results.into_iter()) {
                    let title = tools::tool_display_title(&tc.name, &tc.arguments);
                    let kind = tools::tool_kind(&tc.name);
                    let (status_str, tool_output) = match res {
                        Ok(out) => {
                            if out.contains("[HQ_VISION_IMAGE:") {
                                pending_vision_images.extend(tools::extract_attached_images(&out));
                            }
                            ("completed", out)
                        }
                        Err(e) => ("failed", format!("Tool error: {e}")),
                    };
                    let p_failed = status_str != "completed"
                        || autonomy::is_tool_output_failure(&tc.name, &tool_output);
                    if p_failed {
                        last_any_error = Some((
                            tc.name.clone(),
                            autonomy::extract_error_headline(&tool_output, 240),
                        ));
                    }
                    let _ = loop_detector.record(&tc.name, &tc.arguments, p_failed);
                    if !p_failed && tc.name == "task_planner" {
                        if let Some(pid) = extract_plan_id_from_output(&tool_output) {
                            turn_touched_plan_ids.insert(pid);
                        }
                    }
                    turn_actions.push(memory_engine::format_tool_action(
                        &tc.name,
                        &tc.arguments,
                        !p_failed,
                    ));
                    turn_files.extend(memory_engine::extract_files_from_tool_call(
                        &tc.name,
                        &tc.arguments,
                    ));
                    let out_preview = tools::truncate_chars(&security::redact_secrets(&tool_output), 360);
                    let mut upd = json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": tc.id,
                        "title": title,
                        "status": if p_failed { "failed" } else { status_str },
                        "kind": kind,
                        "rawInput": tc.arguments,
                        "outputPreview": out_preview,
                        "durationMs": parallel_ms,
                    });
                    if p_failed {
                        upd["error"] = json!(autonomy::extract_error_headline(&tool_output, 220));
                    }
                    if tc.name == "run_command" {
                        if let Some(code) = autonomy::parse_shell_exit_code(&tool_output) {
                            upd["exitCode"] = json!(code);
                        }
                    }
                    self.send_session_update(session_id, upd);
                    self.storage.append_message(
                        session_id,
                        "tool",
                        &tool_output,
                        None,
                        None,
                        Some(&tc.id),
                        Some(&tc.name),
                    )?;
                    messages.push(LlmMessage {
                        role: "tool".to_string(),
                        content: tool_output,
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(tc.id.clone()),
                        tool_name: Some(tc.name.clone()),
                    });
                }
            } else {
                for tc in &turn.tool_calls {
                    if *cancel_rx.borrow() {
                        return Ok(("cancelled".to_string(), total_usage));
                    }

                    let title = tools::tool_display_title(&tc.name, &tc.arguments);
                    let kind = tools::tool_kind(&tc.name);

                    self.send_session_update(
                        session_id,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": tc.id,
                            "title": title,
                            "status": "running",
                            "kind": kind,
                            "rawInput": tc.arguments,
                        }),
                    );

                    // v6.0 Risk-Tiered Autonomy Gate (Tier 0-3 + Python AST scan + Decision Ledger)
                    let mut assessment = autonomy::classify_tool_risk(&tc.name, &tc.arguments, &cwd);
                    if tc.name == "python_exec" && assessment.tier != RiskTier::Tier3 {
                        let code = tc
                            .arguments
                            .get("code")
                            .or_else(|| tc.arguments.get("script"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if !code.trim().is_empty() {
                            let ast = security::audit_python_ast("python_exec", code).await;
                            if ast.risk_level == "high" {
                                assessment = RiskAssessment {
                                    tier: RiskTier::Tier3,
                                    reason: ast
                                        .findings
                                        .first()
                                        .cloned()
                                        .unwrap_or_else(|| "High-risk Python AST".to_string()),
                                    reversible: false,
                                };
                            }
                        }
                    }
                    let perm_action = autonomy::decide_permission(&cfg.autonomy, &assessment);
                    let mut blocked_reason: Option<String> = None;
                    let allowed = match perm_action {
                        PermissionAction::Allow => true,
                        PermissionAction::AllowLogged => {
                            let _ = self.storage.record_decision(
                                session_id,
                                "auto_allow_tier2",
                                assessment.tier.label(),
                                &tc.name,
                                &title,
                                &assessment.reason,
                            );
                            self.send_session_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "autonomy_decision",
                                    "kind": "auto_allow_tier2",
                                    "tier": assessment.tier.label(),
                                    "tool": tc.name,
                                    "summary": title,
                                }),
                            );
                            true
                        }
                        PermissionAction::AskUser => {
                            self.request_permission(session_id, &tc.id, &title, &tc.arguments)
                                .await
                        }
                        PermissionAction::HardBlock => {
                            hit_tier3_block = true;
                            blocked_reason = Some(assessment.reason.clone());
                            let _ = self.storage.record_decision(
                                session_id,
                                "tier3_hard_block",
                                assessment.tier.label(),
                                &tc.name,
                                &title,
                                &assessment.reason,
                            );
                            self.send_session_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "autonomy_decision",
                                    "kind": "tier3_hard_block",
                                    "tier": assessment.tier.label(),
                                    "tool": tc.name,
                                    "summary": title,
                                    "reason": assessment.reason,
                                }),
                            );
                            false
                        }
                    };

                    let tool_started = std::time::Instant::now();
                    let (status_str, mut tool_output) = if let Some(reason) = blocked_reason {
                        (
                            "failed",
                            format!(
                                "Permission denied (Tier 3 Hard-Block): {reason}. Action refused for safety — choose a safe reversible alternative or explain this blocker clearly."
                            ),
                        )
                    } else if !allowed {
                        (
                            "failed",
                            "Permission denied by user for this tool call.".to_string(),
                        )
                    } else if tc.name == "tool_search" {
                        match token_opt::exec_tool_search(&tc.arguments, &all_tools, &mut active_groups) {
                            Ok(out) => {
                                toolsets_mutated = true;
                                ("completed", out)
                            }
                            Err(e) => ("failed", format!("Tool error: {e}")),
                        }
                    } else {
                        match tools::execute_tool(
                            &tc.name,
                            &tc.arguments,
                            &cwd,
                            &self.storage,
                            &self.http,
                            &self.mcp,
                            &self.procs,
                            &self.browser,
                        )
                        .await
                        {
                            Ok(out) => {
                                if tc.name == "plugin_manager" {
                                    plugins_mutated = true;
                                }
                                if out.contains("[HQ_VISION_IMAGE:") {
                                    pending_vision_images.extend(tools::extract_attached_images(&out));
                                }
                                ("completed", out)
                            }
                            Err(e) => ("failed", format!("Tool error: {e}")),
                        }
                    };

                    // v6.0 Exit-Code-Aware Cognitive Telemetry, 3-State Circuit Breaker & Auto-Escalation
                    let mut tool_failed = status_str != "completed"
                        || autonomy::is_tool_output_failure(&tc.name, &tool_output);
                    let action_desc = memory_engine::format_tool_action(
                        &tc.name,
                        &tc.arguments,
                        !tool_failed,
                    );
                    let touched_now = memory_engine::extract_files_from_tool_call(&tc.name, &tc.arguments);
                    let mut should_trip_breaker = false;
                    if !tool_failed {
                        if matches!(tc.name.as_str(), "write_file" | "edit_file" | "multi_edit") {
                            for f in &touched_now {
                                if !turn_baseline_checkpoints.contains_key(f) {
                                    let p = std::path::Path::new(f);
                                    let resolved_p = if p.is_absolute() {
                                        p.to_path_buf()
                                    } else {
                                        std::path::Path::new(&cwd).join(p)
                                    };
                                    if let Some(cp_id) = crate::checkpoint::latest_checkpoint_for_path(&resolved_p) {
                                        turn_baseline_checkpoints.insert(f.clone(), cp_id);
                                    }
                                }
                                if is_verifiable_code_file(f) && !edited_code_files.contains(f) {
                                    edited_code_files.push(f.clone());
                                }
                                if is_ui_file(f) {
                                    ran_ui_verify_after_edit = false;
                                }
                            }
                        }
                        if tc.name == "browser_control" {
                            if let Some(u) = tc.arguments.get("url").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                                last_audited_url = Some(u.trim().to_string());
                            }
                            if matches!(
                                tc.arguments.get("action").and_then(|v| v.as_str()).unwrap_or(""),
                                "audit_page" | "audit_diff" | "verify_ui" | "verify_flow"
                            ) && (tool_output.contains("UI_PASS") || tool_output.contains("FLOW_PASS"))
                            {
                                ran_ui_verify_after_edit = true;
                            }
                        }
                        if tc.name == "task_planner" {
                            if let Some(pid) = extract_plan_id_from_output(&tool_output) {
                                turn_touched_plan_ids.insert(pid);
                            }
                        }
                        if is_verification_tool_call(&tc.name, &tc.arguments) {
                            ran_verification = true;
                        }
                        if tc.name == "run_command" {
                            let stripped = tool_output
                                .replace("--- STDOUT ---", "")
                                .replace("--- STDERR ---", "")
                                .trim()
                                .to_string();
                            if stripped == "Exit code: 0" {
                                tool_output.push_str("\n[Gợi ý] Lệnh exit 0 nhưng không có output. Đừng lặp lại lệnh này — hãy kiểm tra trực tiếp bằng read_file/search_files/list_dir hoặc chuyển bước tiếp theo.");
                            }
                        }
                        match loop_detector.record(&tc.name, &tc.arguments, false) {
                            LoopSignal::None => {}
                            LoopSignal::ReflexionWarning(cnt, msg) => {
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": "no_progress_warning",
                                        "summary": format!("Cảnh báo lặp vô ích ({cnt}/5) với `{}` — đang đổi chiến lược.", tc.name),
                                    }),
                                );
                                tool_output.push_str("\n\n");
                                tool_output.push_str(&msg);
                            }
                            LoopSignal::Escalate(msg) => {
                                loop_detector.mark_escalated();
                                let mut escalated_note = format!("\n\n[{msg}]");
                                if !cfg.reasoning_model.trim().is_empty() {
                                    if let Some((rp, rm)) = cfg.resolve_provider_and_model(Some(cfg.reasoning_model.trim())) {
                                        if format!("{}::{}", rp.id, rm) != format!("{}::{}", active_provider.id, active_model) {
                                            active_provider = rp;
                                            active_model = rm.clone();
                                            escalated_note.push_str(&format!(" Đã tự động leo thang sang reasoning model `{rm}`."));
                                        }
                                    }
                                }
                                tool_output.push_str(&escalated_note);
                                // v7.0 Self-Healing Clean-Context Debugger Escalation (once per turn):
                                // When stuck in a repeated failure loop, spawn an unpolluted `debugger`
                                // subagent to pinpoint the root cause from fresh context.
                                if !self_heal_debugger_ran {
                                    self_heal_debugger_ran = true;
                                    let dbg_args = json!({
                                        "role": "debugger",
                                        "cwd": cwd,
                                        "max_turns": 5,
                                        "task": format!(
                                            "Chẩn đoán nguyên nhân gốc rễ (KHÔNG đoán mò) cho lỗi lặp lại từ công cụ `{}`.\nCác file đã sửa trong phiên: {:?}\nLog lỗi gần nhất:\n{}",
                                            tc.name,
                                            edited_code_files,
                                            tools::truncate_chars(&tool_output, 2200)
                                        ),
                                    });
                                    if let Ok(Ok(diag)) = tokio::time::timeout(
                                        std::time::Duration::from_secs(45),
                                        crate::subagent::run_subagent_task(
                                            &dbg_args,
                                            &cwd,
                                            &self.storage,
                                            &self.http,
                                            &self.mcp,
                                            &self.procs,
                                            &self.browser,
                                        ),
                                    )
                                    .await
                                    {
                                        self.send_session_update(
                                            session_id,
                                            json!({
                                                "sessionUpdate": "autonomy_decision",
                                                "kind": "self_heal_debugger",
                                                "summary": "Đã gọi Debugger tách ngữ cảnh sạch để chẩn đoán lỗi lặp lại.",
                                            }),
                                        );
                                        tool_output.push_str("\n\n[HQ v7.0 Self-Heal Debugger Diagnosis]\n");
                                        tool_output.push_str(&tools::truncate_chars(&diag, 2200));
                                    }
                                }
                            }
                            LoopSignal::CircuitOpen(msg) => {
                                should_trip_breaker = true;
                                // v7.0 Auto-Checkpoint Rollback: restore pre-turn baseline snapshots
                                // so broken experimental edits never leave the repository corrupted.
                                let mut rolled_back: Vec<String> = Vec::new();
                                for (fpath, cp_id) in &turn_baseline_checkpoints {
                                    if crate::checkpoint::restore_checkpoint(cp_id, None).is_ok() {
                                        rolled_back.push(format!("{fpath} (cp:{cp_id})"));
                                    }
                                }
                                let _ = self.storage.record_decision(
                                    session_id,
                                    "circuit_breaker_open",
                                    assessment.tier.label(),
                                    &tc.name,
                                    &title,
                                    &msg,
                                );
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": if rolled_back.is_empty() { "circuit_breaker_open" } else { "auto_rollback" },
                                        "summary": if rolled_back.is_empty() {
                                            msg.clone()
                                        } else {
                                            format!("{msg} | Đã tự động hoàn tác {} tệp về checkpoint an toàn.", rolled_back.len())
                                        },
                                    }),
                                );
                                tool_output.push_str("\n\n");
                                tool_output.push_str(&msg);
                                if !rolled_back.is_empty() {
                                    tool_output.push_str(&format!(
                                        "\n[HQ v7.0 Auto-Rollback] Đã khôi phục nguyên trạng: {}",
                                        rolled_back.join(", ")
                                    ));
                                }
                            }
                        }
                        if let Some((ftool, ferr)) = last_failed_tool.take() {
                            recovered_from_error_in_turn = true;
                            memory_engine::record_recovery_lesson(
                                &self.storage,
                                &cwd,
                                &ftool,
                                &ferr,
                                &action_desc,
                            );
                        }
                    } else {
                        let err_head = autonomy::extract_error_headline(&tool_output, 240);
                        last_failed_tool = Some((tc.name.clone(), err_head.clone()));
                        last_any_error = Some((tc.name.clone(), err_head.clone()));
                        match loop_detector.record(&tc.name, &tc.arguments, true) {
                            LoopSignal::None => {}
                            LoopSignal::ReflexionWarning(cnt, msg) => {
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": "reflexion_retry",
                                        "summary": format!("Thử lại lỗi lần {cnt} (`{}`): {}", tc.name, tools::truncate_chars(&err_head, 120)),
                                    }),
                                );
                                tool_output.push_str("\n\n");
                                tool_output.push_str(&msg);
                            }
                            LoopSignal::Escalate(msg) => {
                                loop_detector.mark_escalated();
                                let mut escalated_note = format!("\n\n[{msg}]");
                                if !cfg.reasoning_model.trim().is_empty() {
                                    if let Some((rp, rm)) = cfg.resolve_provider_and_model(Some(cfg.reasoning_model.trim())) {
                                        if format!("{}::{}", rp.id, rm) != format!("{}::{}", active_provider.id, active_model) {
                                            active_provider = rp;
                                            active_model = rm.clone();
                                            escalated_note.push_str(&format!(" Đã tự động leo thang sang reasoning model `{rm}` để tìm nguyên nhân gốc rễ."));
                                        }
                                    }
                                }
                                let _ = self.storage.record_decision(
                                    session_id,
                                    "reasoning_escalation",
                                    assessment.tier.label(),
                                    &tc.name,
                                    &title,
                                    &msg,
                                );
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": "reasoning_escalation",
                                        "summary": msg,
                                        "model": active_model,
                                    }),
                                );
                                tool_output.push_str(&escalated_note);
                                // v7.0 Self-Healing Clean-Context Debugger Escalation (once per turn):
                                // When stuck in a repeated failure loop, spawn an unpolluted `debugger`
                                // subagent to pinpoint the root cause from fresh context.
                                if !self_heal_debugger_ran {
                                    self_heal_debugger_ran = true;
                                    let dbg_args = json!({
                                        "role": "debugger",
                                        "cwd": cwd,
                                        "max_turns": 5,
                                        "task": format!(
                                            "Chẩn đoán nguyên nhân gốc rễ (KHÔNG đoán mò) cho lỗi lặp lại từ công cụ `{}`.\nCác file đã sửa trong phiên: {:?}\nLog lỗi gần nhất:\n{}",
                                            tc.name,
                                            edited_code_files,
                                            tools::truncate_chars(&tool_output, 2200)
                                        ),
                                    });
                                    if let Ok(Ok(diag)) = tokio::time::timeout(
                                        std::time::Duration::from_secs(45),
                                        crate::subagent::run_subagent_task(
                                            &dbg_args,
                                            &cwd,
                                            &self.storage,
                                            &self.http,
                                            &self.mcp,
                                            &self.procs,
                                            &self.browser,
                                        ),
                                    )
                                    .await
                                    {
                                        self.send_session_update(
                                            session_id,
                                            json!({
                                                "sessionUpdate": "autonomy_decision",
                                                "kind": "self_heal_debugger",
                                                "summary": "Đã gọi Debugger tách ngữ cảnh sạch để chẩn đoán lỗi lặp lại.",
                                            }),
                                        );
                                        tool_output.push_str("\n\n[HQ v7.0 Self-Heal Debugger Diagnosis]\n");
                                        tool_output.push_str(&tools::truncate_chars(&diag, 2200));
                                    }
                                }
                            }
                            LoopSignal::CircuitOpen(msg) => {
                                should_trip_breaker = true;
                                // v7.0 Auto-Checkpoint Rollback: restore pre-turn baseline snapshots
                                // so broken experimental edits never leave the repository corrupted.
                                let mut rolled_back: Vec<String> = Vec::new();
                                for (fpath, cp_id) in &turn_baseline_checkpoints {
                                    if crate::checkpoint::restore_checkpoint(cp_id, None).is_ok() {
                                        rolled_back.push(format!("{fpath} (cp:{cp_id})"));
                                    }
                                }
                                let _ = self.storage.record_decision(
                                    session_id,
                                    "circuit_breaker_open",
                                    assessment.tier.label(),
                                    &tc.name,
                                    &title,
                                    &msg,
                                );
                                self.send_session_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "autonomy_decision",
                                        "kind": if rolled_back.is_empty() { "circuit_breaker_open" } else { "auto_rollback" },
                                        "summary": if rolled_back.is_empty() {
                                            msg.clone()
                                        } else {
                                            format!("{msg} | Đã tự động hoàn tác {} tệp về checkpoint an toàn.", rolled_back.len())
                                        },
                                    }),
                                );
                                tool_output.push_str("\n\n");
                                tool_output.push_str(&msg);
                                if !rolled_back.is_empty() {
                                    tool_output.push_str(&format!(
                                        "\n[HQ v7.0 Auto-Rollback] Đã khôi phục nguyên trạng: {}",
                                        rolled_back.join(", ")
                                    ));
                                }
                            }
                        }
                    }

                    // Sequential-Read Guard: prevent burning 20-80 turns reading the same file chunk by chunk
                    if tc.name == "read_file" {
                        let rpath = tc
                            .arguments
                            .get("path")
                            .or_else(|| tc.arguments.get("file_path"))
                            .or_else(|| tc.arguments.get("file"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !rpath.is_empty() && rpath == last_read_path {
                            consecutive_same_file_reads += 1;
                        } else {
                            last_read_path = rpath.clone();
                            consecutive_same_file_reads = 1;
                        }
                        if consecutive_same_file_reads == 3 {
                            tool_output.push_str(
                                "\n\n[Read-Loop Guard] Bạn đã đọc liên tiếp 3 đoạn trên cùng 1 file. \
                                KHÔNG đọc tuần tự từng khúc nhỏ nữa — hãy dùng `search_files(pattern=..., path=...)` \
                                để nhảy thẳng tới hàm/từ khóa cần tìm hoặc dùng `code_intel` để xem cấu trúc file.",
                            );
                        } else if consecutive_same_file_reads >= 6 {
                            tool_failed = true;
                            tool_output = format!(
                                "[Read-Loop Guard] Đã chặn đọc tuần tự quá {} lần trên cùng file '{}'. \
                                Hãy dùng `search_files` (grep theo từ khóa/tên hàm) hoặc trả lời ngay nếu đã có đủ thông tin.",
                                consecutive_same_file_reads, rpath
                            );
                        }
                    } else if matches!(
                        tc.name.as_str(),
                        "search_files" | "code_intel" | "edit_file" | "multi_edit" | "write_file" | "run_command"
                    ) {
                        consecutive_same_file_reads = 0;
                    }

                    // Tool Preference Guard: nudge away from repetitive read-only shell commands
                    if autonomy::is_read_only_file_shell_call(&tc.name, &tc.arguments) {
                        consecutive_file_shell_calls += 1;
                        if consecutive_file_shell_calls == 4 {
                            self.send_session_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "autonomy_decision",
                                    "kind": "tool_preference_hint",
                                    "summary": "Chuyển hướng từ run_command sang read_file/list_dir/search_files để đọc file nhanh & chính xác hơn.",
                                }),
                            );
                            tool_output.push_str("\n\n[Tool Preference Guard] Bạn đã gọi `run_command` 4 lần liên tiếp chỉ để đọc/tìm file. Hãy dùng trực tiếp `read_file`, `list_dir`, `search_files` (nhanh, chuẩn Unicode, không lỗi dấu ngoặc kép trên Windows).");
                        }
                    } else if matches!(tc.name.as_str(), "read_file" | "list_dir" | "search_files" | "edit_file" | "multi_edit" | "write_file") {
                        consecutive_file_shell_calls = 0;
                    }

                    let tool_ms = tool_started.elapsed().as_millis() as u64;
                    if !tool_failed && !touched_now.is_empty() {
                        let new_files: Vec<String> = touched_now
                            .iter()
                            .filter(|f| {
                                let key = std::path::Path::new(f)
                                    .parent()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default();
                                !key.is_empty() && seen_subhint_dirs.insert(key)
                            })
                            .cloned()
                            .collect();
                        if !new_files.is_empty() {
                            let sub_hints = memory_engine::load_subdirectory_hints(&cwd, &new_files, 1_200);
                            if !sub_hints.trim().is_empty() {
                                tool_output.push_str("\n\n");
                                tool_output.push_str(&sub_hints);
                            }
                        }
                    }
                    turn_actions.push(action_desc);
                    turn_files.extend(touched_now);

                    let out_preview = tools::truncate_chars(&security::redact_secrets(&tool_output), 360);
                    let mut upd = json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": tc.id,
                        "title": title,
                        "status": if tool_failed { "failed" } else { status_str },
                        "kind": kind,
                        "rawInput": tc.arguments,
                        "outputPreview": out_preview,
                        "durationMs": tool_ms,
                    });
                    if tool_failed {
                        upd["error"] = json!(autonomy::extract_error_headline(&tool_output, 220));
                    }
                    if tc.name == "run_command" {
                        if let Some(code) = autonomy::parse_shell_exit_code(&tool_output) {
                            upd["exitCode"] = json!(code);
                        }
                    }
                    self.send_session_update(session_id, upd);

                    self.storage.append_message(
                        session_id,
                        "tool",
                        &tool_output,
                        None,
                        None,
                        Some(&tc.id),
                        Some(&tc.name),
                    )?;

                    messages.push(LlmMessage {
                        role: "tool".to_string(),
                        content: tool_output,
                        images: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(tc.id.clone()),
                        tool_name: Some(tc.name.clone()),
                    });

                    if should_trip_breaker {
                        let summary_msg = autonomy::format_completion_receipt(
                            "CIRCUIT BREAKER — ĐÃ NGẮT MẠCH",
                            &format!("Dừng an toàn sau nhiều lần thử `{title}` thất bại/lặp lại."),
                            turn_actions.len(),
                            &turn_files,
                            last_any_error.as_ref().or(last_failed_tool.as_ref()),
                            &last_assistant_reply,
                            "Kiểm tra lỗi thật ở trên (hoặc `checkpoint_manager(action='list')` để khôi phục nếu có chỉnh sửa) rồi giao hướng dẫn cụ thể hơn.",
                        );
                        self.send_session_update(
                            session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": summary_msg }
                            }),
                        );
                        let _ = self.storage.append_message(
                            session_id,
                            "assistant",
                            &summary_msg,
                            None,
                            None,
                            None,
                            None,
                        );
                        memory_engine::record_turn_episode(
                            &self.storage,
                            session_id,
                            &cwd,
                            &active_provider.id,
                            &active_model,
                            user_prompt,
                            &turn_actions,
                            &turn_files,
                            &summary_msg,
                        );
                        return Ok(("circuit_breaker".to_string(), total_usage));
                    }
                }
            }

            // Hot-reload newly created/edited plugins OR newly activated deferred toolsets immediately!
            if plugins_mutated {
                all_tools = self.assemble_tools(&cfg).await;
                active_tools = token_opt::filter_tools_for_groups(&all_tools, &active_groups);
            } else if toolsets_mutated {
                active_tools = token_opt::filter_tools_for_groups(&all_tools, &active_groups);
            }

            // Feed captured desktop screenshot directly into the Vision LLM context
            if !pending_vision_images.is_empty() {
                messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: "[Hệ thống] Đây là ảnh chụp màn hình desktop vừa thu được từ `desktop_control(screenshot)`. Hãy quan sát trực tiếp và tiếp tục tác vụ.".to_string(),
                    images: pending_vision_images,
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                });
            }
        }

        let max_turns_summary = autonomy::format_completion_receipt(
            &format!("HẾT {max_turns}/{max_turns} LƯỢT"),
            "Đã dùng hết ngân sách lượt thực thi trước khi model chốt xong.",
            turn_actions.len(),
            &turn_files,
            last_any_error.as_ref(),
            &last_assistant_reply,
            "Gửi 'tiếp tục từ bước còn lại' hoặc tăng `max_turns` trong cấu hình HQ Agent.",
        );
        self.send_session_update(
            session_id,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": max_turns_summary }
            }),
        );
        let _ = self.storage.append_message(
            session_id,
            "assistant",
            &max_turns_summary,
            None,
            None,
            None,
            None,
        );
        let final_reply_for_mem = if last_assistant_reply.trim().is_empty() {
            max_turns_summary.clone()
        } else {
            format!("{last_assistant_reply}\n{max_turns_summary}")
        };
        memory_engine::record_turn_episode(
            &self.storage,
            session_id,
            &cwd,
            &active_provider.id,
            &active_model,
            user_prompt,
            &turn_actions,
            &turn_files,
            &final_reply_for_mem,
        );
        self.session_last_models
            .lock()
            .await
            .insert(session_id.to_string(), format!("{}::{}", active_provider.id, active_model));
        Ok(("max_turn_requests".to_string(), total_usage))
    }

    fn maybe_compact_session(&self, session_id: &str, threshold_chars: usize) -> Result<(), String> {
        let msgs = self.storage.get_messages(session_id, 500)?;
        let total_chars: usize = msgs.iter().map(|m| m.content.len()).sum();
        if total_chars <= threshold_chars || msgs.len() <= 16 {
            return Ok(());
        }

        let keep_tail = 12usize;
        let split_at = msgs.len().saturating_sub(keep_tail);
        if split_at == 0 {
            return Ok(());
        }
        let older = &msgs[..split_at];
        let keep_from_id = msgs[split_at].id;

        let existing = self
            .storage
            .get_session(session_id)?
            .map(|r| r.summary)
            .unwrap_or_default();
        let bounded_summary = context_compact::build_structured_summary(&existing, older);
        self.storage.set_session_summary(session_id, &bounded_summary)?;
        self.storage.delete_messages_before_id(session_id, keep_from_id)?;
        Ok(())
    }

    /// Context-aware side question (`/btw`): answers a question ABOUT the active session
    /// without mutating session history, calling tools, or invalidating the main transcript.
    async fn run_side_question(&self, session_id: &str, question: &str) -> Result<LlmUsage, String> {
        let cfg = HqAgentConfig::load_or_create();
        let rec = self
            .storage
            .get_session(session_id)?
            .ok_or_else(|| format!("Unknown session: {session_id}"))?;
        let (provider, model_name) = cfg
            .resolve_provider_and_model(rec.model.as_deref())
            .ok_or_else(|| "Chưa có Provider nào được cấu hình cho /btw.".to_string())?;
        let msgs = self.storage.get_messages(session_id, 80)?;
        let mut digest = String::new();
        if !rec.summary.trim().is_empty() {
            digest.push_str(&format!("[Summary]\n{}\n\n", tools::truncate_chars(&rec.summary, 3000)));
        }
        for m in msgs.iter().rev().take(24).rev() {
            if m.role == "user" || m.role == "assistant" {
                let piece = tools::truncate_chars(&security::redact_secrets(&m.content), 1000);
                digest.push_str(&format!("[{}]: {}\n", m.role, piece));
            }
        }
        let wire = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "Bạn là cùng trợ lý đang làm việc trong hội thoại bên dưới. Người dùng hỏi một câu PHỤ bằng `/btw` trong khi tác vụ chính giữ nguyên.\n\
                Quy tắc:\n- CHỈ trả lời câu hỏi phụ dựa trên ngữ cảnh đã có.\n- KHÔNG tiếp tục hay sửa tác vụ chính.\n- KHÔNG gọi tool.\n- Ngắn gọn, trực diện; nếu ngữ cảnh không đủ thì nói rõ.".to_string(),
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
            },
            LlmMessage {
                role: "user".to_string(),
                content: format!("{digest}\n---\nCâu hỏi phụ (/btw): {question}"),
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
            },
        ];

        let (tx, mut rx) = mpsc::unbounded_channel::<LlmStreamEvent>();
        let sid = session_id.to_string();
        let out_tx = self.stdout_tx.clone();
        let fwd = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let LlmStreamEvent::TextDelta(t) = ev {
                    if let Ok(line) = serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": sid,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": t }
                            }
                        }
                    })) {
                        let _ = out_tx.send(line);
                    }
                }
            }
        });

        let res = providers::stream_chat(
            &self.http,
            &provider,
            &model_name,
            &wire,
            &[],
            Some(0.2),
            Some(1024),
            tx,
        )
        .await;
        let _ = fwd.await;
        Ok(res?.usage)
    }
}

fn build_session_models_payload(
    session_id: &str,
    cfg: &HqAgentConfig,
    current_model: Option<&str>,
) -> Value {
    let available = cfg.list_available_models();
    let current = current_model
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .or_else(|| {
            if !cfg.active_model.is_empty() {
                Some(cfg.active_model.clone())
            } else {
                available.first().map(|(id, _, _)| id.clone())
            }
        })
        .unwrap_or_default();

    let available_models: Vec<Value> = available
        .iter()
        .map(|(id, name, group)| {
            json!({
                "modelId": id,
                "name": format!("{name} ({group})"),
            })
        })
        .collect();

    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for (id, name, group) in &available {
        grouped.entry(group.clone()).or_default().push(json!({
            "value": id,
            "name": name,
        }));
    }
    let config_entries: Vec<Value> = grouped
        .into_iter()
        .map(|(group, options)| {
            json!({
                "name": group,
                "group": group,
                "options": options,
            })
        })
        .collect();

    json!({
        "sessionId": session_id,
        "models": {
            "availableModels": available_models,
            "currentModelId": current,
        },
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "currentValue": current,
                "options": config_entries,
            }
        ]
    })
}

fn extract_prompt_text(prompt: Option<&Value>) -> String {
    let Some(val) = prompt else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let mut out = String::new();
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    out.push_str(t);
                }
            }
        }
        return out;
    }
    String::new()
}

fn extract_plan_id_from_output(output: &str) -> Option<String> {
    // Matches: Plan `plan_ab12cd34` [active]: ...
    let rest = output.trim_start().strip_prefix("Plan `")?;
    let id = rest.split('`').next()?.trim();
    if id.starts_with("plan_") && !id.is_empty() {
        Some(id.to_string())
    } else {
        None
    }
}

pub(crate) fn is_failover_eligible_error(err: &str) -> bool {
    let low = err.to_lowercase();
    low.contains("401")
        || low.contains("403")
        || low.contains("429")
        || low.contains("500")
        || low.contains("502")
        || low.contains("503")
        || low.contains("504")
        || low.contains("timeout")
        || low.contains("timed out")
        || low.contains("quota")
        || low.contains("rate limit")
        || low.contains("connection")
        || low.contains("overloaded")
        || low.contains("stream read error")
        || low.contains("error decoding response body")
        || low.contains("broken pipe")
        || low.contains("unexpected eof")
}

pub(crate) fn is_ui_file(path: &str) -> bool {
    let low = path.trim().to_lowercase();
    let ext = low.rsplit('.').next().unwrap_or("");
    matches!(ext, "html" | "htm" | "css" | "scss" | "vue" | "svelte" | "astro" | "tsx" | "jsx")
}

pub(crate) fn is_verifiable_code_file(path: &str) -> bool {
    let low = path.trim().to_lowercase();
    let ext = low.rsplit('.').next().unwrap_or("");
    matches!(
        ext,
        "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "dart" | "go" | "java" | "kt" | "swift" | "c" | "cpp" | "h" | "hpp" | "cs" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "vue" | "svelte" | "astro"
    )
}

pub(crate) fn is_verification_tool_call(tool_name: &str, args: &Value) -> bool {
    match tool_name {
        "run_command" | "python_exec" => true,
        "verify_project" => matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "run"
        ),
        "browser_control" => matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "audit_page" | "audit_diff" | "verify_ui" | "verify_flow"
        ),
        "code_intel" => args
            .get("action")
            .and_then(|v| v.as_str())
            .map(|a| a.eq_ignore_ascii_case("verify"))
            .unwrap_or(false),
        "design_studio" => args
            .get("action")
            .and_then(|v| v.as_str())
            .map(|a| matches!(a.to_lowercase().as_str(), "audit_accessibility" | "render_preview" | "export_svg_asset"))
            .unwrap_or(false),
        _ => false,
    }
}

/// v5.5 Action-First Execution Guard:
/// Detects when the user asked for a concrete local inspection/action on the machine/workspace,
/// yet the model called 0 tools and responded with a passive refusal or buck-passing deflection.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn needs_action_first_nudge(user_prompt: &str, reply: &str, tools_called: usize) -> bool {
    if tools_called > 0 {
        return false;
    }
    let prompt_low = user_prompt.to_lowercase();
    let reply_low = reply.to_lowercase();
    if reply_low.trim().is_empty() {
        return false;
    }

    const ACTION_SIGNALS: &[&str] = &[
        "kiểm tra", "xem giúp", "xem thử", "đưa lên", "upload", "deploy", "build", "biên dịch",
        "sửa ", "fix ", "tạo ", "chạy ", "khởi động", "cập nhật", "update", "xóa ", "dọn ",
        "localhost:", "127.0.0.1", "http://", "cổng ", "port ", "dự án", "project", "thư mục",
        "file ", "log ", "lỗi", "trạng thái", "status", "check ", "test ", "audit", "cài đặt",
        "web update", "ota", "git ",
    ];
    let is_actionable = ACTION_SIGNALS.iter().any(|k| prompt_low.contains(k));
    if !is_actionable {
        return false;
    }

    const PASSIVE_DEFLECTIONS: &[&str] = &[
        "không phải là công cụ",
        "không phải công cụ",
        "không thể trực tiếp",
        "không có quyền truy cập",
        "không thể truy cập",
        "không thể tự động",
        "không thể thực hiện trực tiếp",
        "bạn hãy chạy",
        "bạn có thể chạy",
        "hãy chạy lệnh",
        "hãy mở terminal",
        "vui lòng chạy lệnh",
        "tôi cần làm rõ",
        "chưa rõ bạn muốn",
        "i cannot directly",
        "i am unable to access",
        "please run the following command",
        "you can run the following",
    ];
    PASSIVE_DEFLECTIONS.iter().any(|p| reply_low.contains(p))
}
