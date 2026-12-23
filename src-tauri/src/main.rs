#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Desktop shell. It starts one operation at a time on a worker thread, forwards
//! console events to the window, and carries answers back. All real work, and
//! every permission check, happens in `revive-core`.

use revive_core::{app::App, ctx::*, db::CaseSummary, model::*, orchestrator::Engine, platform::os, security::is_scan_allowed};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

struct WindowUi {
    app: AppHandle,
    waiting: Arc<Mutex<HashMap<String, mpsc::Sender<Option<usize>>>>>,
}

impl Ui for WindowUi {
    fn emit(&self, e: ConsoleEvent) {
        let _ = self.app.emit("console", e);
    }
    fn ask(&self, q: Question, cancel: &Cancel) -> Option<usize> {
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().unwrap().insert(q.id.clone(), tx);
        let _ = self.app.emit("question", &q);
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(a) => break a.filter(|i| *i < q.options.len()),
                Err(mpsc::RecvTimeoutError::Timeout) if !cancel.is_cancelled() => {}
                Err(_) => break None,
            }
        };
        self.waiting.lock().unwrap().remove(&q.id);
        let _ = self.app.emit("question-closed", &q.id);
        answer
    }
}

struct Shell {
    app: App,
    waiting: Arc<Mutex<HashMap<String, mpsc::Sender<Option<usize>>>>>,
    /// The running operation, if any.
    running: Mutex<Option<(&'static str, Cancel)>>,
    closing: std::sync::atomic::AtomicBool,
}

type Shared = Arc<Shell>;

#[derive(Serialize, Clone, Default)]
struct Done {
    op: &'static str,
    error: Option<String>,
    cancelled: bool,
    case: Option<CaseView>,
}

#[derive(Serialize, Clone)]
struct CaseView {
    id: String,
    game: String,
    outcome: Option<Outcome>,
    level: String,
}

#[derive(Serialize)]
struct SessionView {
    id: String,
    game: String,
    started: String,
    status: revive_core::backup::SessionStatus,
    interrupted: bool,
    undoable: bool,
}

#[derive(Serialize)]
struct AppState {
    version: &'static str,
    games: Vec<GameView>,
    scan_allowed: bool,
    ai_key: bool,
    ai_model: String,
    ai_always: bool,
    extra: String,
    exclude: String,
    running: Option<&'static str>,
    interrupted: Vec<SessionView>,
}

#[derive(Serialize)]
struct GameView {
    id: String,
    name: String,
    store: Store,
    dir: String,
}

#[derive(Serialize)]
struct History {
    cases: Vec<CaseSummary>,
    sessions: Vec<SessionView>,
}

fn text(e: anyhow::Error) -> String {
    format!("{e:#}")
}

impl Shell {
    fn sessions(&self) -> Vec<SessionView> {
        let cut: Vec<String> = revive_core::backup::interrupted(&self.app.env.data).into_iter().map(|s| s.id).collect();
        self.app
            .sessions()
            .into_iter()
            .map(|s| SessionView { interrupted: cut.contains(&s.id), undoable: revive_core::backup::undoable(&self.app.env.data, &s.id), id: s.id, game: s.game, started: s.started.to_rfc3339(), status: s.status })
            // Runs that changed nothing are not repairs.
            .filter(|s| s.undoable || s.status == revive_core::backup::SessionStatus::RolledBack)
            .collect()
    }
}

/// Runs one operation on its own thread; a second one is refused until it ends.
fn start(handle: AppHandle, sh: Shared, op: &'static str, job: impl FnOnce(&Shell, &Engine) -> anyhow::Result<Option<Case>> + Send + 'static) -> Result<(), String> {
    let cancel = Cancel::default();
    {
        let mut r = sh.running.lock().unwrap();
        if r.is_some() {
            return Err("REVIVE is already busy.".into());
        }
        *r = Some((op, cancel.clone()));
    }
    let ui = Arc::new(WindowUi { app: handle.clone(), waiting: sh.waiting.clone() });
    let engine = sh.app.engine(ui, cancel.clone());
    let spawned = std::thread::Builder::new().name(op.into()).spawn({
        let sh = sh.clone();
        move || {
            // A panic must neither leave the window stuck as "busy" nor hide itself.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&sh, &engine)));
            let mut done = Done { op, ..Default::default() };
            match r {
                Ok(Ok(c)) => done.case = c.map(|c| CaseView { id: c.id, game: c.game.name, outcome: c.outcome, level: c.level.describe().to_string() }),
                Ok(Err(e)) => {
                    done.cancelled = e.downcast_ref::<Cancelled>().is_some();
                    done.error = Some(text(e));
                }
                Err(_) => done.error = Some("REVIVE ran into an internal error. Changes of an unfinished repair can be undone under History.".into()),
            }
            *sh.running.lock().unwrap() = None;
            let _ = handle.emit("done", done);
            if sh.closing.load(std::sync::atomic::Ordering::SeqCst) {
                handle.exit(0);
            }
        }
    });
    if let Err(e) = spawned {
        *sh.running.lock().unwrap() = None;
        return Err(e.to_string());
    }
    Ok(())
}

#[tauri::command]
fn state(sh: State<Shared>) -> AppState {
    let db = &sh.app.db;
    let games: Vec<GameInstall> = db.setting("games.cache").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    AppState {
        version: env!("CARGO_PKG_VERSION"),
        games: games.into_iter().map(|g| GameView { id: g.id, name: g.name, store: g.store, dir: g.install_dir.display().to_string() }).collect(),
        scan_allowed: is_scan_allowed(db),
        ai_key: sh.app.has_ai_key(),
        ai_model: db.setting("ai.model").unwrap_or_default(),
        ai_always: db.setting("consent.ai").as_deref() == Some("always"),
        extra: db.setting("scan.extra").unwrap_or_default(),
        exclude: db.setting("scan.exclude").unwrap_or_default(),
        running: sh.running.lock().unwrap().as_ref().map(|r| r.0),
        interrupted: sh.sessions().into_iter().filter(|s| s.interrupted).collect(),
    }
}

#[tauri::command]
fn scan(app: AppHandle, sh: State<Shared>) -> Result<(), String> {
    start(app, sh.inner().clone(), "scan", |_, e| e.discover().map(|_| None))
}

#[tauri::command]
fn troubleshoot(app: AppHandle, sh: State<Shared>, query: String) -> Result<(), String> {
    start(app, sh.inner().clone(), "troubleshoot", move |s, e| s.app.troubleshoot(e, &query).map(Some))
}

#[tauri::command]
fn fix(app: AppHandle, sh: State<Shared>, query: String) -> Result<(), String> {
    start(app, sh.inner().clone(), "fix", move |s, e| s.app.fix(e, &query).map(Some))
}

#[tauri::command]
fn undo(app: AppHandle, sh: State<Shared>, session: String) -> Result<(), String> {
    start(app, sh.inner().clone(), "undo", move |_, e| e.undo(&session).map(|_| None))
}

#[tauri::command]
fn cancel(sh: State<Shared>) {
    if let Some((_, c)) = sh.running.lock().unwrap().as_ref() {
        c.cancel();
    }
}

#[tauri::command]
fn answer(sh: State<Shared>, id: String, choice: Option<usize>) {
    if let Some(tx) = sh.waiting.lock().unwrap().get(&id) {
        let _ = tx.send(choice);
    }
}

/// The key goes straight to Windows Credential Manager and never back to the window.
#[tauri::command]
fn set_ai_key(sh: State<Shared>, key: String) -> Result<(), String> {
    sh.app.set_ai_key(&key).map_err(text)
}

#[tauri::command]
fn set_setting(sh: State<Shared>, key: String, value: String) -> Result<(), String> {
    // Consent can be withdrawn here; giving it takes an answer to a question.
    let ok = match key.as_str() {
        "ai.model" => value.len() < 80 && value.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)),
        "scan.extra" | "scan.exclude" => value.len() < 8000,
        "consent.ai" | "consent.scan" => value.is_empty(),
        _ => false,
    };
    if !ok {
        return Err("That value cannot be used.".into());
    }
    sh.app.db.set_setting(&key, &value).map_err(text)
}

