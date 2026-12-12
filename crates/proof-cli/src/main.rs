use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use proof_engine::{PreparedPlan, RunError, RunReport};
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
}

fn main() -> ExitCode {
    let Cli {
        command: Commands::Run { plan },
    } = Cli::parse();
    let report = match PreparedPlan::load(&plan) {
        Ok(plan) => run_plan(&plan),
        Err(error) => RunReport::blocked(RunError::InvalidPlan {
            message: error.to_string(),
        }),
    };

    let mut stdout = io::stdout().lock();
    if let Err(error) = serde_json::to_writer_pretty(&mut stdout, &report)
        .map_err(io::Error::other)
        .and_then(|()| writeln!(stdout))
        .and_then(|()| stdout.flush())
    {
        eprintln!("could not write report: {error}");
        return ExitCode::from(2);
    }

    ExitCode::from(report.exit_code())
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
