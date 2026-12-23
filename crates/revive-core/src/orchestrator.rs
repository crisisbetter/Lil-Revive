//! The TROUBLESHOOT and FIX operations.
//!
//! FIX is a loop: pick the most promising untried repair, open a checkpoint,
//! apply it, test, then keep it or roll it back and update the hypotheses.

use crate::{
    adapters::{self, GameAdapter},
    ai::{agent::{Agent, View}, AiProvider},
    backup::{self, Session, SessionInfo},
    crash,
    ctx::{Cancelled, Ctx, EventKind, QuestionKind},
    discovery,
    exec::Executor,
    indexer::{self, FsMap},
    integrity,
    isolation::{ddmin, Search, Verdict},
    model::*,
    mods::ModUnit,
    reason, report,
    security,
    sysdiag,
    util::*,
    verify::{self, Target, TestOutcome, TestPlan, TestResult},
};
use anyhow::{bail, Result};
use chrono::Utc;
use std::{path::PathBuf, sync::Arc};

const MAX_ATTEMPTS: usize = 12;
const MAX_LAUNCHES: usize = 60;
const STABILITY_RUNS: usize = 3;

pub struct Engine {
    pub ctx: Ctx,
    pub ai: Option<Arc<dyn AiProvider>>,
    /// Overrides the adapter's start time, in seconds (setting `test.init_secs`).
    pub init_secs: Option<u64>,
}

struct Work {
    adapter: Box<dyn GameAdapter>,
    map: FsMap,
    exe: Option<PathBuf>,
}

/// What has to work before the problem counts as solved.
enum Scenario {
    /// Reproduced by launching; REVIVE can test it alone.
    Startup { signature: CrashSignature, after: f32 },
    /// Happens during play; the owner has to repeat it.
    Owner { kind: SymptomKind },
}

pub fn parse_symptom(text: &str) -> Option<Symptom> {
    let t = text.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| t.contains(x));
    let kind = if has(&["mod", "custom content", " cc", "package"]) && has(&["not work", "not show", "missing", "don't", "doesn't", "gone", "not load", "won't load"]) && !has(&["crash"]) {
        SymptomKind::ModsNotWorking
    } else if has(&["won't start", "wont start", "not start", "doesn't start", "won't launch", "wont launch", "not launch", "doesn't launch", "won't open", "wont open", "doesn't open", "not open", "on start", "at start", "startup", "on launch", "at launch", "when i launch", "when launching", "when i start", "when starting", "won't run", "boot"]) {
        SymptomKind::Startup
    } else if has(&["save", "error 12", "error 13", "error 16"]) {
        SymptomKind::SaveProblem
    } else if has(&["freez", "hang", "stuck", "not respond"]) {
        SymptomKind::Hang
    } else if has(&["slow", "lag", "fps", "stutter", "performance"]) {
        SymptomKind::Performance
    } else if has(&["crash", "closes", "quits", "error", ".world"]) {
        SymptomKind::Crash
    } else {
        return None;
    };
    Some(Symptom { kind, text: text.trim().to_string() })
}

fn was_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

impl Engine {
    pub fn discover(&self) -> Result<Vec<GameInstall>> {
        if !security::ensure_scan_consent(&self.ctx) {
            bail!("Scanning was not allowed, so nothing was read.");
        }
        self.ctx.say(EventKind::Operation, "Looking for installed games");
        let paths = |k: &str| -> Vec<PathBuf> { self.ctx.db.setting(k).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect() };
        let g = discovery::discover(&self.ctx, &paths("scan.extra"), &paths("scan.exclude"))?;
        self.ctx.db.set_setting("games.cache", &serde_json::to_string(&g)?)?;
        self.ctx.say(EventKind::Discovery, if g.is_empty() { "No installed games were found".into() } else { format!("Found {} game(s): {}", g.len(), g.iter().map(|g| g.name.clone()).collect::<Vec<_>>().join(", ")) });
        Ok(g)
    }

    fn pick_game(&self, query: &str) -> Result<GameInstall> {
        let games = self.discover()?;
        // A pasted folder counts as pointing at the game directly.
        let as_path = PathBuf::from(query.trim().trim_matches('"'));
        if as_path.is_absolute() && as_path.is_dir() {
            if let Some(g) = games.iter().find(|g| is_within(&as_path, &g.install_dir)) {
                return Ok(g.clone());
            }
            if security::policy::is_private(&as_path) || as_path.components().count() < 3 {
                bail!("{} is not a game folder.", as_path.display());
            }
            return Ok(GameInstall { id: sha256_hex(query.as_bytes())[..16].into(), name: file_name(&as_path), store: Store::Standalone, store_id: None, install_dir: as_path, executable: None, launch_uri: None, found_via: vec!["folder given by the owner".into()], manifest: None });
        }
        let hits = discovery::match_query(query, &games);
        match hits.len() {
            0 => bail!("No installed game matches \"{query}\". Type its name as it appears in your launcher, or paste the path of its folder."),
            1 => Ok(hits[0].clone()),
            _ => {
                let opts: Vec<String> = hits.iter().map(|g| format!("{} ({})", g.name, g.install_dir.display())).collect();
                let refs: Vec<&str> = opts.iter().map(String::as_str).collect();
                let i = self.ctx.ask(QuestionKind::Choice, "Which one do you mean?", None, &refs).ok_or(Cancelled)?;
                Ok(hits[i].clone())
            }
        }
    }

    fn work(&self, game: &GameInstall) -> Result<Work> {
        let adapter = adapters::select(game);
        let map = indexer::index(&self.ctx, game, adapter.as_ref())?;
        let exe = adapter.main_exe(game, &map);
        Ok(Work { adapter, map, exe })
    }

