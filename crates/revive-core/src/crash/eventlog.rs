//! Application crashes and hangs from the Windows event log.
use crate::{model::*, platform::os};
use anyhow::Result;
use chrono::{DateTime, Utc};

pub fn crashes(names: &[String], from: DateTime<Utc>) -> Result<Vec<CrashRecord>> {
    let q = format!(
        "*[System[(EventID=1000 or EventID=1002 or EventID=1026) and TimeCreated[@SystemTime>='{}']]]",
        from.format("%Y-%m-%dT%H:%M:%S.000Z")
    );
    Ok(os::event_log("Application", &q, 500)?.iter().filter_map(|e| parse(&e.xml)).filter(|(n, _)| names.contains(&n.to_lowercase())).map(|(_, r)| r).collect())
}

/// Parses one event into (program name, record).
pub fn parse(xml: &str) -> Option<(String, CrashRecord)> {
    let d = roxmltree::Document::parse(xml).ok()?;
    let find = |n: &str| d.descendants().find(|x| x.tag_name().name() == n);
    let provider = find("Provider")?.attribute("Name")?;
    let time = find("TimeCreated")?.attribute("SystemTime")?.parse::<DateTime<Utc>>().ok();
    let data: Vec<(Option<&str>, &str)> =
        d.descendants().filter(|x| x.tag_name().name() == "Data").map(|x| (x.attribute("Name"), x.text().unwrap_or(""))).collect();
    // Windows 11 names the fields; older versions only give them an order.
    let f = |name: &str, i: usize| data.iter().find(|(n, _)| *n == Some(name)).or_else(|| data.get(i)).map(|x| x.1.trim());
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    match provider {
        "Application Error" => Some((
            f("AppName", 0)?.into(),
            CrashRecord {
                time,
                source: "Windows event log".into(),
                signature: CrashSignature {
                    exception: f("ExceptionCode", 6).and_then(hex).map(|c| super::exception_label(c as u32)),
                    module: f("ModuleName", 3).filter(|m| !m.is_empty() && *m != "unknown").map(Into::into),
                    offset: f("FaultingOffset", 7).and_then(hex),
                },
                file: None,
                stack_modules: vec![],
                detail: None,
            },
        )),
        "Application Hang" => Some((
            f("AppName", 0)?.into(),
            CrashRecord {
                time,
                source: "Windows event log".into(),
                signature: CrashSignature { exception: Some("APPLICATION_HANG".into()), ..Default::default() },
                file: None,
                stack_modules: vec![],
                detail: Some("Windows recorded that the program stopped responding".into()),
            },
        )),
        ".NET Runtime" => {
            let t = data.first()?.1;
            let app = t.lines().find_map(|l| l.strip_prefix("Application: "))?.trim();
            let ex = t.lines().find_map(|l| l.strip_prefix("Exception Info: ")).map(|x| x.split(':').next().unwrap_or(x).trim().to_string());
            Some((
                app.into(),
                CrashRecord {
                    time,
                    source: "Windows event log (.NET)".into(),
                    signature: CrashSignature { exception: ex, ..Default::default() },
                    file: None,
                    stack_modules: vec![],
                    detail: Some(t.chars().take(2000).collect()),
                },
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_application_error() {
        let x = r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event"><System><Provider Name="Application Error"/><EventID>1000</EventID><TimeCreated SystemTime="2026-01-02T03:04:05.1234567Z"/></System><EventData><Data>TS3W.exe</Data><Data>0.2.0.209</Data><Data>52d872d8</Data><Data>nvd3dum.dll</Data><Data>31.0</Data><Data>aa</Data><Data>c0000005</Data><Data>0074ce95</Data></EventData></Event>"#;
        let (n, r) = super::parse(x).unwrap();
        assert_eq!(n, "TS3W.exe");
        assert_eq!(r.signature.describe(), "ACCESS_VIOLATION in nvd3dum.dll at +0x74ce95");
        assert!(r.time.is_some());
        assert!(super::parse("<broken").is_none());
    }
}
