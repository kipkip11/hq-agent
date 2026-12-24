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
            );",
        )
        .map_err(|e| format!("init schema failed: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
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
}
