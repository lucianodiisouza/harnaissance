//! Tasks on a project's kanban board, one JSON file each under
//! `<repo>/.harn/board/`. Never committed: `.harn/` is excluded from git.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::runlog::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    /// Ideas and drafts. Nothing runs from here.
    Backlog,
    /// The queue: the worker takes these in order.
    Ready,
    Running,
    /// Checks passed; the branch waits for a merge or a discard.
    Review,
    Done,
    /// Out of attempts, agent error, or interrupted.
    Failed,
}

impl Column {
    /// Columns a person may drag a card into. The others are reached through
    /// the worker (running, review, failed) or an action (done).
    pub fn is_manual(self) -> bool {
        matches!(self, Column::Backlog | Column::Ready)
    }
}

/// What a card is. An epic groups other cards (through their `parent`) and
/// never runs: it waits in Backlog and moves to Done once all of its cards are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Task,
    Epic,
}

/// P0 (urgent) to P3 (low). New cards are P2.
pub const DEFAULT_PRIORITY: u8 = 2;
pub const LOWEST_PRIORITY: u8 = 3;

fn default_priority() -> u8 {
    DEFAULT_PRIORITY
}

/// Where a task came from. `local` for tasks made on the board; later
/// `linear`, `jira`… with the item's id and link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            kind: "local".into(),
            external_id: None,
            url: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    /// Short number within the project (`#12`), given once and never reused.
    /// 0 only on cards written before numbers existed, until backfilled.
    #[serde(default)]
    pub number: u64,
    pub project: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub column: Column,
    /// Position inside the column; lower comes first.
    pub order: f64,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The commit the branch started from.
    #[serde(default)]
    pub base: Option<String>,
    /// Run log file names (in `.harn/runs/`), oldest first.
    #[serde(default)]
    pub runs: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    /// The agent profile that implements it; `None` is the base `[agent]`.
    #[serde(default)]
    pub agent: Option<String>,
    /// The planner is rewriting this card right now.
    #[serde(default)]
    pub planning: bool,
    /// The reviewer agent's last verdict: `{verdict, comments, round}`.
    #[serde(default)]
    pub review: Option<serde_json::Value>,
    /// A change request from a person; the next run continues on the branch.
    #[serde(default)]
    pub feedback: Option<String>,
    /// Comments left while the card ran, all in one. When the run ends they
    /// send the card straight back to Ready as its feedback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// The card this one belongs to: the epic, or the card the planner
    /// split it from.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub kind: Kind,
    /// Other cards on this board that must be Done before this one runs.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// The GitHub PR harn opened for this card, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Automatic land attempts (rebase requeues and retries) since this
    /// card's last passing run; reset when a fresh run reaches Review.
    #[serde(default)]
    pub land_attempts: u32,
    /// Epoch ms when autopilot may retry landing this card again, for a
    /// transient failure waiting out a backoff. `None` when not waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_retry_at: Option<u64>,
    /// The commit this card landed as on the main branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_sha: Option<String>,
    /// Epoch ms when the card landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_at: Option<u64>,
    /// Repo-relative file or folder paths this card is expected to change.
    /// Two cards whose `touches` overlap never run at the same time.
    #[serde(default)]
    pub touches: Vec<String>,
    /// The model the last run used, and why it was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_reason: Option<String>,
    /// The agent's session id, so a later run resumes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// A person paused the card: it stays in Ready, skipped by the worker,
    /// until they resume it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// A person changed the worktree by hand and handed the card back; the
    /// next run says so and clears it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
    /// The route each role ran on, one record per run and role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<RouteRecord>,
    /// Autopilot is holding the land or pull request step for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<crate::approvals::Hold>,
    /// Epoch ms when the card last went idle (into Review or Failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<u64>,
    /// What cleanup removed from the card's worktree while it sat idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trimmed: Option<Trimmed>,
    /// Ids of the PR comments already turned into change requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handled_comments: Vec<String>,
    /// How many times a failing CI sent this card back to its agent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ci_fix_rounds: u32,
    /// The column last reported to the card's Slack thread; `None` until the
    /// first report (the card started in Backlog).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack_column: Option<String>,
    /// What the planner or the agent asked; the card waits for answers while
    /// this is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<crate::assistant::Question>>,
    /// Epoch ms when the card started waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions_at: Option<u64>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// When cleanup removed things from an idle card's worktree (epoch ms).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Trimmed {
    pub build_dirs_at: Option<u64>,
    pub worktree_at: Option<u64>,
}

