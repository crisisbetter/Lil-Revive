//! Verification engine: starts the game, watches it, and reports what actually
//! happened. It never infers success from a command having run.

use crate::{
    adapters::{GameAdapter, Launch},
    crash,
    ctx::{Ctx, EventKind},
    indexer::FsMap,
    model::*,
    platform::{os, WindowState},
    util::*,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Clone, Debug)]
pub struct TestPlan {
    /// How long to wait for the game's process.
    pub appear: Duration,
    /// How long the game must stay healthy to count as initialised.
    pub init: Duration,
    /// Total healthy time that makes the scenario pass; at least `init`.
    pub survive: Duration,
    /// How long a window may stop responding before that counts as a hang.
    /// Loading screens do this briefly.
    pub hang: Duration,
    /// After all processes end, wait this long for a launcher to start the game again.
    pub handoff: Duration,
    /// The owner plays; run until they quit.
    pub interactive: bool,
    /// Start the game on a single processor core.
    pub one_core: bool,
}

impl TestPlan {
    pub fn startup(init_secs: u64, handoff: u64) -> Self {
        let init = Duration::from_secs(init_secs);
        TestPlan { appear: Duration::from_secs(90.max(init_secs)), init, survive: init, hang: init.mul_f32(0.75).max(Duration::from_secs(3)), handoff: Duration::from_secs(handoff), interactive: false, one_core: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TestOutcome {
    /// Healthy for the whole test, or closed normally by the owner.
    Survived,
    Crashed,
    Hung,
    /// Ended by itself without an error code before finishing its start.
    ExitedEarly,
    /// The game's process never appeared.
    NeverStarted,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TestResult {
    pub label: String,
    pub started: DateTime<Utc>,
    pub outcome: TestOutcome,
    pub level: VerificationLevel,
    /// Seconds the game ran.
    pub seconds: f32,
    pub seconds_to_window: Option<f32>,
    pub exit_code: Option<u32>,
    pub signature: CrashSignature,
    pub peak_ram: u64,
    pub peak_cpu: f32,
    pub peak_gpu: Option<f32>,
    pub peak_vram: Option<u64>,
    pub note: Option<String>,
    #[serde(default)]
    pub crashes: Vec<CrashRecord>,
}

impl TestResult {
    pub fn failed(&self) -> bool {
        matches!(self.outcome, TestOutcome::Crashed | TestOutcome::Hung | TestOutcome::ExitedEarly)
    }
    pub fn describe(&self) -> String {
        let s = self.seconds;
        match self.outcome {
            TestOutcome::Survived => format!("ran for {s:.0} s without failing"),
            TestOutcome::Crashed => format!("crashed after {s:.0} s: {}", self.signature.describe()),
            TestOutcome::Hung => format!("stopped responding after {s:.0} s"),
            TestOutcome::ExitedEarly => format!("closed by itself after {s:.0} s without an error message"),
            TestOutcome::NeverStarted => format!("did not start{}", self.note.as_ref().map(|n| format!(": {n}")).unwrap_or_default()),
        }
    }
}

pub struct Target<'a> {
    pub game: &'a GameInstall,
    pub map: &'a FsMap,
    pub adapter: &'a dyn GameAdapter,
    pub exe: Option<PathBuf>,
}

fn refresh(s: &mut System) {
    s.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().with_cpu().with_exe(UpdateKind::OnlyIfNotSet).with_cmd(UpdateKind::OnlyIfNotSet),
    );
}

/// How long the owner has to press Play in a launcher.
const LAUNCHER_WAIT: Duration = Duration::from_secs(300);

/// Processes that belong to this game.
fn game_pids(s: &System, t: &Target) -> Vec<u32> {
    let names = t.adapter.process_names();
    s.processes()
        .iter()
        .filter(|(_, p)| p.thread_kind().is_none())
        .filter(|(_, p)| {
            match p.exe() {
                Some(e) => is_within(e, &t.game.install_dir) && (names.is_empty() || names.iter().any(|n| n.eq_ignore_ascii_case(&file_name(e)))),
                // Windows hides the path of programs with more rights than REVIVE has,
                // such as a game started by an elevated launcher.
                None => names.iter().any(|n| p.name().eq_ignore_ascii_case(n)),
            }
        })
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

/// Fails when processes cannot be listed: "unknown" must not read as "not running".
pub fn is_running(t: &Target) -> Result<bool> {
    let mut s = System::new()?;
    refresh(&mut s);
    Ok(!game_pids(&s, t).is_empty())
}

struct Exit {
    code: Option<u32>,
}

#[cfg(unix)]
fn status_code(s: std::process::ExitStatus) -> Option<u32> {
    use std::os::unix::process::ExitStatusExt;
    s.code().map(|c| c as u32).or_else(|| s.signal().map(|n| if n == 11 { 0xC0000005 } else { 0xC0000409 }))
}
#[cfg(not(unix))]
fn status_code(s: std::process::ExitStatus) -> Option<u32> {
    s.code().map(|c| c as u32)
}

/// Runs one test. Errors mean REVIVE itself failed or was cancelled; anything the
/// game does is in the result.
pub fn run(ctx: &Ctx, t: &Target, plan: &TestPlan, label: &str) -> Result<TestResult> {
    ctx.cancel.check()?;
    let started = Utc::now();
    let mut r = TestResult {
        label: label.into(), started, outcome: TestOutcome::NeverStarted, level: VerificationLevel::Untested, seconds: 0.0, seconds_to_window: None,
        exit_code: None, signature: Default::default(), peak_ram: 0, peak_cpu: 0.0, peak_gpu: None, peak_vram: None, note: None, crashes: vec![],
    };
    let mut child: Option<Child> = None;
    match t.adapter.launch(t.game, t.exe.as_deref()) {
        None => {
            r.note = Some("no way to start this game was found".into());
            return Ok(r);
        }
        Some(Launch::Uri(u)) => {
            crate::security::policy::check_uri(&u)?;
            ctx.say(EventKind::Test, format!("{label}: starting {} through its launcher", t.game.name));
            if let Err(e) = os::open_uri(&u) {
                r.note = Some(e.to_string());
                return Ok(r);
            }
        }
        Some(Launch::Exe(exe)) => {
            ctx.say(EventKind::Test, format!("{label}: starting {}", file_name(&exe)));
            let mut c = Command::new(&exe);
            c.current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            match if plan.one_core { os::on_one_core(|| c.spawn()) } else { c.spawn() } {
                Ok(c) => child = Some(c),
                Err(e) => {
                    r.note = Some(match e.raw_os_error() {
                        Some(740) => "Windows requires administrator rights to start it".into(),
                        Some(193) | Some(216) => "the program file is damaged or for another kind of Windows".into(),
                        _ => e.to_string(),
                    });
                    return Ok(r);
                }
            }
        }
    }
    let watched = watch(ctx, t, plan, &mut child, &mut r);
    // Whatever happened, do not leave our own test run open.
    if !plan.interactive {
        shut_down(t, &mut child);
    }
    watched?;
    // Crash reports are written just after the process ends.
    if r.outcome != TestOutcome::Survived {
        ctx.cancel.sleep(Duration::from_secs(2))?;
    }
    let mut fresh = t.map.clone();
    fresh.dumps.retain(|p| mtime(p).is_some_and(|m| m >= started));
    let (records, _) = crash::collect(ctx, t.game, t.exe.as_deref(), &fresh, t.adapter, Some(started - chrono::Duration::seconds(1)));
    if let Some(best) = records.iter().filter(|c| c.signature.module.is_some()).max_by_key(|c| c.signature.offset.is_some()).or(records.first()) {
        if r.failed() {
            let own = r.signature.exception.take();
            r.signature = best.signature.clone();
            r.signature.exception = r.signature.exception.take().or(own);
        }
        if r.outcome == TestOutcome::ExitedEarly {
            r.outcome = TestOutcome::Crashed; // the exit code hid it, the crash log did not
        }
        if plan.interactive && r.outcome == TestOutcome::Survived && best.signature.exception.is_some() {
            r.outcome = TestOutcome::Crashed;
            r.signature = best.signature.clone();
        }
    }
    r.crashes = records;
    if r.failed() && r.level > VerificationLevel::Initializes {
        r.level = VerificationLevel::Initializes;
    }
    let mut usage = format!("Peak RAM {}, CPU {:.0}%", human(r.peak_ram), r.peak_cpu);
    if let Some(g) = r.peak_gpu {
        usage += &format!(", GPU {g:.0}%");
    }
    if let Some(v) = r.peak_vram {
        usage += &format!(", VRAM {}", human(v));
    }
    let kind = if r.failed() || r.outcome == TestOutcome::NeverStarted { EventKind::Failure } else { EventKind::Test };
    ctx.say_with(kind, format!("{label}: the game {}", r.describe()), (r.peak_ram > 0).then_some(usage));
    Ok(r)
}

fn watch(ctx: &Ctx, t: &Target, plan: &TestPlan, child: &mut Option<Child>, r: &mut TestResult) -> Result<()> {
    let t0 = Instant::now();
    let mut sys = System::new()?;
    let mut exits: HashMap<u32, Option<os::ExitWatch>> = HashMap::new();
    let mut last_exit: Option<Exit> = None;
    let (mut first_seen, mut last_seen): (Option<Instant>, Option<Instant>) = (None, None);
    let mut hung_since: Option<Instant> = None;
    let mut window_ok_since: Option<Instant> = None;
    let mut windows_supported = true;
    let mut tick = 0u32;
    // Some versions open a launcher and end; the game appears when the owner presses Play.
    let launchers = t.adapter.launchers(t.exe.as_deref());
    let mut waiting: Option<Instant> = None;
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
    let direct = child.as_ref().map(Child::id);
    if direct.is_some() {
        first_seen = Some(t0);
        last_seen = Some(t0);
    }
    loop {
        ctx.cancel.sleep(Duration::from_millis(500))?;
        tick += 1;
        refresh(&mut sys);
        let mut pids = game_pids(&sys, t);
        if let Some(c) = child.as_mut() {
            match c.try_wait()? {
                Some(st) => {
                    last_exit = Some(Exit { code: status_code(st) });
                    pids.retain(|p| Some(*p) != direct);
                    *child = None;
                }
                None => {
                    let id = c.id();
                    if !pids.contains(&id) {
                        pids.push(id);
                    }
                }
            }
        }
        for p in &pids {
            exits.entry(*p).or_insert_with(|| os::ExitWatch::open(*p));
        }
        for (p, w) in &exits {
            if !pids.contains(p) && Some(*p) != direct {
                if let Some(code) = w.as_ref().and_then(|w| w.exit_code()) {
                    last_exit = Some(Exit { code: Some(code) });
                }
            }
        }
        exits.retain(|p, _| pids.contains(p));
        let now = Instant::now();
        if pids.is_empty() {
            match last_seen {
                None if waiting.is_some_and(|w| w.elapsed() > LAUNCHER_WAIT) => {
                    r.note = Some("Play was not pressed in the game's launcher".into());
                    return Ok(());
                }
                None if waiting.is_none() && t0.elapsed() > plan.appear => {
                    r.note = Some(format!("no game process appeared within {} s; the launcher may be waiting for a sign-in, an update or a click", plan.appear.as_secs()));
                    return Ok(());
                }
                None => continue,
                Some(seen) => {
                    r.seconds = (seen - first_seen.unwrap_or(t0)).as_secs_f32();
                    let code = last_exit.as_ref().and_then(|e| e.code);
                    r.exit_code = code;
                    let is_crash = code.is_some_and(|c| c >= 0xC000_0000 || crash::exception_name(c).is_some());
                    if !launchers.is_empty() && waiting.is_none() && r.seconds_to_window.is_none() && !is_crash {
                        let open = sys.processes().values().any(|p| launchers.iter().any(|l| p.name().eq_ignore_ascii_case(l)));
                        if open {
                            ctx.say(EventKind::Test, "The game's launcher is open. Press Play there now; REVIVE watches and continues by itself");
                            waiting = Some(now);
                            (first_seen, last_seen, last_exit) = (None, None, None);
                            r.level = VerificationLevel::Untested;
                            r.seconds = 0.0;
                        } else if seen.elapsed() >= plan.handoff {
                            r.level = VerificationLevel::Untested;
                            r.note = Some("neither the game nor its launcher opened; open the EA app, sign in, and try again".into());
                            return Ok(());
                        }
                        continue;
                    }
                    if is_crash {
                        r.outcome = TestOutcome::Crashed;
                        r.signature.exception = code.map(crash::exception_label);
                        return Ok(());
                    }
                    if plan.interactive && r.level >= VerificationLevel::Initializes && code.unwrap_or(0) == 0 {
                        r.outcome = TestOutcome::Survived;
                        return Ok(());
                    }
                    // Some games exit and let their launcher start them again.
                    if seen.elapsed() < plan.handoff {
                        continue;
                    }
                    r.outcome = TestOutcome::ExitedEarly;
                    r.signature.exception = Some(match code {
                        Some(0) | None => "SILENT_EXIT".into(),
                        Some(c) => format!("EXIT_CODE_{c}"),
                    });
                    return Ok(());
                }
            }
        }
        let start = *first_seen.get_or_insert(now);
        if last_seen.is_none() {
            ctx.say(EventKind::Test, "The game's process is running");
        }
        last_seen = Some(now);
        r.level = r.level.max(VerificationLevel::Launches);
        r.seconds = (now - start).as_secs_f32();
        let (mut ram, mut cpu) = (0, 0.0);
        for p in &pids {
            if let Some(p) = sys.process(Pid::from_u32(*p)) {
                ram += p.memory();
                cpu += p.cpu_usage();
            }
        }
        r.peak_ram = r.peak_ram.max(ram);
        if tick > 2 {
            r.peak_cpu = r.peak_cpu.max(cpu / cores);
        }
        if tick % 20 == 0 {
            for p in &pids {
                let (g, v) = os::gpu_usage(*p);
                r.peak_gpu = [r.peak_gpu, g].into_iter().flatten().reduce(f32::max);
                r.peak_vram = r.peak_vram.max(v);
            }
        }
        // While Windows writes a crash report the game's process is still there, frozen.
        let reporting = sys.processes().values().any(|p| {
            p.name().eq_ignore_ascii_case("WerFault.exe") && p.cmd().iter().any(|a| pids.iter().any(|x| a.to_string_lossy() == x.to_string()))
        });
        if reporting {
            ctx.cancel.sleep(Duration::from_secs(10))?;
            r.outcome = TestOutcome::Crashed;
            r.note = Some("Windows Error Reporting took over".into());
            return Ok(());
        }
        match os::window_state(&pids) {
            WindowState::Unsupported => windows_supported = false,
            WindowState::NoWindow => {
                hung_since = None;
                window_ok_since = None;
            }
            WindowState::Hung => {
                window_ok_since = None;
                let since = *hung_since.get_or_insert(now);
                if since.elapsed() > plan.hang {
                    if wrote_crash_report(t, r.started) {
                        // A game that is writing its crash dump looks frozen. Let it finish.
                        let end = Instant::now() + Duration::from_secs(30);
                        while Instant::now() < end && !pids.is_empty() {
                            ctx.cancel.sleep(Duration::from_millis(500))?;
                            refresh(&mut sys);
                            if let Some(c) = child.as_mut() {
                                if c.try_wait()?.is_some() {
                                    *child = None;
                                }
                            }
                            pids.retain(|p| if Some(*p) == direct { child.is_some() } else { sys.process(Pid::from_u32(*p)).is_some() });
                        }
                        r.outcome = TestOutcome::Crashed;
                        return Ok(());
                    }
                    r.outcome = TestOutcome::Hung;
                    r.signature.exception = Some("APPLICATION_HANG".into());
                    return Ok(());
                }
            }
            WindowState::Responding => {
                hung_since = None;
                window_ok_since.get_or_insert(now);
                if r.seconds_to_window.is_none() {
                    r.seconds_to_window = Some(r.seconds);
                    ctx.say(EventKind::Test, format!("A game window opened after {:.0} s", r.seconds));
                }
            }
        }
        let alive = Duration::from_secs_f32(r.seconds);
        if window_ok_since.is_some() && alive >= plan.init && r.level < VerificationLevel::Initializes {
            r.level = VerificationLevel::Initializes;
            ctx.say(EventKind::Test, format!("The game initialised: its window has been responding and it has run for {} s", plan.init.as_secs()));
        }
        if !plan.interactive && alive >= plan.survive {
            // No window, or one that is frozen right now, is not a healthy start.
            if window_ok_since.is_some() || !windows_supported {
                r.outcome = TestOutcome::Survived;
                return Ok(());
            }
            if alive >= plan.survive * 2 {
                r.outcome = TestOutcome::Hung;
                r.signature.exception = Some("NO_WINDOW".into());
                r.note = Some("the process runs but never shows a window".into());
                return Ok(());
            }
        }
    }
}

/// Whether the game left a crash dump or crash log since `from`.
fn wrote_crash_report(t: &Target, from: DateTime<Utc>) -> bool {
    let fresh = |p: &PathBuf| mtime(p).is_some_and(|m| m >= from);
    t.map.user_dirs.iter().chain(std::iter::once(&t.map.install_dir)).any(|d| crash::list(d, &["mdmp", "dmp"]).iter().any(fresh)) || !t.adapter.crash_records(t.map, from).is_empty()
}

/// Closes the game the polite way first, then ends what REVIVE started.
pub fn shut_down(t: &Target, child: &mut Option<Child>) {
    let Ok(mut s) = System::new() else {
        if let Some(c) = child.as_mut() {
            let _ = c.kill();
        }
        return;
    };
    refresh(&mut s);
    let mut pids = game_pids(&s, t);
    pids.extend(child.as_ref().map(Child::id));
    pids.sort();
    pids.dedup();
    if pids.is_empty() {
        return;
    }
    os::close_windows(&pids);
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        if let Some(c) = child.as_mut() {
            let _ = c.try_wait();
        }
        std::thread::sleep(Duration::from_millis(250));
        refresh(&mut s);
        if game_pids(&s, t).is_empty() {
            break;
        }
    }
    if let Some(c) = child.as_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
    refresh(&mut s);
    for p in game_pids(&s, t) {
        if let Some(p) = s.process(Pid::from_u32(p)) {
            p.kill();
        }
    }
    std::thread::sleep(Duration::from_millis(300));
}
