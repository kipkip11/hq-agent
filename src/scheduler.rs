use crate::storage::Storage;
use crate::tools::truncate_chars;
use chrono::{Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

pub fn exec_schedule_task(args: &Value, default_cwd: &str, storage: &Storage) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "list" => {
            let jobs = storage.list_schedules()?;
            if jobs.is_empty() {
                return Ok("No scheduled tasks configured yet. Use action='create' to add a recurring or one-shot task.".to_string());
            }
            let mut out = format!("Scheduled tasks ({}):\n", jobs.len());
            for j in jobs {
                out.push_str(&format!(
                    "- {} [{}] '{}' every {}s | next={} | last={} ({})\n  prompt: {}\n",
                    j.id,
                    if j.enabled { "ENABLED" } else { "PAUSED" },
                    j.name,
                    j.interval_secs,
                    j.next_run_at,
                    if j.last_run_at.is_empty() { "never" } else { &j.last_run_at },
                    if j.last_status.is_empty() { "pending" } else { &j.last_status },
                    truncate_chars(&j.prompt, 100)
                ));
            }
            Ok(out)
        }
        "create" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Scheduled HQ Task")
                .trim();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'prompt' for scheduled task.")?
                .trim();
            let interval_secs = args
                .get("interval_secs")
                .and_then(|v| v.as_i64())
                .unwrap_or(3600)
                .clamp(60, 86400 * 30);
            let one_shot = args
                .get("one_shot")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let cwd = args
                .get("cwd")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_cwd);

            let id = format!("job_{}", &Uuid::new_v4().simple().to_string()[..8]);
            let next_run = (Utc::now() + Duration::seconds(interval_secs)).to_rfc3339();
            storage.create_schedule(&id, name, prompt, cwd, interval_secs, one_shot, &next_run)?;
            Ok(format!(
                "Created schedule id='{id}' ('{name}'), every {interval_secs}s (one_shot={one_shot}), next run at {next_run}."
            ))
        }
        "toggle" | "enable" | "disable" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("Missing schedule 'id'")?;
            let enabled = if action == "enable" {
                true
            } else if action == "disable" {
                false
            } else {
                args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true)
            };
            storage.set_schedule_enabled(id, enabled)?;
            Ok(format!("Schedule '{id}' is now {}.", if enabled { "ENABLED" } else { "PAUSED" }))
        }
        "delete" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or("Missing schedule 'id'")?;
            storage.delete_schedule(id)?;
            Ok(format!("Deleted schedule '{id}'."))
        }
        _ => Err(format!(
            "Unsupported schedule_task action '{action}'. Use: list, create, enable, disable, delete."
        )),
    }
}
