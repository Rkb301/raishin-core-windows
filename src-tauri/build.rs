fn main() {
    const COMMANDS: &[&str] = &[
        "get_boot",
        "set_preferences",
        "collect_snapshot",
        "register_project",
        "remove_project",
        "scan_projects",
        "cancel_scan",
        "project_status",
        "set_launch_grant",
        "launch_project",
        "ui_ready",
        "chat_boot",
        "chat_models",
        "chat_create",
        "chat_open",
        "chat_rename",
        "chat_delete",
        "chat_send",
        "chat_cancel",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("Tauri build configuration failed");
}
