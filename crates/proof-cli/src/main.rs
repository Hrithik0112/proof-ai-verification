use clap::Parser;

#[derive(Parser)]
#[command(
    name = "proof",
    version,
    about = "Local verification for AI coding agents"
)]
struct Cli {}

fn main() {
    Cli::parse();
}
