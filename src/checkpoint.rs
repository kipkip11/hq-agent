use crate::config::state_dir;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MAX_CHECKPOINTS: usize = 50;
const MAX_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024; // 4 MB safety cap

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointMeta {
    pub id: String,
    pub original_path: String,
    pub reason: String,
    pub size_bytes: u64,
    pub created_at: String,
}

pub fn checkpoints_dir() -> PathBuf {
    state_dir().join("hq_checkpoints")
}

fn meta_path(id: &str) -> PathBuf {
    checkpoints_dir().join(format!("{id}.meta.json"))
}

fn data_path(id: &str) -> PathBuf {
    checkpoints_dir().join(format!("{id}.bak"))
}

fn load_all_checkpoints() -> Vec<CheckpointMeta> {
    let dir = checkpoints_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".meta.json") {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(meta) = serde_json::from_str::<CheckpointMeta>(&raw) {
                        list.push(meta);
                    }
                }
            }
        }
    }
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    list
}

fn prune_old_checkpoints() {
    let list = load_all_checkpoints();
    if list.len() <= MAX_CHECKPOINTS {
        return;
    }
    for old in &list[MAX_CHECKPOINTS..] {
        let _ = fs::remove_file(meta_path(&old.id));
        let _ = fs::remove_file(data_path(&old.id));
    }
}

/// Create a file checkpoint snapshot. Returns checkpoint ID on success.
pub fn create_checkpoint(path: &Path, reason: &str) -> Result<CheckpointMeta, String> {
    if !path.is_file() {
        return Err(format!("File does not exist: {}", path.display()));
    }
    let meta_fs = fs::metadata(path).map_err(|e| format!("Stat failed: {e}"))?;
    if meta_fs.len() > MAX_SNAPSHOT_BYTES {
        return Err(format!(
            "File '{}' exceeds 4 MB checkpoint cap ({} bytes).",
            path.display(),
            meta_fs.len()
        ));
    }
    let dir = checkpoints_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Create checkpoint dir failed: {e}"))?;

    let id = format!(
        "cp_{}_{}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        &Uuid::new_v4().simple().to_string()[..6]
    );
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let bytes = fs::read(path).map_err(|e| format!("Read file failed: {e}"))?;

    fs::write(data_path(&id), &bytes).map_err(|e| format!("Write checkpoint data failed: {e}"))?;
    let meta = CheckpointMeta {
        id: id.clone(),
        original_path: canonical.display().to_string(),
        reason: reason.trim().to_string(),
        size_bytes: bytes.len() as u64,
        created_at: Utc::now().to_rfc3339(),
    };
    let json_text = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    fs::write(meta_path(&id), json_text).map_err(|e| format!("Write checkpoint meta failed: {e}"))?;
    prune_old_checkpoints();
    Ok(meta)
}

/// Best-effort automatic snapshot before write_file/edit_file overwrites an existing file.
pub fn auto_snapshot_before_modify(path: &Path, reason: &str) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    create_checkpoint(path, reason).ok().map(|m| m.id)
}

/// Find the most recent checkpoint ID created for `path` (used by v7.0 Self-Heal Auto-Rollback).
pub fn latest_checkpoint_for_path(path: &Path) -> Option<String> {
    let canonical = fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();
    load_all_checkpoints()
        .into_iter()
        .find(|m| m.original_path == canonical)
        .map(|m| m.id)
}

pub fn restore_checkpoint(id: &str, target_override: Option<&Path>) -> Result<String, String> {
    let clean_id = id.trim();
    if clean_id.is_empty() || clean_id.contains("..") || clean_id.contains('/') || clean_id.contains('\\') {
        return Err("Invalid checkpoint id.".to_string());
    }
    let raw_meta = fs::read_to_string(meta_path(clean_id))
        .map_err(|_| format!("Checkpoint '{clean_id}' not found."))?;
    let meta: CheckpointMeta =
        serde_json::from_str(&raw_meta).map_err(|e| format!("Corrupt checkpoint metadata: {e}"))?;
    let bytes = fs::read(data_path(clean_id))
        .map_err(|_| format!("Checkpoint data file for '{clean_id}' is missing."))?;

    let dest = target_override
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&meta.original_path));
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Safety net: also snapshot current version before restoring!
    let _ = auto_snapshot_before_modify(&dest, &format!("pre-restore:{clean_id}"));
    fs::write(&dest, &bytes).map_err(|e| format!("Restore write failed: {e}"))?;
    Ok(format!(
        "Restored checkpoint '{}' ({} bytes) -> {}",
        meta.id,
        bytes.len(),
        dest.display()
    ))
}

pub fn exec_checkpoint_manager(args: &Value, cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "list" => {
            let filter_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let list: Vec<CheckpointMeta> = load_all_checkpoints()
                .into_iter()
                .filter(|m| {
                    filter_path.is_empty() || m.original_path.to_lowercase().contains(&filter_path)
                })
                .collect();
            if list.is_empty() {
                return Ok("No file checkpoints saved yet.".to_string());
            }
            let mut out = format!("Saved file checkpoints ({}):\n", list.len());
            for m in list.iter().take(30) {
                out.push_str(&format!(
                    "- {} | {} ({} B) | {} | {}\n",
                    m.id, m.original_path, m.size_bytes, m.reason, m.created_at
                ));
            }
            Ok(out)
        }
        "create" => {
            let raw_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for checkpoint create.")?;
            let p = if Path::new(raw_path).is_absolute() {
                PathBuf::from(raw_path)
            } else {
                PathBuf::from(cwd).join(raw_path)
            };
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("manual");
            let meta = create_checkpoint(&p, reason)?;
            Ok(format!(
                "Created checkpoint '{}' for {} ({} bytes).",
                meta.id, meta.original_path, meta.size_bytes
            ))
        }
        "restore" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'id' for checkpoint restore.")?;
            let override_path = args
                .get("target_path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|raw| {
                    if Path::new(raw).is_absolute() {
                        PathBuf::from(raw)
                    } else {
                        PathBuf::from(cwd).join(raw)
                    }
                });
            restore_checkpoint(id, override_path.as_deref())
        }
        "delete" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'id' for checkpoint delete.")?
                .trim();
            if id.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
                return Err("Invalid checkpoint id.".to_string());
            }
            let mp = meta_path(id);
            if !mp.is_file() {
                return Err(format!("Checkpoint '{id}' not found."));
            }
            let _ = fs::remove_file(mp);
            let _ = fs::remove_file(data_path(id));
            Ok(format!("Deleted checkpoint '{id}'."))
        }
        _ => Err(format!(
            "Unsupported checkpoint_manager action '{action}'. Use: list, create, restore, delete."
        )),
    }
}
