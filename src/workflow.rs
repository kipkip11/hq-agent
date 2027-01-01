//! Dynamic Workflow & RLM Orchestration Engine
//! (synthesized from Antigravity `run_workflow`, Prime Intellect `prime-agent` `rlm()`,
//! and DeepSeek Harness `dsh-workflow-ptc`):
//! - Runs a model-authored Python orchestration script with bidirectional JSON-lines RPC
//!   callbacks to the Rust host (`hq_agent`, `hq_rlm`, `hq_parallel`, `hq_pipeline`,
//!   `hq_phase`, `hq_log`, `hq_memory`).
//! - Hard safety budgets: `max_agents` (default 6, hard cap 8), `timeout_secs` (default 120s,
//!   hard cap 300s), `max_depth` guard preventing recursive storms, and `kill_on_drop(true)`.
//! - Adaptive rules overlay (`/refine`) helper keeping learned rules separate from base prompt.

use crate::browser::BrowserManager;
use crate::config::state_dir;
use crate::mcp::McpManager;
use crate::process_mgr::ProcessManager;
use crate::py_worker;
use crate::security;
use crate::storage::Storage;
use crate::subagent;
use crate::tools::truncate_chars;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

const DEFAULT_MAX_AGENTS: usize = 6;
const HARD_MAX_AGENTS: usize = 8;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const HARD_TIMEOUT_SECS: u64 = 300;

/// Adaptive rules overlay path (Prime Agent `/refine`: separated from immutable base system prompt).
pub fn adaptive_rules_path() -> PathBuf {
    state_dir().join("hq_adaptive_rules.md")
}

pub fn read_adaptive_rules() -> String {
    fs::read_to_string(adaptive_rules_path()).unwrap_or_default()
}

pub fn handle_refine_command(arg: &str) -> Result<String, String> {
    let trimmed = arg.trim();
    let path = adaptive_rules_path();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("show") || trimmed.eq_ignore_ascii_case("list") {
        let cur = read_adaptive_rules();
        if cur.trim().is_empty() {
            return Ok(format!(
                "Chưa có quy tắc thích ứng nào trong `{}`.\nDùng `/refine add <quy tắc>` hoặc `/refine clear`.",
                path.display()
            ));
        }
        return Ok(format!("**Adaptive Rules (`{}`)**\n\n{}", path.display(), cur.trim()));
    }
    if trimmed.eq_ignore_ascii_case("clear") || trimmed.eq_ignore_ascii_case("reset") {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok("Đã xóa toàn bộ quy tắc thích ứng `/refine` (base prompt giữ nguyên).".to_string());
    }
    let rule = trimmed
        .strip_prefix("add ")
        .or_else(|| trimmed.strip_prefix("Add "))
        .unwrap_or(trimmed)
        .trim();
    if rule.is_empty() {
        return Err("Thiếu nội dung quy tắc cho `/refine add <quy tắc>`.".to_string());
    }
    let safe_rule = security::redact_secrets(rule);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating state dir: {e}"))?;
    }
    let mut cur = read_adaptive_rules();
    if !cur.contains(&safe_rule) {
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push('\n');
        }
        cur.push_str(&format!("- {safe_rule}\n"));
        fs::write(&path, &cur).map_err(|e| format!("Failed writing adaptive rules: {e}"))?;
    }
    Ok(format!(
        "Đã lưu quy tắc thích ứng vào `{}` (base system prompt không bị thay đổi):\n- {safe_rule}",
        path.display()
    ))
}

const WORKFLOW_PRELUDE_PY: &str = r#"
import concurrent.futures, json, sys, threading

_rpc_lock = threading.Lock()
_req_seq = 0
_logs = []
_phase = "init"

def _rpc(op, payload):
    global _req_seq
    with _rpc_lock:
        _req_seq += 1
        rid = _req_seq
        sys.__stdout__.write(json.dumps({"__hq_rpc": True, "id": rid, "op": op, "payload": payload}) + "\n")
        sys.__stdout__.flush()
        line = sys.stdin.readline()
        if not line:
            raise RuntimeError("Host RPC channel closed")
        resp = json.loads(line)
        if not resp.get("ok"):
            raise RuntimeError(resp.get("error", "RPC error"))
        return resp.get("result")

def hq_phase(name):
    global _phase
    _phase = str(name)
    _logs.append(f"[PHASE] {_phase}")

def hq_log(*parts):
    _logs.append(f"[{_phase}] " + " ".join(str(p) for p in parts))

def hq_agent(prompt, role="implementer", isolate=False, max_turns=6, required_keys=None):
    return _rpc("agent", {
        "task": str(prompt),
        "role": str(role),
        "isolate": bool(isolate),
        "max_turns": int(max_turns),
        "required_keys": list(required_keys) if required_keys else [],
    })

