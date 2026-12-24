use crate::config::McpServerConfig;
use crate::providers::LlmToolDef;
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

pub struct McpManager {
    conns: Mutex<HashMap<String, McpStdioConn>>,
    configs: Mutex<HashMap<String, McpServerConfig>>,
}

impl McpManager {
    pub fn new() -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            configs: Mutex::new(HashMap::new()),
        }
    }

    pub async fn sync_servers(&self, servers: &[McpServerConfig]) -> Vec<LlmToolDef> {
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
        let mut conns = self.conns.lock().await;

        // Drop removed/disabled servers
        conns.retain(|id, _| active_list.iter().any(|s| &s.id == id));

        for srv in active_list {
            if srv.transport.eq_ignore_ascii_case("stdio") && !srv.command.trim().is_empty() {
                if !conns.contains_key(&srv.id) {
                    if let Ok(conn) = Self::connect_stdio(&srv).await {
                        conns.insert(srv.id.clone(), conn);
                    }
                }
                if let Some(conn) = conns.get(&srv.id) {
                    all_tools.extend(conn.tools.clone());
                }
            }
        }
        all_tools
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
                    let safe_id = srv
                        .id
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                        .collect::<String>();
                    conn.tools.push(LlmToolDef {
                        name: format!("mcp__{safe_id}__{name}"),
                        description: format!("[MCP:{}] {desc}", srv.id),
                        parameters: schema,
                    });
                }
            }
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

    pub async fn call_tool(&self, namespaced: &str, arguments: Value) -> Result<String, String> {
        let rest = namespaced
            .strip_prefix("mcp__")
            .ok_or_else(|| "Not an MCP tool".to_string())?;
        let (safe_srv, tool_name) = rest
            .split_once("__")
            .ok_or_else(|| "Malformed MCP tool name".to_string())?;

        let mut conns = self.conns.lock().await;
        let matched_key = conns
            .keys()
            .find(|k| {
                k.chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect::<String>()
                    == safe_srv
            })
            .cloned()
            .ok_or_else(|| format!("MCP server '{safe_srv}' is not connected"))?;

        let conn = conns
            .get_mut(&matched_key)
            .ok_or_else(|| "MCP server missing".to_string())?;

        let res = Self::rpc_call(
            conn,
            "tools/call",
            json!({
                "name": tool_name,
                "arguments": arguments
            }),
            60,
        )
        .await?;

        if let Some(content) = res.get("content").and_then(|v| v.as_array()) {
            let mut texts = Vec::new();
            for item in content {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    texts.push(t.to_string());
                } else {
                    texts.push(item.to_string());
                }
            }
            return Ok(texts.join("\n"));
        }
        Ok(res.to_string())
    }
}
