//! Operating-system access. Everything above this layer is platform-neutral and
//! can be tested with an artificial [`HostEnv`].

use serde::Serialize;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, sync::Mutex};

#[cfg(windows)]
#[path = "windows_impl.rs"]
pub mod os;
#[cfg(not(windows))]
#[path = "other.rs"]
pub mod os;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Hive {
    LocalMachine,
    CurrentUser,
}

/// Registry access. The write methods exist only for compatibility flags; the
/// executor refuses every other key.
pub trait Registry: Send + Sync {
    fn get(&self, hive: Hive, path: &str, name: &str) -> Option<String>;
    fn subkeys(&self, hive: Hive, path: &str) -> Vec<String>;
    fn value_names(&self, hive: Hive, path: &str) -> Vec<String>;
    fn set(&self, hive: Hive, path: &str, name: &str, value: &str) -> anyhow::Result<()>;
    fn delete(&self, hive: Hive, path: &str, name: &str) -> anyhow::Result<()>;
}

/// In-memory registry: used on non-Windows hosts and in tests.
#[derive(Default)]
pub struct MemRegistry(Mutex<BTreeMap<(Hive, String), BTreeMap<String, String>>>);

impl MemRegistry {
    fn key(h: Hive, p: &str) -> (Hive, String) {
        (h, p.trim_matches('\\').to_lowercase())
    }
}

impl Registry for MemRegistry {
    fn get(&self, h: Hive, p: &str, n: &str) -> Option<String> {
        self.0.lock().unwrap().get(&Self::key(h, p))?.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone())
    }
    fn subkeys(&self, h: Hive, p: &str) -> Vec<String> {
        let prefix = format!("{}\\", Self::key(h, p).1);
        let mut v: Vec<String> = self.0.lock().unwrap().keys()
            .filter(|(kh, k)| *kh == h && k.starts_with(&prefix))
            .map(|(_, k)| k[prefix.len()..].split('\\').next().unwrap_or("").to_string())
            .collect();
        v.dedup();
        v
    }
    fn value_names(&self, h: Hive, p: &str) -> Vec<String> {
        self.0.lock().unwrap().get(&Self::key(h, p)).map(|m| m.keys().cloned().collect()).unwrap_or_default()
    }
    fn set(&self, h: Hive, p: &str, n: &str, v: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().entry(Self::key(h, p)).or_default().insert(n.into(), v.into());
        Ok(())
    }
    fn delete(&self, h: Hive, p: &str, n: &str) -> anyhow::Result<()> {
        if let Some(m) = self.0.lock().unwrap().get_mut(&Self::key(h, p)) {
            m.retain(|k, _| !k.eq_ignore_ascii_case(n));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Fixed,
    Removable,
}

#[derive(Clone, Debug, Serialize)]
pub struct Drive {
    pub root: PathBuf,
    pub kind: DriveKind,
    pub free: u64,
    pub total: u64,
}

/// Where things live on this computer, for the current user.
#[derive(Clone)]
pub struct HostEnv {
    pub home: PathBuf,
    pub documents: PathBuf,
    pub roaming: PathBuf,
    pub local: PathBuf,
    pub program_data: PathBuf,
    pub program_files: Vec<PathBuf>,
    pub windows: PathBuf,
    pub desktop: Vec<PathBuf>,
    pub start_menu: Vec<PathBuf>,
    pub drives: Vec<Drive>,
    /// REVIVE's own folder: database, backups, reports.
    pub data: PathBuf,
    pub registry: Arc<dyn Registry>,
    /// Whether running programs may be used to find games. Off in sandboxes, so
    /// tests never pick up something else on the computer.
    pub scan_processes: bool,
}

impl HostEnv {
    pub fn detect() -> HostEnv {
        os::host_env()
    }
    /// A self-contained environment under one folder, for tests.
    pub fn sandbox(root: &std::path::Path) -> HostEnv {
        let h = root.join("Users").join("tester");
        let env = HostEnv {
            documents: h.join("Documents"),
            roaming: h.join("AppData").join("Roaming"),
            local: h.join("AppData").join("Local"),
            desktop: vec![h.join("Desktop")],
            home: h,
            program_data: root.join("ProgramData"),
            program_files: vec![root.join("Program Files"), root.join("Program Files (x86)")],
            windows: root.join("Windows"),
            start_menu: vec![],
            drives: vec![Drive { root: root.into(), kind: DriveKind::Fixed, free: 100 << 30, total: 500 << 30 }],
            data: root.join("revive-data"),
            registry: Arc::new(MemRegistry::default()),
            scan_processes: false,
        };
        for d in [&env.documents, &env.roaming, &env.local, &env.program_data, &env.program_files[0], &env.data] {
            let _ = std::fs::create_dir_all(d);
        }
        env
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Gpu {
    pub name: String,
    pub dedicated_vram: u64,
    pub driver_version: Option<String>,
    pub driver_date: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Memory {
    pub total_ram: u64,
    pub free_ram: u64,
    /// RAM plus page file.
    pub commit_limit: u64,
    pub commit_free: u64,
}

/// What a game's windows say about its health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowState {
    /// This platform cannot tell.
    Unsupported,
    NoWindow,
    Responding,
    Hung,
}

#[derive(Clone, Debug)]
pub struct EventLogEntry {
    pub xml: String,
}
