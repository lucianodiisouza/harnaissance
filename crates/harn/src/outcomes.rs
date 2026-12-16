//! Outcome metrics for landed cards: did a later commit revert the work, did a
//! follow-up fix touch the same files soon after, and what did it cost.
//! These are heuristics read from git history, not proof.

use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;

use crate::board::{Column, Task};
use crate::git::git;

pub const DEFAULT_DAYS: u64 = 7;
const DAY_MS: u64 = 86_400_000;

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub number: u64,
    pub id: String,
    pub title: String,
    pub landed_sha: String,
    pub landed_at: Option<u64>,
    /// The window after landing has not closed yet.
    pub window_open: bool,
    pub reverted: bool,
    pub followup_fix: bool,
    pub review_rounds: Option<u64>,
    pub attempts: u32,
    pub cost_usd: f64,
    /// Commits that revert the card.
    pub reverted_by: Vec<String>,
    /// Commits that look like follow-up fixes.
    pub fixed_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Totals {
    pub landed: usize,
    /// Cards whose window has closed (and that could be read).
    pub closed: usize,
    pub pct_reverted: Option<f64>,
    pub pct_followup_fix: Option<f64>,
    pub mean_review_rounds: Option<f64>,
    pub cost_per_landed: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub days: u64,
    pub rows: Vec<Row>,
    pub totals: Totals,
}

struct Commit {
    sha: String,
    ms: u64,
    subject: String,
    message: String,
}

fn lines(out: String) -> Vec<String> {
    out.lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// The commits a card landed: its own, derived from the landing commit.
fn card_commits(repo: &Path, t: &Task, landed: &str) -> Vec<String> {
    let parents = git(repo, &["rev-list", "--parents", "-n", "1", landed]).unwrap_or_default();
    let n = parents.split_whitespace().count().saturating_sub(1);
    let mut own = match (n, &t.base) {
        (2, _) => git(
            repo,
            &[
                "rev-list",
                "--no-merges",
                &format!("{landed}^2"),
                "--not",
                &format!("{landed}^1"),
            ],
        )
        .map(lines)
        .unwrap_or_default(),
        (1, Some(base)) => git(repo, &["rev-list", &format!("{base}..{landed}")])
            .map(lines)
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if !own.iter().any(|s| s == landed) {
        own.push(landed.to_string());
    }
    own
}

/// Files a commit changed (against its first parent for a merge).
fn files_of(repo: &Path, sha: &str) -> Vec<String> {
    let out = if git(repo, &["rev-parse", "--verify", &format!("{sha}^2")]).is_ok() {
        git(
            repo,
            &["diff-tree", "-r", "--name-only", &format!("{sha}^1"), sha],
        )
    } else {
        git(
            repo,
            &[
                "diff-tree",
                "-r",
                "--name-only",
                "--no-commit-id",
                "--root",
                sha,
            ],
        )
    };
    out.map(lines).unwrap_or_default()
}

fn commits_after(repo: &Path, landed: &str) -> anyhow::Result<Vec<Commit>> {
    let out = git(
        repo,
        &[
            "log",
            "--format=%H%x1f%ct%x1f%s%x1f%B%x1e",
            &format!("{landed}..HEAD"),
        ],
    )?;
    let mut v = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_matches('\n');
        let f: Vec<&str> = rec.splitn(4, '\x1f').collect();
        if f.len() < 4 {
            continue;
        }
        v.push(Commit {
            sha: f[0].to_string(),
            ms: f[1].parse::<u64>().unwrap_or(0).saturating_mul(1000),
            subject: f[2].to_string(),
            message: f[3].to_string(),
        });
    }
    Ok(v)
}

/// A subject word starting with `fix`, `bug` or `revert` (not `fixture`).
fn fixy(subject: &str) -> bool {
    subject
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| {
            (w.starts_with("fix") && !w.starts_with("fixture"))
                || w.starts_with("bug")
                || w.starts_with("revert")
        })
}

fn evaluate(repo: &Path, t: &Task, landed: &str, days: u64, row: &mut Row) -> anyhow::Result<()> {
    git(
        repo,
        &["rev-parse", "--verify", &format!("{landed}^{{commit}}")],
    )?;
    let at = t
        .landed_at
        .ok_or_else(|| anyhow::anyhow!("card has no landed_at"))?;
    let end = at.saturating_add(days.saturating_mul(DAY_MS));
    let own = card_commits(repo, t, landed);
    let mut card_files: HashSet<String> = HashSet::new();
    for s in &own {
        card_files.extend(files_of(repo, s));
    }
    for c in commits_after(repo, landed)? {
        if c.ms <= at || c.ms > end {
            continue;
        }
        if own
            .iter()
            .any(|s| c.message.contains(&format!("This reverts commit {s}")))
        {
            row.reverted_by.push(c.sha.clone());
        }
        if !own.contains(&c.sha)
            && fixy(&c.subject)
            && files_of(repo, &c.sha)
                .iter()
                .any(|f| card_files.contains(f))
        {
            row.fixed_by.push(c.sha);
        }
    }
    row.reverted = !row.reverted_by.is_empty();
    row.followup_fix = !row.fixed_by.is_empty();
    Ok(())
}

