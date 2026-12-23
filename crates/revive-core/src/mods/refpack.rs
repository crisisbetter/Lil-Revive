//! RefPack (QFS) decompression, used by EA package files.
use anyhow::{bail, Context, Result};

pub fn decompress(src: &[u8], max: usize) -> Result<Vec<u8>> {
    let get = |i: usize| src.get(i).copied().context("compressed data ends early");
    if get(1)? != 0xFB {
        bail!("not RefPack data");
    }
    let wide = if get(0)? & 0x80 != 0 { 4 } else { 3 };
    let mut size = 0usize;
    for i in 0..wide {
        size = size << 8 | get(2 + i)? as usize;
    }
    if size > max {
        bail!("resource claims an implausible size ({size} bytes)");
    }
    let mut i = 2 + wide;
    let mut out: Vec<u8> = Vec::with_capacity(size);
    loop {
        let b0 = get(i)? as usize;
        let (plain, copy, offset) = if b0 < 0x80 {
            let b1 = get(i + 1)? as usize;
            i += 2;
            (b0 & 3, ((b0 & 0x1C) >> 2) + 3, ((b0 & 0x60) << 3) + b1 + 1)
        } else if b0 < 0xC0 {
            let (b1, b2) = (get(i + 1)? as usize, get(i + 2)? as usize);
            i += 3;
            (b1 >> 6, (b0 & 0x3F) + 4, ((b1 & 0x3F) << 8) + b2 + 1)
        } else if b0 < 0xE0 {
            let (b1, b2, b3) = (get(i + 1)? as usize, get(i + 2)? as usize, get(i + 3)? as usize);
            i += 4;
            (b0 & 3, ((b0 & 0x0C) << 6) + b3 + 5, ((b0 & 0x10) << 12) + (b1 << 8) + b2 + 1)
        } else if b0 < 0xFC {
            i += 1;
            (((b0 & 0x1F) << 2) + 4, 0, 0)
        } else {
            i += 1;
            (b0 & 3, 0, 0)
        };
        out.extend_from_slice(src.get(i..i + plain).context("compressed data ends early")?);
        i += plain;
        if copy > 0 {
            if offset > out.len() {
                bail!("compressed data refers to bytes before its start");
            }
            for _ in 0..copy {
                out.push(out[out.len() - offset]);
            }
        }
        if out.len() > size {
            bail!("compressed data is longer than declared");
        }
        if b0 >= 0xFC {
            break;
        }
    }
    if out.len() != size {
        bail!("compressed data is shorter than declared");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn literal_and_back_reference() {
        // "abcd" literal (0xE0), then 1 byte back x 4 via the short form, then stop.
        let s = [0x10, 0xFB, 0, 0, 8, 0xE0, b'a', b'b', b'c', b'd', 0x04, 0x00, 0xFC];
        assert_eq!(super::decompress(&s, 100).unwrap(), b"abcddddd");
        assert!(super::decompress(&s[..9], 100).is_err());
        assert!(super::decompress(&s, 4).is_err());
        assert!(super::decompress(&[0x10, 0xFB, 0, 0, 3, 0x00, 0x05, 0xFC], 9).is_err());
    }
}
