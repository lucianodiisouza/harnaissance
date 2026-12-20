//! `harn serve`: an HTTP API over projects, their boards, runs and evals, and
//! a worker that takes Ready tasks in order and runs them, up to
//! `max_parallel` agents at once across all projects.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::agent;
use crate::approvals::{self, Step};
use crate::assistant::{self, Action, Sessions};
use crate::board::{self, Board, ChatEntry, Column, Kind, RouteRecord, Source, Task};
use crate::config::{self, AskMode, Config, RouteRole};
use crate::container;
use crate::deploy;
use crate::errlog;
use crate::gh;
use crate::git;
use crate::github;
use crate::inbox;
use crate::land;
use crate::memory;
use crate::planner;
use crate::projects::{AuthMode, Project, Registry, Settings};
use crate::remote;
use crate::routing;
use crate::run::{self, Status};
use crate::runs;
use crate::secrets;
use crate::update;
use crate::verify;

/// The latest steps of an agent at work: tool calls, its notes, failures.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Live {
    /// The last few feed lines, oldest first; the last is what it is doing.
    pub steps: Vec<String>,
    /// Steps since it started.
    pub count: usize,
    /// Started, ms since the epoch.
    pub since: u64,
}

const LIVE_STEPS: usize = 6;

pub struct App {
    pub reg: Registry,
    /// Serializes every read-modify-write of task files.
    lock: Mutex<()>,
    /// One gate per project id: two cards of a project never land at once.
    /// Held across the checks, so it is never taken while holding `lock`.
    landing: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Ids of tasks whose agent is running in this process.
    running: Mutex<HashSet<String>>,
    /// The cancel handle of each running card, by id, set by `stop`.
    cancels: Mutex<HashMap<String, agent::Cancel>>,
    /// Messages for running agents, by card id.
    steers: Mutex<HashMap<String, agent::Steer>>,
    /// What each answering chat session or planning card is doing, by id.
    live: Mutex<HashMap<String, Live>>,
    /// The reply each chat session is writing right now.
    drafts: Mutex<HashMap<String, String>>,
    /// Set when an agent hit the provider's usage limit: no card starts
    /// until then.
    pause: Mutex<Pause>,
    /// Routes cooling down after a usage limit, by route name: when the limit
    /// lifts (epoch ms) and the limits hit in a row. Other routes keep going.
    cooling: Mutex<BTreeMap<String, (u64, u32)>>,
    /// Forces finish mode on or off regardless of the usage-limit windows;
    /// `None` leaves the decision automatic.
    finish_override: Mutex<Option<bool>>,
    /// The web app's folder, when this server serves one.
    web: std::sync::OnceLock<PathBuf>,
    /// Updating and restarting this server.
    update: Mutex<update::State>,
    /// A handle to the `Arc` this app lives in, for background work started
    /// from a request.
    this: std::sync::OnceLock<std::sync::Weak<App>>,
    /// The last push of each project, by project id.
    pushes: Mutex<HashMap<String, PushRun>>,
    /// Ids of projects with a deploy running now.
    deploying: Mutex<HashSet<String>>,
    /// Holds the machine awake while `running` is non-empty.
    power: Mutex<crate::power::Hold>,
    /// Whether this server was started with `--insecure-no-auth`.
    insecure: std::sync::OnceLock<bool>,
    /// GitHub's state of each card's PR, cached for a short TTL.
    inbox: inbox::Cache,
    /// Logged-in sessions, by opaque session id. In memory only: restarting
    /// `harn serve` logs everyone out.
    sessions: Mutex<HashMap<String, Session>>,
    /// Consecutive failed logins, by lowercased username, for backoff.
    login_attempts: Mutex<HashMap<String, LoginAttempts>>,
    /// A password login awaiting its TOTP step, by opaque pending id.
    pending_logins: Mutex<HashMap<String, PendingLogin>>,
    /// Cloudflare Access's JWKS for `AuthMode::Proxy`, cached by team
    /// domain for [`CF_JWKS_TTL`] so every request does not refetch it.
    cf_jwks: Mutex<Option<CfJwks>>,
    /// OIDC logins sent to the provider and not yet back, by `state`.
    oidc_pending: Mutex<HashMap<String, OidcPending>>,
    /// When `check_prs` last ran: it shells out to `gh`, so it does not run
    /// on every tick.
    pr_checked: Mutex<std::time::Instant>,
    /// When each project's GitHub issues were last polled, by project id.
    issues_checked: Mutex<HashMap<String, std::time::Instant>>,
    /// Outstanding GitHub OAuth `state` values, by value, to their expiry
    /// (epoch ms): CSRF protection for the login redirect, consumed once by
    /// the callback.
    oauth_states: Mutex<HashMap<String, u64>>,
    /// What the callback route asks GitHub through: the real thing, unless
    /// a test swaps in a fake with [`App::set_github_client`].
    github_client: Mutex<Arc<dyn github::Client>>,
    /// The agent CLIs found at start, or at the last refresh.
    catalog: Mutex<Vec<crate::catalog::Entry>>,
    /// When cleanup, orphan sweeping and disk relief last ran.
    cleanup: Mutex<CleanupState>,
    /// Each project's worktree and build folder bytes, with when measured.
    usage: Mutex<HashMap<String, (std::time::Instant, u64, u64)>>,
    /// Ids of projects whose scheduled bench run is in flight.
    benching: Mutex<HashSet<String>>,
    /// When a project's scheduled bench run last failed to run at all
    /// (ms), so a broken suite is retried once per interval, not each tick.
    bench_failed: Mutex<HashMap<String, u64>>,
}

/// Every known agent CLI, looked up on `PATH`.
fn detect_catalog() -> Vec<crate::catalog::Entry> {
    [
        (config::AgentKind::Claude, "claude"),
        (config::AgentKind::Codex, "codex"),
        (config::AgentKind::Amp, "amp"),
        (config::AgentKind::Cursor, "cursor-agent"),
    ]
    .into_iter()
    .map(|(k, c)| crate::catalog::detect(k, c))
    .collect()
}

/// What `oidc_login` remembers until the provider redirects back.
struct OidcPending {
    verifier: String,
    nonce: String,
    /// Epoch ms, for `PENDING_LOGIN_TTL_MS`.
    at: u64,
}

/// A cached Cloudflare Access JWKS, keyed by the team domain it came from.
struct CfJwks {
    team_domain: String,
    json: String,
    fetched_at: std::time::Instant,
}

/// How long a fetched Cloudflare Access JWKS is trusted before refetching.
const CF_JWKS_TTL: Duration = Duration::from_secs(3600);

/// A logged-in session: who, its CSRF value (double-submit), and when it
/// expires (epoch ms).
#[derive(Debug, Clone)]
struct Session {
    csrf: String,
    expires_at: u64,
}

/// A password login that matched but is waiting on a TOTP code or recovery
/// code before a session is issued.
#[derive(Debug, Clone)]
struct PendingLogin {
    username: String,
    /// Epoch ms it was created, for `PENDING_LOGIN_TTL_MS`.
    at: u64,
    /// Set when `require_totp` is on and no factor is active: the id is
    /// only good for the TOTP enroll and confirm routes, not a code step.
    enroll: bool,
}

const PENDING_LOGIN_TTL_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Default)]
struct LoginAttempts {
    failures: u32,
    /// Epoch ms of the last failure, for the backoff window.
    at: u64,
}

/// The seconds a login must wait after `failures` consecutive bad attempts,
/// 0 meaning it is not currently blocked.
const LOGIN_BACKOFF_THRESHOLD: u32 = 5;

fn login_backoff_secs(failures: u32) -> u64 {
    if failures < LOGIN_BACKOFF_THRESHOLD {
        return 0;
    }
    1u64 << (failures - LOGIN_BACKOFF_THRESHOLD).min(6)
}

/// The request's `Cookie`, `X-CSRF-Token` and `Authorization` headers, plus
/// what `AuthMode::Proxy` needs, as seen by `respond()`.
#[derive(Debug, Default, Clone)]
pub struct Auth<'a> {
    pub cookie: Option<&'a str>,
    pub csrf: Option<&'a str>,
    /// The token after `Bearer `, not the whole header.
    pub bearer: Option<&'a str>,
    /// Every request header, lowercased by name. `AuthMode::Proxy`'s
    /// identity header name is configurable (per project settings), and
    /// Cloudflare Access's `Cf-Access-Jwt-Assertion` is only read in that
    /// mode, so both are looked up here rather than pulled out eagerly.
    pub headers: HashMap<String, String>,
    /// The connecting peer's address, for `AuthMode::Proxy`'s trusted-proxy
    /// check. `None` for a caller that does not go through a real socket
    /// (tests, `App::handle`).
    pub peer: Option<std::net::IpAddr>,
}

impl Auth<'_> {
    /// A request header's value, by name, case-insensitively.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_lowercase()).map(String::as_str)
    }
}

/// A project's push to its remote: running now, or how the last one ended.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRun {
    pub pushing: bool,
    pub error: Option<String>,
    pub message: Option<String>,
    /// Epoch ms the last push ended.
    pub at: Option<u64>,
}

/// How long `check_prs` waits between runs.
const PR_CHECK_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct Pause {
    /// Epoch ms; 0 when not paused.
    until: u64,
    reason: String,
    /// Limits hit in a row, for the backoff when the reset time is unknown.
    strikes: u32,
}

/// Why the worker is holding new cards back, if it is. `kind` is one of
/// `"restarting"`, `"paused"`, `"usage_limit"`, `"budget"`, or (reported
/// separately, not a full stop) `"finish_mode"`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hold {
    pub kind: &'static str,
    pub reason: String,
    /// Epoch ms when it lifts on its own, if known.
    pub until: Option<u64>,
}

/// An HTTP error: status code and message.
#[derive(Debug)]
struct Fail(u16, String);

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail(500, format!("{e:#}"))
    }
}

fn no_source() -> Fail {
    conflict("no source checkout to update from: run `harn service install` from one")
}

/// When the newest result file of bench suite `name` under `root` started
/// (ms), read from its `<unix-ms>.jsonl` name; files with no case of that
/// suite are ignored.
fn last_bench_ms(root: &Path, name: &str) -> Option<u64> {
    let dir = runs::evals_dir(root);
    runs::list_jsonl(&dir).into_iter().find_map(|f| {
        let started: u64 = f.split('.').next()?.parse().ok()?;
        let events = runs::read_jsonl(&dir.join(&f)).ok()?;
        events
            .iter()
            .any(|e| e["event"] == "case" && e["suite"] == name)
            .then_some(started)
    })
}

fn bad(msg: impl Into<String>) -> Fail {
    Fail(400, msg.into())
}
fn conflict(msg: impl Into<String>) -> Fail {
    Fail(409, msg.into())
}
fn not_found() -> Fail {
    Fail(404, "not found".into())
}

/// A marker so [`merge_task`] can tell "the task is gone" (404) apart from
/// every other failure of [`App::try_land`] (409), which only it sees as a
/// plain [`anyhow::Error`].
#[derive(Debug)]
struct NotFoundErr;

impl std::fmt::Display for NotFoundErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not found")
    }
}

impl std::error::Error for NotFoundErr {}

fn not_found_err() -> anyhow::Error {
    NotFoundErr.into()
}

type Reply = std::result::Result<Value, Fail>;

/// The `pending` login id in a JSON request body, if it carries one.
/// The short smoke check after a successful deploy: the verifier looks at
/// the deployed URL only. Logged beside the card's last run (or a log of its
/// own); returns the note for the card and what it cost.
fn smoke_after_deploy(root: &Path, cfg: &Config, url: &str, card: Option<&str>) -> (String, f64) {
    let vcfg = match cfg.for_agent(&cfg.verify.agent) {
        Ok(c) => c,
        Err(e) => return (format!("Smoke check skipped: {e:#}"), 0.0),
    };
    let last_run = card
        .and_then(|id| Board::open(root).get(id).ok().flatten())
        .and_then(|t| t.runs.last().cloned())
        .map(|n| runs::runs_dir(root).join(n))
        .filter(|p| p.is_file());
    let log = match last_run {
        Some(p) => crate::runlog::RunLog::append(&p),
        None => crate::runlog::RunLog::create(root, "smoke"),
    };
    let Ok(mut log) = log else {
        return ("Smoke check skipped: cannot write the run log".into(), 0.0);
    };
    let shots = log
        .path
        .with_extension("shots")
        .join(format!("smoke-{}", crate::runlog::now_ms()));
    match verify::smoke(root, &vcfg, url, &shots, &mut |_| {}) {
        Ok(out) => {
            let _ = log.event("smoke", &out.event());
            let line = if out.passed() {
                format!("Smoke check passed at {url}: {}", out.summary())
            } else {
                format!("Smoke check failed at {url}: {}", out.summary())
            };
            (line, out.cost_usd)
        }
        Err(e) => {
            let _ = log.event(
                "smoke",
                &json!({ "url": url, "passed": false, "error": format!("{e:#}") }),
            );
            (format!("Smoke check could not run at {url}: {e:#}"), 0.0)
        }
    }
}

fn pending_id_in(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("pending")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Automatic land attempts (rebase requeues and backoff retries) before
/// autopilot leaves an approved card in Review for a person.
const MAX_LAND_ATTEMPTS: u32 = 5;

/// How long autopilot waits before retrying a transient land failure:
/// doubling from 1 minute, capped at 32.
fn land_backoff_ms(attempts: u32) -> u64 {
    60_000 * (1u64 << attempts.saturating_sub(1).min(5))
}

/// When a usage limit lifts: a minute after `reset` (epoch ms) when it is
/// known, else a backoff of 15, 30, then 60 minutes by `strikes` in a row.
fn lift_time(now: u64, reset: u64, strikes: u32) -> u64 {
    if reset > now {
        reset + 60_000
    } else {
        now + 15 * 60_000 * (1u64 << (strikes.max(1) - 1).min(2))
    }
}

/// Stores the routes a run used on its card, one record per run and role.
fn record_routes(t: &mut Task, s: &run::Summary) {
    let run = s
        .log
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for r in &s.routes {
        t.record_route(RouteRecord {
            run: run.clone(),
            role: r.role.clone(),
            route: r.route.clone(),
            reason: r.reason.clone(),
            cost_usd: r.cost_usd,
        });
    }
}

/// Per route: how many cards ran on it and what it cost, dearest first.
fn route_totals(tasks: &[Task]) -> Vec<Value> {
    let mut by: HashMap<&str, (usize, f64)> = HashMap::new();
    for t in tasks {
        let mut seen = HashSet::new();
        for r in &t.routes {
            let e = by.entry(r.route.as_str()).or_default();
            if seen.insert(r.route.as_str()) {
                e.0 += 1;
            }
            e.1 += r.cost_usd;
        }
    }
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1).then(a.0.cmp(b.0)));
    rows.into_iter()
        .map(|(name, (cards, cost))| json!({"route": name, "cards": cards, "costUsd": cost}))
        .collect()
}

impl App {
    pub fn new(home: PathBuf) -> Arc<Self> {
        let app = Arc::new(Self {
            reg: Registry::new(home),
            lock: Mutex::new(()),
            landing: Mutex::new(HashMap::new()),
            running: Mutex::new(HashSet::new()),
            cancels: Mutex::new(HashMap::new()),
            steers: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            drafts: Mutex::new(HashMap::new()),
            pause: Mutex::new(Pause::default()),
            cooling: Mutex::new(BTreeMap::new()),
            finish_override: Mutex::new(None),
            web: std::sync::OnceLock::new(),
            update: Mutex::new(update::State {
                step: "idle".into(),
                ..Default::default()
            }),
            this: std::sync::OnceLock::new(),
            pushes: Mutex::new(HashMap::new()),
            deploying: Mutex::new(HashSet::new()),
            power: Mutex::new(crate::power::Hold::default()),
            insecure: std::sync::OnceLock::new(),
            inbox: inbox::Cache::default(),
            sessions: Mutex::new(HashMap::new()),
            login_attempts: Mutex::new(HashMap::new()),
            pending_logins: Mutex::new(HashMap::new()),
            cf_jwks: Mutex::new(None),
            oidc_pending: Mutex::new(HashMap::new()),
            pr_checked: Mutex::new(
                std::time::Instant::now()
                    .checked_sub(PR_CHECK_INTERVAL)
                    .unwrap_or_else(std::time::Instant::now),
            ),
            issues_checked: Mutex::new(HashMap::new()),
            oauth_states: Mutex::new(HashMap::new()),
            github_client: Mutex::new(Arc::new(github::Http)),
            catalog: Mutex::new(detect_catalog()),
            cleanup: Mutex::new(CleanupState::default()),
            usage: Mutex::new(HashMap::new()),
            benching: Mutex::new(HashSet::new()),
            bench_failed: Mutex::new(HashMap::new()),
        });
        let _ = app.this.set(Arc::downgrade(&app));
        app
    }

