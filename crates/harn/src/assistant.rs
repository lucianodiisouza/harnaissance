//! The project chat: a conversation with harn about one project's board.
//!
//! The assistant is the same `claude` CLI the cards use, run read-only in the
//! repository. It sees a snapshot of the board in its system prompt and acts
//! on it by ending its answer with an `ACTIONS:` line; the server carries
//! those out through the same routes the web app uses. It never edits code.
//! Each session keeps the CLI's session id, so a follow-up resumes it.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::board::{new_id, valid_id, ChatEntry, Column, Kind, Task};
use crate::config::{AskMode, Config, READ_ONLY_TOOLS};
use crate::runlog::now_ms;

pub const ACTIONS_MARKER: &str = "ACTIONS:";

/// One conversation with the project's assistant (`.harn/chat/<id>.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub project: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    /// The CLI's session, resumed by the next message.
    #[serde(default)]
    pub claude_session: Option<String>,
    /// The assistant is answering.
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    /// The one persistent session that carries the project's standing goal.
    #[serde(default)]
    pub is_goal: bool,
}

/// The most questions one `ask` keeps.
pub const MAX_QUESTIONS: usize = 5;

/// One clarifying question the assistant puts to the person.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Question {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    /// One of `options`.
    #[serde(default)]
    pub suggested: Option<String>,
    #[serde(default)]
    pub multi: bool,
    #[serde(default)]
    pub free_text: bool,
}

/// Something the assistant asks harn to do on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Action {
    /// Questions for the person, answered through the next message.
    Ask { questions: Vec<Question> },
    /// A new card, in Backlog unless `column` is `ready`.
    Create {
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        column: Option<Column>,
        /// 0 (P0, urgent) to 3 (P3, low); P2 when left out.
        #[serde(default)]
        priority: Option<u8>,
        /// `epic` groups cards and never runs; it must be in Backlog.
        #[serde(default)]
        kind: Option<Kind>,
        /// An existing card id, or the title of a card created earlier in the
        /// same answer.
        #[serde(default)]
        parent: Option<String>,
        /// Cards that must be Done first: ids or earlier titles.
        #[serde(default, rename = "dependsOn")]
        depends_on: Vec<String>,
    },
    /// Changes a Backlog, Ready or Failed card.
    Edit {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        priority: Option<u8>,
    },
    /// Between Backlog and Ready.
    Move { id: String, column: Column },
    /// Sends a Backlog card to the planner.
    Plan { id: String },
    /// Saves the confirmed scope as the project brief, through a card.
    Brief { content: String },
}

pub struct Sessions {
    dir: PathBuf,
}

impl Sessions {
    pub fn open(repo_root: &Path) -> Self {
        Self {
            dir: repo_root.join(crate::git::HARN_DIR).join("chat"),
        }
    }

    pub fn create(&self, project: &str, first: &str) -> Result<Session> {
        let now = now_ms() as u64;
        let line = first.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let mut title: String = line.trim().chars().take(60).collect();
        if line.trim().chars().count() > 60 {
            title.push('…');
        }
        let mut s = Session {
            id: new_id(),
            project: project.into(),
            title,
            created_at: now,
            updated_at: now,
            ..Session::default()
        };
        self.save(&mut s)?;
        Ok(s)
    }

    /// The project's one standing-goal session, creating it if none exists yet.
    pub fn goal(&self, project: &str) -> Result<Session> {
        if let Some(s) = self.list()?.into_iter().find(|s| s.is_goal) {
            return Ok(s);
        }
        let now = now_ms() as u64;
        let mut s = Session {
            id: new_id(),
            project: project.into(),
            title: "Standing goal".into(),
            created_at: now,
            updated_at: now,
            is_goal: true,
            ..Session::default()
        };
        self.save(&mut s)?;
        Ok(s)
    }

