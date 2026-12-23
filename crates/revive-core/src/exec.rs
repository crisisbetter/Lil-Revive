//! Controlled execution layer: the only code that changes game files. It accepts
//! [`ActionKind`] values, validates them against the path policy, journals an
//! undo entry and then acts. There is no way to run arbitrary commands.

use crate::{
    adapters::GameAdapter,
    backup::Session,
    ctx::{Ctx, EventKind},
    indexer::FsMap,
    model::*,
    platform::{os, Hive},
    security::policy::{self, PathPolicy},
    util::*,
};
use anyhow::{bail, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const QUARANTINE: &str = "_REVIVE_Quarantine";
const LAYERS: &str = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

pub struct Executor<'a> {
    pub ctx: &'a Ctx,
    pub game: &'a GameInstall,
    pub map: &'a FsMap,
    pub adapter: &'a dyn GameAdapter,
    pub exe: Option<PathBuf>,
    pub policy: PathPolicy,
    pub session: Session,
}

impl<'a> Executor<'a> {
    pub fn new(ctx: &'a Ctx, game: &'a GameInstall, map: &'a FsMap, adapter: &'a dyn GameAdapter) -> Result<Self> {
        let session = Session::begin(&ctx.env.data, &game.name, ctx.env.registry.clone())?;
        ctx.say_with(EventKind::Backup, format!("Opened repair session {}", session.info.id), Some(format!("Undo records: {}", Session::root(&ctx.env.data).join(&session.info.id).display())));
        Ok(Executor { exe: adapter.main_exe(game, map), policy: scopes(map), ctx, game, map, adapter, session })
    }

    /// Checks an action without doing anything. Every proposal passes through
    /// here, whether it came from a rule or from an AI.
    pub fn validate(&self, k: &ActionKind) -> Result<()> {
        validate(k, &self.policy, self.map, self.adapter, self.game, self.exe.as_deref())
    }

    fn quarantine_path(&self, p: &Path) -> Result<PathBuf> {
        let scope = self.policy.write_scopes.iter().filter(|s| is_within(p, s)).max_by_key(|s| s.components().count()).context("outside the game's folders")?;
        // Beside the originals: moving stays instant and needs no extra space.
        let rel: PathBuf = normalize(p).components().skip(normalize(scope).components().count()).collect();
        Ok(scope.join(QUARANTINE).join(&self.session.info.id).join(format!("{:04}", self.session.checkpoint())).join(rel))
    }

    pub fn quarantine(&mut self, p: &Path, regenerable: bool, reason: &str) -> Result<()> {
        let p = self.policy.check_write(p)?;
        let to = self.quarantine_path(&p)?;
        self.session.move_file(&p, &to, regenerable, reason).map_err(explain)
    }

    pub fn execute(&mut self, a: &RepairAction) -> Result<()> {
        self.validate(&a.kind)?;
        let ctx = self.ctx;
        ctx.cancel.check()?;
        match &a.kind {
            ActionKind::ClearCache { paths } | ActionKind::Quarantine { paths } => {
                let cache = matches!(a.kind, ActionKind::ClearCache { .. });
                for p in paths.iter().filter(|p| p.exists()) {
                    ctx.cancel.check()?;
                    ctx.say_with(EventKind::Modify, format!("Moving {} to quarantine", file_name(p)), Some(p.display().to_string()));
                    self.quarantine(p, cache, &a.reason)?;
                }
            }
            ActionKind::Relocate { from, to } => {
                ctx.say_with(EventKind::Modify, format!("Moving {} to {}", file_name(from), to.parent().unwrap_or(to).display()), Some(from.display().to_string()));
                self.session.move_file(from, to, false, &a.reason).map_err(explain)?;
            }
            ActionKind::RestoreDefault { path, template } => {
                let t = self.adapter.template(template).context("unknown template")?;
                self.write(path, t.as_bytes(), &a.reason)?;
            }
            ActionKind::SetIniValue { path, section, key, value } => {
                let old = fs::read(path)?;
                let new = set_ini(&decode_text(&old), section.as_deref(), key, value);
                self.write(path, &encode_like(&old, &new)?, &a.reason)?;
            }
            ActionKind::ReplaceLine { path, expected, replacement } => {
                let old = fs::read(path)?;
                let t = decode_text(&old);
                let mut n = 0;
                let new: String = t
                    .split_inclusive('\n')
                    .map(|l| {
                        let body = l.trim_end_matches(['\r', '\n']);
                        if body == expected {
                            n += 1;
                            format!("{replacement}{}", &l[body.len()..])
                        } else {
                            l.into()
                        }
                    })
                    .collect();
                if n == 0 {
                    bail!("{} no longer contains the expected line", file_name(path));
                }
                self.write(path, &encode_like(&old, &new)?, &a.reason)?;
            }
            ActionKind::ClearCompatFlags { exe } => {
                ctx.say(EventKind::Modify, format!("Removing the compatibility mode of {}", file_name(exe)));
                self.session.delete_registry_value(Hive::CurrentUser, LAYERS, &exe.display().to_string(), &a.reason)?;
            }
            ActionKind::LauncherVerify { uri } => {
                ctx.say(EventKind::Modify, "Asking the game's launcher to verify its files");
                os::open_uri(uri)?;
            }
            ActionKind::IsolateMods {} | ActionKind::Manual { .. } => bail!("this step is not a single action"),
        }
        Ok(())
    }

