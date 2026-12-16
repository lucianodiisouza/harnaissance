//! The planner agent: reads the repository (without editing it) and turns a
//! rough card into a task a coding agent can finish in one go, splitting big
//! requests into subtasks.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent::{self, AgentResult};
use crate::assistant::{parse_ask, Question};
use crate::config::Config;
use crate::context;
use crate::index;
use crate::runlog::RunLog;
use crate::slug::slugify;

pub const PLAN_MARKER: &str = "PLAN:";
pub use crate::assistant::ASK_MARKER;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlannedTask {
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// A profile name from the project's config, if one fits.
    #[serde(default)]
    pub agent: Option<String>,
    /// Indices into `Plan::subtasks` (not including the main task) of
    /// earlier subtasks this one needs the code of before it can run.
    #[serde(default)]
    pub depends_on: Vec<usize>,
    /// Numbers of existing cards on the board (not subtasks of this split)
    /// whose output the main task needs. Only honored on `Plan::task`.
    #[serde(default)]
    pub depends_on_cards: Vec<u64>,
    /// Repo-relative file or folder paths this task is expected to change.
    /// Kept short and specific: named files over whole directories.
    #[serde(default)]
    pub touches: Vec<String>,
    /// Id of the group project this subtask belongs to. Absent means the
    /// planning card's own project. Only honored on `Plan::subtasks`.
    #[serde(default)]
    pub project: Option<String>,
}

