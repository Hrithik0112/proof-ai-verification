use std::path::Path;

use clap::{Subcommand, ValueEnum};
use proof_engine::{
    planner::{self, ApprovedPlan, Context, DraftPlan, Mode, Requirements, provider},
    repository::Snapshot,
    store::{Blob, Error, NewRun, Observation, Replay, Store, StoredPlan},
};
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    run_history::{Persistence, output, private_stage},
    write_json,
};

type CliResult = Result<u8, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum PlanningMode {
    PreImplementation,
    Retrospective,
}

#[derive(Subcommand)]
pub(crate) enum ProviderCommand {
    /// Save an OpenAI API key with hidden input in macOS Keychain.
    SetKey,
}

pub(crate) fn provider_command(command: ProviderCommand) -> CliResult {
    match command {
        ProviderCommand::SetKey => {
            #[cfg(target_os = "macos")]
            provider::set_key(&rpassword::prompt_password("OpenAI API key ")?)?;
            #[cfg(not(target_os = "macos"))]
            provider::set_key("")?;
        }
    }
    write_json(&json!({"provider": "openai", "credential_saved": true}))?;
    Ok(0)
}

pub(crate) async fn requirements(path: &Path, consent: Option<&str>) -> CliResult {
    let spec = planner::read_spec(path)?;
    if let Some(consent) = consent {
        write_json(&provider::extract(&spec, consent).await?)?;
    } else {
        write_json(&provider::extraction_preview(&spec)?)?;
    }
    Ok(0)
}

pub(crate) async fn plan(
    persistence: &Persistence,
    path: &Path,
    repo: Option<&Path>,
    mode: PlanningMode,
    consent: Option<&str>,
) -> CliResult {
    let requirements: Requirements = planner::read_document(path)?;
    let mode = match mode {
        PlanningMode::PreImplementation => Mode::PreImplementation,
        PlanningMode::Retrospective => Mode::Retrospective,
    };
    if mode == Mode::Retrospective && repo.is_none() {
        return Err("retrospective planning requires --repo".into());
    }
    let repository = repo.map(Context::inspect).transpose()?;
    if let Some(consent) = consent {
        let requirements = persistence
            .open()
            .await?
            .authorize_requirements(requirements)
            .await?;
        write_json(&provider::draft(requirements, repository, mode, consent).await?)?;
    } else {
        write_json(&provider::planning_preview(
            &requirements,
            repository.as_ref().map(|(_, context)| context),
            mode,
        )?)?;
    }
    Ok(0)
}

pub(crate) async fn approve(
    persistence: &Persistence,
    requirements: Option<&Path>,
    plan: Option<&Path>,
    fetch: bool,
) -> CliResult {
    let store = persistence.open().await?;
    let response = if let Some(path) = requirements {
        let requirements: Requirements = planner::read_document(path)?;
        json!({"kind": "requirements", "approved_sha256": store.approve_requirements(&requirements).await?})
    } else {
        let plan: DraftPlan =
            planner::read_document(plan.expect("clap requires an approval input"))?;
        json!({"kind": "plan", "approved_sha256": store.approve_plan(&plan, fetch).await?, "fetch_dependencies": fetch,
            "deferred_checks": plan.deferred_checks().collect::<Vec<_>>()})
    };
    write_json(&response)?;
    Ok(0)
}

pub(crate) async fn run(persistence: &Persistence, path: &Path, fetch: bool) -> CliResult {
    let store = persistence.open().await?;
    let draft = planner::read_document(path)?;
    let approved = store.authorize_plan(draft, fetch).await?;
    let directory = private_stage()?;
    let path = directory.path().join("snapshot");
    let captured = planner::capture_snapshot(&approved, &path);
    let archive = match &captured {
        Ok(Some(snapshot)) => store.archive_snapshot(&path, snapshot)?,
        _ => None,
    };
    let project = approved
        .draft()
        .repository
        .as_ref()
        .map(|path| path.to_string_lossy());
    run_approved(
        &store,
        &approved,
        project.as_deref().unwrap_or("requirements only"),
        &path,
        captured,
        archive.as_ref(),
        None,
    )
    .await
}

pub(crate) async fn rerun(store: &Store, replay: Replay, original: i64) -> CliResult {
    let StoredPlan::Planner {
        draft,
        fetch_dependencies,
    } = replay.plan
    else {
        unreachable!("planner rerun needs a planner plan")
    };
    if replay.runtime_identity != planner::runtime_identity(&draft) {
        return Err(Error::RuntimeMismatch(original).into());
    }
    let approved = store.authorize_plan(draft, fetch_dependencies).await?;
    let directory = private_stage()?;
    let path = directory.path().join("snapshot");
    let snapshot = replay
        .snapshot
        .as_ref()
        .map(|archive| store.restore_snapshot(archive, &replay.source_sha256, &path))
        .transpose()?;
    run_approved(
        store,
        &approved,
        &replay.project,
        &path,
        Ok(snapshot),
        replay.snapshot.as_ref(),
        Some(original),
    )
    .await
}

async fn run_approved(
    store: &Store,
    approved: &ApprovedPlan,
    project: &str,
    path: &Path,
    snapshot: Result<Option<Snapshot>, planner::Error>,
    archive: Option<&Blob>,
    original: Option<i64>,
) -> CliResult {
    let (snapshot, issue) = match snapshot {
        Ok(snapshot) => (snapshot, None),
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
    let mut interrupt = signal(SignalKind::interrupt())?;
    let id = store
        .begin(NewRun {
            project,
            kind: "planner",
            plan: Some(&recipe),
            runtime_identity: &planner::runtime_identity(approved.draft()),
            source_sha256: identity,
            snapshot: archive,
            rerun_of: original,
        })
        .await?;
    let result = planner::execute(
        approved,
        snapshot.as_ref().map(|snapshot| (path, snapshot)),
        issue.as_deref(),
        async {
            interrupt.recv().await;
        },
    )
    .await;
    output(store.complete(id, Observation::Planner(&result)).await?)
}
