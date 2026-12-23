//! Shared domain types. Everything here is plain data that serialises to JSON,
//! so it can cross the IPC boundary and be stored in the session database.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Store {
    Steam,
    EaApp,
    Epic,
    Ubisoft,
    Gog,
    Xbox,
    Registry,
    Standalone,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GameInstall {
    pub id: String,
    pub name: String,
    pub store: Store,
    pub store_id: Option<String>,
    pub install_dir: PathBuf,
    pub executable: Option<PathBuf>,
    /// Launcher URI (`steam://rungameid/...`) for games that must start through it.
    pub launch_uri: Option<String>,
    pub found_via: Vec<String>,
    /// Launcher manifest (e.g. Steam's appmanifest), used for integrity checks.
    pub manifest: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Problem,
}

/// Something read from the machine. `observed` is false when REVIVE inferred it
/// (for example by scanning raw stack memory) instead of reading it directly.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Evidence {
    pub id: String,
    /// Stable machine-readable code, e.g. `mods.wrong_game`.
    pub code: String,
    pub source: String,
    pub summary: String,
    pub detail: Option<String>,
    pub paths: Vec<PathBuf>,
    pub severity: Severity,
    pub observed: bool,
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Evidence {
    pub fn new(code: &str, source: &str, severity: Severity, summary: impl Into<String>) -> Self {
        Evidence {
            id: String::new(),
            code: code.into(),
            source: source.into(),
            summary: crate::util::plural(&summary.into()),
            detail: None,
            paths: vec![],
            severity,
            observed: true,
            data: serde_json::Value::Null,
        }
    }
    pub fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
    pub fn path(mut self, p: impl Into<PathBuf>) -> Self {
        self.paths.push(p.into());
        self
    }
    pub fn paths(mut self, p: Vec<PathBuf>) -> Self {
        self.paths = p;
        self
    }
    pub fn inferred(mut self) -> Self {
        self.observed = false;
        self
    }
    pub fn data(mut self, d: serde_json::Value) -> Self {
        self.data = d;
        self
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HypothesisStatus {
    /// Plausible, evidence is only circumstantial.
    Suspected,
    /// Direct evidence supports it, not yet proven by a test.
    Supported,
    /// Proven: the failure disappeared when this cause was removed.
    Confirmed,
    /// A test contradicted it.
    Refuted,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Hypothesis {
    /// Stable cause key, e.g. `mods.conflict`; hypotheses with one key merge.
    pub cause: String,
    pub title: String,
    pub explanation: String,
    /// Likelihood that this causes the *reported failure*, 0..1.
    pub confidence: f32,
    pub status: HypothesisStatus,
    pub supports: Vec<String>,
    pub contradicts: Vec<String>,
    /// Causes that should be settled before this one is attempted.
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub actions: Vec<RepairAction>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Touches only files the game regenerates.
    Low,
    /// Reversible change to user or game files.
    Moderate,
    /// Needs separate approval every time.
    High,
}

/// The complete set of things REVIVE can do to a computer. There is no
/// "run command" variant: anything not listed here cannot be executed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    /// Move regenerable cache files into the session quarantine.
    ClearCache { paths: Vec<PathBuf> },
    /// Move mods, saves or configs into the session quarantine.
    Quarantine { paths: Vec<PathBuf> },
    /// Move files to where the game expects them.
    Relocate { from: PathBuf, to: PathBuf },
    /// Write a known-good default file supplied by the game adapter.
    RestoreDefault { path: PathBuf, template: String },
    /// Set one key in an INI-style file.
    SetIniValue { path: PathBuf, section: Option<String>, key: String, value: String },
    /// Replace one exact line in a text configuration file.
    ReplaceLine { path: PathBuf, expected: String, replacement: String },
    /// Remove Windows compatibility-mode overrides for an executable.
    ClearCompatFlags { exe: PathBuf },
    /// Ask the owning launcher to verify/repair its files.
    LauncherVerify { uri: String },
    /// Find the failing mod(s) by controlled batch testing.
    IsolateMods {},
    /// REVIVE cannot do this itself; the owner has to.
    Manual { instructions: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RepairAction {
    pub kind: ActionKind,
    pub reason: String,
    pub evidence: Vec<String>,
    pub expected: String,
    pub risk: Risk,
    pub backup: String,
    pub verification: String,
    pub rollback: String,
}

impl RepairAction {
    /// Builds an action with the risk, backup and rollback text implied by its kind.
    pub fn new(kind: ActionKind, reason: impl Into<String>, expected: impl Into<String>) -> Self {
        use ActionKind::*;
        let saves = match &kind {
            Quarantine { paths } => paths.iter().any(|p| crate::security::policy::is_save(p)),
            Relocate { from: path, .. } | RestoreDefault { path, .. } | SetIniValue { path, .. } | ReplaceLine { path, .. } => crate::security::policy::is_save(path),
            _ => false,
        };
        let (risk, backup, rollback) = match &kind {
            ClearCache { .. } => (Risk::Low, "Moved to quarantine, not deleted", "Move the cache files back"),
            Quarantine { .. } => (Risk::Moderate, "Files are moved intact to quarantine", "Move the files back to their original paths"),
            Relocate { .. } => (Risk::Moderate, "Move is journaled", "Move the file back"),
            RestoreDefault { .. } | SetIniValue { .. } | ReplaceLine { .. } => {
                (Risk::Moderate, "Original file copied and hashed before the edit", "Restore the original file")
            }
            ClearCompatFlags { .. } => (Risk::Moderate, "Registry value recorded before removal", "Write the recorded value back"),
            LauncherVerify { .. } => (Risk::High, "None: the launcher replaces its own files", "Not reversible by REVIVE"),
            IsolateMods {} => (Risk::Moderate, "Mods are moved, never edited or deleted", "Move every mod back"),
            Manual { .. } => (Risk::High, "Not performed by REVIVE", "Not performed by REVIVE"),
        };
        RepairAction {
            kind,
            reason: reason.into(),
            evidence: vec![],
            expected: expected.into(),
            // Saved games cannot be downloaded again, so each change needs a yes.
            risk: if saves { Risk::High } else { risk },
            backup: backup.into(),
            verification: "Launch the game and compare against the failing baseline".into(),
            rollback: rollback.into(),
        }
    }
    pub fn fingerprint(&self) -> String {
        crate::util::sha256_hex(serde_json::to_string(&self.kind).unwrap_or_default().as_bytes())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CrashSignature {
    pub exception: Option<String>,
    pub module: Option<String>,
    pub offset: Option<u64>,
}

impl CrashSignature {
    /// Whether both describe the same failure. Fields only one side knows are
    /// ignored; `None` when there is nothing comparable.
    pub fn same_as(&self, other: &CrashSignature) -> Option<bool> {
        let mut compared = false;
        if let (Some(a), Some(b)) = (&self.exception, &other.exception) {
            compared = true;
            if !a.eq_ignore_ascii_case(b) {
                return Some(false);
            }
        }
        if let (Some(a), Some(b)) = (&self.module, &other.module) {
            compared = true;
            if !a.eq_ignore_ascii_case(b) {
                return Some(false);
            }
            if let (Some(x), Some(y)) = (self.offset, other.offset) {
                if x != y {
                    return Some(false);
                }
            }
        }
        compared.then_some(true)
    }
    pub fn describe(&self) -> String {
        let ex = self.exception.as_deref().unwrap_or("unknown exception");
        match (&self.module, self.offset) {
            (Some(m), Some(o)) => format!("{ex} in {m} at +0x{o:x}"),
            (Some(m), None) => format!("{ex} in {m}"),
            _ => ex.to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CrashRecord {
    pub time: Option<DateTime<Utc>>,
    pub source: String,
    pub signature: CrashSignature,
    pub file: Option<PathBuf>,
    /// Modules whose addresses appear on the crashing thread's stack. This is a
    /// raw scan, not an unwound call stack.
    #[serde(default)]
    pub stack_modules: Vec<String>,
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerificationLevel {
    /// Repair executed, untested.
    Untested = 0,
    /// Game process launches.
    Launches = 1,
    /// Game initialises successfully.
    Initializes = 2,
    /// The previously failing scenario completes.
    ScenarioPasses = 3,
    /// Repeated tests pass.
    Stable = 4,
}

impl VerificationLevel {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Untested => "Level 0: untested",
            Self::Launches => "Level 1: the game process launches",
            Self::Initializes => "Level 2: the game initialises",
            Self::ScenarioPasses => "Level 3: the previously failing scenario completes",
            Self::Stable => "Level 4: repeated tests pass",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SymptomKind {
    Startup,
    Crash,
    Hang,
    Performance,
    ModsNotWorking,
    SaveProblem,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Symptom {
    pub kind: SymptomKind,
    /// The owner's own words, or a description of what REVIVE saw.
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Attempt {
    pub cause: String,
    pub description: String,
    pub outcome: String,
    pub success: bool,
    pub level: VerificationLevel,
    pub rolled_back: bool,
    pub at: DateTime<Utc>,
}

/// Structured state of one investigation; the reasoning engine's memory.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Case {
    pub id: String,
    pub game: GameInstall,
    pub adapter: String,
    pub created: DateTime<Utc>,
    pub symptoms: Vec<Symptom>,
    pub evidence: Vec<Evidence>,
    pub hypotheses: Vec<Hypothesis>,
    pub crashes: Vec<CrashRecord>,
    pub attempts: Vec<Attempt>,
    pub tests: Vec<crate::verify::TestResult>,
    pub blockers: Vec<String>,
    pub level: VerificationLevel,
    pub outcome: Option<Outcome>,
    /// What the console showed and what the owner answered during the repair.
    #[serde(default)]
    pub log: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Resolved,
    /// Changes were made and nothing failed, but the original failure could not be re-tested.
    ImprovedUnverified,
    NothingWrongFound,
    NeedsOwner,
    Unresolved,
    Cancelled,
}

impl Case {
    pub fn new(game: GameInstall, adapter: &str) -> Self {
        Case {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            game,
            adapter: adapter.into(),
            created: Utc::now(),
            symptoms: vec![],
            evidence: vec![],
            hypotheses: vec![],
            crashes: vec![],
            attempts: vec![],
            tests: vec![],
            blockers: vec![],
            level: VerificationLevel::Untested,
            outcome: None,
            log: vec![],
        }
    }
    /// Stores evidence under the next id (E1, E2, ...) and returns that id.
    pub fn add_evidence(&mut self, mut e: Evidence) -> String {
        if let Some(old) = self.evidence.iter().find(|o| o.code == e.code && o.paths == e.paths && o.summary == e.summary) {
            return old.id.clone();
        }
        e.id = format!("E{}", self.evidence.len() + 1);
        let id = e.id.clone();
        self.evidence.push(e);
        id
    }
    pub fn has(&self, code: &str) -> bool {
        self.evidence.iter().any(|e| e.code == code)
    }
    pub fn with_code<'a>(&'a self, code: &'a str) -> impl Iterator<Item = &'a Evidence> + 'a {
        self.evidence.iter().filter(move |e| e.code == code)
    }
}