/// An existing card on the board, shown to the planner so it can propose a
/// cross-card dependency by number.
pub struct OtherCard {
    pub number: u64,
    pub title: String,
    pub column: String,
    pub goal: String,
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

/// What the planner came back with.
pub enum PlanResult {
    Plan(Outcome),
    /// The brief does not answer a decision: questions for the person.
    Ask {
        questions: Vec<Question>,
        agent: AgentResult,
        log: PathBuf,
    },
}

/// A readable reply: a plan (which wins) or questions.
pub enum Reply {
    Plan(Plan),
    Ask(Vec<Question>),
}

/// Reads the planner's final message: `PLAN:` first, then `ASK:`.
pub fn read_reply(text: &str) -> Option<Reply> {
    if let Some(p) =
        parse_marked::<Plan>(text, PLAN_MARKER).filter(|p| !p.task.title.trim().is_empty())
    {
        return Some(Reply::Plan(p));
    }
    let qs = parse_ask(text);
    (!qs.is_empty()).then_some(Reply::Ask(qs))
}

/// Resolves each subtask's `depends_on` indices to the real ids already
/// assigned to the subtasks (`created_ids[i]` is `subtasks[i]`'s id). An
/// out-of-range index is dropped rather than causing a panic. A subtask that
/// lists its own index meant the main card (the first step, which is not in
/// the array), so that becomes `main_id`; a card never depends on itself.
pub fn resolve_depends_on(
    subtasks: &[PlannedTask],
    created_ids: &[String],
    main_id: &str,
) -> Vec<Vec<String>> {
    subtasks
        .iter()
        .enumerate()
        .map(|(me, s)| {
            let mut out: Vec<String> = Vec::new();
            for &i in &s.depends_on {
                let id = if i == me {
                    main_id.to_string()
                } else if let Some(id) = created_ids.get(i) {
                    id.clone()
                } else {
                    continue;
                };
                if id != created_ids[me] && !out.contains(&id) {
                    out.push(id);
                }
            }
            out
        })
        .collect()
}

/// Reads the JSON object after the last `marker` in `text` that is followed
/// by one. See [`find_marked`].
pub fn parse_marked<T: for<'de> Deserialize<'de>>(text: &str, marker: &str) -> Option<T> {
    find_marked(text, marker, '{').map(|(_, v)| v)
}

/// Finds the last `marker` in `text` whose JSON value (starting at the next
/// `open`, `{` or `[`) reads as a `T`, and returns the marker's byte offset
/// with the value. Markers that start a line are tried first, then the rest,
/// each from last to first: an agent's answer can quote its own marker (a
/// plan about the `PLAN:` line, a review of the `VERDICT:` parser), and that
/// quote must not hide the real line.
pub fn find_marked<T: for<'de> Deserialize<'de>>(
    text: &str,
    marker: &str,
    open: char,
) -> Option<(usize, T)> {
    let mut at: Vec<usize> = text.match_indices(marker).map(|(i, _)| i).collect();
    at.reverse();
    let starts_line = |i: usize| {
        let before = text[..i].trim_end_matches([' ', '\t']);
        before.is_empty() || before.ends_with('\n')
    };
    let (first, rest): (Vec<usize>, Vec<usize>) = at.into_iter().partition(|&i| starts_line(i));
    first.into_iter().chain(rest).find_map(|i| {
        let after = &text[i + marker.len()..];
        let a = after.find(open)?;
        let v = serde_json::Deserializer::from_str(&after[a..])
            .into_iter::<T>()
            .next()?
            .ok()?;
        Some((i, v))
    })
}

pub fn system_prompt(
    cfg: &Config,
    profiles: &[(String, String)],
    ctx: &str,
    other_cards: &[OtherCard],
    siblings: &[(String, String)],
) -> String {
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
    let cards: String = if other_cards.is_empty() {
        "none\n".into()
    } else {
        other_cards
            .iter()
            .map(|c| format!("- #{} {} ({}) — {}\n", c.number, c.title, c.column, c.goal))
            .collect()
    };
    let projects: String = if siblings.is_empty() {
        String::new()
    } else {
        let list: String = siblings
            .iter()
            .map(|(id, name)| format!("- `{id}`: {name}\n"))
            .collect();
        format!(
            "This card's project is in a group. Projects in the group:\n{list}\
             - A subtask may set \"project\" to one of these ids to be created on that \
             project's board (one card per repo); leave it null for this card's own \
             project. \"depends_on\" still works across projects: use it when a subtask \
             needs the code of an earlier subtask, even one in another repo.\n"
        )
    };
    let setup = if cfg.checks.is_empty() {
        "- This project has no checks yet. Subtask 0 must be the checks setup card (or the \
         main task, when the plan is a single card): it picks the stack's build, lint and \
         test commands and writes them as `checks` (and `fixes` if the stack has a \
         formatter) in harn.toml. Every other subtask lists it in \"depends_on\".\n"
    } else {
        ""
    };
    let assumed = if cfg.chat.ask == crate::config::AskMode::Always {
        "- The person wants to review open decisions: list in the spec's Context each open \
         decision you assumed, so they can correct it.\n"
    } else {
        ""
    };
    format!(
        "You are running under harn (Harnaissance), an orchestrator for coding agents.\n\
         {role}\n\n\
         The coding agent works in a fresh branch, sees the repository map and the files \
         the task names, and is done when these checks pass:\n{checks}\n\
         The context may include the project brief: what the person already decided. Read it \
         before planning; its decisions are settled, so do not contradict them or ask again \
         about anything it answers. Anything it marks as a placeholder is still open.\n\
         Agent profiles it can be given:\n{agents}\n\
         Other cards already on this board:\n{cards}\n\
         {projects}\
         Write the task for it:\n\
         - title: one imperative line, under 70 characters.\n\
         - body: the spec, written as described below.\n\
         - Split into subtasks only when one agent run cannot reasonably do it all; each \
         subtask must pass the checks on its own. The main task is the first step.\n\
         - When a subtask needs code another subtask writes first, set its \"depends_on\" \
         to the 0-based indices of those earlier subtasks in the \"subtasks\" array (the \
         main task is not in that array and cannot be a dependency, and a subtask never \
         lists its own index); it will wait until they land. Leave it empty when subtasks are independent.\n\
         - When this card's own work needs the output of one of the other cards listed \
         above, set \"depends_on_cards\" to that card's number and explain it in the \
         spec's Context with \"Depends on #N because …\". Leave it empty otherwise.\n\
         - Set \"touches\" on the main task and on every subtask: a short, specific list \
         of the repo-relative files or folders it will change. Prefer naming files over \
         whole directories. Two cards on the board with overlapping \"touches\" never run \
         at the same time, so keep it accurate and keep it short.\n\
         {setup}{assumed}\
         - When the brief does not answer a decision that would change the plan, you may \
         end with one line {ASK_MARKER} followed by a JSON array of at most 5 questions \
         instead of {PLAN_MARKER}: {{\"id\": \"hosting\", \"text\": \"...\", \"why\": \"...\", \
         \"options\": [\"A\", \"B\"], \"suggested\": \"A\", \"multi\": false, \"free_text\": true}}. \
         The card waits for the person and you are run again with the answers. Ask only \
         what changes the plan, and never what the brief settles.\n\
         End your answer with one line: {PLAN_MARKER} followed by JSON \
         {{\"title\": \"...\", \"body\": \"...\", \"agent\": null, \"depends_on_cards\": [], \
         \"touches\": [], \"subtasks\": [{{\"title\": \"...\", \"body\": \"...\", \"agent\": null, \
         \"depends_on\": [], \"touches\": [], \"project\": null}}]}}.\n\n\
         {spec}\n\n\
         Repository context:\n{ctx}",
        spec = crate::board::SPEC_FORMAT,
        setup = setup,
        assumed = assumed,
    )
}

/// Plans `request` (a card's title and body) for the repo at `root`.
/// `cfg` should already be the planner's (see [`Config::for_agent`]).
pub fn plan(
    root: &Path,
    request: &str,
    cfg: &Config,
    profiles: &[(String, String)],
    other_cards: &[OtherCard],
    siblings: &[(String, String)],
    on_feed: &mut dyn FnMut(&str),
) -> Result<PlanResult> {
    let slug = format!(
        "plan-{}",
        slugify(request.lines().next().unwrap_or(request))
    );
    let mut log = RunLog::create(root, &slug)?;
    index::update(root)?;
    let memory = if cfg.memory.enabled {
        crate::memory::render(root, context::MAX_MEMORY_BYTES)
    } else {
        None
    };
    let ctx = context::build_brief(root, request, &[], &[], memory.as_deref(), Some(&cfg.brief));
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
    let system = system_prompt(cfg, profiles, &ctx.text, other_cards, siblings);
    let prompt = format!("Plan this request:\n\n{request}");
    let req = agent::Request {
        prompt: &prompt,
        system: &system,
        resume: None,
        approver: None,
    };
    let res = agent::run(root, &cfg.agent, &req, &mut |line| {
        on_feed(line);
        let _ = log.event(
            "feed",
            &json!({ "attempt": 1, "role": "planner", "line": line.trim_start() }),
        );
    })?;
    log.event("attempt", &json!({ "n": 1, "agent": res, "checks": [] }))?;
    let reply = if res.is_error {
        None
    } else {
        read_reply(&res.result)
    };
    let (status, plan) = match &reply {
        Some(Reply::Plan(p)) => ("passed", Some(p)),
        Some(Reply::Ask(_)) => ("waiting", None),
        None => ("failed", None),
    };
    let questions = match &reply {
        Some(Reply::Ask(q)) => Some(q),
        _ => None,
    };
    log.event(
        "run_end",
        &json!({ "status": status, "attempts": 1, "commits": [], "plan": plan, "questions": questions, "error": if reply.is_none() { Some(&res.result) } else { None } }),
    )?;
    if reply.is_none() {
        if let Some(reset) = agent::limit_hit(&res, crate::runlog::now_ms() as u64) {
            return Err(agent::LimitHit {
                reset,
                message: res.result.clone(),
            }
            .into());
        }
    }
    match reply {
        Some(Reply::Plan(plan)) => Ok(PlanResult::Plan(Outcome {
            plan,
            agent: res,
            log: log.path,
        })),
        Some(Reply::Ask(questions)) => Ok(PlanResult::Ask {
            questions,
            agent: res,
            log: log.path,
        }),
        None if res.is_error => bail!("planner error: {}", res.result),
        None => bail!("the planner did not end with a readable {PLAN_MARKER} line"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn always_asks_the_planner_to_list_assumed_decisions() {
        let mut cfg = Config::default();
        let base = system_prompt(&cfg, &[], "CTX", &[], &[]);
        assert!(!base.contains("each open decision you assumed"));
        cfg.chat.ask = crate::config::AskMode::Always;
        assert!(
            system_prompt(&cfg, &[], "CTX", &[], &[]).contains("each open decision you assumed")
        );
    }

    #[test]
    fn the_prompt_says_to_read_the_brief_first() {
        let p = system_prompt(&Config::default(), &[], "CTX", &[], &[]);
        assert!(p.contains("project brief") && p.contains("do not contradict"));
    }

    use super::*;

    #[test]
    fn prompt_offers_the_ask_line() {
        let p = system_prompt(&Config::default(), &[], "CTX", &[], &[]);
        assert!(p.contains("ASK:") && p.contains("instead of PLAN:"));
    }

    #[test]
    fn an_ask_only_reply_gives_ask() {
        let r = read_reply("hm\nASK: [{\"id\":\"a\",\"text\":\"Where?\"}]");
        assert!(matches!(r, Some(Reply::Ask(q)) if q.len() == 1 && q[0].id == "a"));
    }

    #[test]
    fn a_plan_quoting_ask_still_gives_plan() {
        let text = "ASK: [{\"id\":\"a\",\"text\":\"x\"}]\nPLAN: {\"title\": \"T\", \"body\": \"say ASK: [] to ask\"}";
        assert!(matches!(read_reply(text), Some(Reply::Plan(p)) if p.task.title == "T"));
    }

    #[test]
    fn a_malformed_ask_with_no_plan_is_unreadable() {
        assert!(read_reply("ASK: [oops").is_none());
        assert!(read_reply("ASK: []").is_none());
    }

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
    fn parses_a_plan_whose_text_mentions_the_marker() {
        // The body itself talks about `PLAN:`, so the last occurrence of
        // the marker is inside a JSON string, not the real line.
        let text = "I mention PLAN: in passing.\n\
                    PLAN: {\"title\": \"Ask\", \"body\": \"A reply with both markers uses `PLAN:` {x}.\", \
                    \"subtasks\": [{\"title\": \"Two\", \"body\": \"Parse PLAN: lines\"}]}\n";
        let p: Plan = parse_marked(text, PLAN_MARKER).unwrap();
        assert_eq!(p.task.title, "Ask");
        assert_eq!(p.subtasks.len(), 1);
        assert_eq!(p.subtasks[0].title, "Two");
        // A marker mid-line still works when it is the only one.
        let p: Plan = parse_marked("Done. PLAN: {\"title\": \"Y\"} ok", PLAN_MARKER).unwrap();
        assert_eq!(p.task.title, "Y");
    }

    #[test]
    fn resolves_depends_on_indices_to_ids() {
        let subtasks = vec![
            PlannedTask {
                title: "A".into(),
                ..Default::default()
            },
            PlannedTask {
                title: "B".into(),
                depends_on: vec![0],
                ..Default::default()
            },
            PlannedTask {
                title: "C".into(),
                depends_on: vec![0, 9],
                ..Default::default()
            },
            PlannedTask {
                title: "D".into(),
                depends_on: vec![3],
                ..Default::default()
            },
        ];
        let ids = vec![
            "id-a".to_string(),
            "id-b".to_string(),
            "id-c".to_string(),
            "id-d".to_string(),
        ];
        let resolved = resolve_depends_on(&subtasks, &ids, "main");
        assert_eq!(resolved[0], Vec::<String>::new());
        assert_eq!(resolved[1], vec!["id-a".to_string()]);
        assert_eq!(resolved[2], vec!["id-a".to_string()]);
        // Its own index meant the main card.
        assert_eq!(resolved[3], vec!["main".to_string()]);
    }

    #[test]
    fn prompt_lists_profiles_and_checks() {
        let cfg = Config::default().for_agent("planner").unwrap();
        let p = system_prompt(&cfg, &[("web".into(), "frontend".into())], "CTX", &[], &[]);
        assert!(p.contains("- `web`: frontend"));
        assert!(p.contains("- `cargo test`"));
        assert!(p.contains("planner"));
        assert!(p.ends_with("CTX"));
    }

    #[test]
    fn the_checks_setup_rule_appears_only_without_checks() {
        let mut cfg = Config::default().for_agent("planner").unwrap();
        assert!(!system_prompt(&cfg, &[], "CTX", &[], &[]).contains("checks setup card"));
        cfg.checks.clear();
        let p = system_prompt(&cfg, &[], "CTX", &[], &[]);
        assert!(p.contains("Subtask 0 must be the checks setup card"), "{p}");
    }

    #[test]
    fn prompt_lists_other_cards_and_the_plan_marker_field() {
        let cfg = Config::default().for_agent("planner").unwrap();
        let card = OtherCard {
            number: 11,
            title: "Run harn as a service".into(),
            column: "Done".into(),
            goal: "Let harn run unattended.".into(),
        };
        let p = system_prompt(&cfg, &[], "CTX", &[card], &[]);
        assert!(p.contains("#11 Run harn as a service (Done) — Let harn run unattended."));
        assert!(p.contains("\"depends_on_cards\": []"));
    }

    #[test]
    fn parses_subtasks_that_name_different_projects() {
        let text = "PLAN: {\"title\": \"Relay\", \"subtasks\": [\
                    {\"title\": \"Endpoint\", \"project\": \"relay\"}, \
                    {\"title\": \"Call it\", \"project\": \"app\", \"depends_on\": [0]}, \
                    {\"title\": \"Local\"}]}";
        let p: Plan = parse_marked(text, PLAN_MARKER).unwrap();
        assert_eq!(p.subtasks[0].project.as_deref(), Some("relay"));
        assert_eq!(p.subtasks[1].project.as_deref(), Some("app"));
        assert_eq!(p.subtasks[1].depends_on, vec![0]);
        assert_eq!(p.subtasks[2].project, None);
        assert_eq!(p.task.project, None);
    }

    #[test]
    fn prompt_lists_the_groups_sibling_projects() {
        let cfg = Config::default().for_agent("planner").unwrap();
        let sib = vec![("relay".to_string(), "Relay service".to_string())];
        let p = system_prompt(&cfg, &[], "CTX", &[], &sib);
        assert!(p.contains("- `relay`: Relay service"));
        assert!(p.contains("\"project\""));
        let alone = system_prompt(&cfg, &[], "CTX", &[], &[]);
        assert!(!alone.contains("in a group"));
    }
}
