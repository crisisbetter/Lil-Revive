//! Game adapters: everything REVIVE knows about one particular game. To support a
//! new game, implement [`GameAdapter`] and add it to [`all`]; most methods have
//! generic defaults.

pub mod sims3;
pub mod sims4;
pub mod stardew;

use crate::{
    ctx::Ctx,
    indexer::{self, FsMap},
    model::*,
    mods::ModUnit,
    util::*,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

pub enum Launch {
    Exe(PathBuf),
    Uri(String),
}

pub trait GameAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn matches(&self, game: &GameInstall) -> bool;
    fn user_dirs(&self, ctx: &Ctx, game: &GameInstall) -> Vec<PathBuf> {
        indexer::guess_user_dirs(ctx, game)
    }
    fn main_exe(&self, game: &GameInstall, map: &FsMap) -> Option<PathBuf> {
        game.executable.clone().filter(|p| p.is_file()).or_else(|| indexer::guess_main_exe(map))
    }
    /// Executable names that count as "the game is running". Empty: any program in the install folder.
    fn process_names(&self) -> &'static [&'static str] {
        &[]
    }
    fn launch(&self, game: &GameInstall, exe: Option<&Path>) -> Option<Launch> {
        game.launch_uri.clone().map(Launch::Uri).or_else(|| exe.map(|e| Launch::Exe(e.into())))
    }
    /// Programs this executable opens instead of the game, where the owner has to press Play.
    fn launchers(&self, _exe: Option<&Path>) -> &'static [&'static str] {
        &[]
    }
    /// What to tell the owner if the game turns out to start only on a single
    /// processor core. None: nothing suggests that, so it is not tested.
    fn one_core_advice(&self, _case: &Case) -> Option<&'static str> {
        None
    }
    /// Seconds a healthy start needs, on a slow computer, to finish loading.
    fn init_secs(&self) -> u64 {
        60
    }
    fn diagnose(&self, _ctx: &Ctx, _game: &GameInstall, _map: &FsMap) -> Result<Vec<Evidence>> {
        Ok(vec![])
    }
    fn crash_records(&self, _map: &FsMap, _since: DateTime<Utc>) -> Vec<CrashRecord> {
        vec![]
    }
    fn hypotheses(&self, _case: &Case, _map: &FsMap) -> Vec<Hypothesis> {
        vec![]
    }
    fn mod_units(&self, _case: &Case, _map: &FsMap) -> Vec<ModUnit> {
        vec![]
    }
    /// Files the game rebuilds by itself. Only these may be cleared as caches.
    fn is_regenerable(&self, _map: &FsMap, _path: &Path) -> bool {
        false
    }
    /// Caches that mix content of several mods and must go whenever the set of
    /// active mods changes.
    fn volatile_caches(&self, _map: &FsMap) -> Vec<PathBuf> {
        vec![]
    }
    /// Known-good default files, by template id.
    fn template(&self, _id: &str) -> Option<&'static str> {
        None
    }
    fn user_test(&self, s: SymptomKind) -> String {
        match s {
            SymptomKind::Performance => "Play for about five minutes in the situation that was slow, then quit the game normally.",
            SymptomKind::ModsNotWorking => "Check whether your mods appear in the game, then quit normally.",
            SymptomKind::SaveProblem => "Load the save that had the problem, play for two minutes, save, then quit normally.",
            _ => "Do exactly what made the game fail before. If it keeps working, play five more minutes, then quit normally.",
        }
        .into()
    }
}

pub struct Generic;
impl GameAdapter for Generic {
    fn id(&self) -> &'static str {
        "generic"
    }
    fn matches(&self, _: &GameInstall) -> bool {
        true
    }
}

pub fn all() -> Vec<Box<dyn GameAdapter>> {
    vec![Box::new(sims3::Sims3), Box::new(sims4::Sims4), Box::new(stardew::Stardew), Box::new(Generic)]
}

pub fn select(game: &GameInstall) -> Box<dyn GameAdapter> {
    all().into_iter().find(|a| a.matches(game)).unwrap_or_else(|| Box::new(Generic))
}

/// Files below `dir`, with extension filter, in a stable order.
pub fn files_below(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    walkdir::WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| exts.is_empty() || exts.contains(&ext_lower(p).as_str()))
        .collect()
}

/// Sets of byte-identical files. Hashes only files that share a size.
pub fn duplicates(ctx: &Ctx, files: &[PathBuf]) -> Result<Vec<Vec<PathBuf>>> {
    let mut by_size: std::collections::BTreeMap<u64, Vec<&PathBuf>> = Default::default();
    for f in files {
        by_size.entry(std::fs::metadata(f).map(|m| m.len()).unwrap_or(0)).or_default().push(f);
    }
    let mut out = vec![];
    for (size, group) in by_size {
        if size == 0 || group.len() < 2 {
            continue;
        }
        let mut by_hash: std::collections::BTreeMap<String, Vec<PathBuf>> = Default::default();
        for f in group {
            ctx.cancel.check()?;
            if let Ok(h) = hash_file(f) {
                by_hash.entry(h).or_default().push(f.clone());
            }
        }
        out.extend(by_hash.into_values().filter(|g| g.len() > 1));
    }
    Ok(out)
}

/// Shared rule: isolate mods when mods are installed. How likely that is depends
/// on what else was seen, so callers pass the prior.
pub fn isolate_hypothesis(count: usize, confidence: f32, why: &str) -> Hypothesis {
    Hypothesis {
        cause: "mods.culprit".into(),
        title: "One of the installed mods breaks the game".into(),
        explanation: format!("{count} mods are active. {why}"),
        confidence,
        status: HypothesisStatus::Suspected,
        supports: vec![],
        contradicts: vec![],
        depends_on: vec![],
        actions: vec![RepairAction::new(
            ActionKind::IsolateMods {},
            "Test with all mods off, then narrow down in halves",
            "The game works without the mod(s) that cause the failure",
        )],
    }
}

/// A hypothesis built from every piece of evidence with one of the given codes.
#[allow(clippy::too_many_arguments)]
pub fn from_evidence(case: &Case, codes: &[&str], cause: &str, title: &str, explanation: &str, confidence: f32, kind: impl FnOnce(Vec<PathBuf>) -> ActionKind, expected: &str) -> Option<Hypothesis> {
    let ev: Vec<&Evidence> = case.evidence.iter().filter(|e| codes.contains(&e.code.as_str())).collect();
    if ev.is_empty() {
        return None;
    }
    let mut paths: Vec<PathBuf> = ev.iter().flat_map(|e| e.paths.clone()).collect();
    paths.sort();
    paths.dedup();
    let ids: Vec<String> = ev.iter().map(|e| e.id.clone()).collect();
    let mut a = RepairAction::new(kind(paths), ev.iter().map(|e| e.summary.clone()).collect::<Vec<_>>().join("; "), expected);
    a.evidence = ids.clone();
    Some(Hypothesis {
        cause: cause.into(),
        title: title.into(),
        explanation: explanation.into(),
        confidence,
        status: if ev.iter().any(|e| e.severity == Severity::Problem && e.observed) { HypothesisStatus::Supported } else { HypothesisStatus::Suspected },
        supports: ids,
        contradicts: vec![],
        depends_on: vec![],
        actions: vec![a],
    })
}
