//! Game discovery: launcher records first, then shortcuts, running games and a
//! bounded folder scan. Works on every authorised local drive.

pub mod lnk;
pub mod vdf;

use crate::{
    ctx::{Ctx, EventKind},
    model::{GameInstall, Store},
    platform::{Hive, HostEnv},
    security::policy,
    util::{decode_text, ext_lower, file_name, is_within, squash},
};
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

const WOW: &str = r"SOFTWARE\WOW6432Node";

fn game(name: &str, store: Store, id: Option<String>, dir: PathBuf, via: &str) -> GameInstall {
    GameInstall {
        id: String::new(),
        name: name.replace(['™', '®'], "").split_whitespace().collect::<Vec<_>>().join(" "),
        store,
        store_id: id,
        install_dir: dir,
        executable: None,
        launch_uri: None,
        found_via: vec![via.into()],
        manifest: None,
    }
}

/// Finds games on this computer. Every entry's folder was seen to exist.
pub fn discover(ctx: &Ctx, extra_roots: &[PathBuf], excluded: &[PathBuf]) -> Result<Vec<GameInstall>> {
    let env = &ctx.env;
    let mut found: Vec<GameInstall> = vec![];
    type Source = (&'static str, fn(&HostEnv) -> Vec<GameInstall>);
    let sources: [Source; 7] = [
        ("Steam", steam),
        ("Epic Games", epic),
        ("EA App", ea),
        ("Ubisoft Connect", ubisoft),
        ("GOG", gog),
        ("Xbox / Microsoft Store", xbox),
        ("installed programs", uninstall_entries),
    ];
    for (name, f) in sources {
        ctx.cancel.check()?;
        let g = f(env);
        if !g.is_empty() {
            ctx.say(EventKind::Discovery, format!("{name}: {} game record(s)", g.len()));
        }
        found.extend(g);
    }
    found.extend(shortcuts(env));
    if env.scan_processes {
        found.extend(processes());
    }
    ctx.cancel.check()?;
    found.extend(standalone(ctx, extra_roots)?);
    let mut merged = merge(found);
    merged.retain(|g| !excluded.iter().any(|x| is_within(&g.install_dir, x)));
    Ok(merged)
}

fn merge(found: Vec<GameInstall>) -> Vec<GameInstall> {
    let mut out: Vec<GameInstall> = vec![];
    for g in found {
        if !g.install_dir.is_dir() {
            continue; // stale launcher record
        }
        let same = |a: &GameInstall| {
            is_within(&a.install_dir, &g.install_dir) && is_within(&g.install_dir, &a.install_dir)
        };
        // A shortcut or running process may point inside a known install.
        let weak = g.store == Store::Standalone;
        if let Some(o) = out.iter_mut().find(|a| same(a) || (weak && is_within(&g.install_dir, &a.install_dir))) {
            for v in g.found_via {
                if !o.found_via.contains(&v) {
                    o.found_via.push(v);
                }
            }
            if matches!(o.store, Store::Standalone | Store::Registry) && !matches!(g.store, Store::Standalone | Store::Registry) {
                o.store = g.store;
                o.name = g.name;
                o.store_id = g.store_id;
            }
            o.launch_uri = o.launch_uri.take().or(g.launch_uri);
            o.executable = o.executable.take().or(g.executable);
            o.manifest = o.manifest.take().or(g.manifest);
        } else {
            out.push(g);
        }
    }
    for g in &mut out {
        g.id = crate::util::sha256_hex(g.install_dir.to_string_lossy().to_lowercase().as_bytes())[..16].into();
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    out
}

pub fn steam_roots(env: &HostEnv) -> Vec<PathBuf> {
    let r = &env.registry;
    let mut v: Vec<PathBuf> = [
        r.get(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath"),
        r.get(Hive::LocalMachine, &format!(r"{WOW}\Valve\Steam"), "InstallPath"),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .collect();
    v.extend(env.program_files.iter().map(|p| p.join("Steam")));
    let mut libs: Vec<PathBuf> = vec![];
    for root in v {
        for f in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let Ok(b) = fs::read(root.join(f)) else { continue };
            let doc = vdf::parse(&decode_text(&b));
            if let Some(n) = doc.node("libraryfolders") {
                for (k, c) in &n.children {
                    match c {
                        vdf::Value::Node(n) => libs.extend(n.text("path").map(PathBuf::from)),
                        // Older clients: "1" "D:\\SteamLibrary"
                        vdf::Value::Text(t) if k.parse::<u32>().is_ok() => libs.push(t.into()),
                        _ => {}
                    }
                }
            }
        }
        libs.push(root);
    }
    // A library on a drive that Steam forgot about still has this folder.
    libs.extend(env.drives.iter().flat_map(|d| [d.root.join("SteamLibrary"), d.root.join("Steam")]));
    let mut out: Vec<PathBuf> = vec![];
    for l in libs {
        if l.join("steamapps").is_dir() && !out.iter().any(|o| is_within(o, &l) && is_within(&l, o)) {
            out.push(l);
        }
    }
    out
}

fn steam(env: &HostEnv) -> Vec<GameInstall> {
    let mut out = vec![];
    for lib in steam_roots(env) {
        for e in fs::read_dir(lib.join("steamapps")).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if !(n.starts_with("appmanifest_") && n.ends_with(".acf")) {
                continue;
            }
            let Ok(b) = fs::read(e.path()) else { continue };
            let doc = vdf::parse(&decode_text(&b));
            let Some(s) = doc.node("AppState") else { continue };
            let (Some(id), Some(name), Some(dir)) = (s.text("appid"), s.text("name"), s.text("installdir")) else { continue };
            if name.contains("Steamworks Common") || name.starts_with("Proton") || name.contains("Steam Linux Runtime") || dir.contains("..") {
                continue;
            }
            let mut g = game(name, Store::Steam, Some(id.into()), lib.join("steamapps").join("common").join(dir), "Steam library");
            g.launch_uri = Some(format!("steam://rungameid/{id}"));
            g.manifest = Some(e.path());
            out.push(g);
        }
    }
    out
}

fn epic(env: &HostEnv) -> Vec<GameInstall> {
    let dir = env.program_data.join("Epic/EpicGamesLauncher/Data/Manifests");
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| ext_lower(&e.path()) == "item")
        .filter_map(|e| {
            let j: serde_json::Value = serde_json::from_str(&decode_text(&fs::read(e.path()).ok()?)).ok()?;
            let s = |k: &str| j[k].as_str().filter(|s| !s.is_empty());
            let loc = PathBuf::from(s("InstallLocation")?);
            let mut g = game(s("DisplayName")?, Store::Epic, s("AppName").map(Into::into), loc.clone(), "Epic manifest");
            g.executable = s("LaunchExecutable").map(|x| loc.join(x)).filter(|p| p.is_file());
            if let (Some(ns), Some(item), Some(app)) = (s("CatalogNamespace"), s("CatalogItemId"), s("AppName")) {
                g.launch_uri = Some(format!("com.epicgames.launcher://apps/{ns}%3A{item}%3A{app}?action=launch&silent=true"));
            }
            Some(g)
        })
        .collect()
}

fn ea(env: &HostEnv) -> Vec<GameInstall> {
    let r = &env.registry;
    let mut out = vec![];
    let mut add = |name: &str, key: String| {
        for v in ["Install Dir", "InstallDir", "Install Location"] {
            if let Some(d) = r.get(Hive::LocalMachine, &key, v) {
                out.push(game(name, Store::EaApp, None, d.trim_matches('"').trim_end_matches(['\\', '/']).into(), "EA registry record"));
                return;
            }
        }
    };
    for base in [r"SOFTWARE\EA Games", r"SOFTWARE\WOW6432Node\EA Games", r"SOFTWARE\Electronic Arts", r"SOFTWARE\WOW6432Node\Electronic Arts", r"SOFTWARE\Maxis", r"SOFTWARE\WOW6432Node\Maxis"] {
        for k in r.subkeys(Hive::LocalMachine, base) {
            add(&k, format!("{base}\\{k}"));
        }
    }
    // Expansion packs have sibling keys here; only the base game is a game.
    for base in [r"SOFTWARE\WOW6432Node\Sims\The Sims 3", r"SOFTWARE\Sims\The Sims 3", r"SOFTWARE\WOW6432Node\Sims(Steam)\The Sims 3"] {
        add("The Sims 3", base.into());
    }
    for pf in env.program_files.iter().cloned().chain(env.drives.iter().map(|d| d.root.clone())) {
        for sub in ["EA Games", "Origin Games", "Electronic Arts"] {
            for e in fs::read_dir(pf.join(sub)).into_iter().flatten().flatten() {
                if e.path().join("__Installer").is_dir() || looks_like_game(&e.path()) {
                    out.push(game(&file_name(&e.path()), Store::EaApp, None, e.path(), "EA games folder"));
                }
            }
        }
    }
    out
}

fn ubisoft(env: &HostEnv) -> Vec<GameInstall> {
    let base = format!(r"{WOW}\Ubisoft\Launcher\Installs");
    env.registry
        .subkeys(Hive::LocalMachine, &base)
        .into_iter()
        .filter_map(|id| {
            let d = PathBuf::from(env.registry.get(Hive::LocalMachine, &format!("{base}\\{id}"), "InstallDir")?);
            let mut g = game(&file_name(&d), Store::Ubisoft, Some(id.clone()), d, "Ubisoft Connect record");
            g.launch_uri = Some(format!("uplay://launch/{id}/0"));
            Some(g)
        })
        .collect()
}

fn gog(env: &HostEnv) -> Vec<GameInstall> {
    let base = format!(r"{WOW}\GOG.com\Games");
    let r = &env.registry;
    r.subkeys(Hive::LocalMachine, &base)
        .into_iter()
        .filter_map(|id| {
            let k = format!("{base}\\{id}");
            if r.get(Hive::LocalMachine, &k, "dependsOn").is_some_and(|d| !d.is_empty()) {
                return None; // DLC
            }
            let d = PathBuf::from(r.get(Hive::LocalMachine, &k, "path")?);
            let mut g = game(&r.get(Hive::LocalMachine, &k, "gameName")?, Store::Gog, Some(id), d, "GOG record");
            g.executable = r.get(Hive::LocalMachine, &k, "exe").map(PathBuf::from).filter(|p| p.is_file());
            Some(g)
        })
        .collect()
}

fn xbox(env: &HostEnv) -> Vec<GameInstall> {
    let mut out = vec![];
    for d in &env.drives {
        let mut root = d.root.join("XboxGames");
        // `.GamingRoot`: "RGBX", u32 count, then a UTF-16 relative path.
        if let Ok(b) = fs::read(d.root.join(".GamingRoot")) {
            if b.starts_with(b"RGBX") && b.len() > 8 {
                let w: Vec<u16> = b[8..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
                let rel = String::from_utf16_lossy(&w);
                if !rel.contains("..") {
                    root = d.root.join(rel.trim_start_matches(['\\', '/']));
                }
            }
        }
        for e in fs::read_dir(root).into_iter().flatten().flatten() {
            let c = e.path().join("Content");
            if c.join("MicrosoftGame.config").is_file() {
                out.push(game(&file_name(&e.path()), Store::Xbox, None, c, "Xbox games folder"));
            }
        }
    }
    out
}

fn uninstall_entries(env: &HostEnv) -> Vec<GameInstall> {
    const U: &str = r"Microsoft\Windows\CurrentVersion\Uninstall";
    let r = &env.registry;
    let mut out = vec![];
    for (h, base) in [
        (Hive::LocalMachine, format!(r"SOFTWARE\{U}")),
        (Hive::LocalMachine, format!(r"{WOW}\{U}")),
        (Hive::CurrentUser, format!(r"Software\{U}")),
    ] {
        for k in r.subkeys(h, &base) {
            let key = format!("{base}\\{k}");
            let (Some(name), Some(loc)) = (r.get(h, &key, "DisplayName"), r.get(h, &key, "InstallLocation")) else { continue };
            let loc = PathBuf::from(loc.trim_matches('"').trim_end_matches(['\\', '/']));
            if loc.is_absolute() && !policy::is_private(&loc) && looks_like_game(&loc) {
                out.push(game(&name, Store::Registry, None, loc, "Windows installed programs"));
            }
        }
    }
    out
}

fn shortcuts(env: &HostEnv) -> Vec<GameInstall> {
    let mut out = vec![];
    for root in env.desktop.iter().chain(&env.start_menu) {
        for e in walkdir::WalkDir::new(root).max_depth(4).into_iter().flatten() {
            if ext_lower(e.path()) != "lnk" || e.metadata().map(|m| m.len() > 1 << 20).unwrap_or(true) {
                continue;
            }
            let Some(t) = fs::read(e.path()).ok().and_then(|b| lnk::target(&b)) else { continue };
            if let Some(d) = game_root_of(&t) {
                let mut g = game(&file_name(&d), Store::Standalone, None, d, "Windows shortcut");
                g.executable = Some(t);
                out.push(g);
            }
        }
    }
    out
}

fn processes() -> Vec<GameInstall> {
    let Ok(mut s) = sysinfo::System::new() else { return vec![] };
    s.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    s.processes()
        .values()
        .filter_map(|p| {
            let exe = p.exe()?;
            let d = game_root_of(exe)?;
            let mut g = game(&file_name(&d), Store::Standalone, None, d, "running process");
            g.executable = Some(exe.to_path_buf());
            Some(g)
        })
        .collect()
}

/// Nearest folder above an executable that looks like a game.
fn game_root_of(exe: &Path) -> Option<PathBuf> {
    if ext_lower(exe) != "exe" || policy::is_private(exe) {
        return None;
    }
    exe.ancestors().skip(1).take(4).filter(|d| d.components().count() > 2).find(|d| looks_like_game(d)).map(Into::into)
}

/// Files that ship with games and practically nothing else.
pub fn looks_like_game(dir: &Path) -> bool {
    const MARKERS: &[&str] = &[
        "UnityPlayer.dll", "steam_api.dll", "steam_api64.dll", "Engine/Binaries", "Galaxy64.dll", "Galaxy.dll", "data.win",
        "Game/Bin/TS3.exe", "Game/Bin/TS3W.exe", "Game/Bin/TS4_x64.exe", "MicrosoftGame.config", "Stardew Valley.dll", "eossdk-win64-shipping.dll",
        "nw.pak", "renpy",
    ];
    if MARKERS.iter().any(|m| dir.join(m).exists()) {
        return true;
    }
    fs::read_dir(dir).into_iter().flatten().flatten().take(400).any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        (n.starts_with("goggame-") && n.ends_with(".info")) || (n.ends_with("_data") && e.path().join("globalgamemanagers").exists())
    })
}

