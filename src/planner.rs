use crate::storage::{PlanStep, Storage};
use crate::tools::{arg_str, arg_u64};
use serde_json::Value;
use uuid::Uuid;

/// Structured multi-step Task Planner inspired by OpenManus PlanningFlow & DeerFlow.
/// Persists plans in SQLite so complex audits/reports survive long sessions cleanly.
pub fn exec_task_planner(args: &Value, storage: &Storage) -> Result<String, String> {
    let action = arg_str(args, &["action", "op"])
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "create_plan" | "create" => {
            let title = arg_str(args, &["title", "name"])
                .ok_or("Missing 'title' for create_plan.")?
                .trim();
            let goal = arg_str(args, &["goal", "description"])
                .unwrap_or(title)
                .trim();
            let raw_steps = args
                .get("steps")
                .and_then(|v| v.as_array())
                .ok_or("Missing 'steps' array of step titles for create_plan.")?;
            let steps: Vec<PlanStep> = raw_steps
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let s = v
                        .as_str()
                        .or_else(|| v.get("title").and_then(|x| x.as_str()))
                        .or_else(|| v.get("name").and_then(|x| x.as_str()))
                        .map(str::trim)
                        .filter(|x| !x.is_empty())?;
                    Some(PlanStep {
                        index: i + 1,
                        title: s.to_string(),
                        status: if i == 0 {
                            "in_progress".to_string()
                        } else {
                            "pending".to_string()
                        },
                        notes: String::new(),
                    })
                })
                .collect();
            if steps.is_empty() {
                return Err("Plan must contain at least 1 non-empty step.".to_string());
            }
            let id = format!("plan_{}", &Uuid::new_v4().simple().to_string()[..8]);
            let rec = storage.save_plan(&id, title, goal, "active", &steps)?;
            Ok(format_plan(&rec))
        }
        "update_step" | "update" => {
            let id = arg_str(args, &["plan_id", "id"])
                .ok_or("Missing 'plan_id' for update_step.")?
                .trim();
            let step_index = arg_u64(args, &["step_index", "step", "index"])
                .ok_or("Missing 1-based 'step_index' (integer or numeric string) for update_step.")?
                as usize;
            let status = arg_str(args, &["status", "state"])
                .unwrap_or("done")
                .trim()
                .to_lowercase();
            let notes = arg_str(args, &["notes", "note", "summary"])
                .unwrap_or("")
                .trim();

            let mut rec = storage
                .get_plan(id)?
                .ok_or_else(|| format!("Plan '{id}' not found."))?;
            let Some(st) = rec.steps.iter_mut().find(|s| s.index == step_index) else {
                return Err(format!("Step #{step_index} not found in plan '{id}'."));
            };
            st.status = status.clone();
            if !notes.is_empty() {
                st.notes = notes.to_string();
            }
            // Auto-advance next pending step to in_progress when current step finishes
            if status == "done" {
                if let Some(next) = rec.steps.iter_mut().find(|s| s.status == "pending") {
                    next.status = "in_progress".to_string();
                }
            }
            let all_done = rec
                .steps
                .iter()
                .all(|s| s.status == "done" || s.status == "skipped");
            if all_done {
                rec.status = "completed".to_string();
            }
            let saved = storage.save_plan(&rec.id, &rec.title, &rec.goal, &rec.status, &rec.steps)?;
            Ok(format_plan(&saved))
        }
        "get_plan" | "get" | "list_steps" | "steps" => {
            if let Some(id) = arg_str(args, &["plan_id", "id"]).map(str::trim).filter(|s| !s.is_empty()) {
                let rec = storage
                    .get_plan(id)?
                    .ok_or_else(|| format!("Plan '{id}' not found."))?;
                return Ok(format_plan(&rec));
            }
            let plans = storage.list_plans()?;
            if plans.is_empty() {
                return Ok("No saved plans yet.".to_string());
            }
            if let Some(latest) = plans.first() {
                return Ok(format_plan(latest));
            }
            Err("Missing 'plan_id' for get_plan.".to_string())
        }
        "list_plans" | "list" => {
            let plans = storage.list_plans()?;
            if plans.is_empty() {
                return Ok("No saved plans yet.".to_string());
            }
            let mut out = format!("Saved Plans ({}):\n", plans.len());
            for p in plans {
                let done = p.steps.iter().filter(|s| s.status == "done").count();
                out.push_str(&format!(
                    "- {} [{}] {} ({}/{} steps done)\n",
                    p.id,
                    p.status,
                    p.title,
                    done,
                    p.steps.len()
                ));
            }
            Ok(out)
        }
        "complete_plan" | "complete" => {
            let id = arg_str(args, &["plan_id", "id"])
                .ok_or("Missing 'plan_id' for complete_plan.")?
                .trim();
            let mut rec = storage
                .get_plan(id)?
                .ok_or_else(|| format!("Plan '{id}' not found."))?;
            for s in &mut rec.steps {
                if s.status == "pending" || s.status == "in_progress" {
                    s.status = "done".to_string();
                }
            }
            rec.status = "completed".to_string();
            let saved = storage.save_plan(&rec.id, &rec.title, &rec.goal, &rec.status, &rec.steps)?;
            Ok(format_plan(&saved))
        }
        "delete_plan" | "delete" => {
            let id = arg_str(args, &["plan_id", "id"])
                .ok_or("Missing 'plan_id' for delete_plan.")?
                .trim();
            storage.delete_plan(id)?;
            Ok(format!("Deleted plan '{id}'."))
        }
        _ => Err(format!(
            "Unsupported task_planner action '{action}'. Use: create_plan, update_step, get_plan, list_plans, complete_plan, delete_plan."
        )),
    }
}

fn format_plan(rec: &crate::storage::PlanRecord) -> String {
    let mut out = format!(
        "Plan `{}` [{}]: {}\nGoal: {}\n",
        rec.id, rec.status, rec.title, rec.goal
    );
    for s in &rec.steps {
        let icon = match s.status.as_str() {
            "done" => "[x]",
            "in_progress" => "[~]",
            "failed" => "[!]",
            "skipped" => "[-]",
            _ => "[ ]",
        };
        let note = if s.notes.is_empty() {
            String::new()
        } else {
            format!(" — {}", s.notes)
        };
        out.push_str(&format!("  {}. {} {}{}\n", s.index, icon, s.title, note));
    }
    out
}