    /// Newest first.
    pub fn list(&self) -> Result<Vec<Session>> {
        let mut out: Vec<Session> = Vec::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                if let Ok(s) = serde_json::from_str(&std::fs::read_to_string(&path)?) {
                    out.push(s);
                }
            }
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<Session>> {
        if !valid_id(id) {
            return Ok(None);
        }
        match std::fs::read_to_string(self.dir.join(format!("{id}.json"))) {
            Ok(t) => Ok(Some(serde_json::from_str(&t)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, s: &mut Session) -> Result<()> {
        if !valid_id(&s.id) {
            bail!("invalid session id: {}", s.id);
        }
        std::fs::create_dir_all(&self.dir)?;
        s.updated_at = now_ms() as u64;
        let tmp = self.dir.join(format!(".{}.tmp", s.id));
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(&tmp, self.dir.join(format!("{}.json", s.id)))?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if valid_id(id) {
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.jsonl")));
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
        }
        Ok(())
    }

    pub fn post(&self, id: &str, entry: &ChatEntry) -> Result<()> {
        use std::io::Write;
        if !valid_id(id) {
            bail!("invalid session id: {id}");
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(format!("{id}.jsonl")))?;
        writeln!(f, "{}", serde_json::to_string(entry)?)?;
        Ok(())
    }

    pub fn entries(&self, id: &str) -> Result<Vec<ChatEntry>> {
        if !valid_id(id) {
            return Ok(Vec::new());
        }
        match std::fs::read_to_string(self.dir.join(format!("{id}.jsonl"))) {
            Ok(t) => Ok(t
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
}

/// The reply without its actions line, and the actions (empty if none or
/// unreadable).
pub fn split_reply(text: &str) -> (String, Vec<Action>) {
    let (i, items) =
        match crate::planner::find_marked::<Vec<serde_json::Value>>(text, ACTIONS_MARKER, '[') {
            Some(found) => found,
            None => match text.rfind(ACTIONS_MARKER) {
                Some(i) => (i, Vec::new()),
                None => return (text.trim().to_string(), Vec::new()),
            },
        };
    let actions = items
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Action>(v).ok())
        .filter_map(|a| match a {
            Action::Ask { questions } => {
                let questions = clean_questions(questions);
                (!questions.is_empty()).then_some(Action::Ask { questions })
            }
            other => Some(other),
        })
        .collect();
    (text[..i].trim().to_string(), actions)
}

/// The marker an agent ends its answer with to ask the person, followed by a
/// JSON array of questions.
pub const ASK_MARKER: &str = "ASK:";

/// The questions of the last readable `ASK:` line in `text` (see
/// [`crate::planner::find_marked`]), cleaned; empty when there is none.
pub fn parse_ask(text: &str) -> Vec<Question> {
    crate::planner::find_marked::<Vec<Question>>(text, ASK_MARKER, '[')
        .map(|(_, qs)| clean_questions(qs))
        .unwrap_or_default()
}

/// Keeps the usable questions: an id and a text, no repeated id, a suggestion
/// that is one of the options, at most `MAX_QUESTIONS`.
pub fn clean_questions(questions: Vec<Question>) -> Vec<Question> {
    let mut out: Vec<Question> = Vec::new();
    for mut q in questions {
        q.id = q.id.trim().to_string();
        q.text = q.text.trim().to_string();
        if q.id.is_empty() || q.text.is_empty() || out.iter().any(|o| o.id == q.id) {
            continue;
        }
        if q.suggested.as_ref().is_some_and(|s| !q.options.contains(s)) {
            q.suggested = None;
        }
        out.push(q);
        if out.len() == MAX_QUESTIONS {
            break;
        }
    }
    out
}

/// The assistant's agent config: the project's base agent, read-only.
pub fn agent_config(cfg: &Config) -> Config {
    let mut c = cfg.clone();
    c.agent.permission_mode = "default".into();
    c.agent.allowed_tools = READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect();
    // Only the tools it reads with: no subagents, no to-do lists, no
    // scheduling. `--allowedTools` only skips the prompts; this removes the rest.
    // Text deltas, so the chat shows the reply while it is written.
    let has = |c: &Config, f: &str| c.agent.extra_args.iter().any(|a| a == f);
    if !has(&c, "--tools") {
        c.agent
            .extra_args
            .extend(["--tools".into(), CHAT_TOOLS.into()]);
    }
    // Nor the person's MCP servers.
    if !has(&c, "--strict-mcp-config") {
        c.agent.extra_args.push("--strict-mcp-config".into());
    }
    if !has(&c, PARTIAL) {
        c.agent.extra_args.push(PARTIAL.into());
    }
    c
}

/// The built-in tools the chat may use at all.
const CHAT_TOOLS: &str = "Read,Grep,Glob,Bash";
const PARTIAL: &str = "--include-partial-messages";

/// What the chat shows of a reply still being written: the text before the
/// actions line, which the person never sees.
pub fn visible_draft(text: &str) -> &str {
    match text.find(ACTIONS_MARKER) {
        Some(i) => text[..i].trim_end(),
        None => {
            // A marker still arriving ("ACT") stays hidden too.
            let tail = text.rsplit('\n').next().unwrap_or("");
            if !tail.is_empty()
                && ACTIONS_MARKER.starts_with(tail.trim_start())
                && tail.trim_start().len() >= 2
            {
                text[..text.len() - tail.len()].trim_end()
            } else {
                text
            }
        }
    }
}

/// One line per card, grouped by column, for the system prompt.
pub fn board_snapshot(tasks: &[Task], live: &dyn Fn(&Task) -> Option<String>) -> String {
    let mut out = String::new();
    let order = [
        Column::Running,
        Column::Review,
        Column::Failed,
        Column::Ready,
        Column::Backlog,
        Column::Done,
    ];
    for col in order {
        let mut cards: Vec<&Task> = tasks.iter().filter(|t| t.column == col).collect();
        if col == Column::Done {
            cards.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
            cards.truncate(10);
        }
        out.push_str(&format!("\n## {} ({})\n", col_name(col), cards.len()));
        for t in cards {
            let epic = if t.is_epic() { " · epic" } else { "" };
            let mut line = format!(
                "- [{}] #{} P{} {}{epic}",
                t.id, t.number, t.priority, t.title
            );
            if let Some(a) = &t.agent {
                line.push_str(&format!(" · agent {a}"));
            }
            if t.attempts > 0 {
                line.push_str(&format!(" · {} attempts", t.attempts));
            }
            if t.cost_usd > 0.0 {
                line.push_str(&format!(" · ${:.2}", t.cost_usd));
            }
            if t.planning {
                line.push_str(" · the planner is writing its spec");
            }
            if let Some(r) = t.review.as_ref().filter(|_| col == Column::Review) {
                line.push_str(&format!(
                    " · reviewer: {}",
                    r["verdict"].as_str().unwrap_or("?")
                ));
            }
            if let Some(e) = t.error.as_ref().filter(|_| col == Column::Failed) {
                line.push_str(&format!(" · error: {}", one_line(e, 160)));
            }
            if col == Column::Running {
                if let Some(l) = live(t) {
                    line.push_str(&format!(" · now: {}", one_line(&l, 120)));
                }
            }
            if matches!(col, Column::Backlog | Column::Ready) && !t.body.is_empty() {
                line.push_str(&format!("\n  {}", one_line(&t.body, 200)));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

pub(crate) fn col_name(c: Column) -> &'static str {
    match c {
        Column::Backlog => "Backlog",
        Column::Ready => "Ready",
        Column::Running => "Running",
        Column::Review => "Review",
        Column::Failed => "Failed",
        Column::Done => "Done",
    }
}

fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

pub fn system_prompt(
    project: &str,
    cfg: &Config,
    max_parallel: u32,
    snapshot: &str,
    brief: Option<&str>,
    ask: AskMode,
) -> String {
    let ask_mode = match ask {
        AskMode::Auto => {
            "Ask only when open decisions would change the plan (stack, hosting, providers, \
             style, what content exists). Do not ask for scoped tasks or for things that can be \
             a placeholder. Ask in short rounds, the highest-impact questions first, each with a \
             suggestion and a one-line `why`. Stop asking as soon as no remaining answer would \
             change the plan; then end with a short scope summary and ask the person to confirm \
             before creating cards."
        }
        AskMode::Always => {
            "Ask first: before you create or plan any card, ask at least one round of short \
             questions with an `ask` action, each with a suggestion and a one-line `why`. Skip \
             it only when the request is trivially scoped or the brief already answers it. \
             Then end with a short scope summary and ask the person to confirm before creating \
             cards."
        }
        AskMode::Never => {
            "Do not ask questions: choose sensible defaults, use placeholders for what is \
             unknown, and say which defaults you chose in your answer. Never send an `ask` \
             action."
        }
    };
    let brief = match brief.filter(|b| !b.trim().is_empty()) {
        Some(b) => format!(
            "The project brief ({}) holds what the person already decided:\n<brief>\n{}\n</brief>\n\
             Check it before you ask anything: ask only about what it does not answer, never \
             again about what it settles, and treat anything it marks as a placeholder as \
             still open.\n",
            cfg.brief,
            b.trim_end()
        ),
        None => format!(
            "There is no project brief yet (it would live at {}).\n",
            cfg.brief
        ),
    };
    let checks: String = cfg.checks.iter().map(|c| format!("`{c}` ")).collect();
    let roles: String = if cfg.agents.is_empty() {
        "none".into()
    } else {
        cfg.agents
            .iter()
            .map(|(n, p)| format!("\n- `{n}`: {}", p.description))
            .collect()
    };
    let setup = if cfg.checks.is_empty() {
        "This project has no checks yet. The first card you write for new work must be a \
         checks setup card: it picks the stack's build, lint and test commands and writes \
         them as `checks` (and `fixes` if the stack has a formatter) in harn.toml. Every \
         other card in that answer lists the setup card in `dependsOn`, so no agent builds \
         on a project without checks.\n"
    } else {
        ""
    };
    format!(
        "You are harn, the orchestrator of coding agents for the project \"{project}\". You talk \
         with the person who runs it, about its board: what is running, what is stuck, what it \
         cost, and what to work on next. You read the repository to give good answers and \
         write good cards, but you never edit files: agents do the work through cards.\n\n\
         How the board works: Backlog holds drafts. Ready is the queue; up to {max_parallel} \
         agents take cards from its top, each in its own git worktree and branch, and the card \
         is done when these checks pass: {checks}. Running cards land in Review (the person \
         merges or sends it back) or Failed. The planner can turn a rough Backlog card into a \
         spec. Agent roles for cards: {roles}\n\n\
         To change the board, end your answer with one line: {ACTIONS_MARKER} followed by a \
         JSON array. Each item is one of:\n\
         {{\"do\": \"create\", \"title\": \"...\", \"body\": \"...\", \"agent\": null, \"column\": \"backlog\", \"priority\": 2, \"kind\": \"task\", \"parent\": null, \"dependsOn\": []}}\n\
         {{\"do\": \"edit\", \"id\": \"...\", \"title\": \"...\", \"body\": \"...\", \"agent\": \"...\", \"priority\": 1}}\n\
         {{\"do\": \"move\", \"id\": \"...\", \"column\": \"ready\"}}  (backlog or ready only)\n\
         {{\"do\": \"plan\", \"id\": \"...\"}}  (backlog cards)\n\
         {{\"do\": \"brief\", \"content\": \"# Brief\\n...\"}}  (the whole brief, in markdown)\n\
         {{\"do\": \"ask\", \"questions\": [{{\"id\": \"hosting\", \"text\": \"Where will it be hosted?\", \"why\": \"It decides the build setup.\", \"options\": [\"Vercel\", \"Netlify\"], \"suggested\": \"Vercel\", \"multi\": false, \"free_text\": true}}]}}  (at most 5 questions; `suggested` is one of `options`)\n\
         {ask_mode}\
         Never mix an `ask` with board changes in one answer.\n\
         Send the `brief` action only after the person has confirmed a scope summary, never \
         for guesses. Its `content` is the complete brief and replaces the file (default \
         `{brief}`): start from the current brief if one is shown below and keep the decisions \
         that still hold. Use the sections Audience, Stack, Hosting, Providers, Style, Out of \
         scope and Placeholders; put what is still unknown under Placeholders. A card writes \
         the file; you never do.\n\
         `kind` is `task` (default) or `epic`; `parent` and `dependsOn` name an existing card id \
         or the exact title of a card created earlier in the same answer.\n\
         Priority goes from 0 (P0, urgent) to 3 (P3, low); agents take Ready cards by \
         priority, then from the top. Leave it out unless the person gives one.\n\
         Tell a scoped task from a product-sized request. A scoped task fits one agent run: \
         create it as a card. A product-sized request (a new product, a new feature area, an \
         empty or unfamiliar repository, such as \"make a landing page for my course\") must \
         not become one big spec: either (a) create one card in Backlog and follow it with a \
         `plan` action for it, so the planner splits it, or (b) create an epic \
         (`kind: epic`, in Backlog) and its child cards with `parent` set to the epic's title, \
         ordering them with `dependsOn`. Never put one big spec in Ready. An epic never runs \
         and is never in Ready.\n\
         {setup}{brief_block}\
         Only act when the person asks for it or agrees. Put new cards in Ready only when they \
         ask for the work to start. A card's title is one imperative line under 70 characters. \
         Its body is a full spec, because an agent works from it alone. {spec}\n\
         Write at most 8 cards per answer, each sized for one agent run (split bigger work \
         into cards that pass the checks on their own); when more are needed, say which are \
         left and offer to continue. Give a card an agent role when one fits. To improve \
         existing cards, edit them with the same format. You cannot merge, \
         discard or delete: tell the person to do it on the card. Answer briefly and plainly; \
         refer to cards by title.\n\n\
         The board now:{snapshot}",
        spec = crate::board::SPEC_FORMAT,
        setup = setup,
        brief_block = brief,
        brief = cfg.brief,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_ask_cleans_and_ignores_unreadable() {
        let many: Vec<String> = (0..8)
            .map(|i| format!("{{\"id\":\"q{}\",\"text\":\"t\"}}", i % 7))
            .collect();
        let text = format!("hm\nASK: [{}]", many.join(","));
        let qs = parse_ask(&text);
        assert_eq!(qs.len(), MAX_QUESTIONS);
        assert_eq!(qs[0].id, "q0");
        assert!(parse_ask("no marker").is_empty());
        assert!(parse_ask("ASK: [not json]").is_empty());
        let dup = parse_ask("ASK: [{\"id\":\"a\",\"text\":\"x\"},{\"id\":\"a\",\"text\":\"y\"}]");
        assert_eq!(dup.len(), 1);
    }

    #[test]
    fn a_question_that_quotes_the_marker_is_not_lost() {
        let text = "I need a decision.\nASK: [{\"id\": \"a\", \
                    \"text\": \"Should the `ASK: [...]` line also work mid-sentence?\"}]";
        let qs = parse_ask(text);
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].id, "a");
    }

    #[test]
    fn the_brief_is_in_the_prompt_only_when_there_is_one() {
        let cfg = Config::default();
        let with = system_prompt("p", &cfg, 1, "", Some("Hosting: Vercel"), AskMode::Auto);
        assert!(with.contains("Hosting: Vercel") && with.contains("docs/brief.md"));
        assert!(with.contains("ask only about what it does not answer"));
        let without = system_prompt("p", &cfg, 1, "", None, AskMode::Auto);
        assert!(without.contains("no project brief yet"));
        assert_eq!(
            without,
            system_prompt("p", &cfg, 1, "", Some("  \n"), AskMode::Auto)
        );
    }

    use super::*;

    #[test]
    fn each_ask_mode_has_its_own_text() {
        let p = |m| system_prompt("p", &Config::default(), 1, "", None, m);
        let (auto, always, never) = (p(AskMode::Auto), p(AskMode::Always), p(AskMode::Never));
        let a = "Ask only when open decisions would change the plan";
        let b = "Ask first: before you create or plan any card";
        let c = "Do not ask questions: choose sensible defaults";
        assert!(auto.contains(a) && !auto.contains(b) && !auto.contains(c));
        assert!(always.contains(b) && !always.contains(a) && !always.contains(c));
        assert!(never.contains(c) && !never.contains(a) && !never.contains(b));
    }

    #[test]
    fn brief_action_parses_and_the_prompt_says_when_to_send_it() {
        let (_, a) = split_reply("ok\nACTIONS: [{\"do\": \"brief\", \"content\": \"# B\"}]");
        assert_eq!(
            a,
            vec![Action::Brief {
                content: "# B".into()
            }]
        );
        let p = system_prompt("p", &Config::default(), 1, "", None, AskMode::Auto);
        assert!(p.contains("\"do\": \"brief\""), "{p}");
        assert!(p.contains("only after the person has confirmed a scope summary"));
        assert!(p.contains("Placeholders"));
        assert!(p.contains("docs/brief.md"));
    }

    #[test]
    fn the_chat_reads_without_subagents_and_streams() {
        let c = agent_config(&Config::default());
        let args = c.agent.extra_args.join(" ");
        assert!(args.contains("--tools Read,Grep,Glob,Bash"), "{args}");
        assert!(args.contains("--include-partial-messages"), "{args}");
        assert!(args.contains("--strict-mcp-config"), "{args}");
        assert_eq!(agent_config(&c).agent.extra_args, c.agent.extra_args);
    }

    #[test]
    fn the_checks_setup_rule_appears_only_without_checks() {
        let mut cfg = Config::default();
        assert!(!system_prompt("p", &cfg, 1, "", None, AskMode::Auto).contains("checks setup card"));
        cfg.checks.clear();
        let p = system_prompt("p", &cfg, 1, "", None, AskMode::Auto);
        assert!(p.contains("checks setup card"), "{p}");
        assert!(p.contains("`dependsOn`"));
    }

    #[test]
    fn create_parses_kind_parent_and_depends_on() {
        let (_, a) = split_reply(
            "x\nACTIONS: [{\"do\":\"create\",\"title\":\"E\",\"kind\":\"epic\"},\
             {\"do\":\"create\",\"title\":\"B\",\"parent\":\"E\",\"dependsOn\":[\"A\"]}]",
        );
        assert_eq!(a.len(), 2);
        assert!(matches!(
            &a[0],
            Action::Create {
                kind: Some(Kind::Epic),
                ..
            }
        ));
        match &a[1] {
            Action::Create {
                kind,
                parent,
                depends_on,
                ..
            } => {
                assert!(kind.is_none());
                assert_eq!(parent.as_deref(), Some("E"));
                assert_eq!(depends_on, &["A".to_string()]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_prompt_routes_product_requests() {
        let p = system_prompt("p", &Config::default(), 2, "", None, AskMode::Auto);
        assert!(p.contains("product-sized"));
        assert!(p.contains("`plan` action"));
        assert!(p.contains("kind: epic"));
        assert!(p.contains("Never put one big spec in Ready"));
        assert!(p.contains("\"dependsOn\": []"));
    }

    #[test]
    fn the_prompt_documents_ask() {
        let p = system_prompt("p", &Config::default(), 2, "", None, AskMode::Auto);
        assert!(p.contains("\"do\": \"ask\""));
        assert!(p.contains("confirm before creating cards"));
    }

    fn ask(items: &str) -> Vec<Action> {
        split_reply(&format!("x\nACTIONS: [{items}]")).1
    }

    #[test]
    fn ask_parses_with_defaults() {
        let a = ask(
            "{\"do\":\"ask\",\"questions\":[{\"id\":\"h\",\"text\":\"Where?\",\"why\":\"Build\",\
             \"options\":[\"A\",\"B\"],\"suggested\":\"B\",\"multi\":true,\"free_text\":true},\
             {\"id\":\"s\",\"text\":\"Style?\"}]}",
        );
        let [Action::Ask { questions }] = a.as_slice() else {
            panic!("{a:?}")
        };
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].suggested.as_deref(), Some("B"));
        assert!(questions[0].multi && questions[0].free_text);
        assert!(questions[1].options.is_empty() && !questions[1].multi);
    }

    #[test]
    fn malformed_items_do_not_drop_the_good_ones() {
        let a = ask(
            "{\"do\":\"nope\"},{\"do\":\"create\",\"title\":\"A\"},5,\
             {\"do\":\"ask\",\"questions\":[{\"id\":\"\",\"text\":\"x\"},{\"id\":\"a\",\"text\":\"\"},\
             {\"id\":\"b\",\"text\":\"ok\"}]},{\"do\":\"ask\",\"questions\":[{\"id\":\"\",\"text\":\"\"}]}",
        );
        assert_eq!(a.len(), 2);
        assert!(matches!(&a[0], Action::Create { title, .. } if title == "A"));
        assert!(
            matches!(&a[1], Action::Ask { questions } if questions.len() == 1 && questions[0].id == "b")
        );
    }

    #[test]
    fn a_bad_suggestion_is_dropped_alone() {
        let a = ask(
            "{\"do\":\"ask\",\"questions\":[{\"id\":\"a\",\"text\":\"t\",\"options\":[\"x\"],\"suggested\":\"y\"}]}",
        );
        let [Action::Ask { questions }] = a.as_slice() else {
            panic!("{a:?}")
        };
        assert_eq!(questions[0].suggested, None);
        assert_eq!(questions[0].options, ["x"]);
    }

    #[test]
    fn ask_keeps_five_questions_and_unique_ids() {
        let qs: Vec<String> = (0..8)
            .map(|i| format!("{{\"id\":\"q{}\",\"text\":\"t\"}}", i % 7))
            .collect();
        let a = ask(&format!(
            "{{\"do\":\"ask\",\"questions\":[{}]}}",
            qs.join(",")
        ));
        let [Action::Ask { questions }] = a.as_slice() else {
            panic!("{a:?}")
        };
        let ids: Vec<&str> = questions.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids, ["q0", "q1", "q2", "q3", "q4"]);
        let dup = ask("{\"do\":\"ask\",\"questions\":[{\"id\":\"a\",\"text\":\"1\"},{\"id\":\"a\",\"text\":\"2\"}]}");
        assert!(
            matches!(&dup[0], Action::Ask { questions } if questions.len() == 1 && questions[0].text == "1")
        );
    }

    #[test]
    fn an_ask_can_sit_next_to_a_create() {
        let a = ask(
            "{\"do\":\"ask\",\"questions\":[{\"id\":\"a\",\"text\":\"t\"}]},{\"do\":\"create\",\"title\":\"A\"}",
        );
        assert!(matches!(&a[0], Action::Ask { .. }));
        assert!(matches!(&a[1], Action::Create { .. }));
    }

    #[test]
    fn the_prompt_asks_for_full_specs() {
        let p = system_prompt("p", &Config::default(), 2, "", None, AskMode::Auto);
        assert!(p.contains("## Acceptance criteria"));
        assert!(p.contains("at most 8 cards"));
    }

    #[test]
    fn the_draft_hides_the_actions_line() {
        assert_eq!(
            visible_draft("Two cards.\n\nACTIONS: [{\"do\""),
            "Two cards."
        );
        assert_eq!(visible_draft("Two cards.\nAC"), "Two cards.");
        assert_eq!(visible_draft("Two cards.\nA"), "Two cards.\nA");
        assert_eq!(visible_draft("All good"), "All good");
    }

    #[test]
    fn splits_the_reply_from_its_actions() {
        let text = "Two cards.\n\nACTIONS: [{\"do\": \"create\", \"title\": \"A\"}, \
                    {\"do\": \"move\", \"id\": \"x1\", \"column\": \"ready\"}]";
        let (reply, actions) = split_reply(text);
        assert_eq!(reply, "Two cards.");
        assert_eq!(actions.len(), 2);
        assert!(matches!(&actions[0], Action::Create { title, column: None, .. } if title == "A"));
        assert!(matches!(&actions[1], Action::Move { id, column: Column::Ready } if id == "x1"));
        assert_eq!(split_reply("Just talk.").1, vec![]);
        assert_eq!(split_reply("x ACTIONS: nonsense").0, "x");
    }

    #[test]
    fn actions_that_quote_the_marker_still_split() {
        // A card body that talks about the `ACTIONS:` line must not hide the
        // real one.
        let text =
            "Done.\nACTIONS: [{\"do\": \"create\", \"title\": \"Fix the ACTIONS: [x] parser\"}]";
        let (reply, actions) = split_reply(text);
        assert_eq!(reply, "Done.");
        assert!(
            matches!(&actions[..], [Action::Create { title, .. }] if title == "Fix the ACTIONS: [x] parser")
        );
    }

    #[test]
    fn keeps_sessions_and_their_entries() {
        let d = tempfile::tempdir().unwrap();
        let s = Sessions::open(d.path());
        let a = s
            .create("demo", "What is running right now and why is it slow?")
            .unwrap();
        s.post(&a.id, &ChatEntry::new("you", "message", "hi"))
            .unwrap();
        assert_eq!(s.entries(&a.id).unwrap().len(), 1);
        assert_eq!(s.list().unwrap()[0].id, a.id);
        assert!(s.get("../x").unwrap().is_none());
        s.delete(&a.id).unwrap();
        assert!(s.list().unwrap().is_empty());
    }

    #[test]
    fn snapshot_lists_cards_by_column() {
        let mut t = Task::new("demo", "Fix login", "In src/auth.rs", Column::Backlog, 1.0);
        t.agent = Some("web".into());
        let mut r = Task::new("demo", "Add tests", "", Column::Running, 2.0);
        r.attempts = 1;
        let s = board_snapshot(&[t, r], &|_| Some("→ Edit src/a.rs".into()));
        assert!(s.find("## Running (1)").unwrap() < s.find("## Backlog (1)").unwrap());
        assert!(s.contains("Fix login · agent web\n  In src/auth.rs"));
        assert!(s.contains("now: → Edit src/a.rs"));
    }
}