/// The route a role used in one run, and why it was chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteRecord {
    /// The run log file name (empty when the call has no log).
    pub run: String,
    pub role: String,
    pub route: String,
    pub reason: String,
    /// What the role's calls cost in that run.
    #[serde(default)]
    pub cost_usd: f64,
}

/// Records kept on a card: the newest ones.
const MAX_ROUTE_RECORDS: usize = 40;

impl Task {
    /// Stores `rec`, replacing the record of the same run and role.
    pub fn record_route(&mut self, rec: RouteRecord) {
        self.routes
            .retain(|r| !(r.run == rec.run && r.role == rec.role));
        self.routes.push(rec);
        let extra = self.routes.len().saturating_sub(MAX_ROUTE_RECORDS);
        self.routes.drain(..extra);
    }

    pub fn new(project: &str, title: &str, body: &str, column: Column, order: f64) -> Self {
        let now = now_ms() as u64;
        Self {
            id: new_id(),
            number: 0,
            project: project.into(),
            title: title.trim().into(),
            body: body.trim().into(),
            column,
            order,
            created_at: now,
            updated_at: now,
            source: Source::default(),
            branch: None,
            worktree: None,
            base: None,
            runs: Vec::new(),
            error: None,
            attempts: 0,
            tokens: 0,
            cost_usd: 0.0,
            agent: None,
            planning: false,
            review: None,
            feedback: None,
            pending: None,
            parent: None,
            priority: DEFAULT_PRIORITY,
            kind: Kind::Task,
            depends_on: Vec::new(),
            pr_url: None,
            land_attempts: 0,
            land_retry_at: None,
            landed_sha: None,
            landed_at: None,
            touches: Vec::new(),
            model: None,
            model_reason: None,
            session: None,
            paused: false,
            by_hand: false,
            routes: Vec::new(),
            hold: None,
            idle_since: None,
            trimmed: None,
            handled_comments: Vec::new(),
            ci_fix_rounds: 0,
            slack_column: None,
            questions: None,
            questions_at: None,
        }
    }

    pub fn is_epic(&self) -> bool {
        self.kind == Kind::Epic
    }

    /// What the agent gets: the title, then the body if there is one.
    pub fn prompt(&self) -> String {
        if self.body.is_empty() {
            self.title.clone()
        } else {
            format!("{}\n\n{}", self.title, self.body)
        }
    }
}

/// The order the worker takes cards in, in Ready and (for autopilot planning)
/// in Backlog: priority first, then the board's order, then age.
pub fn queue_cmp(a: &Task, b: &Task) -> std::cmp::Ordering {
    a.priority
        .cmp(&b.priority)
        .then(a.order.total_cmp(&b.order))
        .then(a.created_at.cmp(&b.created_at))
}

/// `id`'s cards below it, at any depth (an epic's tasks and their subtasks).
pub fn descendants<'a>(all: &'a [Task], id: &str) -> Vec<&'a Task> {
    let mut out: Vec<&Task> = Vec::new();
    let mut frontier = vec![id.to_string()];
    while let Some(p) = frontier.pop() {
        for t in all
            .iter()
            .filter(|t| t.parent.as_deref() == Some(p.as_str()))
        {
            if t.id != id && !out.iter().any(|o| o.id == t.id) {
                out.push(t);
                frontier.push(t.id.clone());
            }
        }
    }
    out
}

