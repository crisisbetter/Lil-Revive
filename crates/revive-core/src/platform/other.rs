//! Non-Windows host: enough for development and unit tests. Anything Windows-only
//! reports itself as unavailable; nothing is simulated.
use super::*;
use std::path::Path;

pub fn host_env() -> HostEnv {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
    HostEnv {
        documents: home.join("Documents"),
        roaming: home.join(".config"),
        local: home.join(".local/share"),
        desktop: vec![home.join("Desktop")],
        program_data: "/var/lib".into(),
        program_files: vec!["/opt".into(), home.join("Games")],
        windows: "/nonexistent".into(),
        start_menu: vec![],
        drives: vec![],
        data: std::env::var_os("REVIVE_DATA").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share/revive")),
        scan_processes: true,
        registry: Arc::new(MemRegistry::default()),
        home,
    }
}
pub fn memory() -> Memory {
    let Ok(mut s) = sysinfo::System::new() else { return Memory::default() };
    s.refresh_memory();
    Memory { total_ram: s.total_memory(), free_ram: s.available_memory(), commit_limit: s.total_memory() + s.total_swap(), commit_free: s.available_memory() + s.free_swap() }
}
pub fn gpus() -> Vec<Gpu> { vec![] }
pub fn event_log(_channel: &str, _query: &str, _max: usize) -> anyhow::Result<Vec<EventLogEntry>> {
    anyhow::bail!("the Windows event log is not available on this system")
}
pub fn open_uri(_uri: &str) -> anyhow::Result<()> { anyhow::bail!("launcher links need Windows") }
pub fn window_state(_pids: &[u32]) -> WindowState { WindowState::Unsupported }
pub fn window_titles(_pids: &[u32]) -> Vec<String> { vec![] }
pub fn close_windows(_pids: &[u32]) {}
pub struct ExitWatch;
impl ExitWatch {
    pub fn open(_pid: u32) -> Option<Self> { None }
    pub fn exit_code(&self) -> Option<u32> { None }
}
pub fn gpu_usage(_pid: u32) -> (Option<f32>, Option<u64>) { (None, None) }
pub fn cred_set(_name: &str, _secret: &str) -> anyhow::Result<()> { anyhow::bail!("secure key storage needs Windows Credential Manager") }
pub fn cred_get(_name: &str) -> Option<String> { None }
pub fn cred_delete(_name: &str) -> anyhow::Result<()> { Ok(()) }
pub fn is_elevated() -> bool { false }
pub fn is_reparse_point(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}
pub fn error_box(text: &str) { eprintln!("{text}"); }
pub fn on_one_core<T>(f: impl FnOnce() -> T) -> T { f() }
