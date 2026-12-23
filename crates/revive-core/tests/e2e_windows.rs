//! End-to-end tests with a real Windows process: it opens a window, loads
//! packages, and really crashes, hangs or exits. On Linux these run in Wine.
#![cfg(windows)]

use revive_core::{
    backup::{Session, SessionStatus},
    ctx::*,
    db::Db,
    model::*,
    mods::dbpf::{build, Key, T_TUNING},
    orchestrator::Engine,
    platform::{Hive, HostEnv, MemRegistry, Registry},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

type Answer = Box<dyn Fn(&Question) -> Option<usize> + Send + Sync>;

struct TestUi {
    log: Mutex<Vec<ConsoleEvent>>,
    answer: Answer,
}
impl Ui for TestUi {
    fn emit(&self, e: ConsoleEvent) {
        println!("[{:?}] {}", e.kind, e.text);
        self.log.lock().unwrap().push(e)
    }
    fn ask(&self, q: Question, _: &Cancel) -> Option<usize> {
        (self.answer)(&q)
    }
}

struct Lab {
    _tmp: tempfile::TempDir,
    user: PathBuf,
    bin: PathBuf,
    ui: Arc<TestUi>,
    engine: Engine,
}

fn testgame() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    // Cargo versions differ in how deep below the profile folder they put test binaries.
    exe.ancestors()
        .skip(1)
        .map(|d| d.join("revive-testgame.exe"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("build it first: cargo build -p revive-testgame (looked above {})", exe.display()))
}

fn pkg(content: &str, id: u64) -> Vec<u8> {
    build(&[(Key { t: T_TUNING, g: 0, i: id }, content.as_bytes().to_vec())], 0)
}

fn lab(answer: impl Fn(&Question) -> Option<usize> + Send + Sync + 'static) -> Lab {
    let tmp = tempfile::tempdir().unwrap();
    let env = HostEnv::sandbox(tmp.path());
    let install = env.program_files[0].join("The Sims 3");
    let bin = install.join("Game").join("Bin");
    let user = env.documents.join("Electronic Arts").join("The Sims 3");
    let data = install.join("GameData").join("Shared").join("Packages");
    for d in [&bin, &data, &user.join("Mods").join("Packages"), &user.join("Saves")] {
        fs::create_dir_all(d).unwrap();
    }
    fs::copy(testgame(), bin.join("TS3W.exe")).unwrap();
    fs::write(bin.join("documents.txt"), user.display().to_string()).unwrap();
    fs::write(data.join("FullBuild0.package"), pkg("core", 1)).unwrap();
    fs::write(user.join("Options.ini"), "[options]\r\nresolution = 1\r\n").unwrap();
    fs::write(user.join("Mods").join("Resource.cfg"), "Priority 500\r\nPackedFile Packages/*.package\r\n").unwrap();
    let ui = Arc::new(TestUi { log: Default::default(), answer: Box::new(answer) });
    let ctx = Ctx { env: Arc::new(env), ui: ui.clone(), db: Arc::new(Db::memory().unwrap()), cancel: Cancel::default(), session: "t".into() };
    Lab { _tmp: tmp, user, bin, ui, engine: Engine { ctx, ai: None, init_secs: Some(3) } }
}

fn yes(_: &Question) -> Option<usize> {
    Some(0)
}

impl Lab {
    fn mods(&self) -> PathBuf {
        self.user.join("Mods").join("Packages")
    }
    fn add(&self, name: &str, bytes: &[u8]) {
        fs::write(self.mods().join(name), bytes).unwrap();
    }
    fn add_good(&self, n: usize) {
        for i in 0..n {
            self.add(&format!("good{i:02}.package"), &pkg(&format!("harmless {i}"), 100 + i as u64));
        }
    }
    fn run(&self, query: &str) -> Case {
        let mut c = self.engine.troubleshoot(query).unwrap();
        self.engine.fix(&mut c).unwrap();
        c
    }
    fn log(&self) -> String {
        self.ui.log.lock().unwrap().iter().map(|e| format!("[{:?}] {}\n", e.kind, e.text)).collect()
    }
    fn active(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.mods()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
}

fn snapshot(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut v: Vec<_> = walkdir::WalkDir::new(d).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| (e.path().to_path_buf(), fs::read(e.path()).unwrap())).collect();
    v.sort();
    v
}

#[test]
fn finds_single_bad_mod_and_restores_the_rest() {
    let l = lab(yes);
    l.add_good(7);
    l.add("evil.package", &pkg("CRASHME", 7));
    let before = snapshot(&l.mods());
    let c = l.run("sims 3 crashes on startup");
    let log = l.log();
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{log}");
    assert_eq!(c.level, VerificationLevel::Stable);
    assert_eq!(l.active().len(), 7, "{log}");
    assert!(!l.active().contains(&"evil.package".into()), "{log}");
    // The dump was really parsed: module and offset can only come from it.
    let sig = &c.tests[0].signature;
    assert_eq!(sig.exception.as_deref(), Some("ACCESS_VIOLATION"));
    assert_eq!(sig.module.as_deref(), Some("TS3W.exe"), "{:?}", c.tests[0]);
    assert!(sig.offset.is_some(), "{:?}", c.tests[0]);
    // The owner can undo everything later.
    let s = Session::list(&l.engine.ctx.env.data);
    assert_eq!(s[0].status, SessionStatus::Committed);
    l.engine.undo(&s[0].id).unwrap();
    assert_eq!(snapshot(&l.mods()), before);
}

#[test]
fn finds_conflict_between_two_mods() {
    let l = lab(yes);
    l.add_good(3);
    l.add("alpha.package", &pkg("CONFLICT_A", 7));
    l.add("omega.package", &pkg("CONFLICT_B", 8));
    let c = l.run("the sims 3 won't start");
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{}", l.log());
    assert_eq!(l.active().len(), 4, "exactly one of the pair is set aside: {}", l.log());
    let e = c.with_code("test.culprit").next().unwrap();
    assert!(e.summary.contains("alpha") && e.summary.contains("omega"), "{}", e.summary);
}

#[test]
fn damaged_package_is_repaired_without_isolation() {
    let l = lab(yes);
    l.add_good(5);
    let b = pkg("something long enough to cut", 9);
    l.add("broken.package", &b[..b.len() - 10]);
    let c = l.run("sims 3");
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{}", l.log());
    assert_eq!(c.tests.len(), 4, "one baseline and three passes: {}", l.log());
    assert_eq!(l.active().len(), 5);
}

#[test]
fn second_failure_behind_the_first_is_also_repaired() {
    let l = lab(yes);
    l.add_good(3);
    fs::write(l.user.join("scriptCache.package"), [b'x'; 120]).unwrap();
    l.add("evil.package", &pkg("CRASHME", 7));
    let c = l.run("sims 3 crashes at start");
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{}", l.log());
    assert_eq!(l.active().len(), 3);
}

fn detects(marker: &str, want: &str) {
    let l = lab(yes);
    l.add_good(2);
    l.add("bad.package", &pkg(marker, 7));
    let c = l.run("sims 3");
    assert_eq!(format!("{:?}", c.tests[0].outcome), want, "{}", l.log());
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{}", l.log());
    assert_eq!(l.active().len(), 2);
}
#[test]
fn hang_is_detected_and_repaired() {
    detects("HANGME", "Hung");
}
#[test]
fn silent_exit_is_detected_and_repaired() {
    detects("EXITME", "ExitedEarly");
}

#[test]
fn unfixable_failure_is_reported_and_leaves_no_trace() {
    let mut l = lab(yes);
    l.add_good(4);
    // Make the program import a DLL that is not installed.
    let exe = l.bin.join("TS3W.exe");
    let mut b = fs::read(&exe).unwrap();
    // MSVC builds also hold the name as plain text for Rust's backtraces, so change every copy.
    let at: Vec<usize> = (0..b.len() - 11).filter(|&i| b[i..i + 11].eq_ignore_ascii_case(b"dbghelp.dll")).collect();
    assert!(!at.is_empty(), "import name");
    for i in at {
        b[i..i + 11].copy_from_slice(b"d3dx999.dll");
    }
    fs::write(&exe, b).unwrap();
    let mut env = (*l.engine.ctx.env).clone();
    env.windows = std::env::var_os("SystemRoot").unwrap().into();
    l.engine.ctx.env = Arc::new(env);
    let before = snapshot(&l.mods());
    let mut c = l.engine.troubleshoot("sims 3").unwrap();
    assert!(c.evidence.iter().any(|e| e.code == "deps.missing_dll" && e.summary.contains("d3dx999")), "{}", l.log());
    l.engine.fix(&mut c).unwrap();
    assert!(!matches!(c.outcome, Some(Outcome::Resolved | Outcome::NothingWrongFound)), "{}", l.log());
    assert_eq!(snapshot(&l.mods()), before, "every mod is back");
}

#[test]
fn healthy_game_is_left_alone() {
    // The sixth answer to "what goes wrong?" is: nothing.
    let l = lab(|q| Some(if q.options.len() == 6 { 5 } else { 0 }));
    l.add_good(2);
    let before = snapshot(&l.mods());
    let c = l.run("sims 3");
    assert_eq!(c.outcome, Some(Outcome::NothingWrongFound), "{}", l.log());
    assert_eq!(c.level, VerificationLevel::Initializes);
    assert_eq!(snapshot(&l.mods()), before);
}

#[test]
fn gameplay_crash_is_not_called_fixed_by_a_good_start() {
    let l = lab(yes);
    l.add_good(3);
    l.add("late.package", &pkg("LATECRASH", 7));
    fs::write(l.bin.join("quit_after.txt"), "7").unwrap();
    let c = l.run("sims 3 crashes while playing");
    let log = l.log();
    assert_eq!(c.tests[0].level, VerificationLevel::Initializes, "{log}");
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{log}");
    assert_eq!(c.level, VerificationLevel::ScenarioPasses, "one owner test is level 3, not 4");
    assert_eq!(l.active().len(), 3, "{log}");
}

#[test]
fn declined_owner_test_is_never_a_success() {
    let l = lab(|q| Some(if matches!(q.kind, QuestionKind::UserTest | QuestionKind::Approval) { 1 } else { 0 }));
    l.add_good(2);
    // A defect that does not stop the start, so only the owner can judge the repair.
    l.add("sims4.package", &build(&[], 0));
    fs::write(l.mods().join("other.ts4script"), "x").unwrap();
    let c = l.run("sims 3 freezes while playing");
    assert_eq!(c.outcome, Some(Outcome::ImprovedUnverified), "{}", l.log());
}

#[test]
fn cancelling_mid_repair_restores_everything() {
    let l = lab(yes);
    l.add_good(8);
    l.add("evil.package", &pkg("CRASHME", 7));
    let before = snapshot(&l.mods());
    let mut c = l.engine.troubleshoot("sims 3").unwrap();
    let (cancel, mods) = (l.engine.ctx.cancel.clone(), l.mods());
    std::thread::spawn(move || {
        while fs::read_dir(&mods).unwrap().count() == 9 {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(1500));
        cancel.cancel();
    });
    l.engine.fix(&mut c).unwrap();
    assert_eq!(c.outcome, Some(Outcome::Cancelled), "{}", l.log());
    assert_eq!(snapshot(&l.mods()), before);
}

#[test]
fn launcher_that_waits_for_play_is_not_a_failure() {
    let l = lab(yes);
    fs::rename(l.bin.join("TS3W.exe"), l.bin.join("TS3.exe")).unwrap();
    fs::copy(testgame(), l.bin.join("Sims3Launcher.exe")).unwrap();
    l.add_good(1);
    l.add("evil.package", &pkg("CRASHME", 7));
    let c = l.run("sims 3 crashes on startup");
    let log = l.log();
    assert!(log.contains("Press Play there now"), "{log}");
    assert_eq!(c.tests[0].signature.exception.as_deref(), Some("ACCESS_VIOLATION"), "{log}");
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{log}");
    assert_eq!(l.active(), ["good00.package"], "{log}");
}

#[test]
fn processor_problem_is_proven_without_touching_mods() {
    let mut l = lab(yes);
    l.add_good(3);
    fs::write(l.bin.join("one_core_only.txt"), "").unwrap();
    let reg = MemRegistry::default();
    reg.set(Hive::LocalMachine, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString", "13th Gen Intel(R) Core(TM) i7-13700H").unwrap();
    let mut env = (*l.engine.ctx.env).clone();
    env.registry = Arc::new(reg);
    l.engine.ctx.env = Arc::new(env);
    let before = snapshot(&l.mods());
    let c = l.run("sims 3 won't start");
    let log = l.log();
    assert_eq!(c.outcome, Some(Outcome::NeedsOwner), "{log}");
    assert!(c.with_code("test.one_core").next().is_some(), "{log}");
    assert!(c.blockers.iter().any(|b| b.contains("Set affinity")), "{log}");
    assert_eq!(c.tests.len(), 2, "no mod testing: {log}");
    assert_eq!(snapshot(&l.mods()), before);
}

#[test]
fn proven_defects_stay_repaired_when_something_else_is_wrong() {
    let l = lab(yes);
    l.add_good(2);
    l.add("torn.package", b"not a package at all");
    // A second fault REVIVE cannot repair, with the same kind of crash.
    fs::write(l.bin.join("always_crash.txt"), "").unwrap();
    let c = l.run("sims 3 crashes on startup");
    let log = l.log();
    assert_ne!(c.outcome, Some(Outcome::Resolved), "{log}");
    assert_eq!(l.active(), ["good00.package", "good01.package"], "{log}");
    assert!(log.contains("they stay repaired"), "{log}");
}

/// The first report from a real computer: EA app version, no mods, no saves, a
/// graphics card the game takes for one with 32 MB, and a crash when play begins.
#[test]
fn known_play_crash_is_repaired_before_the_first_test() {
    let l = lab(yes);
    fs::rename(l.bin.join("TS3W.exe"), l.bin.join("TS3.exe")).unwrap();
    fs::copy(testgame(), l.bin.join("Sims3Launcher.exe")).unwrap();
    fs::remove_dir_all(l.user.join("Mods")).unwrap();
    fs::write(l.user.join("DeviceConfig.log"), "  Found: 0, Matched: 0\n  Texture memory: 32MB\n").unwrap();
    let sgr = l.bin.join("GraphicsRules.sgr");
    fs::write(&sgr, "if ($textureMemory = 0)\r\n   seti textureMemory 32\r\nendif\r\n").unwrap();
    fs::write(l.bin.join("quit_after.txt"), "5").unwrap();
    let c = l.run("The Sims 3, Game crashes when i try to start a game");
    let log = l.log();
    assert_eq!(c.outcome, Some(Outcome::Resolved), "{log}");
    assert_eq!(c.tests.len(), 1, "one start is enough: {log}");
    // 128 or 1024, depending on the card in this computer.
    let t = fs::read_to_string(&sgr).unwrap();
    assert!(["128", "1024"].iter().any(|m| t == format!("if ($textureMemory = 0)\r\n   seti textureMemory {m}\r\nendif\r\n")), "{t}");
    assert!(c.log.iter().any(|x| x.contains("Press Play there now")) && c.log.iter().any(|x| x.contains("No, it works now")), "{:?}", c.log);
}
