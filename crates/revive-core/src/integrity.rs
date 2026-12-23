//! File integrity: launcher state, missing/empty files, missing DLLs, and hash
//! verification against Steam's own depot manifests when they are cached locally.

use crate::{
    ctx::{Ctx, EventKind},
    discovery::{steam_roots, vdf},
    indexer::FsMap,
    model::*,
    util::*,
};
use anyhow::{bail, Result};
use serde_json::json;
use sha1::{Digest, Sha1};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// 32- or 64-bit image, and the DLLs it needs at load time.
#[derive(Debug, Clone)]
pub struct PeInfo {
    pub is_64: bool,
    pub large_address_aware: bool,
    pub imports: Vec<String>,
}

pub fn pe_info(p: &Path) -> Result<PeInfo> {
    let b = fs::read(p)?;
    let pe = goblin::pe::PE::parse(&b)?;
    let mut imports: Vec<String> = pe.libraries.iter().map(|s| s.to_string()).collect();
    imports.sort();
    imports.dedup();
    Ok(PeInfo { is_64: pe.is_64, large_address_aware: pe.header.coff_header.characteristics & 0x20 != 0, imports })
}

/// Load-time DLLs that exist neither beside the game nor in the matching system folder.
pub fn missing_imports(ctx: &Ctx, exe: &Path, info: &PeInfo) -> Vec<String> {
    let win = &ctx.env.windows;
    let sys = if !info.is_64 && win.join("SysWOW64").is_dir() { win.join("SysWOW64") } else { win.join("System32") };
    if !sys.is_dir() {
        return vec![]; // cannot judge without a Windows folder
    }
    let dir = exe.parent().unwrap_or(Path::new("."));
    info.imports
        .iter()
        // API sets are virtual names resolved by the loader.
        .filter(|d| !d.to_lowercase().starts_with("api-ms-") && !d.to_lowercase().starts_with("ext-ms-"))
        .filter(|d| !dir.join(d).exists() && !sys.join(d).exists() && !win.join(d).exists())
        .cloned()
        .collect()
}

/// Which package provides a missing runtime DLL.
pub fn runtime_for(dll: &str) -> Option<&'static str> {
    let d = dll.to_lowercase();
    let has = |p: &[&str]| p.iter().any(|x| d.starts_with(x));
    if has(&["vcruntime14", "msvcp14", "concrt14", "vccorlib14"]) {
        Some("Microsoft Visual C++ 2015-2022 Redistributable")
    } else if has(&["msvcr120", "msvcp120"]) {
        Some("Microsoft Visual C++ 2013 Redistributable")
    } else if has(&["msvcr110", "msvcp110"]) {
        Some("Microsoft Visual C++ 2012 Redistributable")
    } else if has(&["msvcr100", "msvcp100"]) {
        Some("Microsoft Visual C++ 2010 Redistributable")
    } else if has(&["msvcr90", "msvcp90"]) {
        Some("Microsoft Visual C++ 2008 Redistributable")
    } else if has(&["msvcr80", "msvcp80"]) {
        Some("Microsoft Visual C++ 2005 Redistributable")
    } else if has(&["d3dx9", "d3dx10", "d3dx11", "xinput1_3", "xaudio2_7", "x3daudio1", "d3dcompiler_43"]) {
        Some("DirectX End-User Runtimes (June 2010)")
    } else if has(&["openal32"]) {
        Some("OpenAL")
    } else {
        None
    }
}

