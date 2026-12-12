use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};

fn proof(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proof"))
        .current_dir(root)
        .arg("--store")
        .arg(root.join("store"))
        .args(args)
        .output()
        .unwrap()
}

fn result(output: Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn rejected(output: Output, message: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn reqs() -> Value {
    json!({"criteria":[{"id":"R1", "statement":"A todo survives a page reload", "source_text":"The todo remains visible after reload.", "required":true, "ambiguity":null},
        {"id":"R2", "statement":"The app feels fast", "source_text":"The app must feel fast.", "required":true, "ambiguity":"No latency target"}]})
}

fn draft(requirements: Value) -> Value {
    json!({"schema_version":1,"mode":"pre_implementation","repository":null,"context":null,"requirements":requirements,
        "checks":[{"id":"persistence","criterion_ids":["R1"],"timeout_seconds":10,"action":{"type":"browser","port":4173,"steps":[
            {"type":"navigate","path":"/"},{"type":"reload"},{"type":"assert_visible","selector":"#list","text":"Milk"}]}}],
        "unverified":[{"criterion_id":"R2","reason":"No latency target"}]})
}

#[test]
fn previews_share_only_reviewable_metadata_and_require_consent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("spec.md"),
        "The todo remains visible after reload.\nThe app must feel fast.\n",
    )
    .unwrap();
    let extracted = result(proof(root, &["requirements", "--spec", "spec.md"]), 0);
    assert_eq!(extracted["provider"], "openai");
    assert_eq!(extracted["request"]["store"], false);
    assert_eq!(extracted["request"]["text"]["format"]["strict"], true);
    assert_eq!(extracted["sha256"].as_str().unwrap().len(), 64);
    assert!(!root.join("store").exists());
    rejected(
        proof(
            root,
            &["requirements", "--spec", "spec.md", "--send", "stale"],
        ),
        "differs from the approved sharing preview",
    );

    fs::write(root.join("requirements.json"), reqs().to_string()).unwrap();
    let repo = root.join("project");
    fs::create_dir(&repo).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"build":"echo private-script-body"},"devDependencies":{"vite":"1"}}"#,
    )
    .unwrap();
    fs::write(repo.join("README.md"), "private repository instructions").unwrap();
    let preview = result(
        proof(
            root,
            &[
                "plan",
                "--requirements",
                "requirements.json",
                "--repo",
                "project",
                "--mode",
                "retrospective",
            ],
        ),
        0,
    );
    let input = preview["request"]["input"][1]["content"].as_str().unwrap();
    let document: Value = serde_json::from_str(input).unwrap();
    assert_eq!(document["mode"], "retrospective");
    assert_eq!(document["repository"]["npm_scripts"], json!(["build"]));
    assert!(!input.contains("private-script-body"));
    assert!(!input.contains("private repository instructions"));
    assert!(!input.contains(root.to_str().unwrap()));
    let consent = preview["sha256"].as_str().unwrap();
    rejected(
        proof(
            root,
            &[
                "plan",
                "--requirements",
                "requirements.json",
                "--repo",
                "project",
                "--mode",
                "retrospective",
                "--send",
                consent,
            ],
        ),
        "requirements need approval",
    );
    result(
        proof(root, &["approve", "--requirements", "requirements.json"]),
        0,
    );
    fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"vite test"},"devDependencies":{"vite":"1"}}"#,
    )
    .unwrap();
    rejected(
        proof(
            root,
            &[
                "plan",
                "--requirements",
                "requirements.json",
                "--repo",
                "project",
                "--mode",
                "retrospective",
                "--send",
                consent,
            ],
        ),
        "differs from the approved sharing preview",
    );
}

#[test]
fn exact_plan_approval_and_unverified_coverage_survive_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let requirements = reqs();
    fs::write(root.join("requirements.json"), requirements.to_string()).unwrap();
    let mut plan = draft(requirements);
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    rejected(
        proof(root, &["approve", "--plan", "plan.json"]),
        "requirements need approval",
    );
    result(
        proof(root, &["approve", "--requirements", "requirements.json"]),
        0,
    );
    rejected(
        proof(root, &["run", "--approved-plan", "plan.json"]),
        "plan and dependency-fetch setting need approval",
    );
    let approval = result(proof(root, &["approve", "--plan", "plan.json"]), 0);
    assert_eq!(approval["deferred_checks"], json!(["persistence"]));
    rejected(
        proof(
            root,
            &["run", "--approved-plan", "plan.json", "--fetch-deps"],
        ),
        "plan and dependency-fetch setting need approval",
    );

    fs::write(
        root.join("plan.json"),
        serde_json::to_string_pretty(&plan).unwrap(),
    )
    .unwrap();
    let run = result(proof(root, &["run", "--approved-plan", "plan.json"]), 2);
    assert_eq!(run["approved_plan_sha256"], approval["approved_sha256"]);
    assert_eq!(run["verdict"], "inconclusive");
    assert_eq!(run["criteria"][0]["check_ids"], json!(["persistence"]));
    assert!(
        run["criteria"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("needs approved server settings")
    );
    assert_eq!(run["criteria"][1]["reason"], "No latency target");

    plan["checks"][0]["timeout_seconds"] = json!(12);
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    rejected(
        proof(root, &["run", "--approved-plan", "plan.json"]),
        "plan and dependency-fetch setting need approval",
    );
    let id = run["run_id"].as_i64().unwrap().to_string();
    let replay = result(proof(root, &["rerun", &id]), 2);
    assert_eq!(replay["approved_plan_sha256"], approval["approved_sha256"]);
    let replay_id = replay["run_id"].as_i64().unwrap().to_string();
    let stored = result(proof(root, &["report", &replay_id]), 0);
    assert_eq!(stored["rerun_of"], run["run_id"]);
    assert_eq!(stored["evidence_intact"], true);
}