def hq_rlm(prompt, role="researcher", max_turns=6):
    return hq_agent(prompt, role=role, max_turns=max_turns)

def hq_memory(query, limit=5):
    return _rpc("memory", {"query": str(query), "limit": int(limit)})

def hq_parallel(items, fn, max_workers=4):
    items = list(items)
    if not items:
        return []
    workers = max(1, min(int(max_workers), 6, len(items)))
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
        futs = [ex.submit(fn, it) for it in items]
        return [f.result() for f in futs]

def hq_pipeline(items, fn):
    return [fn(it) for it in items]

# Convenience aliases matching Antigravity run_workflow
phase = hq_phase
log = hq_log
agent = hq_agent
rlm = hq_rlm
parallel = hq_parallel
pipeline = hq_pipeline

try:
    _args = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {}
    args = _args
    _ns = {
        "__name__": "__main__",
        "args": args,
        "hq_phase": hq_phase, "phase": hq_phase,
        "hq_log": hq_log, "log": hq_log,
        "hq_agent": hq_agent, "agent": hq_agent,
        "hq_rlm": hq_rlm, "rlm": hq_rlm,
        "hq_memory": hq_memory,
        "hq_parallel": hq_parallel, "parallel": hq_parallel,
        "hq_pipeline": hq_pipeline, "pipeline": hq_pipeline,
    }
    _script = sys.argv[2]
    exec(compile(_script, "<hq-workflow>", "exec"), _ns, _ns)
    _ret = _ns.get("result")
    sys.__stdout__.write(json.dumps({"__hq_done": True, "ok": True, "result": _ret, "logs": _logs}) + "\n")
    sys.__stdout__.flush()
except Exception as _e:
    import traceback
    sys.__stdout__.write(json.dumps({"__hq_done": True, "ok": False, "error": traceback.format_exc(), "logs": _logs}) + "\n")
    sys.__stdout__.flush()
"#;

async fn handle_rpc_request<F, Fut>(
    op: &str,
    payload: &Value,
    agent_count: &Arc<AtomicUsize>,
    max_agents: usize,
    storage: &Storage,
    cwd: &str,
    run_child: &F,
) -> Result<Value, String>
where
    F: Fn(Value, String) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    match op {
        "memory" => {
            let q = payload.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = payload.get("limit").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 20) as usize;
            let eps = storage.search_episodes(q, Some(cwd), limit)?;
            let out: Vec<Value> = eps
                .into_iter()
                .map(|e| json!({"intent": e.user_intent, "outcome": e.outcome_summary, "files": e.files_touched}))
                .collect();
            Ok(Value::Array(out))
        }
        "agent" => {
            let prev = agent_count.fetch_add(1, Ordering::SeqCst);
            if prev >= max_agents {
                agent_count.fetch_sub(1, Ordering::SeqCst);
                return Err(format!("Workflow budget exceeded: max_agents={max_agents}"));
            }
            let text = run_child(payload.clone(), cwd.to_string()).await?;
            // Optional JSON schema key check when caller specifies required_keys
            if let Some(req_keys) = payload.get("required_keys").and_then(|v| v.as_array()) {
                if !req_keys.is_empty() {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                        for k in req_keys.iter().filter_map(|x| x.as_str()) {
                            if parsed.get(k).is_none() {
                                return Err(format!("Subagent output missing required JSON key '{k}'"));
                            }
                        }
                        return Ok(parsed);
                    }
                }
            }
            Ok(Value::String(text))
        }
        other => Err(format!("Unknown workflow RPC op: {other}")),
    }
}

