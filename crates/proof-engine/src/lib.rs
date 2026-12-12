//! Runtime crate for verification check execution and scheduling.

mod plan;
mod process;
pub mod repository;
pub mod sandbox;

use std::{
    future::{Future, ready},
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
};

use proof_core::{CheckReason, CheckResult, Verdict};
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
    let cancelled = AtomicBool::new(false);
    let cancellation = async {
        cancellation.await;
        cancelled.store(true, Ordering::Relaxed);
    };
    tokio::pin!(cancellation);

    let verifier = ProcessVerifier;
    let mut checks = Vec::with_capacity(plan.0.len());
    for check in &plan.0 {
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
            tracing::debug!(check_id = %check.id, "starting fixture check");
            verifier.verify(check, cancellation.as_mut()).await
        };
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
    let required = || checks.iter().filter(|check| check.required);
    if required().any(|check| check.result.verdict == Verdict::Failed) {
        Verdict::Failed
    } else if required().any(|check| check.result.verdict == Verdict::Blocked) {
        Verdict::Blocked
    } else if cancelled || !required().all(|check| check.result.verdict == Verdict::Passed) {
        Verdict::Inconclusive
    } else {
        Verdict::Passed
    }
}