    /// Tasks left in Running by a previous server go to Failed.
    pub fn recover(&self) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let projects = self.reg.list()?;
        for p in projects.iter().cloned() {
            let board = Board::open(&p.path);
            // Cards from before card numbers get theirs.
            board.backfill()?;
            for mut t in board.list()? {
                if t.planning {
                    t.planning = false;
                    t.error = Some("interrupted: the server stopped while planning".into());
                    board.save(&mut t)?;
                }
                if t.column == Column::Running {
                    let auto = Config::load(&p.path)
                        .map(|c| {
                            c.autopilot.queue
                                || matches!(
                                    c.autopilot.land,
                                    config::Land::Merge | config::Land::Pr
                                )
                        })
                        .unwrap_or(false);
                    if auto && t.feedback.is_none() {
                        // On autopilot nobody may be around to press Retry.
                        // Keep the branch and worktree if they still exist on
                        // disk: the next run continues where it left off.
                        let keep = t.worktree.as_ref().is_some_and(|w| w.exists());
                        let note = if keep {
                            "The server stopped while this ran. Continuing on its branch."
                        } else {
                            clear_branch(&p, &mut t)?;
                            "The server stopped while this ran. Back in Ready to start over."
                        };
                        if let Some(notes) = t.pending.take() {
                            resend(&board, &mut t, notes);
                        }
                        t.column = Column::Ready;
                        board.save(&mut t)?;
                        board.post(&t.id, &ChatEntry::new("harn", "status", note))?;
                    } else {
                        t.column = Column::Failed;
                        t.error =
                            Some("interrupted: the server stopped while this task ran".into());
                        board.save(&mut t)?;
                    }
                }
            }
            let sessions = Sessions::open(&p.path);
            for mut s in sessions.list()? {
                if s.busy {
                    s.busy = false;
                    sessions.save(&mut s)?;
                    sessions.post(
                        &s.id,
                        &ChatEntry::new(
                            "harn",
                            "error",
                            "The server stopped before I answered. Send it again.",
                        ),
                    )?;
                }
            }
        }
        remove_orphan_containers(&projects);
        Ok(())
    }

    /// Every task of every project in `project_id`'s group, or just that
    /// project's own board when it is in no group.
    fn group_tasks(&self, project_id: &str) -> Result<Vec<Task>> {
        let projects = self.reg.list()?;
        let gid = projects
            .iter()
            .find(|p| p.id == project_id)
            .ok_or_else(|| anyhow!("no project {project_id}"))?
            .group_id
            .clone();
        let mut out = Vec::new();
        for p in projects {
            if p.id == project_id || (gid.is_some() && p.group_id == gid) {
                out.extend(Board::open(&p.path).list()?);
            }
        }
        Ok(out)
    }

    /// Cards of the other projects in the task's group, each with its
    /// project's name and card prefix, for the dependency picker.
    fn group_cards(&self, id: &str) -> Reply {
        let (p, _, _) = self.task(id)?;
        let Some(gid) = p.group_id.clone() else {
            return Ok(json!([]));
        };
        let mut out = Vec::new();
        for q in self.reg.list()? {
            if q.id == p.id || q.group_id.as_deref() != Some(gid.as_str()) {
                continue;
            }
            let prefix = Config::load(&q.path)
                .map(|c| c.board.prefix)
                .unwrap_or_default();
            for t in Board::open(&q.path).list()? {
                let mut v = json!(t);
                v["projectName"] = json!(q.name);
                v["prefix"] = json!(prefix);
                out.push(v);
            }
        }
        Ok(json!(out))
    }

    fn find(&self, id: &str) -> Result<Option<(Project, Board, Task)>> {
        for p in self.reg.list()? {
            let board = Board::open(&p.path);
            if let Some(t) = board.get(id)? {
                return Ok(Some((p, board, t)));
            }
        }
        Ok(None)
    }

    /// Loads task `id` from `project`, applies `f` and saves it, under the lock.
    /// Does nothing if the task was deleted meanwhile.
    fn update(&self, project: &Project, id: &str, f: impl FnOnce(&mut Task)) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let board = Board::open(&project.path);
        if let Some(mut t) = board.get(id)? {
            f(&mut t);
            board.save(&mut t)?;
        }
        Ok(())
    }

    /// A person's forced on/off for finish mode, overriding the automatic
    /// decision from the usage-limit windows. `None` is automatic.
    pub fn finish_override(&self) -> Option<bool> {
        *self.finish_override.lock().unwrap()
    }

    pub fn set_finish_override(&self, v: Option<bool>) {
        *self.finish_override.lock().unwrap() = v;
    }

    /// Whether finish mode is active for `limits`: the override if a person
    /// set one, otherwise the automatic decision from the usage-limit
    /// windows the CLI last reported.
    fn finish_active(&self, limits: &config::Limits, now: u64) -> bool {
        self.finish_override()
            .unwrap_or_else(|| crate::finish::active(&agent::rate_limits(), limits, now))
    }

    /// Finish mode's status for the UI: the hold plus every project whose own
    /// `[limits]` (or the override) says it is active; `None` when no project is.
    pub fn finish_status(&self) -> Result<Option<Value>> {
        let now = crate::runlog::now_ms() as u64;
        self.finish_status_with(|limits| self.finish_active(limits, now))
    }

    fn finish_status_with(
        &self,
        active: impl Fn(&config::Limits) -> bool,
    ) -> Result<Option<Value>> {
        let mut projects = Vec::new();
        for p in self.reg.list()? {
            let limits = Config::load(&p.path).map(|c| c.limits).unwrap_or_default();
            if active(&limits) {
                projects.push(json!({ "id": p.id, "name": p.name }));
            }
        }
        if projects.is_empty() {
            return Ok(None);
        }
        Ok(Some(json!({
            "kind": "finish_mode",
            "reason": "Near the Claude usage limit: cards already underway keep going, \
                       fresh cards wait.",
            "until": null,
            "projects": projects,
        })))
    }

    /// Starts Ready tasks while there are free slots. Returns how many started.
    /// What keeps the worker from starting cards right now, if anything.
    pub fn hold(&self) -> Result<Option<Hold>> {
        if self.update.lock().unwrap().step == "waiting" {
            return Ok(Some(Hold {
                kind: "restarting",
                reason: "Restarting once the running agents finish; nothing new starts.".into(),
                until: None,
            }));
        }
        if self.reg.paused() {
            return Ok(Some(Hold {
                kind: "paused",
                reason: "Paused from the board: running cards finish, nothing new starts.".into(),
                until: None,
            }));
        }
        let now = crate::runlog::now_ms() as u64;
        {
            let p = self.pause.lock().unwrap();
            if p.until > now {
                return Ok(Some(Hold {
                    kind: "usage_limit",
                    reason: p.reason.clone(),
                    until: Some(p.until),
                }));
            }
        }
        let settings = self.reg.settings()?;
        if settings.daily_budget_usd > 0.0 {
            let spent = self.reg.spent_since_day_before(now)?;
            if spent >= settings.daily_budget_usd {
                return Ok(Some(Hold {
                    kind: "budget",
                    reason: format!(
                        "${spent:.2} spent in the last 24 hours, budget ${:.2}",
                        settings.daily_budget_usd
                    ),
                    until: None,
                }));
            }
        }
        self.disk_hold()
    }

    /// Once a day, past `digestHour` local time, pushes a summary of what
    /// happened across every project overnight.
    fn send_digest_if_due(&self) -> Result<()> {
        let settings = self.reg.settings()?;
        if !settings.digest_enabled {
            return Ok(());
        }
        let (today, hour) = local_now()?;
        let last_sent = self.reg.digest_last_sent()?;
        if !digest_due(last_sent.as_deref(), &today, hour, settings.digest_hour) {
            return Ok(());
        }
        let now = crate::runlog::now_ms() as u64;
        let text = compose_digest(&self.reg, now, self.hold()?)?;
        self.reg.notify_push("Morning digest", &text);
        self.reg.set_digest_last_sent(&today)
    }

    pub fn tick(self: &Arc<Self>) -> Result<usize> {
        self.restart_when_idle();
        if let Err(e) = self.send_digest_if_due() {
            eprintln!("harn serve: digest: {e:#}");
        }
        if let Err(e) = self.file_errors() {
            eprintln!("harn serve: filing error cards: {e:#}");
        }
        self.check_prs()?;
        self.check_issues();
        self.check_slack();
        self.check_pr_feedback();
        self.check_answers();
        self.cleanup_tick();
        self.relieve_disk();
        if self.hold()?.is_some() {
            return Ok(0);
        }
        let review_only = self.reg.review_only();
        if !review_only {
            self.check_goals()?;
            self.check_bench()?;
        }
        self.check_land_retries()?;
        let max = self.reg.settings()?.max_parallel as usize;
        let free = max.saturating_sub(self.running.lock().unwrap().len());
        if free == 0 {
            return Ok(0);
        }
        let mut picked = Vec::new();
        let mut to_plan = None;
        {
            let _g = self.lock.lock().unwrap();
            let now = crate::runlog::now_ms() as u64;
            // A run or plan that hit the usage limit may have paused the
            // worker since the hold check above: start nothing then.
            if self.pause.lock().unwrap().until > now {
                return Ok(0);
            }
            let mut ready = Vec::new();
            let mut backlog = Vec::new();
            let mut planning = false;
            let mut done = HashSet::new();
            let mut running_touches = Vec::new();
            let mut finishing: HashMap<String, bool> = HashMap::new();
            for p in self.reg.list()? {
                let cfg = Config::load(&p.path).ok();
                let auto_plan = !review_only && cfg.as_ref().is_some_and(|c| c.autopilot.plan);
                let limits = cfg.map(|c| c.limits).unwrap_or_default();
                let finish = self.finish_active(&limits, now);
                finishing.insert(p.id.clone(), finish);
                let tasks = Board::open(&p.path).list()?;
                let epics: HashSet<&str> = tasks
                    .iter()
                    .filter(|t| t.is_epic())
                    .map(|t| t.id.as_str())
                    .collect();
                for t in tasks.iter().cloned() {
                    planning |= t.planning;
                    if t.column == Column::Done {
                        done.insert(t.id.clone());
                    }
                    if t.column == Column::Running {
                        running_touches.push(t.touches.clone());
                    }
                    if t.column == Column::Ready
                        && !t.is_epic()
                        && !t.paused
                        && t.questions.is_none()
                    {
                        if !review_only || is_rework(&t) {
                            ready.push((p.clone(), t));
                        }
                    } else if auto_plan && !finish && unplanned(&t, &epics) {
                        backlog.push((p.clone(), t));
                    }
                }
            }
            let active_for = |p: &Project| *finishing.get(&p.id).unwrap_or(&false);
            for (p, mut t) in pick_ready(ready, &done, free, &mut running_touches, active_for) {
                t.column = Column::Running;
                t.error = None;
                Board::open(&p.path).save(&mut t)?;
                self.cancels
                    .lock()
                    .unwrap()
                    .insert(t.id.clone(), agent::Cancel::new());
                self.running.lock().unwrap().insert(t.id.clone());
                picked.push((p, t));
            }
            // A slot is still free and Ready is empty: plan the next Backlog
            // card, one at a time, so planning keeps pace with the work.
            if picked.len() < free && !planning {
                backlog.sort_by(|a, b| board::queue_cmp(&a.1, &b.1));
                if let Some((p, mut t)) = backlog.into_iter().next() {
                    t.planning = true;
                    Board::open(&p.path).save(&mut t)?;
                    let _ = Board::open(&p.path).post(
                        &t.id,
                        &ChatEntry::new(
                            "harn",
                            "status",
                            "Autopilot is planning it: the queue ran dry.",
                        ),
                    );
                    to_plan = Some((p, t));
                }
            }
        }
        let n = picked.len();
        for (p, t) in picked {
            let app = Arc::clone(self);
            std::thread::spawn(move || app.run_task(&p, &t));
        }
        if let Some((p, t)) = to_plan {
            let app = Arc::clone(self);
            std::thread::spawn(move || app.plan_task(&p, &t));
        }
        Ok(n)
    }

    /// Holds the machine awake while any card is running, releases it when
    /// none are. Call after each `tick()`.
    pub fn power_tick(&self) {
        let running = self.running.lock().unwrap().len();
        self.power.lock().unwrap().update(running);
    }

    /// For each project with a standing goal due to fire, posts a message to
    /// its goal session and answers it in the background, same as a person's
    /// chat message, so the goal's `Action::Create`s refill the backlog.
    fn check_goals(self: &Arc<Self>) -> Result<()> {
        let now = crate::runlog::now_ms() as u64;
        for p in self.reg.list()? {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let goal_text = cfg.autopilot.goal.trim().to_string();
            if goal_text.is_empty() || cfg.autopilot.goal_every_minutes == 0 {
                continue;
            }
            let sessions = Sessions::open(&p.path);
            let fired = {
                let _g = self.lock.lock().unwrap();
                let mut s = sessions.goal(&p.id)?;
                let due = !s.busy
                    && now.saturating_sub(s.updated_at)
                        >= cfg.autopilot.goal_every_minutes * 60_000;
                if due {
                    s.busy = true;
                    sessions.save(&mut s)?;
                    sessions.post(
                        &s.id,
                        &ChatEntry::new("harn", "message", "Running the standing goal.")
                            .with_meta(json!({ "scheduled": true })),
                    )?;
                    Some(s)
                } else {
                    None
                }
            };
            if let Some(s) = fired {
                let app = Arc::clone(self);
                let (p2, id, text) = (p.clone(), s.id.clone(), goal_text);
                std::thread::spawn(move || app.answer(&p2, &id, &text, None));
            }
        }
        Ok(())
    }

    /// For each project whose `[bench] every_hours` is due (its last result
    /// for the suite is older than the interval), starts one bench run in the
    /// background. Never two at once for a project, and not while finish mode
    /// is holding new work (the caller has already checked the worker holds).
    fn check_bench(self: &Arc<Self>) -> Result<()> {
        let now = crate::runlog::now_ms() as u64;
        for p in self.reg.list()? {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let Some(suite) = cfg.bench.suite.clone() else {
                continue;
            };
            if cfg.bench.every_hours == 0 || self.finish_active(&cfg.limits, now) {
                continue;
            }
            let interval = cfg.bench.every_hours * 3_600_000;
            let path = crate::bench::resolve_suite(&p.path, &suite);
            let name = crate::bench::suite_name(&path);
            let last = last_bench_ms(&p.path, &name)
                .max(self.bench_failed.lock().unwrap().get(&p.id).copied())
                .unwrap_or(0);
            if now.saturating_sub(last) < interval {
                continue;
            }
            if !self.benching.lock().unwrap().insert(p.id.clone()) {
                continue;
            }
            let app = Arc::clone(self);
            std::thread::spawn(move || {
                let result = crate::bench::load(&path).and_then(|cases| {
                    let refs: Vec<&crate::bench::Case> = cases.iter().collect();
                    crate::bench::run_suite_capped(
                        &p.path,
                        &name,
                        &refs,
                        &cfg,
                        cfg.bench.max_cost_usd,
                    )
                });
                if let Err(e) = result {
                    errlog::error_of("bench", &e);
                    app.bench_failed
                        .lock()
                        .unwrap()
                        .insert(p.id.clone(), crate::runlog::now_ms() as u64);
                }
                app.benching.lock().unwrap().remove(&p.id);
            });
        }
        Ok(())
    }

    /// Polls each project's `[triggers.github]` label through `gh` and puts
    /// issues not yet on the board into Backlog. A failure is logged, never
    /// fatal.
    fn check_issues(&self) {
        let projects = match self.reg.list() {
            Ok(p) => p,
            Err(e) => {
                errlog::error_of("triggers", &e);
                return;
            }
        };
        for p in projects {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let gt = cfg.triggers.github;
            let label = gt.label.trim();
            if label.is_empty() {
                continue;
            }
            {
                let mut last = self.issues_checked.lock().unwrap();
                let every = Duration::from_secs(gt.poll_seconds);
                if last.get(&p.id).is_some_and(|t| t.elapsed() < every) {
                    continue;
                }
                last.insert(p.id.clone(), std::time::Instant::now());
            }
            // `gh` is a network round trip: no lock while it runs.
            let issues = match gh::list_issues(&p.path, label) {
                Ok(i) => i,
                Err(e) => {
                    errlog::error_of("triggers", &e);
                    continue;
                }
            };
            self.import_issues(&p, issues);
        }
    }

    /// Puts the issues not yet on the project's board into Backlog. Shared by
    /// polling and the GitHub webhook.
    fn import_issues(&self, p: &Project, issues: Vec<gh::Issue>) -> usize {
        let existing = match Board::open(&p.path).list() {
            Ok(t) => t,
            Err(e) => {
                errlog::error_of("triggers", &e);
                return 0;
            }
        };
        let mut made_count = 0;
        for i in crate::triggers::new_issues(issues, &existing) {
            let (title, text, source) = crate::triggers::to_task_fields(&i);
            let made = self.create_task(
                &json!({
                    "project": p.id,
                    "title": title,
                    "body": text,
                    "column": "backlog",
                    "source": source,
                })
                .to_string(),
            );
            match made {
                Ok(_) => made_count += 1,
                Err(Fail(_, msg)) => {
                    errlog::error("triggers", "could not create a card from an issue", &msg)
                }
            }
        }
        made_count
    }

    /// Slack, for each project with `[triggers.slack] channel` and a stored
    /// bot token: new messages that mention the bot become Backlog cards, and
    /// each card's column change is posted once in its thread. Slack calls
    /// run outside `self.lock`; a failure is logged, never fatal.
    fn check_slack(&self) {
        let Some(token) = crate::triggers::slack_token(self.reg.home()) else {
            return;
        };
        let Ok(projects) = self.reg.list() else {
            return;
        };
        for p in projects {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let st = cfg.triggers.slack;
            let channel = st.channel.trim();
            if channel.is_empty() {
                continue;
            }
            self.report_to_slack(&p, &token);
            {
                let mut last = self.issues_checked.lock().unwrap();
                let key = format!("slack:{}", p.id);
                let every = Duration::from_secs(st.poll_seconds);
                if last.get(&key).is_some_and(|t| t.elapsed() < every) {
                    continue;
                }
                last.insert(key, std::time::Instant::now());
            }
            let polled = crate::triggers::slack_bot_id(&token)
                .and_then(|bot| crate::triggers::slack_history(&token, channel).map(|m| (bot, m)));
            let (bot, msgs) = match polled {
                Ok(x) => x,
                Err(e) => {
                    errlog::error_of("triggers", &e);
                    continue;
                }
            };
            let Ok(existing) = Board::open(&p.path).list() else {
                continue;
            };
            for m in crate::triggers::new_slack_messages(msgs, &bot, channel, &existing) {
                let (title, text, source) = crate::triggers::slack_task_fields(channel, &bot, &m);
                let made = self.create_task(
                    &json!({
                        "project": p.id,
                        "title": title,
                        "body": text,
                        "column": "backlog",
                        "source": source,
                    })
                    .to_string(),
                );
                if let Err(Fail(_, msg)) = made {
                    errlog::error("triggers", "could not create a card from Slack", &msg);
                }
            }
        }
    }

    /// Posts the column changes of the project's Slack cards, once each.
    fn report_to_slack(&self, p: &Project, token: &str) {
        let Ok(tasks) = Board::open(&p.path).list() else {
            return;
        };
        for t in tasks {
            let (Some((channel, ts)), Some(text)) = (
                crate::triggers::slack_thread(&t),
                crate::triggers::slack_status(&t),
            ) else {
                continue;
            };
            if let Err(e) = crate::triggers::slack_post(token, &channel, &ts, &text) {
                errlog::error_of("triggers", &e);
                continue;
            }
            let _g = self.lock.lock().unwrap();
            let board = Board::open(&p.path);
            if let Ok(Some(mut cur)) = board.get(&t.id) {
                // Record what the thread was told, not what the card is now:
                // a later change is posted on the next tick.
                let mut told = t.clone();
                crate::triggers::mark_slack_reported(&mut told);
                cur.slack_column = told.slack_column;
                let _ = board.save(&mut cur);
            }
        }
    }

    /// For Review cards with a pull request, in projects that turn on
    /// `[triggers.github] comments` or `ci_fix`: a new `@harn <request>`
    /// comment, or a failing CI, sends the card back to its agent. A failure
    /// is logged, never fatal.
    fn check_pr_feedback(&self) {
        let Ok(projects) = self.reg.list() else {
            return;
        };
        for p in projects {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let gt = cfg.triggers.github;
            if !gt.comments && !gt.ci_fix {
                continue;
            }
            {
                let mut last = self.issues_checked.lock().unwrap();
                let every = Duration::from_secs(gt.poll_seconds);
                let key = format!("pr:{}", p.id);
                if last.get(&key).is_some_and(|t| t.elapsed() < every) {
                    continue;
                }
                last.insert(key, std::time::Instant::now());
            }
            let cards = match Board::open(&p.path).list() {
                Ok(c) => c,
                Err(e) => {
                    errlog::error_of("triggers", &e);
                    continue;
                }
            };
            for t in cards {
                self.card_feedback(&p, &gt, &t, None, gt.ci_fix);
            }
        }
    }

    /// One Review card with a pull request: new `@harn` requests and a
    /// failing CI become feedback. `comments` is `None` to fetch them (only
    /// when `[triggers.github] comments` is on) or the comments a webhook
    /// delivered; `check_ci` says whether to look at the checks.
    fn card_feedback(
        &self,
        p: &Project,
        gt: &config::GithubTrigger,
        t: &Task,
        comments: Option<Vec<gh::Comment>>,
        check_ci: bool,
    ) {
        let Some(url) = t.pr_url.clone().filter(|_| t.column == Column::Review) else {
            return;
        };
        // `gh` is a network round trip: no lock while it runs.
        let mut found = PrFindings {
            requests: Vec::new(),
            ci: None,
        };
        let fetched = match comments {
            Some(cs) => Some(cs),
            None if gt.comments => match gh::pr_comments(&p.path, &url) {
                Ok(cs) => Some(cs),
                Err(e) => {
                    errlog::error_of("triggers", &e);
                    None
                }
            },
            None => None,
        };
        if let Some(cs) = fetched {
            found.requests = crate::triggers::new_requests(&cs, &t.handled_comments);
        }
        if found.requests.is_empty()
            && check_ci
            && crate::triggers::ci_step(t.ci_fix_rounds, gt.ci_fix_max)
                != crate::triggers::CiStep::Quiet
        {
            match inbox::fetch(&url) {
                Ok(s) if s.state == "OPEN" => {
                    if let Some(c) = s.checks.iter().find(|c| c.failed()) {
                        let sending = crate::triggers::ci_step(t.ci_fix_rounds, gt.ci_fix_max)
                            == crate::triggers::CiStep::SendBack;
                        let log = if sending {
                            match gh::failed_log(&p.path, &c.link) {
                                Ok(l) => crate::compress::compress(&l),
                                Err(e) => format!("(could not fetch the log: {e:#})"),
                            }
                        } else {
                            String::new()
                        };
                        found.ci = Some((c.name.clone(), log));
                    }
                }
                Ok(_) => {}
                Err(e) => errlog::error_of("triggers", &e),
            }
        }
        if found.requests.is_empty() && found.ci.is_none() {
            return;
        }
        if let Err(e) = self.apply_pr_findings(p, &t.id, &url, found, gt.ci_fix_max) {
            errlog::error_of("triggers", &e);
        }
    }

    /// A signed GitHub webhook delivery: does what polling would for the
    /// same event.
    fn github_hook(&self, event: &str, body: &str) -> Reply {
        use crate::webhooks::GithubEvent;
        let v: Value = serde_json::from_str(body).map_err(|_| bad("body must be JSON"))?;
        let mut handled = 0usize;
        match crate::webhooks::parse_github(event, &v) {
            GithubEvent::Issue { labels, issue } => {
                for p in self.reg.list()? {
                    let Ok(cfg) = Config::load(&p.path) else {
                        continue;
                    };
                    let label = cfg.triggers.github.label.trim().to_string();
                    if label.is_empty() || !labels.contains(&label) {
                        continue;
                    }
                    handled += self.import_issues(&p, vec![issue.clone()]);
                }
            }
            GithubEvent::Comment { pr_url, comment } => {
                for p in self.reg.list()? {
                    let Ok(cfg) = Config::load(&p.path) else {
                        continue;
                    };
                    let gt = cfg.triggers.github;
                    if !gt.comments {
                        continue;
                    }
                    for t in Board::open(&p.path).list()? {
                        if t.pr_url.as_deref() == Some(pr_url.as_str()) {
                            self.card_feedback(&p, &gt, &t, Some(vec![comment.clone()]), false);
                            handled += 1;
                        }
                    }
                }
            }
            GithubEvent::CiFailed { pr_urls } => {
                for p in self.reg.list()? {
                    let Ok(cfg) = Config::load(&p.path) else {
                        continue;
                    };
                    let gt = cfg.triggers.github;
                    if !gt.ci_fix {
                        continue;
                    }
                    for t in Board::open(&p.path).list()? {
                        if t.pr_url.as_ref().is_some_and(|u| pr_urls.contains(u)) {
                            self.card_feedback(&p, &gt, &t, Some(Vec::new()), true);
                            handled += 1;
                        }
                    }
                }
            }
            GithubEvent::Ignored => {}
        }
        Ok(json!({ "ok": true, "handled": handled }))
    }

    /// A signed Slack delivery: a slash command creates a Backlog card in the
    /// project whose `[triggers.slack] channel` is the command's channel (or
    /// the first project with a Slack channel set); `url_verification`
    /// answers Slack's challenge.
    fn slack_hook(&self, content_type: &str, body: &str) -> Reply {
        if content_type.starts_with("application/json") {
            let v: Value = serde_json::from_str(body).map_err(|_| bad("body must be JSON"))?;
            if v["type"] == "url_verification" {
                return Ok(json!({ "challenge": v["challenge"] }));
            }
            return Ok(json!({ "ok": true }));
        }
        let form = crate::webhooks::parse_form(body);
        let get = |k: &str| form.get(k).map(String::as_str).unwrap_or("");
        let text = get("text").trim();
        if text.is_empty() {
            return Ok(json!({
                "response_type": "ephemeral",
                "text": "Say what the card should do: /harn <request>"
            }));
        }
        let channel = get("channel_id");
        let mut chosen: Option<Project> = None;
        for p in self.reg.list()? {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            let c = cfg.triggers.slack.channel.trim().to_string();
            if c.is_empty() {
                continue;
            }
            if c == channel {
                chosen = Some(p);
                break;
            }
            chosen.get_or_insert(p);
        }
        let Some(p) = chosen else {
            return Err(Fail(404, "no project has [triggers.slack] set".into()));
        };
        let title: String = text
            .lines()
            .next()
            .unwrap_or(text)
            .trim()
            .chars()
            .take(80)
            .collect();
        let made = self.create_task(
            &json!({
                "project": p.id,
                "title": title,
                "body": text,
                "column": "backlog",
                "source": { "kind": "slack-command" },
            })
            .to_string(),
        )?;
        let number = made["number"].as_u64().unwrap_or(0);
        Ok(json!({
            "response_type": "ephemeral",
            "text": if number > 0 { format!("Created card #{number}: {title}") } else { format!("Created card: {title}") },
        }))
    }

    fn apply_pr_findings(
        &self,
        p: &Project,
        id: &str,
        url: &str,
        found: PrFindings,
        ci_fix_max: u32,
    ) -> Result<()> {
        use crate::triggers::{ci_step, CiStep};
        let _g = self.lock.lock().unwrap();
        let board = Board::open(&p.path);
        let Some(mut t) = board.get(id)? else {
            return Ok(());
        };
        if t.column != Column::Review || t.pr_url.as_deref() != Some(url) {
            return Ok(());
        }
        if !found.requests.is_empty() {
            let text = found
                .requests
                .iter()
                .map(|(_, r)| r.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            t.handled_comments
                .extend(found.requests.iter().map(|(i, _)| i.clone()));
            let extra = t
                .handled_comments
                .len()
                .saturating_sub(MAX_HANDLED_COMMENTS);
            t.handled_comments.drain(..extra);
            let entry = ChatEntry::new("harn", "message", format!("PR comment: {text}"));
            return send_back(&board, &mut t, &text, entry);
        }
        let Some((name, log)) = found.ci else {
            return Ok(());
        };
        match ci_step(t.ci_fix_rounds, ci_fix_max) {
            CiStep::SendBack => {
                t.ci_fix_rounds += 1;
                let text = format!(
                    "CI failed on the check \"{name}\" of {url}. Fix it. The failed log:\n\n{log}"
                );
                let entry = ChatEntry::new(
                    "harn",
                    "status",
                    format!(
                        "CI failed on \"{name}\": sent back to the agent (round {} of {ci_fix_max}).",
                        t.ci_fix_rounds
                    ),
                );
                send_back(&board, &mut t, &text, entry)
            }
            CiStep::LimitReached => {
                t.ci_fix_rounds += 1;
                board.save(&mut t)?;
                board.post(
                    id,
                    &ChatEntry::new(
                        "harn",
                        "status",
                        format!(
                            "CI is still failing on \"{name}\": the limit of {ci_fix_max} fix rounds was reached, so the card stays in Review."
                        ),
                    ),
                )
            }
            CiStep::Quiet => Ok(()),
        }
    }

    /// Checks every Review card with an open pull request and lands the
    /// ones GitHub has merged, the same way a local merge does.
    fn check_prs(&self) -> Result<()> {
        {
            let mut last = self.pr_checked.lock().unwrap();
            if last.elapsed() < PR_CHECK_INTERVAL {
                return Ok(());
            }
            *last = std::time::Instant::now();
        }
        // List the candidates under the lock, ask GitHub without it (each
        // call is a network round trip), then lock again per card.
        let mut candidates = Vec::new();
        {
            let _g = self.lock.lock().unwrap();
            for p in self.reg.list()? {
                match Board::open(&p.path).list() {
                    Ok(tasks) => candidates.extend(tasks.into_iter().filter_map(|t| {
                        let url = t.pr_url.clone()?;
                        (t.column == Column::Review).then(|| (p.clone(), t.id, url))
                    })),
                    Err(e) => eprintln!("harn serve: checking PRs of {}: {e:#}", p.name),
                }
            }
        }
        for (p, id, url) in candidates {
            if !matches!(gh::pr_state(&p.path, &url), Ok(s) if s == "MERGED") {
                continue;
            }
            let _g = self.lock.lock().unwrap();
            let board = Board::open(&p.path);
            let Ok(Some(mut t)) = board.get(&id) else {
                continue;
            };
            if t.column != Column::Review || t.pr_url.as_deref() != Some(url.as_str()) {
                continue;
            }
            match complete_via_pr(&p, &board, &mut t) {
                Ok(()) => close_epics(&board),
                Err(e) => eprintln!("harn serve: landing {id} after its PR merged: {e:#}"),
            }
        }
        Ok(())
    }

    /// A restart waits for every agent, planner and chat reply to finish, so
    /// none is cut off and nothing is left running behind the new process.
    fn restart_when_idle(&self) {
        if self.update.lock().unwrap().step != "waiting" {
            return;
        }
        let busy = !self.running.lock().unwrap().is_empty()
            || !self.live.lock().unwrap().is_empty()
            || !self.drafts.lock().unwrap().is_empty()
            || self.pushes.lock().unwrap().values().any(|p| p.pushing);
        if busy {
            return;
        }
        self.set_update("restarting", "Restarting");
        errlog::info("restarting");
        // The swapped-in version, when one is installed; else this binary.
        let installed = crate::versions::current_binary(self.reg.home());
        let exe = if installed.is_file() {
            installed
        } else {
            match std::env::current_exe() {
                Ok(e) => e,
                Err(e) => return self.fail_update(&e.into()),
            }
        };
        if let Err(e) = update::restart_at(&exe) {
            self.fail_update(&e);
        }
    }

    /// The checkout versions are built from: the one this binary was built
    /// in, else the one recorded when the service was installed.
    fn source(&self) -> Option<update::Source> {
        update::Source::of_this_binary()
            .or_else(|| crate::versions::recorded_source(self.reg.home()))
    }

    /// What a finished gated build means for the update: waiting to restart
    /// onto the new version, or a failure that names the gate and leaves
    /// the running version alone.
    fn finish_update(&self, outcome: Result<crate::versions::Outcome>) {
        match outcome {
            Ok(crate::versions::Outcome::Swapped { .. }) => {
                self.update.lock().unwrap().behind = Some(0);
                self.set_update(
                    "waiting",
                    "Built and checked. Restarting once the running agents finish",
                );
            }
            Ok(crate::versions::Outcome::UpToDate { .. }) => {
                self.update.lock().unwrap().behind = Some(0);
                self.set_update("idle", "Already up to date.");
            }
            Ok(crate::versions::Outcome::Skipped { reason }) => {
                self.fail_update(&anyhow!("{reason}"))
            }
            Err(e) => self.fail_update(&e),
        }
    }

    fn set_update(&self, step: &str, message: &str) {
        let mut u = self.update.lock().unwrap();
        u.step = step.into();
        u.message = message.into();
        u.log.clear();
    }

    fn fail_update(&self, e: &anyhow::Error) {
        errlog::error_of("update", e);
        let text = format!("{e:#}");
        let mut lines = text.lines();
        let mut u = self.update.lock().unwrap();
        u.step = "failed".into();
        u.message = lines.next().unwrap_or_default().to_string();
        u.log = lines.map(str::to_string).collect();
    }

    /// One provider's status, without its key.
    fn provider_json(&self, id: &str) -> Reply {
        let s = self
            .reg
            .provider_status()
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(not_found)?;
        Ok(json!(s))
    }

    fn server_info(&self) -> Reply {
        let src = self.source();
        let checkout = src.as_ref().and_then(|s| update::version(&s.repo).ok());
        let installed = crate::versions::current_version(self.reg.home())
            .map(|v| v.chars().take(7).collect::<String>());
        let version = installed.or_else(|| checkout.as_ref().map(|v| v.0.clone()));
        let finish_override = match self.finish_override() {
            Some(true) => "on",
            Some(false) => "off",
            None => "auto",
        };
        let settings = self.reg.settings()?;
        let github_enabled = settings.auth.mode == AuthMode::Password
            && github::configured(self.reg.home(), &settings.auth.github);
        Ok(json!({
            "source": src.as_ref().map(|s| s.repo.display().to_string()),
            "version": version,
            "dirty": checkout.as_ref().is_some_and(|v| v.1),
            "paused": self.reg.paused(),
            "reviewOnly": self.reg.review_only(),
            "update": *self.update.lock().unwrap(),
            "finishOverride": finish_override,
            "insecureNoAuth": *self.insecure.get().unwrap_or(&false),
            "githubLoginEnabled": github_enabled,
        }))
    }

    /// The error groups, the server's last lines, and where cards go.
    fn errors(&self) -> Reply {
        let Some(log) = errlog::get() else {
            return Ok(
                json!({ "groups": [], "lines": [], "settings": errlog::CardSettings::default(), "project": null }),
            );
        };
        let groups: Vec<Value> = log
            .groups()
            .into_iter()
            .map(|g| {
                let card = g.card.as_deref().and_then(|id| self.find(id).ok().flatten());
                let mut v = json!(g);
                v["cardState"] = match card {
                    Some((p, _, t)) => json!({ "project": p.id, "number": t.number, "column": t.column, "title": t.title }),
                    None => Value::Null,
                };
                v
            })
            .collect();
        let settings = log.card_settings();
        Ok(json!({
            "groups": groups,
            "lines": log.lines(),
            "settings": settings,
            "project": self.error_project(&settings).map(|p| p.id),
        }))
    }

    /// The project harn's own errors are filed in.
    fn error_project(&self, s: &errlog::CardSettings) -> Option<Project> {
        let list = self.reg.list().ok()?;
        if let Some(id) = &s.project {
            return list.into_iter().find(|p| &p.id == id);
        }
        let repo = self.source()?.repo;
        let repo = repo.canonicalize().unwrap_or(repo);
        list.into_iter()
            .find(|p| p.path.canonicalize().ok().as_deref() == Some(repo.as_path()))
    }

    /// Files a card for every error group that needs one.
    fn file_errors(&self) -> Result<()> {
        let Some(log) = errlog::get() else {
            return Ok(());
        };
        if log.card_settings().column == "off" {
            return Ok(());
        }
        for g in log.groups() {
            if g.muted {
                continue;
            }
            if errlog::needs_card(&g, self.card_open(g.card.as_deref())) {
                if let Err(e) = self.file_error(&g.id, false) {
                    eprintln!("harn serve: filing a card for error {}: {}", g.id, e.1);
                    // No project to file in: try again on the next error.
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn card_open(&self, id: Option<&str>) -> bool {
        id.and_then(|id| self.find(id).ok().flatten())
            .is_some_and(|(_, _, t)| t.column != Column::Done)
    }

    /// Files a card for one error group. `forced` files one even when its
    /// card is still open, muted, or cards are off (the Logs page's button).
    fn file_error(&self, id: &str, forced: bool) -> std::result::Result<(), Fail> {
        let log = errlog::get().ok_or_else(not_found)?;
        let g = log
            .groups()
            .into_iter()
            .find(|g| g.id == id)
            .ok_or_else(not_found)?;
        let settings = log.card_settings();
        let p = self
            .error_project(&settings)
            .ok_or_else(|| conflict("no project to file harn's errors in: register harn's own checkout as a project, or pick one on the Logs page"))?;
        let open = self.card_open(g.card.as_deref());
        if !forced && !errlog::needs_card(&g, open) {
            return Ok(());
        }
        if forced && open {
            return Err(conflict("this error already has an open card"));
        }
        let column = if settings.column == "ready" {
            "ready"
        } else {
            "backlog"
        };
        let (title, body) = errlog::card_text(&g, g.card.is_some());
        let t = self.create_task(
            &json!({
                "project": p.id,
                "title": title,
                "body": body,
                "column": column,
                "priority": 1,
                "source": { "kind": "errlog", "externalId": g.id, "url": format!("#/logs/{}", g.id) },
            })
            .to_string(),
        )?;
        let card = t["id"].as_str().unwrap_or_default().to_string();
        let now = crate::runlog::now_ms() as u64;
        log.update(id, |g| {
            g.card = Some(card.clone());
            g.filed_at = Some(now);
        })?;
        errlog::info(format!("filed error {id} as card {card}"));
        Ok(())
    }

    fn check_update(&self) -> Reply {
        let src = self.source().ok_or_else(no_source)?;
        let n = update::behind(&src.repo).map_err(|e| Fail(502, format!("{e:#}")))?;
        let mut u = self.update.lock().unwrap();
        u.behind = Some(n);
        if u.step == "idle" || u.step == "failed" {
            u.message = if n == 0 {
                "Up to date.".into()
            } else {
                format!("{n} new commit{} upstream.", if n == 1 { "" } else { "s" })
            };
        }
        drop(u);
        self.server_info()
    }

    /// Pulls and builds in the background, then restarts once idle. With
    /// `pull` false it only restarts.
    fn start_update(&self, pull: bool) -> Reply {
        let src = self.source().ok_or_else(no_source)?;
        {
            let u = self.update.lock().unwrap();
            if !matches!(u.step.as_str(), "idle" | "failed") {
                return Err(conflict(format!("already {}", u.step)));
            }
        }
        if !pull {
            self.set_update("waiting", "Restarting once the running agents finish");
            return self.server_info();
        }
        self.set_update("pulling", "Pulling the latest commits");
        let app = self
            .this
            .get()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| Fail(500, "server not ready".into()))?;
        std::thread::spawn(move || {
            let outcome = app.pull_gate_and_swap(&src);
            app.finish_update(outcome);
        });
        self.server_info()
    }

    /// Pulls `src`, then builds the new revision and installs it as
    /// `current` only if its build, checks and reference eval all pass.
    fn pull_gate_and_swap(&self, src: &update::Source) -> Result<crate::versions::Outcome> {
        update::pull(&src.repo)?;
        self.set_update("building", "Building and checking the new version");
        let cfg = Config::load(&src.repo)?;
        let cases = crate::eval::load(&src.repo.join(crate::eval::DEFAULT_SUITE))?;
        let bench_cases = match cfg.bench.suite.as_deref().filter(|_| cfg.bench.gate) {
            Some(s) => crate::bench::load(&crate::bench::resolve_suite(&src.repo, s))?,
            None => Vec::new(),
        };
        crate::versions::gate_and_swap_revision(
            &src.repo,
            self.reg.home(),
            "HEAD",
            src.release,
            src.repo.join("web/package.json").is_file(),
            &cfg,
            &cases,
            &bench_cases,
        )
    }

    fn run_task(&self, p: &Project, task: &Task) {
        // A change request, or a run resumed after a restart, continues on
        // the branch the card already has.
        let existing = match (&task.worktree, &task.branch, &task.base) {
            (Some(path), Some(branch), Some(base)) if path.exists() => Some(git::Worktree {
                path: path.clone(),
                branch: branch.clone(),
                base: base.clone(),
            }),
            // The worktree was trimmed while the card sat idle: bring it back
            // from the kept branch.
            (Some(path), Some(branch), Some(base)) => git::repo_root(&p.path)
                .ok()
                .and_then(|root| crate::cleanup::restore(&root, path, branch, base)),
            _ => None,
        };
        let prompt = match (&task.feedback, &existing) {
            (Some(f), Some(wt)) => format!(
                "{}\n\nYou already worked on this task on this branch (see `git log {}..HEAD`). \
                 A person reviewed it and asks for these changes:\n\n{f}",
                task.prompt(),
                wt.base
            ),
            // A session to continue, with nothing new to say.
            (None, Some(_)) if task.session.is_some() => "Continue where you left off.".to_string(),
            _ => task.prompt(),
        };
        let prompt = match &existing {
            Some(wt) if task.by_hand => format!(
                "{prompt}\n\nA person changed files by hand on this branch since your last run \
                 (see `git log {}..HEAD`). Read their commits and build on them.",
                wt.base
            ),
            _ => prompt,
        };
        let cfg = Config::load(&p.path).and_then(|cfg| match &task.agent {
            Some(a) => cfg.for_agent(a),
            None => Ok(cfg),
        });
        let autopilot = cfg
            .as_ref()
            .map(|c| c.autopilot.clone())
            .unwrap_or_default();
        let no_checks = cfg.as_ref().is_ok_and(|c| c.checks.is_empty());
        let reads_web = cfg.as_ref().is_ok_and(|c| c.reads_untrusted());
        let approvals = cfg
            .as_ref()
            .map(|c| c.approvals.clone())
            .unwrap_or_default();
        let isolation_required = self
            .reg
            .settings()
            .is_ok_and(|s| s.isolation == crate::projects::Isolation::Required);
        if let Some(why) = cfg
            .as_ref()
            .ok()
            .filter(|c| c.agent.sandbox && !isolation_required)
            .and_then(|_| agent::sandbox_unavailable())
        {
            let _ = Board::open(&p.path).post(
                &task.id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    format!(
                        "The sandbox cannot start here ({why}), so the agent runs without it: \
                         only its allowed tools go through."
                    ),
                ),
            );
        }
        let cancel = self.cancels.lock().unwrap().get(&task.id).cloned();
        // Only a branch already worked on has a session to resume.
        let session = existing.as_ref().and(task.session.clone());
        let steerable = cfg
            .as_ref()
            .is_ok_and(|c| c.agent.kind == config::AgentKind::Claude);
        let steer = {
            let (board, id) = (Board::open(&p.path), task.id.clone());
            agent::Steer::new(
                session,
                steerable,
                Some(Box::new(move |_| {
                    let _ = board.post(
                        &id,
                        &ChatEntry::new(
                            "harn",
                            "status",
                            "Delivered to the agent at its next turn.",
                        )
                        .with_meta(json!({ "deliveredAt": crate::runlog::now_ms() as u64 })),
                    );
                })),
            )
        };
        self.steers
            .lock()
            .unwrap()
            .insert(task.id.clone(), steer.clone());
        let avail = self.route_availability();
        let outcome = cfg
            .and_then(|mut cfg| {
                // The cap is per card: what earlier runs spent counts.
                if cfg.max_cost_usd > 0.0 {
                    let left = cfg.max_cost_usd - task.cost_usd;
                    if left <= 0.0 {
                        anyhow::bail!(
                            "cost cap reached: this card already cost ${:.2} of ${:.2} (max_cost_usd)",
                            task.cost_usd,
                            cfg.max_cost_usd
                        );
                    }
                    cfg.max_cost_usd = left;
                }
                Ok(cfg)
            })
            .and_then(|cfg| {
                // From here on, everything this card's chat gets is redacted.
                secrets::set_card_redactor(
                    &task.id,
                    run::redactor_for(Some(&self.reg), &p.path, &cfg),
                );
                run::run_observed(
                    &p.path,
                    &prompt,
                    &cfg,
                    None,
                    existing.as_ref(),
                    Some(&self.reg),
                    Some(task),
                    cancel.as_ref(),
                    Some(&steer),
                    Some(&avail),
                    &mut |s| {
                    let log = s.log.file_name().map(|n| n.to_string_lossy().into_owned());
                    let _ = self.update(p, &task.id, |t| {
                        t.branch = Some(s.branch.clone());
                        t.worktree = Some(s.worktree.clone());
                        t.base = Some(s.base.clone());
                        t.runs.extend(log);
                        t.feedback = None;
                        t.by_hand = false;
                    });
                })
            });
        let author = task.agent.clone().unwrap_or_else(|| "agent".into());
        let board = Board::open(&p.path);
        if let Ok(s) = &outcome {
            let _ = self.reg.spend(&p.id, "run", s.cost_usd);
        }
        // A stop keeps the work and the branch: Failed, nothing else.
        if let Ok(s) = &outcome {
            if s.status == Status::Stopped {
                let log = s.log.file_name().map(|n| n.to_string_lossy().into_owned());
                post_run(&board, &task.id, &author, &s.log, log.as_deref());
                let paused = board.get(&task.id).ok().flatten().is_some_and(|t| t.paused);
                let _ = board.post(
                    &task.id,
                    &ChatEntry::new(
                        "harn",
                        if paused { "status" } else { "error" },
                        if paused {
                            "Paused. Resume continues the same session."
                        } else {
                            "Stopped by you."
                        },
                    ),
                );
                let (cost, usage, attempts) = (s.cost_usd, s.usage.total(), s.attempts);
                let session = s.session.clone();
                let _ = self.update(p, &task.id, |t| {
                    t.tokens += usage;
                    t.cost_usd += cost;
                    t.attempts += attempts;
                    if session.is_some() {
                        t.session = session;
                    }
                    self.drain_steer(t);
                    if t.paused {
                        // Out of the run, not out of the queue: Resume
                        // continues the same session on the same worktree.
                        t.column = Column::Ready;
                        t.error = None;
                    } else {
                        t.column = Column::Failed;
                        t.error = Some(run::STOPPED.to_string());
                    }
                });
                self.forget_run(&task.id);
                return;
            }
        }
        // The agent asked: the card waits in Ready, with its branch and
        // session, until the person answers.
        if let Ok(s) = &outcome {
            if s.status == Status::Waiting {
                let log = s.log.file_name().map(|n| n.to_string_lossy().into_owned());
                post_run(&board, &task.id, &author, &s.log, log.as_deref());
                let (cost, usage, attempts) = (s.cost_usd, s.usage.total(), s.attempts);
                let session = s.session.clone();
                let asked = s.questions.clone();
                let _ = self.update(p, &task.id, |t| {
                    if session.is_some() {
                        t.session = session;
                    }
                    self.drain_steer(t);
                    t.tokens += usage;
                    t.cost_usd += cost;
                    t.attempts += attempts;
                    t.model = s.model.clone();
                    t.model_reason = s.model_reason.clone();
                    record_routes(t, s);
                    t.review = None;
                    t.error = None;
                    t.column = Column::Ready;
                    t.questions = Some(asked.clone());
                    t.questions_at = Some(crate::runlog::now_ms() as u64);
                });
                self.announce_questions(p, &board, &task.id, &task.title, &s.questions);
                self.forget_run(&task.id);
                return;
            }
        }
        // The provider's usage limit is not the card's fault: back to the
        // queue, and the worker waits for the reset.
        if let Ok(s) = &outcome {
            if let Some(reset) = s.usage_limit {
                let log = s.log.file_name().map(|n| n.to_string_lossy().into_owned());
                post_run(&board, &task.id, &author, &s.log, log.as_deref());
                // Only the route that hit the limit cools down. The worker
                // pauses only when no other route can take the card.
                let cooled = s.limit_route.as_deref().map(|r| self.cool_route(r, reset));
                let next = cooled.and_then(|_| self.next_route(p, task));
                let pause_until = if next.is_some() {
                    None
                } else {
                    let until = self.pause_for(reset, s.error.clone().unwrap_or_default());
                    note_limit_in_chat(p, until);
                    Some(until)
                };
                let text = match (&s.limit_route, &next) {
                    (Some(from), Some(to)) => format!(
                        "Route {from} hit its usage limit. Back in Ready; the next run uses route {}.",
                        to.route
                    ),
                    _ => "Hit the usage limit. Back in Ready; harn starts it again after the reset."
                        .to_string(),
                };
                let _ = board.post(
                    &task.id,
                    &ChatEntry::new("harn", "status", text)
                        .with_meta(json!({ "resumeAt": pause_until })),
                );
                let (cost, usage, attempts) = (s.cost_usd, s.usage.total(), s.attempts);
                let feedback = task.feedback.clone();
                let (model, model_reason) = (s.model.clone(), s.model_reason.clone());
                let session = s.session.clone();
                let _ = self.update(p, &task.id, |t| {
                    if session.is_some() {
                        t.session = session;
                    }
                    self.drain_steer(t);
                    t.tokens += usage;
                    t.cost_usd += cost;
                    t.attempts += attempts;
                    t.model = model.clone();
                    t.model_reason = model_reason.clone();
                    record_routes(t, s);
                    // The card keeps its branch and worktree so the next run
                    // resumes the interrupted work instead of starting over.
                    t.feedback = feedback;
                    if let Some(notes) = t.pending.take() {
                        resend(&board, t, notes);
                    }
                    t.column = Column::Ready;
                });
                self.forget_run(&task.id);
                return;
            }
            self.pause.lock().unwrap().strikes = 0;
            let mut cooling = self.cooling.lock().unwrap();
            for r in &s.routes {
                if let Some(e) = cooling.get_mut(&r.route) {
                    e.1 = 0;
                }
            }
        }
        let approved = matches!(&outcome, Ok(s) if s.status == Status::Passed
            && s.review.as_ref().is_some_and(|r| r.verdict == run::Verdict::Approve));
        match &outcome {
            Ok(s) => {
                let log = s.log.file_name().map(|n| n.to_string_lossy().into_owned());
                post_run(&board, &task.id, &author, &s.log, log.as_deref());
                let text = match s.status {
                    Status::Passed => "Checks passed. Waiting for your review.".to_string(),
                    // A cost cap or a missing program says more than the count.
                    Status::Failed => match s.error.as_deref() {
                        Some(e) => {
                            let mut c = e.chars();
                            c.next()
                                .map(|f| f.to_uppercase().chain(c).collect())
                                .unwrap_or_default()
                        }
                        None => format!(
                            "Checks still failing after {} attempt{}.",
                            s.attempts,
                            if s.attempts == 1 { "" } else { "s" }
                        ),
                    },
                    Status::Stopped => run::STOPPED.to_string(),
                    Status::Waiting => "Waiting for your answers.".to_string(),
                    Status::AgentError => format!(
                        "The agent stopped with an error: {}",
                        s.error.clone().unwrap_or_default()
                    ),
                };
                let kind = if s.status == Status::Passed {
                    "status"
                } else {
                    "error"
                };
                let _ = board.post(&task.id, &ChatEntry::new("harn", kind, text));
            }
            Err(e) => {
                let _ = board.post(&task.id, &ChatEntry::new("harn", "error", format!("{e:#}")));
            }
        }
        let mut resent = false;
        let mut reached: Option<Column> = None;
        let _ = self.update(p, &task.id, |t| {
            self.drain_steer(t);
            match outcome {
                Ok(s) => {
                    if s.session.is_some() {
                        t.session = s.session.clone();
                    }
                    t.attempts += s.attempts;
                    t.tokens += s.usage.total();
                    t.cost_usd += s.cost_usd;
                    t.model = s.model.clone();
                    t.model_reason = s.model_reason.clone();
                    record_routes(t, &s);
                    t.review = s.review.as_ref().map(|r| json!(r));
                    if s.status == Status::Passed {
                        t.column = Column::Review;
                        t.error = None;
                        t.land_attempts = 0;
                        t.land_retry_at = None;
                        t.hold = None;
                    } else {
                        t.column = Column::Failed;
                        t.error = Some(s.error.unwrap_or_else(|| {
                            format!("checks still failing after {} attempts", s.attempts)
                        }));
                    }
                }
                Err(e) => {
                    t.column = Column::Failed;
                    t.error = Some(format!("{e:#}"));
                }
            }
            reached = Some(t.column);
            // Comments left during the run send it straight back, first in
            // its priority, without waiting for a person in Review.
            if let Some(notes) = t.pending.take() {
                resend(&board, t, notes);
                resent = true;
            }
        });
        if !resent && matches!(reached, Some(Column::Review) | Some(Column::Failed)) {
            if let Ok(settings) = self.reg.settings() {
                if settings.notifications_enabled {
                    let verb = if reached == Some(Column::Review) {
                        "is ready for review"
                    } else {
                        "failed"
                    };
                    self.reg
                        .notify_push(&format!("{} {verb}", p.name), &task.title);
                }
            }
        }
        if resent {
            let _ = board.post(
                &task.id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    "Back in Ready, first in line, with the comments left during the run.",
                ),
            );
        }
        // A card that read web content never reaches main (or a pull request)
        // without a person reading its diff.
        let web_hold = reads_web
            && reached == Some(Column::Review)
            && !resent
            && autopilot.land != config::Land::Review;
        if web_hold && approved {
            let _ = board.post(
                &task.id,
                &ChatEntry::new("harn", "status", "read web content: a person merges this"),
            );
        }
        let held = !web_hold
            && reached == Some(Column::Review)
            && !resent
            && self.hold_without_checks(p, &board, &task.id, &autopilot, approved, no_checks);
        if web_hold || held {
            // Stays in Review for a person.
        } else if approved
            && !resent
            && autopilot.land != config::Land::Review
            && self.hold_for_approval(
                p,
                &board,
                &task.id,
                &approvals,
                if autopilot.land == config::Land::Pr {
                    Step::Pr
                } else {
                    Step::Land
                },
            )
        {
            // Waits for Approve or Reject.
        } else if approved && !resent && autopilot.land == config::Land::Merge {
            self.land_or_requeue(p, &task.id);
        } else if approved && !resent && autopilot.land == config::Land::Pr {
            if let Err(Fail(_, msg)) = self.open_pr(&task.id) {
                let _ = board.post(
                    &task.id,
                    &ChatEntry::new(
                        "harn",
                        "error",
                        format!(
                            "Autopilot could not open a pull request, so it waits in Review: {msg}"
                        ),
                    ),
                );
            }
        }
        self.forget_run(&task.id);
    }

    /// Drops what a finished run left in the in-memory maps.
    fn forget_run(&self, id: &str) {
        self.running.lock().unwrap().remove(id);
        self.cancels.lock().unwrap().remove(id);
        self.steers.lock().unwrap().remove(id);
    }

    /// A message the agent never took (the run ended first, or it cannot
    /// resume a session) goes through `pending`, so nothing is lost or sent
    /// twice.
    fn drain_steer(&self, t: &mut Task) {
        let left = self
            .steers
            .lock()
            .unwrap()
            .get(&t.id)
            .and_then(|s| s.take_unsent());
        if let Some(text) = left {
            t.pending = Some(join_notes(t.pending.take(), &text));
        }
    }

    /// Checks the `[approvals]` rules for a card autopilot is about to land.
    /// When one applies, saves the hold, says so on the card and sends one
    /// push; true means autopilot must stop here.
    fn hold_for_approval(
        &self,
        p: &Project,
        board: &Board,
        id: &str,
        approvals: &config::Approvals,
        step: Step,
    ) -> bool {
        let Ok(Some(t)) = board.get(id) else {
            return false;
        };
        let listed: Option<Vec<String>> = match (&t.base, &t.branch) {
            (Some(base), Some(branch)) => git::git(
                &p.path,
                &["diff", "--name-only", &format!("{base}...{branch}")],
            )
            .ok()
            .map(|o| o.lines().map(str::to_string).collect()),
            _ => None,
        };
        let now = crate::runlog::now_ms() as u64;
        let hold = match listed {
            Some(changed) => approvals::check(approvals, &changed, t.cost_usd, step, now),
            // Fail closed: a path rule cannot be judged without the files.
            None if !approvals.paths.is_empty() => Some(approvals::Hold {
                rule: "paths: the files this card changed could not be listed".into(),
                step,
                since: now,
                state: approvals::State::Waiting,
            }),
            None => approvals::check(approvals, &[], t.cost_usd, step, now),
        };
        let Some(hold) = hold else {
            return false;
        };
        let rule = hold.rule.clone();
        let _ = self.update(p, id, |t| t.hold = Some(hold));
        let _ = board.post(
            id,
            &ChatEntry::new(
                "harn",
                "status",
                format!("Autopilot is waiting for approval ({rule}). Approve or reject it."),
            ),
        );
        if self.reg.settings().is_ok_and(|s| s.notifications_enabled) {
            self.reg.notify_push(
                &format!("{} needs approval", p.name),
                &format!("{}: {rule}", t.title),
            );
        }
        true
    }

    /// A person approves the held step: it runs without checking the rules again.
    fn approve_task(&self, id: &str) -> Reply {
        let (p, step) = {
            let _g = self.lock.lock().unwrap();
            let (p, board, mut t) = self.task(id)?;
            let step = match &t.hold {
                Some(h) if h.state == approvals::State::Waiting => h.step,
                _ => return Err(conflict("this card is not waiting for approval")),
            };
            t.hold = None;
            board.save(&mut t)?;
            board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    "A person approved it; autopilot continues.",
                ),
            )?;
            (p, step)
        };
        match step {
            Step::Land => self.land_or_requeue(&p, id),
            Step::Pr => {
                if let Err(Fail(_, msg)) = self.open_pr(id) {
                    let _ = Board::open(&p.path).post(
                        id,
                        &ChatEntry::new(
                            "harn",
                            "error",
                            format!("Could not open a pull request, so it waits in Review: {msg}"),
                        ),
                    );
                }
            }
        }
        let _g = self.lock.lock().unwrap();
        let (_, _, t) = self.task(id)?;
        Ok(json!({ "task": t }))
    }

    /// A person rejects the held step: the card stays in Review and autopilot
    /// never lands it.
    fn reject_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        match t.hold.as_mut() {
            Some(h) if h.state == approvals::State::Waiting => h.state = approvals::State::Rejected,
            _ => return Err(conflict("this card is not waiting for approval")),
        }
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new(
                "harn",
                "status",
                "A person rejected it; it stays in Review and autopilot will not land it.",
            ),
        )?;
        Ok(json!({ "task": t }))
    }

    /// For a card that reached Review in a project with no `checks`: looks
    /// for a stack again and proposes its checks (autopilot applies them).
    /// True when autopilot must not land the card because none exist.
    fn hold_without_checks(
        &self,
        p: &Project,
        board: &Board,
        id: &str,
        autopilot: &config::Autopilot,
        approved: bool,
        no_checks: bool,
    ) -> bool {
        if !no_checks {
            return false;
        }
        let proposal = crate::inspect::propose_checks(&p.path).ok().flatten();
        let on = autopilot.queue || autopilot.plan || autopilot.land != config::Land::Review;
        if let (Some(_), true) = (&proposal, on) {
            if let Ok(Some(done)) = crate::inspect::accept_proposal(&p.path) {
                let _ = board.post(
                    id,
                    &ChatEntry::new(
                        "harn",
                        "status",
                        format!(
                            "No checks were configured; autopilot applied the ones it found in harn.toml: {}",
                            done.checks.join(", ")
                        ),
                    ),
                );
                return false;
            }
        }
        if approved && autopilot.land != config::Land::Review {
            let _ = board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    "No checks are configured, so autopilot will not merge this. Add checks in harn.toml or accept the proposal in Config.",
                ),
            );
        }
        true
    }

    /// Holds the worker back until `reset` (epoch ms), or for a backoff of
    /// 15, 30, then 60 minutes when the reset time is unknown. Returns when.
    fn pause_for(&self, reset: u64, reason: String) -> u64 {
        let now = crate::runlog::now_ms() as u64;
        let mut p = self.pause.lock().unwrap();
        p.strikes += 1;
        let until = lift_time(now, reset, p.strikes);
        p.until = p.until.max(until);
        p.reason = reason;
        p.until
    }

    /// Marks only `route` as cooling down, until `reset` (epoch ms) or the
    /// same backoff `pause_for` uses when the reset is unknown. Returns when.
    fn cool_route(&self, route: &str, reset: u64) -> u64 {
        let now = crate::runlog::now_ms() as u64;
        let mut c = self.cooling.lock().unwrap();
        let e = c.entry(route.to_string()).or_insert((0, 0));
        e.1 += 1;
        e.0 = e.0.max(lift_time(now, reset, e.1));
        e.0
    }

    /// What can run now: the CLIs found, the providers with a key, and the
    /// routes cooling down. The one place this is built.
    fn route_availability(&self) -> routing::Availability {
        let now = crate::runlog::now_ms() as u64;
        let cooling = self
            .cooling
            .lock()
            .unwrap()
            .iter()
            .map(|(k, (until, _))| (k.clone(), *until))
            .collect();
        routing::availability(Some(&self.reg), &self.catalog.lock().unwrap(), cooling, now)
    }

    /// The route the next run of `task` would take, if any is eligible.
    fn next_route(&self, p: &Project, task: &Task) -> Option<routing::Choice> {
        let cfg = Config::load(&p.path).ok()?;
        let cfg = match &task.agent {
            Some(a) => cfg.for_agent(a).ok()?,
            None => cfg,
        };
        if !routing::active(&cfg, RouteRole::Implementer, task) {
            return None;
        }
        let rq = routing::request(RouteRole::Implementer, task, 1, None);
        routing::pick(&cfg, &rq, &self.route_availability())
    }

    /// Runs the planner on a backlog card in the background.
    /// Records what an agent event shows it doing, under `key`.
    fn note(&self, key: &str, event: &Value) {
        for line in crate::feed::render(event) {
            self.note_line(key, &line);
        }
    }

    fn note_line(&self, key: &str, line: &str) {
        let line = &secrets::redact_chat(key, line, &mut Value::Null);
        let mut live = self.live.lock().unwrap();
        let l = live.entry(key.to_string()).or_insert_with(|| Live {
            steps: Vec::new(),
            count: 0,
            since: crate::runlog::now_ms() as u64,
        });
        l.steps.push(line.trim_start().to_string());
        l.count += 1;
        let extra = l.steps.len().saturating_sub(LIVE_STEPS);
        l.steps.drain(..extra);
    }

    fn live(&self, key: &str) -> Option<Live> {
        self.live.lock().unwrap().get(key).cloned()
    }

    fn plan_task(&self, p: &Project, task: &Task) {
        let board = Board::open(&p.path);
        // Everything the person said after creating the card steers the plan.
        let said: Vec<String> = board
            .chat(&task.id)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.author == "you" && e.kind == "message")
            .filter(|e| e.meta.get("answers").is_none())
            .skip(1)
            .map(|e| format!("- {}", e.text))
            .collect();
        let request = if said.is_empty() {
            task.prompt()
        } else {
            format!(
                "{}\n\nThe person also said:\n{}",
                task.prompt(),
                said.join("\n")
            )
        };
        let all_cards = board.list().unwrap_or_default();
        let other_cards: Vec<planner::OtherCard> = all_cards
            .iter()
            .filter(|t| t.id != task.id && t.column != Column::Done && t.number > 0)
            .map(|t| planner::OtherCard {
                number: t.number,
                title: t.title.clone(),
                column: assistant::col_name(t.column).to_string(),
                goal: board::goal_line(&t.body).unwrap_or_default(),
            })
            .collect();
        // Other projects in this card's group: subtasks may be placed there.
        let siblings: Vec<Project> = match &p.group_id {
            Some(gid) => self
                .reg
                .list()
                .unwrap_or_default()
                .into_iter()
                .filter(|q| q.id != p.id && q.group_id.as_ref() == Some(gid))
                .collect(),
            None => Vec::new(),
        };
        let sibling_names: Vec<(String, String)> = siblings
            .iter()
            .map(|q| (q.id.clone(), q.name.clone()))
            .collect();
        let outcome = Config::load(&p.path).and_then(|cfg| {
            let profiles: Vec<(String, String)> = cfg
                .agents
                .iter()
                .map(|(n, pr)| (n.clone(), pr.description.clone()))
                .collect();
            let mut pcfg = cfg.for_agent("planner")?;
            let routed = if routing::active(&pcfg, RouteRole::Planner, task) {
                let rq = routing::request(RouteRole::Planner, task, 1, None);
                routing::pick(&pcfg, &rq, &self.route_availability())
            } else {
                None
            };
            match &routed {
                Some(c) => routing::apply(&mut pcfg.agent, c, Some(&self.reg)),
                None => {
                    let choice =
                        crate::models::choose(&pcfg, crate::models::Role::Planner, task, 1);
                    if let Some(m) = choice.model {
                        pcfg.agent.model = Some(m);
                    }
                }
            }
            planner::plan(
                &p.path,
                &request,
                &pcfg,
                &profiles,
                &other_cards,
                &sibling_names,
                &mut |line| self.note_line(&task.id, line),
            )
            .map(|o| (o, cfg, routed))
        });
        self.live.lock().unwrap().remove(&task.id);
        let outcome = match outcome {
            Ok((planner::PlanResult::Plan(o), cfg, routed)) => Ok((o, cfg, routed)),
            Ok((
                planner::PlanResult::Ask {
                    questions,
                    agent,
                    log,
                },
                _,
                _,
            )) => {
                let _ = self.reg.spend(&p.id, "plan", agent.total_cost_usd);
                let name = log.file_name().map(|n| n.to_string_lossy().into_owned());
                let (tokens, cost) = (agent.usage.total(), agent.total_cost_usd);
                let qs = questions.clone();
                let _ = self.update(p, &task.id, |t| {
                    t.planning = false;
                    t.error = None;
                    t.tokens += tokens;
                    t.cost_usd += cost;
                    t.runs.extend(name);
                    t.questions = Some(qs);
                    t.questions_at = Some(crate::runlog::now_ms() as u64);
                });
                self.announce_questions(p, &board, &task.id, &task.title, &questions);
                return;
            }
            Err(e) => Err(e),
        };
        if let Ok((o, _, _)) = &outcome {
            let _ = self.reg.spend(&p.id, "plan", o.agent.total_cost_usd);
        }
        let _g = self.lock.lock().unwrap();
        let Ok(Some(mut t)) = board.get(&task.id) else {
            return;
        };
        let all_cards = self.group_tasks(&t.project).unwrap_or(all_cards);
        t.planning = false;
        match outcome {
            Ok((o, cfg, routed)) => {
                let valid = |a: &Option<String>| a.clone().filter(|n| cfg.agents.contains_key(n));
                t.title = o.plan.task.title.trim().into();
                t.body = o.plan.task.body.trim().into();
                t.agent = valid(&o.plan.task.agent).or(t.agent.take());
                t.touches = o.plan.task.touches.clone();
                t.tokens += o.agent.usage.total();
                t.cost_usd += o.agent.total_cost_usd;
                t.runs
                    .extend(o.log.file_name().map(|n| n.to_string_lossy().into_owned()));
                t.error = None;
                if let Some(c) = &routed {
                    t.record_route(RouteRecord {
                        run: o
                            .log
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        role: RouteRole::Planner.as_str().into(),
                        route: c.route.clone(),
                        reason: c.reason.clone(),
                        cost_usd: o.agent.total_cost_usd,
                    });
                }
                t.depends_on = o
                    .plan
                    .task
                    .depends_on_cards
                    .iter()
                    .filter_map(|n| {
                        all_cards
                            .iter()
                            .find(|c| c.number == *n && c.project == t.project)
                    })
                    .filter(|c| {
                        !c.is_epic()
                            && board::depends_on_cycle(
                                &all_cards,
                                &t.id,
                                std::slice::from_ref(&c.id),
                            )
                            .is_none()
                    })
                    .map(|c| c.id.clone())
                    .fold(Vec::new(), |mut ids, id| {
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                        ids
                    });
                let queue = cfg.autopilot.queue;
                let col = if queue {
                    Column::Ready
                } else {
                    Column::Backlog
                };
                if queue {
                    t.column = Column::Ready;
                    t.order = board.next_order(Column::Ready).unwrap_or(t.order);
                }
                fill_touches(&p.path, &mut t);
                let mut order = t.order;
                let mut subs = Vec::new();
                let created_ids: Vec<String> =
                    o.plan.subtasks.iter().map(|_| board::new_id()).collect();
                let depends_on = planner::resolve_depends_on(&o.plan.subtasks, &created_ids, &t.id);
                for (i, sub) in o.plan.subtasks.iter().enumerate() {
                    order += 0.001;
                    let target = sub
                        .project
                        .as_ref()
                        .and_then(|id| siblings.iter().find(|q| &q.id == id))
                        .unwrap_or(p);
                    let sboard = Board::open(&target.path);
                    let mut st = Task::new(&target.id, &sub.title, &sub.body, col, order);
                    st.id = created_ids[i].clone();
                    st.agent = valid(&sub.agent);
                    // A card's parent must be on its own board.
                    st.parent = (target.id == p.id).then(|| t.id.clone());
                    st.priority = t.priority;
                    st.depends_on = depends_on[i].clone();
                    st.touches = sub.touches.clone();
                    fill_touches(&target.path, &mut st);
                    if sboard.save(&mut st).is_ok() {
                        let _ = sboard.post(
                            &st.id,
                            &ChatEntry::new(
                                "planner",
                                "spec",
                                format!("Split from \"{}\".\n\n{}", t.title, st.prompt()),
                            ),
                        );
                        subs.push(json!({ "id": st.id, "title": st.title }));
                    }
                }
                let log = o.log.file_name().map(|n| n.to_string_lossy().into_owned());
                let _ = board.post(
                    &t.id,
                    &ChatEntry::new("planner", "spec", t.prompt())
                        .with_meta(json!({ "run": log, "agent": t.agent, "subtasks": subs })),
                );
                if queue {
                    let _ = board.post(
                        &t.id,
                        &ChatEntry::new(
                            "harn",
                            "status",
                            "Autopilot queued it, with any split-off cards after it.",
                        ),
                    );
                }
            }
            // The plan's limit is a wait: no error on the card, so autopilot
            // plans it again once the worker resumes after the reset.
            Err(e) if e.downcast_ref::<agent::LimitHit>().is_some() => {
                let hit = e.downcast_ref::<agent::LimitHit>().unwrap();
                let until = self.pause_for(hit.reset.unwrap_or(0), hit.message.clone());
                note_limit_in_chat(p, until);
                let _ = board.post(
                    &t.id,
                    &ChatEntry::new(
                        "harn",
                        "status",
                        "Hit the Claude usage limit while planning. harn plans it again after the reset.",
                    )
                    .with_meta(json!({ "resumeAt": until })),
                );
            }
            Err(e) => {
                t.error = Some(format!("planner: {e:#}"));
                let _ = board.post(&t.id, &ChatEntry::new("planner", "error", format!("{e:#}")));
            }
        }
        let _ = board.save(&mut t);
    }

    // ---- project chat -------------------------------------------------------

    /// A message to the project's assistant: starts a session when `sid` is
    /// `None`, and answers in the background.
    fn ask(&self, project: &str, sid: Option<&str>, body: &str) -> Reply {
        let parsed = parse::<TextBody>(body)?;
        let text = parsed.text.trim().to_string();
        let ask = parse_ask(parsed.ask.as_deref())?;
        if text.is_empty() {
            return Err(bad("empty message"));
        }
        let p = self.project(project)?;
        let sessions = Sessions::open(&p.path);
        let s = {
            let _g = self.lock.lock().unwrap();
            let mut s = match sid {
                Some(sid) => sessions.get(sid)?.ok_or_else(not_found)?,
                None => sessions.create(&p.id, &text)?,
            };
            if s.busy {
                return Err(conflict("harn is still answering; wait for it"));
            }
            s.busy = true;
            sessions.save(&mut s)?;
            sessions.post(&s.id, &ChatEntry::new("you", "message", text.clone()))?;
            s
        };
        let app = self
            .this
            .get()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| Fail(500, "server not ready".into()))?;
        let (p2, id) = (p.clone(), s.id.clone());
        std::thread::spawn(move || app.answer(&p2, &id, &text, ask));
        Ok(json!(s))
    }

    fn answer(&self, p: &Project, sid: &str, text: &str, ask: Option<AskMode>) {
        let sessions = Sessions::open(&p.path);
        let Ok(Some(session)) = sessions.get(sid) else {
            return;
        };
        let outcome = self.ask_agent(p, &session, text, ask);
        let mut cards = Vec::new();
        let (mut tokens, mut cost, mut claude) = (0, 0.0, session.claude_session.clone());
        match outcome {
            Ok((res, written)) => {
                tokens = res.usage.total();
                cost = res.total_cost_usd;
                let _ = self.reg.spend(&p.id, "chat", cost);
                claude = res.session_id.clone().or(claude);
                // The reply is everything the chat streamed, not only the last
                // message, so the text on screen stays when it is posted.
                let streamed =
                    !written.trim().is_empty() && written.trim_end().ends_with(res.result.trim());
                let (reply, actions) =
                    assistant::split_reply(if streamed { &written } else { &res.result });
                if res.is_error {
                    let _ =
                        sessions.post(sid, &ChatEntry::new("harn", "error", res.result.clone()));
                } else {
                    if !reply.is_empty() {
                        let _ = sessions.post(sid, &ChatEntry::new("harn", "message", reply));
                    }
                    self.drafts.lock().unwrap().remove(sid);
                    let mut lines = Vec::new();
                    // Cards made in this answer, by lowercased title, so later
                    // actions can refer to them before they have an id.
                    let mut made = HashMap::new();
                    let mut asked = Vec::new();
                    for a in actions {
                        if let Action::Ask { questions } = a {
                            asked.extend(questions);
                            continue;
                        }
                        match self.apply(p, a, &mut made) {
                            Ok((line, card)) => {
                                lines.push(line);
                                cards.extend(card);
                            }
                            Err(Fail(_, msg)) => lines.push(format!("Could not do it: {msg}")),
                        }
                    }
                    if !lines.is_empty() {
                        let _ = sessions.post(
                            sid,
                            &ChatEntry::new("harn", "status", lines.join("\n"))
                                .with_meta(json!({ "cards": cards })),
                        );
                    }
                    // Last, so it is the latest entry and the one to answer.
                    asked.truncate(assistant::MAX_QUESTIONS);
                    if !asked.is_empty() {
                        let list: Vec<String> = asked
                            .iter()
                            .enumerate()
                            .map(|(i, q)| format!("{}. {}", i + 1, q.text))
                            .collect();
                        let _ = sessions.post(
                            sid,
                            &ChatEntry::new("harn", "questions", list.join("\n"))
                                .with_meta(json!({ "questions": asked })),
                        );
                    }
                }
            }
            Err(e) => {
                let _ = sessions.post(sid, &ChatEntry::new("harn", "error", format!("{e:#}")));
            }
        }
        self.live.lock().unwrap().remove(sid);
        self.drafts.lock().unwrap().remove(sid);
        let _g = self.lock.lock().unwrap();
        if let Ok(Some(mut s)) = sessions.get(sid) {
            s.busy = false;
            s.claude_session = claude;
            s.tokens += tokens;
            s.cost_usd += cost;
            let _ = sessions.save(&mut s);
        }
    }

    fn ask_agent(
        &self,
        p: &Project,
        session: &assistant::Session,
        text: &str,
        ask: Option<AskMode>,
    ) -> Result<(agent::AgentResult, String)> {
        let cfg = Config::load(&p.path)?;
        let mut acfg = assistant::agent_config(&cfg);
        let ask_card = Task::new(&p.id, text, "", Column::Backlog, 0.0);
        if routing::active(&acfg, RouteRole::Chat, &ask_card) {
            let rq = routing::request(RouteRole::Chat, &ask_card, 1, None);
            if let Some(c) = routing::pick(&acfg, &rq, &self.route_availability()) {
                routing::apply(&mut acfg.agent, &c, Some(&self.reg));
            }
        }
        let tasks = Board::open(&p.path).list()?;
        let snapshot = assistant::board_snapshot(&tasks, &|t| {
            let log = t.runs.last()?;
            let d = runs::detail(&p.path, log).ok()??;
            d["summary"]["lastLine"].as_str().map(String::from)
        });
        let max = self.reg.settings()?.max_parallel;
        let brief = crate::context::read_brief(&p.path, &cfg.brief);
        let system = assistant::system_prompt(
            &p.name,
            &cfg,
            max,
            &snapshot,
            brief.as_deref(),
            effective_ask(ask, &cfg),
        );
        let mut draft = agent::Draft::default();
        let mut on_event = |event: &Value| {
            self.note(&session.id, event);
            if draft.push(event) {
                let shown = assistant::visible_draft(&draft.text).to_string();
                self.drafts
                    .lock()
                    .unwrap()
                    .insert(session.id.clone(), shown);
            }
        };
        let req = agent::Request {
            prompt: text,
            system: &system,
            resume: session.claude_session.as_deref(),
            approver: None,
        };
        let res = agent::run_streaming(&p.path, &acfg.agent, &req, &mut on_event)?;
        // A session the CLI no longer has: start over, with this message.
        let res = if res.is_error && req.resume.is_some() && res.num_turns == 0 {
            let fresh = agent::Request {
                resume: None,
                ..req
            };
            agent::run_streaming(&p.path, &acfg.agent, &fresh, &mut on_event)?
        } else {
            res
        };
        Ok((res, draft.text))
    }

    /// Carries out one assistant action through the same routes the web app
    /// uses. Returns a line for the conversation and the card it touched.
    /// `made` maps the lowercased title of each card created earlier in the
    /// same answer to its id.
    fn apply(
        &self,
        p: &Project,
        a: Action,
        made: &mut HashMap<String, String>,
    ) -> std::result::Result<(String, Option<Value>), Fail> {
        let card = |t: &Value| json!({ "id": t["id"], "title": t["title"] });
        // A reference is the title of a card made earlier in this answer, or
        // the id of a card of this project.
        let resolve =
            |made: &HashMap<String, String>, r: &str| -> std::result::Result<String, Fail> {
                if let Some(id) = made.get(&r.trim().to_lowercase()) {
                    return Ok(id.clone());
                }
                match self.task(r.trim()) {
                    Ok((tp, _, t)) if tp.id == p.id => Ok(t.id),
                    _ => Err(bad(format!(
                        "no card \"{r}\" in this project or this answer"
                    ))),
                }
            };
        let ours = |id: &str| -> std::result::Result<Task, Fail> {
            let (tp, _, t) = self.task(id)?;
            if tp.id != p.id {
                return Err(not_found());
            }
            Ok(t)
        };
        match a {
            Action::Ask { .. } => Err(bad("questions are not a board change")),
            Action::Create {
                title,
                body,
                agent,
                column,
                priority,
                kind,
                parent,
                depends_on,
            } => {
                let column = column.unwrap_or(Column::Backlog);
                // Resolved first: a bad reference creates nothing.
                let parent = parent
                    .filter(|r| !r.trim().is_empty())
                    .map(|r| resolve(made, &r))
                    .transpose()?;
                let depends_on = depends_on
                    .iter()
                    .map(|r| resolve(made, r))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let t = self.create_task(
                    &json!({ "project": p.id, "title": title, "body": body, "agent": agent, "column": column, "priority": priority, "kind": kind.unwrap_or_default(), "parent": parent, "dependsOn": depends_on })
                        .to_string(),
                )?;
                if let Some(id) = t["id"].as_str() {
                    made.insert(title.trim().to_lowercase(), id.to_string());
                }
                let line = format!(
                    "Created \"{}\" in {}.",
                    t["title"].as_str().unwrap_or(""),
                    col_label(column)
                );
                Ok((line, Some(card(&t))))
            }
            Action::Edit {
                id,
                title,
                body,
                agent,
                priority,
            } => {
                let id = resolve(made, &id)?;
                ours(&id)?;
                let t = self.patch_task(
                    &id,
                    &json!({ "title": title, "body": body, "agent": agent, "priority": priority })
                        .to_string(),
                )?;
                Ok((
                    format!("Edited \"{}\".", t["title"].as_str().unwrap_or("")),
                    Some(card(&t)),
                ))
            }
            Action::Move { id, column } => {
                let id = resolve(made, &id)?;
                ours(&id)?;
                let t = self.patch_task(&id, &json!({ "column": column }).to_string())?;
                Ok((
                    format!(
                        "Moved \"{}\" to {}.",
                        t["title"].as_str().unwrap_or(""),
                        col_label(column)
                    ),
                    Some(card(&t)),
                ))
            }
            Action::Brief { content } => {
                if content.trim().is_empty() {
                    return Err(bad("the brief is empty"));
                }
                let path = Config::load(&p.path)
                    .map(|c| c.brief)
                    .unwrap_or_else(|_| Config::default().brief);
                let body = brief_card_body(&path, &content);
                let open = Board::open(&p.path).list()?.into_iter().find(|t| {
                    t.title == BRIEF_CARD_TITLE
                        && matches!(t.column, Column::Backlog | Column::Ready | Column::Running)
                });
                match open {
                    Some(t) if t.column == Column::Running => Err(conflict(
                        "the brief card is running; send the brief again once it is done",
                    )),
                    Some(t) => {
                        let t = self.patch_task(&t.id, &json!({ "body": body }).to_string())?;
                        Ok((
                            format!("Updated the \"{BRIEF_CARD_TITLE}\" card for {path}."),
                            Some(card(&t)),
                        ))
                    }
                    None => {
                        let t = self.create_task(
                            &json!({ "project": p.id, "title": BRIEF_CARD_TITLE, "body": body, "column": Column::Ready, "priority": 1 })
                                .to_string(),
                        )?;
                        Ok((
                            format!("Created \"{BRIEF_CARD_TITLE}\" in Ready to write {path}."),
                            Some(card(&t)),
                        ))
                    }
                }
            }
            Action::Plan { id } => {
                let id = resolve(made, &id)?;
                let t = ours(&id)?;
                self.start_plan(&id)?;
                Ok((
                    format!("Sent \"{}\" to the planner.", t.title),
                    Some(json!({ "id": t.id, "title": t.title })),
                ))
            }
        }
    }

    // ---- HTTP ---------------------------------------------------------------

    /// Handles a request with no auth headers: the right call when the
    /// caller already knows `[auth] mode` is `off`, or does not care about
    /// `Set-Cookie`/`X-CSRF-Token`.
    pub fn handle(&self, method: &Method, url: &str, body: &str) -> (u16, Value) {
        let (code, v, _) = self.handle_authed(method, url, body, Auth::default());
        (code, v)
    }

    /// Handles a request, checking `auth` against `[auth] mode` and
    /// returning any extra headers the response must carry (`Set-Cookie`).
    pub fn handle_authed(
        &self,
        method: &Method,
        url: &str,
        body: &str,
        auth: Auth,
    ) -> (u16, Value, Vec<(String, String)>) {
        let mut headers = Vec::new();
        match self.route(method, url, body, &auth, &mut headers) {
            Ok(v) if headers.iter().any(|(k, _)| k == "Location") => (302, v, headers),
            Ok(v) => (200, v, headers),
            Err(Fail(code, msg)) => {
                if code >= 500 && code != 502 {
                    let (m, d) = errlog::split(&msg);
                    let path = url.split('?').next().unwrap_or(url);
                    errlog::error("http", m, &format!("{method} {path} → {code}\n{d}"));
                }
                (code, json!({ "error": msg }), headers)
            }
        }
    }

    fn route(
        &self,
        method: &Method,
        url: &str,
        body: &str,
        auth: &Auth,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let seg: Vec<String> = path
            .trim_matches('/')
            .split('/')
            .map(percent_decode)
            .collect();
        let seg: Vec<&str> = seg.iter().map(String::as_str).collect();
        use Method::*;

        let settings = self.reg.settings()?;
        let open_route = matches!(
            seg.as_slice(),
            ["api", "auth", "setup"]
                | ["api", "auth", "login"]
                | ["api", "auth", "login", "totp"]
                | ["api", "auth", "oidc", "login"]
                | ["api", "auth", "oidc", "callback"]
                | ["api", "auth", "github", "login"]
                | ["api", "auth", "github", "callback"]
                | ["api", "auth", "providers"]
                | ["api", "hooks", "github"]
                | ["api", "hooks", "slack"]
        ) || (matches!(
            seg.as_slice(),
            ["api", "auth", "totp", "enroll"] | ["api", "auth", "totp", "confirm"]
        ) && pending_id_in(body).is_some());
        if matches!(settings.auth.mode, AuthMode::Password | AuthMode::Oidc) && !open_route {
            // A valid bearer token is a full stand-in for a session: no
            // cookie, and (being non-cookie auth) no CSRF check either.
            let bearer_ok = auth.bearer.is_some_and(|t| {
                matches!(crate::auth::verify_token(self.reg.home(), t), Ok(Some(_)))
            });
            if !bearer_ok {
                let session = auth
                    .cookie
                    .and_then(|c| cookie_value(c, "harn_session"))
                    .and_then(|id| self.valid_session(&id))
                    .ok_or_else(|| Fail(401, "login required".into()))?;
                if matches!(method, Post | Put | Patch | Delete) {
                    let given = auth.csrf.unwrap_or("");
                    if given.is_empty() || given != session.csrf {
                        return Err(Fail(403, "missing or invalid X-CSRF-Token".into()));
                    }
                }
            }
        }
        if settings.auth.mode == AuthMode::Proxy
            && !open_route
            && self.proxy_identity(auth, &settings.auth.proxy).is_none()
        {
            return Err(Fail(401, "login required".into()));
        }

        match (method, seg.as_slice()) {
            (Get, ["api", "auth", "providers"]) => self.auth_providers(&settings),
            (Get, ["api", "auth", "session"]) => self.auth_session(auth),
            (Post, ["api", "auth", "setup"]) => self.auth_setup(body),
            (Post, ["api", "auth", "login"]) => self.auth_login(body, &settings, extra),
            (Post, ["api", "auth", "login", "totp"]) => {
                self.auth_login_totp(body, &settings, extra)
            }
            (Get, ["api", "auth", "oidc", "login"]) => self.oidc_login(&settings, extra),
            (Get, ["api", "auth", "oidc", "callback"]) => {
                self.oidc_callback(query, &settings, extra)
            }
            (Post, ["api", "auth", "logout"]) => self.auth_logout(auth, extra),
            (Post, ["api", "auth", "totp", "enroll"]) => self.totp_enroll(body),
            (Post, ["api", "auth", "totp", "confirm"]) => self.totp_confirm(body, &settings, extra),
            (Get, ["api", "auth", "github", "login"]) => self.github_login(&settings),
            (Get, ["api", "auth", "github", "callback"]) => {
                self.github_callback(query, &settings, extra)
            }
            (Get, ["api", "auth", "tokens"]) => self.list_tokens(),
            (Post, ["api", "auth", "tokens"]) => self.create_token(body),
            (Delete, ["api", "auth", "tokens", id]) => self.revoke_token(id),
            (Get, ["api", "projects"]) => self.projects(),
            (Post, ["api", "projects"]) => self.add_project(body),
            (Post, ["api", "projects", "inspect"]) => self.inspect_project(body),
            (Post, ["api", "projects", "start"]) => self.start_project(body),
            (Patch, ["api", "projects", id]) => self.patch_project(id, body),
            (Delete, ["api", "projects", id]) => {
                if self.reg.remove(id)? {
                    Ok(json!({ "ok": true }))
                } else {
                    Err(not_found())
                }
            }
            (Get, ["api", "groups"]) => self.groups(),
            (Get, ["api", "triggers", "slack-token"]) => {
                Ok(json!({ "present": crate::triggers::has_slack_token(self.reg.home()) }))
            }
            (Put, ["api", "triggers", "slack-token"]) => {
                #[derive(Deserialize)]
                struct TokenBody {
                    token: String,
                }
                let t: TokenBody = serde_json::from_str(body)
                    .map_err(|_| bad("body must be {\"token\": \"...\"}"))?;
                crate::triggers::save_slack_token(self.reg.home(), &t.token)
                    .map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!({ "present": true }))
            }
            (Post, ["api", "hooks", "github"]) => {
                let secret = crate::webhooks::secret(self.reg.home(), crate::webhooks::GITHUB)
                    .ok_or_else(|| Fail(404, "GitHub webhooks are off: no secret stored".into()))?;
                if !crate::webhooks::verify_github(
                    &secret,
                    body,
                    auth.header("X-Hub-Signature-256"),
                ) {
                    return Err(Fail(401, "invalid signature".into()));
                }
                self.github_hook(auth.header("X-GitHub-Event").unwrap_or(""), body)
            }
            (Post, ["api", "hooks", "slack"]) => {
                let secret = crate::webhooks::secret(self.reg.home(), crate::webhooks::SLACK)
                    .ok_or_else(|| Fail(404, "Slack webhooks are off: no secret stored".into()))?;
                let now = (crate::runlog::now_ms() / 1000) as i64;
                if !crate::webhooks::verify_slack(
                    &secret,
                    auth.header("X-Slack-Request-Timestamp"),
                    auth.header("X-Slack-Signature"),
                    body,
                    now,
                ) {
                    return Err(Fail(401, "invalid signature".into()));
                }
                self.slack_hook(auth.header("Content-Type").unwrap_or(""), body)
            }
            (Get, ["api", "triggers", name]) if crate::webhooks::is_secret_name(name) => {
                Ok(json!({ "present": crate::webhooks::secret(self.reg.home(), name).is_some() }))
            }
            (Put, ["api", "triggers", name]) if crate::webhooks::is_secret_name(name) => {
                #[derive(Deserialize)]
                struct SecretBody {
                    secret: String,
                }
                let s: SecretBody = serde_json::from_str(body)
                    .map_err(|_| bad("body must be {\"secret\": \"...\"}"))?;
                crate::webhooks::save_secret(self.reg.home(), name, &s.secret)
                    .map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!({ "present": true }))
            }
            (Get, ["api", "sidebar"]) => Ok(json!(crate::sidebar::load(self.reg.home()))),
            (Put, ["api", "sidebar"]) => {
                let prefs: crate::sidebar::Prefs = parse(body)?;
                let projects: Vec<String> = self.reg.list()?.into_iter().map(|p| p.id).collect();
                let groups: Vec<String> =
                    self.reg.list_groups()?.into_iter().map(|g| g.id).collect();
                Ok(json!(crate::sidebar::save(
                    self.reg.home(),
                    prefs,
                    &projects,
                    &groups
                )?))
            }
            (Get, ["api", "projects", id, "overview"]) => {
                let p = self.project(id)?;
                let now = crate::runlog::now_ms() as u64;
                let spend = self
                    .reg
                    .spent_since_day_before_by(std::slice::from_ref(&p.id), now)?;
                let knobs = Config::load(&p.path).ok().map(|c| c.knobs());
                let group = match &p.group_id {
                    Some(g) => self.reg.get_group(g)?,
                    None => None,
                };
                let deploy = self.deploy_state(&p, false);
                Ok(json!({ "spend24h": spend, "knobs": knobs, "group": group, "deploy": deploy }))
            }
            (Post, ["api", "groups"]) => self.add_group(body),
            (Patch, ["api", "groups", id]) => self.patch_group(id, body),
            (Delete, ["api", "groups", id]) => {
                if self.reg.remove_group(id)? {
                    Ok(json!({ "ok": true }))
                } else {
                    Err(not_found())
                }
            }
            (Get, ["api", "projects", id, "config"]) => {
                let p = self.project(id)?;
                let text =
                    std::fs::read_to_string(p.path.join(config::FILE_NAME)).unwrap_or_default();
                let no_checks = Config::load(&p.path).is_ok_and(|c| c.checks.is_empty());
                let proposed = crate::inspect::load_proposal(&p.path).filter(|_| no_checks);
                Ok(json!({ "text": text, "file": config::FILE_NAME, "proposedChecks": proposed }))
            }
            (Post, ["api", "projects", id, "config", "accept"]) => {
                let p = self.project(id)?;
                match crate::inspect::accept_proposal(&p.path) {
                    Ok(Some(done)) => {
                        Ok(json!({ "ok": true, "proposedChecks": null, "applied": done }))
                    }
                    Ok(None) => Err(conflict("there is no proposal to accept")),
                    Err(e) => Err(bad(format!("{e:#}"))),
                }
            }
            (Put, ["api", "projects", id, "config"]) => {
                let p = self.project(id)?;
                let text = parse::<TextBody>(body)?.text;
                Config::parse(&text).map_err(|e| bad(format!("{e:#}")))?;
                std::fs::write(p.path.join(config::FILE_NAME), &text)
                    .map_err(anyhow::Error::from)?;
                Ok(json!({ "ok": true }))
            }
            (Get, ["api", "projects", id, "push"]) => self.push_state(&self.project(id)?),
            (Post, ["api", "projects", id, "cleanup"]) => self.cleanup_project(id),
            (Post, ["api", "projects", id, "push"]) => {
                let p = self.project(id)?;
                self.start_push(&p, None)?;
                self.push_state(&p)
            }
            (Get, ["api", "projects", id, "deploy"]) => {
                Ok(self.deploy_state(&self.project(id)?, true))
            }
            (Post, ["api", "projects", id, "deploy"]) => {
                let p = self.project(id)?;
                self.start_deploy(&p, None, false)?;
                Ok(self.deploy_state(&p, true))
            }
            (Post, ["api", "projects", id, "deploy", "retry"]) => {
                let p = self.project(id)?;
                let card = deploy::load_state(&p.path).last.and_then(|l| l.card);
                self.start_deploy(&p, card.as_deref(), true)?;
                Ok(self.deploy_state(&p, true))
            }
            (Post, ["api", "projects", id, "deploy", "clear"]) => {
                let p = self.project(id)?;
                let mut state = deploy::load_state(&p.path);
                state.held = false;
                deploy::save_state(&p.path, &state)?;
                Ok(self.deploy_state(&p, true))
            }
            (Get, ["api", "projects", id, "secrets"]) => {
                let p = self.project(id)?;
                Ok(json!({ "environments": self.reg.secret_environments(&p.id)? }))
            }
            (Put, ["api", "projects", id, "secrets", env, name]) => {
                let p = self.project(id)?;
                #[derive(Deserialize)]
                struct ValueBody {
                    value: String,
                }
                let v: ValueBody = serde_json::from_str(body)
                    .map_err(|_| bad("body must be {\"value\": \"...\"}"))?;
                secrets::validate_env(env).map_err(|e| bad(format!("{e:#}")))?;
                secrets::validate_name(name).map_err(|e| bad(format!("{e:#}")))?;
                secrets::validate_value(&v.value).map_err(|e| bad(format!("{e:#}")))?;
                self.reg
                    .set_secret(&p.id, env, name, &v.value)
                    .map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!({ "ok": true }))
            }
            (Delete, ["api", "projects", id, "secrets", env, name]) => {
                let p = self.project(id)?;
                if self.reg.delete_secret(&p.id, env, name)? {
                    Ok(json!({ "ok": true }))
                } else {
                    Err(not_found())
                }
            }
            (Delete, ["api", "projects", id, "secrets", env]) => {
                let p = self.project(id)?;
                if self.reg.delete_environment(&p.id, env)? {
                    Ok(json!({ "ok": true }))
                } else {
                    Err(not_found())
                }
            }
            (Get, ["api", "projects", id, "memory"]) => {
                let p = self.project(id)?;
                Ok(memory_json(&p.path))
            }
            (Patch, ["api", "projects", id, "memory", entry]) => {
                let p = self.project(id)?;
                #[derive(Deserialize)]
                struct B {
                    text: Option<String>,
                    pinned: Option<bool>,
                }
                let b: B = parse(body)?;
                if !memory::load(&p.path).iter().any(|e| e.id == *entry) {
                    return Err(not_found());
                }
                if b.text.as_deref().is_some_and(|t| t.trim().is_empty()) {
                    return Err(bad("text must not be empty"));
                }
                if let Some(t) = &b.text {
                    memory::edit(&p.path, entry, t)?;
                }
                if let Some(pin) = b.pinned {
                    memory::set_pinned(&p.path, entry, pin)?;
                }
                Ok(memory_json(&p.path))
            }
            (Delete, ["api", "projects", id, "memory", entry]) => {
                let p = self.project(id)?;
                if !memory::delete(&p.path, entry)? {
                    return Err(not_found());
                }
                Ok(memory_json(&p.path))
            }
            (Post, ["api", "projects", id, "memory", entry, "promote"]) => {
                let p = self.project(id)?;
                let file = memory::promote(&p.path, entry)?.ok_or_else(not_found)?;
                Ok(json!({ "path": file, "entries": memory_json(&p.path)["entries"] }))
            }
            (Get, ["api", "projects", id, "knobs"]) => {
                let p = self.project(id)?;
                let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!(cfg.knobs()))
            }
            (Get, ["api", "projects", id, "approver"]) => {
                let p = self.project(id)?;
                let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
                Ok(crate::approver::status(&cfg, &p.path, self.reg.home()))
            }
            (Get, ["api", "projects", id, "tracker"]) => {
                let p = self.project(id)?;
                let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
                Ok(match &cfg.tracker {
                    Some(t) => json!({
                        "configured": true,
                        "kind": t.kind,
                        "team": t.team,
                        "project": t.project,
                        "label": t.label,
                        "done": t.done,
                        "hasKey": crate::tracker::has_api_key(self.reg.home()),
                    }),
                    None => json!({
                        "configured": false,
                        "hasKey": crate::tracker::has_api_key(self.reg.home()),
                    }),
                })
            }
            (Put, ["api", "projects", id, "tracker", "key"]) => {
                self.project(id)?;
                #[derive(Deserialize)]
                struct KeyBody {
                    key: String,
                }
                let k: KeyBody = serde_json::from_str(body)
                    .map_err(|_| bad("body must be {\"key\": \"...\"}"))?;
                crate::tracker::save_api_key(self.reg.home(), &k.key)
                    .map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!({ "ok": true }))
            }
            (Post, ["api", "projects", id, "tracker", "import"]) => {
                use crate::tracker::Client;
                let p = self.project(id)?;
                let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
                let t = cfg
                    .tracker
                    .ok_or_else(|| conflict("no [tracker] in harn.toml"))?;
                let client = crate::tracker::Linear::from_home(self.reg.home())
                    .ok_or_else(|| conflict("no Linear API key stored"))?;
                let issues = client
                    .list_issues(&t)
                    .map_err(|e| conflict(format!("{e:#}")))?;
                let total = issues.len();
                let existing = Board::open(&p.path).list()?;
                let fresh = crate::tracker::new_issues(issues, &existing);
                let imported = fresh.len();
                for i in &fresh {
                    let (title, text, source) = crate::tracker::to_task_fields(i);
                    self.create_task(
                        &json!({
                            "project": p.id,
                            "title": title,
                            "body": text,
                            "column": "backlog",
                            "source": source,
                        })
                        .to_string(),
                    )?;
                }
                Ok(json!({ "created": imported, "skipped": total - imported }))
            }
            (Put, ["api", "projects", id, "knobs"]) => {
                let p = self.project(id)?;
                let k: config::Knobs = parse(body)?;
                let path = p.path.join(config::FILE_NAME);
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let out = config::set_knobs(&text, &k).map_err(|e| bad(format!("{e:#}")))?;
                std::fs::write(&path, out).map_err(anyhow::Error::from)?;
                Ok(json!(k))
            }
            (Get, ["api", "projects", id, "runs"]) => {
                let p = self.project(id)?;
                let dir = runs::runs_dir(&p.path);
                let list: Vec<Value> = runs::list_jsonl(&dir)
                    .into_iter()
                    .filter_map(|n| {
                        let path = dir.join(&n);
                        runs::read_jsonl(&path)
                            .ok()
                            .map(|e| runs::summary(&path, &e))
                    })
                    .collect();
                Ok(json!(list))
            }
            (Get, ["api", "projects", id, "runs", log]) => {
                let p = self.project(id)?;
                runs::detail(&p.path, log)?.ok_or_else(not_found)
            }
            (Get, ["api", "projects", id, "routes"]) => {
                Ok(json!(runs::route_stats(&self.project(id)?.path)?))
            }
            (Get, ["api", "projects", id, "evals"]) => {
                Ok(json!(runs::evals(&self.project(id)?.path)?))
            }
            (Get, ["api", "fs", "repos"]) => self.fs_repos(),
            (Get, ["api", "fs", "dirs"]) => {
                let path = query_param(query, "path")
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| expand_home(p.trim()))
                    .unwrap_or_else(home_dir);
                let l = crate::browse::list(&path).map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!(l))
            }
            (Get, ["api", "push", "vapid-public-key"]) => {
                Ok(json!({ "publicKey": self.reg.vapid_public_key()? }))
            }
            (Post, ["api", "push", "subscribe"]) => {
                let sub: crate::push::Subscription = parse(body)?;
                self.reg.push_subscribe(sub)?;
                Ok(json!({ "ok": true }))
            }
            (Delete, ["api", "push", "subscribe"]) => {
                #[derive(Deserialize)]
                struct B {
                    endpoint: String,
                }
                let b: B = parse(body)?;
                self.reg.push_unsubscribe(&b.endpoint)?;
                Ok(json!({ "ok": true }))
            }
            (Get, ["api", "settings"]) => Ok(json!(self.reg.settings()?)),
            (Get, ["api", "status"]) => {
                let now = crate::runlog::now_ms() as u64;
                let settings = self.reg.settings()?;
                Ok(json!({
                    "hold": self.hold()?,
                    // Near the usage limit: fresh cards wait, in-flight ones keep going.
                    "finishMode": self.finish_status()?,
                    // What the Claude CLI last said about the plan's limit.
                    "limit": agent::rate_limit(now),
                    "spent24h": self.reg.spent_since_day_before(now)?,
                    "dailyBudgetUsd": settings.daily_budget_usd,
                    "minFreeGb": settings.min_free_gb,
                    "running": self.running.lock().unwrap().len(),
                    "reviewOnly": self.reg.review_only(),
                    "maxParallel": settings.max_parallel,
                }))
            }
            (Get, ["api", "server"]) => self.server_info().map(|mut v| {
                v["local"] = json!(crate::takeover::is_local(auth.peer, &auth.headers));
                v
            }),
            (Get, ["api", "errors"]) => self.errors(),
            (Post, ["api", "errors"]) => {
                #[derive(Deserialize)]
                struct B {
                    message: String,
                    #[serde(default)]
                    detail: String,
                    #[serde(default)]
                    source: Option<String>,
                }
                let b: B = parse(body)?;
                if b.message.trim().is_empty() {
                    return Err(bad("message is required"));
                }
                let src = b.source.unwrap_or_else(|| "web".into());
                if !src.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || src.len() > 20 {
                    return Err(bad("bad source"));
                }
                errlog::error(&src, b.message.trim(), &b.detail);
                Ok(json!({ "ok": true }))
            }
            (Delete, ["api", "errors"]) => {
                errlog::get().ok_or_else(not_found)?.remove(None)?;
                self.errors()
            }
            (Put, ["api", "errors", "settings"]) => {
                let log = errlog::get().ok_or_else(not_found)?;
                let s: errlog::CardSettings = parse(body)?;
                log.save_card_settings(&s)
                    .map_err(|e| bad(format!("{e:#}")))?;
                self.errors()
            }
            (Post, ["api", "errors", id, "file"]) => {
                self.file_error(id, true)?;
                self.errors()
            }
            (Post, ["api", "errors", id, "mute"]) | (Post, ["api", "errors", id, "unmute"]) => {
                let muted = seg[3] == "mute";
                let log = errlog::get().ok_or_else(not_found)?;
                if !log.update(id, |g| g.muted = muted)? {
                    return Err(not_found());
                }
                self.errors()
            }
            (Delete, ["api", "errors", id]) => {
                if !errlog::get().ok_or_else(not_found)?.remove(Some(id))? {
                    return Err(not_found());
                }
                self.errors()
            }
            (Post, ["api", "server", "check"]) => self.check_update(),
            (Post, ["api", "server", "update"]) => self.start_update(true),
            (Post, ["api", "server", "restart"]) => self.start_update(false),
            (Post, ["api", "worker", "pause"]) => {
                self.reg.set_paused(true)?;
                self.server_info()
            }
            (Post, ["api", "worker", "review-only"]) => {
                self.reg.set_review_only(true)?;
                self.server_info()
            }
            (Post, ["api", "worker", "all"]) => {
                self.reg.set_review_only(false)?;
                self.server_info()
            }
            (Post, ["api", "worker", "run"]) => {
                self.reg.set_paused(false)?;
                self.server_info()
            }
            (Post, ["api", "worker", "finish-mode"]) => {
                #[derive(serde::Deserialize)]
                struct Body {
                    on: Option<bool>,
                }
                let b: Body = parse(body)?;
                self.set_finish_override(b.on);
                self.server_info()
            }
            (Post, ["api", "status", "resume"]) => {
                let mut p = self.pause.lock().unwrap();
                p.until = 0;
                p.strikes = 0;
                self.cooling.lock().unwrap().clear();
                Ok(json!({ "ok": true }))
            }
            (Put, ["api", "settings"]) => {
                let s: Settings = parse(body)?;
                self.reg
                    .save_settings(&s)
                    .map_err(|e| bad(format!("{e:#}")))?;
                Ok(json!(s))
            }
            (Get, ["api", "providers"]) => Ok(json!(self.reg.provider_status())),
            (Put, ["api", "providers", id]) => {
                #[derive(Deserialize)]
                struct B {
                    key: String,
                }
                if crate::providers::get(id).is_none() {
                    return Err(not_found());
                }
                let b: B = parse(body)?;
                // The error never carries the key (validate only names the id).
                self.reg
                    .set_provider_key(id, &b.key)
                    .map_err(|e| bad(format!("{e:#}")))?;
                self.provider_json(id)
            }
            (Delete, ["api", "providers", id]) => {
                if crate::providers::get(id).is_none() {
                    return Err(not_found());
                }
                self.reg.clear_provider_key(id)?;
                self.provider_json(id)
            }
            (Post, ["api", "providers", id, "test"]) => {
                #[derive(Deserialize, Default)]
                struct B {
                    #[serde(default)]
                    key: Option<String>,
                }
                if crate::providers::get(id).is_none() {
                    return Err(not_found());
                }
                let b: B = if matches!(body.trim(), "" | "null") {
                    B::default()
                } else {
                    parse(body)?
                };
                let given = b.key.filter(|k| !k.trim().is_empty());
                let Some(key) = given.or_else(|| self.reg.provider_key(id)) else {
                    return Err(bad("no key stored for this provider"));
                };
                Ok(match crate::providers::test(id, &key) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => json!({ "ok": false, "error": secrets::redact(&e, &[key.trim()]) }),
                })
            }
            (Get, ["api", "inbox"]) => self.inbox(),
            (Post, ["api", "inbox", id, "merge"]) => self.merge_pr(id),
            (Get, ["api", "tasks"]) => self.tasks(query_param(query, "project").as_deref()),
            (Get, ["api", "routes"]) => self.route_usage(query_param(query, "project").as_deref()),
            (Get, ["api", "outcomes"]) => self.outcomes(
                query_param(query, "project").as_deref(),
                query_param(query, "days").as_deref(),
            ),
            (Post, ["api", "tasks"]) => self.create_task(body),
            (Get, ["api", "tasks", id, "group"]) => self.group_cards(id),
            (Get, ["api", "tasks", id]) => Ok(self.task_json(&self.task(id)?.2)),
            (Patch, ["api", "tasks", id]) => self.patch_task(id, body),
            (Delete, ["api", "tasks", id]) => self.delete_task(id),
            (Get, ["api", "tasks", id, "diff"]) => {
                let (p, _, t) = self.task(id)?;
                let (Some(base), Some(branch)) = (&t.base, &t.branch) else {
                    return Err(conflict("this task has no branch yet"));
                };
                let (stat, patch) = git::diff(&p.path, base, branch)?;
                Ok(json!({ "stat": stat, "patch": patch }))
            }
            (Post, ["api", "tasks", id, "merge"]) => self.merge_task(id),
            (Post, ["api", "tasks", id, "changes"]) => self.request_changes(id, body),
            (Get, ["api", "agent-catalog"]) => {
                Ok(json!({ "agents": *self.catalog.lock().unwrap() }))
            }
            (Post, ["api", "agent-catalog", "refresh"]) => {
                let fresh = detect_catalog();
                *self.catalog.lock().unwrap() = fresh.clone();
                Ok(json!({ "agents": fresh }))
            }
            (Get, ["api", "projects", id, "agents"]) => {
                let p = self.project(id)?;
                let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
                let list: Vec<Value> = cfg
                    .profile_names()
                    .into_iter()
                    .map(|(name, pr)| {
                        json!({
                            "name": name,
                            "description": pr.description,
                            "model": pr.model.or(cfg.agent.model.clone()),
                            "builtin": config::builtin_profile(&name).is_some() && !cfg.agents.contains_key(&name),
                            "implements": name != "planner" && name != "reviewer",
                        })
                    })
                    .collect();
                Ok(
                    json!({ "agents": list, "review": { "enabled": cfg.review.enabled, "agent": cfg.review.agent, "maxRounds": cfg.review.max_rounds }, "autopilot": { "queue": cfg.autopilot.queue, "plan": cfg.autopilot.plan, "land": cfg.autopilot.land }, "maxCostUsd": cfg.max_cost_usd }),
                )
            }
            (Post, ["api", "tasks", id, "discard"]) => self.discard_task(id),
            (Post, ["api", "tasks", id, "stop"]) => self.stop_task(id),
            (Post, ["api", "tasks", id, "pause"]) => self.pause_task(id),
            (Post, ["api", "tasks", id, "answer"]) => self.answer_task(id, body),
            (Post, ["api", "tasks", id, "resume"]) => self.resume_task(id),
            (Post, ["api", "tasks", id, "open"]) => self.open_task(id, body, auth),
            (Post, ["api", "tasks", id, "handback"]) => self.handback_task(id),
            (Get, ["api", "tasks", id, "denials"]) => self.denials(id),
            (Post, ["api", "tasks", id, "allow"]) => self.allow(id, body),
            (Post, ["api", "tasks", id, "allow-host"]) => self.allow_host(id, body),
            (Post, ["api", "tasks", id, "approve"]) => self.approve_task(id),
            (Post, ["api", "tasks", id, "reject"]) => self.reject_task(id),
            (Post, ["api", "tasks", id, "plan"]) => self.start_plan(id),
            (Get, ["api", "tasks", id, "chat"]) => {
                let (_, board, _) = self.task(id)?;
                Ok(json!(board.chat(id)?))
            }
            (Post, ["api", "tasks", id, "chat"]) => self.chat_message(id, body),
            (Get, ["api", "tasks", id, "live"]) => Ok(json!(self.live(id))),
            (Get, ["api", "projects", id, "sessions"]) => {
                Ok(json!(Sessions::open(&self.project(id)?.path).list()?))
            }
            (Post, ["api", "projects", id, "sessions"]) => self.ask(id, None, body),
            (Get, ["api", "projects", id, "sessions", sid]) => {
                let sessions = Sessions::open(&self.project(id)?.path);
                let s = sessions.get(sid)?.ok_or_else(not_found)?;
                // The draft before the entries: the reply is posted before
                // its draft is dropped, so a read never misses both.
                let draft = self.drafts.lock().unwrap().get(*sid).cloned();
                let live = self.live(sid);
                let entries = sessions.entries(sid)?;
                Ok(json!({ "session": s, "entries": entries, "live": live, "draft": draft }))
            }
            (Post, ["api", "projects", id, "sessions", sid]) => self.ask(id, Some(sid), body),
            (Delete, ["api", "projects", id, "sessions", sid]) => {
                let sessions = Sessions::open(&self.project(id)?.path);
                let s = sessions.get(sid)?.ok_or_else(not_found)?;
                if s.busy {
                    return Err(conflict("harn is still answering in this session"));
                }
                sessions.delete(sid)?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(not_found()),
        }
    }

    fn valid_session(&self, id: &str) -> Option<Session> {
        let now = crate::runlog::now_ms() as u64;
        let mut sessions = self.sessions.lock().unwrap();
        match sessions.get(id) {
            Some(s) if s.expires_at > now => Some(s.clone()),
            Some(_) => {
                sessions.remove(id);
                None
            }
            None => None,
        }
    }

    /// `AuthMode::Proxy`'s login: the identity header, but only from a
    /// trusted proxy IP, and (when a Cloudflare team domain is configured)
    /// only once `Cf-Access-Jwt-Assertion` verifies. `None` means
    /// unauthenticated, regardless of why.
    fn proxy_identity(&self, auth: &Auth, cfg: &crate::projects::ProxySettings) -> Option<String> {
        let trusted = auth
            .peer
            .is_some_and(|ip| trusted_proxy(ip, &cfg.trusted_proxies));
        if !trusted {
            return None;
        }
        if let (Some(domain), Some(aud)) = (&cfg.cloudflare_team_domain, &cfg.cloudflare_audience) {
            // The header's claims are not trusted by themselves: Cloudflare's
            // own docs warn the JWT is the real credential, even from a
            // trusted proxy IP with a plausible-looking header.
            let jwt = auth.header("Cf-Access-Jwt-Assertion")?;
            let jwks = self.cloudflare_jwks(domain).ok()?;
            return crate::cfaccess::verify(jwt, &jwks, aud).ok();
        }
        auth.header(&cfg.header)
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(String::from)
    }

    /// Cloudflare Access's JWKS for `team_domain`, from the cache if fresh,
    /// fetched and cached otherwise.
    fn cloudflare_jwks(&self, team_domain: &str) -> Result<String> {
        {
            let cache = self.cf_jwks.lock().unwrap();
            if let Some(c) = cache.as_ref() {
                if c.team_domain == team_domain && c.fetched_at.elapsed() < CF_JWKS_TTL {
                    return Ok(c.json.clone());
                }
            }
        }
        let json = crate::cfaccess::fetch_jwks(team_domain)?;
        *self.cf_jwks.lock().unwrap() = Some(CfJwks {
            team_domain: team_domain.to_string(),
            json: json.clone(),
            fetched_at: std::time::Instant::now(),
        });
        Ok(json)
    }

    /// Which login methods the login page may offer. Public (the page is
    /// shown before anyone is logged in) and secret-free: only booleans.
    fn auth_providers(&self, settings: &Settings) -> Reply {
        let auth = &settings.auth;
        let oidc = auth.mode == AuthMode::Oidc
            && !auth.oidc.issuer.trim().is_empty()
            && !auth.oidc.client_id.trim().is_empty();
        let github =
            auth.mode == AuthMode::Password && github::configured(self.reg.home(), &auth.github);
        Ok(json!({
            "mode": auth.mode,
            "password": matches!(auth.mode, AuthMode::Password | AuthMode::Oidc),
            "github": github,
            "oidc": oidc,
        }))
    }

    /// The CSRF token of the caller's own session (behind the login gate), so
    /// the app can read it after a redirect-based sign-in (SSO, GitHub).
    fn auth_session(&self, auth: &Auth) -> Reply {
        let session = auth
            .cookie
            .and_then(|c| cookie_value(c, "harn_session"))
            .and_then(|id| self.valid_session(&id))
            .ok_or_else(not_found)?;
        Ok(json!({ "csrf": session.csrf }))
    }

    fn auth_setup(&self, body: &str) -> Reply {
        let settings = self.reg.settings()?;
        if settings.auth.mode == AuthMode::Off {
            return Err(not_found());
        }
        #[derive(Deserialize)]
        struct B {
            token: String,
            username: String,
            password: String,
        }
        let b: B = parse(body)?;
        if crate::auth::load_admin(self.reg.home())?.is_some() {
            return Err(conflict("an admin account already exists"));
        }
        if !crate::auth::consume_setup_token(self.reg.home(), &b.token).unwrap_or(false) {
            return Err(Fail(401, "invalid, used, or missing setup token".into()));
        }
        let username = b.username.trim();
        if username.is_empty() || b.password.len() < 8 {
            return Err(bad("a username and an 8+ character password are required"));
        }
        let password_hash = crate::auth::hash_password(&b.password)?;
        crate::auth::save_admin(
            self.reg.home(),
            &crate::auth::Admin {
                username: username.to_string(),
                password_hash,
                totp: None,
            },
        )?;
        Ok(json!({ "ok": true }))
    }

    /// Returns a 429 `Fail` if `key` is still inside its backoff window after
    /// consecutive failures, shared by the password and TOTP login steps.
    fn check_login_backoff(&self, key: &str, now: u64) -> std::result::Result<(), Fail> {
        let attempts = self.login_attempts.lock().unwrap();
        if let Some(a) = attempts.get(key) {
            let wait = login_backoff_secs(a.failures);
            let elapsed = now.saturating_sub(a.at) / 1000;
            if wait > 0 && elapsed < wait {
                return Err(Fail(
                    429,
                    format!("too many attempts; retry in {}s", wait - elapsed),
                ));
            }
        }
        Ok(())
    }

    fn record_login_failure(&self, key: String, now: u64) {
        let mut attempts = self.login_attempts.lock().unwrap();
        let a = attempts.entry(key).or_default();
        a.failures += 1;
        a.at = now;
    }

    /// Creates a session and its `Set-Cookie` header, the last step of
    /// either login path.
    fn issue_session(
        &self,
        username: String,
        settings: &Settings,
        now: u64,
        extra: &mut Vec<(String, String)>,
    ) -> Value {
        let session_id = crate::auth::random_token();
        let csrf = crate::auth::random_token();
        let max_age = settings.auth.session_hours * 3600;
        self.sessions.lock().unwrap().insert(
            session_id.clone(),
            Session {
                csrf: csrf.clone(),
                expires_at: now + max_age * 1000,
            },
        );
        extra.push((
            "Set-Cookie".into(),
            format!(
                "harn_session={session_id}; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age}"
            ),
        ));
        json!({ "ok": true, "csrf": csrf, "username": username })
    }

    /// Starts an OIDC login: remembers a fresh state, nonce and PKCE
    /// verifier, and redirects (302) to the provider.
    fn oidc_login(&self, settings: &Settings, extra: &mut Vec<(String, String)>) -> Reply {
        if settings.auth.mode != AuthMode::Oidc {
            return Err(not_found());
        }
        let cfg = &settings.auth.oidc;
        let d = crate::oidc::discover(&cfg.issuer)
            .map_err(|e| Fail(502, format!("OIDC discovery failed: {e:#}")))?;
        let (state, nonce, verifier) = (
            crate::auth::random_token(),
            crate::auth::random_token(),
            crate::auth::random_token(),
        );
        let now = crate::runlog::now_ms() as u64;
        let url = crate::oidc::authorization_url(
            &d,
            cfg,
            &state,
            &nonce,
            &crate::oidc::pkce_challenge(&verifier),
        );
        {
            let mut pending = self.oidc_pending.lock().unwrap();
            pending.retain(|_, p| now.saturating_sub(p.at) < PENDING_LOGIN_TTL_MS);
            pending.insert(
                state,
                OidcPending {
                    verifier,
                    nonce,
                    at: now,
                },
            );
        }
        extra.push(("Location".into(), url));
        Ok(json!({ "ok": true }))
    }

    /// The provider's redirect back: exchanges the code, validates the ID
    /// token, checks the allowlist, and issues a session.
    fn oidc_callback(
        &self,
        query: &str,
        settings: &Settings,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        if settings.auth.mode != AuthMode::Oidc {
            return Err(not_found());
        }
        let cfg = &settings.auth.oidc;
        if let Some(err) = query_param(query, "error") {
            return Err(Fail(401, format!("the provider refused the login: {err}")));
        }
        let now = crate::runlog::now_ms() as u64;
        let pending = query_param(query, "state")
            .and_then(|s| self.oidc_pending.lock().unwrap().remove(&s))
            .filter(|p| now.saturating_sub(p.at) < PENDING_LOGIN_TTL_MS)
            .ok_or_else(|| Fail(401, "unknown or expired login state".into()))?;
        let code = query_param(query, "code").ok_or_else(|| bad("missing code"))?;
        let fail = |e: anyhow::Error| Fail(401, format!("OIDC login failed: {e:#}"));
        let secret = crate::oidc::client_secret(cfg).map_err(|e| Fail(500, format!("{e:#}")))?;
        let d = crate::oidc::discover(&cfg.issuer).map_err(fail)?;
        let jwt =
            crate::oidc::exchange_code(&d, cfg, &secret, &code, &pending.verifier).map_err(fail)?;
        let jwks = crate::oidc::fetch_jwks(&d).map_err(fail)?;
        let who =
            crate::oidc::verify_id_token(&jwt, &jwks, &cfg.issuer, &cfg.client_id, &pending.nonce)
                .map_err(fail)?;
        if !crate::oidc::is_allowed(&who.email, cfg) {
            return Err(Fail(403, format!("{} is not allowed to log in", who.email)));
        }
        Ok(self.issue_session(who.email, settings, now, extra))
    }

    fn auth_login(
        &self,
        body: &str,
        settings: &Settings,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        #[derive(Deserialize)]
        struct B {
            username: String,
            password: String,
        }
        let b: B = parse(body)?;
        let key = b.username.trim().to_lowercase();
        let now = crate::runlog::now_ms() as u64;
        self.check_login_backoff(&key, now)?;
        let admin = crate::auth::load_admin(self.reg.home())?;
        let ok = admin.as_ref().is_some_and(|a| {
            a.username.eq_ignore_ascii_case(b.username.trim())
                && crate::auth::verify_password(&a.password_hash, &b.password)
        });
        if !ok {
            self.record_login_failure(key, now);
            return Err(Fail(401, "invalid username or password".into()));
        }
        let admin = admin.unwrap();
        let totp_active = admin.totp.as_ref().is_some_and(|t| t.confirmed);
        if totp_active || settings.auth.require_totp {
            // No session yet. The failure count stays until the second
            // factor succeeds, so wrong codes keep building the backoff.
            let pending_id = crate::auth::random_token();
            self.pending_logins.lock().unwrap().insert(
                pending_id.clone(),
                PendingLogin {
                    username: admin.username,
                    at: now,
                    enroll: !totp_active,
                },
            );
            return Ok(if totp_active {
                json!({ "totpRequired": true, "pending": pending_id })
            } else {
                json!({ "totpEnrollRequired": true, "pending": pending_id })
            });
        }
        self.login_attempts.lock().unwrap().remove(&key);
        Ok(self.issue_session(admin.username, settings, now, extra))
    }

    /// The second login step once `auth_login` returned `totpRequired`: a
    /// pending id plus either a TOTP code or an unused recovery code.
    fn auth_login_totp(
        &self,
        body: &str,
        settings: &Settings,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        #[derive(Deserialize)]
        struct B {
            pending: String,
            #[serde(default)]
            code: Option<String>,
            #[serde(default, rename = "recoveryCode")]
            recovery_code: Option<String>,
        }
        let b: B = parse(body)?;
        let now = crate::runlog::now_ms() as u64;
        let pending = {
            let mut pendings = self.pending_logins.lock().unwrap();
            pendings
                .remove(&b.pending)
                .filter(|p| now.saturating_sub(p.at) < PENDING_LOGIN_TTL_MS && !p.enroll)
        };
        let Some(pending) = pending else {
            return Err(Fail(401, "expired or unknown pending login".into()));
        };
        let key = pending.username.to_lowercase();
        self.check_login_backoff(&key, now)?;
        let mut admin = crate::auth::load_admin(self.reg.home())?
            .filter(|a| a.username == pending.username)
            .ok_or_else(not_found)?;
        let ok = {
            let Some(factor) = admin.totp.as_mut().filter(|t| t.confirmed) else {
                return Err(Fail(401, "TOTP is not active on this account".into()));
            };
            match (&b.code, &b.recovery_code) {
                (Some(code), _) => crate::auth::verify_totp(&factor.secret, code),
                (None, Some(rc)) => crate::auth::consume_recovery_code(factor, rc),
                (None, None) => false,
            }
        };
        if !ok {
            self.record_login_failure(key, now);
            return Err(Fail(401, "invalid TOTP code or recovery code".into()));
        }
        crate::auth::save_admin(self.reg.home(), &admin)?;
        self.login_attempts.lock().unwrap().remove(&key);
        Ok(self.issue_session(admin.username, settings, now, extra))
    }

    /// The username behind an enroll-only pending id in `body`, if there is
    /// one and it is live. The id stays valid: it is spent by a successful
    /// confirm.
    fn enroll_pending(&self, body: &str) -> std::result::Result<Option<String>, Fail> {
        let Some(id) = pending_id_in(body) else {
            return Ok(None);
        };
        let now = crate::runlog::now_ms() as u64;
        let pendings = self.pending_logins.lock().unwrap();
        match pendings.get(&id) {
            Some(p) if p.enroll && now.saturating_sub(p.at) < PENDING_LOGIN_TTL_MS => {
                Ok(Some(p.username.clone()))
            }
            _ => Err(Fail(401, "expired or unknown pending login".into())),
        }
    }

    /// Issues a fresh, unconfirmed TOTP secret for the (one) admin account.
    /// It refuses while a confirmed factor exists, so a hijacked session or
    /// API token cannot silently switch 2FA off.
    fn totp_enroll(&self, body: &str) -> Reply {
        self.enroll_pending(body)?;
        let admin = crate::auth::load_admin(self.reg.home())?.ok_or_else(not_found)?;
        if admin.totp.as_ref().is_some_and(|t| t.confirmed) {
            return Err(conflict("TOTP is already active"));
        }
        let secret = crate::auth::generate_totp_secret();
        let uri = crate::auth::totp_uri(&admin.username, &secret);
        crate::auth::save_admin(
            self.reg.home(),
            &crate::auth::Admin {
                totp: Some(crate::auth::TotpFactor {
                    secret: secret.clone(),
                    confirmed: false,
                    recovery_codes: Vec::new(),
                }),
                ..admin
            },
        )?;
        Ok(json!({ "secret": secret, "uri": uri }))
    }

    /// Activates the pending TOTP enrollment once its secret and `code`
    /// agree, returning the recovery codes exactly once. With an enroll
    /// pending id it also issues the session, ending the forced-enrollment
    /// login.
    fn totp_confirm(
        &self,
        body: &str,
        settings: &Settings,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        #[derive(Deserialize)]
        struct B {
            code: String,
        }
        let b: B = parse(body)?;
        let pending_user = self.enroll_pending(body)?;
        let now = crate::runlog::now_ms() as u64;
        let key = pending_user.as_ref().map(|u| u.to_lowercase());
        if let Some(key) = &key {
            self.check_login_backoff(key, now)?;
        }
        let mut admin = crate::auth::load_admin(self.reg.home())?.ok_or_else(not_found)?;
        if admin.totp.as_ref().is_some_and(|f| f.confirmed) {
            return Err(conflict("TOTP is already active"));
        }
        let ok = admin
            .totp
            .as_ref()
            .is_some_and(|f| crate::auth::verify_totp(&f.secret, &b.code));
        if !ok {
            if let Some(key) = key {
                self.record_login_failure(key, now);
            }
            return Err(Fail(401, "invalid code".into()));
        }
        let codes = crate::auth::generate_recovery_codes();
        let factor = admin.totp.as_mut().expect("checked above");
        factor.confirmed = true;
        factor.recovery_codes = codes.iter().map(|c| crate::auth::sha256_hex(c)).collect();
        crate::auth::save_admin(self.reg.home(), &admin)?;
        let mut out = json!({ "ok": true, "recoveryCodes": codes });
        if let Some(key) = key {
            if let Some(id) = pending_id_in(body) {
                self.pending_logins.lock().unwrap().remove(&id);
            }
            self.login_attempts.lock().unwrap().remove(&key);
            let session = self.issue_session(admin.username, settings, now, extra);
            out["csrf"] = session["csrf"].clone();
            out["username"] = session["username"].clone();
        }
        Ok(out)
    }

    fn auth_logout(&self, auth: &Auth, extra: &mut Vec<(String, String)>) -> Reply {
        if let Some(id) = auth.cookie.and_then(|c| cookie_value(c, "harn_session")) {
            self.sessions.lock().unwrap().remove(&id);
        }
        extra.push((
            "Set-Cookie".into(),
            "harn_session=; HttpOnly; Secure; SameSite=Strict; Max-Age=0".into(),
        ));
        Ok(json!({ "ok": true }))
    }

    /// Starts the GitHub OAuth flow: the browser follows the URL this
    /// returns to GitHub's authorize page. Needs `[auth] mode = "password"`
    /// (GitHub login is an extra way into the same sessions, not a
    /// replacement for the gate that checks them) and `[auth.github]` fully
    /// set up.
    /// Swaps in a fake for the GitHub calls the callback route makes, so
    /// tests can exercise it without a reachable network.
    pub fn set_github_client(&self, client: impl github::Client + 'static) {
        *self.github_client.lock().unwrap() = Arc::new(client);
    }

    fn github_login(&self, settings: &Settings) -> Reply {
        if settings.auth.mode != AuthMode::Password
            || !github::configured(self.reg.home(), &settings.auth.github)
        {
            return Err(not_found());
        }
        let client_id = github::client_id(self.reg.home()).ok_or_else(not_found)?;
        let state = crate::auth::random_token();
        let now = crate::runlog::now_ms() as u64;
        self.oauth_states
            .lock()
            .unwrap()
            .insert(state.clone(), now + 10 * 60_000);
        let redirect_uri = github_redirect_uri(&settings.auth.github);
        Ok(json!({ "url": github::authorize_url(&client_id, &state, &redirect_uri) }))
    }

    /// Where GitHub sends the browser back after the user approves (or
    /// denies) the app: exchanges the code for a token, checks the
    /// allowlist, and creates a session if it passes.
    fn github_callback(
        &self,
        query: &str,
        settings: &Settings,
        extra: &mut Vec<(String, String)>,
    ) -> Reply {
        let cfg = &settings.auth.github;
        if settings.auth.mode != AuthMode::Password || !github::configured(self.reg.home(), cfg) {
            return Err(not_found());
        }
        let code = query_param(query, "code").ok_or_else(|| bad("missing code"))?;
        let state = query_param(query, "state").ok_or_else(|| bad("missing state"))?;
        let now = crate::runlog::now_ms() as u64;
        let valid_state = {
            let mut states = self.oauth_states.lock().unwrap();
            states.retain(|_, exp| *exp > now);
            states.remove(&state).is_some()
        };
        if !valid_state {
            return Err(bad("invalid or expired state"));
        }
        let client_id = github::client_id(self.reg.home()).ok_or_else(not_found)?;
        let client_secret = github::client_secret(self.reg.home()).ok_or_else(not_found)?;
        let redirect_uri = github_redirect_uri(cfg);
        let client = self.github_client.lock().unwrap().clone();
        let token = client
            .exchange_code(&client_id, &client_secret, &code, &redirect_uri)
            .map_err(|e| Fail(502, format!("{e:#}")))?;
        let username = client
            .fetch_username(&token)
            .map_err(|e| Fail(502, format!("{e:#}")))?;
        let org = cfg.allowed_org.trim();
        let orgs = if org.is_empty() {
            Vec::new()
        } else {
            client
                .fetch_org_logins(&token)
                .map_err(|e| Fail(502, format!("{e:#}")))?
        };
        let team = cfg.allowed_team.trim();
        let team_member = if !org.is_empty() && !team.is_empty() {
            client
                .is_team_member(&token, org, team, &username)
                .map_err(|e| Fail(502, format!("{e:#}")))?
        } else {
            false
        };
        if !github::allowed(&username, &orgs, team_member, cfg) {
            return Err(Fail(403, format!("{username} is not on the allowlist")));
        }
        let session_id = crate::auth::random_token();
        let csrf = crate::auth::random_token();
        let max_age = settings.auth.session_hours * 3600;
        self.sessions.lock().unwrap().insert(
            session_id.clone(),
            Session {
                csrf: csrf.clone(),
                expires_at: now + max_age * 1000,
            },
        );
        extra.push((
            "Set-Cookie".into(),
            format!(
                "harn_session={session_id}; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age}"
            ),
        ));
        Ok(json!({ "ok": true, "csrf": csrf, "username": username }))
    }

    fn list_tokens(&self) -> Reply {
        let tokens = crate::auth::load_tokens(self.reg.home())?;
        Ok(json!(tokens
            .into_iter()
            .map(|t| json!({ "id": t.id, "name": t.name, "createdAt": t.created_at }))
            .collect::<Vec<_>>()))
    }

    fn create_token(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            name: String,
        }
        let b: B = parse(body)?;
        let name = b.name.trim();
        if name.is_empty() {
            return Err(bad("a name is required"));
        }
        let (meta, raw) = crate::auth::create_token(self.reg.home(), name)?;
        Ok(json!({ "id": meta.id, "name": meta.name, "token": raw }))
    }

    fn revoke_token(&self, id: &str) -> Reply {
        if crate::auth::revoke_token(self.reg.home(), id)? {
            Ok(json!({ "ok": true }))
        } else {
            Err(not_found())
        }
    }

    fn project(&self, id: &str) -> std::result::Result<Project, Fail> {
        self.reg.get(id)?.ok_or_else(not_found)
    }

    fn task(&self, id: &str) -> std::result::Result<(Project, Board, Task), Fail> {
        self.find(id)?.ok_or_else(not_found)
    }

    fn projects(&self) -> Reply {
        let mut out = Vec::new();
        for p in self.reg.list()? {
            let tasks = Board::open(&p.path).list()?;
            let count = |c: Column| tasks.iter().filter(|t| t.column == c).count();
            let prefix = Config::load(&p.path)
                .map(|c| c.board.prefix)
                .unwrap_or_default();
            let usage = self.project_usage(&p);
            out.push(json!({
                "id": p.id, "name": p.name, "path": p.path, "prefix": prefix, "groupId": p.group_id,
                "disk": { "worktreesBytes": usage.0, "buildDirsBytes": usage.1 },
                "counts": {
                    "backlog": count(Column::Backlog), "ready": count(Column::Ready),
                    "running": count(Column::Running), "review": count(Column::Review),
                    "done": count(Column::Done), "failed": count(Column::Failed),
                },
            }));
        }
        Ok(json!(out))
    }

    /// Every group, with its member projects and their combined spend over
    /// the last 24 hours.
    fn groups(&self) -> Reply {
        let now = crate::runlog::now_ms() as u64;
        let all_projects = self.reg.list()?;
        let mut out = Vec::new();
        for g in self.reg.list_groups()? {
            let members: Vec<&Project> = all_projects
                .iter()
                .filter(|p| p.group_id.as_deref() == Some(g.id.as_str()))
                .collect();
            let ids: Vec<String> = members.iter().map(|p| p.id.clone()).collect();
            let spend = self.reg.spent_since_day_before_by(&ids, now)?;
            out.push(json!({
                "id": g.id,
                "name": g.name,
                "root": g.root,
                "contextFiles": g.context_files,
                "projects": members,
                "spend24h": spend,
            }));
        }
        Ok(json!(out))
    }

    fn add_group(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct B {
            name: Option<String>,
            root: Option<String>,
            #[serde(default)]
            project_ids: Vec<String>,
            /// Repos to register first ("Add as group"); their projects join the group.
            #[serde(default)]
            repos: Vec<String>,
        }
        let b: B = parse(body)?;
        let root = b
            .root
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(expand_home);
        let name = b
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| {
                root.as_ref()
                    .and_then(|r| r.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .ok_or_else(|| bad("a group name is required"))?;
        let mut ids = b.project_ids;
        let mut registered = self.reg.list()?;
        for repo in &b.repos {
            let path = expand_home(repo.trim());
            let top = crate::git::repo_root(&path)
                .map_err(|_| bad(format!("{} is not inside a git repository", path.display())))?;
            let id = match registered.iter().find(|p| p.path == top) {
                Some(p) => p.id.clone(),
                None => {
                    let p = self
                        .reg
                        .add(&top, None)
                        .map_err(|e| bad(format!("{e:#}")))?;
                    registered.push(p.clone());
                    p.id
                }
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let g = self
            .reg
            .add_group(&name, root.as_deref(), &ids)
            .map_err(|e| bad(format!("{e:#}")))?;
        let members: Vec<_> = self
            .reg
            .list()?
            .into_iter()
            .filter(|p| p.group_id.as_deref() == Some(g.id.as_str()))
            .collect();
        let mut out = json!(g);
        out["projects"] = json!(members);
        Ok(out)
    }

    fn patch_group(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct B {
            name: Option<String>,
            /// Empty string clears it.
            root: Option<String>,
            context_files: Option<Vec<String>>,
        }
        let b: B = parse(body)?;
        let root = b.root.map(|r| {
            let r = r.trim();
            if r.is_empty() {
                None
            } else {
                Some(expand_home(r))
            }
        });
        let g = self
            .reg
            .update_group(
                id,
                b.name.as_deref(),
                root.as_ref().map(|o| o.as_deref()),
                b.context_files,
            )
            .map_err(|e| bad(format!("{e:#}")))?;
        Ok(json!(g))
    }

    fn patch_project(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct B {
            /// Empty string clears it.
            group_id: Option<String>,
        }
        let b: B = parse(body)?;
        let p = self.project(id)?;
        let Some(gid) = b.group_id else {
            return Ok(json!(p));
        };
        let gid = Some(gid).filter(|g| !g.is_empty());
        let updated = self
            .reg
            .set_project_group(&p.id, gid.as_deref())
            .map_err(|e| bad(format!("{e:#}")))?;
        Ok(json!(updated))
    }

    fn add_project(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            path: String,
            name: Option<String>,
            toml: Option<String>,
        }
        let b: B = parse(body)?;
        let path = expand_home(b.path.trim());
        if let Some(t) = &b.toml {
            crate::config::Config::parse(t).map_err(|e| bad(format!("harn.toml: {e:#}")))?;
        }
        let p = self
            .reg
            .add(&path, b.name.as_deref())
            .map_err(|e| bad(format!("{e:#}")))?;
        // A harn.toml the person reviewed in the dialog; never over one the repo has.
        let toml_path = p.path.join(crate::config::FILE_NAME);
        let wrote_toml = match &b.toml {
            Some(t) if !toml_path.exists() => {
                std::fs::write(&toml_path, t).map_err(anyhow::Error::from)?;
                true
            }
            _ => false,
        };
        finish_add(&p, wrote_toml)
    }

    /// Starts a project from an empty (or new) folder: creates it, `git init`,
    /// starter files, the first commit, registers it, and queues a setup card.
    fn start_project(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct Gh {
            #[serde(default)]
            enabled: bool,
            #[serde(default = "yes")]
            private: bool,
        }
        fn yes() -> bool {
            true
        }
        #[derive(Deserialize)]
        struct B {
            parent: Option<String>,
            name: String,
            #[serde(default)]
            description: String,
            kind: Option<String>,
            github: Option<Gh>,
        }
        let b: B = parse(body)?;
        let name = b.name.trim().to_string();
        if name.is_empty() {
            return Err(bad("name is required"));
        }
        let folder = crate::slug::slugify(&name);
        let parent = b
            .parent
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home)
            .unwrap_or_else(|| home_dir().join("Documents").join("projects"));
        let target = parent.join(&folder);
        if let Some(p) = self.reg.list()?.into_iter().find(|p| p.path == target) {
            return Err(bad(format!(
                "{} is already registered as {}",
                target.display(),
                p.id
            )));
        }
        crate::start::check_target(&target).map_err(|e| bad(format!("{e:#}")))?;

        git::init(&target).map_err(|e| bad(format!("{e:#}")))?;
        crate::start::write_starter_files(&target, &name, &b.description)?;
        git::exclude_harn_dir(&target)?;
        let toml_path = target.join(config::FILE_NAME);
        let wrote_toml = if toml_path.exists() {
            false
        } else {
            let found = crate::inspect::inspect(&target)?;
            std::fs::write(&toml_path, found.toml).map_err(anyhow::Error::from)?;
            true
        };
        git::first_commit(&target, "Initial commit")?;
        let p = self
            .reg
            .add(&target, Some(&name))
            .map_err(|e| bad(format!("{e:#}")))?;
        let mut v = finish_add(&p, wrote_toml)?;

        let description = b.description.trim();
        if !description.is_empty() {
            let _g = self.lock.lock().unwrap();
            let board = Board::open(&p.path);
            let spec = crate::start::first_card_spec(&name, description, b.kind.as_deref());
            let mut t = Task::new(
                &p.id,
                "Set up the project",
                &spec,
                Column::Backlog,
                board.next_order(Column::Backlog)?,
            );
            board.save(&mut t)?;
            board.post(&t.id, &ChatEntry::new("you", "message", t.prompt()))?;
            v["task"] = json!(t);
        }

        if let Some(gh) = b.github.filter(|g| g.enabled) {
            let vis = if gh.private { "--private" } else { "--public" };
            let out = Command::new("gh")
                .args([
                    "repo", "create", &folder, vis, "--source", ".", "--remote", "origin",
                ])
                .current_dir(&p.path)
                .output();
            let error = match out {
                Ok(o) if o.status.success() => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Some(format!("could not run gh: {e}")),
            };
            if let Some(msg) = error {
                v["githubError"] = json!(if msg.is_empty() {
                    "gh repo create failed".to_string()
                } else {
                    msg
                });
            }
        }
        Ok(v)
    }

    /// Repositories in the usual code folders, each with the project it is
    /// already added as.
    fn fs_repos(&self) -> Reply {
        let added = self.reg.list()?;
        let repos: Vec<Value> = crate::browse::find_repos(&home_dir())
            .into_iter()
            .map(|r| {
                let id = added
                    .iter()
                    .find(|p| p.path == r.path)
                    .map(|p| p.id.clone());
                let mut v = json!(r);
                v["addedAs"] = json!(id);
                v
            })
            .collect();
        Ok(json!({ "home": home_dir(), "repos": repos }))
    }

    fn inspect_project(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            path: String,
        }
        let b: B = parse(body)?;
        let path = expand_home(b.path.trim());
        if !path.is_dir() {
            return Err(bad(format!("{} is not a folder", path.display())));
        }
        let found = crate::inspect::inspect(&path).map_err(|e| bad(format!("{e:#}")))?;
        let registered = self.reg.list()?.into_iter().find(|p| p.path == found.root);
        let mut v = json!(found);
        v["registeredAs"] = json!(registered.map(|p| p.id));
        Ok(v)
    }

    /// A task as JSON, with GitHub's cached PR status under `pr` when it
    /// has a PR. A failed lookup leaves `pr` out rather than failing.
    fn task_json(&self, t: &Task) -> Value {
        let mut v = json!(t);
        if let Some(url) = &t.pr_url {
            if let Ok(status) = self.inbox.get(url, || inbox::fetch(url)) {
                v["pr"] = json!(status);
            }
        }
        v
    }

    fn route_usage(&self, project: Option<&str>) -> Reply {
        let _g = self.lock.lock().unwrap();
        let mut all = Vec::new();
        for p in self.reg.list()? {
            if project.is_some_and(|id| id != p.id && id != "all") {
                continue;
            }
            all.extend(Board::open(&p.path).list()?);
        }
        Ok(json!(route_totals(&all)))
    }

    fn outcomes(&self, project: Option<&str>, days: Option<&str>) -> Reply {
        let days = match days {
            Some(d) => d
                .parse::<u64>()
                .map_err(|_| bad("days must be a whole number"))?,
            None => crate::outcomes::DEFAULT_DAYS,
        };
        let now = crate::runlog::now_ms() as u64;
        let _g = self.lock.lock().unwrap();
        let mut rows = Vec::new();
        for p in self.reg.list()? {
            if project.is_some_and(|id| id != p.id && id != "all") {
                continue;
            }
            let tasks = Board::open(&p.path).list()?;
            rows.extend(crate::outcomes::rows(&p.path, &tasks, days, now));
        }
        Ok(json!(crate::outcomes::report(rows, days)))
    }

    fn tasks(&self, project: Option<&str>) -> Reply {
        let mut rows = Vec::new();
        {
            let _g = self.lock.lock().unwrap();
            for p in self.reg.list()? {
                if project.is_some_and(|id| id != p.id && id != "all") {
                    continue;
                }
                let tasks = Board::open(&p.path).list()?;
                let base_cfg = Config::load(&p.path);
                let mut ready: Vec<&Task> =
                    tasks.iter().filter(|t| t.column == Column::Ready).collect();
                ready.sort_by(|a, b| board::queue_cmp(a, b));
                let position: HashMap<String, usize> = ready
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| (t.id.clone(), i + 1))
                    .collect();
                for t in &tasks {
                    let pos = position.get(&t.id).copied();
                    let web = match (&base_cfg, &t.agent) {
                        (Ok(c), Some(a)) => c.for_agent(a).is_ok_and(|c| c.reads_untrusted()),
                        (Ok(c), None) => c.reads_untrusted(),
                        _ => false,
                    };
                    rows.push((t.order, pos, waiting_on(t, &tasks), web, t.clone()));
                }
            }
        }
        // The lock is released: `gh` lookups must not stall task mutations.
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        let out = rows
            .into_iter()
            .map(|(_, pos, waiting, web, t)| {
                let mut v = self.task_json(&t);
                v["queuePosition"] = json!(pos);
                v["readsWeb"] = json!(web);
                v["waitingOn"] = json!(waiting);
                v
            })
            .collect::<Vec<_>>();
        Ok(json!(out))
    }

    /// Every card across every project with an open PR of harn's, waiting on
    /// GitHub (checks, review, merge), newest-ordered-card first.
    fn inbox(&self) -> Reply {
        let mut out = Vec::new();
        for p in self.reg.list()? {
            let tasks = Board::open(&p.path).list()?;
            for t in tasks {
                let Some(url) = t.pr_url.clone() else {
                    continue;
                };
                if t.column == Column::Done {
                    continue;
                }
                let status = self.inbox.get(&url, || inbox::fetch(&url)).ok();
                let mut v = json!(t);
                // `project` already names the project id; add its name too.
                v["projectName"] = json!(p.name);
                v["pr"] = json!(status);
                out.push((t.order, v));
            }
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(json!(out.into_iter().map(|(_, v)| v).collect::<Vec<_>>()))
    }

    /// Squash-merges a card's PR on GitHub, then marks the card done.
    fn merge_pr(&self, id: &str) -> Reply {
        // The `gh` call is a network round trip: run it without the lock.
        let url = {
            let _g = self.lock.lock().unwrap();
            let (_p, _board, t) = self.task(id)?;
            t.pr_url.ok_or_else(|| conflict("this card has no PR"))?
        };
        inbox::merge(&url).map_err(|e| conflict(format!("{e:#}")))?;
        let _g = self.lock.lock().unwrap();
        let (p, board, mut t) = self.task(id)?;
        complete_via_pr(&p, &board, &mut t)?;
        close_epics(&board);
        Ok(json!(t))
    }

    fn create_task(&self, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            project: String,
            title: String,
            #[serde(default)]
            body: String,
            column: Option<Column>,
            agent: Option<String>,
            priority: Option<u8>,
            #[serde(default)]
            kind: Kind,
            parent: Option<String>,
            #[serde(default, rename = "dependsOn")]
            depends_on: Vec<String>,
            #[serde(default)]
            source: Source,
        }
        let b: B = parse(body)?;
        if b.title.trim().is_empty() {
            return Err(bad("title is required"));
        }
        let column = b.column.unwrap_or(Column::Backlog);
        if !column.is_manual() {
            return Err(bad("new tasks go to backlog or ready"));
        }
        if b.kind == Kind::Epic && column != Column::Backlog {
            return Err(bad("an epic never runs: it goes to backlog"));
        }
        let p = self.project(&b.project)?;
        let _g = self.lock.lock().unwrap();
        let board = Board::open(&p.path);
        let mut t = Task::new(&p.id, &b.title, &b.body, column, board.next_order(column)?);
        t.agent = b.agent.filter(|a| !a.is_empty());
        if t.agent.is_none() {
            if let Ok(cfg) = Config::load(&p.path) {
                t.agent = crate::router::pick(&cfg, &p.path, &t.prompt());
            }
        }
        t.kind = b.kind;
        t.source = b.source;
        t.priority = check_priority(b.priority)?.unwrap_or(t.priority);
        if let Some(parent) = b.parent.filter(|x| !x.is_empty()) {
            check_parent(&board, &t.id, &parent)?;
            t.parent = Some(parent);
        }
        if !b.depends_on.is_empty() {
            check_depends_on(&self.group_tasks(&t.project)?, &t.id, &b.depends_on)?;
            t.depends_on = b.depends_on;
        }
        fill_touches(&p.path, &mut t);
        board.save(&mut t)?;
        board.post(&t.id, &ChatEntry::new("you", "message", t.prompt()))?;
        Ok(json!(t))
    }

    fn patch_task(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct B {
            title: Option<String>,
            body: Option<String>,
            column: Option<Column>,
            order: Option<f64>,
            /// Empty string clears it.
            agent: Option<String>,
            priority: Option<u8>,
            kind: Option<Kind>,
            /// The epic or card this one belongs to; empty string clears it.
            parent: Option<String>,
            /// Other cards that must be Done before this one runs.
            depends_on: Option<Vec<String>>,
        }
        let b: B = parse(body)?;
        let text_changed = b.title.is_some() || b.body.is_some();
        let agent_given = b.agent.is_some();
        let _g = self.lock.lock().unwrap();
        let (p, board, mut t) = self.task(id)?;
        if let Some(pr) = check_priority(b.priority)? {
            t.priority = pr;
        }
        if let Some(parent) = b.parent {
            if parent.is_empty() {
                t.parent = None;
            } else {
                check_parent(&board, &t.id, &parent)?;
                t.parent = Some(parent);
            }
        }
        if let Some(deps) = b.depends_on {
            if matches!(t.column, Column::Running | Column::Done) {
                return Err(conflict(
                    "a running or done card's dependencies cannot be edited",
                ));
            }
            check_depends_on(&self.group_tasks(&t.project)?, &t.id, &deps)?;
            t.depends_on = deps;
        }
        if let Some(kind) = b.kind.filter(|k| *k != t.kind) {
            if t.column != Column::Backlog || t.planning {
                return Err(conflict("only a backlog card can become an epic or a task"));
            }
            t.kind = kind;
        }
        if t.is_epic() && b.column.is_some_and(|c| c != Column::Backlog) {
            return Err(conflict(
                "an epic never runs; it moves to done with its cards",
            ));
        }
        let editable = matches!(t.column, Column::Backlog | Column::Ready | Column::Failed);
        if t.planning && (b.column.is_some() || b.title.is_some() || b.body.is_some()) {
            return Err(conflict("the planner is still working on this card"));
        }
        if (b.title.is_some() || b.body.is_some() || b.agent.is_some()) && !editable {
            return Err(conflict(
                "only backlog, ready and failed tasks can be edited",
            ));
        }
        if let Some(title) = b.title {
            if title.trim().is_empty() {
                return Err(bad("title is required"));
            }
            t.title = title.trim().into();
        }
        if let Some(text) = b.body {
            t.body = text.trim().into();
        }
        if let Some(a) = b.agent {
            t.agent = Some(a).filter(|a| !a.is_empty());
        }
        if text_changed && !agent_given && t.agent.is_none() {
            if let Ok(cfg) = Config::load(&p.path) {
                t.agent = crate::router::pick(&cfg, &p.path, &t.prompt());
            }
        }
        if let Some(col) = b.column.filter(|c| *c != t.column) {
            if !col.is_manual() {
                return Err(conflict(
                    "cards move to running, review and done on their own",
                ));
            }
            match t.column {
                Column::Backlog | Column::Ready => {}
                Column::Failed => clear_branch(&p, &mut t)?,
                _ => {
                    return Err(conflict(
                        format!("a {:?} card cannot be moved by hand", t.column).to_lowercase(),
                    ))
                }
            }
            t.column = col;
        }
        if let Some(o) = b.order {
            t.order = o;
        }
        fill_touches(&p.path, &mut t);
        board.save(&mut t)?;
        close_epics(&board);
        Ok(json!(board.get(id)?.unwrap_or(t)))
    }

    fn delete_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (p, board, mut t) = self.task(id)?;
        if t.column == Column::Running {
            return Err(conflict("the task is running"));
        }
        if t.column != Column::Done {
            if let Some(b) = &t.branch {
                release_card_of(&p, b);
            }
            clear_branch(&p, &mut t)?;
        }
        board.delete(id)?;
        // Its cards stay, on their own.
        for mut c in board.list()? {
            if c.parent.as_deref() == Some(id) {
                c.parent = None;
                board.save(&mut c)?;
            }
        }
        Ok(json!({ "ok": true }))
    }

    /// The project's branch against its remote, and the last push.
    fn push_state(&self, p: &Project) -> Reply {
        let mode = Config::load(&p.path)
            .map(|c| c.autopilot.push)
            .unwrap_or_default();
        let state = if mode == config::Push::Off {
            None
        } else {
            remote::state(&p.path, remote::REMOTE).unwrap_or(None)
        };
        let run = self
            .pushes
            .lock()
            .unwrap()
            .get(&p.id)
            .cloned()
            .unwrap_or_default();
        Ok(json!({ "mode": mode, "state": state, "run": run }))
    }

    /// Pushes in the background; one push per project at a time. The board
    /// polls `push_state` for the outcome.
    fn start_push(&self, p: &Project, card: Option<&str>) -> std::result::Result<(), Fail> {
        let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
        if cfg.autopilot.push == config::Push::Off {
            return Err(conflict(
                "pushing is off for this project ([autopilot] push)",
            ));
        }
        if remote::state(&p.path, remote::REMOTE)?.is_none() {
            return Err(conflict(format!(
                "no `{}` remote, or no branch checked out",
                remote::REMOTE
            )));
        }
        {
            let mut all = self.pushes.lock().unwrap();
            let run = all.entry(p.id.clone()).or_default();
            if run.pushing {
                return Err(conflict("already pushing"));
            }
            run.pushing = true;
        }
        let app = self
            .this
            .get()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| Fail(500, "server not ready".into()))?;
        let p = p.clone();
        let card = card.map(str::to_string);
        std::thread::spawn(move || {
            let res = remote::push(&p.path, remote::REMOTE, &cfg.checks);
            let pushed = res.is_ok();
            {
                let mut all = app.pushes.lock().unwrap();
                let run = all.entry(p.id.clone()).or_default();
                run.pushing = false;
                run.at = Some(crate::runlog::now_ms() as u64);
                match res {
                    Ok(m) => {
                        run.message = Some(m);
                        run.error = None;
                    }
                    Err(e) => {
                        run.message = None;
                        run.error = Some(format!("{e:#}"));
                    }
                }
            }
            // The deploy starts only after a push that went through.
            if pushed && cfg.deploy.when == config::DeployWhen::Auto {
                let _ = app.start_deploy(&p, card.as_deref(), false);
            }
        });
        Ok(())
    }

    /// Runs the project's deploy command in the background; one deploy per
    /// project at a time, and none while the project is held after a failure
    /// (unless `retry`, which lifts the hold first).
    fn start_deploy(
        &self,
        p: &Project,
        card: Option<&str>,
        retry: bool,
    ) -> std::result::Result<(), Fail> {
        let cfg = Config::load(&p.path).map_err(|e| bad(format!("{e:#}")))?;
        if cfg.deploy.command.is_none() {
            return Err(conflict(
                "no deploy command is configured ([deploy] command)",
            ));
        }
        let app = self
            .this
            .get()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| Fail(500, "server not ready".into()))?;
        {
            let mut running = self.deploying.lock().unwrap();
            if running.contains(&p.id) {
                return Err(conflict("already deploying"));
            }
            let mut state = deploy::load_state(&p.path);
            if state.held {
                if !retry {
                    return Err(conflict("deploys are held after a failure"));
                }
                state.held = false;
                deploy::save_state(&p.path, &state)?;
            }
            running.insert(p.id.clone());
        }
        let p = p.clone();
        let card = card.map(str::to_string);
        std::thread::spawn(move || {
            let timeout = Duration::from_secs(cfg.deploy.timeout_minutes * 60);
            let env = match cfg.deploy.environment.as_deref() {
                Some(name) => app.reg.stage_secrets(&p.path, name),
                None => Ok(Default::default()),
            };
            let last = deploy::execute(
                &p.path,
                &cfg.deploy,
                timeout,
                Duration::from_secs(3),
                card.as_deref(),
                env,
            );
            let mut state = deploy::load_state(&p.path);
            state.held = !last.ok;
            state.last = Some(last.clone());
            let _ = deploy::save_state(&p.path, &state);
            let line = if last.ok {
                format!("Deployed {}", last.sha.as_deref().unwrap_or("HEAD"))
            } else {
                let rolled = if last.rolled_back {
                    " (rolled back)"
                } else {
                    ""
                };
                format!(
                    "Deploy failed: {}{rolled}",
                    last.reason.as_deref().unwrap_or("unknown")
                )
            };
            if let Some(id) = &card {
                let _g = app.lock.lock().unwrap();
                let _ =
                    Board::open(&p.path).post(id, &ChatEntry::new("harn", "status", line.clone()));
            }
            if !last.ok {
                app.reg
                    .notify_push(&format!("{} deploy failed", p.name), &line);
            }
            if let (true, Some(url)) = (last.ok, cfg.deploy.health_url.as_deref()) {
                let (note, cost) = smoke_after_deploy(&p.path, &cfg, url, card.as_deref());
                let _ = app.reg.spend(&p.id, "run", cost);
                if let Some(id) = &card {
                    let _g = app.lock.lock().unwrap();
                    let _ = Board::open(&p.path).post(id, &ChatEntry::new("harn", "status", note));
                }
            }
            app.deploying.lock().unwrap().remove(&p.id);
        });
        Ok(())
    }

    /// The deploy state and the latest log, for the API and the overview.
    fn deploy_state(&self, p: &Project, with_log: bool) -> Value {
        let cfg = Config::load(&p.path).map(|c| c.deploy).unwrap_or_default();
        let state = deploy::load_state(&p.path);
        // A running deploy's log is scrubbed only when it ends; hide the
        // values from what the API shows meanwhile.
        let hidden: Vec<String> = cfg
            .environment
            .as_deref()
            .and_then(|e| self.reg.stage_secrets(&p.path, e).ok())
            .map(|m| m.into_values().collect())
            .unwrap_or_default();
        let log = match (&state.last, with_log) {
            (Some(l), true) => Some(secrets::redact(&deploy::read_log(&p.path, &l.log), &hidden)),
            _ => None,
        };
        json!({
            "configured": cfg.command.is_some(),
            "when": cfg.when,
            "running": self.deploying.lock().unwrap().contains(&p.id),
            "held": state.held,
            "last": state.last,
            "log": log,
        })
    }

    fn merge_task(&self, id: &str) -> Reply {
        self.try_land(id).map_err(|e| {
            if e.downcast_ref::<NotFoundErr>().is_some() {
                not_found()
            } else {
                conflict(format!("{e:#}"))
            }
        })
    }

    /// The merge itself, as a plain `anyhow::Result` so a caller (autopilot)
    /// can tell a [`land::LandError::Conflict`] apart from anything else and
    /// react differently; [`merge_task`] just reports it as a 409.
    fn try_land(&self, id: &str) -> Result<Value> {
        // Which project, without keeping the lock.
        let project_id = {
            let _g = self.lock.lock().unwrap();
            self.find(id)?.ok_or_else(not_found_err)?.0.id
        };
        let gate = self
            .landing
            .lock()
            .unwrap()
            .entry(project_id)
            .or_default()
            .clone();
        let landing = gate.lock().unwrap();

        // Snapshot under the global lock; the slow work runs without it.
        let (p, branch, cfg) = {
            let _g = self.lock.lock().unwrap();
            let (p, _, t) = self.find(id)?.ok_or_else(not_found_err)?;
            anyhow::ensure!(
                t.column == Column::Review,
                "only tasks in review can be merged"
            );
            let branch = t.branch.clone().ok_or_else(|| anyhow!("no branch"))?;
            let cfg = Config::load(&p.path)?;
            (p, branch, cfg)
        };
        let landed = land::land(&p.path, &branch, &cfg.checks)?;
        release_card(&p, &cfg, &branch);
        let head = landed.head.clone();
        let short = head[..head.len().min(10)].to_string();

        // Back under the lock, the card may have changed: re-read it.
        let g = self.lock.lock().unwrap();
        let board = Board::open(&p.path);
        let Some(mut t) = board.get(id)? else {
            // Deleted meanwhile: the merge stands, only the branch is left.
            let _ = git::git(&p.path, &["branch", "-D", &branch]);
            return Ok(json!({ "task": null, "head": head, "checkout": landed.checkout_note() }));
        };
        if t.column != Column::Review || t.branch.as_deref() != Some(branch.as_str()) {
            // Moved or sent back while landing: leave it where it is.
            board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    format!(
                        "{branch} was merged ({short}) while this card was being changed; \
                         it stays where it is."
                    ),
                ),
            )?;
            return Ok(json!({ "task": t, "head": head, "checkout": landed.checkout_note() }));
        }
        if let Some(wt) = t.worktree.take() {
            let _ = git::git(
                &p.path,
                &["worktree", "remove", "--force", &wt.to_string_lossy()],
            );
        }
        let _ = git::git(&p.path, &["branch", "-D", &branch]);
        t.hold = None;
        t.column = Column::Done;
        t.order = board.next_order(Column::Done)?;
        t.landed_sha = Some(head.clone());
        t.landed_at = Some(crate::runlog::now_ms() as u64);
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new("harn", "status", format!("Merged {branch} ({short}).")),
        )?;
        if let Some(note) = landed.checkout_note() {
            board.post(id, &ChatEntry::new("harn", "status", note))?;
        }
        close_epics(&board);
        notify_unblocked(&board, id, &t.title);
        drop(g);
        drop(landing);
        // Lessons for the project's memory, off every lock; whatever happens
        // there never touches the merge.
        if cfg.memory.enabled {
            let (root, cfg, number, runs) = (p.path.clone(), cfg.clone(), t.number, t.runs.clone());
            std::thread::spawn(move || {
                if let Err(e) = crate::memory::distill(&root, &cfg, number, &runs) {
                    errlog::error_of("memory", &e);
                }
            });
        }
        // Deploy after the push when there is one; without a push, right here.
        let mut deploy_now =
            cfg.deploy.when == config::DeployWhen::Auto && cfg.deploy.command.is_some();
        match cfg.autopilot.push {
            config::Push::Auto => {
                if self.start_push(&p, Some(id)).is_ok() {
                    deploy_now = false;
                }
            }
            config::Push::Manual => deploy_now = false,
            config::Push::Off => {}
        }
        if deploy_now {
            let _ = self.start_deploy(&p, Some(id), false);
        }
        self.report_to_tracker(
            &p,
            &t,
            &crate::tracker::landing_comment(&t, &head, None),
            true,
        );
        Ok(json!({ "task": t, "head": head, "checkout": landed.checkout_note() }))
    }

    /// Tells the tracker about a card that came from it: a comment, and the
    /// done state when asked and configured. Runs without any lock held; a
    /// failure only leaves a `status` entry on the card.
    fn report_to_tracker(&self, p: &Project, task: &Task, text: &str, mark_done: bool) {
        use crate::tracker::Client;
        if task.source.kind != "linear" {
            return;
        }
        let Some(ext) = task.source.external_id.clone() else {
            return;
        };
        let Some(t) = Config::load(&p.path).ok().and_then(|c| c.tracker) else {
            return;
        };
        let result = (|| -> Result<()> {
            let client = crate::tracker::Linear::from_home(self.reg.home())
                .ok_or_else(|| anyhow!("no Linear API key stored"))?;
            client.comment(&ext, text)?;
            if mark_done && t.done {
                client.set_done(&t, &ext)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _g = self.lock.lock().unwrap();
            let _ = Board::open(&p.path).post(
                &task.id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    format!("Could not report to the tracker: {e:#}"),
                ),
            );
        }
    }

    /// Pushes the card's branch and opens a pull request for it, instead of
    /// merging locally.
    fn open_pr(&self, id: &str) -> Reply {
        // Push and `gh` are network calls: run them without the lock.
        let (p, branch, title, body) = {
            let _g = self.lock.lock().unwrap();
            let (p, _board, t) = self.task(id)?;
            if t.column != Column::Review {
                return Err(conflict("only tasks in review can get a pull request"));
            }
            if t.pr_url.is_some() {
                return Err(conflict("this task already has a pull request"));
            }
            let branch = t.branch.clone().ok_or_else(|| conflict("no branch"))?;
            (p, branch, t.title.clone(), t.body.clone())
        };
        git::push(&p.path, &branch).map_err(|e| conflict(format!("{e:#}")))?;
        let url = gh::create_pr(&p.path, &branch, &title, &body)
            .map_err(|e| conflict(format!("{e:#}")))?;
        let _g = self.lock.lock().unwrap();
        let (_p, board, mut t) = self.task(id)?;
        if t.column != Column::Review || t.pr_url.is_some() {
            return Err(conflict(
                "the task changed while its pull request was opened",
            ));
        }
        t.hold = None;
        t.pr_url = Some(url.clone());
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new("harn", "status", format!("Opened a pull request: {url}")),
        )?;
        drop(_g);
        let text = format!("harn opened a pull request for this.\nPull request: {url}");
        self.report_to_tracker(&_p, &t, &text, false);
        Ok(json!({ "task": t, "url": url }))
    }

    /// Autopilot's attempt to land an approved card: merges it, and on
    /// failure classifies why. A real conflict is handed back to the agent
    /// as feedback, rebase-and-requeue, same as a person's change request.
    /// Anything else is treated as transient and retried with backoff, both
    /// capped at [`MAX_LAND_ATTEMPTS`] before it is left for a person.
    fn land_or_requeue(&self, p: &Project, id: &str) {
        let board = Board::open(&p.path);
        match self.try_land(id) {
            Ok(_) => {
                let _ = board.post(
                    id,
                    &ChatEntry::new(
                        "harn",
                        "status",
                        "Autopilot merged it: checks passed and the reviewer approved.",
                    ),
                );
            }
            Err(e) => match e.downcast_ref::<land::LandError>() {
                Some(land::LandError::Conflict { base, files }) => {
                    self.requeue_conflict(&board, id, base, files)
                }
                None => self.retry_or_park(&board, id, &format!("{e:#}")),
            },
        }
    }

    fn requeue_conflict(&self, board: &Board, id: &str, base: &str, files: &[String]) {
        let _g = self.lock.lock().unwrap();
        let Ok(Some(mut t)) = board.get(id) else {
            return;
        };
        t.land_attempts += 1;
        if t.land_attempts > MAX_LAND_ATTEMPTS {
            let attempts = t.land_attempts - 1;
            let _ = board.save(&mut t);
            let _ = board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "error",
                    format!(
                        "Still conflicts with {base} in {}; after {attempts} automatic \
                         rebases, this needs a person.",
                        files.join(", "),
                    ),
                ),
            );
            return;
        }
        t.feedback = Some(format!(
            "Landing this on {base} conflicts in {}. Rebase onto {base}, resolve the \
             conflicts, and make sure the checks still pass.",
            files.join(", ")
        ));
        t.column = Column::Ready;
        if let Ok(order) = board.front_order(t.priority, &t.id) {
            t.order = order;
        }
        let attempts = t.land_attempts;
        if board.save(&mut t).is_ok() {
            let _ = board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    format!(
                        "Conflicts with {base} in {}; sent back to rebase (attempt {attempts}/{MAX_LAND_ATTEMPTS}).",
                        files.join(", ")
                    ),
                ),
            );
        }
    }

    fn retry_or_park(&self, board: &Board, id: &str, msg: &str) {
        let _g = self.lock.lock().unwrap();
        let Ok(Some(mut t)) = board.get(id) else {
            return;
        };
        t.land_attempts += 1;
        if t.land_attempts > MAX_LAND_ATTEMPTS {
            t.land_retry_at = None;
            let attempts = t.land_attempts - 1;
            let _ = board.save(&mut t);
            let _ = board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "error",
                    format!(
                        "Autopilot could not merge it after {attempts} attempt{}, so it \
                         waits in Review: {msg}",
                        if attempts == 1 { "" } else { "s" }
                    ),
                ),
            );
            return;
        }
        let until = crate::runlog::now_ms() as u64 + land_backoff_ms(t.land_attempts);
        t.land_retry_at = Some(until);
        let attempts = t.land_attempts;
        if board.save(&mut t).is_ok() {
            let _ = board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "error",
                    format!(
                        "Could not merge it ({msg}); autopilot retries \
                         (attempt {attempts}/{MAX_LAND_ATTEMPTS})."
                    ),
                )
                .with_meta(json!({ "resumeAt": until })),
            );
        }
    }

    /// Review cards whose backoff has elapsed: tries landing them again.
    fn check_land_retries(self: &Arc<Self>) -> Result<()> {
        let now = crate::runlog::now_ms() as u64;
        for p in self.reg.list()? {
            let Ok(cfg) = Config::load(&p.path) else {
                continue;
            };
            if cfg.autopilot.land != config::Land::Merge {
                continue;
            }
            for t in Board::open(&p.path).list()? {
                if t.column == Column::Review
                    && t.hold.is_none()
                    && t.land_retry_at.is_some_and(|at| at <= now)
                {
                    let _ = self.update(&p, &t.id, |t| t.land_retry_at = None);
                    let app = Arc::clone(self);
                    let (p2, id) = (p.clone(), t.id.clone());
                    std::thread::spawn(move || app.land_or_requeue(&p2, &id));
                }
            }
        }
        Ok(())
    }

    /// Posts the questions on the card and sends one push.
    fn announce_questions(
        &self,
        p: &Project,
        board: &Board,
        id: &str,
        title: &str,
        qs: &[assistant::Question],
    ) {
        let list: Vec<String> = qs
            .iter()
            .enumerate()
            .map(|(i, q)| format!("{}. {}", i + 1, q.text))
            .collect();
        let _ = board.post(
            id,
            &ChatEntry::new("harn", "questions", list.join("\n"))
                .with_meta(json!({ "questions": qs })),
        );
        if self.reg.settings().is_ok_and(|s| s.notifications_enabled) {
            let first = qs.first().map(|q| q.text.as_str()).unwrap_or_default();
            self.reg.notify_push(
                &format!("{} needs you", p.name),
                &format!("{title}: {first}"),
            );
        }
    }

    /// Applies `answers` to a waiting card (the lock held, the card saved).
    /// `auto` is the minutes after which harn took suggested answers itself.
    /// True when the card is a planner card that must be planned again.
    fn apply_answers(
        &self,
        board: &Board,
        t: &mut Task,
        qs: &[assistant::Question],
        answers: &[(String, String)],
        auto: Option<u64>,
    ) -> Result<bool> {
        let qa = answers_text(qs, answers);
        t.questions = None;
        t.questions_at = None;
        let entry = match auto {
            None => {
                ChatEntry::new("you", "message", qa.clone()).with_meta(json!({ "answers": true }))
            }
            Some(m) => ChatEntry::new(
                "harn",
                "status",
                format!("No answer after {m} minutes, so harn took the suggested answers:\n\n{qa}"),
            ),
        };
        board.post(&t.id, &entry)?;
        if t.column == Column::Backlog {
            let body = std::mem::take(&mut t.body);
            t.body = join_notes(
                Some(body),
                &format!("The person answered your questions:\n\n{qa}"),
            );
            t.planning = true;
            t.error = None;
            board.save(t)?;
            return Ok(true);
        }
        let mut notes = format!("You asked questions and the person answered:\n\n{qa}");
        if let Some(p) = t.pending.take() {
            notes = join_notes(Some(notes), &p);
        }
        resend(board, t, notes);
        board.save(t)?;
        Ok(false)
    }

    /// Waiting cards whose project answers on its own after
    /// `answer_after_minutes` take their suggested answers.
    fn check_answers(self: &Arc<Self>) {
        let now = crate::runlog::now_ms() as u64;
        for p in self.reg.list().unwrap_or_default() {
            let Some(minutes) = Config::load(&p.path)
                .ok()
                .and_then(|c| c.autopilot.answer_after_minutes)
            else {
                continue;
            };
            let board = Board::open(&p.path);
            for t in board.list().unwrap_or_default() {
                let (Some(qs), Some(at)) = (&t.questions, t.questions_at) else {
                    continue;
                };
                let Some(answers) = due_answers(qs, at, now, Some(minutes)) else {
                    continue;
                };
                let replan = {
                    let _g = self.lock.lock().unwrap();
                    let Ok(Some(mut cur)) = board.get(&t.id) else {
                        continue;
                    };
                    if cur.questions.is_none() {
                        continue;
                    }
                    match self.apply_answers(&board, &mut cur, qs, &answers, Some(minutes)) {
                        Ok(true) => Some(cur),
                        _ => None,
                    }
                };
                if let Some(cur) = replan {
                    let (app, p2) = (Arc::clone(self), p.clone());
                    std::thread::spawn(move || app.plan_task(&p2, &cur));
                }
            }
        }
    }

    /// `POST /api/tasks/{id}/answer`: the person answers a waiting card.
    fn answer_task(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct Answer {
            id: String,
            text: String,
        }
        #[derive(Deserialize)]
        struct AnswerBody {
            answers: Vec<Answer>,
        }
        let given: Vec<(String, String)> = parse::<AnswerBody>(body)?
            .answers
            .into_iter()
            .map(|a| (a.id, a.text))
            .collect();
        let (p, t, replan) = {
            let _g = self.lock.lock().unwrap();
            let (p, board, mut t) = self.task(id)?;
            let Some(qs) = t.questions.clone() else {
                return Err(conflict("this card is not waiting for answers"));
            };
            let answers = check_answers(&qs, &given).map_err(bad)?;
            let replan = self.apply_answers(&board, &mut t, &qs, &answers, None)?;
            (p, t, replan)
        };
        if replan {
            let app = self
                .this
                .get()
                .and_then(|w| w.upgrade())
                .ok_or_else(|| Fail(500, "server not ready".into()))?;
            let t2 = t.clone();
            std::thread::spawn(move || app.plan_task(&p, &t2));
        }
        Ok(json!(t))
    }

    fn start_plan(&self, id: &str) -> Reply {
        let (p, t) = {
            let _g = self.lock.lock().unwrap();
            let (p, board, mut t) = self.task(id)?;
            if t.column != Column::Backlog || t.planning {
                return Err(conflict("only backlog cards that are not being planned"));
            }
            if t.questions.is_some() {
                return Err(conflict("this card is waiting for your answers"));
            }
            if t.is_epic() {
                return Err(conflict("an epic is not planned; plan its cards"));
            }
            t.planning = true;
            t.error = None;
            board.save(&mut t)?;
            (p, t)
        };
        let app = self
            .this
            .get()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| Fail(500, "server not ready".into()))?;
        std::thread::spawn(move || app.plan_task(&p, &t));
        Ok(json!({ "ok": true }))
    }

    /// A message from the person goes to whoever holds the card: the planner
    /// in Backlog, the implementer (on the same branch) in Review and Failed.
    fn chat_message(&self, id: &str, body: &str) -> Reply {
        let text = parse::<TextBody>(body)?.text.trim().to_string();
        if text.is_empty() {
            return Err(bad("empty message"));
        }
        let column = self.task(id)?.2.column;
        match column {
            Column::Review => {
                self.request_changes(id, body)?;
            }
            Column::Backlog => {
                let (_, board, t) = self.task(id)?;
                board.post(id, &ChatEntry::new("you", "message", &text))?;
                if !t.planning && !t.is_epic() {
                    self.start_plan(id)?;
                }
            }
            Column::Failed => {
                let _g = self.lock.lock().unwrap();
                let (_, board, mut t) = self.task(id)?;
                board.post(id, &ChatEntry::new("you", "message", &text))?;
                t.feedback = Some(text.clone());
                t.column = Column::Ready;
                t.order = board.front_order(t.priority, &t.id)?;
                board.save(&mut t)?;
            }
            Column::Ready => {
                let _g = self.lock.lock().unwrap();
                let (_, board, mut t) = self.task(id)?;
                board.post(id, &ChatEntry::new("you", "message", &text))?;
                t.body = if t.body.is_empty() {
                    text.clone()
                } else {
                    format!("{}\n\n{text}", t.body)
                };
                board.save(&mut t)?;
                board.post(
                    id,
                    &ChatEntry::new("harn", "status", "Added to the task details for the run."),
                )?;
            }
            Column::Running => {
                let _g = self.lock.lock().unwrap();
                let (_, board, mut t) = self.task(id)?;
                board.post(id, &ChatEntry::new("you", "message", &text))?;
                let steer = self
                    .steers
                    .lock()
                    .unwrap()
                    .get(id)
                    .filter(|s| s.steerable() && s.session().is_some())
                    .cloned();
                if let Some(s) = steer {
                    s.send(&text);
                    board.post(
                        id,
                        &ChatEntry::new(
                            "harn",
                            "status",
                            "Queued; it goes to the agent at its next turn.",
                        ),
                    )?;
                } else {
                    t.pending = Some(join_notes(t.pending.take(), &text));
                    board.save(&mut t)?;
                    board.post(
                        id,
                        &ChatEntry::new(
                            "harn",
                            "status",
                            "Saved; it goes to the agent when this run reaches Review.",
                        ),
                    )?;
                }
            }
            Column::Done => return Err(conflict("this card is done; open a new one")),
        }
        let (_, board, t) = self.task(id)?;
        Ok(json!({ "task": t, "chat": board.chat(id)? }))
    }

    fn request_changes(&self, id: &str, body: &str) -> Reply {
        let text = parse::<TextBody>(body)?.text;
        if text.trim().is_empty() {
            return Err(bad("say what should change"));
        }
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        if t.column != Column::Review {
            return Err(conflict("only tasks in review"));
        }
        send_back(
            &board,
            &mut t,
            text.trim(),
            ChatEntry::new("you", "message", text.trim()),
        )?;
        Ok(json!(t))
    }

    /// The tool calls the permissions refused in the card's latest agent run,
    /// once each, with the rule that would let each through.
    fn denials(&self, id: &str) -> Reply {
        let (p, _, t) = self.task(id)?;
        let cfg = Config::load(&p.path)?;
        let allowed = match &t.agent {
            Some(a) => cfg
                .for_agent(a)
                .map(|c| c.agent.allowed_tools)
                .unwrap_or_else(|_| cfg.agent.allowed_tools.clone()),
            None => cfg.agent.allowed_tools.clone(),
        };
        let events: Vec<Value> = t
            .runs
            .iter()
            .rev()
            .filter_map(|log| runs::detail(&p.path, log).ok().flatten())
            .map(|d| d["events"].as_array().cloned().unwrap_or_default())
            .find(|a| a.iter().any(|e| e["event"] == "attempt"))
            .unwrap_or_default();
        let attempts: Vec<Value> = events
            .iter()
            .filter(|e| e["event"] == "attempt")
            .cloned()
            .collect();
        // What the approver decided on each shell command of the run.
        let decisions: Vec<&Value> = events.iter().filter(|e| e["event"] == "approver").collect();
        let decision_for = |command: &str| {
            decisions
                .iter()
                .rev()
                .find(|d| d["command"].as_str() == Some(command))
                .map(|d| {
                    json!({
                        "verdict": d["verdict"], "scores": d["scores"],
                        "reason": d["reason"],
                    })
                })
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for e in &attempts {
            for d in e["agent"]["permission_denials"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let tool = d["tool_name"].as_str().unwrap_or("");
                let input = &d["tool_input"];
                let what = crate::feed::tool_detail(&json!({ "name": tool, "input": input }));
                if !seen.insert(what.clone()) {
                    continue;
                }
                let rule = config::suggest_rule(tool, input);
                let has = rule.as_ref().is_some_and(|r| allowed.contains(r));
                let jev = input["command"].as_str().and_then(decision_for);
                out.push(json!({
                    "tool": tool, "what": what, "rule": rule, "allowed": has,
                    "reason": d["reason"], "approver": jev,
                }));
            }
        }
        // A call the approver refused is listed even when the agent's own
        // report of refusals does not have it.
        for d in decisions.iter().filter(|d| d["verdict"] != "approved") {
            let Some(command) = d["command"].as_str() else {
                continue;
            };
            let input = json!({ "command": command });
            let what = crate::feed::tool_detail(&json!({ "name": "Bash", "input": input }));
            if !seen.insert(what.clone()) {
                continue;
            }
            let rule = config::suggest_rule("Bash", &input);
            let has = rule.as_ref().is_some_and(|r| allowed.contains(r));
            out.push(json!({
                "tool": "Bash", "what": what, "rule": rule, "allowed": has,
                "reason": null, "approver": decision_for(command),
            }));
        }
        let approved: Vec<Value> = decisions
            .iter()
            .filter(|d| d["verdict"] == "approved")
            .map(|d| json!({ "command": d["command"], "scores": d["scores"] }))
            .collect();
        // A missing program explains the failure better than the refusals,
        // which are usually the agent looking for it.
        let missing = attempts.iter().rev().find_map(|e| {
            let checks: Vec<crate::checks::CheckResult> =
                serde_json::from_value(e["checks"].clone()).ok()?;
            crate::checks::missing_program(&checks)
        });
        let missing = missing.map(|(name, command)| json!({ "name": name, "command": command }));
        // `auto` asked for, but the CLI started in another mode (a model
        // without the classifier): the rules decided instead.
        let wanted = match &t.agent {
            Some(a) => cfg.for_agent(a).map(|c| c.agent.permission_mode).ok(),
            None => Some(cfg.agent.permission_mode.clone()),
        };
        let started = attempts
            .iter()
            .rev()
            .find_map(|e| e["agent"]["permission_mode"].as_str().map(String::from));
        let fallback = match (&wanted, &started) {
            (Some(w), Some(s)) if w != s => Some(json!({ "wanted": w, "started": s })),
            _ => None,
        };
        // Hosts the card's container was denied, once each with its count.
        let mut egress: Vec<(String, u64)> = Vec::new();
        if cfg.env.is_some() {
            for e in events
                .iter()
                .filter(|e| e["event"] == "egress" && e["allowed"] == false)
            {
                let Some(host) = e["host"].as_str() else {
                    continue;
                };
                let n = e["count"].as_u64().unwrap_or(1);
                match egress.iter_mut().find(|(h, _)| h == host) {
                    Some((_, c)) => *c += n,
                    None => egress.push((host.to_string(), n)),
                }
            }
        }
        let egress: Vec<Value> = egress
            .into_iter()
            .map(|(host, count)| json!({ "host": host, "count": count }))
            .collect();
        Ok(json!({
            "agent": t.agent, "denials": out, "missing": missing, "fallback": fallback,
            "approved": approved, "egress": egress,
        }))
    }

    /// Adds a rule for the card's agent to `.harn/allow.toml`, the local
    /// list added to harn.toml's `allowed_tools`.
    fn allow(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            rule: String,
        }
        let rule = parse::<B>(body)?.rule.trim().to_string();
        if rule.is_empty() {
            return Err(bad("which rule?"));
        }
        let (p, _, t) = self.task(id)?;
        config::allow_local(&p.path, t.agent.as_deref(), &rule)
            .map_err(|e| bad(format!("{e:#}")))?;
        let resumed = self.resume_if_blocked(id, "denials", &rule)?;
        Ok(json!({
            "rule": rule, "agent": resumed["agent"], "file": config::LOCAL_ALLOW, "task": resumed,
        }))
    }

    /// Adds a host the card's container was denied to `[env] allow_hosts` in
    /// `.harn/allow.toml`, and resumes the card when its last run was blocked.
    fn allow_host(&self, id: &str, body: &str) -> Reply {
        #[derive(Deserialize)]
        struct B {
            host: String,
        }
        let host = parse::<B>(body)?.host.trim().to_ascii_lowercase();
        if host.is_empty() {
            return Err(bad("which host?"));
        }
        let (p, _, _) = self.task(id)?;
        config::allow_host_local(&p.path, &host).map_err(|e| bad(format!("{e:#}")))?;
        let task = self.resume_if_blocked(id, "egress", &host)?;
        Ok(json!({ "host": host, "file": config::LOCAL_ALLOW, "task": task }))
    }

    /// After `rule` (a tool rule or a host) was allowed: a Review or Failed card whose last run has
    /// entries under `list` (of [`Self::denials`]) goes back to Ready to
    /// continue; a running card is told it applies to the next run.
    fn resume_if_blocked(&self, id: &str, list: &str, rule: &str) -> Reply {
        let (_, _, t) = self.task(id)?;
        let blocked = matches!(t.column, Column::Review | Column::Failed)
            && self
                .denials(id)
                .map(|d| d[list].as_array().is_some_and(|a| !a.is_empty()))
                .unwrap_or(false);
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        if blocked && matches!(t.column, Column::Review | Column::Failed) {
            let note = format!("{rule} is now allowed; continue where you stopped.");
            t.feedback = Some(note.clone());
            board.post(id, &ChatEntry::new("harn", "status", &note))?;
            t.column = Column::Ready;
            t.order = board.front_order(t.priority, &t.id)?;
            board.save(&mut t)?;
        } else if t.column == Column::Running {
            board.post(
                id,
                &ChatEntry::new(
                    "harn",
                    "status",
                    format!("{rule} is now allowed; it applies to the next run."),
                ),
            )?;
        }
        Ok(json!(t))
    }

    /// Ends a running card's agent and checks; `run_task` then moves it to
    /// Failed with its work kept.
    fn stop_task(&self, id: &str) -> Reply {
        let (_, _, t) = self.task(id)?;
        let cancel = self.cancels.lock().unwrap().get(id).cloned();
        match cancel {
            Some(c) if t.column == Column::Running => {
                c.cancel();
                Ok(json!(t))
            }
            _ => Err(conflict("this card is not running")),
        }
    }

    /// Like stop, but the card goes back to Ready, paused, with its session,
    /// branch and worktree kept.
    fn pause_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        let cancel = self.cancels.lock().unwrap().get(id).cloned();
        match cancel {
            Some(c) if t.column == Column::Running && !t.paused => {
                if let Some(s) = self
                    .steers
                    .lock()
                    .unwrap()
                    .get(id)
                    .and_then(|s| s.session())
                {
                    t.session = Some(s);
                }
                t.paused = true;
                board.save(&mut t)?;
                c.cancel();
                Ok(json!(t))
            }
            _ => Err(conflict("this card is not running")),
        }
    }

    /// Queues a paused card first in its priority; the next run resumes its
    /// session.
    fn resume_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        if !t.paused || t.column != Column::Ready {
            return Err(conflict("this card is not paused"));
        }
        t.paused = false;
        if let Some(notes) = t.pending.take() {
            t.feedback = Some(join_notes(t.feedback.take(), &notes));
        }
        t.order = board.front_order(t.priority, &t.id)?;
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new("harn", "status", "Resumed. First in line for its priority."),
        )?;
        Ok(json!(t))
    }

    /// Opens the card's worktree in an editor or a terminal on this machine.
    fn open_task(&self, id: &str, body: &str, auth: &Auth) -> Reply {
        #[derive(Deserialize)]
        struct B {
            target: crate::takeover::Target,
        }
        if !crate::takeover::is_local(auth.peer, &auth.headers) {
            return Err(Fail(
                403,
                "only a request from this machine can open it".into(),
            ));
        }
        let target = parse::<B>(body)?.target;
        let (p, _, t) = self.task(id)?;
        if t.column == Column::Running {
            return Err(conflict("stop or pause the card first"));
        }
        let path = match &t.worktree {
            Some(w) if w.exists() => w.clone(),
            _ => return Err(conflict("this card has no worktree")),
        };
        let cfg = Config::load(&p.path).unwrap_or_default();
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let spec = crate::takeover::spec(
            target,
            &path,
            cfg.editor.as_deref(),
            cfg.terminal.as_deref(),
            env("VISUAL").as_deref(),
            env("EDITOR").as_deref(),
            std::env::consts::OS,
        )
        .map_err(|e| conflict(format!("{e:#}")))?;
        crate::takeover::launch(&spec).map_err(|e| conflict(format!("{e:#}")))?;
        Ok(json!({ "ok": true }))
    }

    /// Takes the person's edits into the card's branch and queues the card
    /// first in its priority, so the next run builds on them.
    fn handback_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (_, board, mut t) = self.task(id)?;
        let stopped = matches!(t.column, Column::Review | Column::Failed)
            || (t.column == Column::Ready && t.paused);
        if !stopped {
            return Err(conflict(
                "only a stopped, failed, review or paused card can be handed back",
            ));
        }
        let path = match &t.worktree {
            Some(w) if w.exists() => w.clone(),
            _ => return Err(conflict("this card has no worktree")),
        };
        let committed = if git::has_changes(&path)? {
            git::commit_all(&path, "harn: changes by hand")?;
            true
        } else {
            false
        };
        t.paused = false;
        t.by_hand = true;
        t.error = None;
        if let Some(notes) = t.pending.take() {
            t.feedback = Some(join_notes(t.feedback.take(), &notes));
        }
        t.column = Column::Ready;
        t.order = board.front_order(t.priority, &t.id)?;
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new(
                "harn",
                "status",
                if committed {
                    "Took your changes by hand (committed as \"harn: changes by hand\"). \
                     Back in Ready, first in line; the agent continues from them."
                } else {
                    "Handed back with no uncommitted changes. Back in Ready, first in line."
                },
            ),
        )?;
        Ok(json!(t))
    }

    fn discard_task(&self, id: &str) -> Reply {
        let _g = self.lock.lock().unwrap();
        let (p, board, mut t) = self.task(id)?;
        if !matches!(t.column, Column::Review | Column::Failed) {
            return Err(conflict("only tasks in review or failed can be discarded"));
        }
        if let Some(b) = &t.branch {
            release_card_of(&p, b);
        }
        clear_branch(&p, &mut t)?;
        t.column = Column::Backlog;
        t.order = board.next_order(Column::Backlog)?;
        board.save(&mut t)?;
        board.post(
            id,
            &ChatEntry::new(
                "harn",
                "status",
                "Discarded the branch. Back in the backlog.",
            ),
        )?;
        Ok(json!(t))
    }
}