/// Whether giving `id` the dependencies `new_deps` (replacing whatever it has
/// today) would create a cycle, checked over everyone else's `depends_on` as
/// they stand on the board. Returns the looping cards, in order, if so.
pub fn depends_on_cycle<'a>(
    all: &'a [Task],
    id: &str,
    new_deps: &[String],
) -> Option<Vec<&'a Task>> {
    fn deps_of(all: &[Task], id: &str, new_deps: &[String], cur: &str) -> Vec<String> {
        if cur == id {
            new_deps.to_vec()
        } else {
            all.iter()
                .find(|t| t.id == cur)
                .map(|t| t.depends_on.clone())
                .unwrap_or_default()
        }
    }
    fn visit(
        all: &[Task],
        id: &str,
        new_deps: &[String],
        cur: &str,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        if let Some(pos) = path.iter().position(|p| p == cur) {
            let mut cycle = path[pos..].to_vec();
            cycle.push(cur.to_string());
            return Some(cycle);
        }
        path.push(cur.to_string());
        for next in deps_of(all, id, new_deps, cur) {
            if let Some(cycle) = visit(all, id, new_deps, &next, path) {
                return Some(cycle);
            }
        }
        path.pop();
        None
    }
    let cycle_ids = visit(all, id, new_deps, id, &mut Vec::new())?;
    Some(
        cycle_ids
            .into_iter()
            .filter_map(|cid| all.iter().find(|t| t.id == cid))
            .collect(),
    )
}

/// Whether any path in `a` equals, contains (as a parent directory), or is
/// contained by any path in `b`. Separators are normalized to `/` first; a
/// trailing slash makes no difference.
pub fn touches_overlap(a: &[String], b: &[String]) -> bool {
    fn norm(p: &str) -> String {
        p.replace('\\', "/").trim_end_matches('/').to_string()
    }
    a.iter().any(|x| {
        let x = norm(x);
        b.iter().any(|y| {
            let y = norm(y);
            x == y
                || y.strip_prefix(&x).is_some_and(|rest| rest.starts_with('/'))
                || x.strip_prefix(&y).is_some_and(|rest| rest.starts_with('/'))
        })
    })
}

/// The first non-empty line of a spec body's `## Goal` section, if any.
pub fn goal_line(body: &str) -> Option<String> {
    let mut lines = body.lines();
    lines.find(|l| l.trim() == "## Goal")?;
    lines
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

/// An epic's work: (done, total) over the cards below it that are not epics.
pub fn progress(all: &[Task], id: &str) -> (usize, usize) {
    let work: Vec<&Task> = descendants(all, id)
        .into_iter()
        .filter(|t| !t.is_epic())
        .collect();
    let done = work.iter().filter(|t| t.column == Column::Done).count();
    (done, work.len())
}

/// How a card's body is written, by the planner and by the chat: the coding
/// agent gets the body as its task, and a person reads it to decide.
pub const SPEC_FORMAT: &str = "Write the body in markdown, with these sections:\n\
## Goal\n\
One or two sentences: the outcome, and why it matters.\n\
## Context\n\
What exists today and where: repo-relative file paths (the agent gets the files a body names in its context), the functions or types involved, the current behaviour, and related cards or decisions.\n\
## Acceptance criteria\n\
A checklist (`- [ ] ...`) of observable, testable outcomes: behaviour, API or UI text, edge cases, and the tests that prove it (which file, which case). The project's checks passing is implied; don't list it.\n\
## Out of scope\n\
What not to touch or build in this card.\n\
Be concrete: name the files and functions you saw in the code, not a roadmap heading. Read the code before you write the card.";

/// Short, sortable, unique within this process: base-36 millis + a counter.
pub fn new_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("{}{}", base36(now_ms() as u64), base36(n % 1296))
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

/// One entry in a card's conversation (`<id>.chat.jsonl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEntry {
    pub ts: u64,
    /// `you`, `planner`, `reviewer`, `harn`, or the implementing role's name.
    pub author: String,
    /// `message`, `spec`, `summary`, `review`, `status` or `error`.
    pub kind: String,
    pub text: String,
    /// Extra fields: the run log name, a verdict, comments.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub meta: serde_json::Value,
}

