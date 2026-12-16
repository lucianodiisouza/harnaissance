use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use harn::config::Config;
use harn::eval;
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
        /// Agent profile to use (`[agents.<name>]` in harn.toml).
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
    },
    /// Replay a versioned suite of tasks and report attempts, tokens and cost.
    Eval {
        /// Suite file. Defaults to `evals/suite.toml`.
        #[arg(long, value_name = "PATH")]
        suite: Option<String>,
        /// Run only this case (repeatable). Defaults to every case.
        #[arg(long = "case", value_name = "NAME")]
        case: Vec<String>,
        /// Override `max_attempts` from harn.toml.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_attempts: Option<u32>,
        /// Keep each case's worktree and branch after it finishes.
        #[arg(long)]
        keep: bool,
        /// Override `review.enabled` from harn.toml for this run.
        #[arg(long, value_name = "BOOL")]
        review: Option<bool>,
        /// Run every case once per route (an agent profile), repeatable, and
        /// compare them.
        #[arg(long = "route", value_name = "NAME")]
        route: Vec<String>,
        /// Run each case this many times and report the mean and spread.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..), default_value_t = 1)]
        repeat: u32,
        /// Write eval cases generated from the merged `harn:` commits in git
        /// history instead of running a suite.
        #[arg(long)]
        from_history: bool,
        /// With --from-history: use only the newest N cases.
        #[arg(long, value_name = "N", requires = "from_history", value_parser = clap::value_parser!(u32).range(1..))]
        limit: Option<u32>,
        /// With --from-history: where to write the suite (default evals/history.toml).
        #[arg(long, value_name = "PATH", requires = "from_history")]
        out: Option<String>,
        /// With --from-history: keep only cases whose proof fails on the base
        /// and passes on the commit (runs cargo; slow).
        #[arg(long, requires = "from_history")]
        verify: bool,
        /// Compare two result files (a name under .harn/evals, or a path):
        /// per case and metric, is B better, worse or noise against A.
        #[arg(
            long,
            num_args = 2,
            value_names = ["A", "B"],
            conflicts_with_all = ["suite", "case", "max_attempts", "keep", "review", "route"]
        )]
        compare: Option<Vec<String>>,
        /// With --compare, print the comparison as JSON.
        #[arg(long, requires = "compare")]
        json: bool,
        /// Report whether landed cards stuck: reverts, follow-up fixes, review
        /// rounds and cost. Runs nothing.
        #[arg(
            long,
            conflicts_with_all = ["suite", "case", "max_attempts", "keep", "review", "route", "compare", "from_history"]
        )]
        outcomes: bool,
        /// With --outcomes, days after landing a revert or fix still counts.
        #[arg(long, requires = "outcomes", value_name = "N", default_value_t = 7)]
        days: u64,
    },
    /// Build or update the repository's hash index.
    Index,
    /// Hooks called by the agent CLI, not by people.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// Serve the board: HTTP API plus a worker that runs Ready tasks.
    Serve {
        /// Address to listen on.
        #[arg(long, default_value = "127.0.0.1:7778")]
        addr: String,
        /// Serve the built web app from this directory (e.g. web/dist).
        #[arg(long, value_name = "DIR")]
        web: Option<std::path::PathBuf>,
        /// Allow binding to a non-loopback address despite having no
        /// authentication yet. Logs a loud warning on every start.
        #[arg(long)]
        insecure_no_auth: bool,
    },
    /// Swap the installed `current` version back to `previous` and restart
    /// the service. Fails when there is no previous version.
    Rollback,
    /// Install or remove `harn serve` as an OS-managed background service.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
}

#[derive(Subcommand)]
enum HookAction {
    /// Claude Code's `PermissionRequest` hook: reads the request on stdin,
    /// prints the allow decision only when the approver approves.
    Permission,
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Write the launchd/systemd unit and start it now and on login/boot.
    Install,
    /// Stop the service and remove its unit file.
    Uninstall,
}

