//! `harn eval`: replays a versioned suite of tasks through `run::run`
//! and reports attempts, tokens and cost per case, so changes to harn can be
//! measured against a fixed baseline.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::Usage;
use crate::config::Config;
use crate::git;
use crate::run::{self, Status};
use crate::runlog::RunLog;

pub const DEFAULT_SUITE: &str = "evals/suite.toml";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// Unique within the suite; used in output and as `--case` input.
    pub name: String,
    /// The revision the case starts from, passed as `base` to `run::run`.
    pub base: String,
    pub task: String,
    /// Overrides `harn.toml`'s checks for this case only.
    #[serde(default)]
    pub checks: Option<Vec<String>>,
    /// Lessons seeded into the project's memory (`memory::add`) before the
    /// case runs. A case with lessons is run twice: as `name` with the
    /// memory, then as `name (no memory)` without it.
    #[serde(default)]
    pub memory: Vec<String>,
    /// Overrides `[retrieval].enabled` for this case only, so one task can be
    /// run with retrieval on and off.
    #[serde(default)]
    pub retrieval: Option<bool>,
    /// A script, relative to the repo root, called as `sh <script> <dir>` to
    /// write a project into an empty directory. The case then runs in a new
    /// git repo made from it (under `.harn/fixtures/`) instead of this one,
    /// and `base` is a revision of that repo (use `HEAD`).
    #[serde(default)]
    pub fixture: Option<String>,
}

/// Writes the fixture project with `script`, makes it a git repo with one
/// commit and returns its path.
fn make_fixture(root: &Path, script: &str, name: &str) -> Result<PathBuf> {
    let dir = root.join(".harn").join("fixtures").join(format!(
        "{}-{}",
        crate::slug::slugify(name),
        crate::runlog::now_ms()
    ));
    std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
    let status = std::process::Command::new("sh")
        .arg(root.join(script))
        .arg(&dir)
        .status()
        .with_context(|| format!("cannot run fixture script {script}"))?;
    anyhow::ensure!(status.success(), "fixture script {script} failed");
    git::init(&dir)?;
    git::first_commit(&dir, "fixture")?;
    Ok(dir)
}

/// Suffix of the report for a memory case's control run.
pub const NO_MEMORY_SUFFIX: &str = " (no memory)";

/// Sets the project memory for one run and puts the previous file back when
/// dropped, so an eval never leaves lessons in the user's project.
struct MemoryGuard {
    root: PathBuf,
    original: Option<String>,
}

