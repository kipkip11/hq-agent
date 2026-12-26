//! On-Demand Persistent Python Kernel (P0 v6.2):
//! - Keeps Python globals/locals, DataFrames, imports, and open SSH/HTTP clients alive across turns
//!   when callers pass `session_id` to `python_exec`.
//! - Uses stdlib-only JSON-lines worker over stdin/stdout (0 external deps, macOS/Windows/Ubuntu).
//! - Auto-reaps idle kernels after 10 minutes and caps concurrent kernels at 3 -> 0 MB idle RAM.

use crate::config::state_dir;
use crate::py_worker;
use crate::tools::truncate_chars;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

const MAX_KERNELS: usize = 3;
const IDLE_TTL: Duration = Duration::from_secs(600);

const KERNEL_BOOTSTRAP_PY: &str = r#"
import contextlib, io, json, os, sys, traceback

_ns = {"__name__": "__main__"}
sys.stdout.flush()

for _line in sys.stdin:
    _line = _line.strip()
    if not _line:
        continue
    try:
        _req = json.loads(_line)
    except Exception as _e:
        sys.__stdout__.write(json.dumps({"ok": False, "stdout": "", "stderr": f"bad request: {_e}"}) + "\n")
        sys.__stdout__.flush()
        continue

    if _req.get("cmd") == "reset":
        _ns = {"__name__": "__main__"}
        sys.__stdout__.write(json.dumps({"ok": True, "stdout": "[kernel reset]", "stderr": ""}) + "\n")
        sys.__stdout__.flush()
        continue

    _cwd = _req.get("cwd")
    if _cwd and os.path.isdir(_cwd):
        try:
            os.chdir(_cwd)
        except Exception:
            pass

    _code = _req.get("code", "")
    _out = io.StringIO()
    _err = io.StringIO()
    _ok = True
    try:
        with contextlib.redirect_stdout(_out), contextlib.redirect_stderr(_err):
            exec(compile(_code, "<hq-kernel>", "exec"), _ns, _ns)
    except Exception:
        _ok = False
        _err.write(traceback.format_exc())

    sys.__stdout__.write(json.dumps({"ok": _ok, "stdout": _out.getvalue(), "stderr": _err.getvalue()}) + "\n")
    sys.__stdout__.flush()
"#;

struct KernelSession {
    py_bin: String,
    cwd: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    last_used: Instant,
    exec_count: u64,
}

