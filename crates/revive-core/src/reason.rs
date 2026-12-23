//! Turns evidence into ranked hypotheses. Works without any AI; an AI provider can
//! add or re-rank hypotheses, but uses the same structures and limits.

use crate::{
    adapters::{from_evidence, sims3::repair_files, GameAdapter},
    indexer::FsMap,
    model::*,
    util::*,
};
use std::path::PathBuf;

const GPU_MODULES: &[(&str, &str)] = &[
    ("nvd3dum", "NVIDIA"), ("nvwgf2um", "NVIDIA"), ("nvldumd", "NVIDIA"), ("nvoglv", "NVIDIA"), ("nvgpucomp", "NVIDIA"),
    ("atidxx", "AMD"), ("atiumd", "AMD"), ("amdxx", "AMD"), ("amdxc", "AMD"), ("atio6axx", "AMD"),
    ("igd", "Intel"), ("ig9icd", "Intel"), ("igxelp", "Intel"),
];
const HOOK_MODULES: &[(&str, &str)] = &[
    ("rtsshooks", "RivaTuner Statistics Server"), ("gameoverlayrenderer", "the Steam overlay"), ("discordhook", "the Discord overlay"),
    ("nvspcap", "the NVIDIA overlay"), ("owclient", "Overwolf"), ("nahimic", "Nahimic audio"), ("fraps", "Fraps"), ("reshade", "ReShade"),
];
/// System DLL names that, inside a game folder, are third-party injectors.
pub const PROXY_DLLS: &[&str] = &["d3d9.dll", "d3d10.dll", "d3d11.dll", "dxgi.dll", "dinput8.dll", "dsound.dll", "opengl32.dll", "winmm.dll", "version.dll"];

pub fn proxy_dlls(exe: Option<&std::path::Path>) -> Vec<PathBuf> {
    exe.and_then(|e| e.parent()).map(|d| PROXY_DLLS.iter().map(|n| d.join(n)).filter(|p| p.is_file()).collect()).unwrap_or_default()
}

fn manual(text: &str, reason: &str, expected: &str) -> RepairAction {
    RepairAction::new(ActionKind::Manual { instructions: text.into() }, reason, expected)
}

fn hyp(cause: &str, title: String, why: String, confidence: f32, supports: Vec<String>, mut a: RepairAction) -> Hypothesis {
    a.evidence = supports.clone();
    Hypothesis { cause: cause.into(), title, explanation: why, confidence, status: HypothesisStatus::Suspected, supports, contradicts: vec![], depends_on: vec![], actions: vec![a] }
}

/// Recomputes hypotheses from the case, keeping what tests have already settled.
pub fn hypothesize(case: &mut Case, map: &FsMap, adapter: &dyn GameAdapter, past: &[String]) {
    let mut new = generic(case);
    new.extend(adapter.hypotheses(case, map));
    let ai: Vec<Hypothesis> = case.hypotheses.iter().filter(|h| h.cause.starts_with("ai.")).cloned().collect();
    new.extend(ai);
    let mut merged: Vec<Hypothesis> = vec![];
    for mut h in new {
        if past.contains(&h.cause) {
            h.confidence = combine(h.confidence, 0.15);
            h.explanation.push_str(" The same cause was confirmed for this game before.");
        }
        match merged.iter_mut().find(|m| m.cause == h.cause) {
            Some(m) => {
                m.confidence = combine(m.confidence, h.confidence);
                m.supports.extend(h.supports);
                m.supports.sort();
                m.supports.dedup();
                for a in h.actions {
                    if !m.actions.iter().any(|x| x.kind == a.kind) {
                        m.actions.push(a);
                    }
                }
            }
            None => merged.push(h),
        }
    }
    for m in &mut merged {
        if let Some(old) = case.hypotheses.iter().find(|o| o.cause == m.cause) {
            if matches!(old.status, HypothesisStatus::Refuted | HypothesisStatus::Confirmed) {
                m.status = old.status;
                m.confidence = old.confidence;
                m.contradicts = old.contradicts.clone();
            }
        }
        // Certainty has to come from a test.
        if m.status != HypothesisStatus::Confirmed {
            m.confidence = m.confidence.min(0.95);
        }
    }
    for old in &case.hypotheses {
        if matches!(old.status, HypothesisStatus::Refuted | HypothesisStatus::Confirmed) && !merged.iter().any(|m| m.cause == old.cause) {
            merged.push(old.clone());
        }
    }
    merged.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    case.hypotheses = merged;
}

