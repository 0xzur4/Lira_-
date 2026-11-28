//! SQLite persistence layer for `lirai-brain` (Section 4.3 & Audit Fix #3).
//!
//! Stores all 9 canonical Lirai OS tables plus semantic embedding vectors inside the
//! separated `@lirai_state` BTRFS subvolume (`~/.local/share/lirai/state/lirai_state.db`)
//! so rolling back `@home` during OS Undo NEVER reverts Lirai's state, undo history,
//! theme history, or learned UI skills.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use lirai_proto::{BtrfsSnapshotManifest, SecurityEvent, SecuritySeverity, ThemeTokens};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default relative path under the user's home directory bound to `@lirai_state`.
pub const DEFAULT_STATE_DB_REL: &str = ".local/share/lirai/state/lirai_state.db";

/// Canonical SQLite schema from LiraiOS-Plan.md Section 4.3 + embedding vector table.
pub const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS os_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS action_sessions (
    id TEXT PRIMARY KEY,
    user_intent TEXT NOT NULL,
    input_mode TEXT NOT NULL,
    brain_path TEXT NOT NULL,
    security_profile TEXT NOT NULL DEFAULT 'daily',
    is_tainted INTEGER NOT NULL DEFAULT 0,
    snapshot_id TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE TABLE IF NOT EXISTS action_steps (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES action_sessions(id) ON DELETE CASCADE,
    step_index INTEGER NOT NULL,
    control_tier INTEGER NOT NULL,
    tool_name TEXT NOT NULL,
    ring_level INTEGER NOT NULL,
    args_json TEXT NOT NULL,
    result_json TEXT,
    status TEXT NOT NULL,
    latency_ms INTEGER
);

CREATE TABLE IF NOT EXISTS btrfs_snapshots (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    subvolume_source TEXT NOT NULL,
    snapshot_path TEXT NOT NULL,
    created_paths_json TEXT NOT NULL DEFAULT '[]',
    modified_paths_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    is_reverted INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS app_ui_skills (
    id TEXT PRIMARY KEY,
    app_class TEXT NOT NULL,
    task_signature TEXT NOT NULL,
    verified_steps_json TEXT NOT NULL,
    success_count INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS theme_history (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    theme_json TEXT NOT NULL,
    wcag_min_ratio REAL NOT NULL,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS installed_app_bridges (
    bridge_name TEXT PRIMARY KEY,
    is_installed INTEGER NOT NULL DEFAULT 0,
    is_running INTEGER NOT NULL DEFAULT 0,
    config_json TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS security_events (
    id TEXT PRIMARY KEY,
    severity TEXT NOT NULL,
    source TEXT NOT NULL,
    description TEXT NOT NULL,
    action_taken TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS semantic_files (
    path TEXT PRIMARY KEY,
    modified_ts INTEGER NOT NULL,
    file_type TEXT NOT NULL,
    summary TEXT,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS semantic_embeddings (
    path TEXT PRIMARY KEY REFERENCES semantic_files(path) ON DELETE CASCADE,
    model_name TEXT NOT NULL,
    dims INTEGER NOT NULL,
    vector_blob BLOB NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_action_steps_session ON action_steps(session_id, step_index);
CREATE INDEX IF NOT EXISTS idx_app_ui_skills_class ON app_ui_skills(app_class, task_signature);
CREATE INDEX IF NOT EXISTS idx_btrfs_snapshots_session ON btrfs_snapshots(session_id);
"#;

/// Errors returned by [`StateDb`].
#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("State database lock poisoned")]
    LockPoisoned,
}

/// Row representation of `action_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSessionRecord {
    pub id: String,
    pub user_intent: String,
    pub input_mode: String,
    pub brain_path: String,
    pub security_profile: String,
    pub is_tainted: bool,
    pub snapshot_id: Option<String>,
    pub status: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

/// Row representation of `action_steps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionStepRecord {
    pub id: String,
    pub session_id: String,
    pub step_index: u32,
    pub control_tier: u8,
    pub tool_name: String,
    pub ring_level: u8,
    pub args_json: String,
    pub result_json: Option<String>,
    pub status: String,
    pub latency_ms: Option<i64>,
}

/// Row representation of `app_ui_skills` (*Skill Memory*).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppUiSkillRecord {
    pub id: String,
    pub app_class: String,
    pub task_signature: String,
    pub verified_steps_json: String,
    pub success_count: u32,
    pub updated_at: String,
}

/// Row representation of `theme_history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeHistoryRecord {
    pub id: String,
    pub name: String,
    pub theme_json: String,
    pub wcag_min_ratio: f64,
    pub applied_at: String,
}

/// Row representation of `installed_app_bridges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledAppBridgeRecord {
    pub bridge_name: String,
    pub is_installed: bool,
    pub is_running: bool,
    pub config_json: String,
}

/// Row representation of `semantic_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticFileRecord {
    pub path: String,
    pub modified_ts: i64,
    pub file_type: String,
    pub summary: Option<String>,
    pub indexed_at: String,
}

/// Combined semantic file metadata + stored vector embedding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticIndexedEntry {
    pub file: SemanticFileRecord,
    pub model_name: String,
    pub vector: Vec<f32>,
}

/// Resolves the default `@lirai_state` SQLite DB path:
/// `$LIRAI_STATE_DB` if set, otherwise `~/.local/share/lirai/state/lirai_state.db`.
#[must_use]
pub fn default_state_db_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("LIRAI_STATE_DB") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("lirai-home"));

    home.join(".local")
        .join("share")
        .join("lirai")
        .join("state")
        .join("lirai_state.db")
}

