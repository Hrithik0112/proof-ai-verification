use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use proof_engine::repository::Repository;
use proof_engine::{PreparedPlan, RunError, RunReport};
use serde::Serialize;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Parser)]
#[command(
    name = "proof",
    version,
    about = "Local verification for AI coding agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Execute a TOML or JSON plan against the built-in fixtures.
    Run {
        #[arg(long)]
        plan: PathBuf,
    },
    /// Inspect Git state and detect JavaScript project configuration.
    Inspect {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Supply an explicit command as NAME=["executable","arg",...].
        #[arg(long, value_parser = parse_command_override)]
        command: Vec<CommandOverride>,
    },
    /// Copy committed source and explicitly included worktree files into a new directory.
    Snapshot {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// New destination directory outside the repository, with an existing parent.
        #[arg(long)]
        output: PathBuf,
        /// Include a repository-relative file or tracked deletion from the worktree.
        #[arg(long)]
        include: Vec<PathBuf>,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Commands::Run { plan } => run_command(plan),
        Commands::Inspect { repo, command } => inspect(repo, command),
        Commands::Snapshot {
            repo,
            output,
            include,
        } => (|| {
            write_json(&Repository::discover(&repo)?.snapshot(&output, &include)?)?;
            Ok(0)
        })(),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("proof: {error}");
            ExitCode::from(2)
        }
    }
}

fn run_command(plan: PathBuf) -> Result<u8, Box<dyn std::error::Error>> {
    let report = match PreparedPlan::load(&plan) {
        Ok(plan) => run_plan(&plan),
        Err(error) => RunReport::blocked(RunError::InvalidPlan {
            message: error.to_string(),
        }),
    };

    write_json(&report)?;
    Ok(report.exit_code())
}

fn write_json(value: &impl Serialize) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value).map_err(io::Error::other)?;
    writeln!(stdout)?;
    stdout.flush()
}

fn inspect(repo: PathBuf, command: Vec<CommandOverride>) -> Result<u8, Box<dyn std::error::Error>> {
    let mut overrides = BTreeMap::new();
    for entry in command {
        if overrides.insert(entry.name.clone(), entry.args).is_some() {
            return Err(format!("duplicate command override {:?}", entry.name).into());
        }
    }
    write_json(&Repository::discover(&repo)?.inspect(overrides)?)?;
    Ok(0)
}

#[derive(Clone)]
struct CommandOverride {
    name: String,
    args: Vec<String>,
}

fn parse_command_override(value: &str) -> Result<CommandOverride, String> {
    let (name, args) = value
        .split_once('=')
        .ok_or("expected NAME followed by = and a JSON array")?;
    let args: Vec<String> = serde_json::from_str(args)
        .map_err(|error| format!("invalid command argument array: {error}"))?;
    if name.trim().is_empty()
        || name.trim() != name
        || args
            .first()
            .is_none_or(|executable| executable.trim().is_empty())
        || args.iter().any(|arg| arg.contains('\0'))
    {
        return Err(
            "expected a command name and a non-empty executable without NUL bytes in its arguments"
                .into(),
        );
    }
    Ok(CommandOverride {
        name: name.into(),
        args,
    })
}

#[tokio::main(flavor = "current_thread")]
async fn run_plan(plan: &PreparedPlan) -> RunReport {
    let mut interrupt = match signal(SignalKind::interrupt()) {
        Ok(interrupt) => interrupt,
        Err(error) => {
            return RunReport::blocked(RunError::SignalHandler {
                message: error.to_string(),
            });
        }
    };
    proof_engine::run(plan, async {
        interrupt.recv().await;
    })
    .await
}
