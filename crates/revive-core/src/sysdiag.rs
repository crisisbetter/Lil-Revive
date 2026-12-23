//! System diagnostics: hardware, drivers, memory, storage, runtimes and running
//! programs that are known to interfere with games.

use crate::{ctx::Ctx, model::*, platform::*, util::*};
use serde::Serialize;
use serde_json::json;
use std::path::Path;

#[derive(Serialize, Clone, Debug)]
pub struct SystemReport {
    pub os: String,
    pub cpu: String,
    pub cores: usize,
    pub memory: Memory,
    pub gpus: Vec<Gpu>,
    pub drives: Vec<Drive>,
    pub runtimes: Vec<String>,
    pub dotnet: Vec<String>,
    pub overlays: Vec<String>,
    pub elevated: bool,
}

/// Programs that hook into games' graphics or input.
const OVERLAYS: &[(&str, &str)] = &[
    ("rtss.exe", "RivaTuner Statistics Server"),
    ("msiafterburner.exe", "MSI Afterburner"),
    ("gameoverlayui.exe", "Steam overlay"),
    ("nvidia share.exe", "NVIDIA overlay"),
    ("nvidia overlay.exe", "NVIDIA overlay"),
    ("discord.exe", "Discord (overlay)"),
    ("overwolf.exe", "Overwolf"),
    ("fraps.exe", "Fraps"),
    ("reshade.exe", "ReShade"),
    ("nahimicsvc64.exe", "Nahimic audio"),
    ("nahimic3.exe", "Nahimic audio"),
];

pub fn collect(ctx: &Ctx) -> SystemReport {
    let sys = sysinfo::System::new().ok().map(|mut s| {
        s.refresh_cpu_all();
        s.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        s
    });
    let r = &ctx.env.registry;
    let mut runtimes = vec![];
    for (h, base) in [(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"), (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall")] {
        for k in r.subkeys(h, base) {
            if let Some(n) = r.get(h, &format!("{base}\\{k}"), "DisplayName") {
                if n.contains("Visual C++") && n.contains("Redistributable") && !runtimes.contains(&n) {
                    runtimes.push(n);
                }
            }
        }
    }
    runtimes.sort();
    let mut dotnet = vec![];
    for (k, label) in [(r"SOFTWARE\Microsoft\NET Framework Setup\NDP\v3.5", "3.5"), (r"SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full", "4.x")] {
        if r.get(Hive::LocalMachine, k, "Install").as_deref() == Some("1") {
            dotnet.push(format!(".NET Framework {}", r.get(Hive::LocalMachine, k, "Version").unwrap_or(label.into())));
        }
    }
    let mut overlays: Vec<String> = sys
        .iter()
        .flat_map(|s| s.processes().values())
        .filter_map(|p| {
            let n = p.name().to_string_lossy().to_lowercase();
            OVERLAYS.iter().find(|(x, _)| *x == n).map(|(_, l)| l.to_string())
        })
        .collect();
    overlays.sort();
    overlays.dedup();
    SystemReport {
        os: sysinfo::System::long_os_version().ok().map(|v| v.to_string()).unwrap_or_else(|| "unknown".into()),
        cpu: sys.as_ref().and_then(|s| s.cpus().first()).map(|c| c.brand().trim().to_string()).unwrap_or_default(),
        cores: sys.as_ref().map(|s| s.cpus().len()).unwrap_or(0),
        memory: os::memory(),
        gpus: os::gpus(),
        drives: ctx.env.drives.clone(),
        runtimes,
        dotnet,
        overlays,
        elevated: os::is_elevated(),
    }
}

/// Turns measurements into evidence. Only states facts; whether they matter for
/// the failure is decided by the reasoning step.
pub fn evidence(ctx: &Ctx, sys: &SystemReport, game: &GameInstall, exe: Option<&Path>) -> Vec<Evidence> {
    let mut out = vec![];
    let gpu = if sys.gpus.is_empty() {
        "graphics card not detected".into()
    } else {
        sys.gpus
            .iter()
            .map(|g| format!("{} ({} VRAM{})", g.name, human(g.dedicated_vram), g.driver_version.as_ref().map(|v| format!(", driver {v}")).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    out.push(
        Evidence::new("system.summary", "System", Severity::Info, format!("{}, {}, {} RAM, {gpu}", sys.os, sys.cpu, human(sys.memory.total_ram)))
            .data(serde_json::to_value(sys).unwrap_or_default()),
    );
    const GB: u64 = 1 << 30;
    let m = &sys.memory;
    if m.total_ram > 0 && m.free_ram < GB {
        out.push(Evidence::new("system.low_ram", "System", Severity::Warning, format!("Only {} of {} RAM is free right now", human(m.free_ram), human(m.total_ram))));
    }
    if m.total_ram > 0 && m.commit_limit <= m.total_ram + GB / 2 && m.total_ram <= 16 * GB {
        out.push(Evidence::new("system.no_pagefile", "System", Severity::Warning, "The Windows page file is off or very small, so games can run out of memory early"));
    }
    if m.commit_limit > 0 && m.commit_free < GB {
        out.push(Evidence::new("system.commit_exhausted", "System", Severity::Problem, format!("Windows has only {} of memory left to hand out", human(m.commit_free))));
    }
    let mut seen: Vec<&Path> = vec![];
    for (p, what) in [(game.install_dir.as_path(), "The game's drive"), (ctx.env.documents.as_path(), "The drive with your documents and saves")] {
        if let Some(d) = sys.drives.iter().filter(|d| is_within(p, &d.root)).max_by_key(|d| d.root.components().count()) {
            if d.free < 2 * GB && !seen.contains(&d.root.as_path()) {
                seen.push(&d.root);
                out.push(Evidence::new("system.disk_full", "System", if d.free < GB / 4 { Severity::Problem } else { Severity::Warning }, format!("{what} ({}) has only {} free", d.root.display(), human(d.free))));
            }
        }
    }
    if !sys.overlays.is_empty() {
        out.push(Evidence::new("system.overlays", "System", Severity::Info, format!("Running programs that hook into games: {}", sys.overlays.join(", "))).data(json!(sys.overlays)));
    }
    if let Some(exe) = exe {
        const LAYERS: &str = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";
        if let Some(flags) = ctx.env.registry.get(Hive::CurrentUser, LAYERS, &exe.display().to_string()) {
            let modes: Vec<&str> = flags.split_whitespace().filter(|f| *f != "~" && *f != "$").collect();
            // DPI and admin settings are ordinary; OS emulation and colour modes break games.
            if modes.iter().any(|f| f.starts_with("WIN") || f.starts_with("VISTA") || f.contains("COLOR") || *f == "640X480") {
                out.push(
                    Evidence::new("system.compat_mode", "System", Severity::Warning, format!("{} runs in a Windows compatibility mode ({})", file_name(exe), modes.join(" ")))
                        .path(exe)
                        .data(json!({ "flags": flags })),
                );
            }
        }
    }
    out
}
