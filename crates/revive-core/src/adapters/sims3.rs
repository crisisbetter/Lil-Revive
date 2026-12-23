//! The Sims 3 specialist.
//!
//! Rules here look for concrete evidence in this installation; a known issue is
//! only reported when its trace is actually present.

use super::*;
use crate::mods::{dbpf, sims3pack};
use regex::Regex;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    sync::LazyLock,
};

pub struct Sims3;

/// Rebuilt by the game at the next start. DCCache is deliberately absent: its
/// `.dbc` files hold installed store content and are *not* a cache.
const CACHES: &[&str] = &["CASPartCache.package", "compositorCache.package", "scriptCache.package", "simCompositorCache.package", "socialCache.package"];
const CACHE_DIRS: &[&str] = &["WorldCaches"];

const RESOURCE_CFG: &str = "Priority 500\r\n\
PackedFile Packages/*.package\r\n\
PackedFile Packages/*/*.package\r\n\
PackedFile Packages/*/*/*.package\r\n\
PackedFile Packages/*/*/*/*.package\r\n\
PackedFile Packages/*/*/*/*/*.package\r\n\
Priority 1000\r\n\
PackedFile Overrides/*.package\r\n\
PackedFile Overrides/*/*.package\r\n\
PackedFile Overrides/*/*/*.package\r\n";

const ONE_CORE: &str = "The Sims 3 starts on this computer only when it is limited to one processor core. This is a known problem of the Steam and disc versions with newer Intel processors, not a fault of your mods or saves. Each time you play: \
1) Open the Sims 3 launcher, but do not press Play yet. \
2) Open Task Manager (Ctrl+Shift+Esc) and choose Details. \
3) Right-click Sims3LauncherW.exe, choose Set affinity, leave only CPU 0 ticked, and press OK. \
4) Press Play. \
5) At the main menu, switch back to Task Manager, right-click TS3W.exe, choose Set affinity, and tick <All Processors>, or the game runs slowly.";

/// From the name Windows reports, such as "12th Gen Intel(R) Core(TM) i7-12700K".
fn intel_12_or_newer(cpu: &str) -> bool {
    static NEW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)intel.*core\(tm\)\s+(i[3579]-1[2-9]\d{2,3}|ultra\b|[3579]\s+\d{3})").unwrap());
    NEW.is_match(cpu)
}

fn gpus(case: &Case) -> Vec<serde_json::Value> {
    case.with_code("system.summary").next().and_then(|e| e.data["gpus"].as_array().cloned()).unwrap_or_default()
}
/// Dedicated memory of the largest graphics card.
fn vram(case: &Case) -> u64 {
    gpus(case).iter().filter_map(|g| g["dedicated_vram"].as_u64()).max().unwrap_or(0)
}

fn user(map: &FsMap) -> Option<&PathBuf> {
    map.user_dirs.first()
}

fn mod_packages(map: &FsMap) -> Vec<PathBuf> {
    user(map).map(|u| ["Packages", "Overrides"].iter().flat_map(|d| files_below(&u.join("Mods").join(d), &["package"])).collect()).unwrap_or_default()
}

/// How many folder levels below `Packages` the configuration loads; None when
/// nothing in `Packages` would load at all.
fn cfg_depth(text: &str) -> Option<usize> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.get(..10).filter(|p| p.eq_ignore_ascii_case("PackedFile")).map(|_| &l[10..])?;
            let p = rest.trim().trim_matches('"').replace('\\', "/").to_lowercase();
            let p = p.strip_prefix("packages/")?;
            let mut parts: Vec<&str> = p.split('/').collect();
            let last = parts.pop()?;
            (matches!(last, "*.package" | "*.*" | "*") && parts.iter().all(|x| *x == "*")).then_some(parts.len())
        })
        .max()
}

static NAMESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([A-Z][A-Za-z0-9_]*(?:\.[A-Z][A-Za-z0-9_]*)+)").unwrap());

/// Namespaces in a script error that belong to neither the game nor .NET.
fn third_party_namespaces(text: &str) -> BTreeSet<String> {
    NAMESPACE
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .filter(|n| !["Sims3.", "System.", "ScriptCore", "Mono.", "SimIFace", "Microsoft."].iter().any(|p| n.starts_with(p)))
        .map(|n| n.split('.').take(2).collect::<Vec<_>>().join("."))
        .collect()
}

static XCPT_TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^\s*type:\s*([A-Za-z_]+)(.*)$").unwrap());
static XCPT_ADDR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?im)^\s*address:\s*0x[0-9a-f]+\s+"([^"]+)"(?::0x[0-9a-f]+:0x([0-9a-f]+))?"#).unwrap());

/// Parses the game's own `xcpt*.txt` crash log.
pub fn parse_xcpt(t: &str) -> Option<CrashSignature> {
    let ty = XCPT_TYPE.captures(t)?;
    let ad = XCPT_ADDR.captures(t);
    Some(CrashSignature {
        exception: Some(ty[1].to_uppercase()),
        module: ad.as_ref().map(|a| a[1].rsplit(['\\', '/']).next().unwrap_or("").to_string()),
        // Relative to the code section, unlike dump offsets, so it is only kept as
        // detail; comparing the two would make one crash look like two.
        offset: None,
    })
}

