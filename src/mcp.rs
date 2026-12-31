use crate::config::McpServerConfig;
use crate::providers::LlmToolDef;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::{timeout, Duration};

struct McpStdioConn {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
    tools: Vec<LlmToolDef>,
}

struct McpHttpConn {
    url: String,
    headers: HashMap<String, String>,
    session_id: Option<String>,
    next_id: AtomicU64,
    tools: Vec<LlmToolDef>,
}

pub struct McpManager {
    stdio_conns: Mutex<HashMap<String, McpStdioConn>>,
    http_conns: Mutex<HashMap<String, McpHttpConn>>,
    configs: Mutex<HashMap<String, McpServerConfig>>,
}

fn safe_srv_ident(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn parse_mcp_tools(srv_id: &str, list_res: &Value) -> Vec<LlmToolDef> {
    let mut tools = Vec::new();
    let safe_id = safe_srv_ident(srv_id);
    if let Some(arr) = list_res.get("tools").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let desc = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("MCP tool")
                .to_string();
            let schema = item
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            tools.push(LlmToolDef {
                name: format!("mcp__{safe_id}__{name}"),
                description: format!("[MCP:{srv_id}] {desc}"),
                parameters: schema,
            });
        }
    }
    tools
}

fn format_mcp_call_result(res: &Value) -> String {
    if let Some(content) = res.get("content").and_then(|v| v.as_array()) {
        let mut texts = Vec::new();
        for item in content {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                texts.push(t.to_string());
            } else {
                texts.push(item.to_string());
            }
        }
        return texts.join("\n");
    }
    res.to_string()
}

impl McpManager {
    pub fn new() -> Self {
        Self {
            stdio_conns: Mutex::new(HashMap::new()),
            http_conns: Mutex::new(HashMap::new()),
            configs: Mutex::new(HashMap::new()),
        }
    }

    pub async fn sync_servers(
        &self,
        servers: &[McpServerConfig],
        http: &reqwest::Client,
    ) -> Vec<LlmToolDef> {
        let mut cfg_map = self.configs.lock().await;
        cfg_map.clear();
        for s in servers {
            if s.enabled && !s.id.trim().is_empty() {
                cfg_map.insert(s.id.clone(), s.clone());
            }
        }
        let active_list: Vec<McpServerConfig> = cfg_map.values().cloned().collect();
        drop(cfg_map);

        let mut all_tools = Vec::new();

        // Sync stdio servers — connect missing servers CONCURRENTLY outside Mutex (8s cap each)
        let missing_stdio: Vec<McpServerConfig> = {
            let mut conns = self.stdio_conns.lock().await;
            conns.retain(|id, _| {
                active_list
                    .iter()
                    .any(|s| &s.id == id && s.transport.eq_ignore_ascii_case("stdio"))
            });
            active_list
                .iter()
                .filter(|s| {
                    s.transport.eq_ignore_ascii_case("stdio")
                        && !s.command.trim().is_empty()
                        && !conns.contains_key(&s.id)
                })
                .cloned()
                .collect()
        };
        if !missing_stdio.is_empty() {
            let connected = join_all(missing_stdio.into_iter().map(|srv| async move {
                let id = srv.id.clone();
                let res = timeout(Duration::from_secs(8), Self::connect_stdio(&srv)).await;
                (id, res)
            }))
            .await;
            let mut conns = self.stdio_conns.lock().await;
            for (id, res) in connected {
                if let Ok(Ok(conn)) = res {
                    conns.insert(id, conn);
                }
            }
        }
        {
            let conns = self.stdio_conns.lock().await;
            for srv in active_list
                .iter()
                .filter(|s| s.transport.eq_ignore_ascii_case("stdio"))
            {
                if let Some(conn) = conns.get(&srv.id) {
                    all_tools.extend(conn.tools.clone());
                }
            }
        }

        // Sync HTTP / Streamable SSE servers — connect missing servers CONCURRENTLY outside Mutex
        let missing_http: Vec<McpServerConfig> = {
            let mut hconns = self.http_conns.lock().await;
            hconns.retain(|id, _| {
                active_list
                    .iter()
                    .any(|s| &s.id == id && !s.transport.eq_ignore_ascii_case("stdio"))
            });
            active_list
                .iter()
                .filter(|s| {
                    !s.transport.eq_ignore_ascii_case("stdio")
                        && !s.url.trim().is_empty()
                        && !hconns.contains_key(&s.id)
                })
                .cloned()
                .collect()
        };
        if !missing_http.is_empty() {
            let connected = join_all(missing_http.into_iter().map(|srv| async move {
                let id = srv.id.clone();
                let res = timeout(Duration::from_secs(8), Self::connect_http(&srv, http)).await;
                (id, res)
            }))
            .await;
            let mut hconns = self.http_conns.lock().await;
            for (id, res) in connected {
                if let Ok(Ok(conn)) = res {
                    hconns.insert(id, conn);
                }
            }
        }
        {
            let hconns = self.http_conns.lock().await;
            for srv in active_list
                .iter()
                .filter(|s| !s.transport.eq_ignore_ascii_case("stdio"))
            {
                if let Some(conn) = hconns.get(&srv.id) {
                    all_tools.extend(conn.tools.clone());
                }
            }
        }

        all_tools
    }