    fn write(&mut self, path: &Path, bytes: &[u8], reason: &str) -> Result<()> {
        let existed = path.exists();
        self.ctx.say_with(EventKind::Modify, format!("{} {}", if existed { "Editing" } else { "Creating" }, file_name(path)), Some(path.display().to_string()));
        self.session.write_file(path, bytes, reason).map_err(explain)?;
        if existed {
            self.ctx.say(EventKind::Backup, format!("Saved the original {} first", file_name(path)));
        }
        Ok(())
    }

    /// Clears caches that would carry one test's mods into the next. The owner's
    /// original caches are kept; ones produced by our own test runs are removed.
    pub fn reset_volatile_caches(&mut self, first: bool) -> Result<()> {
        for p in self.adapter.volatile_caches(self.map) {
            if !self.adapter.is_regenerable(self.map, &p) {
                continue;
            }
            let p = self.policy.check_write(&p)?;
            if first {
                self.quarantine(&p, true, "Caches depend on which mods are active")?;
            } else {
                fs::remove_file(&p)?;
            }
        }
        Ok(())
    }
}

pub fn scopes(map: &FsMap) -> PathPolicy {
    PathPolicy { write_scopes: std::iter::once(map.install_dir.clone()).chain(map.user_dirs.clone()).collect() }
}

