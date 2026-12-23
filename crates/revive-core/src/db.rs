//! SQLite store for settings, consent, cases and console history.

use crate::{ctx::ConsoleEvent, model::Case};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::{path::Path, sync::Mutex};

pub struct Db(Mutex<Connection>);

#[derive(serde::Serialize, Clone, Debug)]
pub struct CaseSummary {
    pub id: String,
    pub game: String,
    pub created: String,
    pub outcome: Option<String>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        Self::init(Connection::open(path)?)
    }
    pub fn memory() -> Result<Db> {
        Self::init(Connection::open_in_memory()?)
    }
    fn init(c: Connection) -> Result<Db> {
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        c.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS cases(id TEXT PRIMARY KEY, game TEXT NOT NULL, created TEXT NOT NULL,
                outcome TEXT, json TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY, session TEXT NOT NULL, at TEXT NOT NULL,
                kind TEXT NOT NULL, text TEXT NOT NULL, detail TEXT);
             CREATE INDEX IF NOT EXISTS events_session ON events(session, id);",
        )?;
        Ok(Db(Mutex::new(c)))
    }
    fn c(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn setting(&self, key: &str) -> Option<String> {
        self.c().query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional().ok().flatten()
    }
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.c().execute("INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![key, value])?;
        Ok(())
    }
    pub fn save_case(&self, case: &Case) -> Result<()> {
        let outcome = case.outcome.and_then(|o| serde_json::to_value(o).ok()).and_then(|v| v.as_str().map(String::from));
        self.c().execute(
            "INSERT INTO cases VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET outcome=?4, json=?5",
            params![case.id, case.game.name, case.created.to_rfc3339(), outcome, serde_json::to_string(case)?],
        )?;
        Ok(())
    }
    pub fn load_case(&self, id: &str) -> Result<Option<Case>> {
        let j: Option<String> = self.c().query_row("SELECT json FROM cases WHERE id=?1", [id], |r| r.get(0)).optional()?;
        Ok(j.map(|j| serde_json::from_str(&j)).transpose()?)
    }
    pub fn cases(&self) -> Result<Vec<CaseSummary>> {
        let c = self.c();
        let mut s = c.prepare("SELECT id,game,created,outcome FROM cases ORDER BY created DESC LIMIT 100")?;
        let rows = s.query_map([], |r| Ok(CaseSummary { id: r.get(0)?, game: r.get(1)?, created: r.get(2)?, outcome: r.get(3)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    /// Causes that were confirmed for this game before; a weak prior next time.
    pub fn past_confirmed(&self, game: &str) -> Vec<String> {
        let c = self.c();
        let Ok(mut s) = c.prepare("SELECT json FROM cases WHERE game=?1 AND outcome='resolved' ORDER BY created DESC LIMIT 10") else {
            return vec![];
        };
        let Ok(rows) = s.query_map([game], |r| r.get::<_, String>(0)) else { return vec![] };
        rows.flatten()
            .filter_map(|j| serde_json::from_str::<Case>(&j).ok())
            .flat_map(|c| c.attempts.into_iter().filter(|a| a.success).map(|a| a.cause))
            .collect()
    }
    /// The latest console lines of one run, oldest first.
    pub fn recent_events(&self, session: &str, max: usize) -> Vec<String> {
        let c = self.c();
        let Ok(mut q) = c.prepare("SELECT at,text FROM events WHERE session=?1 ORDER BY id DESC LIMIT ?2") else { return vec![] };
        let mut v: Vec<String> = q
            .query_map(params![session, max as i64], |r| Ok(format!("{} {}", r.get::<_, String>(0)?.get(11..19).unwrap_or(""), r.get::<_, String>(1)?)))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        v.reverse();
        v
    }
    pub fn log_event(&self, session: &str, e: &ConsoleEvent) -> Result<()> {
        let kind = serde_json::to_value(e.kind)?;
        self.c().execute(
            "INSERT INTO events(session,at,kind,text,detail) VALUES(?1,?2,?3,?4,?5)",
            params![session, e.at.to_rfc3339(), kind.as_str(), e.text, e.detail],
        )?;
        Ok(())
    }
}
