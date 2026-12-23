//! DBPF packages (The Sims 2, 3 and 4). Reads the header and index only, so
//! thousands of packages can be analysed quickly.
use anyhow::{bail, Context, Result};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub const T_SCRIPT: u32 = 0x073FAA07; // S3SA: script assembly
pub const T_TUNING: u32 = 0x0333406C; // _XML: tuning
pub const T_NAMEMAP: u32 = 0x0166038C;
pub const T_MANIFEST: u32 = 0x73E93EEB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub t: u32,
    pub g: u32,
    pub i: u64,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: Key,
    pub offset: u32,
    pub size: u32,
    pub mem_size: u32,
    pub compressed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sims2,
    Sims3,
    Sims4,
    /// "DBPP": encrypted store content, readable only by the game.
    Protected,
}

#[derive(Debug)]
pub struct Package {
    pub kind: Kind,
    pub entries: Vec<Entry>,
}

pub fn read(p: &Path) -> Result<Package> {
    let mut f = File::open(p)?;
    let len = f.metadata()?.len();
    if len == 0 {
        bail!("the file is empty");
    }
    let mut h = [0u8; 96];
    f.read_exact(&mut h).context("the file is too short to be a package")?;
    let w = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
    match &h[..4] {
        b"DBPF" => {}
        b"DBPP" => return Ok(Package { kind: Kind::Protected, entries: vec![] }),
        b"PK\x03\x04" => bail!("this is a ZIP archive renamed to .package"),
        b"Rar!" => bail!("this is a RAR archive renamed to .package"),
        _ if h.starts_with(b"\x07\0\0\0TS3Pack") => bail!("this is a Sims3Pack renamed to .package"),
        _ if h.contains(&b'<') && std::str::from_utf8(&h).is_ok_and(|s| s.trim_start().to_lowercase().starts_with("<!doctype") || s.trim_start().to_lowercase().starts_with("<html")) => {
            bail!("this is a web page saved by a failed download")
        }
        _ => bail!("the package header is damaged"),
    }
    let kind = match (w(4), w(8)) {
        (1, _) => return Ok(Package { kind: Kind::Sims2, entries: vec![] }),
        (2, 0) => Kind::Sims3,
        (2, _) => Kind::Sims4,
        (a, b) => bail!("unknown package version {a}.{b}"),
    };
    if kind == Kind::Sims4 {
        return Ok(Package { kind, entries: vec![] });
    }
    let (count, size, offset) = (w(36) as usize, w(44) as u64, w(64) as u64);
    if count == 0 {
        return Ok(Package { kind, entries: vec![] });
    }
    if offset < 96 || offset + size > len {
        bail!("the file is cut off: its index should end at byte {}, but the file has {len} bytes", offset + size);
    }
    if size > 1 << 28 {
        bail!("the package index has an implausible size");
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut ix = vec![0u8; size as usize];
    f.read_exact(&mut ix)?;
    let mut words = ix.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()));
    let mut next = || words.next().context("the package index ends early");
    // Bits set in `flags` mark columns whose value is shared by every entry.
    let flags = next()?;
    let mut shared = [None; 8];
    for (b, s) in shared.iter_mut().enumerate() {
        if flags & (1 << b) != 0 {
            *s = Some(next()?);
        }
    }
    let mut entries = Vec::with_capacity(count.min(1 << 20));
    for _ in 0..count {
        let mut r = [0u32; 8];
        for (v, s) in r.iter_mut().zip(&shared) {
            *v = match s {
                Some(x) => *x,
                None => next()?,
            };
        }
        let e = Entry {
            key: Key { t: r[0], g: r[1], i: (r[2] as u64) << 32 | r[3] as u64 },
            offset: r[4],
            size: r[5] & 0x7FFF_FFFF,
            mem_size: r[6],
            compressed: r[7] & 0xFFFF == 0xFFFF,
        };
        if e.offset as u64 + e.size as u64 > len {
            bail!("the file is cut off: a resource points past its end");
        }
        entries.push(e);
    }
    Ok(Package { kind, entries })
}

const MAX_RESOURCE: usize = 64 << 20;

