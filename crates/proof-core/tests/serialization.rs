use proof_core::{CheckAction, CheckResult, Evidence, RunEvent, Verdict, VerificationPlan};
use serde_json::json;

#[test]
fn reads_a_process_check_from_json() {
    let plan = serde_json::from_value::<VerificationPlan>(json!({
        "checks": [{
            "id": "passing-fixture",
            "required": true,
            "timeout_seconds": 1,
            "action": {
                "type": "process",
                "executable": "/bin/sh",
                "args": ["fixtures/passing/check.sh"]
            }
        }]
    }))
    .unwrap();

    let [check] = plan.checks.as_slice() else {
        panic!("expected one check");
    };
    assert_eq!(check.id, "passing-fixture");
    assert!(check.required);
    assert_eq!(check.timeout_seconds, 1);
    assert_eq!(
        check.action,
        CheckAction::Process {
            executable: "/bin/sh".into(),
            args: vec!["fixtures/passing/check.sh".into()],
        }
    );
}

#[test]
fn serializes_a_failed_check_with_evidence() {
    let event = RunEvent::CheckFinished {
        result: CheckResult {
            check_id: "failing-fixture".into(),
            verdict: Verdict::Failed,
            duration_ms: 10,
            reason: None,
            evidence: vec![
                Evidence::Stderr {
                    text: "fixture failed".into(),
                    truncated: false,
                },
                Evidence::ExitStatus { code: Some(1) },
            ],
        },
    };

    assert_eq!(
        serde_json::to_value(event).unwrap(),
        json!({
            "type": "check_finished",
            "result": {
                "check_id": "failing-fixture",
                "verdict": "failed",
                "duration_ms": 10,
                "evidence": [
                    { "type": "stderr", "text": "fixture failed", "truncated": false },
                    { "type": "exit_status", "code": 1 }
                ]
            }
        })
    );
}