/// Posts what a run said to the card's conversation: each reviewer round and
/// the implementer's final message.
fn post_run(board: &Board, id: &str, author: &str, log_path: &Path, log: Option<&str>) {
    let Ok(events) = runs::read_jsonl(log_path) else {
        return;
    };
    let mut last_summary: Option<(String, u64)> = None;
    for e in &events {
        match e["event"].as_str() {
            Some("attempt") => {
                if let Some(text) = e["agent"]["result"]
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                {
                    last_summary = Some((text.trim().to_string(), e["n"].as_u64().unwrap_or(0)));
                }
            }
            Some("review") => {
                if let Some((text, n)) = last_summary.take() {
                    let _ = board.post(
                        id,
                        &ChatEntry::new(author, "summary", text)
                            .with_meta(json!({ "run": log, "attempt": n })),
                    );
                }
                let verdict = e["verdict"].as_str().unwrap_or("unknown");
                let comments: Vec<String> = e["comments"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|c| c.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let text = match verdict {
                    "approve" => "Approved.".to_string(),
                    "changes" => comments
                        .iter()
                        .map(|c| format!("- {c}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => "No verdict.".to_string(),
                };
                let _ = board.post(
                    id,
                    &ChatEntry::new(e["role"].as_str().unwrap_or("reviewer"), "review", text)
                        .with_meta(json!({ "run": log, "verdict": verdict, "comments": comments, "round": e["round"] })),
                );
            }
            _ => {}
        }
    }
    if let Some((text, n)) = last_summary {
        let _ = board.post(
            id,
            &ChatEntry::new(author, "summary", text).with_meta(json!({ "run": log, "attempt": n })),
        );
    }
}

/// Removes the card's container and compose project when the project uses
/// `[env]`. A failure is logged, never raised.
fn release_card(p: &Project, cfg: &Config, branch: &str) {
    if cfg.env.is_some() {
        container::remove_card(&container::project_key(&p.path), branch);
    }
}

fn release_card_of(p: &Project, branch: &str) {
    match Config::load(&p.path) {
        Ok(cfg) => release_card(p, &cfg, branch),
        Err(e) => errlog::error("container", "cleanup failed", &format!("{branch}: {e:#}")),
    }
}

/// Removes containers labelled as a card's whose card no longer exists or
/// is Done.
fn remove_orphan_containers(projects: &[Project]) {
    if !projects
        .iter()
        .any(|p| Config::load(&p.path).is_ok_and(|c| c.env.is_some()))
    {
        return;
    }
    let mut live: HashSet<String> = HashSet::new();
    for p in projects {
        let Ok(tasks) = Board::open(&p.path).list() else {
            return;
        };
        for t in tasks {
            if t.column != Column::Done {
                if let Some(b) = &t.branch {
                    live.insert(container::name_for(b));
                }
            }
        }
    }
    for (name, compose) in container::labelled() {
        if !live.contains(&name) {
            container::remove_labelled(&name, &compose);
        }
    }
}

/// Removes the task's worktree and branch, if any, keeping its run history.
fn clear_branch(p: &Project, t: &mut Task) -> Result<()> {
    if let Some(wt) = t.worktree.take() {
        if wt.exists() {
            git::git(
                &p.path,
                &["worktree", "remove", "--force", &wt.to_string_lossy()],
            )?;
        }
    }
    if let Some(b) = t.branch.take() {
        let _ = git::git(&p.path, &["branch", "-D", &b]);
    }
    t.base = None;
    t.error = None;
    t.session = None;
    t.paused = false;
    Ok(())
}

/// Sends a Review card back to its agent: `feedback` is the change request,
/// `entry` goes in the chat, and the card goes to the front of Ready.
fn send_back(board: &Board, t: &mut Task, feedback: &str, entry: ChatEntry) -> Result<()> {
    t.feedback = Some(feedback.into());
    board.post(&t.id, &entry)?;
    t.column = Column::Ready;
    t.order = board.front_order(t.priority, &t.id)?;
    board.save(t)?;
    Ok(())
}

/// Handled comment ids kept on a card: the newest ones.
const MAX_HANDLED_COMMENTS: usize = 200;

/// What polling a PR found: new `@harn` requests, or a failing check as
/// `(name, compressed log)`.
struct PrFindings {
    requests: Vec<(String, String)>,
    ci: Option<(String, String)>,
}

/// Lands a card whose pull request GitHub has merged: clears the branch and
/// worktree, moves it to Done, and tells the conversation.
fn complete_via_pr(p: &Project, board: &Board, t: &mut Task) -> Result<()> {
    let url = t.pr_url.clone().unwrap_or_default();
    if let Some(b) = &t.branch {
        release_card_of(p, b);
    }
    clear_branch(p, t)?;
    t.column = Column::Done;
    t.order = board.next_order(Column::Done)?;
    board.save(t)?;
    board.post(
        &t.id,
        &ChatEntry::new("harn", "status", format!("Merged on GitHub: {url}")),
    )?;
    Ok(())
}

#[derive(Deserialize)]
struct TextBody {
    text: String,
    /// Chat messages only: overrides `[chat] ask` for this message.
    #[serde(default)]
    ask: Option<String>,
}

/// The per-message `ask` override, or a 400 naming the allowed values.
fn parse_ask(v: Option<&str>) -> std::result::Result<Option<AskMode>, Fail> {
    match v {
        None => Ok(None),
        Some("auto") => Ok(Some(AskMode::Auto)),
        Some("always") => Ok(Some(AskMode::Always)),
        Some("never") => Ok(Some(AskMode::Never)),
        Some(o) => Err(bad(format!(
            "ask must be \"auto\", \"always\" or \"never\", not \"{o}\""
        ))),
    }
}

/// The message's override when given, else the project's setting.
fn effective_ask(over: Option<AskMode>, cfg: &Config) -> AskMode {
    over.unwrap_or(cfg.chat.ask)
}

const BRIEF_CARD_TITLE: &str = "Update the project brief";

/// The spec of the card that writes the confirmed brief to `path`.
fn brief_card_body(path: &str, content: &str) -> String {
    format!(
        "## Goal\nSave the confirmed project scope as the brief at `{path}`, so later chats, plans and cards read it.\n\n\
         ## Context\nThe person confirmed this scope in the project chat. The brief below is complete and replaces the current file.\n\n\
         ## Acceptance criteria\n- [ ] `{path}` contains exactly the text between the markers below, verbatim; create the folders as needed.\n- [ ] No other file changes.\n\n\
         ## Out of scope\nRewording, reformatting or extending the brief; any other file.\n\n\
         <!-- brief:start -->\n{}\n<!-- brief:end -->",
        content.trim()
    )
}

fn col_label(c: Column) -> &'static str {
    match c {
        Column::Backlog => "Backlog",
        Column::Ready => "Ready",
        Column::Running => "Running",
        Column::Review => "Review",
        Column::Failed => "Failed",
        Column::Done => "Done",
    }
}

/// A project's memory entries as the API shows them.
fn memory_json(root: &Path) -> Value {
    let entries: Vec<Value> = memory::load(root)
        .into_iter()
        .map(|e| {
            json!({
                "id": e.id, "text": e.text, "kind": e.kind.as_str(), "card": e.card,
                "pinned": e.pinned, "hits": e.hits, "created": e.created_ms,
            })
        })
        .collect();
    json!({ "entries": entries })
}

fn parse<T: for<'de> Deserialize<'de>>(body: &str) -> std::result::Result<T, Fail> {
    serde_json::from_str(body).map_err(|e| bad(format!("invalid JSON body: {e}")))
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// What follows registering a project: keep `.harn/` out of git, number old
/// cards, and build the repository map agents get so the first card doesn't
/// wait for it.
fn finish_add(p: &Project, wrote_toml: bool) -> Reply {
    crate::git::exclude_harn_dir(&p.path)?;
    Board::open(&p.path).backfill()?;
    let (_, stats) = crate::index::update(&p.path)?;
    let mut v = json!(p);
    v["wroteToml"] = json!(wrote_toml);
    v["indexed"] = json!({ "files": stats.files, "symbols": stats.symbols });
    Ok(v)
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| percent_decode(v))
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("json") => "application/json",
        Some("woff2") => "font/woff2",
        Some("webmanifest") => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

/// Splits a `Host` or `Origin` host[:port] value into its host and port.
/// Handles IPv6 literals in brackets (`[::1]:7778`).
fn split_host_port(s: &str) -> (&str, Option<u16>) {
    if let Some(rest) = s.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((host, rest)) => (host, rest.strip_prefix(':').and_then(|p| p.parse().ok())),
            None => (s, None),
        };
    }
    match s.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, port.parse().ok())
        }
        _ => (s, None),
    }
}

