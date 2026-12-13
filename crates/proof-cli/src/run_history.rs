use std::path::Path;
use std::path::PathBuf;

use clap::Args;
use proof_engine::{
    PreparedPlan, RunError, RunReport,
    repository::Snapshot,
    sandbox::{self, SandboxReason, SandboxRequest},
    store::{Blob, NewRun, Observation, Store, StoredPlan},
    workflow::{self, private_stage},
};
use tokio::signal::unix::{SignalKind, signal};

use crate::write_json;

const FIXTURES_RUNTIME: &str = "fixtures-v1";
const FIXTURES_PROJECT: &str = "built-in fixtures";

type CliResult = Result<u8, Box<dyn std::error::Error>>;

#[derive(Args)]
pub(crate) struct Persistence {
    /// Use this directory for local run history and artifacts.
    #[arg(long, global = true)]
    store: Option<PathBuf>,
    /// Redact the value of an additional environment variable.
    #[arg(long, global = true)]
    redact_env: Vec<String>,
}

impl Persistence {
    pub(crate) async fn open(&self) -> Result<Store, Box<dyn std::error::Error>> {
        let path = match &self.store {
            Some(path) => path.clone(),
            None => Store::default_directory()?,
        };
        Ok(Store::open(&path, &self.redact_env).await?)
    }
}

pub(crate) async fn run_command(persistence: &Persistence, path: &Path) -> CliResult {
    let store = persistence.open().await?;
    match PreparedPlan::load(path) {
        Ok(plan) => run_fixtures(&store, &plan, None).await,
        Err(error) => {
            let run = store
                .begin(NewRun {
                    project: FIXTURES_PROJECT,
                    kind: "fixtures",
                    plan: None,
                    runtime_identity: FIXTURES_RUNTIME,
                    source_sha256: None,
                    snapshot: None,
                    rerun_of: None,
                })
                .await?;
            let report = RunReport::blocked(RunError::InvalidPlan {
                message: error.to_string(),
            });
            output(store.complete(run, Observation::Fixtures(&report)).await?)
        }
    }
}

async fn run_fixtures(store: &Store, plan: &PreparedPlan, original: Option<i64>) -> CliResult {
    let definition = StoredPlan::Fixtures(plan.definition().clone());
    let digest = plan.fixture_digest();
    let run = store
        .begin(NewRun {
            project: FIXTURES_PROJECT,
            kind: "fixtures",
            plan: Some(&definition),
            runtime_identity: FIXTURES_RUNTIME,
            source_sha256: Some(&digest),
            snapshot: None,
            rerun_of: original,
        })
        .await?;
    let report = match signal(SignalKind::interrupt()) {
        Ok(mut interrupt) => {
            proof_engine::run(plan, async {
                interrupt.recv().await;
            })
            .await
        }
        Err(error) => RunReport::blocked(RunError::SignalHandler {
            message: error.to_string(),
        }),
    };
    output(store.complete(run, Observation::Fixtures(&report)).await?)
}

pub(crate) async fn sandbox_command(
    persistence: &Persistence,
    request: SandboxRequest,
) -> CliResult {
    let store = persistence.open().await?;
    let stage = private_stage()?;
    let path = stage.path().join("snapshot");
    let snapshot = sandbox::capture_snapshot(&request, &path);
    let archived = match &snapshot {
        Ok(snapshot) => store.archive_snapshot(&path, snapshot)?,
        Err(_) => None,
    };
    let project = request
        .repo
        .canonicalize()
        .unwrap_or_else(|_| request.repo.clone());
    run_sandbox(
        &store,
        StoredPlan::Sandbox(request),
        &project.to_string_lossy(),
        &path,
        snapshot,
        archived.as_ref(),
        None,
    )
    .await
}

async fn run_sandbox(
    store: &Store,
    definition: StoredPlan,
    project: &str,
    path: &Path,
    snapshot: Result<Snapshot, SandboxReason>,
    archived: Option<&Blob>,
    original: Option<i64>,
) -> CliResult {
    let StoredPlan::Sandbox(request) = &definition else {
        unreachable!("sandbox execution needs a sandbox plan")
    };
    let mut interrupt = signal(SignalKind::interrupt())?;
    let run = store
        .begin(NewRun {
            project,
            kind: "sandbox",
            plan: Some(&definition),
            runtime_identity: &sandbox::runtime_digest(),
            source_sha256: snapshot
                .as_ref()
                .ok()
                .map(|snapshot| snapshot.source_sha256.as_str()),
            snapshot: archived,
            rerun_of: original,
        })
        .await?;
    let staged = match snapshot {
        Ok(ref snapshot) => Ok((path, snapshot)),
        Err(reason) => Err(reason),
    };
    let report = sandbox::run_snapshot(request, staged, async {
        interrupt.recv().await;
    })
    .await;
    output(store.complete(run, Observation::Sandbox(&report)).await?)
}

pub(crate) async fn history(persistence: &Persistence, limit: u32) -> CliResult {
    write_json(&persistence.open().await?.history(limit).await?)?;
    Ok(0)
}

pub(crate) async fn report(persistence: &Persistence, id: i64) -> CliResult {
    let (report, intact) = persistence.open().await?.report(id).await?;
    write_json(&report)?;
    Ok(if intact { 0 } else { 2 })
}

pub(crate) async fn verified_report(
    store: &Store,
    result: &serde_json::Value,
) -> Result<(serde_json::Value, bool), Box<dyn std::error::Error>> {
    let id = result["run_id"]
        .as_i64()
        .ok_or_else(|| std::io::Error::other("run result is missing its ID"))?;
    Ok(store.report(id).await?)
}

pub(crate) async fn rerun(persistence: &Persistence, id: i64) -> CliResult {
    let store = persistence.open().await?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    output(
        workflow::rerun(&store, id, None, async {
            interrupt.recv().await;
        })
        .await?,
    )
}

pub(crate) fn output((details, exit): (serde_json::Value, u8)) -> CliResult {
    write_json(&details)?;
    Ok(exit)
}