/// Overrides `config.review.enabled` when `review` is set, leaving it
/// untouched otherwise.
fn apply_review_override(config: &mut Config, review: Option<bool>) {
    if let Some(enabled) = review {
        config.review.enabled = enabled;
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            task,
            max_attempts,
            base,
            agent,
        } => {
            let cwd = std::env::current_dir()?;
            let root = harn::git::repo_root(&cwd)?;
            let mut config = Config::load(&root)?;
            if let Some(a) = agent {
                config = config.for_agent(&a)?;
            }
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
        Command::Eval {
            suite,
            case,
            max_attempts,
            keep,
            review,
            route,
            repeat,
            compare,
            json,
            from_history,
            limit,
            out,
            verify,
            outcomes,
            days,
        } => {
            let cwd = std::env::current_dir()?;
            if from_history {
                let limit = limit.map(|n| n as usize);
                print!(
                    "{}",
                    harn::history::run(&cwd, limit, out.as_deref(), verify)?
                );
                return Ok(());
            }
            if outcomes {
                let root = harn::git::repo_root(&cwd)?;
                let tasks = harn::board::Board::open(&root).list()?;
                let now = harn::runlog::now_ms() as u64;
                let rows = harn::outcomes::rows(&root, &tasks, days, now);
                print!(
                    "{}",
                    harn::outcomes::render(&harn::outcomes::report(rows, days))
                );
                return Ok(());
            }
            if let Some(files) = compare {
                let root = harn::git::repo_root(&cwd).unwrap_or_else(|_| cwd.clone());
                let c = harn::compare::compare(&root, &files[0], &files[1])?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&c)?);
                } else {
                    print!("{}", harn::compare::render(&c));
                }
                if c.worse {
                    std::process::exit(2);
                }
                return Ok(());
            }
            let root = harn::git::repo_root(&cwd)?;
            let mut config = Config::load(&root)?;
            if let Some(n) = max_attempts {
                config.max_attempts = n;
            }
            apply_review_override(&mut config, review);
            let suite_path = suite.unwrap_or_else(|| eval::DEFAULT_SUITE.to_string());
            let resolved = harn::bench::resolve_suite(&root, &suite_path);
            let text = std::fs::read_to_string(&resolved)
                .with_context(|| resolved.display().to_string())?;
            if harn::bench::is_bench(&text) {
                let cases =
                    harn::bench::parse(&text).with_context(|| resolved.display().to_string())?;
                let selected = harn::bench::filter(&cases, &case)?;
                let name = resolved
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let summary =
                    harn::bench::run_suite_repeated(&cwd, &name, &selected, &config, 0.0, repeat)?;
                print!("{}", harn::bench::render(&summary));
                if !summary.all_passed() {
                    std::process::exit(1);
                }
                return Ok(());
            }
            let cases = eval::load(&resolved)?;
            let selected = eval::filter(&cases, &case)?;
            let summary = eval::run_suite_routes(&cwd, &selected, &config, keep, &route, repeat)?;
            print!("{}", eval::render(&summary));
            if !summary.all_passed() {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Hook {
            action: HookAction::Permission,
        } => {
            // Always exit 0: no output leaves the call denied.
            let mut input = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            if let Some(out) = harn::approver::hook_permission(&input) {
                println!("{out}");
            }
            Ok(())
        }
        Command::Index => {
            let cwd = std::env::current_dir()?;
            let root = harn::git::repo_root(&cwd)?;
            let (_, stats) = harn::index::update(&root)?;
            println!(
                "{} files indexed, {} re-read, {} symbols -> {} ({})",
                stats.files,
                stats.reread,
                stats.symbols,
                harn::index::index_path(&root).display(),
                harn::index::md_path(&root).display()
            );
            Ok(())
        }
        Command::Serve {
            addr,
            web,
            insecure_no_auth,
        } => {
            // Checks and agents inherit this PATH; launchd's has no cargo.
            let path = std::env::var_os("PATH");
            let cargo = harn::update::find_cargo();
            if let Some(p) = harn::update::path_with_cargo(path.as_deref(), cargo.as_deref()) {
                eprintln!(
                    "harn serve: cargo was not on PATH, using {}",
                    cargo.unwrap().display()
                );
                std::env::set_var("PATH", p);
            }
            // An installed version carries its own web app next to the binary.
            let web = web.or_else(|| {
                let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
                let dist = exe.parent()?.join("web/dist");
                dist.is_dir().then_some(dist)
            });
            harn::serve::serve(&addr, harn::projects::home(), web, insecure_no_auth)
        }
        Command::Rollback => {
            let home = harn::projects::home();
            let harn::versions::Outcome::Swapped { version } = harn::versions::rollback(&home)?
            else {
                unreachable!("rollback only swaps or fails");
            };
            println!("Rolled back to {version}.");
            if harn::service::restart(&harn::service::user_home()?)? {
                println!("harn service restarted.");
            } else {
                println!("No harn service is installed: restart `harn serve` to use it.");
            }
            Ok(())
        }
        Command::Service { action } => {
            let user_home = harn::service::user_home()?;
            match action {
                ServiceAction::Install => {
                    harn::service::install(&user_home, &harn::projects::home())?;
                    println!("harn service installed and started.");
                }
                ServiceAction::Uninstall => {
                    harn::service::uninstall(&user_home)?;
                    println!("harn service stopped and removed.");
                }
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
        } = cli.command
        else {
            panic!("expected Run");
        };
        assert_eq!(task, "do it");
        assert_eq!(max_attempts, None);
    }

    #[test]
    fn base_is_optional_and_parsed() {
        let cli = parse(&["harn", "run", "do it"]).unwrap();
        let Command::Run { base, .. } = cli.command else {
            panic!("expected Run");
        };
        assert_eq!(base, None);

        let cli = parse(&["harn", "run", "do it", "--base", "main"]).unwrap();
        let Command::Run { base, .. } = cli.command else {
            panic!("expected Run");
        };
        assert_eq!(base, Some("main".to_string()));
    }

    #[test]
    fn max_attempts_flag_is_parsed() {
        let cli = parse(&["harn", "run", "do it", "--max-attempts", "5"]).unwrap();
        let Command::Run { max_attempts, .. } = cli.command else {
            panic!("expected Run");
        };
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
                    Command::Eval { .. }
                    | Command::Index
                    | Command::Hook { .. }
                    | Command::Serve { .. }
                    | Command::Rollback
                    | Command::Service { .. } => None,
                })
                .unwrap(),
            Some(1)
        );
    }

    #[test]
    fn eval_defaults_to_no_suite_override_and_all_cases() {
        let cli = parse(&["harn", "eval"]).unwrap();
        let Command::Eval {
            suite,
            case,
            max_attempts,
            keep,
            review,
            route,
            repeat,
            ..
        } = cli.command
        else {
            panic!("expected Eval");
        };
        assert_eq!(repeat, 1);
        assert_eq!(suite, None);
        assert!(case.is_empty());
        assert_eq!(max_attempts, None);
        assert!(!keep);
        assert_eq!(review, None);
        assert!(route.is_empty());
    }

    #[test]
    fn eval_history_flags_are_parsed() {
        let cli = parse(&[
            "harn",
            "eval",
            "--from-history",
            "--limit",
            "5",
            "--out",
            "h.toml",
            "--verify",
        ])
        .unwrap();
        let Command::Eval {
            from_history,
            limit,
            out,
            verify,
            ..
        } = cli.command
        else {
            panic!("expected Eval");
        };
        assert!(from_history && verify);
        assert_eq!(limit, Some(5));
        assert_eq!(out, Some("h.toml".to_string()));
        assert!(parse(&["harn", "eval", "--limit", "5"]).is_err());
        assert!(parse(&["harn", "eval", "--out", "x"]).is_err());
        assert!(parse(&["harn", "eval", "--verify"]).is_err());
        assert!(parse(&["harn", "eval", "--from-history", "--limit", "0"]).is_err());
    }

    #[test]
    fn eval_outcomes_flags_are_parsed() {
        let cli = parse(&["harn", "eval", "--outcomes", "--days", "14"]).unwrap();
        let Command::Eval { outcomes, days, .. } = cli.command else {
            panic!("expected Eval");
        };
        assert!(outcomes);
        assert_eq!(days, 14);
        let cli = parse(&["harn", "eval", "--outcomes"]).unwrap();
        let Command::Eval { days, .. } = cli.command else {
            panic!("expected Eval");
        };
        assert_eq!(days, 7);
        assert!(parse(&["harn", "eval", "--days", "3"]).is_err());
        assert!(parse(&["harn", "eval", "--outcomes", "--suite", "x"]).is_err());
    }

    #[test]
    fn eval_flags_are_parsed() {
        let cli = parse(&[
            "harn",
            "eval",
            "--suite",
            "evals/other.toml",
            "--case",
            "a",
            "--case",
            "b",
            "--max-attempts",
            "2",
            "--keep",
            "--review",
            "true",
            "--route",
            "a",
            "--route",
            "b",
            "--repeat",
            "3",
        ])
        .unwrap();
        let Command::Eval {
            suite,
            case,
            max_attempts,
            keep,
            review,
            route,
            repeat,
            ..
        } = cli.command
        else {
            panic!("expected Eval");
        };
        assert_eq!(suite, Some("evals/other.toml".to_string()));
        assert_eq!(case, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(max_attempts, Some(2));
        assert!(keep);
        assert_eq!(review, Some(true));
        assert_eq!(route, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(repeat, 3);
        assert!(parse(&["harn", "eval", "--repeat", "0"]).is_err());
    }

    #[test]
    fn eval_takes_a_suite_name() {
        let cli = parse(&["harn", "eval", "--suite", "bench"]).unwrap();
        let Command::Eval { suite, .. } = cli.command else {
            panic!("expected Eval");
        };
        assert_eq!(suite, Some("bench".to_string()));
    }

    #[test]
    fn rollback_takes_no_arguments() {
        assert!(matches!(
            parse(&["harn", "rollback"]).unwrap().command,
            Command::Rollback
        ));
        assert!(parse(&["harn", "rollback", "x"]).is_err());
    }

    #[test]
    fn review_flag_overrides_config_when_applied() {
        let mut config = Config::default();
        assert!(!config.review.enabled);
        apply_review_override(&mut config, Some(true));
        assert!(config.review.enabled);

        let mut config = Config::default();
        config.review.enabled = true;
        apply_review_override(&mut config, None);
        assert!(config.review.enabled, "untouched when the flag is absent");
    }
}
