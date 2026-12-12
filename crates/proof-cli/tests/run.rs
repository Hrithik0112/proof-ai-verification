use std::{path::Path, process::Command};

use serde_json::Value;

#[test]
fn run_reports_required_fixture_failure_in_json() {
    let temp = tempfile::tempdir().unwrap();
    let plan = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proof.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_proof"))
        .arg("--store")
        .arg(temp.path().join("store"))
        .args(["run", "--plan"])
        .arg(plan)
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["verdict"], "failed");
    assert_eq!(
        report["checks"][0]["evidence"][0]["text"],
        "fixture passed\n"
    );
    assert_eq!(
        report["checks"][1]["evidence"][1]["text"],
        "fixture failed\n"
    );
    assert_eq!(report["checks"][1]["reason"]["code"], "non_zero_exit");
}