impl MemoryGuard {
    /// Replaces the memory with `lessons`; no lessons means no memory file.
    fn set(root: &Path, lessons: &[String]) -> Result<Self> {
        let file = crate::memory::path(root);
        let original = std::fs::read_to_string(&file).ok();
        let _ = std::fs::remove_file(&file);
        let guard = MemoryGuard {
            root: root.to_path_buf(),
            original,
        };
        let entries = lessons
            .iter()
            .map(|l| crate::memory::Entry::new(crate::memory::Kind::Convention, l, None))
            .collect();
        crate::memory::add(root, entries)?;
        Ok(guard)
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        let file = crate::memory::path(&self.root);
        match &self.original {
            Some(text) => {
                let _ = std::fs::write(&file, text);
            }
            None => {
                let _ = std::fs::remove_file(&file);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    #[serde(rename = "case", default)]
    cases: Vec<Case>,
}

/// Parses a suite file, failing on an empty suite, a duplicate case name or
/// an unknown key.
pub fn parse(text: &str) -> Result<Vec<Case>> {
    let suite: Suite = toml::from_str(text).context("invalid suite file")?;
    anyhow::ensure!(!suite.cases.is_empty(), "suite has no cases");
    let mut seen = std::collections::HashSet::new();
    for c in &suite.cases {
        anyhow::ensure!(
            seen.insert(c.name.clone()),
            "duplicate case name: {}",
            c.name
        );
    }
    Ok(suite.cases)
}

pub fn load(path: &Path) -> Result<Vec<Case>> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    parse(&text).with_context(|| path.display().to_string())
}

/// Keeps only the cases named in `names`, in suite order. Returns all cases
/// when `names` is empty. Errors on an unknown name.
pub fn filter<'a>(cases: &'a [Case], names: &[String]) -> Result<Vec<&'a Case>> {
    if names.is_empty() {
        return Ok(cases.iter().collect());
    }
    names
        .iter()
        .map(|n| {
            cases
                .iter()
                .find(|c| &c.name == n)
                .with_context(|| format!("unknown case: {n}"))
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseReport {
    pub name: String,
    pub base: String,
    pub status: Status,
    pub attempts: u32,
    pub usage: Usage,
    pub cost_usd: f64,
    pub duration_ms: u128,
    pub log: PathBuf,
    /// The reviewer's last round number, when `[review]` was enabled.
    pub review_rounds: Option<u32>,
    /// The route forced for this run (`--route`), if any.
    pub route: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalSummary {
    pub reports: Vec<CaseReport>,
    pub results_log: PathBuf,
}

impl EvalSummary {
    pub fn all_passed(&self) -> bool {
        // A "(no memory)" control run is expected to be able to fail.
        self.reports
            .iter()
            .filter(|r| !r.name.ends_with(NO_MEMORY_SUFFIX))
            .all(|r| r.status == Status::Passed)
    }
}

/// Runs each case under the repo containing `cwd`, writing one result line
/// per case to `.harn/evals/<unix-ms>.jsonl`. Removes each case's worktree
/// and branch unless `keep` is set. A failing case does not stop the suite;
/// only setup errors (bad base, i/o failures) abort it. Progress goes to
/// stderr.
pub fn run_suite(cwd: &Path, cases: &[&Case], cfg: &Config, keep: bool) -> Result<EvalSummary> {
    run_suite_routes(cwd, cases, cfg, keep, &[])
}

/// Every selected case paired with each route, case by case. No routes gives
/// one pair per case with no route forced.
pub fn expand<'a>(cases: &[&'a Case], routes: &'a [String]) -> Vec<(&'a Case, Option<&'a str>)> {
    let mut out = Vec::new();
    for case in cases {
        if routes.is_empty() {
            out.push((*case, None));
        }
        for r in routes {
            out.push((*case, Some(r.as_str())));
        }
    }
    out
}

/// [`run_suite`] with each case run once per named route (an agent profile
/// forced for the run). An unknown route is an error before anything runs.
pub fn run_suite_routes(
    cwd: &Path,
    cases: &[&Case],
    cfg: &Config,
    keep: bool,
    routes: &[String],
) -> Result<EvalSummary> {
    let mut route_cfgs = Vec::new();
    for r in routes {
        route_cfgs.push(
            cfg.for_agent(r)
                .with_context(|| format!("unknown route: {r}"))?,
        );
    }
    let root = git::repo_root(cwd)?;
    let mut log = RunLog::create_eval(&root)?;
    let mut reports = Vec::new();
    for (case, route) in expand(cases, routes) {
        let base_cfg = match route {
            Some(r) => &route_cfgs[routes.iter().position(|x| x == r).unwrap()],
            None => cfg,
        };
        // (report name, lessons to seed; None leaves the memory alone)
        let mut runs: Vec<(String, Option<&[String]>)> = Vec::new();
        if case.memory.is_empty() {
            runs.push((case.name.clone(), None));
        } else {
            runs.push((case.name.clone(), Some(&case.memory)));
            runs.push((format!("{}{NO_MEMORY_SUFFIX}", case.name), Some(&[])));
        }
        for (name, lessons) in runs {
            let name = match route {
                Some(r) => format!("{name} [{r}]"),
                None => name,
            };
            eprintln!("harn: eval case {name}");
            let mut case_cfg = base_cfg.clone();
            if let Some(checks) = &case.checks {
                case_cfg.checks = checks.clone();
            }
            if let Some(on) = case.retrieval {
                case_cfg.retrieval.enabled = on;
            }
            let _memory = lessons.map(|l| MemoryGuard::set(&root, l)).transpose()?;
            // A fixture case runs in its own repo; its run logs stay there.
            let work = match &case.fixture {
                Some(script) => make_fixture(&root, script, &name)?,
                None => cwd.to_path_buf(),
            };
            let start = Instant::now();
            let summary = run::run(&work, &case.task, &case_cfg, Some(&case.base))?;
            let duration_ms = start.elapsed().as_millis();
            if !keep {
                let wt = git::Worktree {
                    path: summary.worktree.clone(),
                    branch: summary.branch.clone(),
                    base: summary.base.clone(),
                };
                git::remove_worktree(&git::repo_root(&work)?, &wt)?;
            }
            let report = CaseReport {
                name,
                base: case.base.clone(),
                status: summary.status,
                attempts: summary.attempts,
                usage: summary.usage,
                cost_usd: summary.cost_usd,
                duration_ms,
                log: summary.log.clone(),
                review_rounds: summary.review.as_ref().map(|r| r.round),
                route: route.map(str::to_string),
            };
            log.event("case", &report)?;
            reports.push(report);
        }
    }
    Ok(EvalSummary {
        reports,
        results_log: log.path.clone(),
    })
}

fn status_str(s: Status) -> &'static str {
    match s {
        Status::Passed => "passed",
        Status::Failed => "failed",
        Status::AgentError => "agent error",
        Status::Stopped => "stopped",
        Status::Waiting => "waiting",
    }
}

/// A table with one row per case plus a total row, for `harn eval`'s stdout.
pub fn render(summary: &EvalSummary) -> String {
    let mut out = format!(
        "{:<24} {:<12} {:>8} {:>6} {:>10} {:>10}\n",
        "case", "status", "attempts", "review", "tokens", "cost"
    );
    let mut passed = 0usize;
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0;
    for r in &summary.reports {
        if r.status == Status::Passed {
            passed += 1;
        }
        total_tokens += r.usage.total();
        total_cost += r.cost_usd;
        out.push_str(&format!(
            "{:<24} {:<12} {:>8} {:>6} {:>10} {:>10.4}\n",
            r.name,
            status_str(r.status),
            r.attempts,
            r.review_rounds.map(|n| n.to_string()).unwrap_or_default(),
            r.usage.total(),
            r.cost_usd,
        ));
    }
    out.push_str(&format!(
        "{:<24} {:<12} {:>8} {:>6} {:>10} {:>10.4}\n",
        "total",
        format!("{passed}/{}", summary.reports.len()),
        "",
        "",
        total_tokens,
        total_cost,
    ));
    out.push_str(&format!("results:  {}\n", summary.results_log.display()));
    out.push_str(&render_comparison(summary));
    out
}

/// Per case, one line per route plus the cheapest passing route. Empty
/// unless some case ran on 2 or more routes.
pub fn render_comparison(summary: &EvalSummary) -> String {
    let mut cases: Vec<&str> = Vec::new();
    for r in &summary.reports {
        if r.route.is_some() && !cases.contains(&r.base_name()) {
            cases.push(r.base_name());
        }
    }
    let mut out = String::new();
    for case in cases {
        let rows: Vec<&CaseReport> = summary
            .reports
            .iter()
            .filter(|r| r.route.is_some() && r.base_name() == case)
            .collect();
        if rows.len() < 2 {
            continue;
        }
        if out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "{case}\n  {:<16} {:<12} {:>8} {:>6} {:>10} {:>8}\n",
            "route", "status", "attempts", "review", "cost", "time"
        ));
        for r in &rows {
            out.push_str(&format!(
                "  {:<16} {:<12} {:>8} {:>6} {:>10.4} {:>7.1}s\n",
                r.route.as_deref().unwrap_or(""),
                status_str(r.status),
                r.attempts,
                r.review_rounds.map(|n| n.to_string()).unwrap_or_default(),
                r.cost_usd,
                r.duration_ms as f64 / 1000.0,
            ));
        }
        let cheapest = rows
            .iter()
            .filter(|r| r.status == Status::Passed)
            .min_by(|a, b| a.cost_usd.total_cmp(&b.cost_usd));
        match cheapest {
            Some(r) => out.push_str(&format!(
                "  cheapest passing: {}\n",
                r.route.as_deref().unwrap_or("")
            )),
            None => out.push_str("  cheapest passing: none\n"),
        }
    }
    out
}

