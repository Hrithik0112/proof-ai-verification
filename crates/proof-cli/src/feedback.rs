use serde_json::{Value, json};

use crate::{run_history::Persistence, write_json};

pub(crate) async fn export(
    persistence: &Persistence,
    id: i64,
) -> Result<u8, Box<dyn std::error::Error>> {
    let (report, intact) = persistence.open().await?.report(id).await?;
    let result = &report["result"];
    let checks: Vec<_> = items(&result["checks"])
        .filter(|check| check["required"] == true && check["verdict"] != "passed")
        .map(|check| {
            json!({"check_id": check["check_id"], "verdict": check["verdict"],
                "reason": check["reason"]})
        })
        .collect();
    let criteria: Vec<_> = items(&result["criteria"])
        .filter(|criterion| criterion["required"] == true && criterion["verdict"] != "passed")
        .collect();
    let evidence: Vec<_> = items(&report["evidence"])
        .filter(|item| item["required"] == true && item["kind"] != "source_manifest")
        .collect();
    let run_id = id.to_string();
    let replay = (intact && report["replayable"] == true).then(|| vec!["proof", "rerun", &run_id]);
    write_json(&json!({
        "schema_version": 1,
        "run_id": id,
        "status": report["status"],
        "verdict": report["verdict"],
        "exit_code": report["exit_code"],
        "plan_sha256": report["plan_sha256"],
        "source_sha256": report["source_sha256"],
        "runtime_identity": report["runtime_identity"],
        "error": result["error"],
        "sandbox_reason": result["reason"],
        "retention_issue": result["retention_issue"],
        "required_checks_needing_attention": checks,
        "required_criteria_needing_attention": criteria,
        "evidence_intact": intact,
        "evidence": evidence,
        "reproduction": {
            "report_argv": ["proof", "report", &run_id],
            "rerun_argv": replay,
            "instructions": "Use the original Proof store. Exact reruns require the original verifier runtime."
        }
    }))?;
    Ok(if intact { 0 } else { 2 })
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}
