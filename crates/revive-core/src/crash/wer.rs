//! Windows Error Reporting: `Report.wer` files.
use crate::{model::*, platform::HostEnv, util::*};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

pub fn reports(env: &HostEnv, names: &[String], from: DateTime<Utc>) -> Vec<CrashRecord> {
    let mut out = vec![];
    for base in [env.program_data.join("Microsoft/Windows/WER"), env.local.join("Microsoft/Windows/WER")] {
        for q in ["ReportArchive", "ReportQueue"] {
            for d in std::fs::read_dir(base.join(q)).into_iter().flatten().flatten() {
                let n = d.file_name().to_string_lossy().to_lowercase();
                // Folder names carry the program name, so unrelated reports stay unopened.
                if !names.iter().any(|x| n.contains(x.as_str())) {
                    continue;
                }
                let f = d.path().join("Report.wer");
                if mtime(&f).is_some_and(|t| t >= from) {
                    out.extend(std::fs::read(&f).ok().and_then(|b| parse(&decode_text(&b))).map(|mut r| {
                        r.file = Some(f);
                        r
                    }));
                }
            }
        }
    }
    out
}

pub fn parse(t: &str) -> Option<CrashRecord> {
    let kv: HashMap<&str, &str> = t.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())).collect();
    let event = *kv.get("EventType")?;
    // Signature entries are Sig[n].Name=... / Sig[n].Value=...; names are localised, order is not.
    let sig = |i: usize| kv.get(format!("Sig[{i}].Value").as_str()).copied();
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let time = kv.get("EventTime").and_then(|s| s.parse::<i64>().ok()).and_then(|t| DateTime::from_timestamp(t / 10_000_000 - 11_644_473_600, 0));
    let signature = match event {
        // APPCRASH: app, version, stamp, module, version, stamp, code, offset. BEX swaps the last two.
        "APPCRASH" => CrashSignature { exception: sig(6).and_then(hex).map(|c| super::exception_label(c as u32)), module: sig(3).map(Into::into), offset: sig(7).and_then(hex) },
        "BEX" | "BEX64" => CrashSignature { exception: sig(7).and_then(hex).map(|c| super::exception_label(c as u32)), module: sig(3).map(Into::into), offset: sig(6).and_then(hex) },
        "AppHangB1" | "AppHangXProcB1" => CrashSignature { exception: Some("APPLICATION_HANG".into()), ..Default::default() },
        e => CrashSignature { exception: Some(e.into()), module: sig(3).map(Into::into), offset: None },
    };
    Some(CrashRecord { time, source: "Windows Error Reporting".into(), signature, file: None, stack_modules: vec![], detail: None })
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_appcrash() {
        let r = super::parse("Version=1\r\nEventType=APPCRASH\r\nEventTime=133500000000000000\r\nSig[0].Value=TS3W.exe\r\nSig[3].Name=Fault Module Name\r\nSig[3].Value=TS3W.exe\r\nSig[6].Value=c0000005\r\nSig[7].Value=0074ce95\r\n").unwrap();
        assert_eq!(r.signature.describe(), "ACCESS_VIOLATION in TS3W.exe at +0x74ce95");
        assert_eq!(r.time.unwrap().format("%Y").to_string(), "2024");
    }
}