impl CaseReport {
    /// The case's name without the ` [route]` suffix.
    fn base_name(&self) -> &str {
        match &self.route {
            Some(r) => self
                .name
                .strip_suffix(&format!(" [{r}]"))
                .unwrap_or(&self.name),
            None => &self.name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(name: &str, review_rounds: Option<u32>) -> CaseReport {
        CaseReport {
            name: name.to_string(),
            base: "abc123".to_string(),
            status: Status::Passed,
            attempts: 1,
            usage: Usage::default(),
            cost_usd: 0.1,
            duration_ms: 1000,
            log: PathBuf::from("log.jsonl"),
            review_rounds,
            route: None,
        }
    }

    fn routed(name: &str, route: &str, status: Status, cost: f64) -> CaseReport {
        let mut r = report(&format!("{name} [{route}]"), Some(1));
        r.route = Some(route.to_string());
        r.status = status;
        r.cost_usd = cost;
        r
    }

    fn case(name: &str) -> Case {
        Case {
            name: name.into(),
            base: "x".into(),
            task: "t".into(),
            checks: None,
            memory: vec![],
            retrieval: None,
            fixture: None,
        }
    }

    #[test]
    fn retrieval_and_fixture_fields_are_optional_and_parsed() {
        let cases = parse(
            r#"
[[case]]
name = "a"
base = "x"
task = "t"

[[case]]
name = "b"
base = "HEAD"
task = "t"
retrieval = false
fixture = "evals/gen-large-repo.sh"
"#,
        )
        .unwrap();
        assert_eq!(
            (cases[0].retrieval, cases[0].fixture.as_deref()),
            (None, None)
        );
        assert_eq!(cases[1].retrieval, Some(false));
        assert_eq!(cases[1].fixture.as_deref(), Some("evals/gen-large-repo.sh"));
    }

    #[test]
    fn make_fixture_writes_a_repo_with_one_commit() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("gen.sh"), "echo hi > \"$1/f.txt\"\n").unwrap();
        let dir = make_fixture(root.path(), "gen.sh", "My Case").unwrap();
        assert!(dir.starts_with(root.path().join(".harn/fixtures")));
        assert_eq!(std::fs::read_to_string(dir.join("f.txt")).unwrap(), "hi\n");
        assert_eq!(git::git(&dir, &["ls-files"]).unwrap().trim(), "f.txt");
        assert!(make_fixture(root.path(), "missing.sh", "x").is_err());
    }

