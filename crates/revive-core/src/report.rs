//! Plain-language report of a case, in Markdown.
use crate::model::*;
use std::fmt::Write;

pub fn markdown(c: &Case, changes: &[(String, String)]) -> String {
    let mut s = String::new();
    let w = &mut s;
    let outcome = match c.outcome {
        Some(Outcome::Resolved) => "Resolved",
        Some(Outcome::ImprovedUnverified) => "Defects repaired; the original failure could not be re-tested",
        Some(Outcome::NothingWrongFound) => "No failure found",
        Some(Outcome::NeedsOwner) => "Waiting for you",
        Some(Outcome::Unresolved) => "Not resolved",
        Some(Outcome::Cancelled) => "Cancelled",
        None => "Diagnosis only",
    };
    let _ = writeln!(w, "# REVIVE report: {}\n\n- Result: **{outcome}**\n- Verification: {}\n- Install folder: {}\n- Case: {} ({})\n", c.game.name, c.level.describe(), c.game.install_dir.display(), c.id, c.created.format("%Y-%m-%d %H:%M UTC"));
    if !c.symptoms.is_empty() {
        let _ = writeln!(w, "## Symptoms\n");
        c.symptoms.iter().for_each(|x| { let _ = writeln!(w, "- {}", x.text); });
    }
    if !c.blockers.is_empty() {
        let _ = writeln!(w, "\n## What is still open\n");
        c.blockers.iter().for_each(|x| { let _ = writeln!(w, "- {x}"); });
    }
    if !changes.is_empty() {
        let _ = writeln!(w, "\n## Changes in effect\n\nAll of them can be undone from the menu under Repair history.\n");
        changes.iter().take(200).for_each(|(d, r)| { let _ = writeln!(w, "- {d} ({r})"); });
    }
    if !c.attempts.is_empty() {
        let _ = writeln!(w, "\n## Repair attempts\n");
        for a in &c.attempts {
            let _ = writeln!(w, "- {} {}: {}{}", if a.success { "Worked:" } else { "Did not work:" }, a.description, a.outcome, if a.rolled_back { " (rolled back)" } else { "" });
        }
    }
    if !c.tests.is_empty() {
        let _ = writeln!(w, "\n## Tests\n");
        c.tests.iter().for_each(|t| { let _ = writeln!(w, "- {}: the game {} ({})", t.label, t.describe(), t.level.describe()); });
    }
    let _ = writeln!(w, "\n## Suspected causes\n");
    for h in &c.hypotheses {
        let _ = writeln!(w, "- **{}** ({}, {:.0}%): {} Evidence: {}", h.title, status(h.status), h.confidence * 100.0, h.explanation, if h.supports.is_empty() { "none directly".into() } else { h.supports.join(", ") });
    }
    let _ = writeln!(w, "\n## Evidence\n");
    for e in &c.evidence {
        let _ = writeln!(w, "- {} [{}] {}{}", e.id, e.source, e.summary, if e.observed { "" } else { " (inferred)" });
        if let Some(d) = &e.detail {
            d.lines().take(15).for_each(|l| { let _ = writeln!(w, "    {l}"); });
        }
    }
    if !c.log.is_empty() {
        let _ = writeln!(w, "\n## What happened\n");
        c.log.iter().for_each(|l| { let _ = writeln!(w, "- {l}"); });
    }
    s
}

pub fn status(s: HypothesisStatus) -> &'static str {
    match s {
        HypothesisStatus::Suspected => "suspected",
        HypothesisStatus::Supported => "supported by direct evidence",
        HypothesisStatus::Confirmed => "confirmed by testing",
        HypothesisStatus::Refuted => "ruled out by testing",
    }
}
