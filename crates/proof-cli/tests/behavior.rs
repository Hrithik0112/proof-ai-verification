use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};

const CHECKS: &str = include_str!("../../../fixtures/todo/checks.json");

fn proof(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proof"))
        .current_dir(root)
        .arg("--store")
        .arg(root.join("store"))
        .args(args)
        .output()
        .unwrap()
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

fn plan(repo: &Path) -> Value {
    let criteria: Vec<_> = [
        ("tests", "Existing tests pass"), ("persist", "A todo stays visible after reload"),
        ("crud", "Users can create, view, edit and delete a todo"),
        ("auth", "Unauthenticated requests receive a JSON denial"), ("redirect", "The redirect endpoint returns 302"),
    ].into_iter().map(|(id, line)| json!({"id":id,"statement":line,"source_text":line,"required":true,"ambiguity":null})).collect();
    let checks: Value = serde_json::from_str(CHECKS).unwrap();
    json!({"schema_version":1,"mode":"retrospective","repository":repo,
        "context":{"frameworks":[],"package_manager":"npm","npm_scripts":["start","test"]},
        "requirements":{"criteria":criteria},"checks":checks,"unverified":[],
        "server":{"script":"start","port":4173,"ready_path":"/health"}})
}

#[test]
fn targeted_checks_cannot_escape_approved_port_or_submit_unbounded_assertions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let plan = plan(&root.canonicalize().unwrap());
    for (index, field, value, reason) in [
        (3, "port", json!(22), "approved server port"),
        (3, "method", json!("head"), "bounded loopback"),
        (
            3,
            "json_assertions",
            json!([{"pointer":"/bad~3","equals":false}]),
            "bounded loopback",
        ),
    ] {
        let mut altered = plan.clone();
        altered["checks"][index]["action"][field] = value;
        fs::write(root.join("plan.json"), altered.to_string()).unwrap();
        let output = proof(root, &["approve", "--plan", "plan.json"]);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
    }
}

#[test]
#[ignore = "requires Docker, the pinned Node image and the Proof Playwright sidecar"]
fn browser_catches_reload_bug_while_existing_tests_pass() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let repo = root.join("project");
    fs::create_dir(&repo).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/todo");
    for file in [
        "package.json",
        "index.html",
        "server.cjs",
        "behavior.json",
        "existing.test.cjs",
    ] {
        fs::copy(fixtures.join(file), repo.join(file)).unwrap();
    }
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "working fixture"]);
    let plan = plan(&repo.canonicalize().unwrap());
    fs::write(
        root.join("requirements.json"),
        plan["requirements"].to_string(),
    )
    .unwrap();
    fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    report(
        proof(root, &["approve", "--requirements", "requirements.json"]),
        0,
    );
    report(proof(root, &["approve", "--plan", "plan.json"]), 0);

    let correct = report(proof(root, &["run", "--approved-plan", "plan.json"]), 0);
    assert_eq!(correct["checks"][3]["verdict"], "passed");
    assert_eq!(correct["checks"][4]["verdict"], "passed");
    let id = correct["run_id"].as_i64().unwrap().to_string();
    let saved = report(proof(root, &["report", &id]), 0);
    let image_id = saved["environment"]["tools"]["browser_image_id"]
        .as_str()
        .unwrap();
    assert!(image_id.starts_with("sha256:"));
    assert_eq!(saved["environment"]["tools"]["verifier_image"], image_id);
    let evidence = saved["evidence"].as_array().unwrap();
    for (kind, signature) in [
        ("screenshot", b"\x89PNG".as_slice()),
        ("trace", b"PK\x03\x04".as_slice()),
    ] {
        let artifact = evidence.iter().find(|entry| entry["kind"] == kind).unwrap();
        assert_eq!(artifact["verified"], true);
        assert!(
            fs::read(root.join("store").join(artifact["path"].as_str().unwrap()))
                .unwrap()
                .starts_with(signature)
        );
    }
    let trace = evidence
        .iter()
        .find(|entry| entry["kind"] == "trace")
        .unwrap();
    let trace_path = root.join("store").join(trace["path"].as_str().unwrap());
    let original_trace = fs::read(&trace_path).unwrap();
    fs::write(&trace_path, b"PK\x03\x04altered trace").unwrap();
    let damaged = report(proof(root, &["report", &id]), 2);
    assert_eq!(damaged["recorded_verdict"], "passed");
    assert_eq!(damaged["verdict"], "inconclusive");
    assert_eq!(damaged["evidence_intact"], false);
    let check = damaged["result"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["check_id"] == trace["check_id"])
        .unwrap();
    assert_eq!(check["verdict"], "inconclusive");
    assert_eq!(check["reason"]["code"], "evidence_integrity");
    let persist = damaged["result"]["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|criterion| {
            criterion["check_ids"]
                .as_array()
                .unwrap()
                .contains(&trace["check_id"])
        })
        .unwrap();
    assert_eq!(persist["verdict"], "inconclusive");
    assert_eq!(damaged["result"]["checks"][0]["verdict"], "passed");
    fs::write(&trace_path, original_trace).unwrap();
    let repeated = report(proof(root, &["rerun", &id]), 0);
    assert_eq!(repeated["browser_image_id"], image_id);

    fs::write(
        repo.join("behavior.json"),
        "{\"persist\":false,\"privateStatus\":200,\"reportClaim\":true}\n",
    )
    .unwrap();
    git(&repo, &["add", "behavior.json"]);
    git(&repo, &["commit", "--quiet", "-m", "lose todos on reload"]);
    let gate = report(
        proof(root, &["run", "--approved-plan", "plan.json", "--report"]),
        1,
    );
    assert_eq!(gate["schema_version"], 1);
    assert_eq!(gate["verdict"], "failed");
    assert_eq!(gate["exit_code"], 1);
    assert_eq!(gate["evidence_intact"], true);
    let broken = &gate["result"];
    assert_eq!(broken["checks"][0]["verdict"], "passed");
    assert_eq!(broken["checks"][1]["verdict"], "failed");
    assert_eq!(broken["checks"][1]["reason"]["code"], "assertion_failed");
    let observations = broken["checks"][1]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "observations")
        .unwrap();
    assert_eq!(observations["observations"][0]["matched"], true);
    assert_eq!(observations["observations"][1]["actual"]["visible"], false);
    assert_eq!(broken["checks"][2]["verdict"], "passed");
    let http = &broken["checks"][3];
    assert_eq!(http["verdict"], "failed");
    let http_evidence = http["evidence"].as_array().unwrap();
    let observed = http_evidence
        .iter()
        .find(|item| item["type"] == "observations")
        .unwrap();
    assert_eq!(observed["observations"][0]["actual"], 200);
    assert!(http_evidence.iter().any(|item| {
        item["type"] == "stdout"
            && item["text"]
                .as_str()
                .is_some_and(|value| value.contains("\"outcome\":\"passed\""))
    }));
    assert_ne!(broken["source_sha256"], correct["source_sha256"]);
    let id = gate["run_id"].as_i64().unwrap().to_string();
    let feedback = report(proof(root, &["feedback", &id]), 0);
    let checks = feedback["required_checks_needing_attention"]
        .as_array()
        .unwrap();
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0]["reason"]["code"], "assertion_failed");
}

fn git(root: &Path, args: &[&str]) {
    let result = Command::new("git")
        .current_dir(root)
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
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
