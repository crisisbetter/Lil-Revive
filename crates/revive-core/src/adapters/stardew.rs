//! Stardew Valley with SMAPI: folder-based mods with declared dependencies.
use super::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};

pub struct Stardew;

struct Manifest {
    dir: PathBuf,
    id: String,
    name: String,
    requires: Vec<String>,
}

/// SMAPI accepts comments and trailing commas in manifest.json.
pub fn lenient_json(t: &str) -> Option<Value> {
    let (mut out, mut it, mut in_str) = (String::new(), t.trim_start_matches('\u{feff}').chars().peekable(), false);
    while let Some(c) = it.next() {
        match c {
            '\\' if in_str => {
                out.push(c);
                out.extend(it.next());
            }
            '"' => {
                in_str = !in_str;
                out.push(c);
            }
            '/' if !in_str && it.peek() == Some(&'/') => while it.next_if(|c| *c != '\n').is_some() {},
            '/' if !in_str && it.peek() == Some(&'*') => {
                it.next();
                let mut last = ' ';
                for c in it.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            '}' | ']' if !in_str => {
                while out.ends_with(char::is_whitespace) {
                    out.pop();
                }
                if out.ends_with(',') {
                    out.pop();
                }
                out.push(c);
            }
            c => out.push(c),
        }
    }
    serde_json::from_str(&out).ok()
}

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object()?.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|x| x.1)
}

fn manifests(map: &FsMap) -> (Vec<Manifest>, Vec<PathBuf>) {
    let (mut ok, mut bad) = (vec![], vec![]);
    let mut it = walkdir::WalkDir::new(map.install_dir.join("Mods")).max_depth(4).sort_by_file_name().into_iter();
    while let Some(e) = it.next() {
        let Ok(e) = e else { continue };
        if !e.file_type().is_dir() {
            continue;
        }
        if e.file_name().to_string_lossy().starts_with('.') {
            it.skip_current_dir(); // SMAPI ignores dotted folders: the usual way to switch a mod off
            continue;
        }
        let f = e.path().join("manifest.json");
        if !f.is_file() {
            continue;
        }
        it.skip_current_dir();
        let v = fs::read(&f).ok().and_then(|b| lenient_json(&decode_text(&b)));
        match v.as_ref().and_then(|v| field(v, "UniqueID")).and_then(Value::as_str) {
            Some(id) => {
                let v = v.as_ref().unwrap();
                let mut req: Vec<String> = field(v, "Dependencies")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|d| field(d, "IsRequired").and_then(Value::as_bool).unwrap_or(true))
                    .filter_map(|d| field(d, "UniqueID")?.as_str().map(str::to_lowercase))
                    .collect();
                req.extend(field(v, "ContentPackFor").and_then(|c| field(c, "UniqueID")?.as_str().map(str::to_lowercase)));
                ok.push(Manifest { dir: e.path().into(), id: id.to_lowercase(), name: field(v, "Name").and_then(Value::as_str).unwrap_or(id).into(), requires: req });
            }
            None => bad.push(e.path().into()),
        }
    }
    (ok, bad)
}