async fn execute_workflow_script_with_runner<F, Fut>(
    script: &str,
    wf_args: &Value,
    cwd: &str,
    max_agents: usize,
    timeout_secs: u64,
    storage: &Storage,
    run_child: F,
) -> Result<String, String>
where
    F: Fn(Value, String) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let py = py_worker::find_python_binary()
        .ok_or("No Python interpreter found for run_workflow.")?;
    let args_json = serde_json::to_string(wf_args).unwrap_or_else(|_| "{}".to_string());
    let started = Instant::now();
    let agent_count = Arc::new(AtomicUsize::new(0));

    let mut child = Command::new(&py)
        .args(["-u", "-c", WORKFLOW_PRELUDE_PY, &args_json, script])
        .current_dir(cwd)
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed starting workflow python ({py}): {e}"))?;

    let mut stdin = child.stdin.take().ok_or("Workflow stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("Workflow stdout unavailable")?;
    let mut reader = BufReader::new(stdout);

    let drive = async {
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("Workflow exited without completion frame.".to_string());
            }
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if msg.get("__hq_done").and_then(|v| v.as_bool()) == Some(true) {
                let ok = msg.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let logs: Vec<String> = msg
                    .get("logs")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let elapsed_ms = started.elapsed().as_millis();
                let used = agent_count.load(Ordering::SeqCst);
                if ok {
                    let res = msg.get("result").cloned().unwrap_or(Value::Null);
                    return Ok(format!(
                        "Workflow completed ({used}/{max_agents} agents, {elapsed_ms}ms)\nLogs:\n{}\n\nResult:\n{}",
                        if logs.is_empty() { "(none)".to_string() } else { logs.join("\n") },
                        truncate_chars(&serde_json::to_string_pretty(&res).unwrap_or_default(), 8_000)
                    ));
                }
                let err = msg.get("error").and_then(|v| v.as_str()).unwrap_or("Workflow error");
                return Err(format!(
                    "Workflow failed ({used}/{max_agents} agents, {elapsed_ms}ms)\nLogs:\n{}\n\nError:\n{}",
                    logs.join("\n"),
                    truncate_chars(err, 2_000)
                ));
            }
            if msg.get("__hq_rpc").and_then(|v| v.as_bool()) == Some(true) {
                let op = msg.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let payload = msg.get("payload").cloned().unwrap_or(Value::Null);
                let reply = match handle_rpc_request(
                    op,
                    &payload,
                    &agent_count,
                    max_agents,
                    storage,
                    cwd,
                    &run_child,
                )
                .await
                {
                    Ok(res) => json!({"ok": true, "result": res}),
                    Err(e) => json!({"ok": false, "error": e}),
                };
                let encoded = format!("{}\n", serde_json::to_string(&reply).unwrap_or_default());
                stdin.write_all(encoded.as_bytes()).await.map_err(|e| e.to_string())?;
                stdin.flush().await.map_err(|e| e.to_string())?;
            }
        }
    };

    let out = timeout(Duration::from_secs(timeout_secs), drive)
        .await
        .map_err(|_| format!("Workflow timed out after {timeout_secs}s"))?;
    let _ = child.kill().await;
    out
}

/// Execute `run_workflow` tool against real HQ subagents.
pub async fn exec_run_workflow(
    args: &Value,
    default_cwd: &str,
    storage: &Storage,
    http: &reqwest::Client,
    mcp: &McpManager,
    procs: &ProcessManager,
    browser: &BrowserManager,
) -> Result<String, String> {
    let script = args
        .get("script")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Missing 'script' for run_workflow.")?;
    let wf_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
    let cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_cwd);
    let max_agents = args
        .get("max_agents")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, HARD_MAX_AGENTS as u64) as usize)
        .unwrap_or(DEFAULT_MAX_AGENTS);
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(10, HARD_TIMEOUT_SECS))
        .unwrap_or(DEFAULT_TIMEOUT_SECS);

    execute_workflow_script_with_runner(
        script,
        &wf_args,
        cwd,
        max_agents,
        timeout_secs,
        storage,
        |sub_args, sub_cwd| {
            let st_ref = storage;
            let http_c = http.clone();
            let mcp_r = mcp;
            let procs_r = procs;
            let browser_r = browser;
            async move {
                subagent::run_subagent_task(&sub_args, &sub_cwd, st_ref, &http_c, mcp_r, procs_r, browser_r).await
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workflow_runs_phases_parallel_rlm_and_respects_budget() {
        let tmp = std::env::temp_dir().join(format!("hq_wf_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let st = Storage::open(&tmp.join("hq.db")).expect("db");

        let script = r#"
phase("fanout")
items = args["targets"]
outs = parallel(items, lambda x: rlm(f"inspect {x}"))
log(f"got {len(outs)}")
phase("memory")
hits = hq_memory("test", limit=2)
result = {"outs": outs, "hits": len(hits)}
"#;
        let out = execute_workflow_script_with_runner(
            script,
            &json!({"targets": ["a.rs", "b.rs"]}),
            &tmp.display().to_string(),
            4,
            30,
            &st,
            |payload, _| async move {
                let t = payload.get("task").and_then(|v| v.as_str()).unwrap_or("");
                Ok(format!("DONE:{t}"))
            },
        )
        .await
        .expect("workflow ok");

        assert!(out.contains("2/4 agents"));
        assert!(out.contains("DONE:inspect a.rs"));
        assert!(out.contains("DONE:inspect b.rs"));
        assert!(out.contains("[PHASE] fanout"));

        // Budget violation fails loudly
        let over = execute_workflow_script_with_runner(
            r#"agent("1"); agent("2"); result = "bad""#,
            &json!({}),
            &tmp.display().to_string(),
            1,
            30,
            &st,
            |_, _| async { Ok("ok".to_string()) },
        )
        .await;
        assert!(over.is_err());
        assert!(over.unwrap_err().contains("max_agents=1"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
