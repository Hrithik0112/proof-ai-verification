use std::{
    io::{self, Write},
    path::Path,
};

use clap::{Subcommand, ValueEnum};
use proof_engine::{
    planner::{self, Context, DraftPlan, Mode, Requirements, provider},
    workflow,
};
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    run_history::{Persistence, output, verified_report},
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

pub(crate) async fn requirements(path: &Path, consent: Option<&str>, usage: bool) -> CliResult {
    let spec = planner::read_spec(path)?;
    if let Some(consent) = consent {
        let (requirements, measurement) = provider::extract_measured(&spec, consent).await?;
        if usage {
            write_usage(&measurement)?;
        }
        write_json(&requirements)?;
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
    usage: bool,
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
        let (draft, measurement) =
            provider::draft_measured(requirements, repository, mode, consent).await?;
        if usage {
            write_usage(&measurement)?;
        }
        write_json(&draft)?;
    } else {
        write_json(&provider::planning_preview(
            &requirements,
            repository.as_ref().map(|(_, context)| context),
            mode,
        )?)?;
    }
    Ok(0)
}

fn write_usage(measurement: &provider::Measurement) -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::stderr().lock();
    serde_json::to_writer(&mut output, measurement)?;
    writeln!(output)?;
    Ok(())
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

pub(crate) async fn run(
    persistence: &Persistence,
    path: &Path,
    fetch: bool,
    report: bool,
) -> CliResult {
    let store = persistence.open().await?;
    let draft = planner::read_document(path)?;
    let approved = store.authorize_plan(draft, fetch).await?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (result, exit) = workflow::run_plan(&store, &approved, None, async {
        interrupt.recv().await;
    })
    .await?;
    if report {
        let (details, intact) = verified_report(&store, &result).await?;
        output((details, if !intact && exit == 0 { 2 } else { exit }))
    } else {
        output((result, exit))
    }
}