    /// Read-only investigation. Returns the case, also stored in the database.
    pub fn troubleshoot(&self, query: &str) -> Result<Case> {
        let ctx = &self.ctx;
        let game = self.pick_game(query)?;
        ctx.say_with(EventKind::Discovery, format!("Examining {}", game.name), Some(format!("{}\nFound via {}", game.install_dir.display(), game.found_via.join(", "))));
        let w = self.work(&game)?;
        ctx.say_with(
            EventKind::Discovery,
            format!("Mapped {} files ({}){}", w.map.install_files, human(w.map.install_bytes), if w.map.truncated { "; the folder is very large, so the map is incomplete" } else { "" }),
            Some(w.map.user_dirs.iter().map(|d| format!("User data: {}", d.display())).chain(w.exe.iter().map(|e| format!("Program: {}", e.display()))).collect::<Vec<_>>().join("\n")).filter(|s| !s.is_empty()),
        );
        let mut case = Case::new(game, w.adapter.id());
        // A sentence like "the sims 3 crashes on startup" also carries the symptom.
        case.symptoms.extend(parse_symptom(query));
        if let Some(s) = case.symptoms.first() {
            ctx.say(EventKind::Info, format!("Reported problem: {}", s.text));
        }
        self.gather(&mut case, &w)?;
        self.think(&mut case, &w);
        if let Some(p) = &self.ai {
            self.consult(p.as_ref(), &mut case, &w)?;
        }
        self.explain(&case);
        ctx.db.save_case(&case)?;
        Ok(case)
    }

    fn gather(&self, case: &mut Case, w: &Work) -> Result<()> {
        let ctx = &self.ctx;
        let exe = w.exe.as_deref();
        let mut ev = vec![];
        ctx.say(EventKind::Operation, "Checking hardware, drivers and Windows components");
        let sys = sysdiag::collect(ctx);
        ev.extend(sysdiag::evidence(ctx, &sys, &case.game, exe));
        let proxies = reason::proxy_dlls(exe);
        if !proxies.is_empty() {
            ev.push(Evidence::new("system.injected_dll", "Game folder", Severity::Info, format!("Third-party DLLs replace Windows components for this game: {}", proxies.iter().map(|p| file_name(p)).collect::<Vec<_>>().join(", "))).paths(proxies));
        }
        ctx.say(EventKind::Operation, "Checking game files and dependencies");
        ev.extend(integrity::check(ctx, &case.game, &w.map, exe)?);
        ctx.say(EventKind::Operation, "Reading crash reports and logs");
        let (crashes, notes) = crash::collect(ctx, &case.game, exe, &w.map, w.adapter.as_ref(), None);
        for n in notes {
            ctx.say(EventKind::Info, n);
        }
        for (sig, n, src) in crash::summarize(&crashes).into_iter().take(5) {
            let stack = crashes.iter().find(|c| c.signature.same_as(&sig) == Some(true) && !c.stack_modules.is_empty()).map(|c| format!("Modules seen on the crashing thread's stack (raw scan): {}", c.stack_modules.join(", ")));
            let mut e = Evidence::new("crash.summary", &src.join(", "), Severity::Problem, format!("{} in the last 60 days: {}", if n == 1 { "1 crash".into() } else { format!("{n} crashes") }, sig.describe()));
            e.detail = crashes.iter().find(|c| c.signature == sig).and_then(|c| c.detail.clone()).into_iter().chain(stack).reduce(|a, b| format!("{a}\n{b}"));
            ev.push(e);
        }
        case.crashes = crashes;
        ev.extend(w.adapter.diagnose(ctx, &case.game, &w.map)?);
        for e in ev {
            let (sev, text, detail) = (e.severity, e.summary.clone(), e.detail.clone());
            let paths = e.paths.iter().take(8).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            let before = case.evidence.len();
            let id = case.add_evidence(e);
            if case.evidence.len() > before {
                let d = [detail.unwrap_or_default(), paths].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
                ctx.say_with(if sev == Severity::Info { EventKind::Info } else { EventKind::Finding }, format!("{id}: {text}"), Some(d).filter(|s| !s.is_empty()));
            }
        }
        Ok(())
    }

    fn think(&self, case: &mut Case, w: &Work) {
        let past = self.ctx.db.past_confirmed(&case.game.name);
        reason::hypothesize(case, &w.map, w.adapter.as_ref(), &past);
    }

    fn consult(&self, p: &dyn AiProvider, case: &mut Case, w: &Work) -> Result<Option<Agent>> {
        let v = View { ctx: &self.ctx, map: &w.map, adapter: w.adapter.as_ref() };
        let r = Agent::open(p, &v, case).and_then(|a| match a {
            None => {
                self.ctx.say(EventKind::Info, "Nothing was sent; continuing with the built-in analysis");
                Ok(None)
            }
            Some(mut a) => {
                self.ctx.say(EventKind::Ai, "Asking the AI to review the evidence");
                let h = a.investigate(&v, case, None)?;
                case.hypotheses.extend(h);
                Ok(Some(a))
            }
        });
        match r {
            Ok(a) => {
                self.think(case, w);
                Ok(a)
            }
            Err(e) if was_cancelled(&e) => Err(e),
            Err(e) => {
                self.ctx.say(EventKind::Info, format!("AI analysis is unavailable ({e:#}); continuing with the built-in analysis"));
                Ok(None)
            }
        }
    }

    fn explain(&self, case: &Case) {
        let ctx = &self.ctx;
        for h in case.hypotheses.iter().filter(|h| h.confidence >= 0.1).take(6) {
            ctx.say_with(
                EventKind::Hypothesis,
                format!("{} ({}, {:.0}%)", h.title, report::status(h.status), h.confidence * 100.0),
                Some(format!("{}{}", h.explanation, if h.supports.is_empty() { String::new() } else { format!("\nEvidence: {}", h.supports.join(", ")) })),
            );
        }
        // "Mods are often to blame" is not a finding: without a symptom or evidence, say so.
        let known = !case.symptoms.is_empty() || !case.crashes.is_empty();
        match case.hypotheses.iter().find(|h| h.confidence >= 0.1 && (known || h.status == HypothesisStatus::Supported)) {
            Some(h) => ctx.say(EventKind::Report, format!("Diagnosis finished. Leading suspect: {}. Nothing has been changed. Press FIX to let REVIVE repair and test.", h.title)),
            None => ctx.say(EventKind::Report, "Diagnosis finished. No defect stands out in the files, logs or system. Press FIX to let REVIVE start the game and watch what happens."),
        }
    }

