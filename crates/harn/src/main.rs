use anyhow::Result;
use clap::{Parser, Subcommand};

/// Harnaissance: plans, dispatches and verifies work done by coding agents.
#[derive(Parser)]
#[command(name = "harn", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run one task with an agent in an isolated git worktree.
    Run {
        /// What the agent should do, in plain language.
        task: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run { task } => {
            println!("harn run: {task}");
            Ok(())
        }
    }
}
