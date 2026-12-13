use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use clap::{Args, Parser, Subcommand};
use proof_engine::repository::Repository;
use proof_engine::sandbox::{self, Readiness, SandboxRequest};
use serde::Serialize;

mod feedback;
mod mcp;
mod planning;
mod run_history;
use run_history::Persistence;

#[derive(Parser)]
#[command(
    name = "proof",
    version,
    about = "Local verification for AI coding agents"
)]
struct Cli {
    #[command(flatten)]
    persistence: Persistence,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Execute an approved plan or a built-in fixture plan.
    Run {
        #[arg(
            long,
            required_unless_present = "approved_plan",
            conflicts_with = "approved_plan"
        )]
        plan: Option<PathBuf>,
        #[arg(long, required_unless_present = "plan", conflicts_with = "plan")]
        approved_plan: Option<PathBuf>,
        #[arg(long, requires = "approved_plan")]
        fetch_deps: bool,
        /// Emit the versioned stored report and fail if its evidence is damaged.
        #[arg(long, requires = "approved_plan")]
        report: bool,
    },
    /// Preview or extract acceptance criteria from a specification.
    Requirements {
        #[arg(long)]
        spec: PathBuf,
        /// Authorize sending the request with this preview digest.
        #[arg(long)]
        send: Option<String>,
        /// Emit provider timing and token usage as JSON on stderr.
        #[arg(long, requires = "send")]
        usage: bool,
    },
    /// Preview or draft checks for approved acceptance criteria.
    Plan {
        #[arg(long)]
        requirements: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "pre-implementation")]
        mode: planning::PlanningMode,
        /// Authorize sending the request with this preview digest.
        #[arg(long)]
        send: Option<String>,
        /// Emit provider timing and token usage as JSON on stderr.
        #[arg(long, requires = "send")]
        usage: bool,
    },
    /// Approve a reviewed requirements document or plan.
    Approve {
        #[arg(long, required_unless_present = "plan", conflicts_with = "plan")]
        requirements: Option<PathBuf>,
        #[arg(
            long,
            required_unless_present = "requirements",
            conflicts_with = "requirements"
        )]
        plan: Option<PathBuf>,
        /// Approve the plan with the separate public npm fetch step enabled.
        #[arg(long, requires = "plan")]
        fetch_deps: bool,
    },
    /// Manage the OpenAI provider credential.
    Provider {
        #[command(subcommand)]
        command: planning::ProviderCommand,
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
    /// Run a source snapshot inside local Docker.
    Sandbox {
        #[command(subcommand)]
        command: SandboxCommand,
    },
    /// List runs in the local history.
    History {
        #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
    },
    /// Export a stored run, including evidence integrity.
    Report {
        run_id: i64,
        #[arg(long, value_enum, default_value = "json")]
        format: OutputFormat,
    },
    /// Rerun a recorded plan against its original source.
    Rerun { run_id: i64 },
    /// Export failed or unverified checks, evidence references, and reproduction steps.
    Feedback { run_id: i64 },
    /// Serve approved verification tasks over MCP stdio.
    Mcp {
        /// Plan JSON loaded and verified against the approval store at startup. Repeat for additional tasks.
        #[arg(long)]
        approved_plan: Vec<PathBuf>,
        /// Select plans previously approved with dependency fetch enabled.
        #[arg(long, requires = "approved_plan")]
        fetch_deps: bool,
    },
}

#[derive(Clone, clap::ValueEnum)]
enum OutputFormat {
    Json,
}

#[derive(Subcommand)]
enum SandboxCommand {
    /// Print the pinned runner image reference.
    Image,
    /// Run a command to completion in an offline container.
    Run(SandboxArgs),
    /// Start a server and check readiness using a separate container.
    Serve {
        #[command(flatten)]
        runner: SandboxArgs,
        #[arg(long)]
        port: u16,
        #[arg(long, default_value = "/")]
        ready_path: String,
    },
}

#[derive(Args)]
struct SandboxArgs {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Include a repository-relative worktree file or tracked deletion.
    #[arg(long)]
    include: Vec<PathBuf>,
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=900))]
    timeout_seconds: u64,
    /// Fetch locked public npm dependencies in a separate container before running offline.
    #[arg(long)]
    fetch_deps: bool,
    /// Absolute path to a local Docker Unix socket.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Executable and arguments to run inside the container.
    #[arg(last = true, required = true, num_args = 1..)]
    command: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Cli {
        command,
        persistence,
    } = Cli::parse();
    let result = match command {
        Commands::Run {
            plan: Some(plan), ..
        } => run_history::run_command(&persistence, &plan).await,
        Commands::Run {
            approved_plan: Some(plan),
            fetch_deps,
            report,
            plan: None,
        } => planning::run(&persistence, &plan, fetch_deps, report).await,
        Commands::Run { .. } => unreachable!("clap requires a run plan"),
        Commands::Requirements { spec, send, usage } => {
            planning::requirements(&spec, send.as_deref(), usage).await
        }
        Commands::Plan {
            requirements,
            repo,
            mode,
            send,
            usage,
        } => {
            planning::plan(
                &persistence,
                &requirements,
                repo.as_deref(),
                mode,
                send.as_deref(),
                usage,
            )
            .await
        }
        Commands::Approve {
            requirements,
            plan,
            fetch_deps,
        } => {
            planning::approve(
                &persistence,
                requirements.as_deref(),
                plan.as_deref(),
                fetch_deps,
            )
            .await
        }
        Commands::Provider { command } => planning::provider_command(command),
        Commands::Inspect { repo, command } => inspect(repo, command),
        Commands::Snapshot {
            repo,
            output,
            include,
        } => (|| {
            write_json(&Repository::discover(&repo)?.snapshot(&output, &include)?)?;
            Ok(0)
        })(),
        Commands::Sandbox { command } => sandbox_command(&persistence, command).await,
        Commands::History { limit } => run_history::history(&persistence, limit).await,
        Commands::Report {
            run_id,
            format: OutputFormat::Json,
        } => run_history::report(&persistence, run_id).await,
        Commands::Rerun { run_id } => run_history::rerun(&persistence, run_id).await,
        Commands::Feedback { run_id } => feedback::export(&persistence, run_id).await,
        Commands::Mcp {
            approved_plan,
            fetch_deps,
        } => mcp::serve(&persistence, &approved_plan, fetch_deps).await,
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("proof: {error}");
            ExitCode::from(2)
        }
    }
}

async fn sandbox_command(
    persistence: &Persistence,
    command: SandboxCommand,
) -> Result<u8, Box<dyn std::error::Error>> {
    let (args, readiness) = match command {
        SandboxCommand::Image => {
            writeln!(io::stdout().lock(), "{}", sandbox::image())?;
            return Ok(0);
        }
        SandboxCommand::Run(args) => (args, None),
        SandboxCommand::Serve {
            runner,
            port,
            ready_path,
        } => (
            runner,
            Some(Readiness {
                port,
                path: ready_path,
            }),
        ),
    };
    let request = SandboxRequest {
        repo: args.repo,
        include: args.include,
        command: args.command,
        timeout: Duration::from_secs(args.timeout_seconds),
        fetch_dependencies: args.fetch_deps,
        socket: args.socket,
        readiness,
    };
    run_history::sandbox_command(persistence, request).await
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
