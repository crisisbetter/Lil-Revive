//! Builds a map of one game's files: install, user data, configs, saves, mods,
//! caches and logs. Records metadata only; hashing happens on demand.

use crate::{adapters::GameAdapter, ctx::Ctx, model::GameInstall, security::policy, util::*};
use anyhow::Result;
use serde::Serialize;
use std::path::PathBuf;

#[derive(Default, Clone, Debug, Serialize)]
pub struct FsMap {
    pub install_dir: PathBuf,
    pub user_dirs: Vec<PathBuf>,
    pub install_files: usize,
    pub install_bytes: u64,
    pub executables: Vec<PathBuf>,
    pub configs: Vec<PathBuf>,
    pub logs: Vec<PathBuf>,
    pub dumps: Vec<PathBuf>,
    pub temp: Vec<PathBuf>,
    pub empty_files: Vec<PathBuf>,
    pub unreadable: Vec<PathBuf>,
    pub truncated: bool,
}

const MAX_FILES: usize = 400_000;

/// Per-user folders whose name matches the game.
pub fn guess_user_dirs(ctx: &Ctx, game: &GameInstall) -> Vec<PathBuf> {
    let want = squash(&game.name);
    let e = &ctx.env;
    let mut out = vec![];
    if want.len() < 3 {
        return out;
    }
    for (root, depth) in [
        (e.documents.clone(), 2),
        (e.home.join("Saved Games"), 1),
        (e.roaming.clone(), 2),
        (e.local.clone(), 2),
        (e.home.join("AppData").join("LocalLow"), 2),
    ] {
        let mut it = walkdir::WalkDir::new(root).min_depth(1).max_depth(depth).into_iter();
        while let Some(x) = it.next() {
            let Ok(x) = x else { continue };
            if !x.file_type().is_dir() {
                continue;
            }
            if policy::is_private(std::path::Path::new(x.file_name())) {
                it.skip_current_dir();
            } else if squash(&x.file_name().to_string_lossy()) == want {
                out.push(x.path().to_path_buf());
                it.skip_current_dir();
            }
        }
    }
    out
}

pub fn index(ctx: &Ctx, game: &GameInstall, adapter: &dyn GameAdapter) -> Result<FsMap> {
    let mut m = FsMap { install_dir: game.install_dir.clone(), user_dirs: adapter.user_dirs(ctx, game), ..Default::default() };
    let roots = std::iter::once((game.install_dir.clone(), true)).chain(m.user_dirs.clone().into_iter().map(|d| (d, false)));
    let mut n = 0;
    for (root, install) in roots.collect::<Vec<_>>() {
        for e in walkdir::WalkDir::new(&root) {
            n += 1;
            if n % 512 == 0 {
                ctx.cancel.check()?;
            }
            if n > MAX_FILES {
                m.truncated = true;
                break;
            }
            let e = match e {
                Ok(e) => e,
                Err(err) => {
                    m.unreadable.extend(err.path().map(Into::into));
                    continue;
                }
            };
            if !e.file_type().is_file() {
                continue;
            }
            let len = e.metadata().map(|x| x.len()).unwrap_or(0);
            let p = e.into_path();
            if install {
                m.install_files += 1;
                m.install_bytes += len;
            }
            let ext = ext_lower(&p);
            let name = file_name(&p).to_lowercase();
            if len == 0 && install && matches!(ext.as_str(), "exe" | "dll" | "package" | "pak" | "bsa" | "ba2" | "archive" | "assets" | "big") {
                m.empty_files.push(p.clone());
            }
            match ext.as_str() {
                "exe" if install => m.executables.push(p),
                "ini" | "cfg" | "sgr" | "conf" => m.configs.push(p),
                "mdmp" | "dmp" => m.dumps.push(p),
                "log" => m.logs.push(p),
                "tmp" => m.temp.push(p),
                "txt" | "xml" if ["xcpt", "crash", "error", "exception"].iter().any(|k| name.contains(k)) => m.logs.push(p),
                _ => {}
            }
        }
    }
    Ok(m)
}

/// Main executable when the launcher did not say: the largest one that is not a tool.
pub fn guess_main_exe(m: &FsMap) -> Option<PathBuf> {
    const TOOLS: &[&str] = &["unins", "setup", "install", "crash", "redist", "vc_", "vcredist", "dxsetup", "anticheat", "battleye", "report", "helper", "cef", "dotnet", "touchup", "cleanup", "activation"];
    m.executables
        .iter()
        .filter(|p| {
            let n = file_name(p).to_lowercase();
            !TOOLS.iter().any(|t| n.contains(t)) && !p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("__Installer") || c.as_os_str().eq_ignore_ascii_case("_CommonRedist"))
        })
        .max_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .cloned()
}
