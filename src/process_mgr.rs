use crate::tools::truncate_chars;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;
use uuid::Uuid;

struct ManagedProcess {
    id: String,
    command: String,
    cwd: String,
    child: Child,
    stdin: Option<ChildStdin>,
    logs: Arc<Mutex<VecDeque<String>>>,
}

pub struct ProcessManager {
    procs: Mutex<HashMap<String, ManagedProcess>>,
}

impl ProcessManager {
    pub fn new() -> Self {
        Self {
            procs: Mutex::new(HashMap::new()),
        }
    }

    pub async fn exec_tool(&self, args: &Value, default_cwd: &str) -> Result<String, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list")
            .trim()
            .to_lowercase();

        match action.as_str() {
            "start" => {
                let cmd_str = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'command' to start background process.")?;
                let eff_cwd = args
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(default_cwd));

                #[cfg(windows)]
                let mut cmd = {
                    const CREATE_NO_WINDOW: u32 = 0x08000000;
                    let mut c = Command::new("cmd.exe");
                    c.args(["/d", "/c", cmd_str]);
                    c.creation_flags(CREATE_NO_WINDOW);
                    c
                };
                #[cfg(not(windows))]
                let mut cmd = {
                    let mut c = Command::new("/bin/sh");
                    c.args(["-lc", cmd_str]);
                    c
                };

                cmd.current_dir(&eff_cwd)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("Failed starting background process: {e}"))?;
                let pid = child.id().unwrap_or(0);
                let stdin = child.stdin.take();
                let logs = Arc::new(Mutex::new(VecDeque::with_capacity(400)));