    #[test]
    fn expand_pairs_each_case_with_each_route_in_order() {
        let (a, b) = (case("a"), case("b"));
        let cases = [&a, &b];
        let routes = vec!["x".to_string(), "y".to_string()];
        let got: Vec<(&str, Option<&str>)> = expand(&cases, &routes)
            .into_iter()
            .map(|(c, r)| (c.name.as_str(), r))
            .collect();
        assert_eq!(
            got,
            [
                ("a", Some("x")),
                ("a", Some("y")),
                ("b", Some("x")),
                ("b", Some("y"))
            ]
        );
        let none: Vec<_> = expand(&cases, &[]).into_iter().map(|(_, r)| r).collect();
        assert_eq!(none, [None, None]);
    }

    #[test]
    fn comparison_lists_routes_and_the_cheapest_passing_one() {
        let summary = EvalSummary {
            reports: vec![
                routed("a", "big", Status::Passed, 0.5),
                routed("a", "small", Status::Passed, 0.1),
                routed("a", "tiny", Status::Failed, 0.01),
            ],
            results_log: PathBuf::from("r.jsonl"),
        };
        let out = render_comparison(&summary);
        assert!(out.contains("cheapest passing: small"), "{out}");
        assert!(out.contains("tiny"));
        assert!(render(&summary).contains("a [big]"));
    }

