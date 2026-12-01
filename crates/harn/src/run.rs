//! `harn run "task"`: worktree, context, agent, checks, retry, commit, log.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;
use serde_json::json;

use crate::agent::{self, ToolCall, Usage};
use crate::checks;
use crate::config::Config;
use crate::context;
use crate::git;
use crate::index;
use crate::runlog::RunLog;
use crate::slug::slugify;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Checks passed; the result is committed on the branch.
    Passed,
    /// Out of attempts; the last changes are left uncommitted in the worktree.
    Failed,
    /// The agent itself reported an error (not logged in, crashed…).
    AgentError,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub status: Status,
    pub task: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub base: String,
    pub attempts: u32,
    pub commits: Vec<String>,
    pub usage: Usage,
    pub cost_usd: f64,
    /// Every tool call made across all attempts, in order.
    pub tools: Vec<ToolCall>,
    pub log: PathBuf,
    /// The agent's error message, for `AgentError`.
    pub error: Option<String>,
}

pub fn system_prompt(branch: &str, cfg: &Config, ctx: &str) -> String {
    let checks: String = cfg.checks.iter().map(|c| format!("- `{c}`\n")).collect();
    format!(
        "You are running under harn (Harnaissance), an orchestrator for coding agents.\n\
         You work in a git worktree on branch `{branch}`; stay inside the current directory.\n\
         Do not commit, push or switch branches: harn runs the checks and commits when they pass.\n\
         The task is done when all of these commands succeed:\n{checks}\
         Keep changes minimal and focused on the task.\n\
         Do not run that list yourself before stopping: harn runs it as soon as you stop \
         and sends you only the errors, and formatting is applied automatically. A quick \
         `cargo build` or one targeted test while you work is fine.\n\
         Make independent edits in the same turn instead of one per turn.\n\
         The context below has a map of the repository (`.harn/index.md`: every file with \
         its symbols) and the full current contents of each `<file>` entry. Do not read \
         those entries again, and use the map instead of exploring with ls, find or grep. \
         Open other files only when you need their contents.\n\n\
         Repository context:\n{ctx}"
    )
}

pub fn retry_prompt(feedback: &str) -> String {
    format!(
        "The checks failed. Fix the problems below (only the relevant errors are shown), \
         then stop.\n\n{feedback}"
    )
}

fn commit_message(task: &str, attempt: u32, log: &Path) -> String {
    let mut title: String = task.lines().next().unwrap_or("").chars().take(64).collect();
    if title.len() < task.lines().next().unwrap_or("").len() {
        title.push('…');
    }
    let log_name = log
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("harn: {title}\n\nTask: {task}\n\nHarn-Attempt: {attempt}\nHarn-Run: {log_name}\n")
}

/// Where a run lives, known as soon as its worktree and log exist.
#[derive(Debug, Clone)]
pub struct Started {
    pub branch: String,
    pub worktree: PathBuf,
    pub base: String,
    pub log: PathBuf,
}

/// Runs `task` in the repo containing `cwd`. `base` is the revision the task
/// branch starts from (defaults to HEAD when `None`). Progress goes to stderr.
pub fn run(cwd: &Path, task: &str, cfg: &Config, base: Option<&str>) -> Result<Summary> {
    run_observed(cwd, task, cfg, base, &mut |_| {})
}

