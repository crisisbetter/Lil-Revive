//! Path policy. Reads are limited to game-related places; writes are limited to
//! explicit scopes that belong to one game.

use crate::util::{ext_lower, is_within, normalize};
use anyhow::{bail, Result};
use regex::Regex;
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

/// Folder names that are never entered, wherever they appear.
const PRIVATE: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", "credentials", "protect", "vault", "crypto", "outlook", "thunderbird",
    "outlook files", "user data", "firefox", "chrome", "edge", "bravesoftware", "opera software", "signal", "telegram desktop",
    "whatsapp", "slack", "discord", "keepass", "1password", "bitwarden", "wallets", "electrum", "quicken", "turbotax",
    "system32", "syswow64", "winsxs", "$recycle.bin", "system volume information", "windowsapps.old",
];

/// Anti-cheat and DRM components are off limits for any change.
const PROTECTED: &[&str] = &[
    "easyanticheat", "easyanticheat_eos", "battleye", "punkbuster", "vanguard", "ricochet", "eaanticheat", "denuvo", "faceit",
];

pub fn is_private(p: &Path) -> bool {
    p.components().any(|c| PRIVATE.contains(&c.as_os_str().to_string_lossy().to_lowercase().as_str()))
}

pub fn is_protected(p: &Path) -> bool {
    p.components().any(|c| {
        let c = c.as_os_str().to_string_lossy().to_lowercase();
        PROTECTED.iter().any(|x| c == *x || c.starts_with(&format!("{x}_")) || c.starts_with(&format!("{x}.")))
    })
}

/// Whether a path is, or lies in, a folder of saved games.
pub fn is_save(p: &Path) -> bool {
    p.components().any(|c| matches!(c.as_os_str().to_string_lossy().to_lowercase().as_str(), "saves" | "save" | "savegames" | "savedgames" | "saved games" | "savegame"))
}

static UNSAFE_ADVICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)https?://|www\.|\b(powershell|cmd(\.exe)?|regedit|bcdedit|reg add|crack(ed)?|keygen|no-?cd|torrent)\b|",
        r"\b(disabl\w*|turn(ing)? off|deactivat\w*|uninstall\w*|remov\w*|paus\w*|stop\w*|bypass\w*|whitelist\w*|exclu\w*)\b[^.]{0,60}\b(anti-?virus|defender|firewall|security|smartscreen|uac|user account control|secure boot|memory integrity|core isolation|anti-?cheat|easyanticheat|battleye|drm|denuvo)\b"
    ))
    .expect("advice pattern")
});

/// Steps shown to the owner. REVIVE never advises weakening the computer's
/// protection or running commands, whoever wrote the text.
pub fn check_advice(text: &str) -> Result<()> {
    match UNSAFE_ADVICE.find(text) {
        Some(m) => bail!("refused: this advice is not allowed (\"{}\")", m.as_str()),
        None => Ok(()),
    }
}

#[derive(Clone, Debug)]
pub struct PathPolicy {
    /// Folders REVIVE may change for this game.
    pub write_scopes: Vec<PathBuf>,
}

impl PathPolicy {
    /// Checks a path that is about to be created, changed or moved, and returns
    /// its normalised form.
    pub fn check_write(&self, p: &Path) -> Result<PathBuf> {
        if !p.is_absolute() {
            bail!("refused: {} is not an absolute path", p.display());
        }
        let n = normalize(p);
        let Some(scope) = self.write_scopes.iter().find(|s| is_within(&n, s)) else {
            bail!("refused: {} is outside this game's folders", p.display());
        };
        if n.components().count() == normalize(scope).components().count() {
            bail!("refused: {} is a whole game folder", p.display());
        }
        // Private-looking names above the scope (a user called "Vault") are fine.
        let inner: PathBuf = n.components().skip(normalize(scope).components().count()).collect();
        if is_private(&inner) || is_protected(&inner) {
            bail!("refused: {} is protected", p.display());
        }
        // A junction or symlink inside the scope could lead anywhere, so the real
        // location of the deepest existing ancestor has to be in scope too.
        let mut anc = n.as_path();
        while !anc.exists() {
            match anc.parent() {
                Some(a) => anc = a,
                None => break,
            }
        }
        if let (Ok(real), Ok(real_scope)) = (anc.canonicalize(), scope.canonicalize()) {
            if !is_within(&real, &real_scope) {
                bail!("refused: {} leads outside this game's folders through a link", p.display());
            }
        }
        Ok(n)
    }