/// One row per Done card with a `landed_sha`, by card number.
pub fn rows(repo: &Path, tasks: &[Task], days: u64, now_ms: u64) -> Vec<Row> {
    let mut cards: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.column == Column::Done && t.landed_sha.is_some())
        .collect();
    cards.sort_by_key(|t| t.number);
    cards
        .into_iter()
        .map(|t| {
            let landed = t.landed_sha.clone().unwrap_or_default();
            let end = t
                .landed_at
                .map(|a| a.saturating_add(days.saturating_mul(DAY_MS)));
            let mut row = Row {
                number: t.number,
                id: t.id.clone(),
                title: t.title.clone(),
                landed_sha: landed.clone(),
                landed_at: t.landed_at,
                window_open: end.is_none_or(|e| now_ms < e),
                reverted: false,
                followup_fix: false,
                review_rounds: t
                    .review
                    .as_ref()
                    .and_then(|r| r.get("round"))
                    .and_then(|r| r.as_u64()),
                attempts: t.attempts,
                cost_usd: t.cost_usd,
                reverted_by: Vec::new(),
                fixed_by: Vec::new(),
                error: None,
            };
            if let Err(e) = evaluate(repo, t, &landed, days, &mut row) {
                row.reverted = false;
                row.followup_fix = false;
                row.reverted_by.clear();
                row.fixed_by.clear();
                row.error = Some(format!("{e:#}"));
            }
            row
        })
        .collect()
}

pub fn totals(rows: &[Row]) -> Totals {
    let pct = |n: usize, d: usize| (d > 0).then(|| n as f64 * 100.0 / d as f64);
    let closed: Vec<&Row> = rows
        .iter()
        .filter(|r| !r.window_open && r.error.is_none())
        .collect();
    let rounds: Vec<u64> = rows.iter().filter_map(|r| r.review_rounds).collect();
    Totals {
        landed: rows.len(),
        closed: closed.len(),
        pct_reverted: pct(closed.iter().filter(|r| r.reverted).count(), closed.len()),
        pct_followup_fix: pct(
            closed.iter().filter(|r| r.followup_fix).count(),
            closed.len(),
        ),
        mean_review_rounds: (!rounds.is_empty())
            .then(|| rounds.iter().sum::<u64>() as f64 / rounds.len() as f64),
        cost_per_landed: (!rows.is_empty())
            .then(|| rows.iter().map(|r| r.cost_usd).sum::<f64>() / rows.len() as f64),
    }
}

pub fn report(rows: Vec<Row>, days: u64) -> Report {
    let totals = totals(&rows);
    Report { days, rows, totals }
}

fn opt(v: Option<f64>, f: impl Fn(f64) -> String) -> String {
    v.map(f).unwrap_or_else(|| "n/a".into())
}

