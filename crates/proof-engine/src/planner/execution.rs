use std::{
    cell::Cell,
    future::{Future, ready},
    path::Path,
    time::Duration,
};

use proof_core::{CheckReason, CheckResult, Evidence, Verdict};
use serde::Serialize;
use serde_json::Value;

use crate::{
    ReportedCheck, RunReport, aggregate, aggregate_required, has_required_evidence,
    repository::{Repository, Snapshot},
    sandbox::{self, SandboxReason, SandboxRequest},
    workflow::{self, Progress, ProgressSink},
};

use super::{Action, ApprovedPlan, DraftPlan, Error, Mode, read_document};

#[derive(Debug, Serialize)]
pub struct PlannedReport {
    #[serde(flatten)]
    pub run: RunReport,
    pub approved_plan_sha256: String,
    pub source_sha256: Option<String>,
    pub docker_version: Option<String>,
    pub image: Option<&'static str>,
    pub verifier_image: Option<String>,
    pub browser_image_id: Option<String>,
    pub mode: Mode,
    pub criteria: Vec<Coverage>,
}

#[derive(Debug, Serialize)]
pub struct Coverage {
    pub criterion_id: String,
    pub required: bool,
    pub check_ids: Vec<String>,
    pub verdict: Verdict,
    pub reason: Option<String>,
}

pub fn capture_snapshot(plan: &ApprovedPlan, output: &Path) -> Result<Option<Snapshot>, Error> {
    plan.draft
        .repository
        .as_ref()
        .map(|repo| {
            let repository = Repository::discover(repo)?;
            if repository.root() != repo {
                return Err(super::invalid(
                    "repository no longer matches the approved Git root",
                ));
            }
            repository
                .snapshot_with_limit(output, &[], sandbox::INPUT_LIMIT)
                .map_err(Error::from)
        })
        .transpose()
}

pub fn runtime_identity(plan: &DraftPlan) -> String {
    if plan.server.is_none() {
        return format!("planner-v1:{}", sandbox::runtime_digest());
    }
    let verifier = super::digest(&sandbox::runtime_fingerprint())
        .expect("verifier configuration is serializable");
    format!("planner-v2:{}:{verifier}", sandbox::runtime_digest())
}

pub async fn execute(
    approved: &ApprovedPlan,
    snapshot: Option<(&Path, &Snapshot)>,
    preparation_error: Option<&str>,
    cancellation: impl Future<Output = ()>,
) -> PlannedReport {
    execute_with_progress(
        approved,
        snapshot,
        preparation_error,
        None,
        None,
        cancellation,
    )
    .await
}

