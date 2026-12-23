//! What every front end (desktop app, command line) needs: opening the local
//! database, building an engine, and the AI settings.

use crate::{
    ai::{claude::Claude, AiProvider},
    backup::{Session, SessionInfo},
    ctx::{Cancel, Ctx, Ui},
    db::Db,
    model::Case,
    orchestrator::Engine,
    platform::{os, HostEnv},
    security::AI_KEY_NAME,
    util::squash,
};
use anyhow::{bail, Result};
use std::sync::{Arc, Mutex};

pub struct App {
    pub env: Arc<HostEnv>,
    pub db: Arc<Db>,
    /// The last diagnosis, so FIX can continue from it.
    last: Mutex<Option<(String, Case)>>,
}

impl App {
    pub fn open() -> Result<App> {
        Self::with_env(HostEnv::detect())
    }
    pub fn with_env(env: HostEnv) -> Result<App> {
        std::fs::create_dir_all(&env.data)?;
        let db = Db::open(&env.data.join("revive.db"))?;
        Ok(App { env: Arc::new(env), db: Arc::new(db), last: Mutex::new(None) })
    }

    fn ai(&self) -> Option<Arc<dyn AiProvider>> {
        let key = os::cred_get(AI_KEY_NAME)?;
        Some(Arc::new(Claude::new(&key, self.db.setting("ai.model")).ok()?))
    }
    pub fn has_ai_key(&self) -> bool {
        os::cred_get(AI_KEY_NAME).is_some()
    }
    pub fn set_ai_key(&self, key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            return os::cred_delete(AI_KEY_NAME);
        }
        if key.len() > 512 || key.contains(char::is_whitespace) {
            bail!("That does not look like an API key.");
        }
        os::cred_set(AI_KEY_NAME, key)
    }

    pub fn engine(&self, ui: Arc<dyn Ui>, cancel: Cancel) -> Engine {
        let ctx = Ctx { env: self.env.clone(), ui, db: self.db.clone(), cancel, session: uuid::Uuid::new_v4().simple().to_string() };
        Engine { ctx, ai: self.ai(), init_secs: self.db.setting("test.init_secs").and_then(|s| s.parse().ok()).filter(|n| (1..=900).contains(n)) }
    }

    pub fn troubleshoot(&self, e: &Engine, query: &str) -> Result<Case> {
        *self.last.lock().unwrap() = None;
        let c = e.troubleshoot(query)?;
        *self.last.lock().unwrap() = Some((squash(query), c.clone()));
        Ok(c)
    }

    /// Continues from the diagnosis just shown for the same words, or makes one first.
    pub fn fix(&self, e: &Engine, query: &str) -> Result<Case> {
        let last = self.last.lock().unwrap().take().filter(|(q, _)| *q == squash(query)).map(|(_, c)| c);
        let mut c = match last {
            Some(c) => c,
            None => e.troubleshoot(query)?,
        };
        e.ctx.cancel.check()?;
        e.fix(&mut c)?;
        Ok(c)
    }

    /// Repair sessions, newest first.
    pub fn sessions(&self) -> Vec<SessionInfo> {
        Session::list(&self.env.data)
    }

    /// The report as shown and copied. It is meant to be passed on, so names,
    /// account folders and keys are removed.
    pub fn report(&self, case_id: &str) -> Result<Option<String>> {
        let clean = crate::security::redact::Redactor::new(&self.env, &[]);
        Ok(self.db.load_case(case_id)?.map(|c| clean.apply(&crate::report::markdown(&c, &[]))))
    }
}
