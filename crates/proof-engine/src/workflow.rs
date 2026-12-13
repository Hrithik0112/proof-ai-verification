//! Shared CLI and desktop execution, persistence, and progress events.

use std::{fs, future::Future, io, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use proof_core::{CheckResult, Evidence, Verdict};
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

use crate::{
    PreparedPlan,
    planner::{self, ApprovedPlan},
    repository::Snapshot,
    sandbox,
    store::{Blob, NewRun, Observation, Store, StoredPlan},
};

pub type ProgressSink = Arc<dyn Fn(Progress) + Send + Sync>;

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Progress {
    Preparing,
    Started {
        run_id: i64,
    },
    CheckStarted {
        check_id: String,
    },
    Logs {
        check_id: String,
        stdout: String,
        stderr: String,
        truncated: bool,
    },
    CheckFinished {
        check_id: String,
        verdict: Verdict,
    },
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("could not verify the original Playwright image: {0}")]
    BrowserRuntime(String),
    #[error(transparent)]
    Store(#[from] crate::store::Error),
    #[error(transparent)]
    Planner(#[from] planner::Error),
    #[error(transparent)]
    Fixture(#[from] crate::PlanError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
}

pub(crate) fn emit(sink: Option<&ProgressSink>, event: Progress) {
    if let Some(sink) = sink {
        sink(event);
    }
}

pub(crate) fn log_sink(sink: &ProgressSink, check_id: &str) -> sandbox::LiveLogs {
    let sink = sink.clone();
    let check_id = check_id.to_owned();
    Arc::new(move |stdout, stderr| {
        sink(Progress::Logs {
            check_id: check_id.clone(),
            stdout: stdout.text,
            stderr: stderr.text,
            truncated: stdout.truncated || stderr.truncated,
        })
    })
}

pub(crate) fn emit_result(sink: Option<&ProgressSink>, result: &CheckResult) {
    if let Some(sink) = sink {
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut truncated = false;
        for item in &result.evidence {
            match item {
                Evidence::Stdout {
                    text,
                    truncated: cut,
                } => {
                    stdout.clone_from(text);
                    truncated |= cut;
                }
                Evidence::Stderr {
                    text,
                    truncated: cut,
                } => {
                    stderr.clone_from(text);
                    truncated |= cut;
                }
                _ => {}
            }
        }
        if !stdout.is_empty() || !stderr.is_empty() || truncated {
            sink(Progress::Logs {
                check_id: result.check_id.clone(),
                stdout,
                stderr,
                truncated,
            });
        }
        sink(Progress::CheckFinished {
            check_id: result.check_id.clone(),
            verdict: result.verdict,
        });
    }
}

pub fn private_stage() -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
}

const FIXTURES_RUNTIME: &str = "fixtures-v1";

pub async fn demo(
    store: &Store,
    progress: Option<ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> Result<(Value, u8), Error> {
    let plan = PreparedPlan::try_from(toml::from_str::<proof_core::VerificationPlan>(
        include_str!("../../../proof.toml"),
    )?)?;
    fixtures(store, &plan, None, progress, cancellation).await
}

pub async fn fixtures(
    store: &Store,
    plan: &PreparedPlan,
    original: Option<i64>,
    progress: Option<ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> Result<(Value, u8), Error> {
    let progress = progress.map(|sink| store.redacting_sink(sink));
    let recipe = StoredPlan::Fixtures(plan.definition().clone());
    let run = store
        .begin(NewRun {
            project: "built-in fixtures",
            kind: "fixtures",
            plan: Some(&recipe),
            runtime_identity: FIXTURES_RUNTIME,
            source_sha256: Some(&plan.fixture_digest()),
            snapshot: None,
            rerun_of: original,
        })
        .await?;
    emit(progress.as_ref(), Progress::Started { run_id: run });
    let report = crate::run_with_progress(plan, progress.as_ref(), cancellation).await;
    Ok(store.complete(run, Observation::Fixtures(&report)).await?)
}

pub async fn run_plan(
    store: &Store,
    approved: &ApprovedPlan,
    progress: Option<ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> Result<(Value, u8), Error> {
    emit(progress.as_ref(), Progress::Preparing);
    let directory = private_stage()?;
    let path = directory.path().join("snapshot");
    let captured = planner::capture_snapshot(approved, &path);
    let archive = match &captured {
        Ok(Some(snapshot)) => store.archive_snapshot(&path, snapshot)?,
        _ => None,
    };
    let project = approved
        .draft()
        .repository
        .as_ref()
        .map(|path| path.to_string_lossy());
    run_staged(
        store,
        approved,
        Stage {
            project: project.as_deref().unwrap_or("requirements only"),
            path: &path,
            snapshot: captured,
            archive: archive.as_ref(),
            original: None,
            browser_image: None,
        },
        progress,
        cancellation,
    )
    .await
}

struct Stage<'a> {
    project: &'a str,
    path: &'a Path,
    snapshot: Result<Option<Snapshot>, planner::Error>,
    archive: Option<&'a Blob>,
    original: Option<i64>,
    browser_image: Option<&'a str>,
}

async fn run_staged(
    store: &Store,
    approved: &ApprovedPlan,
    stage: Stage<'_>,
    progress: Option<ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> Result<(Value, u8), Error> {
    let progress = progress.map(|sink| store.redacting_sink(sink));
    let (snapshot, issue) = match stage.snapshot {
        Ok(value) => (value, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let recipe = StoredPlan::Planner {
        draft: approved.draft().clone(),
        fetch_dependencies: approved.fetch_dependencies(),
    };
    let no_source = planner::digest(&"proof:requirements-only")?;
    let identity = snapshot
        .as_ref()
        .map(|value| value.source_sha256.as_str())
        .or_else(|| {
            approved
                .draft()
                .repository
                .is_none()
                .then_some(no_source.as_str())
        });
    let id = store
        .begin(NewRun {
            project: stage.project,
            kind: "planner",
            plan: Some(&recipe),
            runtime_identity: &planner::runtime_identity(approved.draft()),
            source_sha256: identity,
            snapshot: stage.archive,
            rerun_of: stage.original,
        })
        .await?;
    emit(progress.as_ref(), Progress::Started { run_id: id });
    let result = planner::execute_with_progress(
        approved,
        snapshot.as_ref().map(|snapshot| (stage.path, snapshot)),
        issue.as_deref(),
        stage.browser_image,
        progress.as_ref(),
        cancellation,
    )
    .await;
    Ok(store.complete(id, Observation::Planner(&result)).await?)
}

pub async fn rerun(
    store: &Store,
    original: i64,
    progress: Option<ProgressSink>,
    cancellation: impl Future<Output = ()>,
) -> Result<(Value, u8), Error> {
    let replay = store.replay(original).await?;
    match replay.plan {
        StoredPlan::Fixtures(definition) => {
            let plan = PreparedPlan::try_from(definition)?;
            if replay.runtime_identity != FIXTURES_RUNTIME
                || plan.fixture_digest() != replay.source_sha256
            {
                return Err(crate::store::Error::RuntimeMismatch(original).into());
            }
            fixtures(store, &plan, Some(original), progress, cancellation).await
        }
        StoredPlan::Planner {
            draft,
            fetch_dependencies,
        } => {
            if replay.runtime_identity != planner::runtime_identity(&draft) {
                return Err(crate::store::Error::RuntimeMismatch(original).into());
            }
            let approved = store.authorize_plan(draft, fetch_dependencies).await?;
            emit(progress.as_ref(), Progress::Preparing);
            if let Some(id) = replay.browser_image_id.as_deref() {
                sandbox::verify_original_browser_image(id)
                    .await
                    .map_err(Error::BrowserRuntime)?;
            }
            let directory = private_stage()?;
            let path = directory.path().join("snapshot");
            let snapshot = replay
                .snapshot
                .as_ref()
                .map(|archive| store.restore_snapshot(archive, &replay.source_sha256, &path))
                .transpose()?;
            run_staged(
                store,
                &approved,
                Stage {
                    project: &replay.project,
                    path: &path,
                    snapshot: Ok(snapshot),
                    archive: replay.snapshot.as_ref(),
                    original: Some(original),
                    browser_image: replay.browser_image_id.as_deref(),
                },
                progress,
                cancellation,
            )
            .await
        }
        definition @ StoredPlan::Sandbox(_) => {
            if replay.runtime_identity != sandbox::runtime_digest() {
                return Err(crate::store::Error::RuntimeMismatch(original).into());
            }
            let archive = replay
                .snapshot
                .as_ref()
                .ok_or(crate::store::Error::ReplayUnavailable(original))?;
            let directory = private_stage()?;
            let path = directory.path().join("snapshot");
            let snapshot = store.restore_snapshot(archive, &replay.source_sha256, &path)?;
            let id = store
                .begin(NewRun {
                    project: &replay.project,
                    kind: "sandbox",
                    plan: Some(&definition),
                    runtime_identity: &replay.runtime_identity,
                    source_sha256: Some(&replay.source_sha256),
                    snapshot: Some(archive),
                    rerun_of: Some(original),
                })
                .await?;
            emit(progress.as_ref(), Progress::Started { run_id: id });
            let StoredPlan::Sandbox(request) = &definition else {
                unreachable!()
            };
            let progress = progress.map(|sink| store.redacting_sink(sink));
            emit(
                progress.as_ref(),
                Progress::CheckStarted {
                    check_id: "sandbox".into(),
                },
            );
            let report = sandbox::observe_snapshot(
                request,
                (&path, &snapshot),
                None,
                progress.as_ref().map(|sink| log_sink(sink, "sandbox")),
                cancellation,
            )
            .await;
            emit(
                progress.as_ref(),
                Progress::CheckFinished {
                    check_id: "sandbox".into(),
                    verdict: report.verdict,
                },
            );
            Ok(store.complete(id, Observation::Sandbox(&report)).await?)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{future::pending, sync::Mutex};

    use super::*;

    #[tokio::test]
    async fn demo_publishes_progress_and_replays_the_same_fixture_verdict() {
        let root = private_stage().unwrap();
        let store = Store::open(root.path(), &[]).await.unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let (first, exit) = demo(
            &store,
            Some(Arc::new(move |event| sink.lock().unwrap().push(event))),
            pending(),
        )
        .await
        .unwrap();
        assert_eq!(exit, 1);
        assert_eq!(first["verdict"], "failed");
        let id = first["run_id"].as_i64().unwrap();
        {
            let events = events.lock().unwrap();
            assert!(matches!(events.first(), Some(Progress::Started { run_id }) if *run_id == id));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, Progress::CheckStarted { .. }))
                    .count(),
                2
            );
            assert!(events.iter().any(|event| matches!(event, Progress::Logs { stdout, .. } if stdout == "fixture passed\n")));
            assert!(matches!(
                events.last(),
                Some(Progress::CheckFinished {
                    verdict: Verdict::Failed,
                    ..
                })
            ));
        }
        let (again, exit) = rerun(&store, id, None, pending()).await.unwrap();
        assert_eq!(exit, 1);
        let (stored, intact) = store
            .report(again["run_id"].as_i64().unwrap())
            .await
            .unwrap();
        assert!(intact);
        assert_eq!(stored["rerun_of"], id);
    }
}