/// Whether a `Host` header value names this server: the exact bound address,
/// or `localhost`/`127.0.0.1`/`[::1]` with the bound port when the server is
/// bound to loopback. Rejects everything else, including a DNS-rebinding
/// host like `evil.com`.
fn host_allowed(host: &str, bound: &SocketAddr) -> bool {
    if host.eq_ignore_ascii_case(&bound.to_string()) {
        return true;
    }
    if !bound.ip().is_loopback() {
        return false;
    }
    let (h, port) = split_host_port(host);
    port == Some(bound.port()) && matches!(h, "localhost" | "127.0.0.1" | "::1")
}

/// The same host check applied to an `Origin: http://host[:port]` value.
fn origin_allowed(origin: &str, bound: &SocketAddr) -> bool {
    let host_port = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    host_allowed(host_port, bound)
}

/// Refuses a non-loopback bind unless `insecure_no_auth` opts out (the caller
/// also passes true when a login is on): with no authentication, binding
/// beyond loopback is remote code execution for anyone who can reach this host.
fn check_bindable(addr: &str, insecure_no_auth: bool) -> Result<()> {
    if crate::auth::is_loopback(addr) || insecure_no_auth {
        return Ok(());
    }
    Err(anyhow!(
        "refusing to bind {addr}: harn serve has authentication off, so a non-loopback \
         bind exposes it (and the Claude login, git push keys and API keys it uses) to \
         anyone who can reach this host. Bind to 127.0.0.1 behind an authenticated proxy \
         (Tailscale, Cloudflare Access, or Caddy with auth), or pass --insecure-no-auth to \
         bind anyway."
    ))
}

