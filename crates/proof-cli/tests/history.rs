use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use tempfile::TempDir;

fn proof(store: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proof"));
    command.arg("--store").arg(store);
    command
}

fn checked(output: Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn plan(temp: &TempDir, id: &str) -> PathBuf {
    let path = temp.path().join("fixture.json");
    let plan = json!({"checks": [{"id": id, "required": true, "timeout_seconds": 5,
        "action": {"type": "process", "executable": "/bin/sh", "args": ["fixtures/passing/check.sh"]}}]});
    fs::write(&path, plan.to_string()).unwrap();
    path
}

fn run_id(report: &Value) -> String {
    report["run_id"].as_i64().unwrap().to_string()
}

fn report(store: &Path, id: &str, code: i32) -> Value {
    checked(
        proof(store)
            .args(["report", id, "--format", "json"])
            .output()
            .unwrap(),
        code,
    )
}

#[test]
fn history_survives_restart_checks_artifacts_and_replays_exact_plan() {
    let temp = TempDir::new().unwrap();
    let store = temp.path().join("store");
    let plan = plan(&temp, "works");
    let first = checked(
        proof(&store)
            .args(["run", "--plan"])
            .arg(&plan)
            .output()
            .unwrap(),
        0,
    );
    let id = run_id(&first);
    fs::remove_file(plan).unwrap();
    let original = report(&store, &id, 0);
    assert_eq!(original["evidence_intact"], true);
    assert_eq!(original["replayable"], true);
    assert_eq!(original["events"][0]["type"], "run_started");
    assert_eq!(original["events"][2]["type"], "run_finished");
    assert_eq!(original["plan_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(original["environment"]["host_os"], std::env::consts::OS);

    let repeated = checked(proof(&store).args(["rerun", &id]).output().unwrap(), 0);
    let history = checked(proof(&store).arg("history").output().unwrap(), 0);
    assert_eq!(history[0]["run_id"], repeated["run_id"]);
    assert_eq!(history[0]["rerun_of"], first["run_id"]);
    assert_eq!(history[0]["plan_sha256"], history[1]["plan_sha256"]);
    assert_eq!(history[0]["source_sha256"], history[1]["source_sha256"]);

    let stdout = original["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|evidence| evidence["kind"] == "stdout")
        .unwrap();
    let path = store.join(stdout["path"].as_str().unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "fixture passed\n");
    fs::write(&path, "fixture edited\n").unwrap();
    let damaged = report(&store, &id, 2);
    assert_eq!(damaged["result"]["verdict"], "inconclusive");
    assert_eq!(damaged["evidence_intact"], false);
    assert_eq!(damaged["verdict"], "inconclusive");
    assert_eq!(damaged["recorded_verdict"], "passed");
    assert_eq!(damaged["result"]["checks"][0]["verdict"], "inconclusive");
    assert_eq!(damaged["result"]["checks"][0]["recorded_verdict"], "passed");
    let history = checked(proof(&store).arg("history").output().unwrap(), 0);
    assert_eq!(history[1]["verdict"], "inconclusive");
    assert_eq!(history[1]["evidence_intact"], false);
    assert_eq!(history[1]["recorded_verdict"], "passed");

    fs::remove_file(&path).unwrap();
    let outside = temp.path().join("same-content");
    fs::write(&outside, "fixture passed\n").unwrap();
    std::os::unix::fs::symlink(outside, path).unwrap();
    assert_eq!(report(&store, &id, 2)["evidence_intact"], false);
}

#[test]
fn known_secrets_are_redacted_from_logs_and_plan_storage() {
    let temp = TempDir::new().unwrap();
    let store = temp.path().join("store");
    let path = plan(&temp, "works");
    let output = checked(
        proof(&store)
            .env("PROOF_FIXTURE_TOKEN", "fixture passed")
            .args(["run", "--plan"])
            .arg(&path)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(output["checks"][0]["evidence"][0]["text"], "[REDACTED]\n");
    let before = report(&store, &run_id(&output), 0);
    let stdout = before["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|evidence| evidence["kind"] == "stdout")
        .unwrap();
    assert_eq!(
        fs::read_to_string(store.join(stdout["path"].as_str().unwrap())).unwrap(),
        "[REDACTED]\n"
    );

    let secret = "unique-fixture-value-for-redaction";
    let path = plan(&temp, secret);
    let output = checked(
        proof(&store)
            .env("PROOF_FIXTURE_CUSTOM", secret)
            .args(["--redact-env", "PROOF_FIXTURE_CUSTOM", "run", "--plan"])
            .arg(path)
            .output()
            .unwrap(),
        2,
    );
    assert_eq!(output["verdict"], "inconclusive");
    let id = run_id(&output);
    let stored = report(&store, &id, 0);
    assert_eq!(stored["replayable"], false);
    assert!(!stored.to_string().contains(secret));
    let bytes = fs::read(store.join("history.sqlite3")).unwrap();
    assert!(
        !bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );
    let rerun = proof(&store).args(["rerun", &id]).output().unwrap();
    assert_eq!(rerun.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&rerun.stderr)
            .contains("its exact plan or source was not retained")
    );
}

#[test]
fn reruns_use_archived_source_after_repository_changes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("repo");
    let store = temp.path().join("store");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("app.js"), "baseline").unwrap();
    git(&root, &["init", "--quiet"]);
    git(&root, &["add", "--all"]);
    git(&root, &["commit", "--quiet", "-m", "archive fixture"]);
    fs::write(root.join("app.js"), "selected worktree version").unwrap();

    let first = checked(
        proof(&store)
            .current_dir(&root)
            .args(["sandbox", "run", "--include", "app.js", "--socket"])
            .arg(temp.path().join("absent.sock"))
            .args(["--", "node", "app.js"])
            .output()
            .unwrap(),
        2,
    );
    assert_eq!(first["reason"]["code"], "docker_unavailable");
    let id = run_id(&first);
    let stored = report(&store, &id, 0);
    assert_eq!(stored["source_sha256"], first["source_sha256"]);
    assert_eq!(stored["replayable"], true);
    let manifest = stored["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|evidence| evidence["kind"] == "source_manifest")
        .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(store.join(manifest["path"].as_str().unwrap())).unwrap())
            .unwrap();
    let archived_file = store
        .join("artifacts")
        .join(manifest["files"][0]["sha256"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(&archived_file).unwrap(),
        "selected worktree version"
    );

    fs::remove_dir_all(&root).unwrap();
    let repeated = checked(proof(&store).args(["rerun", &id]).output().unwrap(), 2);
    assert_eq!(repeated["reason"]["code"], "docker_unavailable");
    assert_eq!(repeated["source_sha256"], first["source_sha256"]);
    assert_eq!(
        report(&store, &run_id(&repeated), 0)["rerun_of"],
        first["run_id"]
    );

    fs::write(archived_file, "altered archived source").unwrap();
    assert_eq!(report(&store, &id, 2)["evidence_intact"], false);
    let damaged = proof(&store).args(["rerun", &id]).output().unwrap();
    assert_eq!(damaged.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&damaged.stderr).contains("failed integrity verification"));
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args([
            "-c",
            "user.name=Proof",
            "-c",
            "user.email=proof@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
