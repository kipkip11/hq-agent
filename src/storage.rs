use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub model: Option<String>,
    pub summary: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: i64,
    pub session_id: String,
    pub role: String, // "user" | "assistant" | "tool" | "system"
    pub content: String,
    pub thought: Option<String>,
    pub tool_calls_json: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleRecord {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub cwd: String,
    pub interval_secs: i64,
    pub one_shot: bool,
    pub enabled: bool,
    pub next_run_at: String,
    pub last_run_at: String,
    pub last_status: String,
    pub last_result: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    pub index: usize,
    pub title: String,
    pub status: String, // "pending" | "in_progress" | "done" | "failed" | "skipped"
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanRecord {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub status: String, // "active" | "completed"
    pub steps: Vec<PlanStep>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeRecord {
    pub id: i64,
    pub session_id: String,
    pub workspace_cwd: String,
    pub provider_id: String,
    pub model_name: String,
    pub user_intent: String,
    pub actions_summary: String,
    pub files_touched: String,
    pub outcome_summary: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LessonRecord {
    pub id: i64,
    pub workspace_cwd: String,
    pub tool_name: String,
    pub error_pattern: String,
    pub resolution: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub id: i64,
    pub session_id: String,
    pub kind: String,
    pub risk_tier: String,
    pub tool_name: String,
    pub summary: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfileRecord {
    pub key: String,
    pub category: String, // "language" | "stack" | "style" | "workflow" | "rule"
    pub value: String,
    pub confidence: f64,
    pub hits: i64,
    pub updated_at: String,
}

pub struct Storage {
    conn: Mutex<Connection>,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create db dir failed: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("open sqlite failed: {e}"))?;
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                cwd TEXT NOT NULL DEFAULT '',
                model TEXT,
                summary TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL DEFAULT '',
                thought TEXT,
                tool_calls_json TEXT,
                tool_call_id TEXT,
                tool_name TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, id);
            CREATE TABLE IF NOT EXISTS memory (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS schedules (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                prompt TEXT NOT NULL,
                cwd TEXT NOT NULL DEFAULT '',
                interval_secs INTEGER NOT NULL DEFAULT 3600,
                one_shot INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                next_run_at TEXT NOT NULL,
                last_run_at TEXT NOT NULL DEFAULT '',
                last_status TEXT NOT NULL DEFAULT '',
                last_result TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS plans (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'active',
                steps_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS episodes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                workspace_cwd TEXT NOT NULL DEFAULT '',
                provider_id TEXT NOT NULL DEFAULT '',
                model_name TEXT NOT NULL DEFAULT '',
                user_intent TEXT NOT NULL DEFAULT '',
                actions_summary TEXT NOT NULL DEFAULT '',
                files_touched TEXT NOT NULL DEFAULT '',
                outcome_summary TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_episodes_cwd ON episodes(workspace_cwd, id DESC);
            CREATE INDEX IF NOT EXISTS idx_episodes_session ON episodes(session_id, id DESC);
            CREATE TABLE IF NOT EXISTS lessons (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_cwd TEXT NOT NULL DEFAULT '',
                tool_name TEXT NOT NULL DEFAULT '',
                error_pattern TEXT NOT NULL DEFAULT '',
                resolution TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_lessons_cwd ON lessons(workspace_cwd, id DESC);
            CREATE TABLE IF NOT EXISTS autonomous_decisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT '',
                risk_tier TEXT NOT NULL DEFAULT '',
                tool_name TEXT NOT NULL DEFAULT '',
                summary TEXT NOT NULL DEFAULT '',
                reason TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_decisions_session ON autonomous_decisions(session_id, id DESC);
            CREATE TABLE IF NOT EXISTS user_profile (
                key TEXT PRIMARY KEY,
                category TEXT NOT NULL DEFAULT 'style',
                value TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 0.70,
                hits INTEGER NOT NULL DEFAULT 1,
                updated_at TEXT NOT NULL
            );",
        )
        .map_err(|e| format!("init schema failed: {e}"))?;
        let _ = conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS episodes_fts USING fts5(
                episode_id UNINDEXED,
                workspace_cwd UNINDEXED,
                body
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS lessons_fts USING fts5(
                lesson_id UNINDEXED,
                workspace_cwd UNINDEXED,
                body
            );",
        );
        crate::aios::init_aios_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub(crate) fn with_conn<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&Connection) -> Result<R, String>,
    {
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        f(&conn)
    }

    pub fn upsert_session(
        &self,
        session_id: &str,
        title: &str,
        cwd: &str,
        model: Option<&str>,
    ) -> Result<SessionRecord, String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let existing: Option<SessionRecord> = conn
            .query_row(
                "SELECT session_id, title, cwd, model, summary, created_at, updated_at FROM sessions WHERE session_id = ?1",
                params![session_id],
                |r| {
                    Ok(SessionRecord {
                        session_id: r.get(0)?,
                        title: r.get(1)?,
                        cwd: r.get(2)?,
                        model: r.get(3)?,
                        summary: r.get(4)?,
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(mut cur) = existing {
            if !title.trim().is_empty() {
                cur.title = title.trim().to_string();
            }
            if !cwd.trim().is_empty() {
                cur.cwd = cwd.trim().to_string();
            }
            if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
                cur.model = Some(m.trim().to_string());
            }
            cur.updated_at = now.clone();
            conn.execute(
                "UPDATE sessions SET title = ?2, cwd = ?3, model = ?4, updated_at = ?5 WHERE session_id = ?1",
                params![cur.session_id, cur.title, cur.cwd, cur.model, cur.updated_at],
            )
            .map_err(|e| e.to_string())?;
            Ok(cur)
        } else {
            let rec = SessionRecord {
                session_id: session_id.to_string(),
                title: title.trim().to_string(),
                cwd: cwd.trim().to_string(),
                model: model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                summary: String::new(),
                created_at: now.clone(),
                updated_at: now,
            };
            conn.execute(
                "INSERT INTO sessions (session_id, title, cwd, model, summary, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    rec.session_id,
                    rec.title,
                    rec.cwd,
                    rec.model,
                    rec.summary,
                    rec.created_at,
                    rec.updated_at
                ],
            )
            .map_err(|e| e.to_string())?;
            Ok(rec)
        }
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT session_id, title, cwd, model, summary, created_at, updated_at FROM sessions WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok(SessionRecord {
                    session_id: r.get(0)?,
                    title: r.get(1)?,
                    cwd: r.get(2)?,
                    model: r.get(3)?,
                    summary: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_sessions(&self, cwd: Option<&str>, limit: usize) -> Result<Vec<SessionRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        if let Some(c) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn
                .prepare("SELECT session_id, title, cwd, model, summary, created_at, updated_at FROM sessions WHERE cwd = ?1 ORDER BY updated_at DESC LIMIT ?2")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![c, limit as i64], |r| {
                    Ok(SessionRecord {
                        session_id: r.get(0)?,
                        title: r.get(1)?,
                        cwd: r.get(2)?,
                        model: r.get(3)?,
                        summary: r.get(4)?,
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                out.push(r);
            }
        } else {
            let mut stmt = conn
                .prepare("SELECT session_id, title, cwd, model, summary, created_at, updated_at FROM sessions ORDER BY updated_at DESC LIMIT ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![limit as i64], |r| {
                    Ok(SessionRecord {
                        session_id: r.get(0)?,
                        title: r.get(1)?,
                        cwd: r.get(2)?,
                        model: r.get(3)?,
                        summary: r.get(4)?,
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                out.push(r);
            }
        }
        Ok(out)
    }

    pub fn append_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        thought: Option<&str>,
        tool_calls_json: Option<&str>,
        tool_call_id: Option<&str>,
        tool_name: Option<&str>,
    ) -> Result<(), String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO messages (session_id, role, content, thought, tool_calls_json, tool_call_id, tool_name, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![session_id, role, content, thought, tool_calls_json, tool_call_id, tool_name, now],
        )
        .map_err(|e| e.to_string())?;
        let _ = conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE session_id = ?1",
            params![session_id, now],
        );
        Ok(())
    }

    pub fn get_messages(&self, session_id: &str, limit: usize) -> Result<Vec<StoredMessage>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, role, content, thought, tool_calls_json, tool_call_id, tool_name, created_at
                 FROM (
                   SELECT id, session_id, role, content, thought, tool_calls_json, tool_call_id, tool_name, created_at
                   FROM messages WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2
                 ) ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![session_id, limit as i64], |r| {
                Ok(StoredMessage {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    thought: r.get(4)?,
                    tool_calls_json: r.get(5)?,
                    tool_call_id: r.get(6)?,
                    tool_name: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn set_session_summary(&self, session_id: &str, summary: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE sessions SET summary = ?2, updated_at = ?3 WHERE session_id = ?1",
            params![session_id, summary, Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_messages_before_id(&self, session_id: &str, keep_from_id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND id < ?2",
            params![session_id, keep_from_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn memory_write(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO memory (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key.trim(), value, Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn memory_read(&self, key: Option<&str>) -> Result<Vec<(String, String, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn
                .prepare("SELECT key, value, updated_at FROM memory WHERE key LIKE ?1 ORDER BY updated_at DESC LIMIT 30")
                .map_err(|e| e.to_string())?;
            let pattern = format!("%{k}%");
            let rows = stmt
                .query_map(params![pattern], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?;
            Ok(rows.flatten().collect())
        } else {
            let mut stmt = conn
                .prepare("SELECT key, value, updated_at FROM memory ORDER BY updated_at DESC LIMIT 50")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?;
            Ok(rows.flatten().collect())
        }
    }

    pub fn search_sessions(&self, query: &str, limit: usize) -> Result<Vec<(String, String, String, String, String)>, String> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!("%{q}%");
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT m.session_id, COALESCE(s.title, ''), m.role, m.content, m.created_at
                 FROM messages m
                 LEFT JOIN sessions s ON s.session_id = m.session_id
                 WHERE m.role IN ('user', 'assistant') AND m.content LIKE ?1
                 ORDER BY m.id DESC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![pattern, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn create_schedule(
        &self,
        id: &str,
        name: &str,
        prompt: &str,
        cwd: &str,
        interval_secs: i64,
        one_shot: bool,
        next_run_at: &str,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO schedules (id, name, prompt, cwd, interval_secs, one_shot, enabled, next_run_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
            params![id, name, prompt, cwd, interval_secs, if one_shot { 1 } else { 0 }, next_run_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, prompt, cwd, interval_secs, one_shot, enabled, next_run_at, last_run_at, last_status, last_result
                 FROM schedules ORDER BY next_run_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ScheduleRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prompt: r.get(2)?,
                    cwd: r.get(3)?,
                    interval_secs: r.get(4)?,
                    one_shot: r.get::<_, i64>(5)? != 0,
                    enabled: r.get::<_, i64>(6)? != 0,
                    next_run_at: r.get(7)?,
                    last_run_at: r.get(8)?,
                    last_status: r.get(9)?,
                    last_result: r.get(10)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn due_schedules(&self, now_iso: &str) -> Result<Vec<ScheduleRecord>, String> {
        let all = self.list_schedules()?;
        Ok(all
            .into_iter()
            .filter(|j| j.enabled && !j.next_run_at.is_empty() && j.next_run_at.as_str() <= now_iso)
            .collect())
    }

    pub fn record_schedule_run(
        &self,
        id: &str,
        status: &str,
        result_preview: &str,
        next_run_at: &str,
        disable: bool,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE schedules SET last_run_at = ?2, last_status = ?3, last_result = ?4, next_run_at = ?5, enabled = CASE WHEN ?6 = 1 THEN 0 ELSE enabled END WHERE id = ?1",
            params![id, Utc::now().to_rfc3339(), status, result_preview, next_run_at, if disable { 1 } else { 0 }],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_schedule_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE schedules SET enabled = ?2 WHERE id = ?1",
            params![id, if enabled { 1 } else { 0 }],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_schedule(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM schedules WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn save_plan(
        &self,
        id: &str,
        title: &str,
        goal: &str,
        status: &str,
        steps: &[PlanStep],
    ) -> Result<PlanRecord, String> {
        let now = Utc::now().to_rfc3339();
        let steps_json = serde_json::to_string(steps).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let existing_created: Option<String> = conn
            .query_row("SELECT created_at FROM plans WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        let created_at = existing_created.unwrap_or_else(|| now.clone());
        conn.execute(
            "INSERT INTO plans (id, title, goal, status, steps_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title,
               goal = excluded.goal,
               status = excluded.status,
               steps_json = excluded.steps_json,
               updated_at = excluded.updated_at",
            params![id, title, goal, status, steps_json, created_at, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(PlanRecord {
            id: id.to_string(),
            title: title.to_string(),
            goal: goal.to_string(),
            status: status.to_string(),
            steps: steps.to_vec(),
            created_at,
            updated_at: now,
        })
    }

    pub fn get_plan(&self, id: &str) -> Result<Option<PlanRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let row: Option<(String, String, String, String, String, String, String)> = conn
            .query_row(
                "SELECT id, title, goal, status, steps_json, created_at, updated_at FROM plans WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row.map(|(id, title, goal, status, sj, created_at, updated_at)| PlanRecord {
            id,
            title,
            goal,
            status,
            steps: serde_json::from_str(&sj).unwrap_or_default(),
            created_at,
            updated_at,
        }))
    }

    pub fn list_plans(&self) -> Result<Vec<PlanRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, title, goal, status, steps_json, created_at, updated_at FROM plans ORDER BY updated_at DESC LIMIT 30")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let sj: String = r.get(4)?;
                Ok(PlanRecord {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    goal: r.get(2)?,
                    status: r.get(3)?,
                    steps: serde_json::from_str(&sj).unwrap_or_default(),
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn delete_plan(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM plans WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_episode(
        &self,
        session_id: &str,
        workspace_cwd: &str,
        provider_id: &str,
        model_name: &str,
        user_intent: &str,
        actions_summary: &str,
        files_touched: &str,
        outcome_summary: &str,
    ) -> Result<i64, String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO episodes (session_id, workspace_cwd, provider_id, model_name, user_intent, actions_summary, files_touched, outcome_summary, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session_id,
                workspace_cwd,
                provider_id,
                model_name,
                user_intent,
                actions_summary,
                files_touched,
                outcome_summary,
                now
            ],
        )
        .map_err(|e| e.to_string())?;
        let ep_id = conn.last_insert_rowid();
        let fts_body = format!(
            "{user_intent} {actions_summary} {files_touched} {outcome_summary} {provider_id} {model_name}"
        );
        let _ = conn.execute(
            "INSERT INTO episodes_fts (episode_id, workspace_cwd, body) VALUES (?1, ?2, ?3)",
            params![ep_id, workspace_cwd, fts_body],
        );
        Ok(ep_id)
    }

    pub fn recent_episodes_for_workspace(
        &self,
        workspace_cwd: &str,
        limit: usize,
    ) -> Result<Vec<EpisodeRecord>, String> {
        let cwd_clean = workspace_cwd.trim().trim_end_matches(|c| c == '/' || c == '\\');
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, workspace_cwd, provider_id, model_name, user_intent, actions_summary, files_touched, outcome_summary, created_at
                 FROM episodes
                 WHERE workspace_cwd = ?1 OR workspace_cwd = ?2
                 ORDER BY id DESC
                 LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![workspace_cwd, cwd_clean, limit as i64], |r| {
                Ok(EpisodeRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    workspace_cwd: r.get(2)?,
                    provider_id: r.get(3)?,
                    model_name: r.get(4)?,
                    user_intent: r.get(5)?,
                    actions_summary: r.get(6)?,
                    files_touched: r.get(7)?,
                    outcome_summary: r.get(8)?,
                    created_at: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn recent_episodes_global(&self, limit: usize) -> Result<Vec<EpisodeRecord>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, workspace_cwd, provider_id, model_name, user_intent, actions_summary, files_touched, outcome_summary, created_at
                 FROM episodes
                 ORDER BY id DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(EpisodeRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    workspace_cwd: r.get(2)?,
                    provider_id: r.get(3)?,
                    model_name: r.get(4)?,
                    user_intent: r.get(5)?,
                    actions_summary: r.get(6)?,
                    files_touched: r.get(7)?,
                    outcome_summary: r.get(8)?,
                    created_at: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    pub fn search_episodes(
        &self,
        query: &str,
        workspace_cwd: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EpisodeRecord>, String> {
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.')
            .map(|t| t.trim().trim_matches('.'))
            .filter(|t| t.chars().count() >= 2)
            .take(10)
            .map(|t| t.replace('"', ""))
            .collect();

        if tokens.is_empty() {
            return match workspace_cwd.map(str::trim).filter(|s| !s.is_empty()) {
                Some(cwd) => self.recent_episodes_for_workspace(cwd, limit),
                None => self.recent_episodes_global(limit),
            };
        }

        let fts_query = tokens
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut out: Vec<EpisodeRecord> = Vec::new();

        // Try FTS5 BM25 ranked search first
        let fts_res: Result<Vec<EpisodeRecord>, _> = if let Some(cwd) =
            workspace_cwd.map(str::trim).filter(|s| !s.is_empty())
        {
            conn.prepare(
                "SELECT e.id, e.session_id, e.workspace_cwd, e.provider_id, e.model_name,
                        e.user_intent, e.actions_summary, e.files_touched, e.outcome_summary, e.created_at
                 FROM episodes_fts f
                 JOIN episodes e ON e.id = CAST(f.episode_id AS INTEGER)
                 WHERE episodes_fts MATCH ?1 AND e.workspace_cwd = ?2
                 ORDER BY bm25(episodes_fts) ASC, e.id DESC
                 LIMIT ?3",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map(params![fts_query, cwd, limit as i64], |r| {
                    Ok(EpisodeRecord {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        workspace_cwd: r.get(2)?,
                        provider_id: r.get(3)?,
                        model_name: r.get(4)?,
                        user_intent: r.get(5)?,
                        actions_summary: r.get(6)?,
                        files_touched: r.get(7)?,
                        outcome_summary: r.get(8)?,
                        created_at: r.get(9)?,
                    })
                })?;
                Ok(rows.flatten().collect())
            })
        } else {
            conn.prepare(
                "SELECT e.id, e.session_id, e.workspace_cwd, e.provider_id, e.model_name,
                        e.user_intent, e.actions_summary, e.files_touched, e.outcome_summary, e.created_at
                 FROM episodes_fts f
                 JOIN episodes e ON e.id = CAST(f.episode_id AS INTEGER)
                 WHERE episodes_fts MATCH ?1
                 ORDER BY bm25(episodes_fts) ASC, e.id DESC
                 LIMIT ?2",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map(params![fts_query, limit as i64], |r| {
                    Ok(EpisodeRecord {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        workspace_cwd: r.get(2)?,
                        provider_id: r.get(3)?,
                        model_name: r.get(4)?,
                        user_intent: r.get(5)?,
                        actions_summary: r.get(6)?,
                        files_touched: r.get(7)?,
                        outcome_summary: r.get(8)?,
                        created_at: r.get(9)?,
                    })
                })?;
                Ok(rows.flatten().collect())
            })
        };

        if let Ok(found) = fts_res {
            out = found;
        }

        // Safe LIKE fallback if FTS5 returned nothing (e.g. partial substring match like "TOKEN_987")
        if out.is_empty() {
            let pat = format!("%{}%", tokens[0]);
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, session_id, workspace_cwd, provider_id, model_name,
                        user_intent, actions_summary, files_touched, outcome_summary, created_at
                 FROM episodes
                 WHERE user_intent LIKE ?1 OR actions_summary LIKE ?1 OR files_touched LIKE ?1 OR outcome_summary LIKE ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(params![pat, limit as i64], |r| {
                    Ok(EpisodeRecord {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        workspace_cwd: r.get(2)?,
                        provider_id: r.get(3)?,
                        model_name: r.get(4)?,
                        user_intent: r.get(5)?,
                        actions_summary: r.get(6)?,
                        files_touched: r.get(7)?,
                        outcome_summary: r.get(8)?,
                        created_at: r.get(9)?,
                    })
                }) {
                    out = rows.flatten().collect();
                }
            }
        }

        Ok(out)
    }

    /// Record a distilled self-learned lesson (error_pattern -> successful resolution) for future recall.
    pub fn insert_lesson(
        &self,
        workspace_cwd: &str,
        tool_name: &str,
        error_pattern: &str,
        resolution: &str,
    ) -> Result<i64, String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM lessons WHERE tool_name = ?1 AND error_pattern = ?2 ORDER BY id DESC LIMIT 1",
                params![tool_name, error_pattern],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        if let Some(eid) = existing {
            let _ = conn.execute(
                "UPDATE lessons SET resolution = ?1, created_at = ?2 WHERE id = ?3",
                params![resolution, now, eid],
            );
            return Ok(eid);
        }
        conn.execute(
            "INSERT INTO lessons (workspace_cwd, tool_name, error_pattern, resolution, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![workspace_cwd, tool_name, error_pattern, resolution, now],
        )
        .map_err(|e| format!("insert_lesson failed: {e}"))?;
        let lid = conn.last_insert_rowid();
        let body = format!("{tool_name} {error_pattern} {resolution}");
        let _ = conn.execute(
            "INSERT INTO lessons_fts (lesson_id, workspace_cwd, body) VALUES (?1, ?2, ?3)",
            params![lid.to_string(), workspace_cwd, body],
        );
        Ok(lid)
    }

    pub fn search_lessons(
        &self,
        query: &str,
        workspace_cwd: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LessonRecord>, String> {
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| s.chars().count() >= 3)
            .take(8)
            .collect();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut out: Vec<LessonRecord> = Vec::new();

        if !tokens.is_empty() {
            let fts_query = tokens
                .iter()
                .map(|t| format!("\"{}\"*", t.replace('"', "")))
                .collect::<Vec<_>>()
                .join(" OR ");
            if let Ok(mut stmt) = conn.prepare(
                "SELECT l.id, l.workspace_cwd, l.tool_name, l.error_pattern, l.resolution, l.created_at
                 FROM lessons_fts f
                 JOIN lessons l ON l.id = CAST(f.lesson_id AS INTEGER)
                 WHERE lessons_fts MATCH ?1
                 ORDER BY bm25(lessons_fts) ASC, l.id DESC
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(params![fts_query, limit as i64], |r| {
                    Ok(LessonRecord {
                        id: r.get(0)?,
                        workspace_cwd: r.get(1)?,
                        tool_name: r.get(2)?,
                        error_pattern: r.get(3)?,
                        resolution: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                }) {
                    out = rows.flatten().collect();
                }
            }
        }

        if out.is_empty() {
            if let Some(cwd) = workspace_cwd.map(str::trim).filter(|s| !s.is_empty()) {
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT id, workspace_cwd, tool_name, error_pattern, resolution, created_at
                     FROM lessons WHERE workspace_cwd = ?1 ORDER BY id DESC LIMIT ?2",
                ) {
                    if let Ok(rows) = stmt.query_map(params![cwd, limit as i64], |r| {
                        Ok(LessonRecord {
                            id: r.get(0)?,
                            workspace_cwd: r.get(1)?,
                            tool_name: r.get(2)?,
                            error_pattern: r.get(3)?,
                            resolution: r.get(4)?,
                            created_at: r.get(5)?,
                        })
                    }) {
                        out = rows.flatten().collect();
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn record_decision(
        &self,
        session_id: &str,
        kind: &str,
        risk_tier: &str,
        tool_name: &str,
        summary: &str,
        reason: &str,
    ) -> Result<(), String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        conn.execute(
            "INSERT INTO autonomous_decisions (session_id, kind, risk_tier, tool_name, summary, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![session_id, kind, risk_tier, tool_name, summary, reason, now],
        )
        .map_err(|e| format!("insert decision failed: {e}"))?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn list_decisions(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecisionRecord>, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        let lim = limit.clamp(1, 200) as i64;
        let mut out = Vec::new();
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, kind, risk_tier, tool_name, summary, reason, created_at
                     FROM autonomous_decisions WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            if let Ok(rows) = stmt.query_map(params![sid, lim], |r| {
                Ok(DecisionRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    kind: r.get(2)?,
                    risk_tier: r.get(3)?,
                    tool_name: r.get(4)?,
                    summary: r.get(5)?,
                    reason: r.get(6)?,
                    created_at: r.get(7)?,
                })
            }) {
                out = rows.flatten().collect();
            };
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, kind, risk_tier, tool_name, summary, reason, created_at
                     FROM autonomous_decisions ORDER BY id DESC LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            if let Ok(rows) = stmt.query_map(params![lim], |r| {
                Ok(DecisionRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    kind: r.get(2)?,
                    risk_tier: r.get(3)?,
                    tool_name: r.get(4)?,
                    summary: r.get(5)?,
                    reason: r.get(6)?,
                    created_at: r.get(7)?,
                })
            }) {
                out = rows.flatten().collect();
            };
        }
        Ok(out)
    }

    /// Upsert a learned user preference / persona trait (Hermes Honcho-style user modeling).
    /// Repeated observations smoothly raise `confidence` toward 1.0 and increment `hits`.
    pub fn upsert_user_profile(
        &self,
        key: &str,
        category: &str,
        value: &str,
        confidence: f64,
    ) -> Result<(), String> {
        let k = key.trim();
        let v = value.trim();
        if k.is_empty() || v.is_empty() {
            return Ok(());
        }
        let cat = if category.trim().is_empty() {
            "style"
        } else {
            category.trim()
        };
        let conf = confidence.clamp(0.1, 1.0);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        conn.execute(
            "INSERT INTO user_profile (key, category, value, confidence, hits, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(key) DO UPDATE SET
               category = excluded.category,
               value = excluded.value,
               hits = user_profile.hits + 1,
               confidence = MIN(1.0, MAX(user_profile.confidence, excluded.confidence) + 0.05),
               updated_at = excluded.updated_at",
            params![k, cat, v, conf, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_user_profile(&self, limit: usize) -> Result<Vec<UserProfileRecord>, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        let lim = limit.clamp(1, 50) as i64;
        let mut stmt = conn
            .prepare(
                "SELECT key, category, value, confidence, hits, updated_at
                 FROM user_profile
                 ORDER BY confidence DESC, hits DESC, updated_at DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![lim], |r| {
                Ok(UserProfileRecord {
                    key: r.get(0)?,
                    category: r.get(1)?,
                    value: r.get(2)?,
                    confidence: r.get(3)?,
                    hits: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().collect())
    }

    #[allow(dead_code)]
    pub fn delete_user_profile(&self, key: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock: {e}"))?;
        let changed = conn
            .execute("DELETE FROM user_profile WHERE key = ?1", params![key.trim()])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }
}
