//! End-to-end benchmark: each case copies a fixture into a throwaway git
//! repository, registers it with an in-process [`App`] on a temp home, puts
//! cards on its board (or a request for the planner), ticks until the board
//! is idle and then runs the case's `pass` commands in the repository.
//!
//! The runner drives whatever pipeline `App::tick` runs (planner, parallel
//! agents, reviewer, landing); it does not assume a list of stages. The agent
//! is the one in the [`Config`] it is given.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tiny_http::Method;

use crate::agent::Usage;
use crate::board::{Board, Column};
use crate::config::{AgentKind, Config};
use crate::runlog::RunLog;
use crate::serve::App;
use crate::stats::{plus_minus, summarize};
use crate::{git, projects, runs, versions};

pub const DEFAULT_TIMEOUT_SECS: u64 = 1800;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    #[serde(default, rename = "case")]
    cases: Vec<Case>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    /// A folder under `evals/fixtures/` (`fixture = "py-plan"`), or a path
    /// under the repo root (`fixture = "evals/fixtures/py-plan"`).
    pub fixture: String,
    /// Cards put straight into Ready, in order.
    #[serde(default)]
    pub cards: Vec<Card>,
    /// One request that goes through the planner instead of `cards`.
    #[serde(default)]
    pub request: Option<String>,
    /// Shell commands run in the repository after landing; all must exit 0.
    pub pass: Pass,
    /// Programs the case needs; it is skipped when one is missing.
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Pass {
    One(String),
    Many(Vec<String>),
}