    async fn connect_http(
        srv: &McpServerConfig,
        http: &reqwest::Client,
    ) -> Result<McpHttpConn, String> {
        let mut headers = srv.headers.clone();
        // OAuth 2.0 Client Credentials flow for remote MCP servers when configured
        if !srv.oauth_token_url.trim().is_empty()
            && !srv.oauth_client_id.trim().is_empty()
            && !headers.keys().any(|k| k.eq_ignore_ascii_case("authorization"))
        {
            if let Ok(resp) = http
                .post(srv.oauth_token_url.trim())
                .form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", srv.oauth_client_id.trim()),
                    ("client_secret", srv.oauth_client_secret.trim()),
                ])
                .timeout(Duration::from_secs(15))
                .send()
                .await
            {
                if let Ok(tok_json) = resp.json::<Value>().await {
                    if let Some(tok) = tok_json.get("access_token").and_then(|v| v.as_str()) {
                        headers.insert("Authorization".to_string(), format!("Bearer {tok}"));
                    }
                }
            }
        }

        let mut conn = McpHttpConn {
            url: srv.url.trim().to_string(),
            headers,
            session_id: None,
            next_id: AtomicU64::new(1),
            tools: Vec::new(),
        };

        let _ = Self::http_rpc_call(
            &mut conn,
            http,
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "hq-agent", "version": env!("CARGO_PKG_VERSION") }
            }),
            15,
        )
        .await?;

        if let Ok(list_res) =
            Self::http_rpc_call(&mut conn, http, "tools/list", json!({}), 15).await
        {
            conn.tools = parse_mcp_tools(&srv.id, &list_res);
        }
        Ok(conn)
    }

    async fn http_rpc_call(
        conn: &mut McpHttpConn,
        http: &reqwest::Client,
        method: &str,
        params: Value,
        timeout_secs: u64,
    ) -> Result<Value, String> {
        let id = conn.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut req = http
            .post(&conn.url)
            .header("Accept", "application/json, text/event-stream")
            .json(&payload);
        if let Some(sid) = &conn.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &conn.headers {
            if !k.trim().is_empty() {
                req = req.header(k.trim(), v.trim());
            }
        }
        let resp = req
            .timeout(Duration::from_secs(timeout_secs))
            .send()
            .await
            .map_err(|e| format!("MCP HTTP request failed: {e}"))?;
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            if !sid.trim().is_empty() {
                conn.session_id = Some(sid.trim().to_string());
            }
        }
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("MCP HTTP {status}: {}", &body[..body.len().min(300)]));
        }

        // Parse either plain JSON or SSE `data: {...}` lines
        let trimmed = body.trim();
        let parsed: Value = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid MCP JSON: {e}"))?
        } else {
            let mut found = None;
            for line in trimmed.lines() {
                if let Some(d) = line.trim().strip_prefix("data:") {
                    if let Ok(v) = serde_json::from_str::<Value>(d.trim()) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(id) || v.get("result").is_some() {
                            found = Some(v);
                        }
                    }
                }
            }
            found.ok_or_else(|| "MCP HTTP SSE returned no JSON-RPC response".to_string())?
        };
        if let Some(err) = parsed.get("error") {
            return Err(format!("MCP error: {err}"));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn connect_stdio(srv: &McpServerConfig) -> Result<McpStdioConn, String> {
        let mut cmd = Command::new(&srv.command);
        cmd.args(&srv.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &srv.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn MCP server '{}' failed: {e}", srv.id))?;
        let stdin = child.stdin.take().ok_or("MCP stdin missing")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("MCP stdout missing")?);

        let mut conn = McpStdioConn {
            _child: child,
            stdin,
            stdout,
            next_id: AtomicU64::new(1),
            tools: Vec::new(),
        };

        let _ = Self::rpc_call(
            &mut conn,
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "hq-agent", "version": env!("CARGO_PKG_VERSION") }
            }),
            10,
        )
        .await?;

        let _ = Self::rpc_notify(&mut conn, "notifications/initialized", json!({})).await;

        if let Ok(list_res) = Self::rpc_call(&mut conn, "tools/list", json!({}), 10).await {
            conn.tools = parse_mcp_tools(&srv.id, &list_res);
        }
        Ok(conn)
    }

    async fn rpc_notify(conn: &mut McpStdioConn, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let line = format!("{}\n", msg);
        conn.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        conn.stdin.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn rpc_call(
        conn: &mut McpStdioConn,
        method: &str,
        params: Value,
        timeout_secs: u64,
    ) -> Result<Value, String> {
        let id = conn.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let line = format!("{}\n", msg);
        conn.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("MCP write failed: {e}"))?;
        conn.stdin.flush().await.map_err(|e| e.to_string())?;

        let read_fut = async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = conn
                    .stdout
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| format!("MCP read failed: {e}"))?;
                if n == 0 {
                    return Err("MCP server closed stdout".to_string());
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                    if let Some(err) = val.get("error") {
                        return Err(format!("MCP error: {err}"));
                    }
                    return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        };

        timeout(Duration::from_secs(timeout_secs), read_fut)
            .await
            .map_err(|_| format!("MCP call '{method}' timed out"))?
    }

    pub async fn call_tool(
        &self,
        namespaced: &str,
        arguments: Value,
        http: &reqwest::Client,
    ) -> Result<String, String> {
        let rest = namespaced
            .strip_prefix("mcp__")
            .ok_or_else(|| "Not an MCP tool".to_string())?;
        let (safe_srv, tool_name) = rest
            .split_once("__")
            .ok_or_else(|| "Malformed MCP tool name".to_string())?;

        // Check stdio first (auto-evict dead pipe connections so next call reconnects cleanly)
        {
            let mut conns = self.stdio_conns.lock().await;
            if let Some(key) = conns.keys().find(|k| safe_srv_ident(k) == safe_srv).cloned() {
                let call_res = if let Some(conn) = conns.get_mut(&key) {
                    Some(
                        Self::rpc_call(
                            conn,
                            "tools/call",
                            json!({
                                "name": tool_name,
                                "arguments": arguments
                            }),
                            60,
                        )
                        .await,
                    )
                } else {
                    None
                };
                if let Some(res) = call_res {
                    match res {
                        Ok(val) => return Ok(format_mcp_call_result(&val)),
                        Err(e) => {
                            if e.contains("closed stdout") || e.contains("write failed") || e.contains("read failed") {
                                conns.remove(&key);
                            }
                            return Err(e);
                        }
                    }
                }
            }
        }

        // Check HTTP/SSE servers
        {
            let mut hconns = self.http_conns.lock().await;
            if let Some(key) = hconns.keys().find(|k| safe_srv_ident(k) == safe_srv).cloned() {
                if let Some(conn) = hconns.get_mut(&key) {
                    let res = Self::http_rpc_call(
                        conn,
                        http,
                        "tools/call",
                        json!({
                            "name": tool_name,
                            "arguments": arguments
                        }),
                        60,
                    )
                    .await?;
                    return Ok(format_mcp_call_result(&res));
                }
            }
        }

        Err(format!("MCP server '{safe_srv}' is not connected"))
    }
}