fn check_mods(ctx: &Ctx, u: &Path, out: &mut Vec<Evidence>) -> Result<()> {
    use Severity::*;
    const S: &str = "Mods folder";
    let mods = u.join("Mods");
    if !mods.is_dir() {
        out.push(Evidence::new("ts3.mods.none", S, Info, "No Mods folder: no package mods are installed").path(&mods));
        return Ok(());
    }
    let all = files_below(&mods, &[]);
    let loadable: Vec<PathBuf> =
        all.iter().filter(|p| ext_lower(p) == "package" && (is_within(p, &mods.join("Packages")) || is_within(p, &mods.join("Overrides")))).cloned().collect();
    let cfg = mods.join("Resource.cfg");
    if !loadable.is_empty() {
        match fs::read(&cfg).map(|b| decode_text(&b)) {
            Err(_) => out.push(
                Evidence::new("ts3.cfg.bad", S, Problem, format!("Resource.cfg is missing, so none of the {} packages load", loadable.len())).path(&cfg),
            ),
            Ok(t) => match cfg_depth(&t) {
                None => out.push(Evidence::new("ts3.cfg.bad", S, Problem, "Resource.cfg has no valid entry for the Packages folder, so packages there do not load").path(&cfg)),
                Some(depth) => {
                    let deep: Vec<PathBuf> = loadable
                        .iter()
                        .filter(|p| p.strip_prefix(mods.join("Packages")).is_ok_and(|r| r.components().count() > depth + 1))
                        .cloned()
                        .collect();
                    if !deep.is_empty() {
                        out.push(
                            Evidence::new("ts3.cfg.shallow", S, Problem, format!("{} package(s) are in folders deeper than Resource.cfg loads ({depth} level(s))", deep.len()))
                                .path(&cfg)
                                .detail(deep.iter().take(20).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")),
                        );
                    }
                }
            },
        }
    }
    let pick = |f: &dyn Fn(&Path) -> bool| -> Vec<PathBuf> { all.iter().filter(|p| f(p)).cloned().collect() };
    let packs = pick(&|p| ext_lower(p) == "sims3pack");
    if !packs.is_empty() {
        out.push(
            Evidence::new("ts3.mods.sims3pack", S, Warning, format!("{} Sims3Pack file(s) are in the Mods folder, where they do nothing", packs.len()))
                .detail("Sims3Packs are installed with the game launcher, from the Downloads folder")
                .paths(packs),
        );
    }
    let arch = pick(&|p| matches!(ext_lower(p).as_str(), "zip" | "rar" | "7z"));
    if !arch.is_empty() {
        out.push(Evidence::new("ts3.mods.archive", S, Warning, format!("{} archive(s) in the Mods folder were never unpacked, so the game ignores them", arch.len())).paths(arch));
    }
    let stray = pick(&|p| ext_lower(p) == "package" && p.parent() == Some(&mods));
    if !stray.is_empty() {
        out.push(Evidence::new("ts3.mods.stray", S, Warning, format!("{} package(s) lie directly in Mods instead of Mods\\Packages", stray.len())).paths(stray));
    }
    let ts4 = pick(&|p| ext_lower(p) == "ts4script");

    ctx.say(crate::ctx::EventKind::Operation, format!("Checking {} mod packages for damage and conflicts", loadable.len()));
    let (mut corrupt, mut wrong, mut why) = (vec![], ts4, vec![]);
    let mut owners: HashMap<dbpf::Key, Vec<(usize, dbpf::Entry)>> = HashMap::new();
    let mut bytes = 0;
    for (n, p) in loadable.iter().enumerate() {
        ctx.cancel.check()?;
        bytes += fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        match dbpf::read(p) {
            Err(e) => {
                why.push(format!("{}: {e:#}", file_name(p)));
                corrupt.push(p.clone());
            }
            Ok(k) if matches!(k.kind, dbpf::Kind::Sims2 | dbpf::Kind::Sims4) => wrong.push(p.clone()),
            Ok(k) => {
                for e in k.entries {
                    if !matches!(e.key.t, dbpf::T_NAMEMAP | dbpf::T_MANIFEST) {
                        owners.entry(e.key).or_default().push((n, e));
                    }
                }
            }
        }
    }
    if !corrupt.is_empty() {
        out.push(Evidence::new("ts3.mods.corrupt", S, Problem, format!("{} mod package(s) are damaged", corrupt.len())).detail(why.join("\n")).paths(corrupt));
    }
    if !wrong.is_empty() {
        out.push(Evidence::new("ts3.mods.wrong_game", S, Problem, format!("{} file(s) belong to The Sims 2 or The Sims 4, not The Sims 3", wrong.len())).paths(wrong));
    }
    let dups = duplicates(ctx, &loadable)?;
    let copies: Vec<PathBuf> = dups.iter().flat_map(|g| g[1..].to_vec()).collect();
    if !copies.is_empty() {
        out.push(
            Evidence::new("ts3.mods.duplicate", S, Warning, format!("{} package(s) are exact copies of another one", copies.len()))
                .detail(dups.iter().take(20).map(|g| g.iter().map(|p| file_name(p)).collect::<Vec<_>>().join(" = ")).collect::<Vec<_>>().join("\n"))
                .paths(copies.clone()),
        );
    }
    // Same resource key, different content: the later-loaded one silently wins.
    let mut pairs: BTreeMap<(usize, usize), (usize, bool)> = BTreeMap::new();
    for (key, list) in owners.iter().filter(|(_, l)| l.len() > 1) {
        let code = matches!(key.t, dbpf::T_SCRIPT | dbpf::T_TUNING);
        for a in 0..list.len().min(8) {
            for b in a + 1..list.len().min(8) {
                let ((x, ex), (y, ey)) = (&list[a], &list[b]);
                if x == y || copies.contains(&loadable[*x]) || copies.contains(&loadable[*y]) {
                    continue;
                }
                let same = ex.mem_size == ey.mem_size && matches!((dbpf::resource(&loadable[*x], ex), dbpf::resource(&loadable[*y], ey)), (Ok(m), Ok(n)) if m == n);
                if !same {
                    let e = pairs.entry((*x.min(y), *x.max(y))).or_default();
                    e.0 += 1;
                    e.1 |= code;
                }
            }
        }
    }
    for (is_code, sev, code, what) in [
        (true, Warning, "ts3.mods.conflict", "change the same game scripts or tuning"),
        (false, Info, "ts3.mods.overlap", "replace the same objects or textures"),
    ] {
        for ((a, b), (n, _)) in pairs.iter().filter(|(_, v)| v.1 == is_code).take(40) {
            out.push(
                Evidence::new(code, "Resource comparison", sev, format!("{} and {} {what} ({n} resource(s))", file_name(&loadable[*a]), file_name(&loadable[*b])))
                    .paths(vec![loadable[*a].clone(), loadable[*b].clone()])
                    .data(json!({ "resources": n })),
            );
        }
    }
    let scripts = owners.iter().filter(|(k, _)| k.t == dbpf::T_SCRIPT).flat_map(|(_, l)| l.iter().map(|x| x.0)).collect::<BTreeSet<_>>().len();
    out.push(
        Evidence::new("ts3.mods.summary", S, Info, format!("{} mod packages ({}), {scripts} with scripts", loadable.len(), human(bytes)))
            .data(json!({"count": loadable.len(), "bytes": bytes, "scripts": scripts})),
    );
    if bytes > 4 << 30 || loadable.len() > 3000 {
        out.push(Evidence::new("ts3.mods.heavy", S, Warning, format!("{} packages totalling {} is a heavy load for a 32-bit game limited to 4 GB of memory", loadable.len(), human(bytes))));
    }
    script_errors(ctx, u, &loadable, &owners, out)
}

/// Matches namespaces from recent ScriptError logs to the packages whose script
/// assemblies contain them.
fn script_errors(ctx: &Ctx, u: &Path, pk: &[PathBuf], owners: &HashMap<dbpf::Key, Vec<(usize, dbpf::Entry)>>, out: &mut Vec<Evidence>) -> Result<()> {
    let mut logs: Vec<PathBuf> = crate::crash::list(u, &["xml"]).into_iter().filter(|p| file_name(p).to_lowercase().starts_with("scripterror")).collect();
    logs.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
    if logs.is_empty() {
        return Ok(());
    }
    let mut ns: BTreeMap<String, usize> = BTreeMap::new();
    for l in logs.iter().take(20) {
        for n in third_party_namespaces(&read_text_tail(l, 256 << 10).unwrap_or_default()) {
            *ns.entry(n).or_default() += 1;
        }
    }
    let mut guilty: BTreeMap<usize, BTreeSet<&str>> = BTreeMap::new();
    if !ns.is_empty() {
        for (_, list) in owners.iter().filter(|(k, _)| k.t == dbpf::T_SCRIPT) {
            for (n, e) in list {
                ctx.cancel.check()?;
                let Ok(asm) = dbpf::resource(&pk[*n], e).and_then(|r| dbpf::script_assembly(&r)) else { continue };
                for k in ns.keys() {
                    // Metadata stores namespace and class separately, so also try the first part.
                    let first = k.split('.').next().unwrap_or(k);
                    if [k.as_str(), first].iter().any(|s| s.len() > 3 && asm.windows(s.len()).any(|w| w == s.as_bytes())) {
                        guilty.entry(*n).or_default().insert(k);
                    }
                }
            }
        }
    }
    out.push(
        Evidence::new("ts3.script_error", "ScriptError log", Severity::Warning, format!("{} script error log(s); the newest is {}", logs.len(), file_name(&logs[0])))
            .detail(if ns.is_empty() { "They only mention the game's own code".into() } else { format!("Third-party code involved: {}", ns.keys().cloned().collect::<Vec<_>>().join(", ")) })
            .paths(logs.into_iter().take(5).collect()),
    );
    for (n, k) in guilty {
        out.push(
            Evidence::new("ts3.script_error.mod", "ScriptError log", Severity::Warning, format!("{} contains code named in the script errors ({})", file_name(&pk[n]), k.into_iter().collect::<Vec<_>>().join(", ")))
                .path(&pk[n]),
        );
    }
    Ok(())
}

fn check_saves(u: &Path, out: &mut Vec<Evidence>) {
    use Severity::*;
    const S: &str = "Saved games";
    let mut n = 0;
    for e in fs::read_dir(u.join("Saves")).into_iter().flatten().flatten() {
        let (p, name) = (e.path(), e.file_name().to_string_lossy().to_lowercase());
        if !p.is_dir() {
            continue;
        }
        if name.ends_with(".sims3.bad") {
            out.push(Evidence::new("ts3.save.bad", S, Warning, format!("The game itself marked {} as failed while saving", file_name(&p))).path(&p));
        } else if name.ends_with(".sims3") {
            n += 1;
            let mut why = vec![];
            let files = files_below(&p, &["nhd", "package"]);
            for f in &files {
                if let Err(e) = dbpf::read(f) {
                    why.push(format!("{}: {e:#}", file_name(f)));
                }
            }
            if !files.iter().any(|f| ext_lower(f) == "nhd") {
                why.push("it contains no neighbourhood file".into());
            }
            let backup = p.with_file_name(format!("{}.backup", file_name(&p)));
            if !why.is_empty() {
                out.push(
                    Evidence::new("ts3.save.corrupt", S, Problem, format!("The save {} is damaged{}", file_name(&p), if backup.is_dir() { "; the game kept a backup of it" } else { "" }))
                        .detail(why.join("\n"))
                        .path(&p)
                        .data(json!({ "backup": backup.is_dir().then_some(&backup) })),
                );
            } else {
                let size: u64 = files.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum();
                if size > 800 << 20 {
                    out.push(Evidence::new("ts3.save.large", S, Warning, format!("The save {} is {}; saves this large often run out of memory", file_name(&p), human(size))).path(&p));
                }
            }
        }
    }
    out.push(Evidence::new("ts3.saves", S, Info, format!("{n} saved game(s)")));
}

fn check_device(u: &Path, exe_dir: Option<&Path>, out: &mut Vec<Evidence>) {
    let log = u.join("DeviceConfig.log");
    let Ok(t) = read_text_tail(&log, 256 << 10) else { return };
    let low = t.to_lowercase();
    if low.contains("found: 0, matched: 0") || Regex::new(r"(?m)found:\s*0,\s*matched:\s*0").unwrap().is_match(&low) {
        out.push(
            Evidence::new("ts3.gpu.unknown", "DeviceConfig.log", Severity::Info, "The game does not recognise the graphics card and uses fallback settings")
                .detail("Normal for cards newer than the game. It can cause low default settings, not crashes by itself")
                .path(&log),
        );
    }
    if let Some(c) = Regex::new(r"texture memory:\s*(\d+)\s*mb").unwrap().captures(&low) {
        let mb: u64 = c[1].parse().unwrap_or(0);
        let sgr = exe_dir.map(|d| d.join("GraphicsRules.sgr")).filter(|p| p.is_file());
        if mb <= 128 {
            let line = sgr.as_ref().and_then(|p| fs::read(p).ok()).and_then(|b| {
                decode_text(&b).lines().map(|l| l.trim_end_matches('\r').to_string()).find(|l| Regex::new(r"^\s*seti textureMemory\s+32\s*$").unwrap().is_match(l))
            });
            out.push(
                Evidence::new("ts3.gpu.texmem", "DeviceConfig.log", if mb <= 32 { Severity::Problem } else { Severity::Warning }, format!("The game believes the graphics card has only {mb} MB of texture memory"))
                    .paths(sgr.into_iter().collect())
                    .data(json!({ "line": line })),
            );
        }
    }
}

impl GameAdapter for Sims3 {
    fn id(&self) -> &'static str {
        "sims3"
    }
    fn matches(&self, g: &GameInstall) -> bool {
        squash(&g.name) == "thesims3" || g.store_id.as_deref() == Some("47890") || ["TS3.exe", "TS3W.exe"].iter().any(|e| g.install_dir.join("Game/Bin").join(e).is_file())
    }
    /// The folder name is localised ("Die Sims 3", "Les Sims 3"), so match by shape.
    fn user_dirs(&self, ctx: &Ctx, _: &GameInstall) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(ctx.env.documents.join("Electronic Arts"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| squash(&file_name(p)).ends_with("sims3") && ["Options.ini", "Mods", "Saves", "DCCache"].iter().any(|x| p.join(x).exists()))
            .collect();
        v.sort_by_key(|p| std::cmp::Reverse(mtime(&p.join("Options.ini"))));
        v
    }
    fn main_exe(&self, g: &GameInstall, _: &FsMap) -> Option<PathBuf> {
        let b = g.install_dir.join("Game").join("Bin");
        // Up to 1.67 (disc, Steam) TS3W.exe is the game itself. 1.69 (EA app) only has
        // TS3.exe, which opens the launcher.
        ["TS3W.exe", "TS3.exe"].iter().map(|e| b.join(e)).find(|p| p.is_file())
    }
    fn process_names(&self) -> &'static [&'static str] {
        &["TS3.exe", "TS3W.exe"]
    }
    /// Store links open the Sims 3 launcher, which waits for a click on Play.
    fn launch(&self, _: &GameInstall, exe: Option<&Path>) -> Option<Launch> {
        exe.map(|e| Launch::Exe(e.into()))
    }
    fn init_secs(&self) -> u64 {
        120
    }
    fn launchers(&self, exe: Option<&Path>) -> &'static [&'static str] {
        if exe.is_some_and(|e| file_name(e).eq_ignore_ascii_case("TS3.exe")) { &["Sims3Launcher.exe", "Sims3LauncherW.exe"] } else { &[] }
    }
    fn one_core_advice(&self, case: &Case) -> Option<&'static str> {
        case.with_code("ts3.cpu").next().map(|_| ONE_CORE)
    }

    fn diagnose(&self, ctx: &Ctx, game: &GameInstall, map: &FsMap) -> Result<Vec<Evidence>> {
        use Severity::*;
        let mut out = vec![];
        let cpu = ctx.env.registry.get(crate::platform::Hive::LocalMachine, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString").unwrap_or_default();
        if intel_12_or_newer(&cpu) && self.main_exe(game, map).is_some_and(|e| file_name(&e).eq_ignore_ascii_case("TS3W.exe")) {
            out.push(
                Evidence::new("ts3.cpu", "Processor", Warning, format!("Players report that the Steam and disc versions often do not start on this kind of processor ({})", cpu.trim()))
                    .detail("Reported for Intel processors from the 12th generation on. The game then starts when it is limited to one processor core. FIX tests this if the game fails to start"),
            );
        }
        let base = game.install_dir.join("GameData").join("Shared").join("Packages");
        let core = base.join("FullBuild0.package");
        if !core.is_file() {
            out.push(Evidence::new("ts3.install.core_missing", "Game files", Problem, "The base game data (FullBuild0.package) is missing").path(&core));
        }
        // World files are packages too. The game reports a broken one only as "a serious
        // error has occurred while loading", when the owner starts a game.
        let worlds = files_below(&game.install_dir, &["world"]);
        if !worlds.is_empty() && !worlds.iter().any(|w| file_name(w).eq_ignore_ascii_case("Sunset Valley.world")) {
            out.push(Evidence::new("ts3.install.world", "Game files", Problem, "The world Sunset Valley, part of the base game, is missing").path(&game.install_dir));
        }
        for w in &worlds {
            ctx.cancel.check()?;
            if let Err(e) = dbpf::read(w) {
                out.push(Evidence::new("ts3.install.world", "Game files", Problem, format!("The world file {} is damaged", file_name(w))).detail(format!("{e:#}")).path(w));
            }
        }
        if ctx.env.documents.components().any(|c| c.as_os_str().to_string_lossy().to_lowercase().starts_with("onedrive")) {
            out.push(Evidence::new("ts3.onedrive", "User data", Warning, "OneDrive manages the Documents folder, where the game keeps its saves and data").path(&ctx.env.documents));
        }
        // Each installed expansion has its own data file.
        let mut packs = 0;
        for e in fs::read_dir(&game.install_dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_uppercase();
            if e.path().is_dir() && n.len() <= 4 && (n.starts_with("EP") || n.starts_with("SP")) && n[2..].parse::<u8>().is_ok() {
                packs += 1;
                let data = e.path().join("GameData").join("Shared").join("Packages");
                let ok = fs::read_dir(&data).into_iter().flatten().flatten().any(|f| ext_lower(&f.path()) == "package");
                if !ok {
                    out.push(Evidence::new("ts3.install.pack_incomplete", "Game files", Problem, format!("Expansion {n} is present but its data packages are missing")).path(&data));
                }
            }
        }
        if packs > 0 {
            out.push(Evidence::new("ts3.packs", "Game files", Info, format!("{packs} expansion/stuff pack folder(s) found")));
        }
        let Some(u) = user(map).cloned() else {
            out.push(Evidence::new("ts3.user_dir_missing", "User data", Info, "No Sims 3 folder in Documents: the game has not completed a first start for this account"));
            return Ok(out);
        };
        if map.user_dirs.len() > 1 {
            out.push(Evidence::new("ts3.user_dir_multiple", "User data", Info, "Several Sims 3 folders exist in Documents (different languages); using the newest").paths(map.user_dirs.clone()));
        }
        let mut present = vec![];
        for c in CACHES {
            let p = u.join(c);
            if p.is_file() {
                if let Err(e) = dbpf::read(&p) {
                    out.push(Evidence::new("ts3.cache.corrupt", "Caches", Problem, format!("{c} is damaged")).detail(format!("{e:#}")).path(&p));
                }
                present.push(p);
            }
        }
        if !present.is_empty() {
            let newest_mod = mod_packages(map).iter().filter_map(|p| mtime(p)).max();
            let oldest_cache = present.iter().filter_map(|p| mtime(p)).min();
            if newest_mod > oldest_cache {
                out.push(Evidence::new("ts3.cache.stale", "Caches", Warning, "Game caches are older than the newest mod, so they can hold outdated content").paths(present.clone()));
            }
            out.push(Evidence::new("ts3.cache.present", "Caches", Info, format!("{} cache file(s) present", present.len())).paths(present));
        }
        let opt = u.join("Options.ini");
        if let Ok(b) = fs::read(&opt) {
            let t = decode_text(&b);
            if t.trim().is_empty() || t.contains('\0') || !t.contains('=') {
                out.push(Evidence::new("ts3.options.bad", "Settings", Problem, "Options.ini is damaged").path(&opt));
            }
        }
        check_mods(ctx, &u, &mut out)?;
        check_saves(&u, &mut out);
        check_device(&u, self.main_exe(game, map).as_deref().and_then(Path::parent), &mut out);
        for p in crate::crash::list(&u.join("Downloads"), &["sims3pack"]) {
            ctx.cancel.check()?;
            if let Err(e) = sims3pack::read(&p) {
                out.push(Evidence::new("ts3.download.corrupt", "Launcher downloads", Warning, format!("{} is damaged", file_name(&p))).detail(format!("{e:#}")).path(&p));
            }
        }
        Ok(out)
    }

    fn crash_records(&self, map: &FsMap, since: DateTime<Utc>) -> Vec<CrashRecord> {
        let Some(u) = user(map) else { return vec![] };
        let mut logs: Vec<PathBuf> = crate::crash::list(u, &["txt"]).into_iter().filter(|p| file_name(p).to_lowercase().starts_with("xcpt") && mtime(p).is_some_and(|t| t >= since)).collect();
        logs.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
        logs.into_iter()
            .take(20)
            .filter_map(|p| {
                let t = read_text_tail(&p, 1 << 20).ok()?;
                Some(CrashRecord {
                    time: mtime(&p),
                    source: "Sims 3 crash log".into(),
                    signature: parse_xcpt(&t)?,
                    stack_modules: vec![],
                    detail: Some(t.lines().take(12).collect::<Vec<_>>().join("\n")),
                    file: Some(p),
                })
            })
            .collect()
    }

    fn hypotheses(&self, case: &Case, map: &FsMap) -> Vec<Hypothesis> {
        let startup = case.symptoms.iter().any(|s| s.kind == SymptomKind::Startup);
        let mods_off = case.symptoms.iter().any(|s| s.kind == SymptomKind::ModsNotWorking);
        let save = case.symptoms.iter().any(|s| s.kind == SymptomKind::SaveProblem);
        let q = |p| ActionKind::Quarantine { paths: p };
        let mut out: Vec<Hypothesis> = vec![];
        let mut push = |h: Option<Hypothesis>| out.extend(h);
        push(from_evidence(case, &["ts3.mods.corrupt"], "ts3.mods.corrupt", "Damaged mod packages", "The game reads every package at start; one it cannot parse can stop it or crash it later.", 0.75, q, "The game no longer reads the damaged packages"));
        push(from_evidence(case, &["ts3.mods.wrong_game"], "ts3.mods.wrong_game", "Mods made for another Sims game", "Packages from The Sims 2 or 4 use another format and are a known cause of start failures and missing content.", 0.7, q, "Only Sims 3 packages remain active"));
        push(from_evidence(case, &["ts3.cache.corrupt"], "ts3.cache.corrupt", "Damaged game caches", "The game trusts its caches and can crash on a damaged one. It rebuilds them at the next start.", 0.75, |p| ActionKind::ClearCache { paths: p }, "The game rebuilds clean caches"));
        push(from_evidence(case, &["ts3.cache.stale"], "ts3.cache.stale", "Outdated game caches", "Caches built before the current mods were added can clash with them.", 0.3, |p| ActionKind::ClearCache { paths: p }, "The game rebuilds caches that match the current mods"));
        push(from_evidence(case, &["ts3.options.bad"], "ts3.options.bad", "Damaged settings file", "Options.ini cannot be read. The game writes a new one with default settings when it is absent.", 0.65, q, "The game creates fresh settings"));
        push(from_evidence(case, &["ts3.save.corrupt"], "ts3.save.corrupt", "Damaged saved game", "The save cannot be read completely. It is moved aside intact, and the game's own backup of it, if any, stays available.", if save { 0.8 } else { 0.35 }, q, "The game no longer touches the damaged save"));
        push(from_evidence(case, &["ts3.cfg.bad", "ts3.cfg.shallow"], "ts3.cfg", "Mods do not load because of Resource.cfg", "Resource.cfg tells the game which folders to read mods from.", if mods_off { 0.95 } else { 0.15 }, |p| ActionKind::RestoreDefault { path: p.into_iter().next().unwrap_or_default(), template: "ts3.resource_cfg".into() }, "Packages in the Mods folder load"));
        push(from_evidence(case, &["ts3.mods.duplicate"], "ts3.mods.duplicate", "Duplicate mods", "Extra copies waste memory and make conflicts harder to see.", 0.12, q, "One copy of each mod remains"));
        push(from_evidence(case, &["ts3.install.core_missing", "ts3.install.pack_incomplete", "ts3.install.world"], "integrity.files", "Game files are missing", "Part of the game's own data is not on disk.", 0.85, |_| repair_files(&case.game), "The launcher restores the missing files"));
        if let (Some(e), Some(u)) = (case.with_code("ts3.mods.stray").next(), user(map)) {
            let to = |p: &PathBuf| u.join("Mods").join("Packages").join(file_name(p));
            let mut h = from_evidence(case, &["ts3.mods.stray"], "ts3.mods.stray", "Mods in the wrong folder", "Packages only load from Mods\\Packages.", if mods_off { 0.6 } else { 0.05 }, |p| ActionKind::Relocate { from: p[0].clone(), to: to(&p[0]) }, "The package loads");
            if let Some(h) = &mut h {
                let first = h.actions[0].clone();
                h.actions = e.paths.iter().map(|p| RepairAction { kind: ActionKind::Relocate { from: p.clone(), to: to(p) }, ..first.clone() }).collect();
            }
            push(h);
        }
        if let Some(e) = case.with_code("ts3.gpu.texmem").next() {
            if let (Some(line), Some(sgr)) = (e.data["line"].as_str(), e.paths.first()) {
                let perf = case.symptoms.iter().any(|s| s.kind == SymptomKind::Performance);
                push(from_evidence(case, &["ts3.gpu.texmem"], "ts3.gpu.texmem", "The game underestimates the graphics card", "GraphicsRules.sgr falls back to 32 MB when the game cannot read the card's memory size.", if perf { 0.6 } else { 0.3 }, |_| ActionKind::ReplaceLine { path: sgr.clone(), expected: line.into(), replacement: line.replace("32", if vram(case) > 6 << 30 { "1024" } else { "128" }) }, "The game uses normal texture settings"));
            }
        }
        let playing = !startup && case.symptoms.iter().any(|s| matches!(s.kind, SymptomKind::Crash | SymptomKind::Hang | SymptomKind::SaveProblem));
        // The game's own message, as the owner would type it.
        let world = case.symptoms.iter().map(|s| s.text.to_lowercase()).any(|t| t.contains("serious error") || t.contains(".world") || t.contains("sunset valley"));
        if playing {
            push(from_evidence(case, &["ts3.cache.present"], "ts3.cache.reset", "Game caches", "Caches can hold bad data even when they are readable. The game rebuilds them at the next start.", 0.2, |p| ActionKind::ClearCache { paths: p }, "The game rebuilds clean caches"));
            let step = |cause: &str, title: &str, why: &str, c: f32, kind: ActionKind| Hypothesis {
                cause: cause.into(), title: title.into(), explanation: why.into(), confidence: c, status: HypothesisStatus::Suspected, supports: vec![], contradicts: vec![], depends_on: vec![],
                actions: vec![RepairAction::new(kind, why, "The game no longer fails")],
            };
            push(Some(step("ts3.repair", "Damaged game files that REVIVE cannot check", "Only the store knows what every game file should look like.", if world { 0.6 } else { 0.2 }, repair_files(&case.game))));
            if world {
                push(Some(step("ts3.fresh", "Damaged data in the Sims 3 folder in Documents", "Players solved this error by letting the game create that folder again.", 0.45, ActionKind::Manual { instructions: "Close the game and its launcher. Open Documents, then Electronic Arts, and rename the folder \"The Sims 3\" to \"The Sims 3 old\". Do not delete it: it holds your saves and mods. The game creates a new folder at the next start. Tell me when done.".into() })));
                push(from_evidence(case, &["ts3.onedrive"], "ts3.onedrive", "OneDrive interferes with the game's files", "Players traced this error to OneDrive syncing the Sims 3 folder.", 0.4, |_| ActionKind::Manual { instructions: "Click the OneDrive cloud beside the clock, open the gear menu, and choose Pause syncing for 2 hours. Tell me when done.".into() }, "OneDrive leaves the game's files alone"));
            }
            if gpus(case).iter().any(|g| g["name"].as_str().is_some_and(|n| n.contains("Radeon"))) {
                push(Some(step("ts3.radeon", "Radeon enhancements", "A player with this crash reported that turning off Radeon's optimisations for the game solved it.", 0.15, ActionKind::Manual { instructions: "Open AMD Software: Adrenalin Edition, choose Gaming, then The Sims 3 (add TS3.exe if it is missing). Turn off every Radeon enhancement for it and set Wait for Vertical Refresh to Always On. Tell me when done.".into() })));
            }
        }
        // Script errors and conflicts point at mods without proving anything, so
        // they raise the odds of isolation rather than condemning a package.
        let units = self.mod_units(case, map).len();
        if units > 0 {
            let mut c: f32 = if startup { 0.4 } else { 0.3 };
            let mut ids = vec![];
            let mut why = vec!["Mods are a common cause of failures, but nothing proves it yet; testing can."];
            for (code, add, text) in [("ts3.script_error.mod", 0.2, "Script errors name code from installed mods."), ("ts3.mods.conflict", 0.12, "Some mods change the same scripts or tuning.")] {
                let e: Vec<String> = case.with_code(code).map(|e| e.id.clone()).collect();
                if !e.is_empty() {
                    c += add;
                    ids.extend(e);
                    why.push(text);
                }
            }
            if mods_off {
                c = 0.05;
            }
            let mut h = isolate_hypothesis(units, c, &why.join(" "));
            h.supports = ids.clone();
            h.actions[0].evidence = ids;
            // Known-broken packages would blur the search, so deal with them first.
            h.depends_on = ["ts3.mods.corrupt", "ts3.mods.wrong_game", "ts3.cache.corrupt"].map(String::from).to_vec();
            out.push(h);
        }
        let mem = case.crashes.iter().any(|c| c.signature.exception.as_deref() == Some("NO_MEMORY"));
        let heavy: Vec<String> = case.evidence.iter().filter(|e| matches!(e.code.as_str(), "ts3.mods.heavy" | "ts3.save.large")).map(|e| e.id.clone()).collect();
        if !startup && (mem || !heavy.is_empty()) {
            let mut a = RepairAction::new(
                ActionKind::Manual { instructions: "The Sims 3 can use at most 4 GB of memory, however much the computer has. Lower the texture and draw-distance settings, turn off unused store content in the launcher, or continue in a smaller world, then test again.".into() },
                "Mods, saves and settings together exceed what the game can address",
                "The game stays below its memory limit",
            );
            a.evidence = heavy.clone();
            out.push(Hypothesis { cause: "ts3.memory".into(), title: "The game runs out of its 4 GB of memory".into(), explanation: "A 32-bit program cannot use more, so long sessions with much content end in a crash or a failed save (Error 12).".into(), confidence: if mem { 0.7 } else { 0.3 }, status: HypothesisStatus::Suspected, supports: heavy, contradicts: vec![], depends_on: vec![], actions: vec![a] });
        }
        out
    }

    fn mod_units(&self, case: &Case, map: &FsMap) -> Vec<ModUnit> {
        mod_packages(map)
            .into_iter()
            .map(|p| {
                let hit = |code: &str| case.with_code(code).any(|e| e.paths.contains(&p));
                let mut s = 0.0;
                for (code, w) in [("ts3.script_error.mod", 0.6), ("ts3.mods.conflict", 0.3), ("ts3.mods.overlap", 0.05)] {
                    if hit(code) {
                        s += w;
                    }
                }
                ModUnit { name: file_name(&p), path: p, requires: vec![], suspicion: s }
            })
            .collect()
    }

    fn is_regenerable(&self, map: &FsMap, p: &Path) -> bool {
        map.user_dirs.iter().any(|u| CACHES.iter().any(|c| p == u.join(c)) || CACHE_DIRS.iter().any(|d| is_within(p, &u.join(d))))
    }
    fn volatile_caches(&self, map: &FsMap) -> Vec<PathBuf> {
        map.user_dirs.iter().take(1).flat_map(|u| CACHES.iter().map(|c| u.join(c))).filter(|p| p.exists()).collect()
    }
    fn template(&self, id: &str) -> Option<&'static str> {
        (id == "ts3.resource_cfg").then_some(RESOURCE_CFG)
    }
    fn user_test(&self, s: SymptomKind) -> String {
        match s {
            SymptomKind::SaveProblem => "Load the save that had the problem. If it loads, play two minutes, use \"Save As\" with a new name, then quit to Windows.",
            SymptomKind::ModsNotWorking => "Check in Create-a-Sim or Buy Mode that your custom content appears, then quit to Windows.",
            SymptomKind::Performance => "Load your usual save, play five minutes in the situation that was slow, then quit to Windows.",
            _ => "Do exactly what made the game fail before. If it keeps working, play five more minutes, then quit to Windows.",
        }
        .into()
    }
}

