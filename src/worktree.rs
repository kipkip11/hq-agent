//! Git Worktree Isolation for Parallel Subagents (P0 v6.2):
//! - Prevents file-edit collisions when multiple subagents run concurrently on the same repo.
//! - Creates a temporary branch + worktree under `<state_dir>/worktrees/<id>`.
//! - Leaves the user's main working tree untouched; returns `status` & `diff --stat` in the report.

use crate::config::state_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

pub struct WorktreeHandle {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("Failed running git {:?}: {e}", args))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {:?} failed: {}", args, err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Create an isolated git worktree for a subagent task.
/// Returns `Err` cleanly if `cwd` is not inside a git repo or `git` is unavailable.
pub fn create_isolated_worktree(cwd: &Path, role: &str) -> Result<WorktreeHandle, String> {
    let root_str = git_stdout(cwd, &["rev-parse", "--show-toplevel"])?;
    let repo_root = PathBuf::from(root_str);
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let safe_role: String = role
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(16)
        .collect();
    let label = if safe_role.is_empty() {
        short_id.to_string()
    } else {
        format!("{safe_role}-{short_id}")
    };
    let branch = format!("hq-sub/{label}");
    let base_dir = state_dir().join("worktrees");
    fs::create_dir_all(&base_dir)
        .map_err(|e| format!("Failed creating worktrees dir: {e}"))?;
    let worktree_path = base_dir.join(&label);

    git_stdout(
        &repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &worktree_path.display().to_string(),
            "HEAD",
        ],
    )?;

    Ok(WorktreeHandle {
        repo_root,
        worktree_path,
        branch,
    })
}

/// Summarize changes inside the isolated worktree. If no files were modified, removes the
/// temporary worktree & branch automatically to keep disk clean.
pub fn summarize_and_maybe_cleanup(handle: &WorktreeHandle) -> String {
    let status = git_stdout(&handle.worktree_path, &["status", "-s"]).unwrap_or_default();
    let diff_stat = git_stdout(&handle.worktree_path, &["diff", "--stat"]).unwrap_or_default();

    if status.trim().is_empty() {
        let _ = git_stdout(
            &handle.repo_root,
            &[
                "worktree",
                "remove",
                "--force",
                &handle.worktree_path.display().to_string(),
            ],
        );
        let _ = git_stdout(&handle.repo_root, &["branch", "-D", &handle.branch]);
        return format!(
            "\n[Worktree Isolation] No files modified — auto-cleaned branch `{}`.",
            handle.branch
        );
    }

    let mut out = format!(
        "\n[Worktree Isolation] Changes preserved safely on branch `{}`\n- Path: `{}`\n- Status:\n{}\n",
        handle.branch,
        handle.worktree_path.display(),
        status
    );
    if !diff_stat.trim().is_empty() {
        out.push_str(&format!("- Diff stat:\n{diff_stat}\n"));
    }
    out.push_str(&format!(
        "- Inspect/merge: `git -C {} diff {}` or `git merge {}`",
        handle.repo_root.display(),
        handle.branch,
        handle.branch
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_isolates_and_cleans_worktree() {
        let tmp = std::env::temp_dir().join(format!("hq_wt_test_{}", Uuid::new_v4().simple()));
        let repo = tmp.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let st = tmp.join("state");
        fs::create_dir_all(&st).unwrap();
        std::env::set_var("AGENT_COMMAND_STATE_DIR", &st);

        if Command::new("git").arg("--version").output().is_err() {
            std::env::remove_var("AGENT_COMMAND_STATE_DIR");
            let _ = fs::remove_dir_all(&tmp);
            return;
        }
        let _ = git_stdout(&repo, &["init"]);
        let _ = git_stdout(&repo, &["config", "user.email", "test@local"]);
        let _ = git_stdout(&repo, &["config", "user.name", "Test"]);
        fs::write(repo.join("a.txt"), "hello\n").unwrap();
        let _ = git_stdout(&repo, &["add", "a.txt"]);
        let _ = git_stdout(&repo, &["commit", "-m", "init"]);

        // Clean worktree auto-cleans
        let wt1 = create_isolated_worktree(&repo, "reviewer").expect("wt1");
        assert!(wt1.worktree_path.is_dir());
        let s1 = summarize_and_maybe_cleanup(&wt1);
        assert!(s1.contains("auto-cleaned"));
        assert!(!wt1.worktree_path.exists());

        // Dirty worktree preserves changes without touching main repo
        let wt2 = create_isolated_worktree(&repo, "implementer").expect("wt2");
        fs::write(wt2.worktree_path.join("a.txt"), "modified\n").unwrap();
        let s2 = summarize_and_maybe_cleanup(&wt2);
        assert!(s2.contains("Changes preserved safely"));
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "hello\n");

        // Cleanup test artifacts
        let _ = git_stdout(
            &wt2.repo_root,
            &["worktree", "remove", "--force", &wt2.worktree_path.display().to_string()],
        );
        let _ = git_stdout(&wt2.repo_root, &["branch", "-D", &wt2.branch]);
        std::env::remove_var("AGENT_COMMAND_STATE_DIR");
        let _ = fs::remove_dir_all(&tmp);
    }
}
