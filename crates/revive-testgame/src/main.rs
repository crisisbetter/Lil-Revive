//! Failure fixture. It is started as `TS3W.exe` from a fake install and reads the
//! user folder named in `documents.txt` beside it. Its failures are caused by
//! file *content*, so a repair only works if it removes the actual cause:
//!
//! * a package that is not valid DBPF     -> access violation while parsing
//! * a damaged cache or Options.ini       -> access violation
//! * a resource containing `CRASHME`      -> access violation
//! * `CONFLICT_A` and `CONFLICT_B` loaded -> access violation (either alone is fine)
//! * `HANGME`                             -> the window stops responding
//! * `EXITME`                             -> silent exit with code 0
//! * `LATECRASH`                          -> crash some seconds into "play"
//!
//! With `Sims3Launcher.exe` beside it, `TS3.exe` behaves like version 1.69: it opens
//! that launcher and ends, and the launcher starts the game a moment later ("Play").
//! `one_core_only.txt` makes it exit silently when it may use several cores.
//!
//! `always_crash.txt` makes it crash at every start, whatever the mods are.
//!
//! A `GraphicsRules.sgr` that assumes 32 MB makes it crash soon after the start.
//!
//! `quit_after.txt` holds a number of seconds after which it closes by itself,
//! which stands in for a player quitting.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("the test game runs on Windows only");
}

#[cfg(windows)]
fn main() {
    game::run();
}

#[cfg(windows)]
mod game {
    use std::{
        fs,
        os::windows::io::AsRawHandle,
        path::{Path, PathBuf},
        sync::OnceLock,
        time::{Duration, Instant},
    };
    use windows::core::w;
    use windows::Win32::{Foundation::*, System::Diagnostics::Debug::*, System::LibraryLoader::GetModuleHandleW, System::Threading::*, UI::WindowsAndMessaging::*};

    static USER: OnceLock<PathBuf> = OnceLock::new();

    /// What the real game does on a crash: write `xcpt*.txt` and a minidump.
    unsafe extern "system" fn on_crash(p: *const EXCEPTION_POINTERS) -> i32 {
        let rec = &*(*p).ExceptionRecord;
        if let Some(u) = USER.get() {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
            let exe = std::env::current_exe().unwrap_or_default();
            let _ = fs::write(
                u.join(format!("xcpt TESTPC {stamp}.txt")),
                format!("[Exception info]\r\ntype: ACCESS_VIOLATION reading address 0x{:08x}\r\naddress: 0x{:08x} \"{}\":0x0001:0x00001000\r\n", rec.ExceptionInformation[1], rec.ExceptionAddress as usize, exe.display()),
            );
            let f = u.join(format!("crash {stamp}.mdmp"));
            // Written by a second process: this one is no longer trustworthy.
            let _ = std::process::Command::new(&exe)
                .args(["--dump", &GetCurrentProcessId().to_string(), &GetCurrentThreadId().to_string(), &(p as usize).to_string()])
                .arg(&f)
                .status();
        }
        let _ = TerminateProcess(GetCurrentProcess(), rec.ExceptionCode.0 as u32);
        1
    }

    #[inline(never)]
    fn access_violation(offset: usize) {
        unsafe { std::ptr::write_volatile((0x24 + offset) as *mut u32, 1) }
    }

