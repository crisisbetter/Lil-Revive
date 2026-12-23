//! Sims3Pack installers: XML manifest followed by the packed files.
use anyhow::{bail, Context, Result};
use std::{fs::File, io::Read, path::Path};

#[derive(Debug)]
pub struct Pack {
    pub title: Option<String>,
    pub files: Vec<String>,
}

pub fn read(p: &Path) -> Result<Pack> {
    let mut f = File::open(p)?;
    let len = f.metadata()?.len();
    let mut h = [0u8; 17];
    f.read_exact(&mut h).context("the file is too short to be a Sims3Pack")?;
    if &h[..11] != b"\x07\0\0\0TS3Pack" {
        bail!("the Sims3Pack header is damaged");
    }
    let xml_len = u32::from_le_bytes(h[13..17].try_into()?) as u64;
    if xml_len > 16 << 20 || 17 + xml_len > len {
        bail!("the Sims3Pack is cut off");
    }
    let mut x = vec![0u8; xml_len as usize];
    f.read_exact(&mut x)?;
    let t = crate::util::decode_text(&x);
    let d = roxmltree::Document::parse(t.trim_start_matches('\u{feff}')).context("the Sims3Pack manifest is not valid XML")?;
    let child = |n: roxmltree::Node, k: &str| n.children().find(|c| c.has_tag_name(k)).and_then(|c| c.text()).map(|s| s.trim().to_string());
    let mut files = vec![];
    for pf in d.descendants().filter(|n| n.has_tag_name("PackagedFile")) {
        let num = |k| child(pf, k).and_then(|s| s.parse::<u64>().ok());
        if let (Some(o), Some(l)) = (num("Offset"), num("Length")) {
            if (17 + xml_len).saturating_add(o).saturating_add(l) > len {
                bail!("the Sims3Pack is cut off: {} is incomplete", child(pf, "Name").unwrap_or_default());
            }
        }
        files.extend(child(pf, "Name"));
    }
    Ok(Pack { title: child(d.root_element(), "DisplayName"), files })
}