fn req_header<'a>(req: &'a Request, name: &'static str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

/// The GitHub OAuth callback URL registered for this app, built from the
/// configured `base_url`.
fn github_redirect_uri(cfg: &crate::projects::GithubAuthSettings) -> String {
    format!(
        "{}/api/auth/github/callback",
        cfg.base_url.trim_end_matches('/')
    )
}

/// The value of one cookie (e.g. `name`) out of a `Cookie` header's
/// `a=1; b=2` list.
fn cookie_value(cookie_header: &str, name: &str) -> Option<String> {
    cookie_header.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.trim().to_string())
    })
}

/// Whether `ip` is in any of `trusted`'s entries, each a single IP
/// (`127.0.0.1`) or a CIDR (`100.64.0.0/10`); used by `AuthMode::Proxy` to
/// decide whether to trust the identity header a request carries.
fn trusted_proxy(ip: std::net::IpAddr, trusted: &[String]) -> bool {
    trusted.iter().any(|entry| ip_in_cidr(ip, entry))
}

fn ip_in_cidr(ip: std::net::IpAddr, entry: &str) -> bool {
    use std::net::IpAddr;
    let (base, bits) = match entry.split_once('/') {
        Some((b, p)) => (b, p.parse::<u32>().ok()),
        None => (entry, None),
    };
    let Ok(base) = base.trim().parse::<IpAddr>() else {
        return false;
    };
    match (ip, base) {
        (IpAddr::V4(ip), IpAddr::V4(base)) => {
            let bits = bits.unwrap_or(32).min(32);
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            (u32::from(ip) & mask) == (u32::from(base) & mask)
        }
        (IpAddr::V6(ip), IpAddr::V6(base)) => {
            let bits = bits.unwrap_or(128).min(128);
            let mask = if bits == 0 {
                0u128
            } else {
                u128::MAX << (128 - bits)
            };
            (u128::from(ip) & mask) == (u128::from(base) & mask)
        }
        _ => false,
    }
}