impl Pass {
    pub fn commands(&self) -> Vec<&str> {
        match self {
            Pass::One(c) => vec![c.as_str()],
            Pass::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    /// A name other cards can use in `depends_on`.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    /// Shorthand: the card's body, and its title when none is given.
    #[serde(default)]
    pub request: Option<String>,
    /// Earlier cards, by position in `cards` or by `id`.
    #[serde(default)]
    pub depends_on: Vec<Dep>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Dep {
    Index(usize),
    Id(String),
}

impl Card {
    fn title(&self) -> String {
        let t = self
            .title
            .clone()
            .or_else(|| self.request.clone())
            .unwrap_or_default();
        let line = t.lines().next().unwrap_or("").trim();
        line.chars().take(80).collect()
    }

    fn body(&self) -> String {
        self.body
            .clone()
            .or_else(|| self.request.clone())
            .unwrap_or_default()
    }
}

/// Resolves a card's dependencies to positions of earlier cards.
fn dep_positions(cards: &[Card], at: usize) -> Result<Vec<usize>> {
    cards[at]
        .depends_on
        .iter()
        .map(|d| {
            let i = match d {
                Dep::Index(i) => Some(*i),
                Dep::Id(id) => cards.iter().position(|c| c.id.as_deref() == Some(id)),
            };
            match i {
                Some(i) if i < at => Ok(i),
                _ => bail!("card {at} depends on {d:?}, which is not an earlier card"),
            }
        })
        .collect()
}

/// Parses a suite file, failing on an empty suite, a duplicate case name, an
/// unknown key or a case that cannot run.
pub fn parse(text: &str) -> Result<Vec<Case>> {
    let suite: Suite = toml::from_str(text).context("invalid suite file")?;
    anyhow::ensure!(!suite.cases.is_empty(), "suite has no cases");
    let mut seen = HashSet::new();
    for c in &suite.cases {
        anyhow::ensure!(
            seen.insert(c.name.clone()),
            "duplicate case name: {}",
            c.name
        );
        let n = &c.name;
        anyhow::ensure!(
            c.cards.is_empty() != c.request.is_none(),
            "{n}: give either `cards` or `request`"
        );
        anyhow::ensure!(!c.pass.commands().is_empty(), "{n}: `pass` is empty");
        anyhow::ensure!(c.timeout_secs > 0, "{n}: timeout_secs must be positive");
        let f = Path::new(&c.fixture);
        anyhow::ensure!(
            f.is_relative() && !c.fixture.contains(".."),
            "{n}: fixture must be a relative path without `..`"
        );
        for (i, card) in c.cards.iter().enumerate() {
            anyhow::ensure!(!card.title().is_empty(), "{n}: card {i} has no title");
            dep_positions(&c.cards, i).with_context(|| n.clone())?;
        }
    }
    Ok(suite.cases)
}

pub fn load(path: &Path) -> Result<Vec<Case>> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    parse(&text).with_context(|| path.display().to_string())
}

/// Whether suite text holds fixture cases (run by [`run_suite`]) rather than
/// `base` cases (run by `eval::run_suite`).
pub fn is_bench(text: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| t.get("case").and_then(|c| c.as_array()).cloned())
        .is_some_and(|cases| {
            cases
                .iter()
                .any(|c| c.as_table().is_some_and(|t| t.contains_key("fixture")))
        })
}

/// `--suite bench` is `evals/bench.toml` under the repo root; a value with a
/// separator or a `.toml` suffix is a path (relative to the root).
pub fn resolve_suite(root: &Path, value: &str) -> PathBuf {
    let named = !value.contains('/') && !value.contains('\\') && !value.ends_with(".toml");
    let p = if named {
        Path::new("evals").join(format!("{value}.toml"))
    } else {
        PathBuf::from(value)
    };
    if p.is_absolute() {
        p
    } else {
        root.join(p)
    }
}

/// The suite's name as recorded in results: the file stem.
pub fn suite_name(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Keeps only the cases named in `names`, in the order given; all when empty.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BenchStatus {
    Passed,
    Failed,
    Timeout,
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub struct CardCount {
    pub landed: u32,
    pub total: u32,
}

/// One `case` event: the fields of `eval::CaseReport` plus the benchmark's own.
#[derive(Debug, Clone, Serialize)]
pub struct BenchReport {
    pub suite: String,
    pub name: String,
    /// The fixture the case started from.
    pub base: String,
    pub status: BenchStatus,
    pub attempts: u32,
    pub usage: Usage,
    pub cost_usd: f64,
    pub duration_ms: u128,
    /// The throwaway repository is gone; there is no run log to point at.
    pub log: PathBuf,
    pub review_rounds: Option<u32>,
    /// Which repeat of the case this is (0-based).
    pub repeat: u32,
    pub turns: u64,
    pub cards: CardCount,
    pub harn_version: String,
}

#[derive(Debug, Clone)]
pub struct BenchSummary {
    pub reports: Vec<BenchReport>,
    pub results_log: PathBuf,
}

impl BenchSummary {
    /// Skipped cases do not count against the run.
    pub fn all_passed(&self) -> bool {
        self.reports
            .iter()
            .all(|r| matches!(r.status, BenchStatus::Passed | BenchStatus::Skipped))
    }
}

fn harn_version() -> String {
    versions::current_version(&projects::home())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

fn on_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// The first `requires` program that is not installed.
fn missing_requirement(case: &Case) -> Option<&str> {
    case.requires
        .iter()
        .map(String::as_str)
        .find(|p| !on_path(p))
}

/// Runs every command in `dir`; true when all exit 0.
fn run_pass(dir: &Path, commands: &[&str]) -> bool {
    commands.iter().all(|c| {
        Command::new("sh")
            .arg("-c")
            .arg(c)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// A scratch directory that is removed when dropped, whatever happens.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "harn-bench-{}-{}",
            std::process::id(),
            crate::runlog::now_ms()
        ));
        std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| from.display().to_string())? {
        let e = e?;
        let name = e.file_name();
        if matches!(name.to_str(), Some(".git" | "node_modules" | "target")) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        if e.file_type()?.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

fn fixture_dir(root: &Path, fixture: &str) -> PathBuf {
    if fixture.starts_with("evals/") {
        root.join(fixture)
    } else {
        root.join("evals/fixtures").join(fixture)
    }
}

fn section<'a>(doc: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
    let v = doc
        .entry(key)
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if !v.is_table() {
        *v = toml::Value::Table(toml::Table::new());
    }
    v.as_table_mut().unwrap()
}

/// Writes the fixture's `harn.toml` with the agent (and review) settings of
/// `cfg`, and autopilot defaults that queue cards on their own.
fn write_harn_toml(repo: &Path, cfg: &Config) -> Result<()> {
    let path = repo.join(crate::config::FILE_NAME);
    let mut doc: toml::Table = match std::fs::read_to_string(&path) {
        Ok(t) => toml::from_str(&t).with_context(|| path.display().to_string())?,
        Err(_) => toml::Table::new(),
    };
    let strings = |v: &[String]| toml::Value::Array(v.iter().cloned().map(Into::into).collect());
    let a = section(&mut doc, "agent");
    a.insert("command".into(), cfg.agent.command.clone().into());
    if cfg.agent.kind != AgentKind::default() {
        if let Ok(kind) = toml::Value::try_from(cfg.agent.kind) {
            a.insert("kind".into(), kind);
        }
    }
    if let Some(m) = &cfg.agent.model {
        a.insert("model".into(), m.clone().into());
    }
    a.insert(
        "permission_mode".into(),
        cfg.agent.permission_mode.clone().into(),
    );
    a.insert("allowed_tools".into(), strings(&cfg.agent.allowed_tools));
    a.insert("extra_args".into(), strings(&cfg.agent.extra_args));
    a.insert("sandbox".into(), cfg.agent.sandbox.into());
    a.insert(
        "timeout_minutes".into(),
        (cfg.agent.timeout_minutes as i64).into(),
    );
    let ap = section(&mut doc, "autopilot");
    ap.entry("queue").or_insert(true.into());
    // The server only lands what a reviewer approved; without a reviewer the
    // runner merges the cards that reach Review itself.
    let land = if cfg.review.enabled {
        "merge"
    } else {
        "review"
    };
    ap.entry("land").or_insert(land.into());
    ap.entry("push").or_insert("off".into());
    if cfg.review.enabled {
        let r = section(&mut doc, "review");
        r.insert("enabled".into(), true.into());
        r.insert("agent".into(), cfg.review.agent.clone().into());
        r.insert("max_rounds".into(), (cfg.review.max_rounds as i64).into());
    }
    if cfg.max_cost_usd > 0.0 {
        doc.entry("max_cost_usd").or_insert(cfg.max_cost_usd.into());
    }
    std::fs::write(&path, toml::to_string(&doc)?)?;
    Ok(())
}

fn git_in(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    anyhow::ensure!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Result<Value> {
    let (code, v) = app.handle(&method, url, &body.to_string());
    anyhow::ensure!(code == 200, "{method} {url}: {v}");
    Ok(v)
}

/// The board needs nothing more from the worker: no card is running,
/// planning, or Ready and free to start, and none waits on a landing retry.
fn board_idle(app: &App, repo: &Path) -> Result<bool> {
    if call(app, Method::Get, "/api/status", json!(null))?["running"] != 0 {
        return Ok(false);
    }
    let tasks = Board::open(repo).list()?;
    let done: HashSet<&str> = tasks
        .iter()
        .filter(|t| t.column == Column::Done)
        .map(|t| t.id.as_str())
        .collect();
    Ok(!tasks.iter().any(|t| {
        t.planning
            || t.column == Column::Running
            || t.land_retry_at.is_some()
            || (t.column == Column::Ready
                && !t.is_epic()
                && t.depends_on.iter().all(|d| done.contains(d.as_str())))
    }))
}

struct Outcome {
    status: BenchStatus,
    attempts: u32,
    usage: Usage,
    cost_usd: f64,
    turns: u64,
    landed: u32,
    total: u32,
}

fn execute(root: &Path, case: &Case, cfg: &Config, work: &Path) -> Result<Outcome> {
    let repo = work.join("repo");
    copy_dir(&fixture_dir(root, &case.fixture), &repo)?;
    write_harn_toml(&repo, cfg)?;
    git::init(&repo)?;
    git_in(&repo, &["config", "user.name", "harn bench"])?;
    git_in(&repo, &["config", "user.email", "bench@harn.local"])?;
    git_in(&repo, &["config", "commit.gpgsign", "false"])?;
    git::first_commit(&repo, "fixture")?;

    let app: Arc<App> = App::new(work.join("home"));
    let added = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "bench" }),
    )?;
    let pid = added["id"].as_str().unwrap_or("bench").to_string();

    if let Some(request) = &case.request {
        let card = Card {
            id: None,
            title: None,
            body: None,
            request: Some(request.clone()),
            depends_on: vec![],
        };
        let t = call(
            &app,
            Method::Post,
            "/api/tasks",
            json!({ "project": pid, "title": card.title(), "body": request, "column": "backlog" }),
        )?;
        let id = t["id"].as_str().context("card has no id")?;
        call(
            &app,
            Method::Post,
            &format!("/api/tasks/{id}/plan"),
            json!(null),
        )?;
    } else {
        let mut ids: Vec<String> = Vec::new();
        for (i, card) in case.cards.iter().enumerate() {
            let deps: Vec<&String> = dep_positions(&case.cards, i)?
                .into_iter()
                .map(|d| &ids[d])
                .collect();
            let t = call(
                &app,
                Method::Post,
                "/api/tasks",
                json!({
                    "project": pid,
                    "title": card.title(),
                    "body": card.body(),
                    "column": "ready",
                    "dependsOn": deps,
                }),
            )?;
            ids.push(t["id"].as_str().context("card has no id")?.to_string());
        }
    }

    let deadline = Instant::now() + Duration::from_secs(case.timeout_secs);
    let mut quiet = 0;
    let mut timed_out = false;
    let mut merged = HashSet::new();
    loop {
        app.tick()?;
        if !cfg.review.enabled {
            for t in Board::open(&repo).list()? {
                if t.column == Column::Review && merged.insert(t.id.clone()) {
                    // A refused merge leaves the card in Review: not landed.
                    let _ = call(
                        &app,
                        Method::Post,
                        &format!("/api/tasks/{}/merge", t.id),
                        json!(null),
                    );
                }
            }
        }
        // Two idle looks in a row: a card changing hands is not idle.
        quiet = if board_idle(&app, &repo)? {
            quiet + 1
        } else {
            0
        };
        if quiet >= 2 {
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let tasks = Board::open(&repo).list()?;
    let counted = || tasks.iter().filter(|t| !t.is_epic());
    let mut out = Outcome {
        status: BenchStatus::Failed,
        attempts: counted().map(|t| t.attempts).sum(),
        usage: Usage::default(),
        cost_usd: tasks.iter().map(|t| t.cost_usd).sum(),
        turns: 0,
        landed: counted().filter(|t| t.column == Column::Done).count() as u32,
        total: counted().count() as u32,
    };
    for t in &tasks {
        for name in &t.runs {
            let Some(file) = Path::new(name).file_name() else {
                continue;
            };
            let path = runs::runs_dir(&repo).join(file);
            let Ok(events) = runs::read_jsonl(&path) else {
                continue;
            };
            let s = runs::summary(&path, &events);
            out.turns += s["turns"].as_u64().unwrap_or(0);
            if let Ok(u) = serde_json::from_value::<Usage>(s["usage"].clone()) {
                out.usage.add(&u);
            }
        }
    }
    out.status = if timed_out {
        BenchStatus::Timeout
    } else if run_pass(&repo, &case.pass.commands()) {
        BenchStatus::Passed
    } else {
        BenchStatus::Failed
    };
    Ok(out)
}

/// Runs each case and writes one `case` event per case to
/// `.harn/evals/<unix-ms>.jsonl` under the repo containing `cwd`. A failing
/// case does not stop the suite; only setup errors do. The throwaway
/// repository is always removed.
pub fn run_suite(
    cwd: &Path,
    suite_name: &str,
    cases: &[&Case],
    cfg: &Config,
) -> Result<BenchSummary> {
    run_suite_capped(cwd, suite_name, cases, cfg, 0.0)
}

/// [`run_suite`] that stops before the next case once the cases so far cost
/// `max_cost_usd` (0 means no cap), and records a `stopped` event saying why.
pub fn run_suite_capped(
    cwd: &Path,
    suite_name: &str,
    cases: &[&Case],
    cfg: &Config,
    max_cost_usd: f64,
) -> Result<BenchSummary> {
    run_suite_repeated(cwd, suite_name, cases, cfg, max_cost_usd, 1)
}

/// Case/repeat pairs in run order: each case repeated `repeat` times in a row.
fn schedule<'a>(cases: &[&'a Case], repeat: u32) -> Vec<(&'a Case, u32)> {
    cases
        .iter()
        .flat_map(|c| (0..repeat).map(move |i| (*c, i)))
        .collect()
}

/// [`run_suite_capped`] with each case run `repeat` times in a row; the cost
/// cap counts every repeat.
pub fn run_suite_repeated(
    cwd: &Path,
    suite_name: &str,
    cases: &[&Case],
    cfg: &Config,
    max_cost_usd: f64,
    repeat: u32,
) -> Result<BenchSummary> {
    let root = git::repo_root(cwd)?;
    let mut log = RunLog::create_eval(&root)?;
    let version = harn_version();
    let mut reports: Vec<BenchReport> = Vec::new();
    let plan = schedule(cases, repeat);
    for (case, repeat_idx) in plan {
        let spent: f64 = reports.iter().map(|r| r.cost_usd).sum();
        if max_cost_usd > 0.0 && spent >= max_cost_usd {
            let reason = format!(
                "cost cap reached: ${spent:.2} spent, cap ${max_cost_usd:.2}; \
                 {} of {} runs ran",
                reports.len(),
                cases.len() * repeat as usize
            );
            eprintln!("harn: bench stopped: {reason}");
            log.event(
                "stopped",
                &json!({ "suite": suite_name, "reason": reason, "cost_usd": spent }),
            )?;
            break;
        }
        eprintln!("harn: bench case {}", case.name);
        let start = Instant::now();
        let outcome = match missing_requirement(case) {
            Some(program) => {
                eprintln!("harn: skipping {}: {program} is not installed", case.name);
                Outcome {
                    status: BenchStatus::Skipped,
                    attempts: 0,
                    usage: Usage::default(),
                    cost_usd: 0.0,
                    turns: 0,
                    landed: 0,
                    total: 0,
                }
            }
            None => {
                let scratch = Scratch::new()?;
                execute(&root, case, cfg, &scratch.0)?
            }
        };
        let report = BenchReport {
            suite: suite_name.to_string(),
            name: case.name.clone(),
            base: case.fixture.clone(),
            status: outcome.status,
            attempts: outcome.attempts,
            usage: outcome.usage,
            cost_usd: outcome.cost_usd,
            duration_ms: start.elapsed().as_millis(),
            log: PathBuf::new(),
            review_rounds: None,
            repeat: repeat_idx,
            turns: outcome.turns,
            cards: CardCount {
                landed: outcome.landed,
                total: outcome.total,
            },
            harn_version: version.clone(),
        };
        log.event("case", &report)?;
        reports.push(report);
    }
    Ok(BenchSummary {
        reports,
        results_log: log.path.clone(),
    })
}

fn status_str(s: BenchStatus) -> &'static str {
    match s {
        BenchStatus::Passed => "passed",
        BenchStatus::Failed => "failed",
        BenchStatus::Timeout => "timeout",
        BenchStatus::Skipped => "skipped",
    }
}

/// One row per case with the pass rate and mean ± 95% half-width, for runs
/// with `--repeat` above 1. Skipped runs are left out of the rates.
fn render_repeated(summary: &BenchSummary) -> String {
    let mut out = format!(
        "{:<28} {:>6} {:>14} {:>22} {:>18} {:>14}\n",
        "case", "pass", "turns", "tokens", "cost", "time"
    );
    let mut names: Vec<&str> = Vec::new();
    for r in &summary.reports {
        if !names.contains(&r.name.as_str()) {
            names.push(&r.name);
        }
    }
    let (mut passed, mut ran) = (0, 0);
    let (mut tokens, mut cost) = (0u64, 0.0);
    for name in names {
        let g: Vec<&BenchReport> = summary
            .reports
            .iter()
            .filter(|r| r.name == name && r.status != BenchStatus::Skipped)
            .collect();
        if g.is_empty() {
            out.push_str(&format!("{name:<28} {:>6}\n", "skipped"));
            continue;
        }
        let k = g.iter().filter(|r| r.status == BenchStatus::Passed).count();
        passed += k;
        ran += g.len();
        tokens += g.iter().map(|r| r.usage.total()).sum::<u64>();
        cost += g.iter().map(|r| r.cost_usd).sum::<f64>();
        let st = |f: &dyn Fn(&BenchReport) -> f64| {
            summarize(&g.iter().map(|r| f(r)).collect::<Vec<_>>())
        };
        out.push_str(&format!(
            "{name:<28} {:>6} {:>14} {:>22} {:>18} {:>14}\n",
            format!("{k}/{}", g.len()),
            plus_minus(&st(&|r| r.turns as f64), 1),
            plus_minus(&st(&|r| r.usage.total() as f64), 0),
            plus_minus(&st(&|r| r.cost_usd), 4),
            plus_minus(&st(&|r| r.duration_ms as f64 / 1000.0), 0) + "s",
        ));
    }
    out.push_str(&format!(
        "{:<28} {:>6} {:>14} {tokens:>22} {cost:>18.4} {:>14}\n",
        "total",
        format!("{passed}/{ran}"),
        "",
        ""
    ));
    out.push_str(&format!("results:  {}\n", summary.results_log.display()));
    out
}

/// A table with one row per case and a total row with the pass rate.
pub fn render(summary: &BenchSummary) -> String {
    if summary.reports.iter().any(|r| r.repeat > 0) {
        return render_repeated(summary);
    }
    let row = |name: &str, status: &str, cards: &str, turns: String, tokens: u64, cost, secs| {
        format!("{name:<28} {status:<8} {cards:>7} {turns:>6} {tokens:>10} {cost:>9.4} {secs:>7}\n")
    };
    let mut out = format!(
        "{:<28} {:<8} {:>7} {:>6} {:>10} {:>9} {:>7}\n",
        "case", "status", "cards", "turns", "tokens", "cost", "time"
    );
    let (mut passed, mut ran, mut turns, mut tokens, mut cost, mut ms) = (0, 0, 0, 0, 0.0, 0);
    for r in &summary.reports {
        if r.status != BenchStatus::Skipped {
            ran += 1;
        }
        if r.status == BenchStatus::Passed {
            passed += 1;
        }
        turns += r.turns;
        tokens += r.usage.total();
        cost += r.cost_usd;
        ms += r.duration_ms;
        out.push_str(&row(
            &r.name,
            status_str(r.status),
            &format!("{}/{}", r.cards.landed, r.cards.total),
            r.turns.to_string(),
            r.usage.total(),
            r.cost_usd,
            format!("{}s", r.duration_ms / 1000),
        ));
    }
    out.push_str(&row(
        "total",
        &format!("{passed}/{ran}"),
        "",
        turns.to_string(),
        tokens,
        cost,
        format!("{}s", ms / 1000),
    ));
    out.push_str(&format!("results:  {}\n", summary.results_log.display()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_harn_toml_keeps_a_non_default_kind() {
        for (kind, name) in [(AgentKind::Cursor, "cursor"), (AgentKind::Codex, "codex")] {
            let d = tempfile::tempdir().unwrap();
            let mut cfg = Config::default();
            cfg.agent.kind = kind;
            write_harn_toml(d.path(), &cfg).unwrap();
            let text = std::fs::read_to_string(d.path().join("harn.toml")).unwrap();
            assert!(text.contains(&format!("kind = \"{name}\"")), "{text}");
        }
        let d = tempfile::tempdir().unwrap();
        write_harn_toml(d.path(), &Config::default()).unwrap();
        let text = std::fs::read_to_string(d.path().join("harn.toml")).unwrap();
        assert!(!text.contains("kind ="), "{text}");
    }

    const VALID: &str = r#"
[[case]]
name = "two"
fixture = "py-plan"
pass = ["true", "true"]
requires = ["python3"]
timeout_secs = 60
cards = [
  { title = "a", body = "do a" },
  { title = "b", depends_on = [0] },
]

[[case]]
name = "planned"
fixture = "evals/fixtures/py-plan"
request = "do it"
pass = "true"
"#;

    #[test]
    fn parse_accepts_a_valid_suite() {
        let cases = parse(VALID).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].cards[1].depends_on, vec![Dep::Index(0)]);
        assert_eq!(cases[0].timeout_secs, 60);
        assert_eq!(cases[1].timeout_secs, DEFAULT_TIMEOUT_SECS);
        assert_eq!(cases[1].pass.commands(), vec!["true"]);
    }

    #[test]
    fn parse_accepts_card_ids_and_requests() {
        let cases = parse(
            "[[case]]\nname='x'\nfixture='f'\npass='true'\n\
             cards=[{id='a',request='first'},{id='b',request='second',depends_on=['a']}]",
        )
        .unwrap();
        assert_eq!(cases[0].cards[1].title(), "second");
        assert_eq!(dep_positions(&cases[0].cards, 1).unwrap(), vec![0]);
    }

    #[test]
    fn parse_rejects_bad_suites() {
        assert!(parse("").is_err(), "empty suite");
        assert!(parse(&VALID.replace("timeout_secs", "timeout")).is_err());
        assert!(parse(&format!(
            "{VALID}\n[[case]]\nname='two'\nfixture='f'\npass='true'\nrequest='r'"
        ))
        .unwrap_err()
        .to_string()
        .contains("duplicate"));
        assert!(parse(&VALID.replace("depends_on = [0]", "depends_on = [1]")).is_err());
        assert!(parse("[[case]]\nname='x'\nfixture='f'\npass='true'").is_err());
        assert!(parse("[[case]]\nname='x'\nfixture='../f'\npass='true'\nrequest='r'").is_err());
    }

    #[test]
    fn is_bench_tells_fixture_suites_from_base_suites() {
        assert!(is_bench(VALID));
        assert!(!is_bench("[[case]]\nname='x'\nbase='abc'\ntask='t'"));
    }

    #[test]
    fn a_name_resolves_under_evals_and_a_path_stays_a_path() {
        let root = Path::new("/r");
        assert_eq!(resolve_suite(root, "bench"), root.join("evals/bench.toml"));
        assert_eq!(resolve_suite(root, "x/y.toml"), root.join("x/y.toml"));
        assert_eq!(resolve_suite(root, "y.toml"), root.join("y.toml"));
        assert_eq!(resolve_suite(root, "evals/z"), root.join("evals/z"));
        assert_eq!(
            resolve_suite(root, "/abs/s.toml"),
            PathBuf::from("/abs/s.toml")
        );
    }

    #[test]
    fn the_shipped_bench_suite_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/bench.toml");
        let text = std::fs::read_to_string(path).unwrap();
        assert!(is_bench(&text));
        assert!(!parse(&text).unwrap().is_empty());
    }

