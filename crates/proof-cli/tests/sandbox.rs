use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use tempfile::TempDir;

fn proof(store: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proof"));
    command
        .arg("--store")
        .arg(store.join("proof-store"))
        .arg("sandbox");
    command
}

fn report(output: Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn missing_local_docker_socket_is_blocked() {
    let temp = TempDir::new().unwrap();
    let output = proof(temp.path())
        .current_dir(temp.path())
        .args(["run", "--socket"])
        .arg(temp.path().join("missing.sock"))
        .args(["--", "/bin/sh", "-c", "touch escaped-sandbox"])
        .output()
        .unwrap();
    let result = report(output, 2);
    assert_eq!(result["verdict"], "blocked");
    assert_eq!(result["reason"]["code"], "docker_unavailable");
    assert!(!temp.path().join("escaped-sandbox").exists());
}

#[test]
fn sandbox_rejects_nonlocal_readiness_paths() {
    let temp = TempDir::new().unwrap();
    let result = report(
        proof(temp.path())
            .args([
                "serve",
                "--port",
                "4173",
                "--ready-path",
                "//example.test",
                "--",
                "node",
                "server.cjs",
            ])
            .output()
            .unwrap(),
        2,
    );
    assert_eq!(result["reason"]["code"], "invalid_request");
}

#[test]
#[ignore = "requires a local Linux Docker daemon and the pinned Proof image"]
fn docker_isolates_the_build_and_cleans_up_after_every_outcome() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sandbox");
    for file in [
        "build.cjs",
        "package.json",
        "package-lock.json",
        "server.cjs",
    ] {
        fs::copy(fixture.join(file), root.join(file)).unwrap();
    }
    fs::write(root.join(".env"), "TEST_SECRET=fixture-only\n").unwrap();
    let host_file = temp.path().join("host-only.txt");
    fs::write(&host_file, "host-only").unwrap();
    git(&root, &["init", "--quiet"]);
    git(&root, &["add", "--all"]);
    git(&root, &["commit", "--quiet", "-m", "fixture"]);

    let initial = containers(false);
    let output = proof(temp.path())
        .current_dir(&root)
        .env("PROOF_HOST_SECRET", "fixture-value")
        .args(["run", "--fetch-deps", "--", "npm", "run", "build", "--"])
        .arg(&host_file)
        .output()
        .unwrap();
    let result = report(output, 0);
    assert_eq!(result["verdict"], "passed");
    assert!(
        result["stdout"]["text"]
            .as_str()
            .unwrap()
            .contains("fixture build passed")
    );
    assert_eq!(result["source_sha256"].as_str().unwrap().len(), 64);
    assert!(!root.join("dist").exists());
    assert_eq!(fs::read_to_string(&host_file).unwrap(), "host-only");
    assert_eq!(containers(false), initial);

    let output = proof(temp.path())
        .current_dir(&root)
        .args([
            "serve",
            "--port",
            "4173",
            "--ready-path",
            "/health",
            "--",
            "node",
            "server.cjs",
        ])
        .output()
        .unwrap();
    let result = report(output, 0);
    assert_eq!(result["ready"], true);
    assert_eq!(containers(false), initial);

    let output = proof(temp.path())
        .current_dir(&root)
        .args([
            "run",
            "--",
            "node",
            "-e",
            "process.stdout.write('X'.repeat(100000)); process.exitCode = 9",
        ])
        .output()
        .unwrap();
    let result = report(output, 1);
    assert_eq!(result["container_exit_code"], 9);
    assert_eq!(result["stdout"]["truncated"], true);
    assert_eq!(result["stdout"]["text"].as_str().unwrap().len(), 65536);
    assert_eq!(containers(false), initial);

    let output = proof(temp.path())
        .current_dir(&root)
        .args([
            "serve",
            "--timeout-seconds",
            "8",
            "--port",
            "4173",
            "--ready-path",
            "/missing",
            "--",
            "node",
            "server.cjs",
        ])
        .output()
        .unwrap();
    let result = report(output, 2);
    assert_eq!(result["reason"]["code"], "timed_out");
    assert_eq!(result["ready"], false);
    assert_eq!(containers(false), initial);

    for signal in ["-INT", "-TERM"] {
        assert_cancellation(temp.path(), &root, signal);
        assert_eq!(containers(false), initial);
    }
}

fn assert_cancellation(store: &Path, root: &Path, signal: &str) {
    let running = containers(true);
    let child = proof(store)
        .current_dir(root)
        .args([
            "run",
            "--timeout-seconds",
            "30",
            "--",
            "node",
            "-e",
            "setInterval(() => {}, 1000)",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while containers(true) == running && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    if containers(true) == running {
        let output = child.wait_with_output().unwrap();
        panic!(
            "application never started: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert!(
        Command::new("/bin/kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let result = report(child.wait_with_output().unwrap(), 130);
    assert_eq!(result["reason"]["code"], "cancelled");
    let run_id = result["run_id"].as_i64().unwrap().to_string();
    let stored = report(
        Command::new(env!("CARGO_BIN_EXE_proof"))
            .arg("--store")
            .arg(store.join("proof-store"))
            .args(["report", &run_id])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(stored["status"], "finished");
    assert_eq!(stored["exit_code"], 130);
}

fn git(root: &Path, arguments: &[&str]) {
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
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn containers(running: bool) -> BTreeSet<String> {
    let mut command = Command::new("docker");
    command.args([
        "container",
        "ls",
        "--quiet",
        "--filter",
        "label=io.proof.sandbox.run",
    ]);
    if !running {
        command.arg("--all");
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}