fn respond(app: &App, bound: &SocketAddr, web: Option<&Path>, mut req: Request) {
    // With a login on, its session and CSRF token (or the trusted proxy) are
    // the guard, and the Host may be a public name.
    let guard = app
        .reg
        .settings()
        .map(|s| s.auth.mode == AuthMode::Off)
        .unwrap_or(true);
    if guard && !req_header(&req, "Host").is_some_and(|h| host_allowed(h, bound)) {
        let _ =
            req.respond(Response::from_string("forbidden: bad Host header").with_status_code(403));
        return;
    }
    if matches!(
        req.method(),
        Method::Post | Method::Put | Method::Patch | Method::Delete
    ) && guard
        && req_header(&req, "Origin").is_some_and(|o| !origin_allowed(o, bound))
    {
        let _ = req
            .respond(Response::from_string("forbidden: bad Origin header").with_status_code(403));
        return;
    }
    let url = req.url().to_string();
    if url.starts_with("/api/") {
        let mut body = String::new();
        let _ = req.as_reader().read_to_string(&mut body);
        let auth = Auth {
            cookie: req_header(&req, "Cookie"),
            csrf: req_header(&req, "X-CSRF-Token"),
            bearer: req_header(&req, "Authorization").and_then(|h| h.strip_prefix("Bearer ")),
            headers: req
                .headers()
                .iter()
                .map(|h| {
                    (
                        h.field.as_str().as_str().to_lowercase(),
                        h.value.as_str().to_string(),
                    )
                })
                .collect(),
            peer: req.remote_addr().map(|a| a.ip()),
        };
        let (code, value, extra) = app.handle_authed(req.method(), &url, &body, auth);
        // GitHub lands the browser here with a real top-level navigation
        // (the end of a redirect chain it started, not a fetch from the
        // app), so the reply must be a redirect back into the app, not a
        // JSON body: a 302 to "/" carrying the session cookie on success,
        // or to "/" with an error message to show on failure.
        if url.starts_with("/api/auth/github/callback")
            || url.starts_with("/api/auth/oidc/callback")
        {
            let location = if code == 200 || code == 302 {
                "/".to_string()
            } else {
                let msg = value["error"].as_str().unwrap_or("sign-in failed");
                format!("/?loginError={}", github::urlencode(msg))
            };
            let mut res = Response::empty(302)
                .with_header(header("Location", &location))
                .with_header(header("Cache-Control", "no-store"));
            for (k, v) in &extra {
                res = res.with_header(header(k, v));
            }
            let _ = req.respond(res);
            return;
        }
        let mut res = Response::from_string(value.to_string())
            .with_status_code(code)
            .with_header(header("Content-Type", "application/json"))
            .with_header(header("Cache-Control", "no-store"));
        for (k, v) in &extra {
            res = res.with_header(header(k, v));
        }
        let _ = req.respond(res);
        return;
    }
    let Some(web) = web else {
        let _ = req.respond(Response::from_string("harn serve: API only").with_status_code(404));
        return;
    };
    let rel = url.split('?').next().unwrap_or("/").trim_start_matches('/');
    let mut file = web.join(if rel.is_empty() || rel.contains("..") {
        "index.html"
    } else {
        rel
    });
    if !file.is_file() {
        file = web.join("index.html");
    }
    match std::fs::read(&file) {
        Ok(bytes) => {
            // Built assets carry a hash in their name; the page that names
            // them must be fetched fresh, or a rebuild shows the old UI.
            let cache = if file.starts_with(web.join("assets")) {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            let res = Response::from_data(bytes)
                .with_header(header("Content-Type", content_type(&file)))
                .with_header(header("Cache-Control", cache));
            let _ = req.respond(res);
        }
        Err(_) => {
            let _ = req.respond(Response::from_string("not found").with_status_code(404));
        }
    }
}

/// Closes the epics whose cards are all done, with a note on each.
fn close_epics(board: &Board) {
    if let Ok(closed) = board.close_epics() {
        for e in closed {
            let _ = board.post(
                &e.id,
                &ChatEntry::new("harn", "status", "Every card in this epic is done."),
            );
        }
    }
}

/// Posts a status note on every task that depended on `dep_id`, once every
/// one of its dependencies (now including `dep_id`) is Done.
fn notify_unblocked(board: &Board, dep_id: &str, dep_title: &str) {
    let Ok(all) = board.list() else {
        return;
    };
    let done: HashSet<&str> = all
        .iter()
        .filter(|t| t.column == Column::Done)
        .map(|t| t.id.as_str())
        .collect();
    for t in all
        .iter()
        .filter(|t| t.depends_on.iter().any(|d| d == dep_id))
        .filter(|t| t.depends_on.iter().all(|d| done.contains(d.as_str())))
    {
        let _ = board.post(
            &t.id,
            &ChatEntry::new(
                "harn",
                "status",
                format!("{dep_title} landed; this task can now run."),
            ),
        );
    }
}

fn check_priority(p: Option<u8>) -> std::result::Result<Option<u8>, Fail> {
    match p {
        Some(p) if p > board::LOWEST_PRIORITY => Err(bad("priority goes from 0 (P0) to 3 (P3)")),
        _ => Ok(p),
    }
}

/// `parent` must be another card on the same board, and not one below `id`.
fn check_parent(board: &Board, id: &str, parent: &str) -> std::result::Result<(), Fail> {
    if parent == id {
        return Err(bad("a card cannot be its own parent"));
    }
    if board.get(parent)?.is_none() {
        return Err(bad("the parent card is not on this board"));
    }
    let all = board.list()?;
    if board::descendants(&all, id).iter().any(|t| t.id == parent) {
        return Err(bad("that card is already below this one"));
    }
    Ok(())
}

/// `deps` must be other cards in `all` (the card's group), not `id`
/// itself, not an epic, and must not create a cycle once set.
fn check_depends_on(all: &[Task], id: &str, deps: &[String]) -> std::result::Result<(), Fail> {
    for d in deps {
        if d == id {
            return Err(bad("a card cannot depend on itself"));
        }
        let dep = all
            .iter()
            .find(|t| t.id == *d)
            .ok_or_else(|| bad("a dependency is not in this project or its group"))?;
        if dep.is_epic() {
            return Err(bad("a card cannot depend on an epic"));
        }
    }
    if let Some(cycle) = board::depends_on_cycle(all, id, deps) {
        let path = cycle
            .iter()
            .map(|t| format!("#{} {}", t.number, t.title))
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(bad(format!("that would create a cycle: {path}")));
    }
    Ok(())
}

/// A line in the project's latest chat when the plan's usage limit stops the
/// work, so it is there to read later too.
fn note_limit_in_chat(p: &Project, until: u64) {
    let sessions = Sessions::open(&p.path);
    let Some(latest) = sessions.list().ok().and_then(|l| l.into_iter().next()) else {
        return;
    };
    let _ = sessions.post(
        &latest.id,
        &ChatEntry::new(
            "harn",
            "status",
            "Claude usage limit reached. The cards wait in Ready and start again after the reset.",
        )
        .with_meta(json!({ "resumeAt": until })),
    );
}

/// `old` and `new` as one note, a blank line apart.
/// What a question gets when its time is up and it has no suggestion.
const NO_SUGGESTION: &str = "Use your best judgment and say what you chose.";

/// The answers harn takes for a waiting card once `minutes` have passed since
/// `questions_at`: each question's suggested option, or a fallback. `None`
/// while it is not due, or when `minutes` is unset.
fn due_answers(
    questions: &[assistant::Question],
    questions_at: u64,
    now: u64,
    minutes: Option<u64>,
) -> Option<Vec<(String, String)>> {
    let due = questions_at.saturating_add(minutes?.saturating_mul(60_000));
    if now < due {
        return None;
    }
    Some(
        questions
            .iter()
            .map(|q| {
                (
                    q.id.clone(),
                    q.suggested.clone().unwrap_or_else(|| NO_SUGGESTION.into()),
                )
            })
            .collect(),
    )
}

/// Checks a person's answers against the questions: known ids, no empty
/// text, every question answered. Returns them in the questions' order.
fn check_answers(
    questions: &[assistant::Question],
    given: &[(String, String)],
) -> std::result::Result<Vec<(String, String)>, String> {
    for (id, text) in given {
        if !questions.iter().any(|q| &q.id == id) {
            return Err(format!("unknown question \"{id}\""));
        }
        if text.trim().is_empty() {
            return Err(format!("the answer to \"{id}\" is empty"));
        }
    }
    questions
        .iter()
        .map(|q| {
            given
                .iter()
                .rev()
                .find(|(id, _)| id == &q.id)
                .map(|(id, text)| (id.clone(), text.trim().to_string()))
                .ok_or_else(|| format!("question \"{}\" is not answered", q.id))
        })
        .collect()
}

/// The questions with their answers, as Q and A lines.
fn answers_text(questions: &[assistant::Question], answers: &[(String, String)]) -> String {
    questions
        .iter()
        .filter_map(|q| {
            answers
                .iter()
                .find(|(id, _)| id == &q.id)
                .map(|(_, a)| format!("Q: {}\nA: {a}", q.text))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn join_notes(old: Option<String>, new: &str) -> String {
    match old {
        Some(o) if !o.trim().is_empty() => format!("{o}\n\n{new}"),
        _ => new.to_string(),
    }
}

/// A card in Ready with no `touches` gets the files `predict::touches` finds
/// in its text. Touches set by the planner or a person are never replaced.
fn fill_touches(root: &Path, t: &mut Task) {
    if t.column == Column::Ready && !t.is_epic() && t.touches.is_empty() {
        t.touches = crate::predict::touches(root, &t.title, &t.body);
    }
}

/// Back to Ready, first among its priority, with `notes` for the agent: as
/// feedback when its branch is still there to continue on, else added to the
/// task's details for a fresh start.
fn resend(board: &Board, t: &mut Task, notes: String) {
    if t.worktree.as_deref().is_some_and(|w| w.exists()) {
        t.feedback = Some(join_notes(t.feedback.take(), &notes));
    } else {
        t.body = join_notes(Some(std::mem::take(&mut t.body)), &notes);
    }
    t.column = Column::Ready;
    t.error = None;
    if let Ok(o) = board.front_order(t.priority, &t.id) {
        t.order = o;
    }
}

/// A Backlog card autopilot may plan: nobody worked on it yet (no planner or
/// agent run, no error) and it was not split off another card (a card in an
/// epic is fine).
/// Takes Ready tasks whose dependencies (if any) are all Done, round-robin
/// across projects: one card per project per round, in each project's queue
/// order, so a project with many Ready cards does not fill every free slot
/// before another project's card gets a turn.
///
/// A card whose `touches` overlaps (see [`board::touches_overlap`]) any
/// currently Running task's, or any card already picked earlier in this same
/// call, is skipped and stays at the front of its queue position for the
/// next call; it does not consume a free slot, and later non-overlapping
/// Ready cards still get picked. `running_touches` accumulates every picked
/// card's `touches` as it goes, so a second overlapping card is held too.
///
/// While `finish_active(p)` is true for a card's project, cards with no
/// branch are dropped entirely (nothing fresh starts), and within a project
/// cards with a branch and pending feedback (tier 1, finishing a change
/// request) come before cards with a branch and none (tier 2); `queue_cmp`
/// still orders cards within each tier.
fn pick_ready<P: PartialEq>(
    ready: Vec<(P, Task)>,
    done: &HashSet<String>,
    free: usize,
    running_touches: &mut Vec<Vec<String>>,
    finish_active: impl Fn(&P) -> bool,
) -> Vec<(P, Task)> {
    let eligible: Vec<(P, Task)> = ready
        .into_iter()
        .filter(|(_, t)| t.questions.is_none())
        .filter(|(_, t)| t.depends_on.iter().all(|d| done.contains(d)))
        .filter(|(p, t)| !finish_active(p) || t.branch.is_some())
        .collect();
    let mut groups: Vec<Vec<(P, Task)>> = Vec::new();
    for item in eligible {
        match groups.iter_mut().find(|g| g[0].0 == item.0) {
            Some(g) => g.push(item),
            None => groups.push(vec![item]),
        }
    }
    for g in &mut groups {
        if finish_active(&g[0].0) {
            g.sort_by(|a, b| {
                finish_tier(&a.1)
                    .cmp(&finish_tier(&b.1))
                    .then(board::queue_cmp(&a.1, &b.1))
            });
        } else {
            g.sort_by(|a, b| board::queue_cmp(&a.1, &b.1));
        }
    }
    let mut iters: Vec<_> = groups.into_iter().map(|g| g.into_iter()).collect();
    let mut picked = Vec::new();
    loop {
        let mut any = false;
        for it in iters.iter_mut() {
            if picked.len() == free {
                return picked;
            }
            for item in it.by_ref() {
                let held = running_touches
                    .iter()
                    .any(|busy| board::touches_overlap(&item.1.touches, busy));
                if held {
                    continue;
                }
                running_touches.push(item.1.touches.clone());
                picked.push(item);
                any = true;
                break;
            }
        }
        if !any {
            return picked;
        }
    }
}

/// Why a Ready card is not running: a Running card of the same project
/// touches the same files. Returns that card's number and the card's own
/// paths that overlap it. Computed on every read, never stored.
fn waiting_on(t: &Task, all: &[Task]) -> Option<Value> {
    if t.column != Column::Ready || t.is_epic() {
        return None;
    }
    all.iter()
        .filter(|x| x.project == t.project && x.column == Column::Running)
        .filter(|x| board::touches_overlap(&t.touches, &x.touches))
        .min_by_key(|x| x.number)
        .map(|x| {
            let files: Vec<&String> = t
                .touches
                .iter()
                .filter(|p| board::touches_overlap(std::slice::from_ref(*p), &x.touches))
                .collect();
            json!({ "number": x.number, "files": files })
        })
}

/// In finish mode, tier 1 (0) is a card with a branch and feedback to apply;
/// tier 2 (1) is a card with a branch and none. Only called on cards that
/// already passed `pick_ready`'s no-branch filter.
fn finish_tier(t: &Task) -> u8 {
    if t.feedback.is_some() {
        0
    } else {
        1
    }
}

/// Work on a card that already ran: sent back from Review with changes, or
/// retried after a failure. Review-only mode runs only these.
fn is_rework(t: &Task) -> bool {
    t.branch.is_some()
}

const DAY_MS: u64 = 24 * 3600 * 1000;

/// Local calendar date ("YYYY-MM-DD") and hour (0-23), from the OS clock.
fn local_now() -> Result<(String, u8)> {
    let out = Command::new("date").arg("+%Y-%m-%d %H").output()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (date, hour) = s
        .split_once(' ')
        .ok_or_else(|| anyhow!("unexpected `date` output: {s}"))?;
    Ok((date.to_string(), hour.parse()?))
}

/// Whether a digest should go out now: local time has crossed `digest_hour`
/// and today's has not already been sent.
fn digest_due(last_sent: Option<&str>, today: &str, hour: u8, digest_hour: u8) -> bool {
    hour >= digest_hour && last_sent != Some(today)
}

/// The overnight summary across every project: cards that reached Review or
/// Failed in the last 24h, the day's spend, and why the worker is held, if
/// it is.
fn compose_digest(reg: &Registry, now: u64, hold: Option<Hold>) -> Result<String> {
    let mut review = 0usize;
    let mut failed = 0usize;
    let mut lines = Vec::new();
    for p in reg.list()? {
        let tasks = Board::open(&p.path).list()?;
        let r = tasks
            .iter()
            .filter(|t| t.column == Column::Review && t.updated_at + DAY_MS > now)
            .count();
        let f = tasks
            .iter()
            .filter(|t| t.column == Column::Failed && t.updated_at + DAY_MS > now)
            .count();
        if r > 0 || f > 0 {
            lines.push(format!("- {}: {r} in review, {f} failed", p.name));
        }
        review += r;
        failed += f;
    }
    let spent = reg.spent_since_day_before(now)?;
    let mut text = format!(
        "Overnight: {review} in review, {failed} failed, ${spent:.2} spent in the last 24h"
    );
    if let Some(h) = hold {
        text.push_str(&format!("\nHeld: {}", h.reason));
    }
    if !lines.is_empty() {
        text.push('\n');
        text.push_str(&lines.join("\n"));
    }
    Ok(text)
}

fn unplanned(t: &Task, epics: &HashSet<&str>) -> bool {
    t.column == Column::Backlog
        && !t.is_epic()
        && !t.planning
        && t.questions.is_none()
        && t.error.is_none()
        && t.runs.is_empty()
        && t.parent.as_deref().is_none_or(|p| epics.contains(p))
}

/// How often idle cards are checked for trimming.
const TRIM_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How often orphans are swept.
const SWEEP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// While the disk is low, how often the worker tries to free space.
const RELIEF_INTERVAL: Duration = Duration::from_secs(10);
/// How long a project's disk usage is reused.
const USAGE_TTL: Duration = Duration::from_secs(60);
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// When cleanup last ran.
#[derive(Default)]
struct CleanupState {
    last_trim: Option<std::time::Instant>,
    last_sweep: Option<std::time::Instant>,
    last_relief: Option<std::time::Instant>,
}

/// Which idle cards a trim takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trim {
    /// Only those idle longer than the `[cleanup]` thresholds.
    Aged,
    /// Every idle card, whatever the thresholds.
    Now,
}

fn human_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

/// The `disk` hold, when `free` bytes are below `min_gb`. 0 turns it off.
fn low_disk_hold(free: u64, min_gb: f64) -> Option<Hold> {
    if min_gb <= 0.0 || (free as f64) >= min_gb * GIB {
        return None;
    }
    Some(Hold {
        kind: "disk",
        reason: format!("{:.1} GB free, minimum {min_gb} GB", free as f64 / GIB),
        until: None,
    })
}

fn repo_of(p: &Project) -> PathBuf {
    git::repo_root(&p.path).unwrap_or_else(|_| p.path.clone())
}

impl App {
    /// The `disk` hold: the projects' disk has less free space than
    /// `minFreeGb` settings allow.
    fn disk_hold(&self) -> Result<Option<Hold>> {
        let min = self.reg.settings()?.min_free_gb;
        if min <= 0.0 {
            return Ok(None);
        }
        let lowest = self
            .reg
            .list()?
            .iter()
            .filter_map(|p| crate::cleanup::free_bytes(&p.path).ok())
            .min();
        Ok(lowest.and_then(|free| low_disk_hold(free, min)))
    }

    /// An idle card nothing is running for.
    fn is_idle(&self, t: &Task) -> bool {
        matches!(t.column, Column::Review | Column::Failed)
            && !self.running.lock().unwrap().contains(&t.id)
    }

    /// Removes the build folders of idle cards. Returns the bytes freed.
    fn trim_builds(&self, p: &Project, mode: Trim) -> u64 {
        let Ok(cfg) = Config::load(&p.path) else {
            return 0;
        };
        let board = Board::open(&p.path);
        let ids: Vec<String> = board
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| self.is_idle(t))
            .map(|t| t.id)
            .collect();
        let now = crate::runlog::now_ms() as u64;
        let mut freed = 0;
        for id in ids {
            // Under the board lock, so a card sent back is never trimmed.
            let _g = self.lock.lock().unwrap();
            let Ok(Some(mut t)) = board.get(&id) else {
                continue;
            };
            if !self.is_idle(&t)
                || t.trimmed
                    .as_ref()
                    .is_some_and(|x| x.build_dirs_at.is_some())
            {
                continue;
            }
            let since = t.idle_since.unwrap_or(t.updated_at);
            let due = since + cfg.cleanup.build_dirs_after_hours * 3_600_000;
            if mode == Trim::Aged && now < due {
                continue;
            }
            let Some(wt) = t.worktree.clone().filter(|w| w.exists()) else {
                continue;
            };
            let n = match crate::cleanup::trim_build_dirs(&wt, &cfg.cleanup.build_dirs) {
                Ok(n) => n,
                Err(e) => {
                    errlog::error_of("cleanup", &e);
                    continue;
                }
            };
            t.trimmed.get_or_insert_with(Default::default).build_dirs_at = Some(now);
            if board.save(&mut t).is_ok() && n > 0 {
                let note = format!("Removed build folders ({})", human_bytes(n));
                let _ = board.post(&t.id, &ChatEntry::new("harn", "status", note));
            }
            freed += n;
        }
        freed
    }

    /// Removes the worktrees of idle cards, keeping their branches. Returns
    /// how many went and the bytes they took.
    fn trim_worktrees(&self, p: &Project, mode: Trim) -> (usize, u64) {
        let Ok(cfg) = Config::load(&p.path) else {
            return (0, 0);
        };
        let board = Board::open(&p.path);
        let root = repo_of(p);
        let ids: Vec<String> = board
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| self.is_idle(t))
            .map(|t| t.id)
            .collect();
        let now = crate::runlog::now_ms() as u64;
        let (mut count, mut freed) = (0, 0);
        for id in ids {
            let _g = self.lock.lock().unwrap();
            let Ok(Some(mut t)) = board.get(&id) else {
                continue;
            };
            if !self.is_idle(&t) || t.trimmed.as_ref().is_some_and(|x| x.worktree_at.is_some()) {
                continue;
            }
            let since = t.idle_since.unwrap_or(t.updated_at);
            let due = since + cfg.cleanup.worktree_after_days * 86_400_000;
            if mode == Trim::Aged && now < due {
                continue;
            }
            let Some(wt) = t.worktree.clone().filter(|w| w.exists()) else {
                continue;
            };
            let size = crate::cleanup::disk_usage(&wt);
            match crate::cleanup::trim_worktree(&root, &wt) {
                Ok(crate::cleanup::Trim::Removed) => {
                    t.trimmed.get_or_insert_with(Default::default).worktree_at = Some(now);
                    if board.save(&mut t).is_ok() {
                        let note = "Removed the worktree; the branch is kept";
                        let _ = board.post(&t.id, &ChatEntry::new("harn", "status", note));
                    }
                    count += 1;
                    freed += size;
                }
                Ok(crate::cleanup::Trim::Skipped(_)) => {}
                Err(e) => errlog::error_of("cleanup", &e),
            }
        }
        (count, freed)
    }

    /// Prunes what no card accounts for in one project. `None` while a card
    /// of it is starting or running: its worktree may not be on the card yet.
    fn sweep_orphans_of(&self, p: &Project) -> Result<Option<usize>> {
        let tasks = Board::open(&p.path).list()?;
        if tasks
            .iter()
            .any(|t| t.column == Column::Running || t.planning)
        {
            return Ok(None);
        }
        let branches = |keep: &dyn Fn(&Task) -> bool| -> HashSet<String> {
            tasks
                .iter()
                .filter(|t| keep(t))
                .filter_map(|t| t.branch.clone())
                .collect()
        };
        let live = branches(&|t| t.column != Column::Done);
        let done = branches(&|t| t.column == Column::Done);
        let root = repo_of(p);
        let found = crate::cleanup::orphans(&root, &live, &done)?;
        for b in &found.unmerged_branches {
            errlog::error(
                "cleanup",
                "Unmerged branch with no card",
                &format!("{}: {b} is not merged and no card owns it; kept", p.name),
            );
        }
        Ok(Some(crate::cleanup::sweep_orphans(&root, &found)?))
    }

    /// Sweeps orphans in every project; the next sweep is due in 24 hours,
    /// or at the next cleanup check when a project was busy.
    pub fn sweep_all_orphans(&self) {
        let mut busy = false;
        for p in self.reg.list().unwrap_or_default() {
            match self.sweep_orphans_of(&p) {
                Ok(Some(_)) => {}
                Ok(None) => busy = true,
                Err(e) => errlog::error_of("cleanup", &e),
            }
        }
        let now = std::time::Instant::now();
        self.cleanup.lock().unwrap().last_sweep = Some(if busy {
            now.checked_sub(SWEEP_INTERVAL).unwrap_or(now)
        } else {
            now
        });
    }

    /// Trims the cards idle past the `[cleanup]` thresholds.
    pub fn trim_idle_cards(&self) {
        for p in self.reg.list().unwrap_or_default() {
            self.trim_builds(&p, Trim::Aged);
            self.trim_worktrees(&p, Trim::Aged);
        }
    }

    /// Every few minutes: trims idle cards, and sweeps orphans once a day.
    fn cleanup_tick(&self) {
        let (trim, sweep) = {
            let mut s = self.cleanup.lock().unwrap();
            let now = std::time::Instant::now();
            let trim = s
                .last_trim
                .is_none_or(|t| now.duration_since(t) >= TRIM_INTERVAL);
            if trim {
                s.last_trim = Some(now);
            }
            let sweep = s
                .last_sweep
                .is_some_and(|t| now.duration_since(t) >= SWEEP_INTERVAL);
            (trim, sweep)
        };
        if trim {
            self.trim_idle_cards();
            if sweep {
                self.sweep_all_orphans();
            }
        }
    }

    /// When the disk is low, frees space: build folders of every idle card
    /// first, then idle worktrees, whatever their age.
    fn relieve_disk(&self) {
        if !matches!(self.disk_hold(), Ok(Some(_))) {
            return;
        }
        {
            let mut s = self.cleanup.lock().unwrap();
            if s.last_relief.is_some_and(|t| t.elapsed() < RELIEF_INTERVAL) {
                return;
            }
            s.last_relief = Some(std::time::Instant::now());
        }
        let projects = self.reg.list().unwrap_or_default();
        for p in &projects {
            self.trim_builds(p, Trim::Now);
        }
        if matches!(self.disk_hold(), Ok(Some(_))) {
            for p in &projects {
                self.trim_worktrees(p, Trim::Now);
            }
        }
    }

    /// Bytes used by a project's worktrees, and by the build folders in them.
    fn project_usage(&self, p: &Project) -> (u64, u64) {
        if let Some((at, w, b)) = self.usage.lock().unwrap().get(&p.id) {
            if at.elapsed() < USAGE_TTL {
                return (*w, *b);
            }
        }
        let extra = Config::load(&p.path)
            .map(|c| c.cleanup.build_dirs)
            .unwrap_or_default();
        let worktrees =
            crate::cleanup::disk_usage(&repo_of(p).join(git::HARN_DIR).join("worktrees"));
        let builds = Board::open(&p.path)
            .list()
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t.worktree.as_ref().filter(|w| w.exists()))
            .map(|w| crate::cleanup::build_dirs_usage(w, &extra))
            .sum();
        self.usage
            .lock()
            .unwrap()
            .insert(p.id.clone(), (std::time::Instant::now(), worktrees, builds));
        (worktrees, builds)
    }

    /// `POST /api/projects/:id/cleanup`: trims every idle card and sweeps
    /// orphans now.
    fn cleanup_project(&self, id: &str) -> Reply {
        let p = self.project(id)?;
        let builds = self.trim_builds(&p, Trim::Now);
        let (removed, worktrees) = self.trim_worktrees(&p, Trim::Now);
        let swept = self.sweep_orphans_of(&p)?;
        self.usage.lock().unwrap().remove(&p.id);
        Ok(json!({
            "freedBytes": builds + worktrees,
            "buildDirsBytes": builds,
            "worktreesBytes": worktrees,
            "worktreesRemoved": removed,
            "orphansRemoved": swept.unwrap_or(0),
            "orphansSkipped": swept.is_none(),
        }))
    }
}

