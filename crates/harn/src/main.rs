use anyhow::Result;
use clap::{Parser, Subcommand};

use harn::config::Config;
use harn::run::{self, Status};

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
            let cwd = std::env::current_dir()?;
            let root = harn::git::repo_root(&cwd)?;
            let config = Config::load(&root)?;
            let summary = run::run(&cwd, &task, &config)?;
            print!("{}", run::render(&summary));
            if summary.status != Status::Passed {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}