/// Independent evidence for one cause adds up without exceeding 1.
fn combine(a: f32, b: f32) -> f32 {
    1.0 - (1.0 - a) * (1.0 - b)
}

fn generic(case: &Case) -> Vec<Hypothesis> {
    let startup = case.symptoms.iter().any(|s| s.kind == SymptomKind::Startup);
    let mut out = vec![];
    for e in case.with_code("deps.missing_dll") {
        let (dll, pkg) = (e.data["dll"].as_str().unwrap_or("a DLL"), e.data["package"].as_str());
        let arch = if e.data["x64"].as_bool() == Some(true) { "x64" } else { "x86" };
        let (cause, a) = match pkg {
            Some(p) => (
                "deps.runtime",
                manual(&format!("Install \"{p}\" ({arch}) from Microsoft's website. REVIVE does not download or run installers. Tell me when it is installed."), &format!("{dll} belongs to this package"), "Windows can load the game"),
            ),
            None => ("integrity.files", RepairAction::new(repair_files(&case.game), format!("{dll} is missing and is not a known runtime"), "The launcher restores the file")),
        };
        let mut h = hyp(cause, format!("{dll} is missing"), "Windows cannot start a program when a library it links to is absent.".into(), if startup { 0.95 } else { 0.5 }, vec![e.id.clone()], a);
        h.status = HypothesisStatus::Supported;
        out.push(h);
    }
    out.extend(from_evidence(
        case,
        &["integrity.steam_incomplete", "integrity.missing_files", "integrity.empty_files", "integrity.bad_exe", "integrity.no_exe", "integrity.empty_install", "integrity.steam_manifest_bad"],
        "integrity.files",
        "Game files are missing or damaged",
        "Part of the installation does not match what the store delivered.",
        0.8,
        |_| repair_files(&case.game),
        "The launcher restores the original files",
    ));
    out.extend(from_evidence(case, &["integrity.modified_files"], "integrity.modified", "Changed game files", "Some files differ from the originals. That can be corruption or an intended modification.", 0.3, |_| repair_files(&case.game), "The launcher restores the original files"));
    if let Some(e) = case.with_code("system.compat_mode").next() {
        if let Some(exe) = e.paths.first() {
            out.push(hyp("system.compat_mode", "A Windows compatibility mode is set".into(), "Compatibility modes make Windows imitate older versions, which often breaks games that run fine without them.".into(), 0.4, vec![e.id.clone()], RepairAction::new(ActionKind::ClearCompatFlags { exe: exe.clone() }, e.summary.clone(), "The game sees the real Windows version")));
        }
    }
    if let Some(e) = case.with_code("system.disk_full").next() {
        let c = if e.severity == Severity::Problem { 0.7 } else { 0.25 };
        out.push(hyp("system.disk_full", "The drive is nearly full".into(), "Games need room for saves, caches and the page file.".into(), c, vec![e.id.clone()], manual("Free at least 5 GB on that drive, then tell me to test again.", &e.summary, "The game can write its files")));
    }
    for (code, c) in [("system.commit_exhausted", 0.7), ("system.no_pagefile", 0.25)] {
        if let Some(e) = case.with_code(code).next() {
            out.push(hyp("system.memory", "Windows runs out of memory".into(), "When neither RAM nor page file has room, programs crash.".into(), c, vec![e.id.clone()], manual("Close other programs, and let Windows manage the page file automatically (System > Advanced system settings > Performance > Advanced > Virtual memory). Tell me when done.", &e.summary, "Enough memory is available")));
        }
    }
    let gpu = case.with_code("crash.summary").map(|e| e.id.clone()).collect::<Vec<_>>();
    let proxies: Vec<&Evidence> = case.with_code("system.injected_dll").collect();
    let mut seen: Vec<&str> = vec![];
    for r in &case.crashes {
        let m = r.signature.module.as_deref().unwrap_or("").to_lowercase();
        if m.is_empty() {
            continue;
        }
        if let Some((_, v)) = GPU_MODULES.iter().find(|(p, _)| m.starts_with(p)) {
            if !seen.contains(v) {
                seen.push(v);
                out.push(hyp("graphics.driver", format!("Crash inside the {v} graphics driver"), "The failing instruction was in the driver. The driver itself, an overlay or bad data from the game can cause that.".into(), 0.45, gpu.clone(), manual(&format!("Install the current graphics driver from {v}'s website, restart Windows, then tell me to test again."), &format!("Crash in {m}"), "The driver no longer fails")));
            }
        }
        if let Some((_, n)) = HOOK_MODULES.iter().find(|(p, _)| m.starts_with(p)) {
            if !seen.contains(n) {
                seen.push(n);
                out.push(hyp("system.overlay", format!("{n} crashed inside the game"), "The failing module belongs to a program that hooks into games.".into(), 0.75, gpu.clone(), manual(&format!("Close {n} completely, including its tray icon, then tell me to test again."), &format!("Crash in {m}"), "The game runs without the hook")));
            }
        }
        for e in &proxies {
            if e.paths.iter().any(|p| file_name(p).eq_ignore_ascii_case(&m)) {
                out.push(hyp("system.injected_dll", format!("Crash inside {m}, which a mod added to the game folder"), "This DLL replaces a Windows component for the game only.".into(), 0.7, vec![e.id.clone()], RepairAction::new(ActionKind::Quarantine { paths: e.paths.clone() }, e.summary.clone(), "The game uses the Windows version of the DLL")));
            }
        }
    }
    if startup {
        for e in proxies {
            out.push(hyp("system.injected_dll", "Third-party DLLs in the game folder".into(), "Graphics or script injectors run before the game does, so a broken one stops the start.".into(), 0.3, vec![e.id.clone()], RepairAction::new(ActionKind::Quarantine { paths: e.paths.clone() }, e.summary.clone(), "The game uses the Windows versions of these DLLs")));
        }
    }
    out
}