    /// Repairs and verifies. Always leaves the case with an outcome.
    pub fn fix(&self, case: &mut Case) -> Result<()> {
        let ctx = &self.ctx;
        case.attempts.clear();
        case.tests.clear();
        case.blockers.clear();
        case.level = VerificationLevel::Untested;
        let w = self.work(&case.game)?;
        let game = case.game.clone();
        let t = Target { game: &game, map: &w.map, adapter: w.adapter.as_ref(), exe: w.exe.clone() };
        let mut asked = false;
        while verify::is_running(&t)? {
            ctx.cancel.check()?;
            // A crashed game can linger without a window; the owner cannot close that.
            if asked {
                if ctx.approve(QuestionKind::Approval, format!("Windows still shows {} running, although its window may be gone. End it?", game.name), Some("Anything not saved in the game is lost.".into()), "End it", "Stop here") {
                    verify::shut_down(&t, &mut None);
                    if !verify::is_running(&t)? {
                        break;
                    }
                }
                case.outcome = Some(Outcome::NeedsOwner);
                case.blockers.push("The game is still running. Restart the computer, then try again.".into());
                return self.finish(case, &[]);
            }
            asked = true;
            if !ctx.approve(QuestionKind::Approval, format!("{} is running. Save and close it, then continue.", game.name), None, "It is closed", "Stop here") {
                case.outcome = Some(Outcome::NeedsOwner);
                case.blockers.push("The game has to be closed before it can be repaired.".into());
                return self.finish(case, &[]);
            }
        }
        let mut ex = Executor::new(ctx, &game, &w.map, w.adapter.as_ref())?;
        let mut run = Run { e: self, w: &w, t: &t, launches: 0, tried: vec![], agent: None, asked_ai: false };
        let r = run.repair(case, &mut ex);
        let changes = match r {
            Ok(outcome) => {
                case.outcome = Some(outcome);
                ex.session.commit()?;
                ex.session.changes()
            }
            Err(e) => {
                let cancelled = was_cancelled(&e);
                ctx.say(if cancelled { EventKind::Info } else { EventKind::Failure }, if cancelled { "Stopping. Undoing the changes of this session".into() } else { format!("The repair stopped: {e:#}. Undoing the changes of this session") });
                match ex.session.rollback_all() {
                    Ok(n) => ctx.say(EventKind::Backup, format!("{n} change(s) undone; the game is as it was before")),
                    Err(e) => {
                        ctx.say(EventKind::Failure, format!("{e:#}"));
                        case.blockers.push(format!("{e:#}"));
                    }
                }
                case.level = VerificationLevel::Untested;
                case.outcome = Some(if cancelled { Outcome::Cancelled } else { Outcome::Unresolved });
                if !cancelled {
                    case.blockers.push(format!("{e:#}"));
                }
                vec![]
            }
        };
        self.finish(case, &changes)
    }

    fn finish(&self, case: &mut Case, changes: &[(String, String)]) -> Result<()> {
        let ctx = &self.ctx;
        case.log = ctx.db.recent_events(&ctx.session, 150);
        ctx.db.save_case(case)?;
        let dir = ctx.env.data.join("reports");
        std::fs::create_dir_all(&dir)?;
        let f = dir.join(format!("{}-{}.md", Utc::now().format("%Y%m%d-%H%M%S"), case.id));
        std::fs::write(&f, report::markdown(case, changes))?;
        let level = case.level.describe();
        let (k, t) = match case.outcome {
            Some(Outcome::Resolved) => (EventKind::Success, format!("Resolved. {level}")),
            Some(Outcome::ImprovedUnverified) => (EventKind::Report, format!("Repairs are in place, but it is not confirmed that the original problem is gone. {level}")),
            Some(Outcome::NothingWrongFound) => (EventKind::Report, "The game works in every test REVIVE could make. Nothing was changed".into()),
            Some(Outcome::NeedsOwner) => (EventKind::Report, format!("Waiting for you: {}", case.blockers.join(" "))),
            Some(Outcome::Cancelled) => (EventKind::Report, "Cancelled".into()),
            _ => (EventKind::Failure, format!("Not resolved. {}{}", if changes.is_empty() { "" } else { "Proven defects were repaired and stay repaired, but another cause remains. " }, if case.blockers.is_empty() { "Every reasonable strategy has been tried" } else { "See the report for what is still open" })),
        };
        ctx.say_with(k, t, Some(format!("Report: {}", f.display())));
        Ok(())
    }

    /// Sessions a crash or power loss left half-done.
    pub fn interrupted(&self) -> Vec<SessionInfo> {
        backup::interrupted(&self.ctx.env.data)
    }

    pub fn undo(&self, session: &str) -> Result<usize> {
        let mut s = Session::open(&self.ctx.env.data, session, self.ctx.env.registry.clone())?;
        let n = s.rollback_all()?;
        self.ctx.say(EventKind::Backup, format!("Undid {n} change(s) to {}", s.info.game));
        Ok(n)
    }
}

/// State of one FIX run.
struct Run<'a> {
    e: &'a Engine,
    w: &'a Work,
    t: &'a Target<'a>,
    launches: usize,
    tried: Vec<String>,
    agent: Option<Agent>,
    asked_ai: bool,
}