/// Best way to restore game files for this store.
pub fn repair_files(g: &GameInstall) -> ActionKind {
    match (g.store, &g.store_id) {
        (Store::Steam, Some(id)) => ActionKind::LauncherVerify { uri: format!("steam://validate/{id}") },
        (Store::EaApp, _) => ActionKind::Manual { instructions: "In the EA app open Library, select the game, choose Manage, then Repair. Tell me when it has finished.".into() },
        (Store::Epic, _) => ActionKind::Manual { instructions: "In the Epic Games Launcher open Library, click the three dots on the game, choose Manage, then Verify. Tell me when it has finished.".into() },
        (Store::Gog, _) => ActionKind::Manual { instructions: "In GOG Galaxy select the game, open its settings menu, choose Manage installation, then Verify / Repair. Tell me when it has finished.".into() },
        (Store::Ubisoft, _) => ActionKind::Manual { instructions: "In Ubisoft Connect open the game's Properties, then choose Verify files. Tell me when it has finished.".into() },
        (Store::Xbox, _) => ActionKind::Manual { instructions: "In the Xbox app open the game's Manage menu, choose Files, then Verify and repair. Tell me when it has finished.".into() },
        _ => ActionKind::Manual { instructions: "Reinstall or repair the game with its original installer. Tell me when it has finished.".into() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resource_cfg_depth() {
        assert_eq!(cfg_depth(RESOURCE_CFG), Some(4));
        assert_eq!(cfg_depth("Priority 500\nPackedFile Packages/*.package"), Some(0));
        assert_eq!(cfg_depth("Priority 500\nPackedFile \"Packages\\*\\*.package\""), Some(1));
        assert_eq!(cfg_depth("Priority 500\nPackedFile Overrides/*.package"), None);
        assert_eq!(cfg_depth(""), None);
    }
    #[test]
    fn processors() {
        for c in ["12th Gen Intel(R) Core(TM) i7-12700K", "13th Gen Intel(R) Core(TM) i5-1335U", "Intel(R) Core(TM) i9-14900HX", "Intel(R) Core(TM) Ultra 7 155H", "Intel(R) Core(TM) 5 120U"] {
            assert!(intel_12_or_newer(c), "{c}");
        }
        for c in ["11th Gen Intel(R) Core(TM) i7-1165G7", "Intel(R) Core(TM) i7-1065G7 CPU @ 1.30GHz", "Intel(R) Core(TM) i7-8700K CPU", "AMD Ryzen 7 5800X 8-Core Processor", ""] {
            assert!(!intel_12_or_newer(c), "{c}");
        }
    }
    #[test]
    fn xcpt_log() {
        let s = parse_xcpt("[Exception info]\ndate: 2026-01-01\ntype: ACCESS_VIOLATION reading address 0x00000024\naddress: 0x0074ce95 \"C:\\G\\Game\\Bin\\TS3W.exe\":0x0001:0x0034be95\n").unwrap();
        assert_eq!(s.describe(), "ACCESS_VIOLATION in TS3W.exe");
        assert!(parse_xcpt("nothing here").is_none());
    }
    #[test]
    fn namespaces() {
        let n = third_party_namespaces("System.NullReferenceException\n#0: in Sims3.Gameplay.Core.X\n#1: in NRaas.StoryProgressionSpace.Managers.Y:Z ()");
        assert_eq!(n.into_iter().collect::<Vec<_>>(), ["NRaas.StoryProgressionSpace"]);
    }
}