impl ChatEntry {
    pub fn new(author: &str, kind: &str, text: impl Into<String>) -> Self {
        Self {
            ts: now_ms() as u64,
            author: author.into(),
            kind: kind.into(),
            text: text.into(),
            meta: serde_json::Value::Null,
        }
    }

    pub fn with_meta(mut self, meta: serde_json::Value) -> Self {
        self.meta = meta;
        self
    }
}

pub struct Board {
    dir: PathBuf,
}

impl Board {
    pub fn open(repo_root: &Path) -> Self {
        Self {
            dir: repo_root.join(crate::git::HARN_DIR).join("board"),
        }
    }

    /// Every task, by column then order.
    pub fn list(&self) -> Result<Vec<Task>> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e).context(self.dir.display().to_string()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let text = std::fs::read_to_string(&path)?;
                out.push(serde_json::from_str(&text).with_context(|| path.display().to_string())?);
            }
        }
        out.sort_by(|a: &Task, b: &Task| a.order.total_cmp(&b.order));
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<Task>> {
        if !valid_id(id) {
            return Ok(None);
        }
        match std::fs::read_to_string(self.path(id)) {
            Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes the task atomically (temp file + rename), stamping `updated_at`
    /// and giving a new card its number.
    pub fn save(&self, task: &mut Task) -> Result<()> {
        if !valid_id(&task.id) {
            bail!("invalid task id: {}", task.id);
        }
        if task.number == 0 {
            task.number = self.next_number()?;
        }
        task.updated_at = now_ms() as u64;
        match task.column {
            Column::Review | Column::Failed => {
                if task.idle_since.is_none() {
                    task.idle_since = Some(task.updated_at);
                    task.trimmed = None;
                }
            }
            _ => {
                task.idle_since = None;
                task.trimmed = None;
            }
        }
        self.write(task)
    }

    fn write(&self, task: &Task) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{}.tmp", task.id));
        std::fs::write(&tmp, serde_json::to_vec_pretty(task)?)?;
        std::fs::rename(&tmp, self.path(&task.id))?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if valid_id(id) {
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.chat.jsonl")));
            match std::fs::remove_file(self.path(id)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// An order that puts a new card at the end of `column`.
    pub fn next_order(&self, column: Column) -> Result<f64> {
        Ok(self
            .list()?
            .iter()
            .filter(|t| t.column == column)
            .map(|t| t.order)
            .fold(0.0, f64::max)
            + 1.0)
    }

    /// An order that puts a card first among the Ready cards of its
    /// priority (the queue sorts by priority, then order): work that already
    /// has a branch and context is cheaper to finish, and may unblock others.
    pub fn front_order(&self, priority: u8, except: &str) -> Result<f64> {
        let first = self
            .list()?
            .iter()
            .filter(|t| t.column == Column::Ready && t.priority == priority && t.id != except)
            .map(|t| t.order)
            .fold(f64::INFINITY, f64::min);
        Ok(if first.is_finite() { first - 1.0 } else { 0.0 })
    }

    /// The last number given, kept in `.seq` so a deleted card's number is
    /// never given again. Without the file, numbers the cards that have none.
    fn seq(&self) -> Result<u64> {
        match std::fs::read_to_string(self.dir.join(".seq")) {
            Ok(text) => Ok(text.trim().parse().unwrap_or(0)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.backfill(),
            Err(e) => Err(e.into()),
        }
    }

    fn next_number(&self) -> Result<u64> {
        let n = self.seq()? + 1;
        self.set_seq(n)?;
        Ok(n)
    }

    fn set_seq(&self, n: u64) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(".seq.tmp");
        std::fs::write(&tmp, n.to_string())?;
        std::fs::rename(&tmp, self.dir.join(".seq"))?;
        Ok(())
    }

    /// Numbers the cards that have none, oldest first, after the highest
    /// number given so far. Leaves `updated_at` alone. Returns that highest number.
    pub fn backfill(&self) -> Result<u64> {
        let mut all = self.list()?;
        let given = match std::fs::read_to_string(self.dir.join(".seq")) {
            Ok(text) => text.trim().parse().unwrap_or(0),
            Err(_) => 0,
        };
        let mut max = all.iter().map(|t| t.number).fold(given, u64::max);
        all.sort_by_key(|t| (t.created_at, t.id.clone()));
        let mut changed = false;
        for t in all.iter_mut().filter(|t| t.number == 0) {
            max += 1;
            t.number = max;
            self.write(t)?;
            changed = true;
        }
        if changed || max != given {
            self.set_seq(max)?;
        }
        Ok(max)
    }

    /// Moves to Done every open epic whose cards are all done (at least one).
    /// Returns the epics it closed.
    pub fn close_epics(&self) -> Result<Vec<Task>> {
        let all = self.list()?;
        let mut closed = Vec::new();
        for e in all
            .iter()
            .filter(|t| t.is_epic() && t.column != Column::Done)
        {
            let (done, total) = progress(&all, &e.id);
            if total > 0 && done == total {
                let mut e = e.clone();
                e.column = Column::Done;
                e.order = self.next_order(Column::Done)?;
                self.save(&mut e)?;
                closed.push(e);
            }
        }
        Ok(closed)
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Appends to the card's conversation.
    pub fn post(&self, id: &str, entry: &ChatEntry) -> Result<()> {
        use std::io::Write;
        if !valid_id(id) {
            bail!("invalid task id: {id}");
        }
        std::fs::create_dir_all(&self.dir)?;
        // The one place a card's chat is written: hide its run's secrets.
        let mut entry = entry.clone();
        entry.text = crate::secrets::redact_chat(id, &entry.text, &mut entry.meta);
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(format!("{id}.chat.jsonl")))?;
        writeln!(f, "{}", serde_json::to_string(&entry)?)?;
        Ok(())
    }

    /// The card's conversation, oldest first.
    pub fn chat(&self, id: &str) -> Result<Vec<ChatEntry>> {
        if !valid_id(id) {
            return Ok(Vec::new());
        }
        match std::fs::read_to_string(self.dir.join(format!("{id}.chat.jsonl"))) {
            Ok(text) => Ok(text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_written_before_questions_loads_and_round_trips() {
        let t = Task::new("p", "t", "", Column::Ready, 1.0);
        let mut v = serde_json::to_value(&t).unwrap();
        assert!(v.get("questions").is_none() && v.get("questionsAt").is_none());
        v.as_object_mut().unwrap().remove("number");
        let back: Task = serde_json::from_value(v.clone()).unwrap();
        assert!(back.questions.is_none() && back.questions_at.is_none());
        let mut v2 = serde_json::to_value(&back).unwrap();
        v2.as_object_mut().unwrap().remove("number");
        assert_eq!(v, v2);
    }

    #[test]
    fn idle_since_is_set_on_review_and_failed_and_cleared_after() {
        let dir = tempfile::tempdir().unwrap();
        let board = Board::open(dir.path());
        let mut t = Task::new("p", "t", "", Column::Running, 1.0);
        board.save(&mut t).unwrap();
        assert_eq!(t.idle_since, None);
        t.column = Column::Review;
        board.save(&mut t).unwrap();
        let since = t.idle_since.expect("idle in Review");
        t.trimmed = Some(Trimmed {
            build_dirs_at: Some(1),
            worktree_at: None,
        });
        t.column = Column::Failed;
        board.save(&mut t).unwrap();
        assert_eq!(t.idle_since, Some(since), "still idle");
        assert!(t.trimmed.is_some());
        t.column = Column::Ready;
        board.save(&mut t).unwrap();
        assert!(t.idle_since.is_none() && t.trimmed.is_none());
    }

    #[test]
    fn old_cards_without_the_cleanup_fields_still_load() {
        let t = Task::new("p", "t", "", Column::Review, 1.0);
        let mut v = serde_json::to_value(&t).unwrap();
        v.as_object_mut().unwrap().remove("idleSince");
        v.as_object_mut().unwrap().remove("trimmed");
        let back: Task = serde_json::from_value(v).unwrap();
        assert!(back.idle_since.is_none() && back.trimmed.is_none());
    }

    #[test]
    fn session_and_paused_round_trip_and_an_old_task_loads() {
        let mut t = Task::new("p", "t", "", Column::Ready, 1.0);
        let v = serde_json::to_value(&t).unwrap();
        assert!(v.get("session").is_none());
        assert!(v.get("paused").is_none());
        t.session = Some("s-1".into());
        t.paused = true;
        let back: Task = serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        assert_eq!(back.session.as_deref(), Some("s-1"));
        assert!(back.paused);
        let mut old = serde_json::to_value(Task::new("p", "t", "", Column::Ready, 1.0)).unwrap();
        old.as_object_mut().unwrap().remove("session");
        old.as_object_mut().unwrap().remove("paused");
        let old: Task = serde_json::from_value(old).unwrap();
        assert_eq!(old.session, None);
        assert!(!old.paused);
    }

    #[test]
    fn a_route_record_replaces_the_same_run_and_role() {
        let mut t = Task::new("p", "t", "", Column::Ready, 1.0);
        let rec = |run: &str, role: &str, route: &str| RouteRecord {
            run: run.into(),
            role: role.into(),
            route: route.into(),
            reason: String::new(),
            cost_usd: 0.0,
        };
        t.record_route(rec("r1", "implementer", "a"));
        t.record_route(rec("r1", "reviewer", "b"));
        t.record_route(rec("r1", "implementer", "c"));
        t.record_route(rec("r2", "implementer", "a"));
        let got: Vec<(&str, &str)> = t
            .routes
            .iter()
            .map(|r| (r.run.as_str(), r.route.as_str()))
            .collect();
        assert_eq!(got, [("r1", "b"), ("r1", "c"), ("r2", "a")]);
        let v = serde_json::to_value(Task::new("p", "t", "", Column::Ready, 1.0)).unwrap();
        assert!(v.get("routes").is_none(), "omitted when empty");
    }

    #[test]
    fn landed_fields_round_trip_and_are_omitted_when_absent() {
        let mut t = Task::new("p", "t", "", Column::Done, 1.0);
        let v = serde_json::to_value(&t).unwrap();
        assert!(v.get("landedSha").is_none());
        assert!(v.get("landedAt").is_none());
        let back: Task = serde_json::from_value(v).unwrap();
        assert_eq!(back.landed_sha, None);
        assert_eq!(back.landed_at, None);

        t.landed_sha = Some("abc123".into());
        t.landed_at = Some(42);
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["landedSha"], "abc123");
        assert_eq!(v["landedAt"], 42);
        let back: Task = serde_json::from_value(v).unwrap();
        assert_eq!(back.landed_sha.as_deref(), Some("abc123"));
        assert_eq!(back.landed_at, Some(42));
    }

    #[test]
    fn saves_lists_and_deletes_tasks_in_order() {
        let d = tempfile::tempdir().unwrap();
        let board = Board::open(d.path());
        assert!(board.list().unwrap().is_empty());
        let mut a = Task::new("p", "second", "", Column::Backlog, 2.0);
        let mut b = Task::new("p", " first ", "details", Column::Ready, 1.0);
        board.save(&mut a).unwrap();
        board.save(&mut b).unwrap();
        let all = board.list().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title, "first");
        assert_eq!(all[0].prompt(), "first\n\ndetails");
        assert_eq!(all[1].prompt(), "second");
        assert_eq!(board.get(&a.id).unwrap().unwrap(), a);
        assert_eq!(board.next_order(Column::Backlog).unwrap(), 3.0);
        assert_eq!(board.next_order(Column::Done).unwrap(), 1.0);
        board.delete(&a.id).unwrap();
        assert!(board.get(&a.id).unwrap().is_none());
        assert!(board.get("../x").unwrap().is_none());
    }

    #[test]
    fn keeps_a_conversation_per_card() {
        let d = tempfile::tempdir().unwrap();
        let board = Board::open(d.path());
        let mut t = Task::new("p", "t", "", Column::Backlog, 1.0);
        board.save(&mut t).unwrap();
        assert!(board.chat(&t.id).unwrap().is_empty());
        board
            .post(&t.id, &ChatEntry::new("you", "message", "hi"))
            .unwrap();
        board
            .post(
                &t.id,
                &ChatEntry::new("planner", "spec", "do x")
                    .with_meta(serde_json::json!({"run": "1-plan.jsonl"})),
            )
            .unwrap();
        let chat = board.chat(&t.id).unwrap();
        assert_eq!(chat.len(), 2);
        assert_eq!(chat[1].meta["run"], "1-plan.jsonl");
        assert_eq!(board.list().unwrap().len(), 1, "chat files are not tasks");
        board.delete(&t.id).unwrap();
        assert!(board.chat(&t.id).unwrap().is_empty());
    }

    #[test]
    fn ids_are_unique_and_safe() {
        let ids: std::collections::HashSet<String> = (0..500).map(|_| new_id()).collect();
        assert_eq!(ids.len(), 500);
        assert!(ids.iter().all(|i| valid_id(i)));
    }

    #[test]
    fn numbers_cards_once_and_never_reuses_a_number() {
        let d = tempfile::tempdir().unwrap();
        let board = Board::open(d.path());
        let mut a = Task::new("p", "a", "", Column::Backlog, 1.0);
        let mut b = Task::new("p", "b", "", Column::Backlog, 2.0);
        board.save(&mut a).unwrap();
        board.save(&mut b).unwrap();
        assert_eq!((a.number, b.number), (1, 2));
        board.save(&mut a).unwrap();
        assert_eq!(a.number, 1, "a number never changes");
        board.delete(&b.id).unwrap();
        let mut c = Task::new("p", "c", "", Column::Backlog, 3.0);
        board.save(&mut c).unwrap();
        assert_eq!(c.number, 3, "a deleted card's number is not given again");
    }

    #[test]
    fn backfills_numbers_oldest_first() {
        let d = tempfile::tempdir().unwrap();
        let board = Board::open(d.path());
        // Cards from before numbers: written without one, and no `.seq`.
        let mut ts = Vec::new();
        for (i, title) in ["old", "older", "new"].iter().enumerate() {
            let mut t = Task::new("p", title, "", Column::Backlog, i as f64);
            t.created_at = [20, 10, 30][i];
            board.write(&t).unwrap();
            ts.push(t);
        }
        let raw = std::fs::read_to_string(board.path(&ts[0].id)).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        v.as_object_mut().unwrap().remove("number");
        v.as_object_mut().unwrap().remove("priority");
        std::fs::write(board.path(&ts[0].id), v.to_string()).unwrap();
        let old = board.get(&ts[0].id).unwrap().unwrap();
        assert_eq!((old.number, old.priority), (0, DEFAULT_PRIORITY));

        assert_eq!(board.backfill().unwrap(), 3);
        let n = |id: &str| board.get(id).unwrap().unwrap().number;
        assert_eq!((n(&ts[1].id), n(&ts[0].id), n(&ts[2].id)), (1, 2, 3));
        assert_eq!(
            board.get(&ts[0].id).unwrap().unwrap().updated_at,
            ts[0].updated_at
        );
        assert_eq!(board.backfill().unwrap(), 3, "idempotent");
        let mut t = Task::new("p", "next", "", Column::Backlog, 9.0);
        board.save(&mut t).unwrap();
        assert_eq!(t.number, 4);
    }

    #[test]
    fn the_queue_takes_priority_then_order() {
        let mut a = Task::new("p", "a", "", Column::Ready, 1.0);
        let mut b = Task::new("p", "b", "", Column::Ready, 2.0);
        let c = Task::new("p", "c", "", Column::Ready, 3.0);
        a.priority = 3;
        b.priority = 0;
        let mut q = [a, c, b];
        q.sort_by(queue_cmp);
        let titles: Vec<&str> = q.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["b", "c", "a"]);
    }

    #[test]
    fn epics_count_their_cards_and_close_when_all_are_done() {
        let d = tempfile::tempdir().unwrap();
        let board = Board::open(d.path());
        let mut epic = Task::new("p", "epic", "", Column::Backlog, 1.0);
        epic.kind = Kind::Epic;
        board.save(&mut epic).unwrap();
        let mut task = Task::new("p", "task", "", Column::Done, 1.0);
        task.parent = Some(epic.id.clone());
        board.save(&mut task).unwrap();
        let mut sub = Task::new("p", "sub", "", Column::Review, 2.0);
        sub.parent = Some(task.id.clone());
        board.save(&mut sub).unwrap();

        let all = board.list().unwrap();
        assert_eq!(progress(&all, &epic.id), (1, 2), "subtasks count too");
        assert!(board.close_epics().unwrap().is_empty());

        sub.column = Column::Done;
        board.save(&mut sub).unwrap();
        let closed = board.close_epics().unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(board.get(&epic.id).unwrap().unwrap().column, Column::Done);

        // An empty epic stays open.
        let mut empty = Task::new("p", "empty", "", Column::Backlog, 2.0);
        empty.kind = Kind::Epic;
        board.save(&mut empty).unwrap();
        assert!(board.close_epics().unwrap().is_empty());
    }

    #[test]
    fn reads_the_first_goal_line() {
        let body = "## Goal\nDo the thing.\n\n## Context\nSome context.";
        assert_eq!(goal_line(body), Some("Do the thing.".to_string()));
        assert_eq!(goal_line("## Context\nno goal section"), None);
    }

    #[test]
    fn only_backlog_and_ready_are_manual() {
        assert!(Column::Backlog.is_manual());
        assert!(Column::Ready.is_manual());
        assert!(!Column::Running.is_manual());
        assert!(!Column::Done.is_manual());
    }

    #[test]
    fn depends_on_cycle_catches_direct_and_longer_loops_but_not_a_dag() {
        let a = Task::new("p", "a", "", Column::Backlog, 1.0);
        let mut b = Task::new("p", "b", "", Column::Backlog, 2.0);
        b.depends_on = vec![a.id.clone()];
        let all = [a.clone(), b.clone()];
        // A -> B -> A: giving A a dependency on B closes the loop.
        let cycle = depends_on_cycle(&all, &a.id, &[b.id.clone()]).unwrap();
        let ids: Vec<&str> = cycle.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, [a.id.as_str(), b.id.as_str(), a.id.as_str()]);

        let a2 = Task::new("p", "a", "", Column::Backlog, 1.0);
        let mut b2 = Task::new("p", "b", "", Column::Backlog, 2.0);
        let mut c2 = Task::new("p", "c", "", Column::Backlog, 3.0);
        b2.depends_on = vec![a2.id.clone()];
        c2.depends_on = vec![b2.id.clone()];
        let all2 = [a2.clone(), b2.clone(), c2.clone()];
        // A -> B -> C -> A.
        assert!(depends_on_cycle(&all2, &a2.id, &[c2.id.clone()]).is_some());

        let a3 = Task::new("p", "a", "", Column::Backlog, 1.0);
        let b3 = Task::new("p", "b", "", Column::Backlog, 2.0);
        let c3 = Task::new("p", "c", "", Column::Backlog, 3.0);
        let all3 = [a3.clone(), b3.clone(), c3.clone()];
        // A -> B, A -> C: a DAG, no cycle.
        assert!(depends_on_cycle(&all3, &a3.id, &[b3.id.clone(), c3.id.clone()]).is_none());
    }

    #[test]
    fn touches_overlap_catches_file_and_folder_containment_but_not_unrelated_paths() {
        assert!(touches_overlap(
            &["web/src/Board.tsx".into()],
            &["web/src/Board.tsx".into()]
        ));
        assert!(touches_overlap(
            &["web/src".into()],
            &["web/src/Board.tsx".into()]
        ));
        assert!(touches_overlap(
            &["web/src/Board.tsx".into()],
            &["web/src".into()]
        ));
        assert!(!touches_overlap(
            &["web/src/Board.tsx".into()],
            &["web/src/Chat.tsx".into()]
        ));
        assert!(!touches_overlap(&[], &["web/src".into()]));
    }
}