/// Runs the server until the process is stopped. Refuses to bind beyond
/// loopback while authentication is off, unless `insecure_no_auth` is set
/// (see `check_bindable`).
pub fn serve(
    addr: &str,
    home: PathBuf,
    web: Option<PathBuf>,
    insecure_no_auth: bool,
) -> Result<()> {
    let auth_off = Registry::new(home.clone()).settings()?.auth.mode == AuthMode::Off;
    check_bindable(addr, insecure_no_auth || !auth_off)?;
    // Listen first: a second server on a taken port must not "recover" the
    // work the first one is doing.
    let server = Server::http(addr).map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?;
    let bound = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| anyhow!("{addr} is not a TCP address"))?;
    errlog::init(&home);
    errlog::hook_panics();
    let app = App::new(home);
    let exposed = insecure_no_auth && auth_off && !bound.ip().is_loopback();
    let _ = app.insecure.set(insecure_no_auth);
    if let Some(w) = &web {
        let _ = app.web.set(w.clone());
    }
    app.recover()?;
    app.sweep_all_orphans();
    errlog::info(format!("http://{addr}"));
    if exposed {
        eprintln!(
            "harn serve: ** INSECURE: no authentication, listening on {bound} (not loopback) **"
        );
    }
    if matches!(
        app.reg.settings()?.auth.mode,
        AuthMode::Password | AuthMode::Oidc
    ) && crate::auth::load_admin(app.reg.home())?.is_none()
    {
        let token = crate::auth::create_setup_token(app.reg.home())?;
        eprintln!(
            "harn serve: no admin account yet; POST /api/auth/setup with this one-time token: {token}"
        );
    }
    {
        let app = Arc::clone(&app);
        std::thread::spawn(move || {
            let mut tick = 0u64;
            loop {
                // Every minute, not just once at startup: output scrolls.
                if exposed && tick.is_multiple_of(60) {
                    eprintln!(
                        "harn serve: ** INSECURE: no authentication, reachable at {bound} **"
                    );
                }
                if let Err(e) = app.tick() {
                    errlog::error_of("worker", &e);
                }
                app.power_tick();
                tick += 1;
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }
    let web = web.map(Arc::new);
    for req in server.incoming_requests() {
        let app = Arc::clone(&app);
        let web = web.clone();
        std::thread::spawn(move || {
            respond(&app, &bound, web.as_deref().map(PathBuf::as_path), req)
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_override_wins_over_the_project_setting() {
        let mut cfg = Config::default();
        cfg.chat.ask = AskMode::Never;
        assert_eq!(effective_ask(None, &cfg), AskMode::Never);
        assert_eq!(effective_ask(Some(AskMode::Always), &cfg), AskMode::Always);
        assert_eq!(parse_ask(None).unwrap(), None);
        assert_eq!(parse_ask(Some("always")).unwrap(), Some(AskMode::Always));
        assert_eq!(parse_ask(Some("sometimes")).unwrap_err().0, 400);
    }

    #[test]
    fn route_totals_count_cards_and_sum_cost_per_route() {
        let rec = |run: &str, role: &str, route: &str, cost: f64| RouteRecord {
            run: run.into(),
            role: role.into(),
            route: route.into(),
            reason: String::new(),
            cost_usd: cost,
        };
        let mut a = Task::new("p", "a", "", Column::Done, 1.0);
        a.record_route(rec("r1", "implementer", "cheap", 0.5));
        a.record_route(rec("r1", "reviewer", "cheap", 0.25));
        a.record_route(rec("r2", "implementer", "big", 2.0));
        let mut b = Task::new("p", "b", "", Column::Done, 2.0);
        b.record_route(rec("r3", "implementer", "cheap", 0.25));
        let rows = route_totals(&[a, b, Task::new("p", "c", "", Column::Ready, 3.0)]);
        assert_eq!(
            rows,
            vec![
                json!({"route": "big", "cards": 1, "costUsd": 2.0}),
                json!({"route": "cheap", "cards": 2, "costUsd": 1.0}),
            ]
        );
    }

    #[test]
    fn lift_time_uses_the_reset_or_a_growing_backoff() {
        assert_eq!(lift_time(1_000, 5_000, 1), 65_000);
        assert_eq!(lift_time(1_000, 0, 1), 1_000 + 15 * 60_000);
        assert_eq!(lift_time(1_000, 0, 2), 1_000 + 30 * 60_000);
        assert_eq!(lift_time(1_000, 0, 9), 1_000 + 60 * 60_000);
    }

    #[test]
    fn cooling_one_route_leaves_the_others_available() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path().to_path_buf());
        let until = app.cool_route("a", 0);
        let avail = app.route_availability();
        assert_eq!(avail.cooling.get("a"), Some(&until));
        assert!(!avail.cooling.contains_key("b"));
        assert_eq!(app.pause.lock().unwrap().until, 0, "no worker pause");
    }

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn host_allowed_accepts_the_exact_bound_address() {
        let bound = loopback(7778);
        assert!(host_allowed("127.0.0.1:7778", &bound));
    }

    #[test]
    fn host_allowed_accepts_loopback_aliases_with_the_bound_port() {
        let bound = loopback(7778);
        assert!(host_allowed("localhost:7778", &bound));
        assert!(host_allowed("127.0.0.1:7778", &bound));
        let bound6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 7778));
        assert!(host_allowed("[::1]:7778", &bound6));
    }

    #[test]
    fn host_allowed_rejects_wrong_port_and_rebinding_hosts() {
        let bound = loopback(7778);
        assert!(!host_allowed("localhost:1234", &bound));
        assert!(!host_allowed("evil.com", &bound));
        assert!(!host_allowed("evil.com:7778", &bound));
        assert!(!host_allowed("", &bound));
    }

    #[test]
    fn host_allowed_rejects_loopback_aliases_when_bound_elsewhere() {
        let bound = SocketAddr::from(([0, 0, 0, 0], 7778));
        assert!(!host_allowed("localhost:7778", &bound));
        assert!(host_allowed("0.0.0.0:7778", &bound));
    }

    #[test]
    fn origin_allowed_strips_the_scheme_before_checking_the_host() {
        let bound = loopback(7778);
        assert!(origin_allowed("http://127.0.0.1:7778", &bound));
        assert!(origin_allowed("http://localhost:7778", &bound));
        assert!(!origin_allowed("http://evil.com:7778", &bound));
        assert!(!origin_allowed("http://localhost:1234", &bound));
    }

    #[test]
    fn check_bindable_allows_loopback_and_opted_in_non_loopback() {
        assert!(check_bindable("127.0.0.1:7778", false).is_ok());
        assert!(check_bindable("localhost:7778", false).is_ok());
        assert!(check_bindable("0.0.0.0:7778", false).is_err());
        assert!(check_bindable("myhost.example.com:7778", false).is_err());
        assert!(check_bindable("0.0.0.0:7778", true).is_ok());
    }

    #[test]
    fn serve_refuses_a_non_loopback_address_without_auth_before_binding() {
        let home = tempfile::tempdir().unwrap();
        for addr in ["0.0.0.0:0", "myhost.example.com:0"] {
            let err = serve(addr, home.path().to_path_buf(), None, false).unwrap_err();
            assert!(err.to_string().contains("--insecure-no-auth"), "{err}");
        }
    }

    #[test]
    fn trusted_proxy_matches_single_ips_and_cidrs() {
        let ip = |s: &str| s.parse().unwrap();
        assert!(trusted_proxy(ip("127.0.0.1"), &["127.0.0.1".into()]));
        assert!(!trusted_proxy(ip("127.0.0.2"), &["127.0.0.1".into()]));
        assert!(trusted_proxy(ip("100.64.1.2"), &["100.64.0.0/10".into()]));
        assert!(!trusted_proxy(ip("100.128.0.1"), &["100.64.0.0/10".into()]));
        assert!(trusted_proxy(ip("::1"), &["::1/128".into()]));
        assert!(trusted_proxy(
            ip("10.0.0.5"),
            &["192.168.0.0/16".into(), "10.0.0.0/8".into()]
        ));
        assert!(!trusted_proxy(ip("10.0.0.5"), &[]));
        assert!(!trusted_proxy(ip("10.0.0.5"), &["not-an-ip".into()]));
    }

    #[test]
    fn decodes_percent_escapes_and_query() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(
            query_param("x=1&project=my%2Dapp", "project").as_deref(),
            Some("my-app")
        );
        assert_eq!(query_param("", "project"), None);
    }

    #[test]
    fn webmanifest_files_get_the_manifest_mime_type() {
        assert_eq!(
            content_type(Path::new("manifest.webmanifest")),
            "application/manifest+json"
        );
    }

    fn q(id: &str, suggested: Option<&str>) -> assistant::Question {
        assistant::Question {
            id: id.into(),
            text: format!("Question {id}?"),
            options: suggested.map(|s| vec![s.to_string()]).unwrap_or_default(),
            suggested: suggested.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn pick_ready_skips_a_card_waiting_for_answers() {
        let mut waiting = Task::new("p", "waiting", "", Column::Ready, 1.0);
        waiting.questions = Some(vec![q("a", None)]);
        let other = Task::new("p", "other", "", Column::Ready, 2.0);
        let ready = vec![((), waiting), ((), other.clone())];
        let picked = pick_ready(ready, &HashSet::new(), 2, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].1.id, other.id);
        let mut b = Task::new("p", "b", "", Column::Backlog, 1.0);
        assert!(unplanned(&b, &HashSet::new()));
        b.questions = Some(vec![q("a", None)]);
        assert!(!unplanned(&b, &HashSet::new()));
    }

    #[test]
    fn due_answers_waits_for_the_boundary_then_takes_suggestions() {
        let qs = vec![q("a", Some("Vercel")), q("b", None)];
        assert!(due_answers(&qs, 1000, 1000 + 59_999, Some(1)).is_none());
        let got = due_answers(&qs, 1000, 1000 + 60_000, Some(1)).unwrap();
        assert_eq!(got[0], ("a".into(), "Vercel".into()));
        assert_eq!(got[1], ("b".into(), NO_SUGGESTION.into()));
        assert!(due_answers(&qs, 1000, u64::MAX, None).is_none());
        assert!(due_answers(&qs, 1000, 1000, Some(0)).is_some());
    }

    #[test]
    fn answers_are_checked_and_become_q_and_a_lines() {
        let qs = vec![q("a", None), q("b", None)];
        let ok = |id: &str, t: &str| (id.to_string(), t.to_string());
        assert!(check_answers(&qs, &[ok("zzz", "x"), ok("a", "x"), ok("b", "y")]).is_err());
        assert!(check_answers(&qs, &[ok("a", "  "), ok("b", "y")]).is_err());
        assert!(check_answers(&qs, &[ok("a", "x")]).is_err());
        let got = check_answers(&qs, &[ok("b", "y"), ok("a", " x ")]).unwrap();
        assert_eq!(got, vec![ok("a", "x"), ok("b", "y")]);
        assert_eq!(
            answers_text(&qs, &got),
            "Q: Question a?\nA: x\n\nQ: Question b?\nA: y"
        );
    }

    #[test]
    fn pick_ready_waits_on_unmet_dependencies() {
        let dep = Task::new("p", "dep", "", Column::Review, 1.0);
        let mut blocked = Task::new("p", "blocked", "", Column::Ready, 2.0);
        blocked.depends_on = vec![dep.id.clone()];
        let free_task = Task::new("p", "free", "", Column::Ready, 3.0);
        let ready = vec![((), blocked.clone()), ((), free_task.clone())];
        let done = HashSet::new();
        let picked = pick_ready(ready, &done, 2, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].1.id, free_task.id);
    }

    #[test]
    fn pick_ready_picks_independent_tasks_up_to_the_free_slots() {
        let a = Task::new("p", "a", "", Column::Ready, 1.0);
        let b = Task::new("p", "b", "", Column::Ready, 2.0);
        let ready = vec![((), a.clone()), ((), b.clone())];
        let done = HashSet::new();
        let picked = pick_ready(ready, &done, 2, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 2);
    }

    #[test]
    fn pick_ready_runs_a_task_once_its_dependency_is_done() {
        let dep = Task::new("p", "dep", "", Column::Done, 1.0);
        let mut t = Task::new("p", "t", "", Column::Ready, 2.0);
        t.depends_on = vec![dep.id.clone()];
        let mut done = HashSet::new();
        done.insert(dep.id.clone());
        let picked = pick_ready(vec![((), t.clone())], &done, 1, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn pick_ready_round_robins_across_projects() {
        let done = HashSet::new();
        let mut ready = Vec::new();
        for proj in ["a", "b"] {
            for i in 1..=3 {
                ready.push((proj, Task::new("p", proj, "", Column::Ready, i as f64)));
            }
        }
        let picked = pick_ready(ready, &done, 2, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 2);
        assert_ne!(picked[0].0, picked[1].0);
    }

    #[test]
    fn pick_ready_holds_a_card_whose_touches_overlap_a_running_task_by_file() {
        let mut t = Task::new("p", "t", "", Column::Ready, 1.0);
        t.touches = vec!["src/x.rs".into()];
        let mut running = vec![vec!["src/x.rs".to_string()]];
        let picked = pick_ready(
            vec![((), t.clone())],
            &HashSet::new(),
            1,
            &mut running,
            |_| false,
        );
        assert!(picked.is_empty(), "the running task touches the same file");
    }

    #[test]
    fn pick_ready_holds_a_card_whose_touches_overlap_a_running_task_by_folder() {
        let mut t = Task::new("p", "t", "", Column::Ready, 1.0);
        t.touches = vec!["web/src/Board.tsx".into()];
        let mut running = vec![vec!["web/src".to_string()]];
        let picked = pick_ready(
            vec![((), t.clone())],
            &HashSet::new(),
            1,
            &mut running,
            |_| false,
        );
        assert!(picked.is_empty(), "web/src contains web/src/Board.tsx");
    }

    #[test]
    fn pick_ready_runs_a_non_overlapping_card_in_the_same_tick() {
        let mut blocked = Task::new("p", "blocked", "", Column::Ready, 1.0);
        blocked.touches = vec!["src/x.rs".into()];
        let mut free_task = Task::new("p", "free", "", Column::Ready, 2.0);
        free_task.touches = vec!["src/y.rs".into()];
        let mut running = vec![vec!["src/x.rs".to_string()]];
        let picked = pick_ready(
            vec![((), blocked.clone()), ((), free_task.clone())],
            &HashSet::new(),
            2,
            &mut running,
            |_| false,
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].1.id, free_task.id);
    }

    #[test]
    fn a_ready_card_naming_a_file_gets_touches_and_two_are_not_picked_together() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("crates/harn/src");
        std::fs::create_dir_all(&f).unwrap();
        std::fs::write(f.join("serve.rs"), "x\n").unwrap();
        let mk = |n: &str, o: f64| {
            let mut t = Task::new(
                "p",
                n,
                "Change crates/harn/src/serve.rs to do it",
                Column::Ready,
                o,
            );
            fill_touches(dir.path(), &mut t);
            t
        };
        let (a, b) = (mk("a", 1.0), mk("b", 2.0));
        assert_eq!(a.touches, vec!["crates/harn/src/serve.rs"]);
        let mut preset = Task::new("p", "c", "crates/harn/src/serve.rs", Column::Ready, 3.0);
        preset.touches = vec!["web".into()];
        fill_touches(dir.path(), &mut preset);
        assert_eq!(preset.touches, vec!["web"]);
        let picked = pick_ready(
            vec![((), a), ((), b)],
            &HashSet::new(),
            2,
            &mut Vec::new(),
            |_| false,
        );
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn pick_ready_runs_an_empty_touches_card_even_while_others_run() {
        let t = Task::new("p", "t", "", Column::Ready, 1.0);
        let mut running = vec![vec!["src/x.rs".to_string()]];
        let picked = pick_ready(
            vec![((), t.clone())],
            &HashSet::new(),
            1,
            &mut running,
            |_| false,
        );
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn pick_ready_holds_a_card_once_then_runs_it_the_next_tick_once_freed() {
        let mut t = Task::new("p", "t", "", Column::Ready, 1.0);
        t.touches = vec!["src/x.rs".into()];
        let mut running = vec![vec!["src/x.rs".to_string()]];
        let picked = pick_ready(
            vec![((), t.clone())],
            &HashSet::new(),
            1,
            &mut running,
            |_| false,
        );
        assert!(picked.is_empty(), "held while src/x.rs is running");

        // The blocking task's column changed away from Running: the next
        // tick's running_touches no longer includes it.
        let mut running = Vec::new();
        let picked = pick_ready(
            vec![((), t.clone())],
            &HashSet::new(),
            1,
            &mut running,
            |_| false,
        );
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn finish_mode_excludes_branchless_cards_entirely() {
        let fresh = Task::new("p", "fresh", "", Column::Ready, 1.0);
        let picked = pick_ready(
            vec![((), fresh)],
            &HashSet::new(),
            1,
            &mut Vec::new(),
            |_| true,
        );
        assert!(picked.is_empty(), "no branch: excluded while finishing");
    }

    #[test]
    fn finish_mode_runs_feedback_cards_before_branch_only_cards() {
        let mut no_feedback = Task::new("p", "a", "", Column::Ready, 1.0);
        no_feedback.branch = Some("a".into());
        let mut feedback = Task::new("p", "b", "", Column::Ready, 2.0);
        feedback.branch = Some("b".into());
        feedback.feedback = Some("fix it".into());
        let picked = pick_ready(
            vec![((), no_feedback), ((), feedback.clone())],
            &HashSet::new(),
            2,
            &mut Vec::new(),
            |_| true,
        );
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[0].1.id, feedback.id, "feedback tier runs first");
    }

    #[test]
    fn finish_mode_is_not_applied_when_the_project_is_not_finishing() {
        let mut a = Task::new("p", "a", "", Column::Ready, 1.0);
        let mut b = Task::new("q", "b", "", Column::Ready, 2.0);
        a.branch = Some("a".into());
        b.branch = None;
        let picked = pick_ready(
            vec![("p", a), ("q", b)],
            &HashSet::new(),
            2,
            &mut Vec::new(),
            |p: &&str| *p == "p",
        );
        assert_eq!(
            picked.len(),
            2,
            "q is not in finish mode, so its branchless card still runs"
        );
    }

    #[test]
    fn a_failed_gate_is_named_and_leaves_the_installed_version_alone() {
        use crate::versions::Outcome;
        let (home, app) = test_app();
        let bin = home.path().join("bin");
        std::fs::create_dir_all(bin.join("v1")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(bin.join("v1"), bin.join("current")).unwrap();
        for reason in [
            "build failed: cargo exit 101",
            "check failed: cargo test",
            "eval case failed: add-feature",
        ] {
            app.set_update("building", "Building");
            app.finish_update(Ok(Outcome::Skipped {
                reason: reason.into(),
            }));
            let info = app.server_info().unwrap();
            assert_eq!(info["update"]["step"], "failed");
            assert_eq!(info["update"]["message"], reason);
            #[cfg(unix)]
            assert_eq!(
                crate::versions::current_version(home.path()),
                Some("v1".into())
            );
        }
        app.finish_update(Ok(Outcome::UpToDate {
            version: "v1".into(),
        }));
        let info = app.server_info().unwrap();
        assert_eq!(info["update"]["step"], "idle");
        assert_eq!(info["update"]["message"], "Already up to date.");
        app.finish_update(Ok(Outcome::Swapped {
            version: "v2".into(),
        }));
        assert_eq!(app.server_info().unwrap()["update"]["step"], "waiting");
    }

    #[test]
    fn updating_without_a_known_checkout_is_refused() {
        let (_home, app) = test_app();
        if app.source().is_none() {
            assert_eq!(app.check_update().unwrap_err().0, 409);
            assert_eq!(app.start_update(true).unwrap_err().0, 409);
            assert_eq!(app.server_info().unwrap()["update"]["step"], "idle");
        }
    }

    /// A server with one project (`p`) backed by a fresh board, under a
    /// throwaway home dir.
    fn test_app() -> (tempfile::TempDir, Arc<App>) {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("repo");
        std::fs::create_dir_all(&path).unwrap();
        let project = Project {
            id: "p".into(),
            name: "p".into(),
            path,
            group_id: None,
        };
        std::fs::write(
            home.path().join("projects.json"),
            serde_json::to_vec(&vec![project]).unwrap(),
        )
        .unwrap();
        let app = App::new(home.path().to_path_buf());
        (home, app)
    }

    fn fail(reply: Reply) -> Fail {
        reply.expect_err("expected an error reply")
    }

    fn proxy_settings(cfg: crate::projects::ProxySettings) -> crate::projects::Settings {
        crate::projects::Settings {
            auth: crate::projects::AuthSettings {
                mode: AuthMode::Proxy,
                proxy: cfg,
                ..crate::projects::AuthSettings::default()
            },
            ..crate::projects::Settings::default()
        }
    }

    /// An app in `Oidc` mode against a fake provider, plus the provider.
    fn oidc_app(emails: &[&str]) -> (tempfile::TempDir, Arc<App>, crate::oidc::support::Fake) {
        let (home, app) = test_app();
        let fake = crate::oidc::support::fake();
        let secret = home.path().join("secret");
        std::fs::write(&secret, "s3cret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        app.reg
            .save_settings(&crate::projects::Settings {
                auth: crate::projects::AuthSettings {
                    mode: AuthMode::Oidc,
                    oidc: crate::projects::OidcSettings {
                        issuer: fake.base.clone(),
                        client_id: "cid".into(),
                        client_secret_file: Some(secret.display().to_string()),
                        redirect_url: "http://harn.test/api/auth/oidc/callback".into(),
                        allowed_emails: emails.iter().map(|s| s.to_string()).collect(),
                        ..Default::default()
                    },
                    ..crate::projects::AuthSettings::default()
                },
                ..crate::projects::Settings::default()
            })
            .unwrap();
        (home, app, fake)
    }

    /// Runs login then callback; the fake signs `claims` (with the real
    /// nonce filled in unless `claims` already has one).
    fn oidc_round(
        app: &App,
        fake: &crate::oidc::support::Fake,
        mut claims: Value,
    ) -> (u16, Value, Vec<(String, String)>) {
        let (code, _, headers) =
            app.handle_authed(&Method::Get, "/api/auth/oidc/login", "", Auth::default());
        assert_eq!(code, 302);
        let loc = &headers.iter().find(|(k, _)| k == "Location").unwrap().1;
        let query = loc.split_once('?').unwrap().1;
        let nonce = query_param(query, "nonce").unwrap();
        let state = query_param(query, "state").unwrap();
        assert_eq!(query_param(query, "code_challenge_method").unwrap(), "S256");
        if claims.get("nonce").is_none() {
            claims["nonce"] = json!(nonce);
        }
        *fake.claims.lock().unwrap() = claims;
        let (code, v, h) = app.handle_authed(
            &Method::Get,
            &format!("/api/auth/oidc/callback?code=abc&state={state}"),
            "",
            Auth::default(),
        );
        assert_eq!(
            crate::oidc::pkce_challenge(&fake.verifier.lock().unwrap()),
            query_param(query, "code_challenge").unwrap()
        );
        (code, v, h)
    }

    fn id_claims(fake: &crate::oidc::support::Fake, email: &str) -> Value {
        json!({ "iss": fake.base, "aud": "cid", "exp": 9_999_999_999u64, "email": email })
    }

    #[test]
    fn providers_lists_only_what_is_configured_without_a_login() {
        let (_home, app, _fake) = oidc_app(&["alice@example.com"]);
        let (code, v, _) =
            app.handle_authed(&Method::Get, "/api/auth/providers", "", Auth::default());
        assert_eq!(code, 200);
        assert_eq!(v["password"], true);
        assert_eq!(v["oidc"], true);
        assert_eq!(v["github"], false);
    }

    #[test]
    fn oidc_login_with_an_allowed_email_issues_a_session() {
        let (_home, app, fake) = oidc_app(&["alice@example.com"]);
        let (code, v, headers) = oidc_round(&app, &fake, id_claims(&fake, "alice@example.com"));
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["username"], "alice@example.com");
        assert!(headers.iter().any(|(k, _)| k == "Set-Cookie"));
        assert_eq!(app.sessions.lock().unwrap().len(), 1);
    }

    #[test]
    fn oidc_login_outside_the_allowlist_is_a_403_without_a_session() {
        let (_home, app, fake) = oidc_app(&["alice@example.com"]);
        let (code, v, headers) = oidc_round(&app, &fake, id_claims(&fake, "mallory@evil.com"));
        assert_eq!(code, 403);
        assert!(v["error"].as_str().unwrap().contains("mallory@evil.com"));
        assert!(!headers.iter().any(|(k, _)| k == "Set-Cookie"));
        assert!(app.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn oidc_rejects_the_wrong_issuer_or_audience() {
        let (_home, app, fake) = oidc_app(&["alice@example.com"]);
        let mut bad_iss = id_claims(&fake, "alice@example.com");
        bad_iss["iss"] = json!("http://evil.example");
        assert_eq!(oidc_round(&app, &fake, bad_iss).0, 401);
        let mut bad_aud = id_claims(&fake, "alice@example.com");
        bad_aud["aud"] = json!("someone-else");
        assert_eq!(oidc_round(&app, &fake, bad_aud).0, 401);
        assert!(app.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn oidc_callback_needs_a_state_from_a_login_and_uses_it_once() {
        let (_home, app, _fake) = oidc_app(&["alice@example.com"]);
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/auth/oidc/callback?code=abc&state=forged",
            "",
            Auth::default(),
        );
        assert_eq!(code, 401);
    }

    #[test]
    fn oidc_mode_still_gates_the_api_and_keeps_password_login_open() {
        let (_home, app, _fake) = oidc_app(&[]);
        let (code, _, _) = app.handle_authed(&Method::Get, "/api/projects", "", Auth::default());
        assert_eq!(code, 401);
        let (code, _, _) = app.handle_authed(
            &Method::Post,
            "/api/auth/login",
            r#"{"username":"x","password":"y"}"#,
            Auth::default(),
        );
        assert_eq!(code, 401, "reaches the password check, not the gate");
    }

    #[test]
    fn a_header_from_an_untrusted_ip_is_unauthenticated() {
        let (_home, app) = test_app();
        app.reg
            .save_settings(&proxy_settings(crate::projects::ProxySettings {
                header: "X-Forwarded-User".into(),
                trusted_proxies: vec!["127.0.0.1".into()],
                ..Default::default()
            }))
            .unwrap();
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/projects",
            "",
            Auth {
                headers: [("x-forwarded-user".to_string(), "alice".to_string())].into(),
                peer: Some("10.0.0.9".parse().unwrap()),
                ..Auth::default()
            },
        );
        assert_eq!(code, 401, "10.0.0.9 is not a trusted proxy");
    }

    #[test]
    fn a_header_from_a_trusted_ip_logs_the_user_in() {
        let (_home, app) = test_app();
        app.reg
            .save_settings(&proxy_settings(crate::projects::ProxySettings {
                header: "X-Forwarded-User".into(),
                trusted_proxies: vec!["127.0.0.1".into()],
                ..Default::default()
            }))
            .unwrap();
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/projects",
            "",
            Auth {
                headers: [("x-forwarded-user".to_string(), "alice".to_string())].into(),
                peer: Some("127.0.0.1".parse().unwrap()),
                ..Auth::default()
            },
        );
        assert_eq!(code, 200);
    }

    #[test]
    fn a_missing_header_from_a_trusted_ip_is_still_unauthenticated() {
        let (_home, app) = test_app();
        app.reg
            .save_settings(&proxy_settings(crate::projects::ProxySettings {
                header: "X-Forwarded-User".into(),
                trusted_proxies: vec!["127.0.0.1".into()],
                ..Default::default()
            }))
            .unwrap();
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/projects",
            "",
            Auth {
                peer: Some("127.0.0.1".parse().unwrap()),
                ..Auth::default()
            },
        );
        assert_eq!(code, 401, "no identity header at all");
    }

    #[test]
    fn a_forged_cloudflare_jwt_is_rejected_even_from_a_trusted_ip() {
        use crate::cfaccess::support::{keypair, sign};
        let (_home, app) = test_app();
        // The team's real JWKS, as if already fetched and cached.
        let (_real_pem, real_jwks, real_kid) = keypair();
        *app.cf_jwks.lock().unwrap() = Some(CfJwks {
            team_domain: "myteam.cloudflareaccess.com".into(),
            json: real_jwks,
            fetched_at: std::time::Instant::now(),
        });
        app.reg
            .save_settings(&proxy_settings(crate::projects::ProxySettings {
                header: "Cf-Access-Authenticated-User-Email".into(),
                trusted_proxies: vec!["127.0.0.1".into()],
                cloudflare_team_domain: Some("myteam.cloudflareaccess.com".into()),
                cloudflare_audience: Some("my-aud".into()),
            }))
            .unwrap();
        // Forged: signed with a different key, reusing the real `kid`, with
        // a plausible-looking identity header alongside it.
        let (forged_pem, _unused_jwks, _) = keypair();
        let forged = sign(
            &forged_pem,
            &real_kid,
            &serde_json::json!({
                "email": "mallory@example.com",
                "aud": "my-aud",
                "exp": 9_999_999_999u64,
            }),
        );
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/projects",
            "",
            Auth {
                headers: [
                    (
                        "cf-access-authenticated-user-email".to_string(),
                        "mallory@example.com".to_string(),
                    ),
                    ("cf-access-jwt-assertion".to_string(), forged),
                ]
                .into(),
                peer: Some("127.0.0.1".parse().unwrap()),
                ..Auth::default()
            },
        );
        assert_eq!(code, 401, "the JWT was not signed by the team's real key");
    }

    #[test]
    fn a_genuine_cloudflare_jwt_from_a_trusted_ip_logs_the_user_in() {
        use crate::cfaccess::support::{keypair, sign};
        let (_home, app) = test_app();
        let (private_pem, jwks, kid) = keypair();
        *app.cf_jwks.lock().unwrap() = Some(CfJwks {
            team_domain: "myteam.cloudflareaccess.com".into(),
            json: jwks,
            fetched_at: std::time::Instant::now(),
        });
        app.reg
            .save_settings(&proxy_settings(crate::projects::ProxySettings {
                header: "Cf-Access-Authenticated-User-Email".into(),
                trusted_proxies: vec!["127.0.0.1".into()],
                cloudflare_team_domain: Some("myteam.cloudflareaccess.com".into()),
                cloudflare_audience: Some("my-aud".into()),
            }))
            .unwrap();
        let jwt = sign(
            &private_pem,
            &kid,
            &serde_json::json!({
                "email": "alice@example.com",
                "aud": "my-aud",
                "exp": 9_999_999_999u64,
            }),
        );
        let (code, _, _) = app.handle_authed(
            &Method::Get,
            "/api/projects",
            "",
            Auth {
                headers: [("cf-access-jwt-assertion".to_string(), jwt)].into(),
                peer: Some("127.0.0.1".parse().unwrap()),
                ..Auth::default()
            },
        );
        assert_eq!(code, 200);
    }

    #[test]
    fn finish_status_lists_only_the_projects_that_enable_it() {
        let (_home, app) = test_app();
        let a = crate::git::tests::temp_repo();
        let b = crate::git::tests::temp_repo();
        let pa = app.reg.add(a.path(), Some("alpha")).unwrap();
        let pb = app.reg.add(b.path(), Some("beta")).unwrap();
        std::fs::write(
            pb.path.join(config::FILE_NAME),
            "[limits]\nfinish_mode = false\n",
        )
        .unwrap();
        let v = app.finish_status_with(|l| l.finish_mode).unwrap().unwrap();
        assert_eq!(v["kind"], "finish_mode");
        let ids: Vec<&str> = v["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&pa.id.as_str()), "{ids:?}");
        assert!(!ids.contains(&pb.id.as_str()), "{ids:?}");
        assert!(app.finish_status_with(|_| false).unwrap().is_none());
    }

    #[test]
    fn merging_a_missing_task_is_a_404_not_a_409() {
        let (_home, app) = test_app();
        let Fail(code, _) = fail(app.merge_task("nope"));
        assert_eq!(code, 404);
    }

    #[test]
    fn groups_round_trip_members_and_spend() {
        let (_home, app) = test_app();
        let repo = crate::git::tests::temp_repo();
        let p2 = app.reg.add(repo.path(), Some("other")).unwrap();
        app.reg.spend(&p2.id, "run", 1.5).unwrap();

        let (code, v) = app.handle(
            &Method::Post,
            "/api/groups",
            &json!({ "name": "My Product", "projectIds": [p2.id] }).to_string(),
        );
        assert_eq!(code, 200, "{v}");
        let gid = v["id"].as_str().unwrap().to_string();
        assert_eq!(v["name"], "My Product");

        let (code, v) = app.handle(&Method::Get, "/api/groups", "");
        assert_eq!(code, 200);
        let groups = v.as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["projects"].as_array().unwrap().len(), 1);
        assert!((groups[0]["spend24h"].as_f64().unwrap() - 1.5).abs() < 1e-9);

        let (code, v) = app.handle(
            &Method::Patch,
            &format!("/api/groups/{gid}"),
            &json!({ "name": "Renamed" }).to_string(),
        );
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["name"], "Renamed");

        // "p" (from test_app) can join the renamed group through the
        // project-patch route, and leave it the same way.
        let (code, v) = app.handle(
            &Method::Patch,
            "/api/projects/p",
            &json!({ "groupId": gid }).to_string(),
        );
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["groupId"], gid);
        let (code, v) = app.handle(
            &Method::Patch,
            "/api/projects/p",
            &json!({ "groupId": "" }).to_string(),
        );
        assert_eq!(code, 200, "{v}");
        assert!(v["groupId"].is_null());

        let (code, _) = app.handle(&Method::Delete, &format!("/api/groups/{gid}"), "");
        assert_eq!(code, 200);
        let (_, v) = app.handle(&Method::Get, "/api/groups", "");
        assert!(v.as_array().unwrap().is_empty());
        // The project stays registered, just without a group.
        let still = app.reg.get(&p2.id).unwrap().unwrap();
        assert_eq!(still.group_id, None);
    }

    #[test]
    fn patch_task_sets_a_valid_depends_on() {
        let (_home, app) = test_app();
        let board = Board::open(&app.reg.get("p").unwrap().unwrap().path);
        let mut dep = Task::new("p", "dep", "", Column::Backlog, 1.0);
        board.save(&mut dep).unwrap();
        let mut t = Task::new("p", "t", "", Column::Backlog, 2.0);
        board.save(&mut t).unwrap();

        let out = app
            .patch_task(&t.id, &json!({ "dependsOn": [dep.id] }).to_string())
            .unwrap();
        assert_eq!(out["dependsOn"], json!([dep.id]));
    }

    #[test]
    fn patch_task_rejects_bad_depends_on() {
        let (_home, app) = test_app();
        let board = Board::open(&app.reg.get("p").unwrap().unwrap().path);
        let mut t = Task::new("p", "t", "", Column::Backlog, 1.0);
        board.save(&mut t).unwrap();
        let mut other = Task::new("p", "other", "", Column::Backlog, 2.0);
        board.save(&mut other).unwrap();
        let mut epic = Task::new("p", "epic", "", Column::Backlog, 3.0);
        epic.kind = Kind::Epic;
        board.save(&mut epic).unwrap();
        let mut dep = Task::new("p", "dep", "", Column::Backlog, 4.0);
        dep.depends_on = vec![t.id.clone()];
        board.save(&mut dep).unwrap();

        let patch =
            |deps: Vec<String>| app.patch_task(&t.id, &json!({ "dependsOn": deps }).to_string());
        assert_eq!(fail(patch(vec![t.id.clone()])).0, 400, "self-reference");
        assert_eq!(fail(patch(vec!["nope".into()])).0, 400, "non-existent id");
        assert_eq!(fail(patch(vec![epic.id.clone()])).0, 400, "an epic");
        assert_eq!(fail(patch(vec![dep.id.clone()])).0, 400, "a cycle");
    }

    #[test]
    fn patch_task_cannot_change_a_running_card_s_depends_on() {
        let (_home, app) = test_app();
        let board = Board::open(&app.reg.get("p").unwrap().unwrap().path);
        let mut dep = Task::new("p", "dep", "", Column::Backlog, 1.0);
        board.save(&mut dep).unwrap();
        let mut t = Task::new("p", "t", "", Column::Running, 2.0);
        board.save(&mut t).unwrap();

        let out = app.patch_task(&t.id, &json!({ "dependsOn": [dep.id] }).to_string());
        assert_eq!(fail(out).0, 409);
    }

    #[test]
    fn waiting_on_names_the_running_card_that_shares_files() {
        let (_home, app) = test_app();
        let board = Board::open(&app.reg.get("p").unwrap().unwrap().path);
        let mut run = Task::new("p", "run", "", Column::Running, 1.0);
        run.touches = vec!["crates/harn/src".into()];
        board.save(&mut run).unwrap();
        let mut held = Task::new("p", "held", "", Column::Ready, 2.0);
        held.touches = vec!["crates/harn/src/serve.rs".into(), "README.md".into()];
        board.save(&mut held).unwrap();
        let mut free = Task::new("p", "free", "", Column::Ready, 3.0);
        free.touches = vec!["README.md".into()];
        board.save(&mut free).unwrap();

        let waiting = |out: &Value, id: &str| {
            out.as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == id)
                .unwrap()["waitingOn"]
                .clone()
        };
        let out = app.tasks(None).unwrap();
        assert_eq!(
            waiting(&out, &held.id),
            json!({ "number": run.number, "files": ["crates/harn/src/serve.rs"] })
        );
        assert_eq!(waiting(&out, &free.id), Value::Null);
        assert_eq!(waiting(&out, &run.id), Value::Null);

        let mut done = board.get(&run.id).unwrap().unwrap();
        done.column = Column::Review;
        board.save(&mut done).unwrap();
        let out = app.tasks(None).unwrap();
        assert_eq!(waiting(&out, &held.id), Value::Null);
    }

    #[test]
    fn tasks_reports_each_ready_card_s_queue_position() {
        let (_home, app) = test_app();
        let board = Board::open(&app.reg.get("p").unwrap().unwrap().path);
        let mut a = Task::new("p", "a", "", Column::Ready, 1.0);
        board.save(&mut a).unwrap();
        let mut b = Task::new("p", "b", "", Column::Ready, 2.0);
        board.save(&mut b).unwrap();
        let mut c = Task::new("p", "c", "", Column::Ready, 3.0);
        board.save(&mut c).unwrap();

        let out = app.tasks(None).unwrap();
        let pos = |id: &str| {
            out.as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == id)
                .unwrap()["queuePosition"]
                .clone()
        };
        assert_eq!(pos(&a.id), json!(1));
        assert_eq!(pos(&b.id), json!(2));
        assert_eq!(pos(&c.id), json!(3));
    }

    /// Projects "a" and "b" in group "g", and "c" outside it.
    fn grouped_app() -> (tempfile::TempDir, Arc<App>) {
        let home = tempfile::tempdir().unwrap();
        let mut projects = Vec::new();
        for (id, group) in [("a", Some("g")), ("b", Some("g")), ("c", None)] {
            let path = home.path().join(id);
            std::fs::create_dir_all(&path).unwrap();
            projects.push(Project {
                id: id.into(),
                name: id.into(),
                path,
                group_id: group.map(String::from),
            });
        }
        std::fs::write(
            home.path().join("projects.json"),
            serde_json::to_vec(&projects).unwrap(),
        )
        .unwrap();
        let app = App::new(home.path().to_path_buf());
        (home, app)
    }

    fn card(app: &App, project: &str, title: &str, col: Column) -> Task {
        let board = Board::open(&app.reg.get(project).unwrap().unwrap().path);
        let mut t = Task::new(project, title, "", col, 1.0);
        board.save(&mut t).unwrap();
        t
    }

    fn create_action(title: &str, extra: Value) -> Action {
        let mut v = json!({ "do": "create", "title": title });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn chat_actions_resolve_titles_made_in_the_same_answer() {
        let (_home, app) = grouped_app();
        let p = app.reg.get("a").unwrap().unwrap();
        let mut made = HashMap::new();
        let mut run = |a| app.apply(&p, a, &mut made);
        let (_, epic) = run(create_action("Landing", json!({ "kind": "epic" }))).unwrap();
        let epic = epic.unwrap()["id"].as_str().unwrap().to_string();
        let (_, one) = run(create_action("Design", json!({ "parent": "landing" }))).unwrap();
        let one = one.unwrap()["id"].as_str().unwrap().to_string();
        let (_, two) = run(create_action(
            "Build",
            json!({ "parent": epic, "dependsOn": ["Design"] }),
        ))
        .unwrap();
        let two = two.unwrap()["id"].as_str().unwrap().to_string();
        let board = Board::open(&p.path);
        let t = board.get(&two).unwrap().unwrap();
        assert_eq!(t.parent.as_deref(), Some(epic.as_str()));
        assert_eq!(t.depends_on, vec![one.clone()]);
        assert_eq!(board.get(&one).unwrap().unwrap().parent, Some(epic.clone()));
        assert!(board.get(&epic).unwrap().unwrap().is_epic());
    }

    #[test]
    fn chat_actions_reject_bad_references_without_half_creating() {
        let (_home, app) = grouped_app();
        let p = app.reg.get("a").unwrap().unwrap();
        let mut made = HashMap::new();
        let mut run = |a| app.apply(&p, a, &mut made);
        let before = || Board::open(&p.path).list().unwrap().len();
        let epic = run(create_action("E", json!({ "kind": "epic" }))).unwrap();
        let epic_id = epic.1.unwrap()["id"].as_str().unwrap().to_string();
        let n = before();
        let Fail(_, msg) = run(create_action("X", json!({ "parent": "nope" }))).unwrap_err();
        assert!(msg.contains("nope"), "{msg}");
        assert!(run(create_action("X", json!({ "dependsOn": ["nope"] }))).is_err());
        // Depending on itself is an unknown title: it does not exist yet.
        assert!(run(create_action("X", json!({ "dependsOn": ["X"] }))).is_err());
        // An epic cannot be depended on.
        let Fail(code, msg) = run(create_action("X", json!({ "dependsOn": ["E"] }))).unwrap_err();
        assert_eq!(code, 400, "{msg}");
        // An epic never goes to Ready.
        let r = run(create_action(
            "Y",
            json!({ "kind": "epic", "column": "ready" }),
        ));
        assert!(r.is_err());
        assert_eq!(before(), n);
        let _ = epic_id;
    }

    #[test]
    fn depends_on_crosses_projects_in_a_group_only() {
        let (_home, app) = grouped_app();
        let a = card(&app, "a", "app", Column::Ready);
        let b = card(&app, "b", "relay", Column::Review);
        let c = card(&app, "c", "outside", Column::Ready);

        let out = app
            .patch_task(&a.id, &json!({ "dependsOn": [b.id] }).to_string())
            .unwrap();
        assert_eq!(out["dependsOn"], json!([b.id]));
        let err = fail(app.patch_task(&a.id, &json!({ "dependsOn": [c.id] }).to_string()));
        assert_eq!(err.0, 400);

        // Held until B's card is done, then picked.
        let ready = |t: &Task| vec![((), t.clone())];
        let a = app.task(&a.id).unwrap().2;
        let picked = pick_ready(ready(&a), &HashSet::new(), 1, &mut Vec::new(), |_| false);
        assert!(picked.is_empty());
        let done: HashSet<String> = [b.id.clone()].into();
        let picked = pick_ready(ready(&a), &done, 1, &mut Vec::new(), |_| false);
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn a_cross_project_cycle_is_rejected() {
        let (_home, app) = grouped_app();
        let a = card(&app, "a", "app", Column::Backlog);
        let b = card(&app, "b", "relay", Column::Backlog);
        app.patch_task(&a.id, &json!({ "dependsOn": [b.id] }).to_string())
            .unwrap();
        let err = fail(app.patch_task(&b.id, &json!({ "dependsOn": [a.id] }).to_string()));
        assert_eq!(err.0, 400);
        assert!(err.1.contains("cycle"), "{}", err.1);
    }

    #[test]
    fn completing_via_pr_moves_the_card_to_done_and_clears_its_branch() {
        let d = tempfile::tempdir().unwrap();
        let p = Project {
            id: "p".into(),
            name: "p".into(),
            path: d.path().to_path_buf(),
            group_id: None,
        };
        let board = Board::open(&p.path);
        let mut t = Task::new(&p.id, "ship it", "", Column::Review, 1.0);
        t.branch = Some("harn/ship-it".into());
        t.pr_url = Some("https://github.com/acme/widgets/pull/1".into());
        board.save(&mut t).unwrap();

        complete_via_pr(&p, &board, &mut t).unwrap();

        assert_eq!(t.column, Column::Done);
        assert_eq!(t.branch, None);
        let saved = board.get(&t.id).unwrap().unwrap();
        assert_eq!(saved.column, Column::Done);
        let chat = board.chat(&t.id).unwrap();
        assert!(chat.last().unwrap().text.contains("pull/1"));
    }

    #[test]
    fn check_prs_lands_a_card_whose_pull_request_was_merged_on_github() {
        use std::os::unix::fs::PermissionsExt;
        // A fake `gh` that reports every PR as merged, so `check_prs` (which
        // calls `gh::pr_state` by its bare name) finds it without a network.
        let bin = tempfile::tempdir().unwrap();
        std::fs::write(
            bin.path().join("gh"),
            "#!/bin/sh\necho '{\"state\":\"MERGED\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(
            bin.path().join("gh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let old_path = std::env::var("PATH").unwrap_or_default();
        unsafe { std::env::set_var("PATH", format!("{}:{old_path}", bin.path().display())) };

        let repo = crate::git::tests::temp_repo();
        let home = tempfile::tempdir().unwrap();
        let app = App::new(home.path().to_path_buf());
        let p = app.reg.add(repo.path(), Some("p")).unwrap();
        let board = Board::open(&p.path);
        let mut t = Task::new(&p.id, "ship it", "", Column::Review, 1.0);
        t.branch = Some("harn/ship-it".into());
        t.pr_url = Some("https://github.com/acme/widgets/pull/1".into());
        board.save(&mut t).unwrap();

        let result = app.check_prs();
        unsafe { std::env::set_var("PATH", old_path) };
        result.unwrap();

        let saved = board.get(&t.id).unwrap().unwrap();
        assert_eq!(saved.column, Column::Done);
        assert!(saved.branch.is_none());
        let chat = board.chat(&t.id).unwrap();
        assert!(chat.last().unwrap().text.contains("pull/1"));
    }

    #[test]
    fn digest_is_due_only_once_past_the_hour() {
        assert!(!digest_due(None, "2026-12-01", 7, 8), "before digest_hour");
        assert!(digest_due(None, "2026-12-01", 8, 8), "at digest_hour");
        assert!(digest_due(None, "2026-12-01", 20, 8), "well past it");
        assert!(
            !digest_due(Some("2026-12-01"), "2026-12-01", 20, 8),
            "already sent today"
        );
        assert!(
            digest_due(Some("2026-11-30"), "2026-12-01", 8, 8),
            "sent, but on a previous day"
        );
    }

    #[test]
    fn digest_text_counts_review_and_failed_cards_and_spend() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let repo = git::tests::temp_repo();
        let p = reg.add(repo.path(), Some("demo")).unwrap();
        let board = Board::open(&p.path);

        let mut in_review = Task::new(&p.id, "ships", "", Column::Review, 1.0);
        board.save(&mut in_review).unwrap();
        let mut failed = Task::new(&p.id, "broke", "", Column::Failed, 2.0);
        board.save(&mut failed).unwrap();
        let mut old_failed = Task::new(&p.id, "stale", "", Column::Failed, 3.0);
        board.save(&mut old_failed).unwrap();
        old_failed.updated_at -= DAY_MS + 1000;
        let path = p
            .path
            .join(git::HARN_DIR)
            .join("board")
            .join(format!("{}.json", old_failed.id));
        std::fs::write(&path, serde_json::to_vec_pretty(&old_failed).unwrap()).unwrap();
        let mut still_running = Task::new(&p.id, "running", "", Column::Running, 4.0);
        board.save(&mut still_running).unwrap();

        reg.spend(&p.id, "run", 3.5).unwrap();

        let now = crate::runlog::now_ms() as u64;
        let text = compose_digest(&reg, now, None).unwrap();
        assert!(text.contains("1 in review"), "{text}");
        assert!(text.contains("1 failed"), "{text}");
        assert!(text.contains("$3.50"), "{text}");
        assert!(text.contains("demo"), "{text}");

        let held = compose_digest(
            &reg,
            now,
            Some(Hold {
                kind: "budget",
                reason: "over budget".into(),
                until: None,
            }),
        )
        .unwrap();
        assert!(held.contains("Held: over budget"), "{held}");
    }
}

#[cfg(test)]
mod disk_hold_tests {
    use super::*;

    #[test]
    fn the_disk_hold_names_free_and_minimum_space() {
        let gb = 1024u64 * 1024 * 1024;
        let h = low_disk_hold(2 * gb + gb / 10, 10.0).unwrap();
        assert_eq!(h.kind, "disk");
        assert_eq!(h.reason, "2.1 GB free, minimum 10 GB");
        assert!(low_disk_hold(10 * gb, 10.0).is_none(), "exactly enough");
        assert!(low_disk_hold(0, 0.0).is_none(), "0 turns the guard off");
    }
}