/// Next strategy worth trying: the most promising untried action, cheap and safe
/// ones first when the odds are similar.
pub fn next_action(case: &Case, tried: &[String]) -> Option<(usize, usize)> {
    let mut best: Option<((usize, usize), f32)> = None;
    for (hi, h) in case.hypotheses.iter().enumerate() {
        if matches!(h.status, HypothesisStatus::Refuted | HypothesisStatus::Confirmed) || h.confidence < 0.04 {
            continue;
        }
        // Wait while a cause this one depends on is still open and actionable.
        let blocked = h.depends_on.iter().any(|d| {
            case.hypotheses.iter().any(|o| &o.cause == d && !matches!(o.status, HypothesisStatus::Refuted | HypothesisStatus::Confirmed) && o.actions.iter().any(|a| !tried.contains(&a.fingerprint())))
        });
        if blocked {
            continue;
        }
        for (ai, a) in h.actions.iter().enumerate() {
            if tried.contains(&a.fingerprint()) {
                continue;
            }
            let cost = match (&a.kind, a.risk) {
                (ActionKind::Manual { .. }, _) => 0.55,
                (ActionKind::IsolateMods {}, _) => 0.8,
                (_, Risk::Low) => 1.0,
                (_, Risk::Moderate) => 0.9,
                (_, Risk::High) => 0.7,
            };
            let score = h.confidence * cost;
            if best.is_none_or(|(_, s)| score > s) {
                best = Some(((hi, ai), score));
            }
        }
    }
    best.map(|b| b.0)
}
