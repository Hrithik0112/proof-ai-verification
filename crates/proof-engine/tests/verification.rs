use std::{future::pending, io, time::Duration};

use proof_core::{Check, CheckAction, CheckReason, Evidence, Verdict, VerificationPlan};
use proof_engine::{PlanError, PreparedPlan, run};

fn check(id: &str, fixture: &str, required: bool, timeout_seconds: u64) -> Check {
    Check {
        id: id.into(),
        required,
        timeout_seconds,
        action: CheckAction::Process {
            executable: "/bin/sh".into(),
            args: vec![format!("fixtures/{fixture}/check.sh")],
        },
    }
}

fn prepare(checks: Vec<Check>) -> PreparedPlan {
    PreparedPlan::try_from(VerificationPlan { checks }).unwrap()
}

#[test]
fn rejects_invalid_plans() {
    let passing = check("passing", "passing", true, 1);
    assert!(matches!(
        PreparedPlan::try_from(VerificationPlan { checks: vec![] }),
        Err(PlanError::NoRequiredChecks)
    ));
    assert!(matches!(
        PreparedPlan::try_from(VerificationPlan {
            checks: vec![check("optional", "passing", false, 1)]
        }),
        Err(PlanError::NoRequiredChecks)
    ));
    assert!(matches!(
        PreparedPlan::try_from(VerificationPlan {
            checks: vec![passing.clone(), passing.clone()]
        }),
        Err(PlanError::DuplicateId(_))
    ));
    for timeout in [0, 301] {
        assert!(matches!(
            PreparedPlan::try_from(VerificationPlan {
                checks: vec![check("bad-timeout", "passing", true, timeout)]
            }),
            Err(PlanError::Timeout(_))
        ));
    }

    let mut unapproved = passing.clone();
    unapproved.id = "unapproved".into();
    unapproved.action = CheckAction::Process {
        executable: "/bin/sh".into(),
        args: vec!["-c".into(), "exit 0".into()],
    };
    assert!(matches!(
        PreparedPlan::try_from(VerificationPlan {
            checks: vec![passing, unapproved]
        }),
        Err(PlanError::Unapproved(_))
    ));
}

#[tokio::test]
async fn optional_failure_does_not_override_required_pass() {
    let plan = prepare(vec![
        check("passing", "passing", true, 5),
        check("optional", "failing", false, 5),
    ]);
    let report = run(&plan, pending()).await;

    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.verdict, Verdict::Passed);
    assert_eq!(report.checks[0].result.check_id, "passing");
    assert_eq!(report.checks[0].result.verdict, Verdict::Passed);
    assert_eq!(report.checks[1].result.check_id, "optional");
    assert_eq!(report.checks[1].result.verdict, Verdict::Failed);
}

#[tokio::test]
async fn timeout_terminates_child_and_preserves_output() {
    let plan = prepare(vec![check("timeout", "timeout", true, 1)]);
    let report = run(&plan, pending()).await;

    assert_eq!(report.exit_code(), 2);
    assert_eq!(report.verdict, Verdict::Inconclusive);
    assert_eq!(report.checks[0].result.reason, Some(CheckReason::TimedOut));
    assert_child_stopped(&report.checks[0].result.evidence).await;
}

#[tokio::test]
async fn assertion_failure_takes_precedence_over_timeout() {
    let plan = prepare(vec![
        check("failure", "failing", true, 5),
        check("timeout", "timeout", true, 1),
    ]);
    let report = run(&plan, pending()).await;

    assert_eq!(report.exit_code(), 1);
    assert_eq!(report.verdict, Verdict::Failed);
    assert_eq!(
        report.checks[0].result.reason,
        Some(CheckReason::NonZeroExit)
    );
    assert_eq!(report.checks[1].result.reason, Some(CheckReason::TimedOut));
}

#[tokio::test]
async fn cancellation_terminates_child_and_skips_pending_checks() {
    let plan = prepare(vec![
        check("active", "timeout", true, 10),
        check("pending", "passing", true, 5),
    ]);
    let report = run(&plan, tokio::time::sleep(Duration::from_millis(500))).await;

    assert_eq!(report.exit_code(), 130);
    assert!(report.cancelled);
    assert_eq!(report.checks[0].result.reason, Some(CheckReason::Cancelled));
    assert_eq!(report.checks[1].result.reason, Some(CheckReason::NotRun));
    assert_eq!(report.checks[1].result.verdict, Verdict::Skipped);
    assert_child_stopped(&report.checks[0].result.evidence).await;
}

async fn assert_child_stopped(evidence: &[Evidence]) {
    let pid = evidence
        .iter()
        .find_map(|item| match item {
            Evidence::Stdout { text, .. } => text.strip_prefix("child_pid="),
            _ => None,
        })
        .expect("fixture reports its child PID")
        .trim()
        .parse::<libc::pid_t>()
        .unwrap();
    assert!(pid > 0);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            // Signal 0 only checks for the PID. It does not send a signal.
            if unsafe { libc::kill(pid, 0) } == -1 {
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fixture child should have stopped");
}
