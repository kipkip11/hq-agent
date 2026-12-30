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

/// List active `hq-sub/*` temporary worktrees in the given Git repository.
pub fn list_hq_worktrees(cwd: &Path) -> Result<String, String> {
    let root_str = git_stdout(cwd, &["rev-parse", "--show-toplevel"])?;
    let repo_root = PathBuf::from(root_str);
    let raw = git_stdout(&repo_root, &["worktree", "list", "--porcelain"])?;
    let mut active = Vec::new();
    let mut cur_path = String::new();
    for line in raw.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = p.trim().to_string();
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if b.starts_with("hq-sub/") {
                active.push(format!("- `{b}` -> `{cur_path}`"));
            }
        }
    }
    if active.is_empty() {
        Ok("Không có temporary worktree `hq-sub/*` nào đang mở.".to_string())
    } else {
        Ok(format!("Active HQ Swarm worktrees:\n{}", active.join("\n")))
    }
}

/// Commit any uncommitted edits inside an isolated `hq-sub/*` worktree, merge it cleanly
/// back into the main repository branch, and remove the temporary worktree + branch.
pub fn merge_and_cleanup_branch(cwd: &Path, branch: &str) -> Result<String, String> {
    let clean_branch = branch.trim();
    if !clean_branch.starts_with("hq-sub/")
        || clean_branch.contains("..")
        || clean_branch.contains(' ')
    {
        return Err(format!(
            "Refusing to merge non-swarm branch '{clean_branch}'. Only `hq-sub/*` branches are eligible."
        ));
    }
    let root_str = git_stdout(cwd, &["rev-parse", "--show-toplevel"])?;
    let repo_root = PathBuf::from(root_str);

    // Find the worktree path bound to `clean_branch`
    let raw = git_stdout(&repo_root, &["worktree", "list", "--porcelain"])?;
    let mut wt_path: Option<PathBuf> = None;
    let mut cur_path = String::new();
    for line in raw.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = p.trim().to_string();
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if b.trim() == clean_branch && !cur_path.is_empty() {
                wt_path = Some(PathBuf::from(&cur_path));
            }
        }
    }

    if let Some(ref wp) = wt_path {
        let wt_status = git_stdout(wp, &["status", "-s"]).unwrap_or_default();
        if !wt_status.trim().is_empty() {
            git_stdout(wp, &["add", "-A"])?;
            git_stdout(wp, &["commit", "-m", &format!("hq-swarm: {clean_branch}")])?;
        }
    }

    let merge_out = git_stdout(&repo_root, &["merge", "--no-ff", clean_branch, "-m", &format!("Merge {clean_branch}")])?;

    if let Some(ref wp) = wt_path {
        let _ = git_stdout(&repo_root, &["worktree", "remove", "--force", &wp.display().to_string()]);
    }
    let _ = git_stdout(&repo_root, &["branch", "-d", clean_branch]);
    Ok(format!(
        "Merged `{clean_branch}` cleanly into `{}` and cleaned up temporary worktree.\n{merge_out}",
        repo_root.display()
    ))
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

        // Dirty worktree preserves changes without touching main repo, and merges cleanly when requested
        let wt2 = create_isolated_worktree(&repo, "implementer").expect("wt2");
        fs::write(wt2.worktree_path.join("a.txt"), "modified\n").unwrap();
        let s2 = summarize_and_maybe_cleanup(&wt2);
        assert!(s2.contains("Changes preserved safely"));
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap().replace("\r\n", "\n"),
            "hello\n"
        );

        let merged = merge_and_cleanup_branch(&repo, &wt2.branch).expect("merge_and_cleanup_branch");
        assert!(merged.contains("Merged"));
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap().replace("\r\n", "\n"),
            "modified\n"
        );
        assert!(!wt2.worktree_path.exists());

        std::env::remove_var("AGENT_COMMAND_STATE_DIR");
        let _ = fs::remove_dir_all(&tmp);
    }
}