pub fn check(ctx: &Ctx, game: &GameInstall, map: &FsMap, exe: Option<&Path>) -> Result<Vec<Evidence>> {
    let mut out = vec![];
    if map.install_files == 0 {
        out.push(Evidence::new("integrity.empty_install", "File check", Severity::Problem, "The game folder contains no files").path(&map.install_dir));
        return Ok(out);
    }
    if !map.empty_files.is_empty() {
        out.push(
            Evidence::new("integrity.empty_files", "File check", Severity::Problem, format!("{} game file(s) are empty (0 bytes)", map.empty_files.len()))
                .paths(map.empty_files.iter().take(50).cloned().collect()),
        );
    }
    if !map.unreadable.is_empty() {
        out.push(
            Evidence::new("integrity.unreadable", "File check", Severity::Warning, format!("{} path(s) could not be read with your account's permissions", map.unreadable.len()))
                .paths(map.unreadable.iter().take(20).cloned().collect()),
        );
    }
    match exe {
        None => out.push(Evidence::new("integrity.no_exe", "File check", Severity::Problem, "No game executable was found in the install folder").path(&map.install_dir)),
        Some(exe) => match pe_info(exe) {
            Err(e) => out.push(
                Evidence::new("integrity.bad_exe", "File check", Severity::Problem, format!("{} is not a valid Windows program", file_name(exe)))
                    .detail(e.to_string())
                    .path(exe),
            ),
            Ok(info) => {
                for dll in missing_imports(ctx, exe, &info) {
                    let pkg = runtime_for(&dll);
                    out.push(
                        Evidence::new("deps.missing_dll", "Dependency check", Severity::Problem, format!("{} needs {dll}, which is not installed", file_name(exe)))
                            .detail(pkg.map(|p| format!("Provided by: {p} ({})", if info.is_64 { "x64" } else { "x86" })).unwrap_or_else(|| "Not a known runtime; it is probably a missing game file".into()))
                            .path(exe)
                            .data(json!({"dll": dll, "package": pkg, "x64": info.is_64})),
                    );
                }
                out.push(
                    Evidence::new("integrity.exe", "File check", Severity::Info, format!("{} is a {}-bit program", file_name(exe), if info.is_64 { 64 } else { 32 }))
                        .path(exe)
                        .data(json!({"x64": info.is_64, "laa": info.large_address_aware})),
                );
            }
        },
    }
    if game.store == Store::Steam {
        out.extend(steam_state(ctx, game)?);
    }
    Ok(out)
}

fn steam_state(ctx: &Ctx, game: &GameInstall) -> Result<Vec<Evidence>> {
    let mut out = vec![];
    let Some(mf) = &game.manifest else { return Ok(out) };
    let Ok(b) = fs::read(mf) else { return Ok(out) };
    let doc = vdf::parse(&decode_text(&b));
    let Some(s) = doc.node("AppState") else {
        out.push(Evidence::new("integrity.steam_manifest_bad", "Steam", Severity::Problem, "Steam's record for this game is unreadable").path(mf));
        return Ok(out);
    };
    let flags: u32 = s.text("StateFlags").and_then(|f| f.parse().ok()).unwrap_or(4);
    if flags != 4 {
        let mut why = vec![];
        for (bit, t) in [(2, "update required"), (32, "files missing"), (128, "files corrupt"), (256, "update running"), (512, "update paused"), (1024, "update started")] {
            if flags & bit != 0 {
                why.push(t);
            }
        }
        out.push(
            Evidence::new("integrity.steam_incomplete", "Steam", Severity::Problem, format!("Steam reports this install as not ready ({})", if why.is_empty() { format!("state {flags}") } else { why.join(", ") }))
                .path(mf)
                .data(json!({ "flags": flags })),
        );
    }
    // Hash check against depot manifests that Steam keeps on disk.
    let depots: Vec<(String, String)> = s
        .node("InstalledDepots")
        .map(|d| d.children.iter().filter_map(|(id, v)| match v { vdf::Value::Node(n) => Some((id.clone(), n.text("manifest")?.to_string())), _ => None }).collect())
        .unwrap_or_default();
    let caches: Vec<PathBuf> = steam_roots(&ctx.env).into_iter().map(|r| r.join("depotcache")).collect();
    let (mut checked, mut bad, mut missing) = (0usize, vec![], vec![]);
    for (depot, manifest) in depots {
        let Some(f) = caches.iter().map(|c| c.join(format!("{depot}_{manifest}.manifest"))).find(|p| p.is_file()) else { continue };
        let Ok(files) = fs::read(&f).map_err(Into::into).and_then(|b| parse_depot_manifest(&b)) else { continue };
        if files.is_empty() {
            continue;
        }
        ctx.say(EventKind::Operation, format!("Verifying {} files against Steam's manifest for depot {depot}", files.len()));
        for (name, size, sha) in files {
            ctx.cancel.check()?;
            let p = normalize(&game.install_dir.join(name.replace('\\', std::path::MAIN_SEPARATOR_STR)));
            if !is_within(&p, &game.install_dir) {
                continue;
            }
            match fs::metadata(&p) {
                Err(_) => missing.push(p),
                Ok(m) if m.is_dir() => {}
                Ok(m) => {
                    checked += 1;
                    if m.len() != size || sha1_file(&p).map(|h| h != sha).unwrap_or(false) {
                        bad.push(p);
                    }
                }
            }
        }
    }
    if checked > 0 {
        out.push(Evidence::new("integrity.verified", "Steam manifest", Severity::Info, format!("{} file(s) checked by hash: {} differ, {} missing", checked, bad.len(), missing.len())));
    }
    if !missing.is_empty() {
        out.push(Evidence::new("integrity.missing_files", "Steam manifest", Severity::Problem, format!("{} game file(s) are missing", missing.len())).paths(missing.into_iter().take(50).collect()));
    }
    if !bad.is_empty() {
        out.push(
            Evidence::new("integrity.modified_files", "Steam manifest", Severity::Warning, format!("{} game file(s) differ from the original", bad.len()))
                .detail("They may be corrupted, or changed on purpose by a mod or patch")
                .paths(bad.into_iter().take(50).collect()),
        );
    }
    Ok(out)
}

