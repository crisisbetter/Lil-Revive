use sha2::{Digest, Sha256};
use std::io::Read;
use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

pub fn hash_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex::encode(h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// Decodes text the way Windows tools write it: UTF-16 with BOM, UTF-8, or lossy.
pub fn decode_text(b: &[u8]) -> String {
    let u16s = |le: bool| -> String {
        let v: Vec<u16> = b[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        String::from_utf16_lossy(&v)
    };
    match b {
        [0xFF, 0xFE, ..] => u16s(true),
        [0xFE, 0xFF, ..] => u16s(false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Encodes edited text the way the original file was encoded. Refuses files whose
/// encoding is unknown, because rewriting them would damage other lines.
pub fn encode_like(original: &[u8], text: &str) -> anyhow::Result<Vec<u8>> {
    let u16s = |bom: [u8; 2], f: fn(u16) -> [u8; 2]| bom.into_iter().chain(text.encode_utf16().flat_map(f)).collect();
    Ok(match original {
        [0xFF, 0xFE, ..] => u16s([0xFF, 0xFE], u16::to_le_bytes),
        [0xFE, 0xFF, ..] => u16s([0xFE, 0xFF], u16::to_be_bytes),
        [0xEF, 0xBB, 0xBF, ..] => [&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat(),
        b if std::str::from_utf8(b).is_ok() => text.as_bytes().to_vec(),
        _ => anyhow::bail!("the file uses an unknown text encoding, so it is left alone"),
    })
}

/// Reads at most `max` bytes from the end of a text file.
pub fn read_text_tail(p: &Path, max: u64) -> std::io::Result<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(p)?;
    let len = f.metadata()?.len();
    if len <= max {
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        return Ok(decode_text(&b));
    }
    let mut bom = [0u8; 2];
    f.read_exact(&mut bom)?;
    let start = (len - max) & !1;
    f.seek(SeekFrom::Start(start))?;
    let mut b = if bom == [0xFF, 0xFE] || bom == [0xFE, 0xFF] { bom.to_vec() } else { vec![] };
    f.take(max + 2).read_to_end(&mut b)?;
    Ok(decode_text(&b))
}

/// Lexically removes `.` and `..` without touching the disk.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Path prefix test that ignores case and separator style, as Windows does.
pub fn is_within(path: &Path, root: &Path) -> bool {
    let key = |p: &Path| -> Vec<String> {
        normalize(p).components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
    };
    let (p, r) = (key(path), key(root));
    !r.is_empty() && p.len() >= r.len() && p[..r.len()] == r[..]
}

pub fn ext_lower(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

pub fn human(bytes: u64) -> String {
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", ["B", "KB", "MB", "GB", "TB"][i])
    }
}

pub fn mtime(p: &Path) -> Option<chrono::DateTime<chrono::Utc>> {
    std::fs::metadata(p).ok()?.modified().ok().map(Into::into)
}

/// Resolves "(s)" by the number before it: "1 file(s) are" -> "1 file is".
pub fn plural(s: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d+) ((?:[\w/.'-]+ ){0,3}?[\w/]+)\(s\)( (?:are|have|belong|lie)\b)?").unwrap());
    RE.replace_all(s, |c: &regex::Captures| {
        let verb = c.get(3).map_or("", |m| m.as_str());
        if &c[1] == "1" {
            let verb = match verb.trim() {
                "are" => " is",
                "have" => " has",
                "belong" => " belongs",
                "lie" => " lies",
                _ => "",
            };
            format!("1 {}{verb}", &c[2])
        } else {
            format!("{} {}s{verb}", &c[1], &c[2])
        }
    })
    .into_owned()
}

/// Lowercase alphanumerics only, for tolerant name matching.
pub fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plurals() {
        assert_eq!(plural("1 mod package(s) are damaged"), "1 mod package is damaged");
        assert_eq!(plural("Undid 27 change(s); 1 archive(s) in"), "Undid 27 changes; 1 archive in");
        assert_eq!(plural("12 Sims3Pack file(s) are in"), "12 Sims3Pack files are in");
    }
    #[test]
    fn within_is_component_wise_and_case_insensitive() {
        assert!(is_within(Path::new("/Games/Sims/a.txt"), Path::new("/games/sims")));
        assert!(!is_within(Path::new("/games/sims3evil/a"), Path::new("/games/sims3")));
        assert!(!is_within(Path::new("/games/sims/../../etc/x"), Path::new("/games/sims")));
    }
    #[test]
    fn decodes_utf16() {
        let b: Vec<u8> = [0xFF, 0xFE].into_iter().chain("hé".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(decode_text(&b), "hé");
    }
}
