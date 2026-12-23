//! Crash analysis: minidumps, the Windows event log, Windows Error Reporting and
//! game-specific logs are all reduced to comparable [`CrashSignature`]s.

pub mod dump;
pub mod eventlog;
pub mod wer;

use crate::{adapters::GameAdapter, ctx::Ctx, indexer::FsMap, model::*, util::*};
use chrono::{DateTime, Duration, Utc};
use std::path::{Path, PathBuf};

/// Windows status codes that mean "the program failed", with readable names.
pub fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC0000005 => "ACCESS_VIOLATION",
        0xC0000006 => "IN_PAGE_ERROR",
        0xC0000017 => "NO_MEMORY",
        0xC000001D => "ILLEGAL_INSTRUCTION",
        0xC0000094 => "INTEGER_DIVIDE_BY_ZERO",
        0xC0000096 => "PRIVILEGED_INSTRUCTION",
        0xC00000FD => "STACK_OVERFLOW",
        0xC0000135 => "DLL_NOT_FOUND",
        0xC0000139 => "ENTRYPOINT_NOT_FOUND",
        0xC0000142 => "DLL_INIT_FAILED",
        0xC000007B => "INVALID_IMAGE_FORMAT",
        0xC0000374 => "HEAP_CORRUPTION",
        0xC0000409 => "FAIL_FAST",
        0xC0000420 => "ASSERTION_FAILURE",
        0xE0434352 => "CLR_EXCEPTION",
        0xE06D7363 => "CPP_EXCEPTION",
        0x80000003 => "BREAKPOINT",
        0x40000015 => "APPLICATION_EXIT",
        _ => return None,
    })
}

pub fn exception_label(code: u32) -> String {
    exception_name(code).map(String::from).unwrap_or_else(|| format!("0x{code:08X}"))
}

/// Collects crash records for this game, newest first. `since` limits the search
/// to one test run; otherwise the last 60 days count.
pub fn collect(ctx: &Ctx, game: &GameInstall, exe: Option<&Path>, map: &FsMap, adapter: &dyn GameAdapter, since: Option<DateTime<Utc>>) -> (Vec<CrashRecord>, Vec<String>) {
    let from = since.unwrap_or_else(|| Utc::now() - Duration::days(60));
    let mut notes = vec![];
    let mut out = vec![];
    let names: Vec<String> = exe.iter().map(|e| file_name(e).to_lowercase()).chain(adapter.process_names().iter().map(|s| s.to_lowercase())).collect();

    // Dumps: in the game's folders, and in the per-user Windows dump folder.
    let mut dumps: Vec<PathBuf> = map.dumps.clone();
    for d in map.user_dirs.iter().chain(std::iter::once(&map.install_dir)) {
        dumps.extend(list(d, &["mdmp", "dmp"]));
    }
    dumps.extend(list(&ctx.env.local.join("CrashDumps"), &["dmp"]).into_iter().filter(|p| names.iter().any(|n| file_name(p).to_lowercase().starts_with(n))));
    dumps.sort();
    dumps.dedup();
    dumps.retain(|p| mtime(p).is_some_and(|t| t >= from));
    dumps.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
    for p in dumps.into_iter().take(8) {
        match dump::analyze(&p) {
            Ok(r) => out.push(r),
            Err(e) => notes.push(format!("{} could not be read as a crash dump: {e}", file_name(&p))),
        }
    }
    out.extend(adapter.crash_records(map, from));
    match eventlog::crashes(&names, from) {
        Ok(r) => out.extend(r),
        Err(e) => notes.push(format!("Windows event log not used: {e:#}")),
    }
    out.extend(wer::reports(&ctx.env, &names, from));
    let _ = game;
    out.sort_by_key(|r| std::cmp::Reverse(r.time));
    (out, notes)
}

pub fn list(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && exts.contains(&ext_lower(p).as_str()))
        .collect()
}

/// Groups records of the same crash. One crash often shows up in several sources
/// at once, so records within 30 seconds count once.
pub fn summarize(records: &[CrashRecord]) -> Vec<(CrashSignature, usize, Vec<String>)> {
    let mut groups: Vec<(CrashSignature, Vec<Option<DateTime<Utc>>>, Vec<String>)> = vec![];
    for r in records {
        if r.signature == CrashSignature::default() {
            continue;
        }
        let g = match groups.iter_mut().find(|g| g.0.same_as(&r.signature) == Some(true)) {
            Some(g) => g,
            None => {
                groups.push((r.signature.clone(), vec![], vec![]));
                groups.last_mut().unwrap()
            }
        };
        if g.0.module.is_none() {
            g.0 = r.signature.clone();
        }
        let dup = r.time.is_some() && g.1.iter().flatten().any(|t| (*t - r.time.unwrap()).num_seconds().abs() <= 30);
        if !dup {
            g.1.push(r.time);
        }
        if !g.2.contains(&r.source) {
            g.2.push(r.source.clone());
        }
    }
    let mut v: Vec<_> = groups.into_iter().map(|(s, t, src)| (s, t.len(), src)).collect();
    v.sort_by_key(|g| std::cmp::Reverse(g.1));
    v
}