/// Looks two levels below the usual places on each drive. Bounded so that it
/// stays quick and never wanders through personal folders.
fn standalone(ctx: &Ctx, extra: &[PathBuf]) -> Result<Vec<GameInstall>> {
    let mut roots: Vec<(PathBuf, usize)> = vec![];
    for d in &ctx.env.drives {
        roots.push((d.root.clone(), 1));
        for n in ["Games", "Game", "Program Files/Games", "GOG Games", "Epic Games", "My Games"] {
            roots.push((d.root.join(n), 2));
        }
    }
    roots.extend(ctx.env.program_files.iter().map(|p| (p.clone(), 2)));
    roots.extend(extra.iter().map(|p| (p.clone(), 3)));
    let mut out = vec![];
    for (r, depth) in roots {
        if looks_like_game(&r) && r.components().count() > 1 {
            out.push(game(&file_name(&r), Store::Standalone, None, r.clone(), "folder scan"));
            continue;
        }
        let mut it = walkdir::WalkDir::new(&r).min_depth(1).max_depth(depth).into_iter();
        while let Some(e) = it.next() {
            ctx.cancel.check()?;
            let Ok(e) = e else { continue };
            if !e.file_type().is_dir() {
                continue;
            }
            if policy::is_private(Path::new(e.file_name())) || e.path() == ctx.env.home || is_within(e.path(), &ctx.env.data) || is_within(e.path(), &ctx.env.windows) {
                it.skip_current_dir();
            } else if looks_like_game(e.path()) {
                out.push(game(&file_name(e.path()), Store::Standalone, None, e.path().into(), "folder scan"));
                it.skip_current_dir();
            }
        }
    }
    Ok(out)
}