#[tauri::command]
fn history(sh: State<Shared>) -> Result<History, String> {
    Ok(History { cases: sh.app.db.cases().map_err(text)?, sessions: sh.sessions() })
}

#[tauri::command]
fn report(sh: State<Shared>, case: String) -> Result<String, String> {
    sh.app.report(&case).map_err(text)?.ok_or_else(|| "This report no longer exists.".into())
}

fn main() {
    // Without a window, a failed start would otherwise end silently.
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        default(p);
        if std::thread::current().name() == Some("main") {
            let m = p.to_string();
            let hint = if m.contains("WebView2") { "The Microsoft WebView2 runtime is missing or damaged. Repair or install it from Microsoft, then start REVIVE again.\n\n" } else { "" };
            os::error_box(&format!("REVIVE could not continue.\n\n{hint}{m}"));
        }
    }));
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .setup(|app| {
            app.manage(Arc::new(Shell { app: App::open()?, waiting: Default::default(), running: Default::default(), closing: Default::default() }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![state, scan, troubleshoot, fix, cancel, answer, set_ai_key, set_setting, history, undo, report])
        .on_window_event(|w, e| {
            // Closing during a repair first cancels it, so its changes are undone.
            if let WindowEvent::CloseRequested { api, .. } = e {
                let sh = w.state::<Shared>();
                let running = sh.running.lock().unwrap();
                if let Some((_, c)) = running.as_ref() {
                    api.prevent_close();
                    sh.closing.store(true, std::sync::atomic::Ordering::SeqCst);
                    c.cancel();
                    let _ = w.emit("closing", ());
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("REVIVE could not start");
}
