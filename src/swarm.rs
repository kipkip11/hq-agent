//! HQ Agent v7.0 Parallel Subagent Swarm Engine (Chặng 1):
//! - Runs 2..=6 specialist subagents concurrently via `futures_util::future::join_all`.
//! - Automatically isolates mutating workers (`implementer`/`dev`/`debugger`) inside dedicated
//!   temporary Git worktrees when running in parallel inside a Git repo so file edits never collide.
//! - Supports safe worktree branch merge & cleanup (`action='merge'`) after QC passes.

use crate::browser::BrowserManager;
use crate::mcp::McpManager;
use crate::process_mgr::ProcessManager;
use crate::storage::Storage;
use crate::subagent;
use crate::tools::truncate_chars;
use crate::worktree;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;

const MAX_SWARM_WORKERS: usize = 6;

fn is_mutating_role(role: &str) -> bool {
    matches!(
        role.trim().trim_start_matches('@').to_lowercase().as_str(),
        "implementer" | "dev" | "debugger" | "worker" | ""
    )
}

fn is_git_repo(cwd: &str) -> bool {
    std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Execute `delegate_swarm` tool:
/// - `action='run'` (default): fan out `workers: [{id?, role, task, context?, model?, max_turns?, isolate?}]` in parallel.
/// - `action='merge'`: merge a completed isolated `hq-sub/*` branch cleanly back into the main workspace & clean up.
/// - `action='list_worktrees'`: list active `hq-sub/*` temporary worktrees.
pub async fn exec_delegate_swarm(
    args: &Value,
    default_cwd: &str,
    storage: &Storage,
    http: &reqwest::Client,
    mcp: &McpManager,
    procs: &ProcessManager,
    browser: &BrowserManager,
) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("run")
        .trim()
        .to_lowercase();

    let cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_cwd);

    if action == "merge" {
        let branch = args
            .get("branch")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Missing 'branch' (e.g. 'hq-sub/implementer-a1b2c3d4') for delegate_swarm(action='merge').")?;
        return worktree::merge_and_cleanup_branch(Path::new(cwd), branch);
    }

    if action == "list_worktrees" {
        return worktree::list_hq_worktrees(Path::new(cwd));
    }

    let raw_workers = args
        .get("workers")
        .and_then(|v| v.as_array())
        .ok_or("Missing 'workers' array for delegate_swarm (expected 1..6 worker specs).")?;

    if raw_workers.is_empty() {
        return Err("'workers' array cannot be empty.".to_string());
    }
    if raw_workers.len() > MAX_SWARM_WORKERS {
        return Err(format!(
            "Swarm capped at {MAX_SWARM_WORKERS} concurrent workers (received {}). Split into staged waves.",
            raw_workers.len()
        ));
    }

    let shared_context = args
        .get("shared_context")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let default_max_turns = args
        .get("max_turns")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 15))
        .unwrap_or(8);

    let git_available = is_git_repo(cwd);
    let mutating_count = raw_workers
        .iter()
        .filter(|w| {
            let role = w.get("role").and_then(|v| v.as_str()).unwrap_or("implementer");
            is_mutating_role(role)
        })
        .count();
    let auto_isolate_mutators = git_available && mutating_count >= 2;

    let started = Instant::now();
    let mut prepared: Vec<(String, String, Value)> = Vec::with_capacity(raw_workers.len());
    for (idx, w) in raw_workers.iter().enumerate() {
        let task = w
            .get("task")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Worker #{} is missing required 'task'.", idx + 1))?;
        let role = w
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("researcher")
            .trim()
            .to_lowercase();
        let wid = w
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{role}-{}", idx + 1));

        let local_ctx = w.get("context").and_then(|v| v.as_str()).unwrap_or("").trim();
        let combined_ctx = match (shared_context.is_empty(), local_ctx.is_empty()) {
            (true, true) => String::new(),
            (false, true) => shared_context.to_string(),
            (true, false) => local_ctx.to_string(),
            (false, false) => format!("{shared_context}\n\n{local_ctx}"),
        };

        let explicit_isolate = w.get("isolate").and_then(|v| v.as_bool());
        let should_isolate = explicit_isolate.unwrap_or_else(|| auto_isolate_mutators && is_mutating_role(&role));

        let mut payload = json!({
            "task": task,
            "role": role,
            "cwd": w.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or(cwd),
            "max_turns": w.get("max_turns").and_then(|v| v.as_u64()).map(|n| n.clamp(1, 15)).unwrap_or(default_max_turns),
            "isolate": should_isolate,
        });
        if !combined_ctx.is_empty() {
            payload["context"] = json!(combined_ctx);
        }
        if let Some(m) = w.get("model").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
            payload["model"] = json!(m.trim());
        }
        prepared.push((wid, role, payload));
    }

    // Fan-out: execute all specialist subagents concurrently!
    let futs = prepared.iter().map(|(wid, role, payload)| {
        let wid = wid.clone();
        let role = role.clone();
        let payload = payload.clone();
        async move {
            let t0 = Instant::now();
            let res = subagent::run_subagent_task(
                &payload,
                cwd,
                storage,
                http,
                mcp,
                procs,
                browser,
            )
            .await;
            (wid, role, t0.elapsed().as_millis(), res)
        }
    });

    let results = join_all(futs).await;
    let total_ms = started.elapsed().as_millis();
    let ok_count = results.iter().filter(|(_, _, _, r)| r.is_ok()).count();

    let mut report = format!(
        "=== HQ Swarm Synthesis ({ok_count}/{} PASS · wall-clock {total_ms} ms) ===\n",
        results.len()
    );
    if auto_isolate_mutators {
        report.push_str(
            "Note: Parallel mutating workers ran in isolated git worktrees. Use `delegate_swarm(action='merge', branch='hq-sub/...')` to merge verified changes.\n",
        );
    }
    for (wid, role, ms, res) in results {
        match res {
            Ok(out) => {
                let stall_flag = if out.trim().is_empty() {
                    " [Swarm Monitor: EMPTY_OUTPUT]"
                } else if ms >= 90_000 {
                    " [Swarm Monitor: SLOW_WORKER]"
                } else {
                    ""
                };
                report.push_str(&format!(
                    "\n--- [PASS] Worker `{wid}` (role={role}, {ms} ms){stall_flag} ---\n{}\n",
                    truncate_chars(&out, 4_500)
                ));
            }
            Err(err) => {
                report.push_str(&format!(
                    "\n--- [FAIL] Worker `{wid}` (role={role}, {ms} ms) [Swarm Monitor: NEEDS_RETRY_OR_REROUTE] ---\nError: {err}\n"
                ));
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutating_role_detection_is_accurate() {
        assert!(is_mutating_role("implementer"));
        assert!(is_mutating_role("@dev"));
        assert!(is_mutating_role("debugger"));
        assert!(!is_mutating_role("architect"));
        assert!(!is_mutating_role("reviewer"));
        assert!(!is_mutating_role("researcher"));
        assert!(!is_mutating_role("qc"));
    }
}
