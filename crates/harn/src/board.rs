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
    /// The card this one was split from by the planner.
    #[serde(default)]
    pub parent: Option<String>,
}

impl Task {
    pub fn new(project: &str, title: &str, body: &str, column: Column, order: f64) -> Self {
        let now = now_ms() as u64;
        Self {
            id: new_id(),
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
            parent: None,
        }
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

/// Short, sortable, unique within this process: base-36 millis + a counter.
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

    /// Writes the task atomically (temp file + rename), stamping `updated_at`.
    pub fn save(&self, task: &mut Task) -> Result<()> {
        if !valid_id(&task.id) {
            bail!("invalid task id: {}", task.id);
        }
        std::fs::create_dir_all(&self.dir)?;
        task.updated_at = now_ms() as u64;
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
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(format!("{id}.chat.jsonl")))?;
        writeln!(f, "{}", serde_json::to_string(entry)?)?;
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
    fn only_backlog_and_ready_are_manual() {
        assert!(Column::Backlog.is_manual());
        assert!(Column::Ready.is_manual());
        assert!(!Column::Running.is_manual());
        assert!(!Column::Done.is_manual());
    }
}