pub(crate) async fn execute_with_progress(
    approved: &ApprovedPlan,
    snapshot: Option<(&Path, &Snapshot)>,
    preparation_error: Option<&str>,
    recorded_browser_image: Option<&str>,
    progress: Option<&ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> PlannedReport {
    let plan = &approved.draft;
    let cancelled = Cell::new(false);
    let cancellation = async {
        cancellation.await;
        cancelled.set(true);
    };
    tokio::pin!(cancellation);
    let mut results = Vec::new();
    let mut docker_version = None;
    let mut image = None;
    let mut verifier_image = None;
    let browser = sandbox::BrowserRuntime::new(recorded_browser_image);
    for check in &plan.checks {
        if !cancelled.get() {
            tokio::select! { biased; _ = cancellation.as_mut() => {}, _ = ready(()) => {} }
        }
        let required = plan.required(&check.criterion_ids);
        let result = if cancelled.get() {
            status(&check.id, Verdict::Skipped, CheckReason::NotRun)
        } else {
            workflow::emit(
                progress,
                Progress::CheckStarted {
                    check_id: check.id.clone(),
                },
            );
            let launch = match (&check.action, &plan.server) {
                (Action::NpmScript { script }, _) => Some((script, None)),
                (_, Some(server)) => Some((
                    &server.script,
                    Some(sandbox::Readiness {
                        port: server.port,
                        path: server.ready_path.clone(),
                    }),
                )),
                _ => None,
            };
            match launch {
                Some((script, readiness)) => {
                    let staged = snapshot
                        .ok_or(preparation_error.unwrap_or("Source snapshot is unavailable"));
                    match staged.and_then(|(path, source)| {
                        npm_script_available(path, script).map(|()| (path, source))
                    }) {
                        Ok((path, source)) => {
                            let mut command = Vec::new();
                            if let Some(probe) = &readiness {
                                command.extend([
                                    "/usr/bin/env".into(),
                                    format!("PORT={}", probe.port),
                                ]);
                            }
                            command.extend([
                                "npm".into(),
                                "--ignore-scripts".into(),
                                "run".into(),
                                script.clone(),
                            ]);
                            let request = SandboxRequest {
                                repo: plan
                                    .repository
                                    .clone()
                                    .expect("approved npm action has a repository"),
                                include: Vec::new(),
                                command,
                                timeout: Duration::from_secs(check.timeout_seconds),
                                fetch_dependencies: approved.fetch_dependencies,
                                socket: None,
                                readiness,
                            };
                            let live = progress.map(|sink| workflow::log_sink(sink, &check.id));
                            let action = check.action.port().map(|_| sandbox::Verification {
                                action: &check.action,
                                browser: &browser,
                            });
                            let report = sandbox::observe_snapshot(
                                &request,
                                (path, source),
                                action,
                                live,
                                cancellation.as_mut(),
                            )
                            .await;
                            docker_version = report.docker_version.clone().or(docker_version);
                            image = Some(report.image);
                            verifier_image = report.verifier_image.clone().or(verifier_image);
                            sandbox_result(&check.id, report)
                        }
                        Err(message) => status(
                            &check.id,
                            Verdict::Blocked,
                            CheckReason::ProcessError {
                                message: message.into(),
                            },
                        ),
                    }
                }
                None => unavailable(&check.id, "Verification needs approved server settings"),
            }
        };
        workflow::emit_result(progress, &result);
        results.push(ReportedCheck { required, result });
    }
    for gap in &plan.unverified {
        let id = format!("unverified:{}", gap.criterion_id);
        let result = unavailable(&id, &gap.reason);
        workflow::emit_result(progress, &result);
        results.push(ReportedCheck {
            required: plan.required(std::slice::from_ref(&gap.criterion_id)),
            result,
        });
    }

    let criteria = coverage(plan, &results);
    let verdict = aggregate(&results, cancelled.get());
    PlannedReport {
        run: RunReport {
            verdict,
            cancelled: cancelled.get(),
            checks: results,
            error: None,
        },
        approved_plan_sha256: approved.sha256.clone(),
        source_sha256: snapshot.map(|(_, source)| source.source_sha256.clone()),
        docker_version,
        image,
        verifier_image: browser
            .resolved_image()
            .map(str::to_owned)
            .or(verifier_image),
        browser_image_id: browser
            .resolved_image()
            .or(recorded_browser_image)
            .map(str::to_owned),
        mode: plan.mode,
        criteria,
    }
}

fn coverage(plan: &DraftPlan, results: &[ReportedCheck]) -> Vec<Coverage> {
    plan.requirements
        .criteria
        .iter()
        .map(|criterion| {
            let checks: Vec<_> = plan
                .checks
                .iter()
                .zip(results)
                .filter(|(check, _)| check.criterion_ids.contains(&criterion.id))
                .map(|(_, result)| result)
                .collect();
            let gap = plan
                .unverified
                .iter()
                .find(|gap| gap.criterion_id == criterion.id);
            let check_ids = checks
                .iter()
                .map(|check| check.result.check_id.clone())
                .collect();
            let verdict = aggregate_required(
                checks.iter().map(|check| {
                    (
                        check.result.verdict,
                        has_required_evidence(&check.result.evidence),
                    )
                }),
                false,
            );
            let reason = gap.map(|gap| gap.reason.clone()).or_else(|| {
                checks.iter().find_map(|check| match &check.result.reason {
                    Some(
                        CheckReason::Unverified { message }
                        | CheckReason::ProcessError { message }
                        | CheckReason::AssertionFailed { message },
                    ) => Some(message.clone()),
                    _ => None,
                })
            });
            Coverage {
                criterion_id: criterion.id.clone(),
                required: criterion.required,
                check_ids,
                verdict,
                reason,
            }
        })
        .collect()
}

fn npm_script_available(snapshot: &Path, script: &str) -> Result<(), &'static str> {
    let source = snapshot.join("source");
    let package: Value = read_document(&source.join("package.json"))
        .map_err(|_| "Snapshot has no readable package.json")?;
    let manager = package.get("packageManager");
    let npm = if let Some(manager) = manager {
        manager
            .as_str()
            .is_some_and(|value| value.split('@').next() == Some("npm"))
    } else {
        !["pnpm-lock.yaml", "yarn.lock", "bun.lock", "bun.lockb"]
            .iter()
            .any(|file| source.join(file).is_file())
    };
    if !npm || !package["scripts"][script].is_string() {
        return Err("The approved npm script is unavailable in the source snapshot");
    }
    Ok(())
}

fn sandbox_result(id: &str, report: sandbox::SandboxReport) -> CheckResult {
    let reason = match report.reason {
        None => None,
        Some(SandboxReason::CommandFailed) => Some(CheckReason::NonZeroExit),
        Some(SandboxReason::TimedOut) => Some(CheckReason::TimedOut),
        Some(SandboxReason::Cancelled) => Some(CheckReason::Cancelled),
        Some(SandboxReason::AssertionFailed) => Some(CheckReason::AssertionFailed {
            message: report
                .verification
                .iter()
                .find_map(|item| match item {
                    Evidence::Observations { observations, .. } => observations
                        .iter()
                        .find(|item| !item.matched)
                        .map(|item| item.label.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "Assertion failed".into()),
        }),
        Some(reason) => Some(CheckReason::ProcessError {
            message: serde_json::to_string(&reason).unwrap_or_default(),
        }),
    };
    let mut evidence = report.verification;
    if report.container_exit_code.is_some()
        || !report.stdout.text.is_empty()
        || !report.stderr.text.is_empty()
    {
        evidence.push(Evidence::Stdout {
            text: report.stdout.text,
            truncated: report.stdout.truncated,
        });
        evidence.push(Evidence::Stderr {
            text: report.stderr.text,
            truncated: report.stderr.truncated,
        });
    }
    if let Some(code) = report.container_exit_code {
        evidence.push(Evidence::ExitStatus { code: Some(code) });
    }
    CheckResult {
        check_id: id.into(),
        verdict: report.verdict,
        duration_ms: report.duration_ms,
        reason,
        evidence,
    }
}

fn unavailable(id: &str, reason: &str) -> CheckResult {
    status(
        id,
        Verdict::Inconclusive,
        CheckReason::Unverified {
            message: reason.into(),
        },
    )
}

fn status(id: &str, verdict: Verdict, reason: CheckReason) -> CheckResult {
    CheckResult {
        check_id: id.into(),
        verdict,
        duration_ms: 0,
        reason: Some(reason),
        evidence: Vec::new(),
    }
}