/// Thread-safe handle to the Lirai OS SQLite state database (`@lirai_state`).
#[derive(Debug, Clone)]
pub struct StateDb {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
}

impl StateDb {
    /// Opens (or creates) the SQLite database at `path` with WAL mode and foreign keys enabled.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&path)?;
        Self::init_connection(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path,
        })
    }

    /// Opens the database at the canonical `@lirai_state` location (`~/.local/share/lirai/state/lirai_state.db`).
    pub fn open_default() -> Result<Self, DbError> {
        Self::open(default_state_db_path())
    }

    /// Opens an isolated in-memory database (convenient for lightweight unit tests).
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: PathBuf::from(":memory:"),
        })
    }

    fn init_connection(conn: &Connection) -> Result<(), DbError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(())
    }

    /// Returns the filesystem path of this SQLite database.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queries the active SQLite `journal_mode` pragma (returns `"wal"` for file-backed DBs).
    pub fn journal_mode(&self) -> Result<String, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Queries whether `PRAGMA foreign_keys` is enabled (`true`).
    pub fn foreign_keys_enabled(&self) -> Result<bool, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let enabled: i64 = conn.query_row("PRAGMA foreign_keys;", [], |row| row.get(0))?;
        Ok(enabled == 1)
    }

    /// Lists all user tables present in `sqlite_master`.
    pub fn list_tables(&self) -> Result<Vec<String>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 1. os_settings
    // -----------------------------------------------------------------------

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO os_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let val = conn
            .query_row(
                "SELECT value FROM os_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn delete_setting(&self, key: &str) -> Result<bool, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let affected = conn.execute("DELETE FROM os_settings WHERE key = ?1", params![key])?;
        Ok(affected > 0)
    }

    pub fn list_settings(&self) -> Result<Vec<(String, String)>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare("SELECT key, value FROM os_settings ORDER BY key")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Reads `os_settings.ai_enabled` (defaults to `true` if unset).
    pub fn is_ai_enabled(&self) -> Result<bool, DbError> {
        Ok(match self.get_setting("ai_enabled")? {
            Some(v) => !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "false" | "0" | "off" | "disabled"
            ),
            None => true,
        })
    }

    /// Persists `os_settings.ai_enabled` (`"true"` or `"false"`) for Pure OS Mode toggle.
    pub fn set_ai_enabled(&self, enabled: bool) -> Result<(), DbError> {
        self.set_setting("ai_enabled", if enabled { "true" } else { "false" })
    }

    // -----------------------------------------------------------------------
    // 2. action_sessions
    // -----------------------------------------------------------------------

    pub fn create_session(&self, session: &ActionSessionRecord) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO action_sessions
             (id, user_intent, input_mode, brain_path, security_profile, is_tainted, snapshot_id, status, created_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session.id,
                session.user_intent,
                session.input_mode,
                session.brain_path,
                session.security_profile,
                i32::from(session.is_tainted),
                session.snapshot_id,
                session.status,
                session.created_at,
                session.finished_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> Result<Option<ActionSessionRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let row = conn
            .query_row(
                "SELECT id, user_intent, input_mode, brain_path, security_profile, is_tainted,
                        snapshot_id, status, created_at, finished_at
                 FROM action_sessions WHERE id = ?1",
                params![id],
                |r| {
                    Ok(ActionSessionRecord {
                        id: r.get(0)?,
                        user_intent: r.get(1)?,
                        input_mode: r.get(2)?,
                        brain_path: r.get(3)?,
                        security_profile: r.get(4)?,
                        is_tainted: r.get::<_, i64>(5)? != 0,
                        snapshot_id: r.get(6)?,
                        status: r.get(7)?,
                        created_at: r.get(8)?,
                        finished_at: r.get(9)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn update_session_status(
        &self,
        id: &str,
        status: &str,
        is_tainted: bool,
        snapshot_id: Option<&str>,
        finished_at: Option<&str>,
    ) -> Result<bool, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let affected = conn.execute(
            "UPDATE action_sessions
             SET status = ?2, is_tainted = ?3, snapshot_id = COALESCE(?4, snapshot_id), finished_at = ?5
             WHERE id = ?1",
            params![id, status, i32::from(is_tainted), snapshot_id, finished_at],
        )?;
        Ok(affected > 0)
    }

    pub fn list_sessions(&self, limit: u32) -> Result<Vec<ActionSessionRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, user_intent, input_mode, brain_path, security_profile, is_tainted,
                    snapshot_id, status, created_at, finished_at
             FROM action_sessions ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                Ok(ActionSessionRecord {
                    id: r.get(0)?,
                    user_intent: r.get(1)?,
                    input_mode: r.get(2)?,
                    brain_path: r.get(3)?,
                    security_profile: r.get(4)?,
                    is_tainted: r.get::<_, i64>(5)? != 0,
                    snapshot_id: r.get(6)?,
                    status: r.get(7)?,
                    created_at: r.get(8)?,
                    finished_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 3. action_steps
    // -----------------------------------------------------------------------

    pub fn insert_step(&self, step: &ActionStepRecord) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO action_steps
             (id, session_id, step_index, control_tier, tool_name, ring_level, args_json, result_json, status, latency_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                step.id,
                step.session_id,
                step.step_index,
                step.control_tier,
                step.tool_name,
                step.ring_level,
                step.args_json,
                step.result_json,
                step.status,
                step.latency_ms,
            ],
        )?;
        Ok(())
    }

    pub fn list_steps_for_session(&self, session_id: &str) -> Result<Vec<ActionStepRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, step_index, control_tier, tool_name, ring_level,
                    args_json, result_json, status, latency_ms
             FROM action_steps WHERE session_id = ?1 ORDER BY step_index ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(ActionStepRecord {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    step_index: r.get(2)?,
                    control_tier: r.get(3)?,
                    tool_name: r.get(4)?,
                    ring_level: r.get(5)?,
                    args_json: r.get(6)?,
                    result_json: r.get(7)?,
                    status: r.get(8)?,
                    latency_ms: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 4. btrfs_snapshots
    // -----------------------------------------------------------------------

    pub fn insert_snapshot(&self, manifest: &BtrfsSnapshotManifest) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let created_json = serde_json::to_string(&manifest.created_paths)?;
        let modified_json = serde_json::to_string(&manifest.modified_paths)?;
        conn.execute(
            "INSERT INTO btrfs_snapshots
             (id, session_id, subvolume_source, snapshot_path, created_paths_json, modified_paths_json, created_at, is_reverted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               created_paths_json = excluded.created_paths_json,
               modified_paths_json = excluded.modified_paths_json,
               is_reverted = excluded.is_reverted",
            params![
                manifest.id,
                manifest.session_id,
                manifest.subvolume_source,
                manifest.snapshot_path,
                created_json,
                modified_json,
                manifest.created_at,
                i32::from(manifest.is_reverted),
            ],
        )?;
        Ok(())
    }

    pub fn get_snapshot(&self, id: &str) -> Result<Option<BtrfsSnapshotManifest>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let row = conn
            .query_row(
                "SELECT id, session_id, subvolume_source, snapshot_path,
                        created_paths_json, modified_paths_json, created_at, is_reverted
                 FROM btrfs_snapshots WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()?;

        match row {
            Some((id, session_id, subvolume_source, snapshot_path, created_s, modified_s, created_at, reverted)) => {
                Ok(Some(BtrfsSnapshotManifest {
                    id,
                    session_id,
                    subvolume_source,
                    snapshot_path,
                    created_paths: serde_json::from_str(&created_s)?,
                    modified_paths: serde_json::from_str(&modified_s)?,
                    created_at,
                    is_reverted: reverted != 0,
                    read_only: true,
                }))
            }
            None => Ok(None),
        }
    }

    pub fn mark_snapshot_reverted(&self, id: &str) -> Result<bool, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let affected = conn.execute(
            "UPDATE btrfs_snapshots SET is_reverted = 1 WHERE id = ?1",
            params![id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_snapshots(&self, limit: u32) -> Result<Vec<BtrfsSnapshotManifest>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, subvolume_source, snapshot_path,
                    created_paths_json, modified_paths_json, created_at, is_reverted
             FROM btrfs_snapshots ORDER BY created_at DESC LIMIT ?1",
        )?;
        let raw_rows = stmt
            .query_map(params![limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(raw_rows.len());
        for (id, session_id, subvolume_source, snapshot_path, created_s, modified_s, created_at, reverted) in raw_rows {
            out.push(BtrfsSnapshotManifest {
                id,
                session_id,
                subvolume_source,
                snapshot_path,
                created_paths: serde_json::from_str(&created_s)?,
                modified_paths: serde_json::from_str(&modified_s)?,
                created_at,
                is_reverted: reverted != 0,
                read_only: true,
            });
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 5. app_ui_skills (Skill Memory)
    // -----------------------------------------------------------------------

    pub fn upsert_app_ui_skill(
        &self,
        app_class: &str,
        task_signature: &str,
        verified_steps_json: &str,
    ) -> Result<AppUiSkillRecord, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let now = Utc::now().to_rfc3339();

        let existing: Option<(String, u32)> = conn
            .query_row(
                "SELECT id, success_count FROM app_ui_skills WHERE app_class = ?1 AND task_signature = ?2",
                params![app_class, task_signature],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if let Some((id, count)) = existing {
            let new_count = count.saturating_add(1);
            conn.execute(
                "UPDATE app_ui_skills
                 SET verified_steps_json = ?2, success_count = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![id, verified_steps_json, new_count, now],
            )?;
            Ok(AppUiSkillRecord {
                id,
                app_class: app_class.to_string(),
                task_signature: task_signature.to_string(),
                verified_steps_json: verified_steps_json.to_string(),
                success_count: new_count,
                updated_at: now,
            })
        } else {
            let id = format!("skill-{}", uuid::Uuid::new_v4());
            conn.execute(
                "INSERT INTO app_ui_skills
                 (id, app_class, task_signature, verified_steps_json, success_count, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                params![id, app_class, task_signature, verified_steps_json, now],
            )?;
            Ok(AppUiSkillRecord {
                id,
                app_class: app_class.to_string(),
                task_signature: task_signature.to_string(),
                verified_steps_json: verified_steps_json.to_string(),
                success_count: 1,
                updated_at: now,
            })
        }
    }

    pub fn find_app_ui_skills(&self, app_class: &str) -> Result<Vec<AppUiSkillRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, app_class, task_signature, verified_steps_json, success_count, updated_at
             FROM app_ui_skills WHERE LOWER(app_class) = LOWER(?1)
             ORDER BY success_count DESC, updated_at DESC",
        )?;
        let rows = stmt
            .query_map(params![app_class], |r| {
                Ok(AppUiSkillRecord {
                    id: r.get(0)?,
                    app_class: r.get(1)?,
                    task_signature: r.get(2)?,
                    verified_steps_json: r.get(3)?,
                    success_count: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_app_ui_skills(&self) -> Result<Vec<AppUiSkillRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, app_class, task_signature, verified_steps_json, success_count, updated_at
             FROM app_ui_skills ORDER BY updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(AppUiSkillRecord {
                    id: r.get(0)?,
                    app_class: r.get(1)?,
                    task_signature: r.get(2)?,
                    verified_steps_json: r.get(3)?,
                    success_count: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 6. theme_history
    // -----------------------------------------------------------------------

    pub fn insert_theme_history(
        &self,
        id: &str,
        tokens: &ThemeTokens,
        applied_at: &str,
    ) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let theme_json = serde_json::to_string(tokens)?;
        conn.execute(
            "INSERT INTO theme_history (id, name, theme_json, wcag_min_ratio, applied_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, tokens.name, theme_json, f64::from(tokens.wcag_min_ratio), applied_at],
        )?;
        Ok(())
    }

    pub fn list_theme_history(&self, limit: u32) -> Result<Vec<ThemeHistoryRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, theme_json, wcag_min_ratio, applied_at
             FROM theme_history ORDER BY applied_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                Ok(ThemeHistoryRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    theme_json: r.get(2)?,
                    wcag_min_ratio: r.get(3)?,
                    applied_at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 7. installed_app_bridges
    // -----------------------------------------------------------------------

    pub fn upsert_app_bridge(&self, bridge: &InstalledAppBridgeRecord) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO installed_app_bridges (bridge_name, is_installed, is_running, config_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(bridge_name) DO UPDATE SET
               is_installed = excluded.is_installed,
               is_running = excluded.is_running,
               config_json = excluded.config_json",
            params![
                bridge.bridge_name,
                i32::from(bridge.is_installed),
                i32::from(bridge.is_running),
                bridge.config_json,
            ],
        )?;
        Ok(())
    }

    pub fn list_app_bridges(&self) -> Result<Vec<InstalledAppBridgeRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT bridge_name, is_installed, is_running, config_json
             FROM installed_app_bridges ORDER BY bridge_name ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(InstalledAppBridgeRecord {
                    bridge_name: r.get(0)?,
                    is_installed: r.get::<_, i64>(1)? != 0,
                    is_running: r.get::<_, i64>(2)? != 0,
                    config_json: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 8. security_events
    // -----------------------------------------------------------------------

    pub fn insert_security_event(&self, ev: &SecurityEvent) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let severity = match ev.severity {
            SecuritySeverity::Info => "info",
            SecuritySeverity::Low => "low",
            SecuritySeverity::Medium => "medium",
            SecuritySeverity::High => "high",
            SecuritySeverity::Critical => "critical",
        };
        conn.execute(
            "INSERT INTO security_events (id, severity, source, description, action_taken, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ev.id, severity, ev.source, ev.description, ev.action_taken, ev.created_at],
        )?;
        Ok(())
    }

    pub fn list_security_events(&self, limit: u32) -> Result<Vec<SecurityEvent>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, severity, source, description, action_taken, created_at
             FROM security_events ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                let sev_s: String = r.get(1)?;
                let severity = match sev_s.as_str() {
                    "info" => SecuritySeverity::Info,
                    "low" => SecuritySeverity::Low,
                    "medium" => SecuritySeverity::Medium,
                    "high" => SecuritySeverity::High,
                    _ => SecuritySeverity::Critical,
                };
                Ok(SecurityEvent {
                    id: r.get(0)?,
                    severity,
                    source: r.get(2)?,
                    description: r.get(3)?,
                    action_taken: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // 9. semantic_files + semantic_embeddings
    // -----------------------------------------------------------------------

    pub fn upsert_semantic_file(
        &self,
        file: &SemanticFileRecord,
        model_name: &str,
        vector: &[f32],
    ) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO semantic_files (path, modified_ts, file_type, summary, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
               modified_ts = excluded.modified_ts,
               file_type = excluded.file_type,
               summary = excluded.summary,
               indexed_at = excluded.indexed_at",
            params![file.path, file.modified_ts, file.file_type, file.summary, file.indexed_at],
        )?;

        let blob = encode_f32_vec(vector);
        tx.execute(
            "INSERT INTO semantic_embeddings (path, model_name, dims, vector_blob, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
               model_name = excluded.model_name,
               dims = excluded.dims,
               vector_blob = excluded.vector_blob,
               updated_at = excluded.updated_at",
            params![file.path, model_name, vector.len() as i64, blob, file.indexed_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_semantic_file(&self, path: &str) -> Result<Option<SemanticFileRecord>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let row = conn
            .query_row(
                "SELECT path, modified_ts, file_type, summary, indexed_at
                 FROM semantic_files WHERE path = ?1",
                params![path],
                |r| {
                    Ok(SemanticFileRecord {
                        path: r.get(0)?,
                        modified_ts: r.get(1)?,
                        file_type: r.get(2)?,
                        summary: r.get(3)?,
                        indexed_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn delete_semantic_file(&self, path: &str) -> Result<bool, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let affected = conn.execute("DELETE FROM semantic_files WHERE path = ?1", params![path])?;
        Ok(affected > 0)
    }

    pub fn list_semantic_entries(&self) -> Result<Vec<SemanticIndexedEntry>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT f.path, f.modified_ts, f.file_type, f.summary, f.indexed_at,
                    e.model_name, e.vector_blob
             FROM semantic_files f
             INNER JOIN semantic_embeddings e ON e.path = f.path",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let blob: Vec<u8> = r.get(6)?;
                Ok(SemanticIndexedEntry {
                    file: SemanticFileRecord {
                        path: r.get(0)?,
                        modified_ts: r.get(1)?,
                        file_type: r.get(2)?,
                        summary: r.get(3)?,
                        indexed_at: r.get(4)?,
                    },
                    model_name: r.get(5)?,
                    vector: decode_f32_vec(&blob),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn encode_f32_vec(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn decode_f32_vec(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn wal_mode_all_nine_tables_and_crud() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("state").join("lirai_state.db");
        let db = StateDb::open(&db_path).expect("open db");

        assert_eq!(db.journal_mode().expect("journal mode"), "wal");
        assert!(db.foreign_keys_enabled().expect("foreign keys"));

        let tables = db.list_tables().expect("list tables");
        for required in [
            "os_settings",
            "action_sessions",
            "action_steps",
            "btrfs_snapshots",
            "app_ui_skills",
            "theme_history",
            "installed_app_bridges",
            "security_events",
            "semantic_files",
            "semantic_embeddings",
        ] {
            assert!(
                tables.iter().any(|t| t == required),
                "missing table {required}, found {tables:?}"
            );
        }

        // 1. os_settings
        assert!(db.is_ai_enabled().expect("default ai_enabled"));
        db.set_ai_enabled(false).expect("set ai off");
        assert!(!db.is_ai_enabled().expect("read ai off"));
        assert_eq!(
            db.get_setting("ai_enabled").expect("get setting").as_deref(),
            Some("false")
        );

        // 2. action_sessions & 3. action_steps
        let session = ActionSessionRecord {
            id: "sess-1".to_string(),
            user_intent: "Ubah tema ke senja".to_string(),
            input_mode: "voice".to_string(),
            brain_path: "reflex_local".to_string(),
            security_profile: "daily".to_string(),
            is_tainted: false,
            snapshot_id: Some("tx-1".to_string()),
            status: "running".to_string(),
            created_at: Utc::now().to_rfc3339(),
            finished_at: None,
        };
        db.create_session(&session).expect("create session");
        assert_eq!(
            db.get_session("sess-1").expect("get session").unwrap().user_intent,
            "Ubah tema ke senja"
        );

        let step = ActionStepRecord {
            id: "step-1".to_string(),
            session_id: "sess-1".to_string(),
            step_index: 0,
            control_tier: 1,
            tool_name: "ThemeSet".to_string(),
            ring_level: 2,
            args_json: r#"{"name":"Senja"}"#.to_string(),
            result_json: Some(r#"{"ok":true}"#.to_string()),
            status: "completed".to_string(),
            latency_ms: Some(18),
        };
        db.insert_step(&step).expect("insert step");
        assert_eq!(db.list_steps_for_session("sess-1").expect("steps").len(), 1);

        // 4. btrfs_snapshots
        let snap = BtrfsSnapshotManifest {
            id: "tx-1".to_string(),
            session_id: "sess-1".to_string(),
            subvolume_source: "@home".to_string(),
            snapshot_path: "/.lirai_snapshots/tx_1".to_string(),
            created_paths: vec!["/home/user/new.txt".to_string()],
            modified_paths: vec!["/home/user/doc.md".to_string()],
            created_at: Utc::now().to_rfc3339(),
            is_reverted: false,
            read_only: true,
        };
        db.insert_snapshot(&snap).expect("insert snapshot");
        assert!(db.mark_snapshot_reverted("tx-1").expect("revert snapshot"));
        assert!(db.get_snapshot("tx-1").expect("get snap").unwrap().is_reverted);

        // 5. app_ui_skills
        let s1 = db
            .upsert_app_ui_skill("blender", "export_glb", r#"[{"tool":"KeyTypeOrCombo"}]"#)
            .expect("insert skill");
        assert_eq!(s1.success_count, 1);
        let s2 = db
            .upsert_app_ui_skill("blender", "export_glb", r#"[{"tool":"KeyTypeOrCombo"}]"#)
            .expect("increment skill");
        assert_eq!(s2.success_count, 2);
        assert_eq!(db.find_app_ui_skills("blender").expect("find skill").len(), 1);

        // 6. theme_history
        let tokens = ThemeTokens::default_midnight();
        db.insert_theme_history("theme-1", &tokens, &Utc::now().to_rfc3339())
            .expect("insert theme");
        assert_eq!(db.list_theme_history(10).expect("list themes").len(), 1);

        // 7. installed_app_bridges
        db.upsert_app_bridge(&InstalledAppBridgeRecord {
            bridge_name: "flatpak".to_string(),
            is_installed: true,
            is_running: false,
            config_json: r#"{"remote":"flathub"}"#.to_string(),
        })
        .expect("upsert bridge");
        assert_eq!(db.list_app_bridges().expect("bridges").len(), 1);

        // 8. security_events
        db.insert_security_event(&SecurityEvent {
            id: "sec-1".to_string(),
            severity: SecuritySeverity::High,
            source: "taint".to_string(),
            description: "Blocked read of ~/.ssh while tainted".to_string(),
            action_taken: "denied".to_string(),
            created_at: Utc::now().to_rfc3339(),
        })
        .expect("insert sec event");
        assert_eq!(db.list_security_events(10).expect("list sec").len(), 1);

        // 9. semantic_files + embeddings
        let sf = SemanticFileRecord {
            path: "/home/user/notes/architecture.md".to_string(),
            modified_ts: 1_700_000_000,
            file_type: "md".to_string(),
            summary: Some("Lirai OS BTRFS subvolume design".to_string()),
            indexed_at: Utc::now().to_rfc3339(),
        };
        db.upsert_semantic_file(&sf, "multilingual-e5-small", &[0.25, 0.5, 0.75])
            .expect("upsert semantic");
        let entries = db.list_semantic_entries().expect("list semantic");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].vector, vec![0.25, 0.5, 0.75]);

        // Verify default state DB path targets @lirai_state location
        let default_path = default_state_db_path();
        let normalized = default_path.to_string_lossy().replace('\\', "/");
        assert!(
            normalized.ends_with(".local/share/lirai/state/lirai_state.db")
                || std::env::var("LIRAI_STATE_DB").is_ok()
        );
    }
}