                if let Some(stdout) = child.stdout.take() {
                    let l = Arc::clone(&logs);
                    tokio::spawn(async move {
                        let mut reader = BufReader::new(stdout);
                        let mut line = String::new();
                        while let Ok(n) = reader.read_line(&mut line).await {
                            if n == 0 {
                                break;
                            }
                            let mut q = l.lock().await;
                            if q.len() >= 400 {
                                q.pop_front();
                            }
                            q.push_back(line.trim_end().to_string());
                            line.clear();
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let l = Arc::clone(&logs);
                    tokio::spawn(async move {
                        let mut reader = BufReader::new(stderr);
                        let mut line = String::new();
                        while let Ok(n) = reader.read_line(&mut line).await {
                            if n == 0 {
                                break;
                            }
                            let mut q = l.lock().await;
                            if q.len() >= 400 {
                                q.pop_front();
                            }
                            q.push_back(format!("[stderr] {}", line.trim_end()));
                            line.clear();
                        }
                    });
                }

                let id = format!("proc_{}", &Uuid::new_v4().simple().to_string()[..8]);
                self.procs.lock().await.insert(
                    id.clone(),
                    ManagedProcess {
                        id: id.clone(),
                        command: cmd_str.to_string(),
                        cwd: eff_cwd.display().to_string(),
                        child,
                        stdin,
                        logs,
                    },
                );
                Ok(format!(
                    "Started background process id='{id}' (pid={pid}) in '{}': {cmd_str}",
                    eff_cwd.display()
                ))
            }
            "list" => {
                let mut map = self.procs.lock().await;
                if map.is_empty() {
                    return Ok("No managed background processes.".to_string());
                }
                let mut out = String::new();
                for p in map.values_mut() {
                    let status = match p.child.try_wait() {
                        Ok(Some(st)) => format!("exited({})", st.code().unwrap_or(-1)),
                        Ok(None) => format!("running(pid={})", p.child.id().unwrap_or(0)),
                        Err(_) => "unknown".to_string(),
                    };
                    out.push_str(&format!(
                        "- {} [{}] cwd={} cmd={}\n",
                        p.id,
                        status,
                        p.cwd,
                        truncate_chars(&p.command, 80)
                    ));
                }
                Ok(out)
            }
            "logs" => {
                let id = args
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing process 'id'")?;
                let tail = args
                    .get("tail")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.clamp(5, 300) as usize)
                    .unwrap_or(80);
                let mut map = self.procs.lock().await;
                let Some(p) = map.get_mut(id) else {
                    return Err(format!("Process '{id}' not found."));
                };
                let status = match p.child.try_wait() {
                    Ok(Some(st)) => format!("exited({})", st.code().unwrap_or(-1)),
                    Ok(None) => "running".to_string(),
                    Err(_) => "unknown".to_string(),
                };
                let q = p.logs.lock().await;
                let start = q.len().saturating_sub(tail);
                let lines: Vec<String> = q.iter().skip(start).cloned().collect();
                let joined = crate::security::redact_secrets(&lines.join("\n"));
                let awaiting_hint = if status == "running" && detect_awaiting_input(&joined) {
                    "\n\n[AWAITING_INPUT] Process output looks like an interactive prompt (password / [y/N] / pager / confirmation). Use process_manage(action='send_input', id=..., input='...') or stop it."
                } else {
                    ""
                };
                Ok(format!(
                    "Process {id} [{status}] (last {} lines):\n{}{awaiting_hint}",
                    lines.len(),
                    joined
                ))
            }
            "send_input" => {
                let id = args
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing process 'id'")?;
                let input = args
                    .get("input")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'input'")?;
                let mut map = self.procs.lock().await;
                let Some(p) = map.get_mut(id) else {
                    return Err(format!("Process '{id}' not found."));
                };
                let Some(stdin) = p.stdin.as_mut() else {
                    return Err(format!("Process '{id}' stdin is closed."));
                };
                stdin
                    .write_all(input.as_bytes())
                    .await
                    .map_err(|e| format!("Failed writing stdin: {e}"))?;
                let _ = stdin.flush().await;
                Ok(format!("Sent {} byte(s) to process '{id}'.", input.len()))
            }
            "stop" | "kill" => {
                let id = args
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing process 'id'")?;
                let mut map = self.procs.lock().await;
                let Some(mut p) = map.remove(id) else {
                    return Err(format!("Process '{id}' not found."));
                };
                let _ = p.child.kill().await;
                Ok(format!("Stopped and removed process '{id}'."))
            }
            _ => Err(format!(
                "Unsupported process_manage action '{action}'. Use: start, list, logs, send_input, stop."
            )),
        }
    }
}

/// Detects common interactive prompts / pagers in background process output
/// (inspired by Hermes `pty_query_responder` & `process_registry_awaiting`).
pub fn detect_awaiting_input(output: &str) -> bool {
    let char_count = output.chars().count();
    let skip = char_count.saturating_sub(400);
    let tail: String = output.chars().skip(skip).collect::<String>().to_lowercase();
    const PATTERNS: &[&str] = &[
        "[y/n]",
        "(y/n)",
        "(yes/no",
        "yes/no)",
        "password:",
        "passphrase",
        "--more--",
        "press enter",
        "press any key",
        "continue?",
        "[sudo] password",
        "enter your",
        "are you sure",
    ];
    PATTERNS.iter().any(|p| tail.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_interactive_prompts_in_logs() {
        assert!(detect_awaiting_input("Are you sure you want to continue connecting (yes/no/[fingerprint])?"));
        assert!(detect_awaiting_input("[sudo] password for admin:"));
        assert!(detect_awaiting_input("Proceed? [y/N] "));
        assert!(detect_awaiting_input(" --More-- "));
        assert!(!detect_awaiting_input("Compiled 42 files in 1.2s\nBuild succeeded."));
        // Ensure multi-byte Vietnamese strings longer than 400 bytes never panic
        let vi = format!("{} Proceed? [y/N]", "Đang xử lý dữ liệu tiếng Việt có dấu. ".repeat(20));
        assert!(detect_awaiting_input(&vi));
    }
}