    /// Editing in place is limited to text configuration.
    pub fn check_edit(&self, p: &Path) -> Result<PathBuf> {
        let n = self.check_write(p)?;
        const TEXT: &[&str] = &["ini", "cfg", "txt", "json", "xml", "sgr", "toml", "conf", "config", "yaml", "yml"];
        if !TEXT.contains(&ext_lower(&n).as_str()) {
            bail!("refused: {} is not a text configuration file", p.display());
        }
        Ok(n)
    }
}

/// Launcher links REVIVE may open. Everything else is refused.
pub fn check_uri(uri: &str) -> Result<()> {
    let digits = |s: &str| !s.is_empty() && s.len() < 24 && s.bytes().all(|b| b.is_ascii_digit());
    let ok = uri.strip_prefix("steam://validate/").is_some_and(digits)
        || uri.strip_prefix("steam://rungameid/").is_some_and(digits)
        || uri
            .strip_prefix("com.epicgames.launcher://apps/")
            .and_then(|r| r.strip_suffix("?action=launch&silent=true"))
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b"%-_".contains(&b)))
        || uri.strip_prefix("uplay://launch/").and_then(|r| r.strip_suffix("/0")).is_some_and(digits);
    if ok {
        Ok(())
    } else {
        bail!("refused: {uri} is not a supported launcher link")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_stay_in_scope() {
        let t = tempfile::tempdir().unwrap();
        let game = t.path().join("game");
        std::fs::create_dir_all(game.join("EasyAntiCheat")).unwrap();
        std::fs::create_dir_all(t.path().join("other")).unwrap();
        let p = PathPolicy { write_scopes: vec![game.clone()] };
        assert!(p.check_write(&game.join("a/b.txt")).is_ok());
        assert!(p.check_write(&game).is_err());
        assert!(p.check_write(&game.join("../other/x")).is_err());
        assert!(p.check_write(&t.path().join("other/x")).is_err());
        assert!(p.check_write(&game.join("EasyAntiCheat/x.dll")).is_err());
        assert!(p.check_write(Path::new("relative.txt")).is_err());
        assert!(p.check_edit(&game.join("game.exe")).is_err());
        assert!(p.check_edit(&game.join("game.ini")).is_ok());
    }
    #[cfg(unix)]
    #[test]
    fn links_cannot_escape() {
        let t = tempfile::tempdir().unwrap();
        let (game, other) = (t.path().join("game"), t.path().join("other"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&other, game.join("link")).unwrap();
        let p = PathPolicy { write_scopes: vec![game.clone()] };
        assert!(p.check_write(&game.join("link/x.txt")).is_err());
    }
    #[test]
    fn advice_never_weakens_protection() {
        for bad in ["Disable your antivirus and retry", "Turn off Windows Defender first", "Run powershell -c x", "Get it from https://x.example/a.exe", "add an exclusion: exclude the folder from security scans", "Bypass the DRM"] {
            assert!(check_advice(bad).is_err(), "{bad}");
        }
        for ok in ["Lower the texture settings and test again.", "Update the graphics driver from the maker's own site.", "Turn off unused store content in the launcher."] {
            assert!(check_advice(ok).is_ok(), "{ok}");
        }
    }
    #[test]
    fn uris_are_allowlisted() {
        assert!(check_uri("steam://validate/47890").is_ok());
        assert!(check_uri("steam://rungameid/47890").is_ok());
        for bad in ["steam://validate/47890 & calc", "steam://install/1", "file:///c:/x.exe", "https://example.com", "ms-settings:x"] {
            assert!(check_uri(bad).is_err(), "{bad}");
        }
    }
}