impl GameAdapter for Stardew {
    fn id(&self) -> &'static str {
        "stardew"
    }
    fn matches(&self, g: &GameInstall) -> bool {
        squash(&g.name) == "stardewvalley" || g.install_dir.join("Stardew Valley.dll").is_file()
    }
    fn user_dirs(&self, ctx: &Ctx, _: &GameInstall) -> Vec<PathBuf> {
        Some(ctx.env.roaming.join("StardewValley")).filter(|p| p.is_dir()).into_iter().collect()
    }
    fn main_exe(&self, g: &GameInstall, _: &FsMap) -> Option<PathBuf> {
        ["StardewModdingAPI.exe", "Stardew Valley.exe"].iter().map(|e| g.install_dir.join(e)).find(|p| p.is_file())
    }
    fn process_names(&self) -> &'static [&'static str] {
        &["StardewModdingAPI.exe", "Stardew Valley.exe"]
    }
    fn launch(&self, _: &GameInstall, exe: Option<&Path>) -> Option<Launch> {
        exe.map(|e| Launch::Exe(e.into()))
    }
    fn diagnose(&self, _: &Ctx, _: &GameInstall, map: &FsMap) -> Result<Vec<Evidence>> {
        let (ok, bad) = manifests(map);
        let mut out = vec![Evidence::new("sdv.mods.summary", "Mods folder", Severity::Info, format!("{} mods", ok.len()))];
        if !bad.is_empty() {
            out.push(Evidence::new("sdv.mods.bad_manifest", "Mods folder", Severity::Problem, format!("{} mod folder(s) have an unreadable manifest.json", bad.len())).paths(bad));
        }
        let mut by_id: BTreeMap<&str, Vec<&Manifest>> = BTreeMap::new();
        for m in &ok {
            by_id.entry(&m.id).or_default().push(m);
        }
        for (id, v) in by_id.iter().filter(|(_, v)| v.len() > 1) {
            out.push(Evidence::new("sdv.mods.duplicate", "Mods folder", Severity::Problem, format!("{} is installed {} times; SMAPI then loads none of them", v[0].name, v.len())).paths(v[1..].iter().map(|m| m.dir.clone()).collect()).data(json!({ "id": id })));
        }
        for m in &ok {
            let miss: Vec<&String> = m.requires.iter().filter(|r| !by_id.contains_key(r.as_str())).collect();
            if !miss.is_empty() {
                out.push(Evidence::new("sdv.mods.missing_dependency", "Mods folder", Severity::Problem, format!("{} needs {}, which is not installed", m.name, miss.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))).path(&m.dir));
            }
        }
        if let Some(u) = map.user_dirs.first() {
            let log = u.join("ErrorLogs").join("SMAPI-latest.txt");
            if let Ok(t) = read_text_tail(&log, 1 << 20) {
                let err: Vec<&str> = t.lines().filter(|l| l.contains(" ERROR ")).take(15).collect();
                if !err.is_empty() {
                    out.push(Evidence::new("sdv.smapi_errors", "SMAPI log", Severity::Warning, format!("The last SMAPI run logged errors ({} shown)", err.len())).detail(err.join("\n")).path(&log));
                }
            }
        }
        Ok(out)
    }
    fn crash_records(&self, map: &FsMap, since: DateTime<Utc>) -> Vec<CrashRecord> {
        map.user_dirs
            .iter()
            .map(|u| u.join("ErrorLogs").join("SMAPI-crash.txt"))
            .filter(|p| mtime(p).is_some_and(|t| t >= since))
            .map(|p| CrashRecord { time: mtime(&p), source: "SMAPI crash log".into(), signature: CrashSignature { exception: Some("CLR_EXCEPTION".into()), ..Default::default() }, detail: read_text_tail(&p, 4096).ok(), file: Some(p), stack_modules: vec![] })
            .collect()
    }
    fn hypotheses(&self, case: &Case, map: &FsMap) -> Vec<Hypothesis> {
        let q = |p| ActionKind::Quarantine { paths: p };
        let mut out: Vec<Hypothesis> = [
            from_evidence(case, &["sdv.mods.duplicate"], "sdv.mods.duplicate", "Mods installed twice", "SMAPI refuses to load a mod it finds twice.", 0.5, q, "One copy remains and loads"),
            from_evidence(case, &["sdv.mods.bad_manifest"], "sdv.mods.bad_manifest", "Mods with a broken manifest", "SMAPI cannot load a mod whose manifest.json it cannot read.", 0.35, q, "SMAPI starts without errors for these folders"),
            from_evidence(case, &["sdv.mods.missing_dependency"], "sdv.mods.missing_dependency", "Mods without their dependencies", "These mods cannot load until the mods they need are installed.", 0.3, |_| ActionKind::Manual { instructions: "Install the missing mods listed above from the page where you got the mods that need them, then tell me to test again.".into() }, "All mods find their dependencies"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let n = self.mod_units(case, map).len();
        if n > 0 {
            out.push(isolate_hypothesis(n, 0.45, "Testing shows whether a mod is responsible."));
        }
        out
    }
    fn mod_units(&self, _: &Case, map: &FsMap) -> Vec<ModUnit> {
        let (ok, _) = manifests(map);
        let names: BTreeMap<String, String> = ok.iter().map(|m| (m.id.clone(), m.dir.display().to_string())).collect();
        ok.into_iter()
            // SMAPI's own bundled helpers are part of the loader.
            .filter(|m| !m.id.starts_with("smapi."))
            .map(|m| ModUnit { name: m.name, requires: m.requires.iter().filter_map(|r| names.get(r).cloned()).collect(), path: m.dir, suspicion: 0.0 })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lenient() {
        let v = super::lenient_json("\u{feff}{ // c\n \"Name\": \"a // b\", /* x */ \"L\": [1,2,], }").unwrap();
        assert_eq!(v["Name"], "a // b");
        assert_eq!(v["L"][1], 2);
    }
}
