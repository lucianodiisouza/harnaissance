//! The planner agent: reads the repository (without editing it) and turns a
//! rough card into a task a coding agent can finish in one go, splitting big
//! requests into subtasks.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent::{self, AgentResult};
use crate::config::Config;
use crate::context;
use crate::index;
use crate::runlog::RunLog;
use crate::slug::slugify;

pub const PLAN_MARKER: &str = "PLAN:";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlannedTask {
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// A profile name from the project's config, if one fits.
    #[serde(default)]
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(flatten)]
    pub task: PlannedTask,
    /// Further cards, in the order they should run, when the request is too
    /// big for one. Empty for most tasks.
    #[serde(default)]
    pub subtasks: Vec<PlannedTask>,
}

pub struct Outcome {
    pub plan: Plan,
    pub agent: AgentResult,
    pub log: PathBuf,
}

/// Reads the JSON after the last `marker` in `text`.
pub fn parse_marked<T: for<'de> Deserialize<'de>>(text: &str, marker: &str) -> Option<T> {
    let i = text.rfind(marker)?;
    let rest = &text[i + marker.len()..];
    let (a, b) = (rest.find('{')?, rest.rfind('}')?);
    if b <= a {
        return None;
    }
    serde_json::from_str(&rest[a..=b]).ok()
}

pub fn system_prompt(cfg: &Config, profiles: &[(String, String)], ctx: &str) -> String {
    let role = cfg.role.as_ref().map(|r| r.prompt.as_str()).unwrap_or("");
    let checks: String = cfg.checks.iter().map(|c| format!("- `{c}`\n")).collect();
    let agents: String = if profiles.is_empty() {
        "none; leave \"agent\" null".into()
    } else {
        profiles
            .iter()
            .map(|(n, d)| format!("- `{n}`: {d}\n"))
            .collect()
    };
    format!(
        "You are running under harn (Harnaissance), an orchestrator for coding agents.\n\
         {role}\n\n\
         The coding agent works in a fresh branch, sees the repository map and the files \
         the task names, and is done when these checks pass:\n{checks}\n\
         Agent profiles it can be given:\n{agents}\n\
         Write the task for it:\n\
         - title: one imperative line, under 70 characters.\n\
         - body: what to change and where (name files by repo-relative path so they are \
         put in its context), what done looks like, and what not to touch. Short.\n\
         - Split into subtasks only when one agent run cannot reasonably do it all; each \
         subtask must pass the checks on its own. The main task is the first step.\n\
         End your answer with one line: {PLAN_MARKER} followed by JSON \
         {{\"title\": \"...\", \"body\": \"...\", \"agent\": null, \"subtasks\": []}}.\n\n\
         Repository context:\n{ctx}"
    )
}

/// Plans `request` (a card's title and body) for the repo at `root`.
/// `cfg` should already be the planner's (see [`Config::for_agent`]).
pub fn plan(
    root: &Path,
    request: &str,
    cfg: &Config,
    profiles: &[(String, String)],
    on_feed: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    let slug = format!(
        "plan-{}",
        slugify(request.lines().next().unwrap_or(request))
    );
    let mut log = RunLog::create(root, &slug)?;
    index::update(root)?;
    let ctx = context::build(root, request);
    log.event(
        "run_start",
        &json!({
            "task": request,
            "branch": null,
            "role": "planner",
            "context_files": ctx.files,
            "max_attempts": 1,
            "agent": { "command": cfg.agent.command, "model": cfg.agent.model },
        }),
    )?;
    let system = system_prompt(cfg, profiles, &ctx.text);
    let prompt = format!("Plan this request:\n\n{request}");
    let req = agent::Request {
        prompt: &prompt,
        system: &system,
        resume: None,
    };
    let res = agent::run(root, &cfg.agent, &req, &mut |line| {
        on_feed(line);
        let _ = log.event(
            "feed",
            &json!({ "attempt": 1, "role": "planner", "line": line.trim_start() }),
        );
    })?;
    log.event("attempt", &json!({ "n": 1, "agent": res, "checks": [] }))?;
    let plan = if res.is_error {
        None
    } else {
        parse_marked::<Plan>(&res.result, PLAN_MARKER).filter(|p| !p.task.title.trim().is_empty())
    };
    let status = if plan.is_some() { "passed" } else { "failed" };
    log.event(
        "run_end",
        &json!({ "status": status, "attempts": 1, "commits": [], "plan": plan, "error": if plan.is_none() { Some(&res.result) } else { None } }),
    )?;
    match plan {
        Some(plan) => Ok(Outcome {
            plan,
            agent: res,
            log: log.path,
        }),
        None if res.is_error => bail!("planner error: {}", res.result),
        None => bail!("the planner did not end with a readable {PLAN_MARKER} line"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plan_with_subtasks() {
        let text = "Thinking...\nPLAN: {\"title\": \"Add X\", \"body\": \"In src/x.rs\", \"agent\": \"web\", \
                    \"subtasks\": [{\"title\": \"Test X\"}]}";
        let p: Plan = parse_marked(text, PLAN_MARKER).unwrap();
        assert_eq!(p.task.title, "Add X");
        assert_eq!(p.task.agent.as_deref(), Some("web"));
        assert_eq!(p.subtasks.len(), 1);
        assert_eq!(p.subtasks[0].body, "");
        assert!(parse_marked::<Plan>("nothing", PLAN_MARKER).is_none());
    }

    #[test]
    fn prompt_lists_profiles_and_checks() {
        let cfg = Config::default().for_agent("planner").unwrap();
        let p = system_prompt(&cfg, &[("web".into(), "frontend".into())], "CTX");
        assert!(p.contains("- `web`: frontend"));
        assert!(p.contains("- `cargo test`"));
        assert!(p.contains("planner"));
        assert!(p.ends_with("CTX"));
    }
}