/// Reads and decompresses one resource.
pub fn resource(p: &Path, e: &Entry) -> Result<Vec<u8>> {
    if e.size as usize > MAX_RESOURCE {
        bail!("resource too large");
    }
    let mut f = File::open(p)?;
    f.seek(SeekFrom::Start(e.offset as u64))?;
    let mut b = vec![0u8; e.size as usize];
    f.read_exact(&mut b)?;
    if e.compressed {
        super::refpack::decompress(&b, MAX_RESOURCE)
    } else {
        Ok(b)
    }
}

/// Recovers the .NET assembly inside an S3SA resource. The game stores it with a
/// simple XOR scrambling that every Sims 3 mod tool reads; there is no key.
pub fn script_assembly(res: &[u8]) -> Result<Vec<u8>> {
    let take = |o: usize, n: usize| res.get(o..o.checked_add(n)?).context("script resource ends early").ok();
    let bad = || anyhow::anyhow!("script resource ends early");
    let mut o = 1;
    if *res.first().ok_or_else(bad)? > 1 {
        let chars = u32::from_le_bytes(take(o, 4).ok_or_else(bad)?.try_into()?) as usize;
        o += 4 + chars.checked_mul(2).ok_or_else(bad)?;
    }
    o += 4 + 64;
    let blocks = u16::from_le_bytes(take(o, 2).ok_or_else(bad)?.try_into()?) as usize;
    o += 2;
    let table = take(o, blocks * 8).ok_or_else(bad)?;
    o += blocks * 8;
    if blocks == 0 {
        bail!("script resource is empty");
    }
    let mut seed = table.chunks_exact(8).fold(0u64, |a, c| a.wrapping_add(u64::from_le_bytes(c.try_into().unwrap())));
    seed &= table.len() as u64 - 1;
    let mut out = Vec::with_capacity(blocks * 512);
    for b in 0..blocks {
        if table[b * 8] & 1 != 0 {
            out.extend_from_slice(&[0; 512]);
            continue;
        }
        for v in take(o, 512).ok_or_else(bad)? {
            out.push(v ^ table[seed as usize]);
            seed = (seed + *v as u64) % table.len() as u64;
        }
        o += 512;
    }
    if !out.starts_with(b"MZ") {
        bail!("script resource does not contain a .NET assembly");
    }
    Ok(out)
}

/// Builds small packages for tests and fixtures.
pub fn build(entries: &[(Key, Vec<u8>)], minor: u32) -> Vec<u8> {
    let mut body = vec![0u8; 96];
    body[..4].copy_from_slice(b"DBPF");
    let mut index = 0u32.to_le_bytes().to_vec();
    for (k, d) in entries {
        let off = body.len() as u32;
        body.extend_from_slice(d);
        for v in [k.t, k.g, (k.i >> 32) as u32, k.i as u32, off, d.len() as u32 | 0x8000_0000, d.len() as u32, 0x0001_0000] {
            index.extend_from_slice(&v.to_le_bytes());
        }
    }
    let ix_off = body.len() as u32;
    let mut put = |o: usize, v: u32| body[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(4, 2);
    put(8, minor);
    put(36, entries.len() as u32);
    put(44, index.len() as u32);
    put(60, 3);
    put(64, ix_off);
    body.extend(index);
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_index_and_detects_damage() {
        let t = tempfile::tempdir().unwrap();
        let k = Key { t: T_TUNING, g: 0, i: 0x1122334455667788 };
        let b = build(&[(k, b"<xml/>".to_vec()), (Key { t: 1, g: 2, i: 3 }, vec![9; 50])], 0);
        let f = t.path().join("a.package");
        std::fs::write(&f, &b).unwrap();
        let p = read(&f).unwrap();
        assert_eq!((p.kind, p.entries.len(), p.entries[0].key), (Kind::Sims3, 2, k));
        assert_eq!(resource(&f, &p.entries[0]).unwrap(), b"<xml/>");
        std::fs::write(&f, &b[..b.len() - 20]).unwrap();
        assert!(read(&f).unwrap_err().to_string().contains("cut off"));
        std::fs::write(&f, build(&[], 1)).unwrap();
        assert_eq!(read(&f).unwrap().kind, Kind::Sims4);
        std::fs::write(&f, [b"<!DOCTYPE html><html>".to_vec(), vec![b' '; 100]].concat()).unwrap();
        assert!(read(&f).unwrap_err().to_string().contains("web page"));
    }
}