    #[test]
    fn comparison_is_empty_with_one_route_or_none() {
        let one = EvalSummary {
            reports: vec![routed("a", "big", Status::Passed, 0.5)],
            results_log: PathBuf::from("r.jsonl"),
        };
        assert_eq!(render_comparison(&one), "");
        let plain = EvalSummary {
            reports: vec![report("a", None)],
            results_log: PathBuf::from("r.jsonl"),
        };
        assert_eq!(render_comparison(&plain), "");
    }

    #[test]
    fn memory_field_is_optional_and_parsed() {
        let cases = parse(
            r#"
[[case]]
name = "a"
base = "x"
task = "t"

[[case]]
name = "b"
base = "x"
task = "t"
memory = ["one", "two"]
"#,
        )
        .unwrap();
        assert!(cases[0].memory.is_empty());
        assert_eq!(cases[1].memory, ["one", "two"]);
    }

    #[test]
    fn a_failing_control_run_does_not_fail_the_suite() {
        let mut off = report("a (no memory)", None);
        off.status = Status::Failed;
        let summary = EvalSummary {
            reports: vec![report("a", None), off],
            results_log: PathBuf::from("r.jsonl"),
        };
        assert!(summary.all_passed());
    }

    #[test]
    fn memory_guard_seeds_and_restores_the_previous_file() {
        let d = tempfile::tempdir().unwrap();
        let shown = |d: &Path| crate::memory::render(d, 1000);
        let old = crate::memory::Entry::new(crate::memory::Kind::Convention, "old", None);
        crate::memory::add(d.path(), vec![old]).unwrap();
        {
            let _g = MemoryGuard::set(d.path(), &["new".to_string()]).unwrap();
            assert_eq!(shown(d.path()).as_deref(), Some("- [convention] new"));
            let _off = MemoryGuard::set(d.path(), &[]).unwrap();
            assert_eq!(shown(d.path()), None);
        }
        assert_eq!(shown(d.path()).as_deref(), Some("- [convention] old"));
    }

    #[test]
    fn render_shows_review_rounds_when_present_and_blank_otherwise() {
        let summary = EvalSummary {
            reports: vec![
                report("with-review", Some(2)),
                report("without-review", None),
            ],
            results_log: PathBuf::from("results.jsonl"),
        };
        let out = render(&summary);
        let with_review_line = out.lines().find(|l| l.starts_with("with-review")).unwrap();
        assert!(with_review_line.split_whitespace().any(|f| f == "2"));
        let without_review_line = out
            .lines()
            .find(|l| l.starts_with("without-review"))
            .unwrap();
        assert_eq!(
            without_review_line.split_whitespace().count(),
            with_review_line.split_whitespace().count() - 1
        );
    }

    const VALID: &str = r#"
[[case]]
name = "a"
base = "abc123"
task = "do a"

[[case]]
name = "b"
base = "def456"
task = "do b"
checks = ["cargo test"]
"#;

    #[test]
    fn parses_valid_suite() {
        let cases = parse(VALID).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].name, "a");
        assert_eq!(cases[0].checks, None);
        assert_eq!(cases[1].checks, Some(vec!["cargo test".to_string()]));
    }

    #[test]
    fn rejects_unknown_key() {
        let text = "[[case]]\nname = \"a\"\nbase = \"x\"\ntask = \"y\"\nbogus = 1\n";
        assert!(parse(text).is_err());
    }

    #[test]
    fn rejects_duplicate_names() {
        let text = r#"
[[case]]
name = "a"
base = "x"
task = "y"

[[case]]
name = "a"
base = "z"
task = "w"
"#;
        let err = parse(text).unwrap_err();
        assert!(err.to_string().contains("duplicate case name: a"));
    }

    #[test]
    fn rejects_empty_suite() {
        assert!(parse("").unwrap_err().to_string().contains("no cases"));
    }

    #[test]
    fn filter_keeps_requested_cases_in_order() {
        let cases = parse(VALID).unwrap();
        let picked = filter(&cases, &["b".to_string()]).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].name, "b");

        let all = filter(&cases, &[]).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn filter_errors_on_unknown_name() {
        let cases = parse(VALID).unwrap();
        let err = filter(&cases, &["nope".to_string()]).unwrap_err();
        assert!(err.to_string().contains("unknown case: nope"));
    }
}
