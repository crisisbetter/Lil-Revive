//! Security and permissions: where REVIVE may read and write, what may leave the
//! computer, and what the owner has agreed to.
pub mod policy;
pub mod redact;

use crate::ctx::{Ctx, QuestionKind};

pub const AI_KEY_NAME: &str = "REVIVE/anthropic-api-key";

pub fn is_scan_allowed(db: &crate::db::Db) -> bool {
    db.setting("consent.scan").as_deref() == Some("yes")
}

/// Asks for scan consent once per computer and remembers a yes.
pub fn ensure_scan_consent(ctx: &Ctx) -> bool {
    if is_scan_allowed(&ctx.db) {
        return true;
    }
    let ok = ctx.approve(
        QuestionKind::Consent,
        "May REVIVE scan this computer for games?",
        Some(
            "It reads launcher records, game folders, game logs, crash reports and hardware details. \
             It skips browser data, credentials, mail and unrelated documents. Troubleshooting does not change \
             your game files, and nothing is sent anywhere."
                .into(),
        ),
        "Allow scanning",
        "Not now",
    );
    if ok {
        let _ = ctx.db.set_setting("consent.scan", "yes");
    }
    ok
}
