//! Removes identifying and secret text before anything is sent to an AI provider.

use crate::platform::HostEnv;
use regex::Regex;
use std::sync::LazyLock;

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"(?i)\b(sk-[a-z0-9_-]{16,}|gh[pousr]_[a-z0-9]{20,}|AKIA[0-9A-Z]{16}|eyJ[a-z0-9_-]{10,}\.[a-z0-9_-]+\.[a-z0-9_-]+)\b", "[secret]"),
        (r#"(?i)\b(password|passwd|pwd|token|secret|api[_-]?key|authorization|session[_-]?id|cd[_-]?key|serial|ergc)\b(\s*[:=]\s*)("[^"]*"|\S+(?: \S{20,})?)"#, "$1$2[secret]"),
        (r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b", "[email]"),
        (r"\b[A-Z0-9]{4,5}(?:-[A-Z0-9]{4,5}){2,5}\b", "[product-key]"),
        (r"\bS-1-5-21(?:-\d+){3,}\b", "[sid]"),
        (r"\b7656119\d{10}\b", "[steam-id]"),
        (r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b", "[ip]"),
        (r"(?i)\b[0-9a-f]{2}(?:[:-][0-9a-f]{2}){5}\b", "[mac]"),
        (r"(?im)^(\s*(?:computer|user|machine|host)\s*name\s*[:=]\s*).+$", "$1[name]"),
        // Any other account's profile folder.
        (r"(?i)([a-z]:[\\/]+(?:users|documents and settings)[\\/]+)([^\\/\r\n]+)", "$1[user]"),
        (r"(/home/)([^/\s]+)", "$1[user]"),
    ]
    .into_iter()
    .map(|(p, r)| (Regex::new(p).expect("redaction pattern"), r))
    .collect()
});

pub struct Redactor {
    literals: Vec<(Regex, String)>,
}

impl Redactor {
    /// `aliases` maps known folders to short names such as `{install}`, which also
    /// lets the AI refer to files without ever seeing real paths.
    pub fn new(env: &HostEnv, aliases: &[(String, std::path::PathBuf)]) -> Self {
        let mut l: Vec<(String, String)> = aliases.iter().map(|(a, p)| (p.display().to_string(), format!("{{{a}}}"))).collect();
        l.push((env.home.display().to_string(), "{home}".into()));
        l.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        let mut literals: Vec<(Regex, String)> = l
            .into_iter()
            .filter(|(p, _)| p.len() > 3)
            .map(|(p, a)| {
                let pat = regex::escape(&p).replace(r"\\", r"[\\/]+").replace('/', r"[\\/]+").replace(r"[\\[\\/]+]+", r"[\\/]+");
                (Regex::new(&format!("(?i){pat}")).unwrap_or_else(|_| Regex::new(&regex::escape(&p)).unwrap()), a)
            })
            .collect();
        for name in [
            env.home.file_name().map(|n| n.to_string_lossy().into_owned()),
            std::env::var("USERNAME").ok(),
            std::env::var("COMPUTERNAME").ok(),
        ]
        .into_iter()
        .flatten()
        {
            if name.len() >= 3 {
                literals.push((Regex::new(&format!(r"(?i)\b{}\b", regex::escape(&name))).unwrap(), "[name]".into()));
            }
        }
        Redactor { literals }
    }
    pub fn apply(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (r, a) in &self.literals {
            out = r.replace_all(&out, regex::NoExpand(a)).into_owned();
        }
        for (r, a) in RULES.iter() {
            out = r.replace_all(&out, *a).into_owned();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removes_identity_and_secrets() {
        let mut env = HostEnv::sandbox(tempfile::tempdir().unwrap().path());
        env.home = r"C:\Users\jane.doe".into();
        let r = Redactor::new(&env, &[("user_data".into(), r"C:\Users\jane.doe\Documents\Electronic Arts\The Sims 3".into())]);
        let s = r.apply(
            "C:\\Users\\jane.doe\\Documents\\Electronic Arts\\The Sims 3\\Mods\\a.package\nC:/Users/Bob/x\n\
             computer name: JANE-PC\nmail jane@example.com ip 192.168.1.20 key=ABCD-1234-EFGH-5678 sk-ant-api03-abcdefghijklmnopqrst",
        );
        assert!(s.contains("{user_data}\\Mods\\a.package"), "{s}");
        for leak in ["jane", "JANE-PC", "Bob", "example.com", "192.168", "ABCD-1234", "sk-ant"] {
            assert!(!s.contains(leak), "{leak} leaked: {s}");
        }
    }
    #[test]
    fn keeps_versions_and_addresses() {
        let env = HostEnv::sandbox(tempfile::tempdir().unwrap().path());
        let r = Redactor::new(&env, &[]);
        let s = "TS3W.exe at 0x0074ce95 ACCESS_VIOLATION";
        assert_eq!(r.apply(s), s);
    }
}
