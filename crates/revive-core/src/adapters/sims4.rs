//! The Sims 4: folder layout, cache, script-mod placement and exception log.
use super::*;
use crate::mods::dbpf;

pub struct Sims4;

fn mods(map: &FsMap) -> Option<PathBuf> {
    map.user_dirs.first().map(|u| u.join("Mods"))
}

impl GameAdapter for Sims4 {
    fn id(&self) -> &'static str {
        "sims4"
    }
    fn matches(&self, g: &GameInstall) -> bool {
        squash(&g.name) == "thesims4" || g.install_dir.join("Game/Bin/TS4_x64.exe").is_file()
    }
    fn user_dirs(&self, ctx: &Ctx, _: &GameInstall) -> Vec<PathBuf> {
        std::fs::read_dir(ctx.env.documents.join("Electronic Arts")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| squash(&file_name(p)).ends_with("sims4") && p.is_dir()).collect()
    }
    fn main_exe(&self, g: &GameInstall, _: &FsMap) -> Option<PathBuf> {
        ["TS4_x64.exe", "TS4_DX9_x64.exe"].iter().map(|e| g.install_dir.join("Game").join("Bin").join(e)).find(|p| p.is_file())
    }
    fn process_names(&self) -> &'static [&'static str] {
        &["TS4_x64.exe", "TS4_DX9_x64.exe"]
    }
    fn init_secs(&self) -> u64 {
        90
    }
    fn diagnose(&self, ctx: &Ctx, _: &GameInstall, map: &FsMap) -> Result<Vec<Evidence>> {
        let mut out = vec![];
        let (Some(u), Some(m)) = (map.user_dirs.first(), mods(map)) else { return Ok(out) };
        let pk = files_below(&m, &["package", "ts4script"]);
        let (mut bad, mut wrong) = (vec![], vec![]);
        for p in &pk {
            ctx.cancel.check()?;
            if ext_lower(p) == "package" {
                match dbpf::read(p) {
                    Err(_) => bad.push(p.clone()),
                    Ok(k) if matches!(k.kind, dbpf::Kind::Sims2 | dbpf::Kind::Sims3) => wrong.push(p.clone()),
                    _ => {}
                }
            }
        }
        let mut add = |code: &str, sev, text: String, v: Vec<PathBuf>| {
            if !v.is_empty() {
                out.push(Evidence::new(code, "Mods folder", sev, text).paths(v));
            }
        };
        add("ts4.mods.corrupt", Severity::Problem, format!("{} mod package(s) are damaged", bad.len()), bad.clone());
        add("ts4.mods.wrong_game", Severity::Problem, format!("{} package(s) are for another Sims game", wrong.len()), wrong.clone());
        // Script mods load from at most one folder below Mods.
        let deep: Vec<PathBuf> = pk.iter().filter(|p| ext_lower(p) == "ts4script" && p.strip_prefix(&m).is_ok_and(|r| r.components().count() > 2)).cloned().collect();
        add("ts4.mods.deep_script", Severity::Problem, format!("{} script mod(s) are too deep in subfolders to load", deep.len()), deep.clone());
        add("ts4.cache.present", Severity::Info, "Thumbnail cache present".into(), Some(u.join("localthumbcache.package")).filter(|p| p.is_file()).into_iter().collect());
        add("ts4.exception", Severity::Warning, "The game logged script exceptions".into(), crate::crash::list(u, &["txt"]).into_iter().filter(|p| file_name(p).to_lowercase().starts_with("lastexception")).collect());
        out.push(Evidence::new("ts4.mods.summary", "Mods folder", Severity::Info, format!("{} mod files", pk.len())));
        Ok(out)
    }
    fn hypotheses(&self, case: &Case, map: &FsMap) -> Vec<Hypothesis> {
        let q = |p| ActionKind::Quarantine { paths: p };
        let mut out: Vec<Hypothesis> = [
            from_evidence(case, &["ts4.mods.corrupt"], "ts4.mods.corrupt", "Damaged mod packages", "The game cannot parse these files.", 0.7, q, "Damaged packages are no longer read"),
            from_evidence(case, &["ts4.mods.wrong_game"], "ts4.mods.wrong_game", "Mods made for another Sims game", "They use another format.", 0.6, q, "Only Sims 4 packages remain active"),
            from_evidence(case, &["ts4.cache.present"], "ts4.cache", "Outdated thumbnail cache", "The game rebuilds localthumbcache.package; an old one can clash with changed mods.", 0.2, |p| ActionKind::ClearCache { paths: p }, "The game rebuilds the cache"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let n = self.mod_units(case, map).len();
        if n > 0 {
            out.push(isolate_hypothesis(n, if case.has("ts4.exception") { 0.55 } else { 0.4 }, "Game updates regularly break older mods; testing shows whether that happened here."));
        }
        out
    }
    fn mod_units(&self, _: &Case, map: &FsMap) -> Vec<ModUnit> {
        mods(map).map(|m| files_below(&m, &["package", "ts4script"])).unwrap_or_default().into_iter().map(|p| ModUnit { name: file_name(&p), path: p, requires: vec![], suspicion: 0.0 }).collect()
    }
    fn is_regenerable(&self, map: &FsMap, p: &Path) -> bool {
        map.user_dirs.iter().any(|u| p == u.join("localthumbcache.package"))
    }
}