/// Like [`run`], calling `on_start` once the branch and run log exist, so a
/// caller (the board) can link to the run while it happens.
pub fn run_observed(
    cwd: &Path,
    task: &str,
    cfg: &Config,
    base: Option<&str>,
    on_start: &mut dyn FnMut(&Started),
) -> Result<Summary> {
    let root = git::repo_root(cwd)?;
    let base = git::resolve_rev(&root, base.unwrap_or("HEAD"))?;
    // The branch is named after the first line, the task's title.
    let slug = slugify(task.lines().next().unwrap_or(task));
    let wt = git::create_worktree(&root, &slug, &base)?;
    let mut log = RunLog::create(&root, &slug)?;
    on_start(&Started {
        branch: wt.branch.clone(),
        worktree: wt.path.clone(),
        base: wt.base.clone(),
        log: log.path.clone(),
    });
    index::update(&wt.path)?;
    let map_bytes = std::fs::metadata(index::md_path(&wt.path))
        .map(|m| m.len())
        .unwrap_or(0);
    let ctx = context::build(&wt.path, task);
    eprintln!("harn: branch {} in {}", wt.branch, wt.path.display());
    if !ctx.files.is_empty() {
        let names: Vec<String> = ctx.files.iter().map(|p| p.display().to_string()).collect();
        eprintln!("harn: context {}", names.join(", "));
    }
    log.event(
        "run_start",
        &json!({
            "task": task,
            "branch": wt.branch,
            "base": wt.base,
            "worktree": wt.path,
            "context_files": ctx.files,
            "context_bytes": ctx.text.len(),
            "index_md_bytes": map_bytes,
            "checks": cfg.checks,
            "max_attempts": cfg.max_attempts,
            "agent": { "command": cfg.agent.command, "model": cfg.agent.model },
        }),
    )?;

    let system = system_prompt(&wt.branch, cfg, &ctx.text);
    let mut summary = Summary {
        status: Status::Failed,
        task: task.to_string(),
        branch: wt.branch.clone(),
        worktree: wt.path.clone(),
        base: wt.base.clone(),
        attempts: 0,
        commits: Vec::new(),
        usage: Usage::default(),
        cost_usd: 0.0,
        tools: Vec::new(),
        log: log.path.clone(),
        error: None,
    };
    let mut prompt = task.to_string();
    let mut session: Option<String> = None;

    for attempt in 1..=cfg.max_attempts {
        summary.attempts = attempt;
        eprintln!(
            "harn: attempt {attempt}/{}: running {}",
            cfg.max_attempts, cfg.agent.command
        );
        let req = agent::Request {
            prompt: &prompt,
            // The first call carries the context; resumed sessions already have it.
            system: if session.is_none() { &system } else { "" },
            resume: session.as_deref(),
        };
        // The feed goes to stderr and, line by line, to the run log, so a
        // dashboard can follow the run while it happens.
        let res = agent::run(&wt.path, &cfg.agent, &req, &mut |line| {
            eprintln!("{line}");
            let _ = log.event(
                "feed",
                &json!({ "attempt": attempt, "line": line.trim_start() }),
            );
        })?;
        summary.usage.add(&res.usage);
        summary.cost_usd += res.total_cost_usd;
        summary.tools.extend(res.tools.iter().cloned());
        if res.session_id.is_some() {
            session = res.session_id.clone();
        }
        if res.is_error {
            summary.status = Status::AgentError;
            summary.error = Some(res.result.clone());
            log.event(
                "attempt",
                &json!({ "n": attempt, "agent": res, "checks": [] }),
            )?;
            break;
        }

        let fixes = checks::run_fixes(&wt.path, &cfg.fixes)?;
        eprintln!("harn: attempt {attempt}: checking");
        let results = checks::run_all(&wt.path, &cfg.checks)?;
        let passed = results.iter().all(|r| r.ok);
        let mut commit = None;
        if passed && git::has_changes(&wt.path)? {
            commit = Some(git::commit_all(
                &wt.path,
                &commit_message(task, attempt, &log.path),
            )?);
        }
        log.event(
            "attempt",
            &json!({ "n": attempt, "agent": res, "fixes": fixes, "checks": results, "passed": passed, "commit": commit }),
        )?;
        if let Some(c) = commit {
            summary.commits.push(c);
        }
        if passed {
            summary.status = Status::Passed;
            break;
        }
        let feedback = checks::feedback(&results);
        eprintln!(
            "harn: attempt {attempt}: checks failed ({} bytes of errors)",
            feedback.len()
        );
        prompt = retry_prompt(&feedback);
    }

    log.event("run_end", &summary)?;
    Ok(summary)
}