fn sha1_file(p: &Path) -> Result<Vec<u8>> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finalize().to_vec());
        }
        h.update(&buf[..n]);
    }
}

/// Protobuf wire reader, just enough for Steam's ContentManifestPayload.
struct Pb<'a>(&'a [u8]);
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}
impl<'a> Pb<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let (b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= ((b & 0x7F) as u64).checked_shl(i * 7)?;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let r = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(r)
    }
    fn next(&mut self) -> Option<(u64, Field<'a>)> {
        let tag = self.varint()?;
        Some((
            tag >> 3,
            match tag & 7 {
                0 => Field::Varint(self.varint()?),
                1 => Field::Bytes(self.take(8)?),
                2 => {
                    let n = self.varint()? as usize;
                    Field::Bytes(self.take(n)?)
                }
                5 => Field::Bytes(self.take(4)?),
                _ => return None,
            },
        ))
    }
}

/// Returns (relative path, size, SHA-1) for each file. Empty when the manifest's
/// file names are encrypted, because then nothing can be compared.
pub fn parse_depot_manifest(b: &[u8]) -> Result<Vec<(String, u64, Vec<u8>)>> {
    let mut o = 0;
    let mut files = vec![];
    let mut encrypted = false;
    let word = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    while let (Some(magic), Some(len)) = (word(o), word(o + 4)) {
        let Some(body) = b.get(o + 8..o + 8 + len as usize) else { bail!("truncated manifest") };
        let mut pb = Pb(body);
        match magic {
            0x71F617D0 => {
                while let Some((1, Field::Bytes(m))) = pb.next() {
                    let mut f = Pb(m);
                    let (mut name, mut size, mut flags, mut sha) = (String::new(), 0, 0, vec![]);
                    while let Some((n, v)) = f.next() {
                        match (n, v) {
                            (1, Field::Bytes(b)) => name = String::from_utf8_lossy(b).into_owned(),
                            (2, Field::Varint(v)) => size = v,
                            (3, Field::Varint(v)) => flags = v,
                            (5, Field::Bytes(b)) => sha = b.to_vec(),
                            _ => {}
                        }
                    }
                    if flags & 64 == 0 && sha.len() == 20 {
                        files.push((name, size, sha)); // 64 marks a directory
                    }
                }
            }
            0x1F4812BE => {
                while let Some((n, v)) = pb.next() {
                    if let (4, Field::Varint(1)) = (n, v) {
                        encrypted = true;
                    }
                }
            }
            0x1B81B817 => {}
            0x32C415AB => break,
            _ => bail!("not a Steam manifest"),
        }
        o += 8 + len as usize;
    }
    Ok(if encrypted { vec![] } else { files })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn section(magic: u32, body: Vec<u8>) -> Vec<u8> {
        [magic.to_le_bytes().to_vec(), (body.len() as u32).to_le_bytes().to_vec(), body].concat()
    }
    #[test]
    fn depot_manifest_roundtrip() {
        let mut m = vec![0x0A, 5];
        m.extend(b"a.txt");
        m.extend([0x10, 3, 0x18, 0, 0x2A, 20]);
        m.extend([7u8; 20]);
        let mut body = vec![0x0A, m.len() as u8];
        body.extend(m);
        let mut f = section(0x71F617D0, body);
        assert_eq!(parse_depot_manifest(&f).unwrap(), vec![("a.txt".to_string(), 3, vec![7u8; 20])]);
        f.extend(section(0x1F4812BE, vec![0x20, 1]));
        assert!(parse_depot_manifest(&f).unwrap().is_empty());
        assert!(parse_depot_manifest(b"junkjunkjunkjunk").is_err());
    }
}