/// The report as a plain-text table.
pub fn render(r: &Report) -> String {
    let mut out = format!(
        "{:<6} {:<9} {:<9} {:<6} {:<7} {:<9} {:>8}  {}\n",
        "card", "landed", "reverted", "fix", "rounds", "attempts", "cost", "window"
    );
    for row in &r.rows {
        let yn = |b: bool| if b { "yes" } else { "no" };
        let sha: String = row.landed_sha.chars().take(8).collect();
        let rounds = row
            .review_rounds
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into());
        let note = match &row.error {
            Some(e) => format!("error: {e}"),
            None if row.window_open => "open".into(),
            None => "closed".into(),
        };
        out.push_str(&format!(
            "#{:<5} {:<9} {:<9} {:<6} {:<7} {:<9} {:>8}  {}\n",
            row.number,
            sha,
            yn(row.reverted),
            yn(row.followup_fix),
            rounds,
            row.attempts,
            format!("${:.2}", row.cost_usd),
            note
        ));
    }
    let t = &r.totals;
    let pct = |v| opt(v, |x| format!("{x:.0}%"));
    out.push_str(&format!(
        "\nlanded: {}  window {} days (closed: {})\nreverted: {}  with follow-up fix: {}\nmean review rounds: {}  cost per landed card: {}\n",
        t.landed,
        r.days,
        t.closed,
        pct(t.pct_reverted),
        pct(t.pct_followup_fix),
        opt(t.mean_review_rounds, |x| format!("{x:.1}")),
        opt(t.cost_per_landed, |x| format!("${x:.2}")),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::temp_repo;
    use crate::land::land;

    const L: u64 = 1_700_000_000;

    fn commit_at(dir: &Path, file: &str, msg: &str, ts: u64) -> String {
        std::fs::write(dir.join(file), format!("{msg}\n")).unwrap();
        git(dir, &["add", "-A"]).unwrap();
        let date = format!("{ts} +0000");
        let ok = std::process::Command::new("git")
            .args(["commit", "-q", "-m", msg])
            .env("GIT_COMMITTER_DATE", &date)
            .env("GIT_AUTHOR_DATE", &date)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    /// Lands a card changing `a.txt` (with a main commit in between so it
    /// merges), and returns the card.
    fn landed(r: &Path, subject: &str) -> Task {
        let base = git(r, &["rev-parse", "HEAD"]).unwrap();
        git(r, &["checkout", "-q", "-b", "harn/card"]).unwrap();
        commit_at(r, "a.txt", subject, L - 100);
        git(r, &["checkout", "-q", "main"]).unwrap();
        commit_at(r, "other.txt", "unrelated", L - 50);
        let l = land(r, "harn/card", &[]).unwrap();
        let mut t = Task::new("p", "card", "", Column::Done, 1.0);
        t.number = 1;
        t.base = Some(base);
        t.landed_sha = Some(l.head);
        t.landed_at = Some(L * 1000);
        t
    }

    fn run(r: &Path, t: &Task) -> Row {
        let now = (L + 30 * 86_400) * 1000;
        rows(r, std::slice::from_ref(t), 7, now).remove(0)
    }

    #[test]
    fn a_revert_citing_the_card_is_detected() {
        let repo = temp_repo();
        let r = repo.path();
        let t = landed(r, "add a");
        let sha = t.landed_sha.clone().unwrap();
        commit_at(
            r,
            "z.txt",
            &format!("Undo it\n\nThis reverts commit {sha}."),
            L + 3600,
        );
        let row = run(r, &t);
        assert!(row.reverted, "{row:?}");
        assert!(!row.window_open);
        assert_eq!(row.reverted_by.len(), 1);
    }

    #[test]
    fn a_fix_on_the_same_file_inside_the_window_counts() {
        let repo = temp_repo();
        let r = repo.path();
        let t = landed(r, "add a");
        commit_at(r, "a.txt", "fix: a is wrong", L + 86_400);
        let row = run(r, &t);
        assert!(row.followup_fix && !row.reverted, "{row:?}");
    }

    #[test]
    fn a_fix_outside_the_window_or_on_other_files_does_not() {
        let repo = temp_repo();
        let r = repo.path();
        let t = landed(r, "add a");
        commit_at(r, "a.txt", "fix: too late", L + 8 * 86_400);
        commit_at(r, "b.txt", "fix: elsewhere", L + 86_400);
        commit_at(r, "a.txt", "update fixture prefix", L + 2 * 86_400);
        let row = run(r, &t);
        assert!(!row.followup_fix, "{row:?}");
    }

    #[test]
    fn the_cards_own_fix_commit_is_not_a_follow_up() {
        let repo = temp_repo();
        let r = repo.path();
        let t = landed(r, "fix the a bug");
        let row = run(r, &t);
        assert!(!row.followup_fix && !row.reverted, "{row:?}");
        assert!(row.error.is_none());
    }

    #[test]
    fn a_missing_sha_gives_a_row_error_and_rates_are_null_without_cards() {
        let repo = temp_repo();
        let mut t = Task::new("p", "gone", "", Column::Done, 1.0);
        t.landed_sha = Some("0".repeat(40));
        t.landed_at = Some(1);
        let row = run(repo.path(), &t);
        assert!(row.error.is_some());
        let none = totals(&[]);
        assert!(none.pct_reverted.is_none() && none.cost_per_landed.is_none());
    }

    #[test]
    fn the_table_shows_rows_and_totals() {
        let row = Row {
            number: 7,
            id: "x".into(),
            title: "t".into(),
            landed_sha: "abcdef0123456789".into(),
            landed_at: Some(1),
            window_open: false,
            reverted: true,
            followup_fix: false,
            review_rounds: Some(2),
            attempts: 3,
            cost_usd: 1.5,
            reverted_by: vec![],
            fixed_by: vec![],
            error: None,
        };
        let text = render(&report(vec![row], 7));
        assert!(text.contains("#7") && text.contains("abcdef01"), "{text}");
        assert!(text.contains("reverted: 100%"), "{text}");
        assert!(text.contains("cost per landed card: $1.50"), "{text}");
    }
}