/// Tool call counts by name across all attempts, most used first, e.g.
/// `Bash 8, Read 5, Edit 4 (2 failed)`.
fn tool_summary(tools: &[ToolCall]) -> String {
    let mut counts: HashMap<&str, (u32, u32)> = HashMap::new();
    for t in tools {
        let e = counts.entry(t.name.as_str()).or_default();
        e.0 += 1;
        if t.is_error {
            e.1 += 1;
        }
    }
    let mut counts: Vec<(&str, u32, u32)> =
        counts.into_iter().map(|(n, (c, f))| (n, c, f)).collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    counts
        .into_iter()
        .map(|(name, count, failed)| {
            if failed > 0 {
                format!("{name} {count} ({failed} failed)")
            } else {
                format!("{name} {count}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Human-readable summary printed at the end of a run.
pub fn render(s: &Summary) -> String {
    let status = match s.status {
        Status::Passed => "passed",
        Status::Failed => "failed",
        Status::AgentError => "agent error",
    };
    let mut out = format!(
        "status:   {status}\nattempts: {}\ntokens:   {} (in {}, out {}, cache write {}, cache read {})\ncost:     ${:.4}\nbranch:   {}\nworktree: {}\n",
        s.attempts,
        s.usage.total(),
        s.usage.input_tokens,
        s.usage.output_tokens,
        s.usage.cache_creation_input_tokens,
        s.usage.cache_read_input_tokens,
        s.cost_usd,
        s.branch,
        s.worktree.display(),
    );
    for c in &s.commits {
        out.push_str(&format!("commit:   {}\n", &c[..c.len().min(12)]));
    }
    if !s.tools.is_empty() {
        out.push_str(&format!("tools:    {}\n", tool_summary(&s.tools)));
    }
    if let Some(e) = &s.error {
        out.push_str(&format!("error:    {e}\n"));
    }
    out.push_str(&format!("log:      {}\n", s.log.display()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_message_has_title_and_trailers() {
        let m = commit_message(
            "add a flag",
            2,
            Path::new("/x/.harn/runs/1-add-a-flag.jsonl"),
        );
        assert!(m.starts_with("harn: add a flag\n\nTask: add a flag\n"));
        assert!(m.contains("Harn-Attempt: 2\nHarn-Run: 1-add-a-flag.jsonl"));
        let long = "x".repeat(100);
        assert!(commit_message(&long, 1, Path::new("l"))
            .lines()
            .next()
            .unwrap()
            .ends_with('…'));
    }

    #[test]
    fn system_prompt_lists_checks() {
        let p = system_prompt("harn/x", &Config::default(), "CTX");
        assert!(p.contains("- `cargo test`\n"));
        assert!(p.contains("branch `harn/x`"));
        assert!(p.contains("Do not run that list yourself"));
        assert!(p.ends_with("CTX"));
    }

    #[test]
    fn render_lists_tool_counts_most_used_first() {
        let tool = |name: &str, is_error: bool| ToolCall {
            turn: 0,
            name: name.into(),
            detail: String::new(),
            is_error,
        };
        let s = Summary {
            status: Status::Passed,
            task: "t".into(),
            branch: "harn/t".into(),
            worktree: PathBuf::from("/wt"),
            base: "main".into(),
            attempts: 1,
            commits: Vec::new(),
            usage: Usage::default(),
            cost_usd: 0.0,
            tools: vec![tool("Bash", false), tool("Edit", true), tool("Bash", false)],
            log: PathBuf::from("/log.jsonl"),
            error: None,
        };
        assert!(render(&s).contains("tools:    Bash 2, Edit 1 (1 failed)\n"));
        assert!(!render(&Summary {
            tools: Vec::new(),
            ..s
        })
        .contains("tools:"));
    }
}
