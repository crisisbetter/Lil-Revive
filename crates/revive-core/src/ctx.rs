//! Per-operation context: console output, questions to the owner, cancellation.

use crate::{db::Db, platform::HostEnv};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Operation,
    Discovery,
    Finding,
    Hypothesis,
    Decision,
    Modify,
    Backup,
    Test,
    Failure,
    Success,
    Info,
    Ai,
    Report,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ConsoleEvent {
    pub at: DateTime<Utc>,
    pub kind: EventKind,
    pub text: String,
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Consent,
    Approval,
    Choice,
    UserTest,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Question {
    pub id: String,
    pub kind: QuestionKind,
    pub text: String,
    pub detail: Option<String>,
    pub options: Vec<String>,
}

pub trait Ui: Send + Sync {
    fn emit(&self, event: ConsoleEvent);
    /// Blocks until answered. Returns the option index, or None if dismissed or cancelled.
    fn ask(&self, question: Question, cancel: &Cancel) -> Option<usize>;
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled by the owner")
    }
}
impl std::error::Error for Cancelled {}

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst)
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn check(&self) -> anyhow::Result<()> {
        if self.is_cancelled() {
            Err(Cancelled.into())
        } else {
            Ok(())
        }
    }
    /// Sleeps in short slices; returns early with an error on cancellation.
    pub fn sleep(&self, d: Duration) -> anyhow::Result<()> {
        let end = Instant::now() + d;
        while Instant::now() < end {
            self.check()?;
            std::thread::sleep((end - Instant::now()).min(Duration::from_millis(100)));
        }
        self.check()
    }
}

#[derive(Clone)]
pub struct Ctx {
    pub env: Arc<HostEnv>,
    pub ui: Arc<dyn Ui>,
    pub db: Arc<Db>,
    pub cancel: Cancel,
    /// Session id that console output is stored under.
    pub session: String,
}

impl Ctx {
    pub fn say(&self, kind: EventKind, text: impl Into<String>) {
        self.say_with(kind, text, None::<String>)
    }
    pub fn say_with(&self, kind: EventKind, text: impl Into<String>, detail: Option<impl Into<String>>) {
        let e = ConsoleEvent { at: Utc::now(), kind, text: crate::util::plural(&text.into()), detail: detail.map(Into::into) };
        let _ = self.db.log_event(&self.session, &e);
        self.ui.emit(e);
    }
    pub fn ask(&self, kind: QuestionKind, text: impl Into<String>, detail: Option<String>, options: &[&str]) -> Option<usize> {
        let q = Question {
            id: uuid::Uuid::new_v4().simple().to_string(),
            kind,
            text: text.into(),
            detail,
            options: options.iter().map(|s| s.to_string()).collect(),
        };
        let answer = self.ui.ask(q.clone(), &self.cancel);
        let chosen = answer.and_then(|i| q.options.get(i).cloned()).unwrap_or_else(|| "(no answer)".into());
        let _ = self.db.log_event(
            &self.session,
            &ConsoleEvent { at: Utc::now(), kind: EventKind::Info, text: format!("{} -> {}", q.text, chosen), detail: q.detail },
        );
        answer
    }
    /// True only when the owner picked the first option.
    pub fn approve(&self, kind: QuestionKind, text: impl Into<String>, detail: Option<String>, yes: &str, no: &str) -> bool {
        self.ask(kind, text, detail, &[yes, no]) == Some(0)
    }
}