pub fn validate(k: &ActionKind, policy: &PathPolicy, map: &FsMap, adapter: &dyn GameAdapter, game: &GameInstall, exe: Option<&Path>) -> Result<()> {
    let line = |s: &str| if s.contains(['\n', '\r', '\0']) || s.len() > 1000 { bail!("refused: value must be one short line") } else { Ok(()) };
    match k {
        ActionKind::ClearCache { paths } | ActionKind::Quarantine { paths } => {
            if paths.is_empty() {
                bail!("no files given");
            }
            for p in paths {
                policy.check_write(p)?;
                if matches!(k, ActionKind::ClearCache { .. }) && !adapter.is_regenerable(map, p) {
                    bail!("refused: {} is not a cache the game rebuilds", p.display());
                }
                if exe == Some(p.as_path()) || (matches!(ext_lower(p).as_str(), "exe" | "sys")) {
                    bail!("refused: {} is a program file", p.display());
                }
                // Top-level folders such as Saves or Mods are never moved as a whole.
                if map.user_dirs.iter().any(|u| p.parent() == Some(u)) && p.is_dir() {
                    bail!("refused: {} is a whole data folder", p.display());
                }
                if is_within(p, &map.install_dir) && p.is_dir() && p.parent() == Some(&map.install_dir) {
                    bail!("refused: {} is a whole game folder", p.display());
                }
            }
        }
        ActionKind::Relocate { from, to } => {
            policy.check_write(from)?;
            policy.check_write(to)?;
            if !from.is_file() || to.exists() || ext_lower(from) != ext_lower(to) {
                bail!("refused: the file cannot be moved there");
            }
            if matches!(ext_lower(from).as_str(), "exe" | "dll" | "sys") {
                bail!("refused: program files are not moved around");
            }
        }
        ActionKind::RestoreDefault { path, template } => {
            policy.check_edit(path)?;
            if adapter.template(template).is_none() {
                bail!("refused: no default file named {template}");
            }
        }
        ActionKind::SetIniValue { path, section, key, value } => {
            policy.check_edit(path)?;
            line(key)?;
            line(value)?;
            line(section.as_deref().unwrap_or(""))?;
            if key.trim().is_empty() || key.contains(['=', '[']) || !path.is_file() {
                bail!("refused: not a setting in an existing file");
            }
        }
        ActionKind::ReplaceLine { path, expected, replacement } => {
            policy.check_edit(path)?;
            line(expected)?;
            line(replacement)?;
            if expected.trim().is_empty() || !path.is_file() {
                bail!("refused: nothing to replace");
            }
        }
        ActionKind::ClearCompatFlags { exe } => {
            if !is_within(exe, &map.install_dir) {
                bail!("refused: that program does not belong to this game");
            }
        }
        ActionKind::LauncherVerify { uri } => {
            policy::check_uri(uri)?;
            if !game.store_id.as_ref().is_some_and(|id| uri.ends_with(&format!("/{id}"))) {
                bail!("refused: that link is for a different game");
            }
        }
        ActionKind::IsolateMods {} => {}
        ActionKind::Manual { instructions } => {
            if instructions.trim().is_empty() || instructions.len() > 2000 {
                bail!("refused: unusable instructions");
            }
            policy::check_advice(instructions)?;
        }
    }
    Ok(())
}

fn explain(e: anyhow::Error) -> anyhow::Error {
    let denied = e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|i| i.kind() == std::io::ErrorKind::PermissionDenied));
    if denied && !os::is_elevated() {
        e.context("Windows denied access. Close REVIVE, right-click it, choose \"Run as administrator\" and press FIX again")
    } else {
        e
    }
}

/// Sets a key, keeping comments, order and line endings of everything else.
fn set_ini(t: &str, section: Option<&str>, key: &str, value: &str) -> String {
    let nl = if t.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = t.lines().map(Into::into).collect();
    let mut cur: Option<String> = None;
    let (mut hit, mut end) = (None, if section.is_none() { Some(0) } else { None });
    for (i, l) in lines.iter().enumerate() {
        let s = l.trim();
        if s.starts_with('[') && s.ends_with(']') {
            cur = Some(s[1..s.len() - 1].to_string());
        }
        let inside = match (section, &cur) {
            (None, _) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        };
        if inside {
            if s.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key)) {
                hit = Some(i);
                break;
            }
            if !s.is_empty() {
                end = Some(i + 1);
            }
        }
    }
    match (hit, end) {
        (Some(i), _) => {
            let left = lines[i].split_once('=').unwrap().0.to_string();
            let space = if lines[i].contains("= ") { " " } else { "" };
            lines[i] = format!("{left}={space}{value}");
        }
        (None, Some(i)) => lines.insert(i, format!("{key}={value}")),
        (None, None) => lines.extend([format!("[{}]", section.unwrap_or("")), format!("{key}={value}")]),
    }
    lines.join(nl) + nl
}

#[cfg(test)]
mod tests {
    use super::set_ini;
    #[test]
    fn ini() {
        assert_eq!(set_ini("; c\r\n[a]\r\nx = 1\r\n[b]\r\nx=2\r\n", Some("b"), "X", "9"), "; c\r\n[a]\r\nx = 1\r\n[b]\r\nx=9\r\n");
        assert_eq!(set_ini("[a]\nx = 1\n\n[b]\ny=2\n", Some("a"), "z", "3"), "[a]\nx = 1\nz=3\n\n[b]\ny=2\n");
        assert_eq!(set_ini("a=1\n", Some("n"), "k", "v"), "a=1\n[n]\nk=v\n");
    }
}
