fn main() {
    let commands = tauri_build::AppManifest::new().commands(&[
        "pick_project",
        "criteria_from_spec",
        "extraction_preview",
        "extract_requirements",
        "approve_requirements",
        "plan_template",
        "plan_preview",
        "draft_plan",
        "approve_plan",
        "start_run",
        "cancel_run",
        "history",
        "report",
        "screenshot",
        "export_report",
        "export_trace",
        "settings",
        "save_provider_key",
        "prepare_docker",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(commands))
        .expect("generate Proof command permissions");
}