    #[test]
    fn the_pass_commands_decide() {
        let d = tempfile::tempdir().unwrap();
        assert!(run_pass(d.path(), &["true", "test -d ."]));
        assert!(!run_pass(d.path(), &["true", "false"]));
    }

    #[test]
    fn a_missing_program_is_skipped_not_failed() {
        let d = tempfile::tempdir().unwrap();
        git::init(d.path()).unwrap();
        let cases = parse(
            "[[case]]\nname='s'\nfixture='f'\nrequest='r'\npass='true'\n\
             requires=['no-such-program-for-harn-bench']",
        )
        .unwrap();
        let refs: Vec<&Case> = cases.iter().collect();
        let s = run_suite(d.path(), "t", &refs, &Config::default()).unwrap();
        assert_eq!(s.reports[0].status, BenchStatus::Skipped);
        assert!(s.all_passed());
        let lines = runs::read_jsonl(&s.results_log).unwrap();
        assert_eq!(lines[0]["event"], "case");
        assert_eq!(lines[0]["status"], "skipped");
        assert_eq!(lines[0]["suite"], "t");
        assert!(render(&s).contains("skipped"));
    }

    #[test]
    fn repeats_run_in_a_row_and_render_one_row() {
        let d = tempfile::tempdir().unwrap();
        git::init(d.path()).unwrap();
        let cases = parse(
            "[[case]]\nname='s'\nfixture='f'\nrequest='r'\npass='true'\n\
             requires=['no-such-program-for-harn-bench']",
        )
        .unwrap();
        let refs: Vec<&Case> = cases.iter().collect();
        let s = run_suite_repeated(d.path(), "t", &refs, &Config::default(), 0.0, 2).unwrap();
        let repeats: Vec<u32> = s.reports.iter().map(|r| r.repeat).collect();
        assert_eq!(repeats, [0, 1]);
        let lines = runs::read_jsonl(&s.results_log).unwrap();
        assert_eq!(lines[1]["repeat"], 1);
        let out = render(&s);
        assert_eq!(
            out.lines().filter(|l| l.starts_with("s ")).count(),
            1,
            "{out}"
        );
    }

    #[test]
    fn schedule_repeats_each_case_in_a_row() {
        let cases = parse(&format!(
            "{VALID}\n[[case]]\nname='three'\nfixture='f'\npass='true'\nrequest='r'"
        ))
        .unwrap();
        let refs: Vec<&Case> = cases.iter().collect();
        let got: Vec<(&str, u32)> = schedule(&refs, 2)
            .into_iter()
            .map(|(c, i)| (c.name.as_str(), i))
            .collect();
        assert_eq!(got.len(), cases.len() * 2);
        for pair in got.chunks(2) {
            assert_eq!(pair[0].0, pair[1].0);
            assert_eq!((pair[0].1, pair[1].1), (0, 1));
        }
    }
}