/// Resolves what the owner typed ("the sims 3 crashes when I load a save") into
/// matching games, best first. Several results mean the text was ambiguous.
pub fn match_query<'a>(query: &str, games: &'a [GameInstall]) -> Vec<&'a GameInstall> {
    if let Some(g) = games.iter().find(|g| g.id == query) {
        return vec![g];
    }
    let q = squash(query);
    if q.is_empty() {
        return vec![];
    }
    let mut hits: Vec<(usize, &GameInstall)> = games
        .iter()
        .filter_map(|g| {
            let n = squash(&g.name);
            let short = n.strip_prefix("the").unwrap_or(&n);
            if n.is_empty() {
                None
            } else if n == q || short == q {
                Some((10_000, g))
            } else if short.len() >= 4 && q.contains(short) {
                Some((1_000 + short.len(), g)) // name inside a sentence; longest wins
            } else if q.len() >= 3 && n.contains(&q) {
                Some((100, g))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    let best = hits.first().map(|h| h.0).unwrap_or(0);
    hits.into_iter().filter(|(s, _)| *s == best).map(|(_, g)| g).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: PathBuf, b: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b).unwrap();
    }

    #[test]
    fn finds_steam_epic_gog_ea_and_ignores_stale_records() {
        let t = tempfile::tempdir().unwrap();
        let env = HostEnv::sandbox(t.path());
        let lib = t.path().join("SecondDrive/SteamLibrary");
        let esc = |p: &Path| p.display().to_string().replace('\\', "\\\\");
        touch(env.program_files[1].join("Steam/steamapps/libraryfolders.vdf"), &format!("\"libraryfolders\"\n{{\n \"1\" {{ \"path\" \"{}\" }}\n}}", esc(&lib)));
        touch(lib.join("steamapps/appmanifest_47890.acf"), "\"AppState\" { \"appid\" \"47890\" \"name\" \"The Sims™ 3\" \"installdir\" \"The Sims 3\" }");
        touch(lib.join("steamapps/appmanifest_1.acf"), "\"AppState\" { \"appid\" \"1\" \"name\" \"Gone\" \"installdir\" \"Gone\" }");
        touch(lib.join("steamapps/common/The Sims 3/Game/Bin/TS3W.exe"), "");
        let ep = t.path().join("E/Hades");
        touch(ep.join("Hades.exe"), "");
        touch(env.program_data.join("Epic/EpicGamesLauncher/Data/Manifests/a.item"), &format!(r#"{{"DisplayName":"Hades","InstallLocation":"{}","LaunchExecutable":"Hades.exe","AppName":"Min"}}"#, esc(&ep)));
        let gg = t.path().join("G/Witcher");
        touch(gg.join("w.exe"), "");
        let k = r"SOFTWARE\WOW6432Node\GOG.com\Games\12";
        env.registry.set(Hive::LocalMachine, k, "path", gg.to_str().unwrap()).unwrap();
        env.registry.set(Hive::LocalMachine, k, "gameName", "The Witcher").unwrap();
        let all = merge([steam(&env), epic(&env), gog(&env)].concat());
        let names: Vec<_> = all.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Hades", "The Sims 3", "The Witcher"]);
        assert_eq!(all[1].launch_uri.as_deref(), Some("steam://rungameid/47890"));
        assert_eq!(match_query("Sims 3 crashes when loading", &all)[0].name, "The Sims 3");
        assert!(match_query("doom", &all).is_empty());
    }
}
