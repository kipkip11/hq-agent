use crate::storage::{PlanStep, Storage};
use serde_json::Value;
use uuid::Uuid;

/// Structured multi-step Task Planner inspired by OpenManus PlanningFlow & DeerFlow.
/// Persists plans in SQLite so complex audits/reports survive long sessions cleanly.
pub fn exec_task_planner(args: &Value, storage: &Storage) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "create_plan" | "create" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'title' for create_plan.")?
                .trim();
            let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or(title).trim();
            let raw_steps = args
                .get("steps")
                .and_then(|v| v.as_array())
                .ok_or("Missing 'steps' array of step titles for create_plan.")?;
            let steps: Vec<PlanStep> = raw_steps
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let s = v.as_str().map(str::trim).filter(|x| !x.is_empty())?;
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
        "update_step" => {
            let id = args
                .get("plan_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'plan_id' for update_step.")?
                .trim();
            let step_index = args
                .get("step_index")
                .and_then(|v| v.as_u64())
                .ok_or("Missing 1-based 'step_index' for update_step.")? as usize;
            let status = args
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("done")
                .trim()
                .to_lowercase();
            let notes = args.get("notes").and_then(|v| v.as_str()).unwrap_or("").trim();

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
        "get_plan" | "get" => {
            let id = args
                .get("plan_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'plan_id' for get_plan.")?
                .trim();
            let rec = storage
                .get_plan(id)?
                .ok_or_else(|| format!("Plan '{id}' not found."))?;
            Ok(format_plan(&rec))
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
            let id = args
                .get("plan_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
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
            let id = args
                .get("plan_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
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
