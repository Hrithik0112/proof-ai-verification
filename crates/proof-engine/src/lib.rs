//! Runtime crate for verification check execution and scheduling.

mod plan;
pub mod planner;
mod process;
pub mod repository;
pub mod sandbox;
pub mod store;
pub mod workflow;

use std::{
    future::{Future, ready},
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
};

use proof_core::{BrowserArtifact, CheckReason, CheckResult, Evidence, Verdict, VerifierKind};
use serde::Serialize;

use plan::PreparedCheck;
pub use plan::{PlanError, PreparedPlan};
use process::ProcessVerifier;

trait Verifier {
    async fn verify(
        &self,
        check: &PreparedCheck,
        cancellation: Pin<&mut dyn Future<Output = ()>>,
    ) -> CheckResult;
}

#[derive(Debug, Serialize)]
pub struct RunReport {
    pub verdict: Verdict,
    pub cancelled: bool,
    pub checks: Vec<ReportedCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
}

#[derive(Debug, Serialize)]
pub struct ReportedCheck {
    pub required: bool,
    #[serde(flatten)]
    pub result: CheckResult,
}

#[derive(Debug, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RunError {
    InvalidPlan { message: String },
    SignalHandler { message: String },
}

impl RunReport {
    pub fn blocked(error: RunError) -> Self {
        Self {
            verdict: Verdict::Blocked,
            cancelled: false,
            checks: Vec::new(),
            error: Some(error),
        }
    }

    pub fn exit_code(&self) -> u8 {
        if self.cancelled {
            return 130;
        }
        match self.verdict {
            Verdict::Passed => 0,
            Verdict::Failed => 1,
            Verdict::Inconclusive | Verdict::Blocked | Verdict::Skipped => 2,
        }
    }
}

pub async fn run(plan: &PreparedPlan, cancellation: impl Future<Output = ()>) -> RunReport {
    run_with_progress(plan, None, cancellation).await
}

async fn run_with_progress(
    plan: &PreparedPlan,
    progress: Option<&workflow::ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> RunReport {
    let cancelled = AtomicBool::new(false);
    let cancellation = async {
        cancellation.await;
        cancelled.store(true, Ordering::Relaxed);
    };
    tokio::pin!(cancellation);

    let verifier = ProcessVerifier;
    let mut checks = Vec::with_capacity(plan.checks.len());
    for check in &plan.checks {
        if !cancelled.load(Ordering::Relaxed) {
            tokio::select! {
                biased;
                _ = cancellation.as_mut() => {}
                _ = ready(()) => {}
            }
        }

        let result = if cancelled.load(Ordering::Relaxed) {
            CheckResult {
                check_id: check.id.clone(),
                verdict: Verdict::Skipped,
                duration_ms: 0,
                reason: Some(CheckReason::NotRun),
                evidence: Vec::new(),
            }
        } else {
            workflow::emit(
                progress,
                workflow::Progress::CheckStarted {
                    check_id: check.id.clone(),
                },
            );
            tracing::debug!(check_id = %check.id, "starting fixture check");
            verifier.verify(check, cancellation.as_mut()).await
        };
        workflow::emit_result(progress, &result);
        checks.push(ReportedCheck {
            required: check.required,
            result,
        });
    }

    let cancelled = cancelled.load(Ordering::Relaxed);
    let verdict = aggregate(&checks, cancelled);
    RunReport {
        verdict,
        cancelled,
        checks,
        error: None,
    }
}

fn aggregate(checks: &[ReportedCheck], cancelled: bool) -> Verdict {
    aggregate_required(
        checks.iter().filter(|check| check.required).map(|check| {
            (
                check.result.verdict,
                has_required_evidence(&check.result.evidence),
            )
        }),
        cancelled,
    )
}

fn has_required_evidence(evidence: &[Evidence]) -> bool {
    if let Some((verifier, observations)) = evidence.iter().find_map(|item| match item {
        Evidence::Observations {
            verifier,
            observations,
        } => Some((verifier, observations)),
        _ => None,
    }) {
        return !observations.is_empty() && observations.iter().all(|entry| entry.matched)
            && (*verifier == VerifierKind::Http || [BrowserArtifact::Screenshot, BrowserArtifact::Trace].into_iter()
                .all(|kind| evidence.iter().any(|item| matches!(item, Evidence::BrowserArtifact { kind: candidate, .. } if *candidate == kind))));
    }
    evidence
        .iter()
        .any(|item| matches!(item, Evidence::Stdout { .. }))
        && evidence
            .iter()
            .any(|item| matches!(item, Evidence::Stderr { .. }))
        && evidence
            .iter()
            .any(|item| matches!(item, Evidence::ExitStatus { code: Some(0) }))
}

pub(crate) fn aggregate_required(
    required: impl Iterator<Item = (Verdict, bool)>,
    cancelled: bool,
) -> Verdict {
    let mut required = required.peekable();
    if required.peek().is_none() {
        return Verdict::Inconclusive;
    }
    let mut verdict = if cancelled {
        Verdict::Inconclusive
    } else {
        Verdict::Passed
    };
    for (check, evidence_present) in required {
        match check {
            Verdict::Failed => return Verdict::Failed,
            Verdict::Blocked => verdict = Verdict::Blocked,
            Verdict::Passed if evidence_present => {}
            _ if verdict == Verdict::Passed => verdict = Verdict::Inconclusive,
            _ => {}
        }
    }
    verdict
}
