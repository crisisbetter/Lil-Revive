//! Reads the target of a Windows shortcut without going through the shell.
use crate::util::decode_text;
use std::path::PathBuf;

fn u32_at(b: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize)
}
fn cstr(b: &[u8], o: usize) -> Option<String> {
    let s = b.get(o..)?;
    Some(String::from_utf8_lossy(&s[..s.iter().position(|c| *c == 0)?]).into_owned())
}

/// Local target path from the shortcut's LinkInfo block ([MS-SHLLINK] 2.3).
pub fn target(b: &[u8]) -> Option<PathBuf> {
    if u32_at(b, 0)? != 0x4C {
        return None;
    }
    let flags = u32_at(b, 0x14)?;
    let mut o = 0x4C;
    if flags & 1 != 0 {
        o += 2 + u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize;
    }
    if flags & 2 == 0 {
        return None;
    }
    let header = u32_at(b, o + 4)?;
    if u32_at(b, o + 8)? & 1 == 0 {
        return None; // network target
    }
    if header >= 0x24 {
        let u = o + u32_at(b, o + 0x1C)?;
        let raw = b.get(u..)?;
        let end = raw.chunks_exact(2).position(|c| c == [0, 0])? * 2;
        let mut w = vec![0xFF, 0xFE];
        w.extend_from_slice(&raw[..end]);
        return Some(decode_text(&w).into());
    }
    Some((cstr(b, o + u32_at(b, o + 0x10)?)? + &cstr(b, o + u32_at(b, o + 0x18)?)?).into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_ansi_target_and_rejects_garbage() {
        let mut b = vec![0u8; 0x4C];
        b[0] = 0x4C;
        b[0x14] = 2;
        let mut li = vec![0u8; 0x1C];
        li[4] = 0x1C;
        li[8] = 1;
        li[0x10] = 0x1C;
        let p = b"D:\\Games\\X\\x.exe\0\0";
        li[0x18] = 0x1C + p.len() as u8 - 1;
        li.extend_from_slice(p);
        b.extend(li);
        assert_eq!(super::target(&b).unwrap().to_str().unwrap(), "D:\\Games\\X\\x.exe");
        assert!(super::target(b"nope").is_none());
        assert!(super::target(&b[..0x60]).is_none());
    }
}
