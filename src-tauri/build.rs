fn main() {
    // Listing the commands makes Tauri refuse any that a window was not granted.
    let commands = &["state", "scan", "troubleshoot", "fix", "cancel", "answer", "set_ai_key", "set_setting", "history", "undo", "report"];
    let app = tauri_build::AppManifest::new().commands(commands);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(app)).expect("tauri build");
}