impl KernelSession {
    async fn spawn(cwd: &str) -> Result<Self, String> {
        let py = py_worker::find_python_binary()
            .ok_or("No Python interpreter found for persistent kernel.")?;
        let mut cmd = Command::new(&py);
        cmd.args(["-u", "-c", KERNEL_BOOTSTRAP_PY])
            .current_dir(cwd)
            .env("PYTHONUNBUFFERED", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("HQ_WORKSPACE_CWD", cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let extras_dir = state_dir().join("hq_py_extras");
        if extras_dir.is_dir() {
            let sep = if cfg!(windows) { ";" } else { ":" };
            let existing = std::env::var("PYTHONPATH").unwrap_or_default();
            let combined = if existing.is_empty() {
                extras_dir.display().to_string()
            } else {
                format!("{}{sep}{existing}", extras_dir.display())
            };
            cmd.env("PYTHONPATH", combined);
        }

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed starting Python kernel '{py}': {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or("Failed opening kernel stdin pipe.")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Failed opening kernel stdout pipe.")?;

        Ok(Self {
            py_bin: py,
            cwd: cwd.to_string(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            last_used: Instant::now(),
            exec_count: 0,
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn kill_quietly(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }

    async fn send_json(&mut self, payload: &Value, limit: Duration) -> Result<Value, String> {
        let mut line = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        line.push('\n');
        timeout(limit, async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("Kernel stdin write failed: {e}"))?;
            self.stdin
                .flush()
                .await
                .map_err(|e| format!("Kernel stdin flush failed: {e}"))?;
            let mut resp_line = String::new();
            let n = self
                .stdout
                .read_line(&mut resp_line)
                .await
                .map_err(|e| format!("Kernel stdout read failed: {e}"))?;
            if n == 0 {
                return Err("Python kernel exited unexpectedly.".to_string());
            }
            serde_json::from_str::<Value>(resp_line.trim())
                .map_err(|e| format!("Malformed kernel response: {e}"))
        })
        .await
        .map_err(|_| format!("Python kernel execution timed out after {}s", limit.as_secs()))?
    }
}

pub struct KernelManager {
    sessions: Mutex<HashMap<String, KernelSession>>,
}

impl KernelManager {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    async fn reap_stale(map: &mut HashMap<String, KernelSession>) {
        let mut stale_keys: Vec<String> = Vec::new();
        for (k, s) in map.iter_mut() {
            if s.last_used.elapsed() >= IDLE_TTL || !s.is_alive() {
                stale_keys.push(k.clone());
            }
        }
        for k in stale_keys {
            if let Some(mut s) = map.remove(&k) {
                s.kill_quietly().await;
            }
        }
    }

    pub async fn exec_stateful(
        &self,
        session_id: &str,
        code: &str,
        cwd: &str,
        timeout_secs: u64,
    ) -> Result<String, String> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err("'session_id' must not be empty.".to_string());
        }
        let mut map = self.sessions.lock().await;
        Self::reap_stale(&mut map).await;

        if !map.contains_key(sid) {
            if map.len() >= MAX_KERNELS {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, s)| s.last_used)
                    .map(|(k, _)| k.clone())
                {
                    if let Some(mut old) = map.remove(&oldest_key) {
                        old.kill_quietly().await;
                    }
                }
            }
            let sess = KernelSession::spawn(cwd).await?;
            map.insert(sid.to_string(), sess);
        }

        let sess = map.get_mut(sid).ok_or("Kernel session missing")?;
        let req = json!({
            "cmd": "exec",
            "code": code,
            "cwd": cwd,
        });
        let limit = Duration::from_secs(timeout_secs.clamp(5, 300));
        let res = sess.send_json(&req, limit).await;
        match res {
            Ok(val) => {
                sess.last_used = Instant::now();
                sess.cwd = cwd.to_string();
                sess.exec_count += 1;
                let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let stdout = val.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
                let stderr = val.get("stderr").and_then(|v| v.as_str()).unwrap_or("");
                let mut report = format!(
                    "Python Kernel [{sid} | cell #{} | {}] status: {}\n",
                    sess.exec_count,
                    sess.py_bin,
                    if ok { "OK" } else { "ERROR" }
                );
                if !stdout.trim().is_empty() {
                    report.push_str("--- STDOUT ---\n");
                    report.push_str(stdout);
                    if !stdout.ends_with('\n') {
                        report.push('\n');
                    }
                }
                if !stderr.trim().is_empty() {
                    report.push_str("--- STDERR ---\n");
                    report.push_str(stderr);
                    if !stderr.ends_with('\n') {
                        report.push('\n');
                    }
                }
                Ok(truncate_chars(&report, 20_000))
            }
            Err(e) => {
                // Kill broken/timed-out kernel so next call starts cleanly
                if let Some(mut dead) = map.remove(sid) {
                    dead.kill_quietly().await;
                }
                Err(format!("Kernel [{sid}] terminated: {e}"))
            }
        }
    }

    pub async fn reset_session(&self, session_id: &str) -> Result<String, String> {
        let sid = session_id.trim();
        let mut map = self.sessions.lock().await;
        if let Some(mut sess) = map.remove(sid) {
            sess.kill_quietly().await;
            Ok(format!("Reset and closed Python kernel session '{sid}'."))
        } else {
            Ok(format!("No active Python kernel session '{sid}' found."))
        }
    }

    pub async fn list_sessions(&self) -> String {
        let mut map = self.sessions.lock().await;
        Self::reap_stale(&mut map).await;
        if map.is_empty() {
            return "No active Python kernel sessions (0 MB RAM overhead).".to_string();
        }
        let mut out = format!("Active Python kernel sessions ({}/{}):\n", map.len(), MAX_KERNELS);
        for (sid, s) in map.iter() {
            out.push_str(&format!(
                "- {sid} (cells={}, idle={}s, cwd={})\n",
                s.exec_count,
                s.last_used.elapsed().as_secs(),
                s.cwd
            ));
        }
        out
    }
}

pub fn global_kernel_manager() -> &'static KernelManager {
    static KM: OnceLock<KernelManager> = OnceLock::new();
    KM.get_or_init(KernelManager::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persistent_kernel_preserves_state_and_resets() {
        if py_worker::find_python_binary().is_none() {
            return;
        }
        let km = KernelManager::new();
        let cwd = std::env::temp_dir().display().to_string();
        let r1 = km
            .exec_stateful("unit_test_s1", "x = 40\ny = 2", &cwd, 15)
            .await
            .expect("cell 1");
        assert!(r1.contains("status: OK"));

        let r2 = km
            .exec_stateful("unit_test_s1", "print(x + y)", &cwd, 15)
            .await
            .expect("cell 2");
        assert!(r2.contains("42"), "got: {r2}");

        let list = km.list_sessions().await;
        assert!(list.contains("unit_test_s1"));

        let reset = km.reset_session("unit_test_s1").await.expect("reset");
        assert!(reset.contains("Reset and closed"));
        assert!(km.list_sessions().await.contains("0 MB RAM"));
    }
}