    fn valid_dbpf(b: &[u8]) -> bool {
        let w = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize).unwrap_or(usize::MAX);
        b.starts_with(b"DBPF") && w(8) == 0 && w(64).saturating_add(w(44)) <= b.len()
    }

    fn packages(d: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                packages(&p, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("package")) {
                out.push(p);
            }
        }
    }

    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(h, m, w, l)
    }

    fn pump(d: Duration) {
        let end = Instant::now() + d;
        while Instant::now() < end {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                if m.message == WM_QUIT {
                    std::process::exit(0);
                }
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn write_dump(a: &[String]) -> Option<()> {
        let n = |i: usize| a.get(i)?.parse::<usize>().ok();
        let out = fs::File::create(a.get(3)?).ok()?;
        unsafe {
            let h = OpenProcess(PROCESS_ALL_ACCESS, false, n(0)? as u32).ok()?;
            let info = MINIDUMP_EXCEPTION_INFORMATION { ThreadId: n(1)? as u32, ExceptionPointers: n(2)? as *mut _, ClientPointers: true.into() };
            MiniDumpWriteDump(h, n(0)? as u32, HANDLE(out.as_raw_handle()), MiniDumpNormal, Some(&info), None, None).ok()
        }
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().is_some_and(|a| a == "--dump") {
            write_dump(&args[1..]);
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().to_path_buf();
        let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
        let launcher = dir.join("Sims3Launcher.exe");
        if name == "sims3launcher.exe" {
            std::thread::sleep(Duration::from_secs(2));
            let _ = std::process::Command::new(dir.join("TS3.exe")).arg("--play").spawn();
            // The real one stays in the notification area while the game runs.
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        if name == "ts3.exe" && launcher.is_file() && !args.iter().any(|a| a == "--play") {
            let _ = std::process::Command::new(launcher).spawn();
            return;
        }
        let (mut own, mut all) = (0usize, 0usize);
        if dir.join("one_core_only.txt").is_file() && unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut all) }.is_ok() && own.count_ones() > 1 {
            return;
        }
        let user = PathBuf::from(fs::read_to_string(dir.join("documents.txt")).unwrap_or_default().trim());
        let _ = USER.set(user.clone());
        unsafe {
            SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS);
            SetUnhandledExceptionFilter(Some(on_crash));
            let inst = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: w!("ReviveTestGame"), ..Default::default() };
            RegisterClassW(&class);
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("ReviveTestGame"), w!("Test Game"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 0, 0, 320, 200, None, None, Some(inst.into()), None).unwrap();
        }
        pump(Duration::from_millis(400));
        if dir.join("always_crash.txt").is_file() {
            access_violation(0x3000);
        }
        if let Ok(o) = fs::read(user.join("Options.ini")) {
            if !o.contains(&b'=') {
                access_violation(0x1000);
            }
        }
        let cache = user.join("scriptCache.package");
        if fs::read(&cache).is_ok_and(|b| !valid_dbpf(&b)) {
            access_violation(0x2000);
        }
        let mods = user.join("Mods");
        let mut pk = vec![];
        if mods.join("Resource.cfg").is_file() {
            packages(&mods.join("Packages"), &mut pk);
        }
        let mut all = vec![];
        for p in &pk {
            let b = fs::read(p).unwrap_or_default();
            if !valid_dbpf(&b) {
                access_violation(0x3000);
            }
            all.extend(b);
        }
        let has = |s: &str| all.windows(s.len()).any(|w| w == s.as_bytes());
        if has("CRASHME") || (has("CONFLICT_A") && has("CONFLICT_B")) {
            access_violation(0);
        }
        if has("EXITME") {
            std::process::exit(0);
        }
        if has("HANGME") {
            std::thread::sleep(Duration::from_secs(600));
        }
        if fs::read_to_string(dir.join("GraphicsRules.sgr")).is_ok_and(|t| t.lines().any(|l| l.trim() == "seti textureMemory 32")) {
            pump(Duration::from_secs(1));
            access_violation(0x5000);
        }
        // An empty but valid cache, rebuilt at each start like the real one.
        let mut c = vec![0u8; 96];
        c[..4].copy_from_slice(b"DBPF");
        c[4] = 2;
        let _ = fs::write(&cache, c);
        let _ = fs::write(user.join("loaded.log"), format!("loaded {} packages\r\n", pk.len()));
        let quit = fs::read_to_string(dir.join("quit_after.txt")).ok().and_then(|s| s.trim().parse::<f32>().ok());
        if has("LATECRASH") {
            pump(Duration::from_secs_f32(5.0));
            access_violation(0x4000);
        }
        pump(Duration::from_secs_f32(quit.unwrap_or(600.0)));
    }
}
