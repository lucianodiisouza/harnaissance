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
        /// Override `max_attempts` from harn.toml.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_attempts: Option<u32>,
        /// Start the task branch from this revision instead of HEAD.
        #[arg(long, value_name = "REV")]
        base: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            task,
            max_attempts,
            base,
        } => {
            let cwd = std::env::current_dir()?;
            let root = harn::git::repo_root(&cwd)?;
            let mut config = Config::load(&root)?;
            if let Some(n) = max_attempts {
                config.max_attempts = n;
            }
            let summary = run::run(&cwd, &task, &config, base.as_deref())?;
            print!("{}", run::render(&summary));
            if summary.status != Status::Passed {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(args)
    }

    #[test]
    fn max_attempts_is_optional() {
        let cli = parse(&["harn", "run", "do it"]).unwrap();
        let Command::Run {
            task, max_attempts, ..
        } = cli.command;
        assert_eq!(task, "do it");
        assert_eq!(max_attempts, None);
    }

    #[test]
    fn base_is_optional_and_parsed() {
        let cli = parse(&["harn", "run", "do it"]).unwrap();
        let Command::Run { base, .. } = cli.command;
        assert_eq!(base, None);

        let cli = parse(&["harn", "run", "do it", "--base", "main"]).unwrap();
        let Command::Run { base, .. } = cli.command;
        assert_eq!(base, Some("main".to_string()));
    }

    #[test]
    fn max_attempts_flag_is_parsed() {
        let cli = parse(&["harn", "run", "do it", "--max-attempts", "5"]).unwrap();
        let Command::Run { max_attempts, .. } = cli.command;
        assert_eq!(max_attempts, Some(5));
    }

    #[test]
    fn max_attempts_must_be_at_least_one() {
        assert!(parse(&["harn", "run", "do it", "--max-attempts", "0"]).is_err());
        assert!(parse(&["harn", "run", "do it", "--max-attempts", "-1"]).is_err());
        assert!(parse(&["harn", "run", "do it", "--max-attempts", "x"]).is_err());
        assert_eq!(
            parse(&["harn", "run", "do it", "--max-attempts", "1"])
                .map(|cli| match cli.command {
                    Command::Run { max_attempts, .. } => max_attempts,
                })
                .unwrap(),
            Some(1)
        );
    }
}