#[test]
fn approval_rejects_unsafe_actions_unbounded_checks_and_missing_coverage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let requirements = reqs();
    fs::write(root.join("requirements.json"), requirements.to_string()).unwrap();
    result(
        proof(root, &["approve", "--requirements", "requirements.json"]),
        0,
    );
    let normal = draft(requirements);
    for (action, error) in [
        (
            json!({"type":"process","executable":"/bin/sh"}),
            "unknown variant",
        ),
        (
            json!({"type":"http","port":80,"path":"//example.test","method":"get","expected_status":200}),
            "bounded loopback",
        ),
        (
            json!({"type":"http","port":80,"path":"/","host":"example.test","method":"get","expected_status":200}),
            "unknown field",
        ),
        (
            json!({"type":"npm_script","script":"--version"}),
            "detected npm script",
        ),
    ] {
        let mut plan = normal.clone();
        plan["checks"][0]["action"] = action;
        fs::write(root.join("plan.json"), plan.to_string()).unwrap();
        rejected(proof(root, &["approve", "--plan", "plan.json"]), error);
    }
    let mut plan = normal.clone();
    plan["checks"][0]["timeout_seconds"] = json!(0);
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    rejected(
        proof(root, &["approve", "--plan", "plan.json"]),
        "valid timeout",
    );
    let mut plan = normal;
    plan["unverified"] = json!([]);
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    rejected(
        proof(root, &["approve", "--plan", "plan.json"]),
        "every criterion must be checked",
    );
}

#[test]
fn approved_npm_check_requires_the_script_in_committed_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let repo = npm_project(root, json!({"name":"fixture", "version":"1.0.0"}));
    fs::write(
        repo.join("package.json"),
        r#"{"name":"fixture","scripts":{"build":"exit 12"}}"#,
    )
    .unwrap();
    approve_npm_check(root, &repo);
    let run = result(proof(root, &["run", "--approved-plan", "plan.json"]), 2);
    assert_eq!(run["verdict"], "blocked");
    assert_eq!(
        run["criteria"][0]["reason"],
        "The approved npm script is unavailable in the source snapshot"
    );
    assert_eq!(run["source_sha256"].as_str().unwrap().len(), 64);
}

#[test]
#[ignore = "requires a local Linux Docker daemon and the pinned Proof image"]
fn approved_npm_check_uses_the_sandbox_and_records_process_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let repo = npm_project(
        root,
        json!({"name":"fixture", "version":"1.0.0", "scripts":{
            "prebuild":"exit 90", "build":"node -e \"console.log('approved build observed')\""
        }}),
    );
    approve_npm_check(root, &repo);
    let run = result(proof(root, &["run", "--approved-plan", "plan.json"]), 0);
    assert_eq!(run["criteria"][0]["verdict"], "passed");
    assert!(
        run["checks"][0]["evidence"][0]["text"]
            .as_str()
            .unwrap()
            .contains("approved build observed")
    );
    let id = run["run_id"].as_i64().unwrap().to_string();
    let stored = result(proof(root, &["report", &id]), 0);
    assert_eq!(stored["evidence_intact"], true);
}

fn npm_project(root: &Path, package: Value) -> std::path::PathBuf {
    let repo = root.join("project");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("package.json"), package.to_string()).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "--all"],
        &["commit", "--quiet", "-m", "synthetic project"],
    ] {
        let output = Command::new("git")
            .current_dir(&repo)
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
    repo.canonicalize().unwrap()
}

fn approve_npm_check(root: &Path, repo: &Path) {
    let requirements = json!({"criteria":[{"id":"R1","statement":"The committed build script succeeds","source_text":"The build must succeed.","required":true,"ambiguity":null}]});
    fs::write(root.join("requirements.json"), requirements.to_string()).unwrap();
    let plan = json!({"schema_version":1,"mode":"retrospective","repository":repo,
        "context":{"frameworks":[],"package_manager":"npm","npm_scripts":["build"]},"requirements":requirements,
        "checks":[{"id":"build","criterion_ids":["R1"],"timeout_seconds":30,"action":{"type":"npm_script","script":"build"}}],"unverified":[]});
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    result(
        proof(root, &["approve", "--requirements", "requirements.json"]),
        0,
    );
    result(proof(root, &["approve", "--plan", "plan.json"]), 0);
}