impl Run<'_> {
    fn ctx(&self) -> &Ctx {
        &self.e.ctx
    }

    fn init(&self) -> u64 {
        self.e.init_secs.unwrap_or_else(|| self.w.adapter.init_secs())
    }

    fn launch(&mut self, case: &mut Case, label: &str, survive: Option<f32>, interactive: bool) -> Result<TestResult> {
        self.launch_with(case, label, survive, interactive, false)
    }

    fn launch_with(&mut self, case: &mut Case, label: &str, survive: Option<f32>, interactive: bool, one_core: bool) -> Result<TestResult> {
        if self.launches >= MAX_LAUNCHES {
            bail!("the limit of {MAX_LAUNCHES} test launches was reached");
        }
        self.launches += 1;
        let init = self.init();
        // EA and Epic games restart themselves through their launcher.
        let handoff = if matches!(self.t.game.store, Store::EaApp | Store::Epic) || !self.t.adapter.launchers(self.t.exe.as_deref()).is_empty() { init.min(30) } else { init.min(6) };
        let mut p = TestPlan::startup(init, handoff);
        p.interactive = interactive;
        p.one_core = one_core;
        if let Some(s) = survive {
            p.survive = p.survive.max(std::time::Duration::from_secs_f32(s));
        }
        let r = verify::run(&self.e.ctx, self.t, &p, label)?;
        case.tests.push(r.clone());
        Ok(r)
    }

    fn repair(&mut self, case: &mut Case, ex: &mut Executor) -> Result<Outcome> {
        // The owner already said that it fails during play, and each start of this game
        // needs the owner. A test that only shows that it opens would waste their time.
        if let Some(kind) = case.symptoms.iter().map(|s| s.kind).find(|k| *k != SymptomKind::Startup) {
            if !self.t.adapter.launchers(self.t.exe.as_deref()).is_empty() {
                self.e.think(case, self.w);
                return self.owner_loop(case, ex, kind);
            }
        }
        let base = self.launch(case, "Baseline test", None, false)?;
        case.level = base.level;
        if base.outcome == TestOutcome::NeverStarted {
            // Often the reason itself: a missing DLL or damaged program file.
            let known = case.hypotheses.iter().any(|h| h.confidence >= 0.5 && h.status == HypothesisStatus::Supported);
            if !known {
                case.blockers.push(format!("The game {}.", base.describe()));
                return Ok(Outcome::NeedsOwner);
            }
        }
        let scenario = if base.failed() || base.outcome == TestOutcome::NeverStarted {
            case.crashes.splice(0..0, base.crashes.clone());
            let id = case.add_evidence(Evidence::new("test.baseline", "Launch test", Severity::Problem, format!("Reproduced: the game {}", base.describe())));
            if !case.symptoms.iter().any(|s| s.kind == SymptomKind::Startup) {
                case.symptoms.push(Symptom { kind: SymptomKind::Startup, text: format!("The game {}", base.describe()) });
            }
            self.ctx().say(EventKind::Finding, format!("{id}: The failure is reproducible, so every repair can be tested against it"));
            Scenario::Startup { signature: base.signature.clone(), after: base.seconds }
        } else {
            match self.owner_scenario(case)? {
                Some(s) => s,
                None => return self.housekeeping(case, ex),
            }
        };
        self.e.think(case, self.w);
        match scenario {
            Scenario::Startup { signature, after } => {
                if self.works_on_one_core(case, after)? {
                    return Ok(Outcome::NeedsOwner);
                }
                self.startup_loop(case, ex, signature, after)
            }
            Scenario::Owner { kind } => self.owner_loop(case, ex, kind),
        }
    }

    /// Some games fail on processors with two kinds of cores. One start on a single
    /// core proves or excludes that before any file is touched.
    fn works_on_one_core(&mut self, case: &mut Case, after: f32) -> Result<bool> {
        let Some(advice) = self.w.adapter.one_core_advice(case) else { return Ok(false) };
        self.ctx().say(EventKind::Decision, "Testing first whether the processor is the cause: one start limited to a single core. Nothing is changed");
        let r = self.launch_with(case, "Test on one processor core", Some(after * 2.0), false, true)?;
        if r.outcome != TestOutcome::Survived || r.level < VerificationLevel::Initializes {
            self.ctx().say(EventKind::Finding, "The game also fails on one core, so the processor is not the only cause. Continuing");
            return Ok(false);
        }
        let id = case.add_evidence(Evidence::new("test.one_core", "Launch test", Severity::Problem, "The game fails on all processor cores and starts on a single one"));
        self.ctx().say(EventKind::Finding, format!("{id}: Cause found: the game fails on all processor cores and starts on a single one. Your mods and saves were not touched"));
        case.blockers.push(advice.into());
        Ok(true)
    }

    /// The game starts, so find out what fails. None: the owner sees no problem.
    fn owner_scenario(&mut self, case: &mut Case) -> Result<Option<Scenario>> {
        if let Some(s) = case.symptoms.iter().find(|s| s.kind != SymptomKind::Startup) {
            return Ok(Some(Scenario::Owner { kind: s.kind }));
        }
        if case.symptoms.iter().any(|s| s.kind == SymptomKind::Startup) {
            self.ctx().say(EventKind::Info, "The game started this time. Repeating the test, because the failure may be intermittent");
            for i in 2..=STABILITY_RUNS {
                let r = self.launch(case, &format!("Start test {i} of {STABILITY_RUNS}"), None, false)?;
                if r.failed() {
                    case.crashes.splice(0..0, r.crashes.clone());
                    return Ok(Some(Scenario::Startup { signature: r.signature.clone(), after: r.seconds }));
                }
            }
        }
        let kinds = [
            (SymptomKind::Crash, "It crashes while playing"),
            (SymptomKind::Hang, "It freezes while playing"),
            (SymptomKind::SaveProblem, "Loading or saving fails"),
            (SymptomKind::ModsNotWorking, "Mods or custom content are missing"),
            (SymptomKind::Performance, "It runs badly"),
        ];
        let mut opts: Vec<&str> = kinds.iter().map(|k| k.1).collect();
        opts.push("Nothing, it works");
        let a = self.ctx().ask(QuestionKind::Choice, "The game starts correctly. What goes wrong when you play?", None, &opts);
        self.ctx().cancel.check()?;
        Ok(a.and_then(|i| kinds.get(i)).map(|(k, t)| {
            case.symptoms = vec![Symptom { kind: *k, text: t.to_string() }];
            Scenario::Owner { kind: *k }
        }))
    }

    /// No failure to chase: repair only what is demonstrably broken.
    fn housekeeping(&mut self, case: &mut Case, ex: &mut Executor) -> Result<Outcome> {
        self.e.think(case, self.w);
        let mut done = self.apply_supported(case, ex, true)?;
        done.extend(self.apply_supported(case, ex, false)?);
        if done.is_empty() {
            return Ok(Outcome::NothingWrongFound);
        }
        let r = self.launch(case, "Check after repairs", None, false)?;
        if r.outcome != TestOutcome::Survived {
            self.undo_to(ex, 0)?;
            self.record(case, &done.join(", "), "repairs without a failure to test", &r.describe(), false, r.level, true);
            return Ok(Outcome::NothingWrongFound);
        }
        case.level = r.level;
        self.record(case, &done.join(", "), "Repaired defects found in the files", "the game still starts", true, r.level, false);
        Ok(Outcome::ImprovedUnverified)
    }

    fn startup_loop(&mut self, case: &mut Case, ex: &mut Executor, mut signature: CrashSignature, mut after: f32) -> Result<Outcome> {
        for _ in 0..MAX_ATTEMPTS {
            self.ctx().cancel.check()?;
            let Some((h, a)) = self.choose(case)? else { break };
            let checkpoint = ex.session.checkpoint();
            if matches!(a.kind, ActionKind::IsolateMods {}) {
                let sig = signature.clone();
                let survive = after * 2.0;
                match self.isolate(case, ex, &h, |run, case, label| {
                    let r = run.launch(case, label, Some(survive), false)?;
                    Ok((verdict(&r, &sig), r))
                })? {
                    Some(r) => return self.stabilise(case, ex, &h, r, survive),
                    None => continue,
                }
            }
            if !self.apply(case, ex, &h, &a)? {
                continue;
            }
            let r = self.launch(case, &format!("Test after: {}", h.title), Some(after * 2.0), false)?;
            match verdict(&r, &signature) {
                Verdict::Pass => return self.stabilise(case, ex, &h, r, after * 2.0),
                Verdict::Fail if Self::is_proven(case, &h) && a.risk != Risk::High => {
                    self.keep(case, std::slice::from_ref(&h.cause));
                    self.settle(case, &h.cause, HypothesisStatus::Refuted, 0.05);
                }
                Verdict::Fail => {
                    self.undo_to(ex, checkpoint)?;
                    self.reject(case, &h, &a, &r, true);
                }
                Verdict::Unresolved if r.outcome == TestOutcome::NeverStarted => {
                    self.undo_to(ex, checkpoint)?;
                    case.blockers.push(format!("The game {}.", r.describe()));
                    return Ok(Outcome::NeedsOwner);
                }
                Verdict::Unresolved => {
                    // A different failure further in means this one is gone.
                    if r.seconds > after + 1.0 || r.level > case.level {
                        self.ctx().say(EventKind::Decision, format!("The first failure is gone, but another one appeared: the game {}. Keeping this repair and continuing", r.describe()));
                        self.record(case, &h.cause, &h.title, &format!("cleared the first failure; next: the game {}", r.describe()), true, r.level, false);
                        self.settle(case, &h.cause, HypothesisStatus::Confirmed, 1.0);
                        case.level = r.level;
                        case.crashes.splice(0..0, r.crashes.clone());
                        signature = r.signature.clone();
                        after = r.seconds;
                        self.e.think(case, self.w);
                    } else {
                        self.ctx().say(EventKind::Decision, "This made things worse or changed the failure without progress, so it is undone");
                        self.undo_to(ex, checkpoint)?;
                        self.reject(case, &h, &a, &r, true);
                    }
                }
            }
            self.consult_after_failure(case)?;
        }
        Ok(self.give_up(case))
    }

    /// Repeats the passing test until the result can be called stable.
    fn stabilise(&mut self, case: &mut Case, ex: &mut Executor, h: &Hypothesis, first: TestResult, survive: f32) -> Result<Outcome> {
        if first.level < VerificationLevel::Initializes {
            // It ran, but this system gave no sign of a working window.
            case.level = first.level;
            self.record(case, &h.cause, &h.title, "the game keeps running, but initialisation could not be confirmed", true, first.level, false);
            case.blockers.push("REVIVE could not confirm that the game finished loading. Please check it yourself.".into());
            return Ok(Outcome::ImprovedUnverified);
        }
        case.level = VerificationLevel::ScenarioPasses;
        self.ctx().say(EventKind::Success, format!("The failing scenario now passes. {}. Repeating the test to see whether it stays that way", case.level.describe()));
        for i in 2..=STABILITY_RUNS {
            let r = self.launch(case, &format!("Stability test {i} of {STABILITY_RUNS}"), Some(survive), false)?;
            if r.outcome != TestOutcome::Survived {
                case.level = r.level;
                self.record(case, &h.cause, &h.title, &format!("worked once, then the game {}", r.describe()), false, r.level, false);
                case.blockers.push(format!("The failure is intermittent: after \"{}\" the game worked once and then {}. The change is still in place and can be undone from the menu.", h.title, r.describe()));
                let _ = ex;
                return Ok(Outcome::Unresolved);
            }
        }
        case.level = VerificationLevel::Stable;
        self.settle(case, &h.cause, HypothesisStatus::Confirmed, 1.0);
        self.record(case, &h.cause, &h.title, &format!("the game passed {STABILITY_RUNS} start tests in a row"), true, case.level, false);
        Ok(Outcome::Resolved)
    }

    fn owner_loop(&mut self, case: &mut Case, ex: &mut Executor, kind: SymptomKind) -> Result<Outcome> {
        self.ctx().say(EventKind::Decision, "This problem shows only while playing, so I repair first and then ask you to repeat what failed. To spare you many tests, well-supported repairs are made together");
        let proven = self.apply_supported(case, ex, true)?;
        let kept = ex.session.checkpoint();
        let mut batch = proven.clone();
        batch.extend(self.apply_supported(case, ex, false)?);
        batch.extend(self.apply_cheap(case, ex)?);
        if !batch.is_empty() {
            match self.owner_test(case, kind, "Test after repairs")? {
                None => return self.unverified(case, &batch),
                Some((Verdict::Pass, r)) => return Ok(self.owner_success(case, &batch, r)),
                Some((_, r)) => {
                    self.undo_to(ex, kept)?;
                    self.keep(case, &proven);
                    let rest: Vec<String> = batch.iter().filter(|c| !proven.contains(c)).cloned().collect();
                    if !rest.is_empty() {
                        self.record(case, &rest.join(", "), "Combined repairs", &r.describe(), false, r.level, true);
                    }
                    for c in &batch {
                        self.settle(case, c, HypothesisStatus::Refuted, 0.05);
                    }
                    case.crashes.splice(0..0, r.crashes.clone());
                    self.e.think(case, self.w);
                    self.consult_after_failure(case)?;
                }
            }
        }
        for _ in 0..MAX_ATTEMPTS {
            self.ctx().cancel.check()?;
            let Some((h, a)) = self.choose(case)? else { break };
            let checkpoint = ex.session.checkpoint();
            if matches!(a.kind, ActionKind::IsolateMods {}) {
                let n = self.w.adapter.mod_units(case, &self.w.map).len();
                let tests = search_tests(n);
                if !self.ctx().approve(QuestionKind::Approval, format!("Finding the faulty mod among {n} needs about {tests} rounds. In each one REVIVE starts the game with some mods off and you try to repeat the problem. Start?"), Some("Mods are only moved, never deleted, and every one goes back afterwards except the culprit.".into()), "Start the search", "Skip") {
                    self.ctx().cancel.check()?;
                    self.tried.push(a.fingerprint());
                    case.blockers.push(format!("Not tested: whether one of {n} mods causes the problem."));
                    continue;
                }
                match self.isolate(case, ex, &h, |run, case, label| match run.owner_test(case, kind, label)? {
                    Some(v) => Ok(v),
                    None => bail!("the test was not carried out"),
                })? {
                    Some(r) => return Ok(self.owner_success(case, &[h.cause.clone()], r)),
                    None => continue,
                }
            }
            if !self.apply(case, ex, &h, &a)? {
                continue;
            }
            match self.owner_test(case, kind, &format!("Test after: {}", h.title))? {
                None => return self.unverified(case, &[h.cause.clone()]),
                Some((Verdict::Pass, r)) => return Ok(self.owner_success(case, &[h.cause.clone()], r)),
                Some((_, r)) => {
                    self.undo_to(ex, checkpoint)?;
                    self.reject(case, &h, &a, &r, false);
                    self.consult_after_failure(case)?;
                }
            }
        }
        Ok(self.give_up(case))
    }

    fn unverified(&mut self, case: &mut Case, causes: &[String]) -> Result<Outcome> {
        self.record(case, &causes.join(", "), "Repairs made", "not tested by you yet", true, case.level, false);
        case.blockers.push("The repairs are in place, but the original problem was not tested again.".into());
        Ok(Outcome::ImprovedUnverified)
    }

    fn owner_success(&mut self, case: &mut Case, causes: &[String], r: TestResult) -> Outcome {
        case.level = VerificationLevel::ScenarioPasses;
        // A batch proves that one of its repairs mattered, not which one.
        if let [only] = causes {
            self.settle(case, only, HypothesisStatus::Confirmed, 1.0);
        }
        self.record(case, &causes.join(", "), "Repair confirmed by your test", &r.describe(), true, case.level, false);
        Outcome::Resolved
    }

    /// The owner repeats the failing situation while REVIVE watches the process.
    fn owner_test(&mut self, case: &mut Case, kind: SymptomKind, label: &str) -> Result<Option<(Verdict, TestResult)>> {
        let steps = self.w.adapter.user_test(kind);
        if !self.ctx().approve(QuestionKind::UserTest, "Ready for a short test? REVIVE starts the game and watches it.", Some(steps.clone()), "Start the game", "Not now") {
            self.ctx().cancel.check()?;
            return Ok(None);
        }
        self.ctx().say(EventKind::Test, format!("Your part: {steps}"));
        let r = self.launch(case, label, None, true)?;
        match r.outcome {
            TestOutcome::Crashed | TestOutcome::Hung => return Ok(Some((Verdict::Fail, r))),
            TestOutcome::NeverStarted => return Ok(None),
            _ => {}
        }
        // The process ended normally; only the owner saw whether it behaved.
        Ok(match self.ctx().ask(QuestionKind::UserTest, "The game closed normally. Did the problem come back?", None, &["No, it works now", "Yes, same problem", "I could not test it"]) {
            Some(0) => Some((Verdict::Pass, r)),
            Some(1) => Some((Verdict::Fail, r)),
            _ => {
                self.ctx().cancel.check()?;
                None
            }
        })
    }

    /// Whether the repaired thing was shown to be broken, whatever else is wrong.
    fn is_proven(case: &Case, h: &Hypothesis) -> bool {
        h.status == HypothesisStatus::Supported && case.evidence.iter().any(|e| e.severity == Severity::Problem && h.supports.contains(&e.id))
    }

    /// A damaged file stays repaired even if the game has another problem as well.
    fn keep(&self, case: &mut Case, causes: &[String]) {
        let titles: Vec<String> = case.hypotheses.iter().filter(|h| causes.contains(&h.cause)).map(|h| h.title.clone()).collect();
        if titles.is_empty() {
            return;
        }
        self.ctx().say(EventKind::Decision, format!("The problem has another cause as well. These defects were real, so they stay repaired: {}", titles.join(", ")));
        self.record(case, &causes.join(", "), &titles.join(", "), "the defect is repaired, but the problem has another cause", true, case.level, false);
    }

    /// Applies every reversible repair backed by direct evidence: first the proven
    /// defects, then (`proven` false) the rest.
    fn apply_supported(&mut self, case: &mut Case, ex: &mut Executor, proven: bool) -> Result<Vec<String>> {
        let mut done = vec![];
        let chosen: Vec<Hypothesis> = case.hypotheses.iter().filter(|h| (h.confidence >= 0.12 && h.status == HypothesisStatus::Supported || h.confidence >= 0.5) && Self::is_proven(case, h) == proven).cloned().collect();
        for h in &chosen {
            for a in &h.actions {
                if matches!(a.kind, ActionKind::Manual { .. } | ActionKind::IsolateMods {}) || a.risk == Risk::High || self.tried.contains(&a.fingerprint()) {
                    continue;
                }
                if self.apply(case, ex, h, a)? && !done.contains(&h.cause) {
                    done.push(h.cause.clone());
                }
            }
        }
        Ok(done)
    }

    /// Low-risk repairs worth trying together, because each test costs the owner a
    /// session. They are undone if they do not help.
    fn apply_cheap(&mut self, case: &mut Case, ex: &mut Executor) -> Result<Vec<String>> {
        let mut done = vec![];
        let chosen: Vec<Hypothesis> = case.hypotheses.iter().filter(|h| h.status == HypothesisStatus::Suspected && h.confidence >= 0.15).cloned().collect();
        for h in &chosen {
            for a in h.actions.iter().filter(|a| a.risk == Risk::Low && !matches!(a.kind, ActionKind::Manual { .. } | ActionKind::IsolateMods {})) {
                if !self.tried.contains(&a.fingerprint()) && self.apply(case, ex, h, a)? && !done.contains(&h.cause) {
                    done.push(h.cause.clone());
                }
            }
        }
        Ok(done)
    }

    fn choose(&mut self, case: &Case) -> Result<Option<(Hypothesis, RepairAction)>> {
        Ok(reason::next_action(case, &self.tried).map(|(h, a)| (case.hypotheses[h].clone(), case.hypotheses[h].actions[a].clone())))
    }

    /// Carries out one action after approval. False: skipped or failed (and undone).
    fn apply(&mut self, case: &mut Case, ex: &mut Executor, h: &Hypothesis, a: &RepairAction) -> Result<bool> {
        self.tried.push(a.fingerprint());
        let ctx = &self.e.ctx;
        ctx.say_with(
            EventKind::Decision,
            format!("Trying: {} ({:.0}%)", h.title, h.confidence * 100.0),
            Some(format!("Why: {}\nExpected: {}\nRisk: {:?}\nBackup: {}\nCheck: {}\nUndo: {}", a.reason, a.expected, a.risk, a.backup, a.verification, a.rollback)),
        );
        if let ActionKind::Manual { instructions } = &a.kind {
            let ok = ctx.approve(QuestionKind::Approval, instructions.clone(), Some(format!("{}. {}", h.title, h.explanation)), "Done, test again", "Skip this");
            ctx.cancel.check()?;
            if !ok {
                case.blockers.push(format!("{}: {instructions}", h.title));
            }
            return Ok(ok);
        }
        if a.risk == Risk::High {
            let ok = ctx.approve(QuestionKind::Approval, format!("{}. Allow this?", match &a.kind { ActionKind::LauncherVerify { .. } => "Steam will check the game's files and download replacements for damaged ones", _ => a.reason.as_str() }), Some(format!("Expected: {}\nUndo: {}", a.expected, a.rollback)), "Allow", "Skip this");
            ctx.cancel.check()?;
            if !ok {
                case.blockers.push(format!("Not allowed: {}", h.title));
                return Ok(false);
            }
        }
        let cp = ex.session.checkpoint();
        if let Err(e) = ex.execute(a) {
            if was_cancelled(&e) {
                return Err(e);
            }
            ctx.say(EventKind::Failure, format!("Could not do this: {e:#}"));
            self.undo_to(ex, cp)?;
            case.blockers.push(format!("{}: {e:#}", h.title));
            return Ok(false);
        }
        if matches!(a.kind, ActionKind::LauncherVerify { .. }) && !ctx.approve(QuestionKind::Approval, "Continue when Steam has finished checking the files.", None, "It has finished", "Stop waiting") {
            ctx.cancel.check()?;
            return Ok(false);
        }
        Ok(true)
    }

    fn undo_to(&self, ex: &mut Executor, cp: usize) -> Result<()> {
        let n = ex.session.rollback_to(cp)?;
        if n > 0 {
            self.ctx().say(EventKind::Backup, format!("Undid {n} change(s)"));
        }
        Ok(())
    }

    fn settle(&self, case: &mut Case, cause: &str, s: HypothesisStatus, c: f32) {
        if let Some(h) = case.hypotheses.iter_mut().find(|h| h.cause == cause) {
            h.status = s;
            h.confidence = c;
        }
    }

    fn reject(&self, case: &mut Case, h: &Hypothesis, a: &RepairAction, r: &TestResult, same_failure: bool) {
        let id = case.add_evidence(Evidence::new("test.failed", "Repair test", Severity::Info, format!("After \"{}\" the game still {}", h.title, r.describe())));
        let more = h.actions.iter().any(|x| x.kind != a.kind && !self.tried.contains(&x.fingerprint()));
        if let Some(x) = case.hypotheses.iter_mut().find(|x| x.cause == h.cause) {
            x.contradicts.push(id);
            if more {
                x.confidence *= 0.5;
            } else {
                x.status = HypothesisStatus::Refuted;
                x.confidence = 0.05;
            }
        }
        self.ctx().say(EventKind::Failure, format!("That was not it: the game still {}{}", r.describe(), if same_failure { ". Updating the diagnosis" } else { "" }));
        self.record(case, &h.cause, &h.title, &format!("the game still {}", r.describe()), false, r.level, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn record(&self, case: &mut Case, cause: &str, what: &str, outcome: &str, success: bool, level: VerificationLevel, rolled_back: bool) {
        case.attempts.push(Attempt { cause: cause.into(), description: what.into(), outcome: outcome.into(), success, level, rolled_back, at: Utc::now() });
        let _ = self.e.ctx.db.save_case(case);
    }

    /// Lets the AI look again once the obvious repairs have failed.
    fn consult_after_failure(&mut self, case: &mut Case) -> Result<()> {
        let Some(p) = self.e.ai.clone() else { return Ok(()) };
        let failed = case.attempts.iter().filter(|a| !a.success).count();
        if failed < 2 || self.asked_ai || reason::next_action(case, &self.tried).is_some_and(|(h, _)| case.hypotheses[h].confidence > 0.5) {
            return Ok(());
        }
        self.asked_ai = true;
        self.agent = self.e.consult(p.as_ref(), case, self.w)?;
        Ok(())
    }

    fn give_up(&self, case: &mut Case) -> Outcome {
        if case.blockers.is_empty() { Outcome::Unresolved } else { Outcome::NeedsOwner }
    }

    /// Finds the failing mods. Some(result): the failure is gone, with the culprits
    /// in quarantine and everything else back in place.
    fn isolate(&mut self, case: &mut Case, ex: &mut Executor, h: &Hypothesis, mut test: impl FnMut(&mut Self, &mut Case, &str) -> Result<(Verdict, TestResult)>) -> Result<Option<TestResult>> {
        self.tried.push(RepairAction::new(ActionKind::IsolateMods {}, "", "").fingerprint());
        let mut units: Vec<ModUnit> = self.w.adapter.mod_units(case, &self.w.map).into_iter().filter(|u| u.path.exists()).collect();
        // Suspects first, so the first half usually contains the culprit.
        units.sort_by(|a, b| b.suspicion.total_cmp(&a.suspicion));
        if units.is_empty() {
            return Ok(None);
        }
        let start = ex.session.checkpoint();
        self.ctx().say_with(EventKind::Decision, format!("Testing without mods: all {} are moved aside for one run", units.len()), Some("If the game still fails, mods are not the cause and every one goes straight back"));
        let mut sw = Switch { off: vec![None; units.len()], first: true };
        sw.set(ex, &units, &[])?;
        let (v, r) = test(self, case, "Test without mods")?;
        if v != Verdict::Pass {
            self.undo_to(ex, start)?;
            let a = h.actions[0].clone();
            self.reject(case, h, &a, &r, true);
            return Ok(None);
        }
        self.ctx().say(EventKind::Finding, "Without mods the game works, so at least one mod is responsible. Narrowing it down");
        let mut active: Vec<usize> = (0..units.len()).collect();
        let mut culprits: Vec<usize> = vec![];
        let mut budget = MAX_LAUNCHES.saturating_sub(self.launches + 8);
        let (mut round, about) = (1, search_tests(units.len()));
        let last = loop {
            let known = active.clone();
            let Search::Found { set, minimal } = ddmin(known, &mut budget, |on| {
                let label = format!("Test with {} of {} mods", on.len(), units.len());
                // Switch dependencies on as well, or the test would fail for the wrong reason.
                let mut want: Vec<usize> = on.to_vec();
                let mut i = 0;
                while i < want.len() {
                    for q in &units[want[i]].requires {
                        if let Some(d) = units.iter().position(|u| &u.path.display().to_string() == q) {
                            if !want.contains(&d) && !culprits.contains(&d) {
                                want.push(d);
                            }
                        }
                    }
                    i += 1;
                }
                sw.set(ex, &units, &want)?;
                round += 1;
                let step = if round <= about { format!("Round {round} of about {about}") } else { format!("Round {round}. More than one mod is involved, so this takes longer") };
                self.ctx().say(EventKind::Decision, format!("{step}: {} mods on, {} off", want.len(), units.len() - want.len()));
                let v = test(self, case, &label)?.0;
                self.ctx().say(
                    EventKind::Finding,
                    match v {
                        Verdict::Fail => format!("The problem came back, so a faulty mod is among these {}", want.len()),
                        Verdict::Pass => format!("No problem with these {}, so the search moves on to the others", want.len()),
                        Verdict::Unresolved => "The game failed in a different way, so this round does not count".into(),
                    },
                );
                Ok(v)
            })?;
            let names: Vec<&str> = set.iter().map(|i| units[*i].name.as_str()).collect();
            if !minimal {
                self.ctx().say(EventKind::Failure, format!("The test limit was reached with {} mods still suspected", set.len()));
                self.undo_to(ex, start)?;
                case.blockers.push(format!("The failure comes from one of these mods: {}", names.join(", ")));
                return Ok(None);
            }
            // Breaking up a minimal failing group needs only one member removed;
            // take the most suspicious, and the newest among equals.
            let bad = *set.iter().max_by(|a, b| units[**a].suspicion.total_cmp(&units[**b].suspicion).then_with(|| unit_time(&units[**a], &sw, **a).cmp(&unit_time(&units[**b], &sw, **b)))).unwrap();
            if set.len() == 1 {
                self.ctx().say(EventKind::Finding, format!("{} makes the game fail even when it is the only mod", names[0]));
            } else {
                self.ctx().say(EventKind::Finding, format!("These mods only fail together: {}. Setting {} aside resolves the conflict", names.join(" and "), units[bad].name));
            }
            case.add_evidence(Evidence::new("test.culprit", "Mod isolation", Severity::Problem, if set.len() == 1 { format!("{} causes the failure by itself", names[0]) } else { format!("The failure needs these mods together: {}", names.join(", ")) }).paths(set.iter().map(|i| units[*i].path.clone()).collect()));
            culprits.push(bad);
            active.retain(|i| *i != bad);
            sw.set(ex, &units, &active)?;
            let (v, r) = test(self, case, "Test with every other mod switched back on")?;
            match v {
                Verdict::Pass => break r,
                Verdict::Fail if !active.is_empty() && budget > 0 => {
                    self.ctx().say(EventKind::Finding, "Another mod causes the same failure; continuing the search");
                }
                _ => {
                    self.undo_to(ex, start)?;
                    self.reject(case, h, &h.actions[0].clone(), &r, true);
                    return Ok(None);
                }
            }
        };
        self.ctx().say_with(
            EventKind::Decision,
            format!("Left switched off: {}. All other mods are back in place", culprits.iter().map(|i| units[*i].name.clone()).collect::<Vec<_>>().join(", ")),
            Some(culprits.iter().filter_map(|i| sw.off[*i].as_ref()).map(|p| format!("Kept at {}", p.display())).collect::<Vec<_>>().join("\n")),
        );
        Ok(Some(last))
    }
}

/// Rounds needed when one mod is to blame: without mods, halving, that mod alone,
/// and everything else switched back on.
fn search_tests(mods: usize) -> usize {
    3 + (mods as f32).log2().ceil() as usize
}

fn unit_time(u: &ModUnit, sw: &Switch, i: usize) -> Option<chrono::DateTime<Utc>> {
    mtime(sw.off[i].as_ref().unwrap_or(&u.path))
}

fn verdict(r: &TestResult, original: &CrashSignature) -> Verdict {
    match r.outcome {
        TestOutcome::Survived => Verdict::Pass,
        TestOutcome::NeverStarted => Verdict::Unresolved,
        _ => match r.signature.same_as(original) {
            Some(false) => Verdict::Unresolved,
            _ => Verdict::Fail,
        },
    }
}

/// Switches mods on and off by moving them; tracks where each one is.
struct Switch {
    off: Vec<Option<PathBuf>>,
    first: bool,
}

impl Switch {
    fn set(&mut self, ex: &mut Executor, units: &[ModUnit], on: &[usize]) -> Result<()> {
        ex.ctx.cancel.check()?;
        let folder = ex.map.user_dirs.first().unwrap_or(&ex.map.install_dir).clone();
        let folder = if units.iter().all(|u| is_within(&u.path, &folder)) { folder } else { ex.map.install_dir.clone() };
        let store = folder.join(crate::exec::QUARANTINE).join(&ex.session.info.id).join("mods");
        for (i, u) in units.iter().enumerate() {
            match (on.contains(&i), self.off[i].clone()) {
                (true, Some(q)) => {
                    ex.session.move_file(&q, &u.path, false, "Mod switched back on after a test")?;
                    self.off[i] = None;
                }
                (false, None) => {
                    let p = ex.policy.check_write(&u.path)?;
                    let q = store.join(i.to_string()).join(file_name(&p));
                    ex.session.move_file(&p, &q, false, "Mod switched off to find the cause of the failure")?;
                    self.off[i] = Some(q);
                }
                _ => {}
            }
        }
        ex.reset_volatile_caches(self.first)?;
        self.first = false;
        Ok(())
    }
}
