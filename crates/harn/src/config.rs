//! `harn.toml`: per-repo settings. Every field has a default, so the file is optional.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

pub const FILE_NAME: &str = "harn.toml";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Shell commands that must all succeed for a step to count as done.
    pub checks: Vec<String>,
    /// Shell commands run before the checks on every attempt, such as a
    /// formatter, so the agent never spends turns on what a tool can fix.
    /// Their failures are ignored; the checks decide.
    pub fixes: Vec<String>,
    /// How many times the agent may try before the run gives up.
    pub max_attempts: u32,
    pub agent: AgentConfig,
    /// Named agent profiles (roles), picked per task: `[agents.frontend]`.
    pub agents: BTreeMap<String, Profile>,
    /// A reviewer agent that reads the diff after the checks pass.
    pub review: ReviewConfig,
    /// How the project chat behaves (`[chat]`).
    pub chat: ChatConfig,
    /// Start the app and check the card's acceptance criteria against it.
    pub verify: VerifyConfig,
    /// Stop a card once its runs cost this much (USD), counting every
    /// attempt and review. 0 means no cap.
    pub max_cost_usd: f64,
    /// What `harn serve` does without asking.
    pub autopilot: Autopilot,
    /// Steps autopilot holds for a person's approval.
    pub approvals: Approvals,
    /// How the board shows this project's cards.
    pub board: BoardConfig,
    /// Overrides for the agent catalog (`[catalog.claude] models = [...]`).
    pub catalog: CatalogConfig,
    /// Related code put in the context pack.
    pub retrieval: RetrievalConfig,
    /// A bench suite that gates updates and can run on a schedule.
    pub bench: BenchConfig,
    /// Project memory: lessons from landed cards.
    pub memory: MemoryConfig,
    /// Model tiers, picked per role and per card (see `models.rs`).
    pub models: ModelsConfig,
    /// Ordered routes that pick an agent CLI, provider, model and effort
    /// (see `routing.rs`). Empty: the built-in default routes.
    pub routing: RoutingConfig,
    /// Near the Claude plan's usage limit, hold new work and finish what is
    /// already running.
    pub limits: Limits,
    /// When idle cards lose their build folders and worktrees.
    pub cleanup: Cleanup,
    /// The project's own deploy command, run after a push.
    pub deploy: Deploy,
    /// When set, each card's agent and checks run in a container from this
    /// image (`[env]`). Unset: they run on the host.
    pub env: Option<EnvConfig>,
    /// Repo-relative path of the project brief: what the person already
    /// decided. Put in every agent's context. An absolute path or one with
    /// `..` is replaced by the default.
    pub brief: String,
    /// The editor "Open in editor" starts (a program and optional
    /// arguments); unset: `$VISUAL`, then `$EDITOR`.
    pub editor: Option<String>,
    /// The terminal "Open terminal here" starts, in the worktree; unset:
    /// Terminal on macOS, `x-terminal-emulator` elsewhere.
    pub terminal: Option<String>,
    /// An issue tracker to import cards from. Absent means disabled.
    pub tracker: Option<Tracker>,
    /// Where cards come from besides the board.
    pub triggers: Triggers,
    /// The role this run plays, set by [`Config::for_agent`]; not read from the file.
    #[serde(skip)]
    pub role: Option<Role>,
    /// Rules from [`LOCAL_ALLOW`] for named profiles, added on top of their
    /// own list by [`Config::for_agent`]; not read from harn.toml.
    #[serde(skip)]
    pub local_allow: BTreeMap<String, Vec<String>>,
}

/// `[catalog]`: per-kind overrides of what the catalog lists.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CatalogConfig {
    pub claude: KindCatalog,
    pub codex: KindCatalog,
    pub agy: KindCatalog,
    pub amp: KindCatalog,
    pub cursor: KindCatalog,
}

/// One kind's `[catalog.<kind>]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KindCatalog {
    /// Replaces the built-in model list when set.
    pub models: Option<Vec<String>>,
}

impl CatalogConfig {
    /// The configured model list for `kind`, if any.
    pub fn models(&self, kind: AgentKind) -> Option<&[String]> {
        match kind {
            AgentKind::Claude => self.claude.models.as_deref(),
            AgentKind::Codex => self.codex.models.as_deref(),
            AgentKind::Agy => self.agy.models.as_deref(),
            AgentKind::Amp => self.amp.models.as_deref(),
            AgentKind::Cursor => self.cursor.models.as_deref(),
        }
    }
}

/// How the update gate judges a bench run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateMode {
    /// Every case must pass.
    #[default]
    AllPass,
    /// Block only on a regression against the last accepted baseline.
    NoRegression,
}

/// `[bench]`: a bench suite (`evals/<suite>.toml`, see `harn eval --suite`)
/// that can gate updates and run on a schedule under `harn serve`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BenchConfig {
    /// The suite name or path; none means no bench.
    pub suite: Option<String>,
    /// An update installs only when the suite passes `gate_mode`.
    pub gate: bool,
    /// `all-pass` (default) or `no-regression`.
    pub gate_mode: GateMode,
    /// How many times a gate run repeats the suite (`no-regression` only).
    pub repeat: u32,
    /// The server runs the suite when its last result is older than this many
    /// hours. 0 means off.
    pub every_hours: u64,
    /// A scheduled run stops once its cases cost this much (USD). 0 means no cap.
    pub max_cost_usd: f64,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            suite: None,
            gate: false,
            gate_mode: GateMode::AllPass,
            repeat: 1,
            every_hours: 0,
            max_cost_usd: 0.0,
        }
    }
}

/// The permission modes `cursor-agent` can honour: the first two pass `--force`.
pub const CURSOR_MODES: [&str; 4] = ["acceptEdits", "bypassPermissions", "default", "plan"];

fn check_cursor_mode(field: &str, mode: &str) -> Result<()> {
    anyhow::ensure!(
        CURSOR_MODES.contains(&mode),
        "{field} \"{mode}\" is not supported by cursor-agent; use one of: {}",
        CURSOR_MODES.join(", ")
    );
    Ok(())
}

/// The effort levels `effort` accepts.
pub const EFFORT_LEVELS: [&str; 3] = ["low", "medium", "high"];

fn check_effort(field: &str, v: &Option<String>) -> Result<()> {
    match v {
        Some(e) if !EFFORT_LEVELS.contains(&e.as_str()) => {
            anyhow::bail!("{field} must be one of low, medium, high (got \"{e}\")")
        }
        _ => Ok(()),
    }
}

/// `[env]`: the container a card's agent and checks run in.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvConfig {
    /// The docker image. Unset: the devcontainer's.
    #[serde(default)]
    pub image: Option<String>,
    /// Take the image from a devcontainer: `true` for
    /// `.devcontainer/devcontainer.json`, or the path of another file. Used
    /// when `image` is unset; with neither, `.devcontainer/devcontainer.json`
    /// is used if the repo has it.
    #[serde(default)]
    pub devcontainer: Option<DevContainer>,
    /// A compose file (relative to the repo) with service containers
    /// (postgres, redis...), brought up per card on its own network.
    #[serde(default)]
    pub services: Option<String>,
    /// Absolute container dirs (dependency caches) backed by a volume shared
    /// by the project's cards.
    #[serde(default)]
    pub cache: Vec<String>,
    /// The host directory with the agent CLI's login (for Claude Code,
    /// `~/.claude`), mounted at `/root/.claude` in the container. A leading
    /// `~` is expanded when the file loads. Unset: the agent has no login.
    #[serde(default)]
    pub agent_home: Option<String>,
    /// `ro` or `rw` (default): how `agent_home` is mounted.
    #[serde(default)]
    pub agent_home_mode: AgentHomeMode,
    /// Who the container's processes run as: `host` (default, this user's
    /// uid:gid), `root`, or `<uid>:<gid>`.
    #[serde(default = "default_env_user")]
    pub user: String,
    /// CPU limit (`docker run --cpus`). Unset: unbounded.
    #[serde(default)]
    pub cpus: Option<f64>,
    /// Memory limit as docker writes it, such as `4g` or `512m`.
    #[serde(default)]
    pub memory: Option<String>,
    /// OCI runtime, such as `runsc` (gVisor). Unset: docker's default.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Process limit (`docker run --pids-limit`), at least 1.
    #[serde(default = "default_pids_limit")]
    pub pids_limit: u32,
    /// What the container may reach: `open` (default), `allowlist` (only the
    /// hosts of `allow_hosts`, through a proxy) or `none`.
    #[serde(default)]
    pub network: Option<String>,
    /// Hosts the card may reach with `network = "allowlist"`: lowercase
    /// names, no scheme, port or wildcard. [`LOCAL_ALLOW`] adds to them.
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    /// The proxy image for `network = "allowlist"`. Unset: a pinned squid.
    #[serde(default)]
    pub proxy_image: Option<String>,
}

impl EnvConfig {
    /// `open`, `allowlist` or `none`.
    pub fn network_mode(&self) -> &str {
        self.network.as_deref().unwrap_or("open")
    }
}

/// The values `[env] network` accepts.
pub const NETWORK_MODES: [&str; 3] = ["open", "allowlist", "none"];

/// Whether `h` is a host name `allow_hosts` takes: lowercase `[a-z0-9.-]+`,
/// no scheme, port or wildcard.
pub fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && !h.starts_with(['.', '-'])
        && !h.ends_with(['.', '-'])
        && h.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

fn default_env_user() -> String {
    "host".into()
}

fn default_pids_limit() -> u32 {
    512
}

fn valid_env_user(u: &str) -> bool {
    if u == "host" || u == "root" {
        return true;
    }
    u.split_once(':').is_some_and(|(a, b)| {
        let num = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        num(a) && num(b)
    })
}

fn valid_memory(m: &str) -> bool {
    let digits = m.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &m[digits.len()..];
    !digits.is_empty()
        && digits.bytes().all(|c| c.is_ascii_digit())
        && matches!(
            unit.to_ascii_lowercase().as_str(),
            "" | "b" | "k" | "m" | "g"
        )
}

/// `[env] agent_home_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentHomeMode {
    Ro,
    #[default]
    Rw,
}

/// Expands a leading `~` (alone or `~/...`) with `home`.
fn expand_tilde(path: &str, home: Option<&str>) -> String {
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", h.trim_end_matches('/'))
        }
        _ => path.to_string(),
    }
}

/// `[env] devcontainer`: a switch or the path of a devcontainer.json.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum DevContainer {
    Enabled(bool),
    Path(String),
}

/// Tool rules allowed from the board, kept out of the versioned harn.toml:
/// local to this checkout (inside `.harn/`, which git skips). Same shape as
/// harn.toml: `[agent] allowed_tools` and `[agents.<name>] allowed_tools`.
pub const LOCAL_ALLOW: &str = ".harn/allow.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LocalAllow {
    env: LocalEnv,
    agent: LocalList,
    agents: BTreeMap<String, LocalList>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LocalEnv {
    allow_hosts: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LocalList {
    allowed_tools: Vec<String>,
}

fn extend_unique(list: &mut Vec<String>, more: &[String]) {
    for r in more {
        if !list.contains(r) {
            list.push(r.clone());
        }
    }
}

/// What a role changes. Unset fields keep the base `[agent]` and `checks`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    /// One line shown on the board.
    pub description: String,
    /// Instructions added to the agent's system prompt.
    pub prompt: String,
    pub model: Option<String>,
    /// Overrides `[agent] effort`: `low`, `medium` or `high`.
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    /// Repo-relative files (guides, conventions) added to the context.
    pub skills: Vec<String>,
    pub checks: Option<Vec<String>>,
    /// Overrides `[agent] sandbox`. The built-in reviewer and planner turn it
    /// off: a sandboxed shell runs without asking, and they only read.
    pub sandbox: Option<bool>,
    /// Overrides `[agent] approver`.
    pub approver: Option<Approver>,
    /// Overrides `[agent] approver_threshold`.
    pub approver_threshold: Option<f64>,
    /// Extra environment variables for this profile's `claude` call;
    /// merged onto `[agent.env]`, overriding same-named keys.
    pub env: Option<BTreeMap<String, String>>,
    /// Overrides `[agent] provider`.
    pub provider: Option<String>,
    /// Glob-like patterns (`*` within a segment, `**` for any number of
    /// segments, e.g. `web/**`) matched against a card's mentioned files to
    /// auto-pick this profile. Empty means never matched by file.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Role {
    pub name: String,
    pub prompt: String,
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    pub enabled: bool,
    /// The profile that reviews. `reviewer` is built in.
    pub agent: String,
    /// How many times the reviewer may send the work back.
    pub max_rounds: u32,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            agent: "reviewer".into(),
            max_rounds: 1,
        }
    }
}

/// Runs the app in the card's worktree and has a read-only agent walk the
/// card's acceptance criteria against it. Off without `start` or `url`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VerifyConfig {
    /// Shell command that starts the app. `{port}` and `$PORT` are a free port.
    pub start: Option<String>,
    /// Where the app answers; `{port}` is replaced. Defaults to
    /// `http://127.0.0.1:{port}/` when only `start` is set.
    pub url: Option<String>,
    /// How long to wait for the URL to answer after `start`.
    pub ready_timeout_seconds: u64,
    /// The profile that verifies. `verifier` is built in.
    pub agent: String,
    /// A stored environment whose secrets `start` gets as env vars.
    pub environment: Option<String>,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            start: None,
            url: None,
            ready_timeout_seconds: 60,
            agent: "verifier".into(),
            environment: None,
        }
    }
}

impl VerifyConfig {
    pub fn enabled(&self) -> bool {
        self.start.is_some() || self.url.is_some()
    }
}

/// `[retrieval]`: the code most related to a card's text is put in the
/// context pack, ranked from the repository index.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetrievalConfig {
    pub enabled: bool,
    /// Total size of the retrieved slices, in bytes.
    pub max_bytes: usize,
    /// At most this many files are retrieved.
    pub max_files: usize,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: 24 * 1024,
            max_files: 8,
        }
    }
}

/// `[memory]`: lessons distilled from landed cards into `.harn/memory.md`,
/// and handed to every agent with the context pack. Off: neither happens.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryConfig {
    pub enabled: bool,
    /// At most this many entries are kept.
    pub max_entries: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: crate::memory::MAX_ENTRIES,
        }
    }
}

/// `[models]`: model names by tier. A tier left unset falls back to the next
/// one up (light, standard, heavy), then to `[agent] model`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsConfig {
    pub light: Option<String>,
    pub standard: Option<String>,
    pub heavy: Option<String>,
}

/// `[routing]`: `[[routing.routes]]`, tried in order.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoutingConfig {
    pub routes: Vec<Route>,
}

/// What the agent is doing, as a route condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteRole {
    Planner,
    Implementer,
    Reviewer,
    Chat,
}

impl RouteRole {
    pub fn as_str(self) -> &'static str {
        match self {
            RouteRole::Planner => "planner",
            RouteRole::Implementer => "implementer",
            RouteRole::Reviewer => "reviewer",
            RouteRole::Chat => "chat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardSize {
    Small,
    Medium,
    Large,
}

impl CardSize {
    pub fn as_str(self) -> &'static str {
        match self {
            CardSize::Small => "small",
            CardSize::Medium => "medium",
            CardSize::Large => "large",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardKind {
    Docs,
    Tests,
    Frontend,
    Research,
    Code,
}

impl CardKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CardKind::Docs => "docs",
            CardKind::Tests => "tests",
            CardKind::Frontend => "frontend",
            CardKind::Research => "research",
            CardKind::Code => "code",
        }
    }
}

/// One route: what to run, and when. Unset conditions match anything.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub name: String,
    /// The agent CLI kind.
    pub agent: AgentKind,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// `low`, `medium` or `high`.
    pub effort: Option<String>,
    #[serde(default)]
    pub when: RouteWhen,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RouteWhen {
    pub role: Option<RouteRole>,
    pub size: Option<CardSize>,
    pub kind: Option<CardKind>,
    /// Globs (as in a profile's `paths`) matched against the files the card touches.
    pub touches: Vec<String>,
    /// Matches from this attempt on (1-based).
    pub attempt: Option<u32>,
}

/// How the board shows this project's cards.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BoardConfig {
    /// Shown before a card's number: `HARN` makes `HARN-12`. Empty shows `#12`.
    pub prefix: String,
}

/// Near the Claude plan's usage limit, hold new work and finish what is
/// already running instead.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Whether the worker enters finish mode near the usage limit at all.
    pub finish_mode: bool,
    /// A window counts as "near the limit" once its utilization reaches this
    /// fraction (0-1), or the CLI itself says `allowed_warning`.
    pub finish_threshold: f64,
    /// Finish mode only kicks in if the window has at least this many
    /// minutes left before it resets; a reset moments away is not worth
    /// holding new work back for.
    pub finish_min_minutes_to_reset: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            finish_mode: true,
            finish_threshold: 0.8,
            finish_min_minutes_to_reset: 60,
        }
    }
}

/// `[cleanup]`: how soon an idle card gives its disk back.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cleanup {
    /// A card idle in Review or Failed this long loses its build folders.
    pub build_dirs_after_hours: u64,
    /// A card idle this long loses its worktree (the branch stays).
    pub worktree_after_days: u64,
    /// Extra folder names to delete with the build folders.
    pub build_dirs: Vec<String>,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self {
            build_dirs_after_hours: 6,
            worktree_after_days: 3,
            build_dirs: Vec::new(),
        }
    }
}

/// When the deploy starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeployWhen {
    /// After a successful push (or the merge, when pushing is off).
    Auto,
    /// Only from the board.
    #[default]
    Manual,
}

/// `[deploy]`: the project's own command to put the merged code live.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Deploy {
    /// Shell command, run in the repository root. Without it nothing deploys.
    pub command: Option<String>,
    pub when: DeployWhen,
    /// The command (and then the health check) is given this long in total.
    pub timeout_minutes: u64,
    /// Polled with `curl -fsS` after the command until it answers 2xx.
    pub health_url: Option<String>,
    /// Shell command run when the deploy fails.
    pub rollback: Option<String>,
    /// A stored environment whose secrets the command, rollback and health
    /// check get as env vars.
    pub environment: Option<String>,
}

impl Default for Deploy {
    fn default() -> Self {
        Self {
            command: None,
            when: DeployWhen::Manual,
            timeout_minutes: 10,
            health_url: None,
            rollback: None,
            environment: None,
        }
    }
}

/// `[tracker]`: import issues from an existing tracker into Backlog and
/// report back when a card lands. Linear is the only kind so far.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tracker {
    pub kind: String,
    /// The team key, such as `ENG`.
    pub team: String,
    /// Only issues in this project (by name).
    #[serde(default)]
    pub project: Option<String>,
    /// Only issues with this label.
    #[serde(default)]
    pub label: Option<String>,
    /// Move the issue to the done state when its card lands.
    #[serde(default)]
    pub done: bool,
    /// The name of the done state; the team's first completed state if unset.
    #[serde(default)]
    pub done_state: Option<String>,
}

/// `[triggers]`: sources that create Backlog cards on their own.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Triggers {
    pub github: GithubTrigger,
    pub slack: SlackTrigger,
}

/// `[triggers.slack]`: a message that mentions the bot in `channel` becomes a
/// Backlog card, and the thread gets the card's status changes. The bot
/// token lives in harn's home, never here.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlackTrigger {
    /// The channel id (`C123`). Empty means off.
    pub channel: String,
    /// Seconds between polls.
    pub poll_seconds: u64,
}

impl Default for SlackTrigger {
    fn default() -> Self {
        Self {
            channel: String::new(),
            poll_seconds: 15,
        }
    }
}

/// `[triggers.github]`: open issues with `label` become Backlog cards,
/// polled through `gh` (whatever it is logged into).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GithubTrigger {
    /// The issue label to import. Empty means off.
    pub label: String,
    /// Seconds between polls.
    pub poll_seconds: u64,
    /// A PR comment starting with `@harn ` becomes a change request.
    pub comments: bool,
    /// A failing CI on a PR sends the card back with the failure log.
    pub ci_fix: bool,
    /// How many times CI may send a card back.
    pub ci_fix_max: u32,
}

impl Default for GithubTrigger {
    fn default() -> Self {
        Self {
            label: String::new(),
            poll_seconds: 120,
            comments: false,
            ci_fix: false,
            ci_fix_max: 2,
        }
    }
}

/// Where the project brief lives unless `brief` says otherwise.
pub const DEFAULT_BRIEF: &str = "docs/brief.md";

/// A brief path is repo-relative and stays inside the repo.
pub fn valid_brief_path(p: &str) -> bool {
    let path = std::path::Path::new(p);
    !p.trim().is_empty() && !path.is_absolute() && !path.components().any(|c| c.as_os_str() == "..")
}

/// A card prefix: empty, or up to 10 letters and digits starting with a letter.
pub fn valid_prefix(p: &str) -> bool {
    p.is_empty()
        || (p.len() <= 10
            && p.starts_with(|c: char| c.is_ascii_alphabetic())
            && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// `[approvals]`: rules that hold autopilot's land or pull request step for
/// a person. All empty by default.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Approvals {
    /// Deploy environments that need approval (parsed, not enforced yet).
    pub deploy: Vec<String>,
    /// Globs matched against the files the card's branch changed.
    pub paths: Vec<String>,
    /// Hold a card whose cost is above this (USD). 0 means off.
    pub cost_usd: f64,
}

/// What the board does on its own for this project.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Autopilot {
    /// Cards the planner wrote, and their subtasks, go straight to Ready.
    pub queue: bool,
    /// The worker plans Backlog cards itself, one at a time and only when the
    /// queue runs dry, top of the Backlog first. Needs `queue`.
    pub plan: bool,
    /// What happens when a card passes: wait in Review for a person, merge
    /// on its own when the reviewer approved, or open a GitHub pull request.
    pub land: Land,
    /// After a merge, push the branch to the remote (`auto`), only when
    /// someone presses Push (`manual`), or never show it (`off`).
    pub push: Push,
    /// A standing goal the chat pursues on its own, refilling the backlog.
    /// Empty means no goal.
    pub goal: String,
    /// How often the goal fires, in minutes. 0 means off.
    pub goal_every_minutes: u64,
    /// A card waiting for answers takes the suggested ones after this many
    /// minutes. Absent means it waits for a person.
    pub answer_after_minutes: Option<u64>,
}

/// `[chat]`: how the project chat behaves.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatConfig {
    /// Whether the chat asks questions before it writes cards.
    pub ask: AskMode,
}

/// How much the chat asks before building: only when decisions would change
/// the plan (`auto`), always a round first, or never.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AskMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl AskMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AskMode::Auto => "auto",
            AskMode::Always => "always",
            AskMode::Never => "never",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Push {
    Auto,
    #[default]
    Manual,
    Off,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Land {
    #[default]
    Review,
    Merge,
    /// Pushes the branch and opens a pull request with `gh`, instead of
    /// merging locally.
    Pr,
}

fn valid_threshold(t: f64) -> bool {
    (0.0..=1.0).contains(&t)
}

/// Read-only tools for roles that look but do not edit.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Bash(git diff *)",
    "Bash(git log *)",
    "Bash(git show *)",
    "Bash(git status *)",
];

/// Profiles that exist without any config. A `[agents.<name>]` with the same
/// name replaces them.
pub fn builtin_profile(name: &str) -> Option<Profile> {
    let read_only = Some(READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect());
    match name {
        "reviewer" => Some(Profile {
            description: "Reads the diff after the checks pass; approves or sends it back".into(),
            prompt: "You are the reviewer. Another agent made the change on this branch and the \
                     checks already passed. Decide whether it does what the task asks, without \
                     bugs, following the repository rules. Ask for changes only for real \
                     problems: the task not done, a bug, a missing test for new behaviour, a \
                     broken rule. Style preferences are not real problems. You cannot edit files."
                .into(),
            permission_mode: Some("default".into()),
            allowed_tools: read_only,
            sandbox: Some(false),
            ..Profile::default()
        }),
        "planner" => Some(Profile {
            description: "Turns a rough card into a spec with a done criterion; splits big ones"
                .into(),
            prompt: "You are the planner (product manager). You turn a rough request into a task \
                     a coding agent can finish in one go: what to change, where (files and \
                     symbols), and how to tell it is done. You read the repository but do not \
                     edit it."
                .into(),
            permission_mode: Some("default".into()),
            allowed_tools: read_only,
            sandbox: Some(false),
            ..Profile::default()
        }),
        "verifier" => {
            let mut tools: Vec<String> = READ_ONLY_TOOLS.iter().map(|s| s.to_string()).collect();
            tools.extend([
                "Bash(curl *)".to_string(),
                "Bash(chromium --headless *)".to_string(),
                "Bash(google-chrome --headless *)".to_string(),
            ]);
            Some(Profile {
                description: "Walks the acceptance criteria against the running app".into(),
                prompt: "You are the verifier. The app is running and you check it against the \
                         card's acceptance criteria. You cannot edit files. Use curl or a \
                         headless browser to look at the app. Walk each criterion in turn, with \
                         evidence for each. End with one line: `VERIFY: ` followed by JSON \
                         {\"results\": [{\"criterion\": \"...\", \"pass\": true, \"evidence\": \"...\"}]}."
                    .into(),
                permission_mode: Some("default".into()),
                allowed_tools: Some(tools),
                sandbox: Some(false),
                ..Profile::default()
            })
        }
        _ => None,
    }
}

/// The `permission_mode` values the Amp adapter can deliver: `acceptEdits`
/// (Amp's own default in execute mode) and `bypassPermissions`
/// (`--dangerously-allow-all`).
pub const AMP_PERMISSION_MODES: [&str; 2] = ["acceptEdits", "bypassPermissions"];

/// Which agent CLI protocol `command` speaks: picks the [`crate::agent::Adapter`]
/// that builds its arguments and parses its output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    Agy,
    Amp,
    Cursor,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// The agent CLI. It must already be installed and logged in by the user.
    pub command: String,
    /// Which CLI protocol `command` speaks.
    pub kind: AgentKind,
    /// Passed as `--model` when set (claude, codex, agy; amp has no model flag).
    pub model: Option<String>,
    /// Reasoning effort: `low`, `medium` or `high`. Passed in the CLI's own
    /// way; ignored (with a note in the run log) where it has none.
    pub effort: Option<String>,
    /// Passed as `--permission-mode` (claude), or mapped to the CLI's own
    /// flag; for amp only `acceptEdits` and `bypassPermissions` are valid.
    pub permission_mode: String,
    /// Passed as `--allowedTools`.
    pub allowed_tools: Vec<String>,
    /// Extra arguments appended as-is.
    pub extra_args: Vec<String>,
    /// Extra environment variables set on the `claude` call, such as
    /// `ANTHROPIC_BASE_URL` to route a profile through a different
    /// Anthropic-compatible provider.
    pub env: BTreeMap<String, String>,
    /// When harn itself runs inside a Claude Code session, the parent's
    /// `CLAUDECODE` and `CLAUDE*` variables are removed from the agent's
    /// environment. Names listed here are kept anyway.
    pub keep_env: Vec<String>,
    /// Stop one agent call after this many minutes. 0 means never.
    pub timeout_minutes: u64,
    /// Stop it when it prints nothing for this many minutes (stuck). 0 means never.
    pub idle_minutes: u64,
    /// Run the agent's shell commands in Claude Code's sandbox: writes only in
    /// the card's worktree and the package caches, network only to the
    /// package registries. Sandboxed commands need no `allowed_tools` rule.
    /// When the sandbox cannot start, the agent runs with `allowed_tools`
    /// alone and the card says so.
    pub sandbox: bool,
    /// Who judges tool calls no allow rule covers: `"off"` (they are denied)
    /// or `"jev"` (TypeSafe AI's classifier via OpenRouter; the commands,
    /// project path and task text leave the machine). The API key is not
    /// read from harn.toml: use `OPENROUTER_API_KEY` or a file in harn's home.
    pub approver: Approver,
    /// The approver approves only when every score is at least this (0 to 1).
    pub approver_threshold: f64,
    /// A provider id (see `providers.rs`). When set and its key is stored in
    /// Settings, the agent process gets that provider's env vars, and no
    /// other provider's. Unset: no stored key is passed.
    pub provider: Option<String>,
    /// The env vars of `provider`, filled by the run from the stored key;
    /// not read from the file, and never printed.
    #[serde(skip)]
    pub provider_env: SecretEnv,
    /// The card's container, set by the run when `[env]` is configured; not
    /// read from the file. The agent then runs through `docker exec`.
    #[serde(skip)]
    pub container: Option<crate::container::Container>,
}

/// Environment variables holding a secret: `Debug` never shows the values.
#[derive(Clone, Default, PartialEq)]
pub struct SecretEnv(pub BTreeMap<String, String>);

impl std::fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&String> = self.0.keys().collect();
        write!(f, "SecretEnv({names:?})")
    }
}

impl AgentConfig {
    /// Sets `provider_env` from the stored key of `self.provider`; with no
    /// provider, or no key, it stays empty.
    pub fn load_provider_key(&mut self, reg: Option<&crate::projects::Registry>) {
        let key = self
            .provider
            .as_deref()
            .zip(reg)
            .and_then(|(id, r)| r.provider_key(id));
        self.provider_env = SecretEnv(crate::providers::env_for(
            self.provider.as_deref(),
            key.as_deref(),
        ));
    }
}

/// Which approver judges tool calls that no allow rule covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approver {
    #[default]
    Off,
    Jev,
}

impl Approver {
    pub fn as_str(self) -> &'static str {
        match self {
            Approver::Off => "off",
            Approver::Jev => "jev",
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            checks: vec![
                "cargo build".into(),
                "cargo clippy -- -D warnings".into(),
                "cargo test".into(),
            ],
            fixes: vec!["cargo fmt".into()],
            max_attempts: 3,
            agent: AgentConfig::default(),
            agents: BTreeMap::new(),
            review: ReviewConfig::default(),
            chat: ChatConfig::default(),
            verify: VerifyConfig::default(),
            max_cost_usd: 0.0,
            autopilot: Autopilot::default(),
            approvals: Approvals::default(),
            board: BoardConfig::default(),
            catalog: CatalogConfig::default(),
            retrieval: RetrievalConfig::default(),
            bench: BenchConfig::default(),
            memory: MemoryConfig::default(),
            models: ModelsConfig::default(),
            routing: RoutingConfig::default(),
            limits: Limits::default(),
            cleanup: Cleanup::default(),
            deploy: Deploy::default(),
            env: None,
            editor: None,
            terminal: None,
            tracker: None,
            triggers: Triggers::default(),
            role: None,
            local_allow: BTreeMap::new(),
            brief: DEFAULT_BRIEF.into(),
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            command: "claude".into(),
            kind: AgentKind::default(),
            model: None,
            effort: None,
            permission_mode: "acceptEdits".into(),
            allowed_tools: vec![
                "Bash(cargo *)".into(),
                "Bash(git status *)".into(),
                "Bash(git diff *)".into(),
                "Bash(git log *)".into(),
                "Bash(git show *)".into(),
                "Bash(git merge-tree *)".into(),
                "Bash(git rev-list *)".into(),
                "Bash(git merge-base *)".into(),
                "Bash(git branch --list *)".into(),
                "Bash(git ls-files *)".into(),
            ],
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            keep_env: Vec::new(),
            timeout_minutes: 45,
            idle_minutes: 10,
            sandbox: false,
            approver: Approver::Off,
            approver_threshold: 0.9,
            provider: None,
            provider_env: SecretEnv::default(),
            container: None,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let mut config: Self = toml::from_str(text).context("invalid harn.toml")?;
        if config.agent.command == "claude" {
            match config.agent.kind {
                AgentKind::Claude => {}
                AgentKind::Codex => config.agent.command = "codex".into(),
                AgentKind::Agy => config.agent.command = "agy".into(),
                AgentKind::Amp => config.agent.command = "amp".into(),
                AgentKind::Cursor => config.agent.command = "cursor-agent".into(),
            }
        }
        if config.agent.kind == AgentKind::Amp {
            anyhow::ensure!(
                AMP_PERMISSION_MODES.contains(&config.agent.permission_mode.as_str()),
                "agent.permission_mode \"{}\" is not supported by amp; use one of: {}",
                config.agent.permission_mode,
                AMP_PERMISSION_MODES.join(", ")
            );
        }
        if config.agent.kind == AgentKind::Cursor {
            check_cursor_mode("agent.permission_mode", &config.agent.permission_mode)?;
        }
        if let Some(r) = config
            .routing
            .routes
            .iter()
            .find(|r| r.agent == AgentKind::Cursor)
        {
            check_cursor_mode(
                &format!("agent.permission_mode (used by routing.routes.{})", r.name),
                &config.agent.permission_mode,
            )?;
        }
        if !valid_brief_path(&config.brief) {
            config.brief = DEFAULT_BRIEF.into();
        }
        anyhow::ensure!(config.max_attempts >= 1, "max_attempts must be at least 1");
        check_effort("agent.effort", &config.agent.effort)?;
        for (name, p) in &config.agents {
            check_effort(&format!("agents.{name}.effort"), &p.effort)?;
        }
        for (i, r) in config.routing.routes.iter().enumerate() {
            anyhow::ensure!(
                !r.name.trim().is_empty(),
                "routing.routes[{i}].name cannot be empty"
            );
            anyhow::ensure!(
                !config.routing.routes[..i].iter().any(|p| p.name == r.name),
                "routing.routes: duplicate route name \"{}\"",
                r.name
            );
            check_effort(&format!("routing.routes.{}.effort", r.name), &r.effort)?;
            anyhow::ensure!(
                r.when.attempt != Some(0),
                "routing.routes.{}.when.attempt must be at least 1",
                r.name
            );
        }
        anyhow::ensure!(
            valid_threshold(config.agent.approver_threshold),
            "agent.approver_threshold must be between 0 and 1"
        );
        anyhow::ensure!(
            config.memory.max_entries >= 1,
            "memory.max_entries must be at least 1"
        );
        anyhow::ensure!(
            config.deploy.timeout_minutes >= 1,
            "deploy.timeout_minutes must be at least 1"
        );
        if let Some(t) = &config.tracker {
            anyhow::ensure!(
                t.kind == "linear",
                "tracker.kind \"{}\" is not supported; only \"linear\" is",
                t.kind
            );
            anyhow::ensure!(!t.team.trim().is_empty(), "tracker.team cannot be empty");
        }
        if let Some(e) = &mut config.env {
            if let Some(a) = e.agent_home.take() {
                let a = a.trim();
                if !a.is_empty() {
                    let home = std::env::var("HOME").ok();
                    let a = expand_tilde(a, home.as_deref());
                    anyhow::ensure!(
                        Path::new(&a).is_absolute(),
                        "[env] agent_home \"{a}\" must be an absolute path (or start with ~/)"
                    );
                    e.agent_home = Some(a);
                }
            }
            anyhow::ensure!(
                valid_env_user(&e.user),
                "[env] user \"{}\" must be \"host\", \"root\" or \"<uid>:<gid>\"",
                e.user
            );
            if let Some(c) = e.cpus {
                anyhow::ensure!(c.is_finite() && c > 0.0, "[env] cpus must be above 0");
            }
            if let Some(m) = &e.memory {
                anyhow::ensure!(
                    valid_memory(m),
                    "[env] memory \"{m}\" must be a size like \"4g\" or \"512m\""
                );
            }
            if let Some(r) = &e.runtime {
                anyhow::ensure!(
                    !r.trim().is_empty() && !r.contains(char::is_whitespace),
                    "[env] runtime cannot be empty"
                );
            }
            anyhow::ensure!(e.pids_limit >= 1, "[env] pids_limit must be at least 1");
            anyhow::ensure!(
                NETWORK_MODES.contains(&e.network_mode()),
                "[env] network must be one of open, allowlist, none (got \"{}\")",
                e.network_mode()
            );
            for h in &e.allow_hosts {
                anyhow::ensure!(
                    valid_host(h),
                    "[env] allow_hosts \"{h}\" must be lowercase letters, digits, dots and dashes only (no scheme, port or wildcard)"
                );
            }
            let image = e.image.as_deref().is_some_and(|i| !i.trim().is_empty());
            let dev = match &e.devcontainer {
                Some(DevContainer::Enabled(b)) => *b,
                Some(DevContainer::Path(p)) => !p.trim().is_empty(),
                None => false,
            };
            anyhow::ensure!(
                image || dev,
                "[env] needs an `image` or a `devcontainer` (true or a path)"
            );
        }
        anyhow::ensure!(
            config.max_cost_usd >= 0.0,
            "max_cost_usd cannot be negative"
        );
        anyhow::ensure!(
            config.bench.max_cost_usd >= 0.0,
            "bench.max_cost_usd cannot be negative"
        );
        anyhow::ensure!(
            config
                .bench
                .suite
                .as_deref()
                .is_none_or(|s| !s.trim().is_empty()),
            "bench.suite cannot be empty"
        );
        anyhow::ensure!(
            config.bench.suite.is_some() || (!config.bench.gate && config.bench.every_hours == 0),
            "bench.gate and bench.every_hours need bench.suite"
        );
        anyhow::ensure!(config.bench.repeat >= 1, "bench.repeat must be at least 1");
        anyhow::ensure!(
            config.bench.repeat == 1 || config.bench.gate_mode == GateMode::NoRegression,
            "bench.repeat above 1 needs bench.gate_mode = \"no-regression\""
        );
        anyhow::ensure!(
            config.bench.gate_mode == GateMode::AllPass
                || (config.bench.gate && config.bench.suite.is_some()),
            "bench.gate_mode = \"no-regression\" needs bench.gate = true and bench.suite"
        );
        anyhow::ensure!(
            config.approvals.cost_usd >= 0.0,
            "approvals.cost_usd cannot be negative"
        );
        anyhow::ensure!(
            !config.autopilot.plan || config.autopilot.queue,
            "autopilot.plan = true needs autopilot.queue = true: planned cards would pile up in Backlog"
        );
        anyhow::ensure!(
            !matches!(config.autopilot.land, Land::Merge | Land::Pr) || config.review.enabled,
            "autopilot.land = \"merge\" or \"pr\" needs [review] enabled: harn lands only what the reviewer approved"
        );
        anyhow::ensure!(
            valid_prefix(&config.board.prefix),
            "board.prefix is up to 10 letters and digits, starting with a letter"
        );
        Ok(config)
    }

    /// Whether a run with this config can read untrusted content: it may
    /// fetch or search the web, or runs with `bypassPermissions`. Evaluate it
    /// on the config the card runs with (after [`Config::for_agent`]).
    pub fn reads_untrusted(&self) -> bool {
        self.agent.permission_mode == "bypassPermissions"
            || self
                .agent
                .allowed_tools
                .iter()
                .any(|r| r.starts_with("WebFetch") || r.starts_with("WebSearch"))
    }

    /// A profile by name: the file's, else a built-in one.
    pub fn profile(&self, name: &str) -> Option<Profile> {
        self.agents
            .get(name)
            .cloned()
            .or_else(|| builtin_profile(name))
    }

    /// Profile names usable for implementing tasks (the file's), plus the built-ins.
    pub fn profile_names(&self) -> Vec<(String, Profile)> {
        let mut out: Vec<(String, Profile)> = self
            .agents
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for b in ["planner", "reviewer"] {
            if !self.agents.contains_key(b) {
                out.push((b.into(), builtin_profile(b).unwrap()));
            }
        }
        out
    }

    /// This config with profile `name` applied: its model, tools and checks
    /// replace the base ones, and its prompt and skills become the role.
    pub fn for_agent(&self, name: &str) -> Result<Self> {
        let p = self
            .profile(name)
            .with_context(|| format!("unknown agent profile: {name}"))?;
        let mut c = self.clone();
        if p.model.is_some() {
            c.agent.model = p.model;
        }
        if p.effort.is_some() {
            c.agent.effort = p.effort;
        }
        if let Some(m) = p.permission_mode {
            c.agent.permission_mode = m;
        }
        if let Some(sb) = p.sandbox {
            c.agent.sandbox = sb;
        }
        if let Some(a) = p.approver {
            c.agent.approver = a;
        }
        if let Some(t) = p.approver_threshold {
            anyhow::ensure!(
                valid_threshold(t),
                "approver_threshold of profile {name} must be between 0 and 1"
            );
            c.agent.approver_threshold = t;
        }
        if let Some(t) = p.allowed_tools {
            c.agent.allowed_tools = t;
        }
        if let Some(more) = self.local_allow.get(name) {
            extend_unique(&mut c.agent.allowed_tools, more);
        }
        if let Some(ch) = p.checks {
            c.checks = ch;
        }
        if let Some(env) = p.env {
            c.agent.env.extend(env);
        }
        if let Some(id) = p.provider {
            anyhow::ensure!(
                crate::providers::get(&id).is_some(),
                "unknown provider {id} in profile {name}"
            );
            c.agent.provider = Some(id);
        }
        c.role = Some(Role {
            name: name.into(),
            prompt: p.prompt,
            skills: p.skills,
        });
        Ok(c)
    }

    /// Reads `harn.toml` from `dir`, or returns the defaults if it does not exist.
    /// Rules in [`LOCAL_ALLOW`] are added to the lists they name.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let mut c = match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| path.display().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        let local = dir.join(LOCAL_ALLOW);
        if let Ok(text) = std::fs::read_to_string(&local) {
            let l: LocalAllow =
                toml::from_str(&text).with_context(|| local.display().to_string())?;
            extend_unique(&mut c.agent.allowed_tools, &l.agent.allowed_tools);
            if let Some(e) = &mut c.env {
                let hosts: Vec<String> = l
                    .env
                    .allow_hosts
                    .into_iter()
                    .filter(|h| valid_host(h))
                    .collect();
                extend_unique(&mut e.allow_hosts, &hosts);
            }
            c.local_allow = l
                .agents
                .into_iter()
                .map(|(k, v)| (k, v.allowed_tools))
                .collect();
        }
        Ok(c)
    }
}

/// The settings the board edits as a form instead of raw toml.
#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Knobs {
    pub queue: bool,
    #[serde(default)]
    pub plan: bool,
    pub land: Land,
    #[serde(default)]
    pub push: Push,
    pub review: bool,
    pub max_cost_usd: f64,
    pub timeout_minutes: u64,
    pub idle_minutes: u64,
    /// The card prefix (`[board] prefix`); empty for `#12`.
    #[serde(default)]
    pub prefix: String,
    /// A standing goal the chat pursues on its own; empty for none.
    #[serde(default)]
    pub goal: String,
    /// How often the goal fires, in minutes. 0 means off.
    #[serde(default)]
    pub goal_every_minutes: u64,
    /// Whether the chat asks questions before building (`[chat] ask`).
    #[serde(default)]
    pub ask: AskMode,
}

impl Config {
    pub fn knobs(&self) -> Knobs {
        Knobs {
            queue: self.autopilot.queue,
            plan: self.autopilot.plan,
            land: self.autopilot.land,
            push: self.autopilot.push,
            review: self.review.enabled,
            max_cost_usd: self.max_cost_usd,
            timeout_minutes: self.agent.timeout_minutes,
            idle_minutes: self.agent.idle_minutes,
            prefix: self.board.prefix.clone(),
            goal: self.autopilot.goal.clone(),
            goal_every_minutes: self.autopilot.goal_every_minutes,
            ask: self.chat.ask,
        }
    }
}

/// Writes `k` into the text of a `harn.toml`, keeping everything else,
/// comments included. A value equal to its default is removed rather than
/// written, unless the file already had it. The result is validated.
pub fn set_knobs(text: &str, k: &Knobs) -> Result<String> {
    use toml_edit::{value, DocumentMut, Item};
    let mut doc: DocumentMut = text.parse().context("invalid harn.toml")?;
    let d = Config::default();
    let num = |n: f64| {
        if n.fract() == 0.0 && n.abs() < 1e15 {
            value(n as i64)
        } else {
            value(n)
        }
    };
    // Sets `key` in table `table` (None: the root), or removes it when it
    // equals the default and was not there.
    fn put(doc: &mut DocumentMut, table: Option<&str>, key: &str, v: Item, is_default: bool) {
        let t = match table {
            None => doc.as_table_mut(),
            Some(name) => {
                if !doc.contains_key(name) {
                    if is_default {
                        return;
                    }
                    doc[name] = toml_edit::table();
                }
                match doc[name].as_table_mut() {
                    Some(t) => t,
                    None => return,
                }
            }
        };
        if is_default && (table.is_none() || !t.contains_key(key)) {
            t.remove(key);
        } else {
            t[key] = v;
        }
    }
    put(
        &mut doc,
        None,
        "max_cost_usd",
        num(k.max_cost_usd),
        k.max_cost_usd == 0.0,
    );
    put(
        &mut doc,
        Some("autopilot"),
        "queue",
        value(k.queue),
        !k.queue,
    );
    put(&mut doc, Some("autopilot"), "plan", value(k.plan), !k.plan);
    let land = match k.land {
        Land::Review => "review",
        Land::Merge => "merge",
        Land::Pr => "pr",
    };
    put(
        &mut doc,
        Some("autopilot"),
        "land",
        value(land),
        k.land == Land::Review,
    );
    let push = match k.push {
        Push::Auto => "auto",
        Push::Manual => "manual",
        Push::Off => "off",
    };
    put(
        &mut doc,
        Some("autopilot"),
        "push",
        value(push),
        k.push == Push::Manual,
    );
    put(
        &mut doc,
        Some("review"),
        "enabled",
        value(k.review),
        !k.review,
    );
    put(
        &mut doc,
        Some("agent"),
        "timeout_minutes",
        value(k.timeout_minutes as i64),
        k.timeout_minutes == d.agent.timeout_minutes,
    );
    put(
        &mut doc,
        Some("agent"),
        "idle_minutes",
        value(k.idle_minutes as i64),
        k.idle_minutes == d.agent.idle_minutes,
    );
    put(
        &mut doc,
        Some("board"),
        "prefix",
        value(k.prefix.trim()),
        k.prefix.trim().is_empty(),
    );
    put(
        &mut doc,
        Some("autopilot"),
        "goal",
        value(k.goal.trim()),
        k.goal.trim().is_empty(),
    );
    put(
        &mut doc,
        Some("autopilot"),
        "goal_every_minutes",
        value(k.goal_every_minutes as i64),
        k.goal_every_minutes == 0,
    );
    put(
        &mut doc,
        Some("chat"),
        "ask",
        value(k.ask.as_str()),
        k.ask == AskMode::Auto,
    );
    let out = doc.to_string();
    Config::parse(&out)?;
    Ok(out)
}

/// Programs that run whatever they are given: allowing `Bash(bash *)` would
/// allow every command, so no rule is offered for them.
const RUNS_ANYTHING: &[&str] = &[
    "bash", "sh", "zsh", "fish", "dash", "eval", "exec", "source", ".", "sudo", "env", "xargs",
    "nohup", "time", "command", "builtin", "su", "doas",
];

/// Programs whose first argument is the actual command (`git commit`).
const SUBCOMMANDS: &[&str] = &[
    "git", "npm", "pnpm", "yarn", "bun", "npx", "cargo", "go", "docker", "uv", "pip", "python",
    "python3", "make", "gh", "kubectl",
];

/// The `allowed_tools` rule that would let a refused call through next time,
/// or None when the only such rule would allow anything at all.
pub fn suggest_rule(tool: &str, input: &serde_json::Value) -> Option<String> {
    match tool {
        "Bash" => {
            let cmd = input["command"].as_str()?.trim();
            let words: Vec<&str> = cmd.split_whitespace().take(2).collect();
            let first = *words.first()?;
            // A variable assignment or a path to run (`FOO=1 x`, `./x`) says nothing safe.
            if RUNS_ANYTHING.contains(&first) || first.contains('=') || first.contains('/') {
                return None;
            }
            let second = words.get(1).filter(|w| {
                SUBCOMMANDS.contains(&first)
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':')
                    && !w.starts_with('-')
            });
            Some(match second {
                Some(s) => format!("Bash({first} {s} *)"),
                None => format!("Bash({first} *)"),
            })
        }
        "WebFetch" => {
            let url = input["url"].as_str()?;
            let host = url.split("://").nth(1)?.split(['/', '?', '#']).next()?;
            (!host.is_empty()).then(|| format!("WebFetch(domain:{host})"))
        }
        "" => None,
        other => Some(other.to_string()),
    }
}

/// Adds `rule` to the `allowed_tools` of profile `agent` (or of `[agent]`,
/// the implementer's base, for None), keeping the rest of the file. A
/// profile's list starts from the base list when it had none.
pub fn allow_tool(text: &str, agent: Option<&str>, rule: &str) -> Result<String> {
    use toml_edit::{Array, DocumentMut, Item};
    let cfg = Config::parse(text)?;
    let mut doc: DocumentMut = text.parse().context("invalid harn.toml")?;
    let in_file = agent.filter(|a| {
        doc.get("agents")
            .and_then(|t| t.get(a))
            .is_some_and(|t| t.is_table_like())
    });
    if let Some(a) = agent {
        anyhow::ensure!(
            in_file.is_some() || builtin_profile(a).is_none(),
            "the built-in {a} only reads; give it tools by defining [agents.{a}] in harn.toml"
        );
    }
    let table = match in_file {
        Some(a) => doc["agents"][a]
            .as_table_like_mut()
            .context("agents entry is not a table")?,
        None => {
            if !doc.contains_key("agent") {
                doc["agent"] = toml_edit::table();
            }
            doc["agent"]
                .as_table_like_mut()
                .context("[agent] is not a table")?
        }
    };
    if table.get("allowed_tools").is_none() {
        let mut base = Array::new();
        for t in &cfg.agent.allowed_tools {
            base.push(t.as_str());
        }
        table.insert("allowed_tools", Item::Value(base.into()));
    }
    let list = table
        .get_mut("allowed_tools")
        .and_then(|i| i.as_array_mut())
        .context("allowed_tools is not a list")?;
    if !list.iter().any(|v| v.as_str() == Some(rule)) {
        list.push(rule);
    }
    let out = doc.to_string();
    Config::parse(&out)?;
    Ok(out)
}

/// Adds `rule` to [`LOCAL_ALLOW`] under `root`, for profile `agent` (or the
/// base `[agent]` for None). harn.toml is not touched.
pub fn allow_local(root: &Path, agent: Option<&str>, rule: &str) -> Result<()> {
    use toml_edit::{Array, DocumentMut, Item};
    let cfg = Config::load(root)?;
    if let Some(a) = agent {
        anyhow::ensure!(
            cfg.agents.contains_key(a) || builtin_profile(a).is_none(),
            "the built-in {a} only reads; give it tools by defining [agents.{a}] in harn.toml"
        );
    }
    crate::git::exclude_harn_dir(root)?;
    let path = root.join(LOCAL_ALLOW);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        "# Tool rules allowed from the board. Local to this checkout, not committed;\n\
         # added to the allowed_tools in harn.toml.\n"
            .into()
    });
    let mut doc: DocumentMut = text.parse().context("invalid .harn/allow.toml")?;
    let table = match agent {
        Some(a) => {
            if !doc.contains_key("agents") {
                let mut t = toml_edit::Table::new();
                t.set_implicit(true);
                doc["agents"] = Item::Table(t);
            }
            let agents = doc["agents"]
                .as_table_like_mut()
                .context("agents is not a table")?;
            if agents.get(a).is_none() {
                agents.insert(a, toml_edit::table());
            }
            agents
                .get_mut(a)
                .and_then(|i| i.as_table_like_mut())
                .context("agents entry is not a table")?
        }
        None => {
            if !doc.contains_key("agent") {
                doc["agent"] = toml_edit::table();
            }
            doc["agent"]
                .as_table_like_mut()
                .context("[agent] is not a table")?
        }
    };
    if table.get("allowed_tools").is_none() {
        table.insert("allowed_tools", Item::Value(Array::new().into()));
    }
    let list = table
        .get_mut("allowed_tools")
        .and_then(|i| i.as_array_mut())
        .context("allowed_tools is not a list")?;
    if !list.iter().any(|v| v.as_str() == Some(rule)) {
        list.push(rule);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, doc.to_string())?;
    Ok(())
}

/// Adds `host` to `[env] allow_hosts` in [`LOCAL_ALLOW`] under `root`.
/// harn.toml is not touched.
pub fn allow_host_local(root: &Path, host: &str) -> Result<()> {
    use toml_edit::{Array, DocumentMut, Item};
    anyhow::ensure!(
        valid_host(host),
        "\"{host}\" is not a host name: lowercase letters, digits, dots and dashes only"
    );
    crate::git::exclude_harn_dir(root)?;
    let path = root.join(LOCAL_ALLOW);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut doc: DocumentMut = text.parse().context("invalid .harn/allow.toml")?;
    if !doc.contains_key("env") {
        doc["env"] = toml_edit::table();
    }
    let table = doc["env"]
        .as_table_like_mut()
        .context("[env] is not a table")?;
    if table.get("allow_hosts").is_none() {
        table.insert("allow_hosts", Item::Value(Array::new().into()));
    }
    let list = table
        .get_mut("allow_hosts")
        .and_then(|i| i.as_array_mut())
        .context("allow_hosts is not a list")?;
    if !list.iter().any(|v| v.as_str() == Some(host)) {
        list.push(host);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, doc.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn env_network_and_hosts_are_checked() {
        let ok = Config::parse(
            "[env]\nimage = \"i\"\nnetwork = \"allowlist\"\nallow_hosts = [\"a-b.example.com\"]\n",
        )
        .unwrap();
        assert_eq!(ok.env.unwrap().network_mode(), "allowlist");
        let open = Config::parse("[env]\nimage = \"i\"\n").unwrap();
        assert_eq!(open.env.unwrap().network_mode(), "open");
        assert!(Config::parse("[env]\nimage = \"i\"\nnetwork = \"wide\"\n").is_err());
        for bad in ["https://x.com", "x.com:443", "*.x.com", "X.com", ""] {
            let t = format!("[env]\nimage = \"i\"\nallow_hosts = [\"{bad}\"]\n");
            assert!(Config::parse(&t).is_err(), "{bad}");
        }
    }

    #[test]
    fn allow_host_local_is_local_and_merged_only_with_an_env() {
        let repo = crate::git::tests::temp_repo();
        let r = repo.path();
        std::fs::write(
            r.join(FILE_NAME),
            "[env]\nimage = \"i\"\nallow_hosts = [\"a.com\"]\n",
        )
        .unwrap();
        allow_host_local(r, "b.com").unwrap();
        allow_host_local(r, "b.com").unwrap();
        assert!(allow_host_local(r, "https://c.com").is_err());
        let text = std::fs::read_to_string(r.join(LOCAL_ALLOW)).unwrap();
        assert!(
            text.contains("[env]") && text.contains("allow_hosts"),
            "{text}"
        );
        let c = Config::load(r).unwrap();
        assert_eq!(c.env.unwrap().allow_hosts, ["a.com", "b.com"]);
        std::fs::write(r.join(FILE_NAME), "checks = []\n").unwrap();
        assert!(Config::load(r).unwrap().env.is_none());
    }

    #[test]
    fn answer_after_minutes_parses_and_defaults_to_none() {
        let c = Config::parse("[autopilot]\nanswer_after_minutes = 30\n").unwrap();
        assert_eq!(c.autopilot.answer_after_minutes, Some(30));
        assert_eq!(
            Config::parse("").unwrap().autopilot.answer_after_minutes,
            None
        );
    }

    #[test]
    fn github_trigger_parses_defaults_off_and_rejects_unknown_keys() {
        let off = Config::parse("").unwrap().triggers.github;
        assert_eq!(off.label, "");
        assert_eq!(off.poll_seconds, 120);
        let on = Config::parse("[triggers.github]\nlabel = \"harn\"\npoll_seconds = 30")
            .unwrap()
            .triggers
            .github;
        assert_eq!(on.label, "harn");
        assert_eq!(on.poll_seconds, 30);
        assert!(Config::parse("[triggers.github]\nlabell = \"x\"").is_err());
        assert!(Config::parse("[triggers]\nslack = true").is_err());
        let c = Config::parse("[triggers.slack]\nchannel = \"C1\"").unwrap();
        assert_eq!(c.triggers.slack.channel, "C1");
        assert_eq!(c.triggers.slack.poll_seconds, 15);
        assert!(Config::parse("[triggers.slack]\nchanel = \"C1\"").is_err());
    }

    #[test]
    fn chat_ask_parses_each_value_and_defaults_to_auto() {
        assert_eq!(Config::default().chat.ask, AskMode::Auto);
        assert_eq!(Config::parse("[chat]\n").unwrap().chat.ask, AskMode::Auto);
        for (v, m) in [
            ("auto", AskMode::Auto),
            ("always", AskMode::Always),
            ("never", AskMode::Never),
        ] {
            let c = Config::parse(&format!("[chat]\nask = \"{v}\"\n")).unwrap();
            assert_eq!(c.chat.ask, m);
            assert_eq!(c.knobs().ask, m);
        }
        let e = format!(
            "{:#}",
            Config::parse("[chat]\nask = \"sometimes\"\n").unwrap_err()
        );
        assert!(
            e.contains("auto") && e.contains("always") && e.contains("never"),
            "{e}"
        );
    }

    #[test]
    fn approvals_parse_default_empty_and_reject_negative_cost() {
        let c = Config::parse(
            "[approvals]\ndeploy = [\"prod\"]\npaths = [\"migrations/**\"]\ncost_usd = 5.5\n",
        )
        .unwrap();
        assert_eq!(c.approvals.deploy, vec!["prod"]);
        assert_eq!(c.approvals.paths, vec!["migrations/**"]);
        assert_eq!(c.approvals.cost_usd, 5.5);
        assert_eq!(Config::parse("").unwrap().approvals, Approvals::default());
        assert!(Config::parse("[approvals]\ncost_usd = -1\n").is_err());
    }

    #[test]
    fn routing_routes_parse_in_order() {
        let c = Config::parse(
            r#"
[[routing.routes]]
name = "cheap"
agent = "claude"
model = "haiku"
effort = "low"
when = { role = "planner", size = "small", kind = "docs", touches = ["docs/**"], attempt = 2 }

[[routing.routes]]
name = "other"
agent = "codex"
provider = "openai"
"#,
        )
        .unwrap();
        let r = &c.routing.routes;
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].name, "cheap");
        assert_eq!(r[0].when.role, Some(RouteRole::Planner));
        assert_eq!(r[0].when.size, Some(CardSize::Small));
        assert_eq!(r[0].when.kind, Some(CardKind::Docs));
        assert_eq!(r[0].when.touches, vec!["docs/**".to_string()]);
        assert_eq!(r[0].when.attempt, Some(2));
        assert_eq!(r[1].agent, AgentKind::Codex);
        assert_eq!(r[1].provider.as_deref(), Some("openai"));
        assert_eq!(r[1].when, RouteWhen::default());
        assert!(Config::parse("").unwrap().routing.routes.is_empty());
    }

    #[test]
    fn routing_rejects_bad_values_and_names_them() {
        let route =
            |extra: &str| format!("[[routing.routes]]\nname = \"r\"\nagent = \"claude\"\n{extra}");
        for (extra, needle) in [
            ("bogus = 1", "bogus"),
            ("when = { role = \"boss\" }", "boss"),
            ("when = { size = \"huge\" }", "huge"),
            ("when = { kind = \"art\" }", "art"),
            ("when = { color = \"red\" }", "color"),
            ("when = { attempt = 0 }", "attempt"),
            ("effort = \"max\"", "effort"),
        ] {
            let err = format!("{:#}", Config::parse(&route(extra)).unwrap_err());
            assert!(err.contains(needle), "{extra}: {err}");
        }
        let err =
            Config::parse("[[routing.routes]]\nname = \"r\"\nagent = \"gemini\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("gemini"));
        let err = Config::parse("[[routing.routes]]\nagent = \"claude\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("name"));
        let dup = format!("{}{}", route(""), route(""));
        assert!(format!("{:#}", Config::parse(&dup).unwrap_err()).contains("duplicate"));
    }

    #[test]
    fn memory_defaults_and_parses() {
        let d = Config::parse("").unwrap().memory;
        assert!(d.enabled);
        assert_eq!(d.max_entries, crate::memory::MAX_ENTRIES);
        let c = Config::parse("[memory]\nenabled = false\nmax_entries = 5\n")
            .unwrap()
            .memory;
        assert!(!c.enabled);
        assert_eq!(c.max_entries, 5);
        assert!(Config::parse("[memory]\nmax_entries = 0\n").is_err());
    }

    #[test]
    fn retrieval_defaults_and_parses() {
        let d = Config::parse("").unwrap().retrieval;
        assert!(d.enabled);
        assert_eq!((d.max_bytes, d.max_files), (24 * 1024, 8));
        let c = Config::parse("[retrieval]\nenabled = false\nmax_bytes = 100\nmax_files = 2\n")
            .unwrap()
            .retrieval;
        assert!(!c.enabled);
        assert_eq!((c.max_bytes, c.max_files), (100, 2));
    }

    #[test]
    fn brief_defaults_and_rejects_unsafe_paths() {
        assert_eq!(super::Config::parse("").unwrap().brief, "docs/brief.md");
        let c = super::Config::parse("brief = \"notes/brief.md\"").unwrap();
        assert_eq!(c.brief, "notes/brief.md");
        for bad in ["/etc/passwd", "../x.md", "a/../../x.md"] {
            let c = super::Config::parse(&format!("brief = \"{bad}\"")).unwrap();
            assert_eq!(c.brief, "docs/brief.md", "{bad}");
        }
    }

    #[test]
    fn default_allow_list_has_read_only_git_and_nothing_that_writes() {
        let tools = AgentConfig::default().allowed_tools;
        for r in [
            "Bash(git log *)",
            "Bash(git show *)",
            "Bash(git merge-tree *)",
            "Bash(git rev-list *)",
            "Bash(git merge-base *)",
            "Bash(git branch --list *)",
            "Bash(git ls-files *)",
        ] {
            assert!(tools.contains(&r.to_string()), "{r}");
        }
        for r in &tools {
            for bad in [
                "Bash(git *)",
                "git push",
                "git commit",
                "git reset",
                "git rebase",
            ] {
                assert!(!r.contains(bad), "{r}");
            }
        }
    }

    use super::*;

    #[test]
    fn approver_defaults_off_with_threshold_point_nine() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.agent.approver, Approver::Off);
        assert_eq!(c.agent.approver_threshold, 0.9);
    }

    #[test]
    fn approver_profile_overrides_the_base() {
        let c = Config::parse(
            "[agent]\napprover = \"jev\"\napprover_threshold = 0.8\n\
             [agents.a]\napprover = \"off\"\n[agents.b]\napprover_threshold = 0.95\n",
        )
        .unwrap();
        assert_eq!(c.agent.approver, Approver::Jev);
        let a = c.for_agent("a").unwrap();
        assert_eq!(a.agent.approver, Approver::Off);
        assert_eq!(a.agent.approver_threshold, 0.8);
        let b = c.for_agent("b").unwrap();
        assert_eq!(b.agent.approver, Approver::Jev);
        assert_eq!(b.agent.approver_threshold, 0.95);
    }

    #[test]
    fn approver_rejects_invalid_values() {
        assert!(Config::parse("[agent]\napprover = \"maybe\"\n").is_err());
        assert!(Config::parse("[agent]\napprover_threshold = 1.5\n").is_err());
        assert!(Config::parse("[agent]\napprover_key = \"x\"\n").is_err());
        let c = Config::parse("[agents.a]\napprover_threshold = -1.0\n").unwrap();
        assert!(c.for_agent("a").is_err());
    }

    #[test]
    fn local_allow_rules_add_to_harn_toml() {
        let repo = crate::git::tests::temp_repo();
        let r = repo.path();
        std::fs::write(
            r.join(FILE_NAME),
            "[agent]\nallowed_tools = [\"Bash(cargo *)\"]\n[agents.web]\nallowed_tools = [\"Bash(pnpm *)\"]\n",
        )
        .unwrap();
        let before = std::fs::read_to_string(r.join(FILE_NAME)).unwrap();
        allow_local(r, None, "Bash(which *)").unwrap();
        allow_local(r, None, "Bash(which *)").unwrap();
        allow_local(r, Some("web"), "Bash(node *)").unwrap();
        assert!(allow_local(r, Some("reviewer"), "Edit").is_err());
        // harn.toml is untouched and git does not see the local file.
        assert_eq!(std::fs::read_to_string(r.join(FILE_NAME)).unwrap(), before);
        assert_eq!(
            crate::git::git(r, &["status", "--porcelain"]).unwrap(),
            "?? harn.toml"
        );
        let c = Config::load(r).unwrap();
        assert_eq!(c.agent.allowed_tools, ["Bash(cargo *)", "Bash(which *)"]);
        assert_eq!(
            c.for_agent("web").unwrap().agent.allowed_tools,
            ["Bash(pnpm *)", "Bash(node *)"]
        );
    }

    #[test]
    fn reads_untrusted_follows_web_rules_and_bypass() {
        let repo = crate::git::tests::temp_repo();
        let r = repo.path();
        std::fs::write(
            r.join(FILE_NAME),
            "[agent]\nallowed_tools = [\"Bash(cargo *)\"]\n\
             [agents.fetch]\nallowed_tools = [\"Bash(cargo *)\", \"WebFetch\"]\n\
             [agents.search]\nallowed_tools = [\"WebSearch\"]\n\
             [agents.local]\nallowed_tools = [\"Bash(cargo *)\"]\n\
             [agents.yolo]\npermission_mode = \"bypassPermissions\"\n",
        )
        .unwrap();
        let c = Config::load(r).unwrap();
        assert!(!c.reads_untrusted());
        assert!(c.for_agent("fetch").unwrap().reads_untrusted());
        assert!(c.for_agent("search").unwrap().reads_untrusted());
        assert!(c.for_agent("yolo").unwrap().reads_untrusted());
        assert!(!c.for_agent("local").unwrap().reads_untrusted());
        // A rule only in .harn/allow.toml counts, for its own profile only.
        allow_local(r, Some("local"), "WebSearch").unwrap();
        let c = Config::load(r).unwrap();
        assert!(c.for_agent("local").unwrap().reads_untrusted());
        assert!(!c.reads_untrusted());
    }

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn effort_is_checked_and_a_profile_overrides_the_agent() {
        let c = Config::parse(
            "[agent]\neffort = \"low\"\n[agents.a]\neffort = \"high\"\n[agents.b]\ndescription = \"x\"\n",
        )
        .unwrap();
        assert_eq!(c.agent.effort.as_deref(), Some("low"));
        assert_eq!(
            c.for_agent("a").unwrap().agent.effort.as_deref(),
            Some("high")
        );
        assert_eq!(
            c.for_agent("b").unwrap().agent.effort.as_deref(),
            Some("low")
        );
        let e = Config::parse("[agent]\neffort = \"max\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("agent.effort"));
        let e = Config::parse("[agents.a]\neffort = \"x\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("agents.a.effort"));
    }

    #[test]
    fn catalog_overrides_models_per_kind_and_rejects_unknown_keys() {
        let c = Config::parse("[catalog.codex]\nmodels = [\"m1\", \"m2\"]\n").unwrap();
        assert_eq!(
            c.catalog.models(AgentKind::Codex),
            Some(&["m1".to_string(), "m2".to_string()][..])
        );
        assert_eq!(c.catalog.models(AgentKind::Claude), None);
        assert!(Config::parse("[catalog.codex]\nmodel = [\"m\"]\n").is_err());
        let c = Config::parse("[catalog.agy]\nmodels = [\"m\"]\n").unwrap();
        assert_eq!(
            c.catalog.models(AgentKind::Agy),
            Some(&["m".to_string()][..])
        );
        assert!(Config::parse("[catalog.gemini]\nmodels = [\"m\"]\n").is_err());
    }

    #[test]
    fn cursor_kind_command_catalog_and_permission_modes() {
        let c = Config::parse("[agent]\nkind = \"cursor\"\n").unwrap();
        assert_eq!(c.agent.kind, AgentKind::Cursor);
        assert_eq!(c.agent.command, "cursor-agent");
        let c = Config::parse("[agent]\nkind = \"cursor\"\ncommand = \"/opt/ca\"\n").unwrap();
        assert_eq!(c.agent.command, "/opt/ca");
        assert_eq!(
            serde_json::to_string(&AgentKind::Cursor).unwrap(),
            "\"cursor\""
        );

        let c = Config::parse("[catalog.cursor]\nmodels = [\"m\"]\n").unwrap();
        assert_eq!(
            c.catalog.models(AgentKind::Cursor),
            Some(&["m".to_string()][..])
        );

        for mode in ["acceptEdits", "bypassPermissions", "default", "plan"] {
            let t = format!("[agent]\nkind = \"cursor\"\npermission_mode = \"{mode}\"\n");
            Config::parse(&t).unwrap();
        }
        for mode in ["auto", "nonsense"] {
            let t = format!("[agent]\nkind = \"cursor\"\npermission_mode = \"{mode}\"\n");
            let e = format!("{:#}", Config::parse(&t).unwrap_err());
            assert!(
                e.contains("agent.permission_mode")
                    && e.contains("acceptEdits, bypassPermissions, default, plan"),
                "{e}"
            );
        }
        // The default `acceptEdits` and a Claude agent with `auto` stay valid.
        Config::parse("[agent]\npermission_mode = \"auto\"\n").unwrap();
        // A route that uses cursor is held to the same modes.
        let route = "[[routing.routes]]\nname = \"c\"\nagent = \"cursor\"\n";
        Config::parse(route).unwrap();
        let e =
            Config::parse(&format!("[agent]\npermission_mode = \"auto\"\n{route}")).unwrap_err();
        assert!(format!("{e:#}").contains("routing.routes.c"), "{e:#}");
    }

    #[test]
    fn defaults_are_cargo_checks_and_three_attempts() {
        let c = Config::default();
        assert_eq!(c.max_attempts, 3);
        assert_eq!(c.checks[1], "cargo clippy -- -D warnings");
        assert_eq!(c.fixes, vec!["cargo fmt"]);
        assert_eq!(c.agent.command, "claude");
        assert_eq!(c.agent.kind, AgentKind::Claude);
    }

    #[test]
    fn amp_kind_sets_command_and_checks_permission_mode() {
        let c = Config::parse("[agent]\nkind = \"amp\"\n").unwrap();
        assert_eq!(c.agent.kind, AgentKind::Amp);
        assert_eq!(c.agent.command, "amp");
        let c = Config::parse("[agent]\nkind = \"amp\"\ncommand = \"/opt/amp\"\n").unwrap();
        assert_eq!(c.agent.command, "/opt/amp");
        for m in AMP_PERMISSION_MODES {
            Config::parse(&format!(
                "[agent]\nkind = \"amp\"\npermission_mode = \"{m}\"\n"
            ))
            .unwrap();
        }
        let e = Config::parse("[agent]\nkind = \"amp\"\npermission_mode = \"plan\"\n").unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("\"plan\"") && e.contains("acceptEdits"), "{e}");
        let c = Config::parse("[catalog.amp]\nmodels = [\"m\"]\n").unwrap();
        assert_eq!(
            c.catalog.models(AgentKind::Amp),
            Some(&["m".to_string()][..])
        );
    }

    #[test]
    fn agent_kind_parses_from_toml() {
        let c = Config::parse("[agent]\nkind = \"codex\"\n").unwrap();
        assert_eq!(c.agent.kind, AgentKind::Codex);
        assert_eq!(c.agent.command, "codex");

        let c = Config::parse("[agent]\nkind = \"agy\"\n").unwrap();
        assert_eq!(c.agent.kind, AgentKind::Agy);
        assert_eq!(c.agent.command, "agy");

        let c = Config::parse("[agent]\nkind = \"agy\"\ncommand = \"/opt/agy\"\n").unwrap();
        assert_eq!(c.agent.kind, AgentKind::Agy);
        assert_eq!(c.agent.command, "/opt/agy");
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = Config::parse("checks = [\"make test\"]\n[agent]\nmodel = \"sonnet\"\n").unwrap();
        assert_eq!(c.checks, vec!["make test"]);
        assert_eq!(c.max_attempts, 3);
        assert_eq!(c.agent.model.as_deref(), Some("sonnet"));
        assert_eq!(c.agent.command, "claude");
    }

    #[test]
    fn env_is_optional_and_needs_an_image_or_a_devcontainer() {
        assert!(Config::parse("").unwrap().env.is_none());
        let c = Config::parse("[env]\nimage = \"img:1\"\ncache = [\"/c\"]").unwrap();
        let e = c.env.unwrap();
        assert_eq!(e.image.as_deref(), Some("img:1"));
        assert_eq!(e.cache, ["/c"]);
        let c = Config::parse("[env]\ndevcontainer = true").unwrap();
        assert_eq!(
            c.env.unwrap().devcontainer,
            Some(DevContainer::Enabled(true))
        );
        let c = Config::parse("[env]\ndevcontainer = \"dc/x.json\"").unwrap();
        assert_eq!(
            c.env.unwrap().devcontainer,
            Some(DevContainer::Path("dc/x.json".into()))
        );
        let err = Config::parse("[env]\nservices = \"c.yml\"").unwrap_err();
        assert!(format!("{err:#}").contains("image"), "{err:#}");
        assert!(Config::parse("[env]\ndevcontainer = false").is_err());
    }

    #[test]
    fn agent_home_parses_expands_and_checks() {
        let home = std::env::var("HOME").unwrap();
        let c = Config::parse("[env]\nimage = 'i'\nagent_home = '~/.claude'").unwrap();
        let e = c.env.unwrap();
        assert_eq!(e.agent_home, Some(format!("{home}/.claude")));
        assert_eq!(e.agent_home_mode, AgentHomeMode::Rw);
        let c = Config::parse("[env]\nimage = 'i'\nagent_home = '/h/c'\nagent_home_mode = 'ro'")
            .unwrap();
        let e = c.env.unwrap();
        assert_eq!(e.agent_home.as_deref(), Some("/h/c"));
        assert_eq!(e.agent_home_mode, AgentHomeMode::Ro);
        assert!(Config::parse("[env]\nimage = 'i'\nagent_home_mode = 'read'").is_err());
        let err = Config::parse("[env]\nimage = 'i'\nagent_home = 'rel/dir'").unwrap_err();
        assert!(format!("{err:#}").contains("agent_home"), "{err:#}");
        let c = Config::parse("[env]\nimage = 'i'\nagent_home = ''").unwrap();
        assert_eq!(c.env.unwrap().agent_home, None);
    }

    #[test]
    fn env_hardening_keys_are_validated_and_default() {
        let p = |t: &str| Config::parse(&format!("[env]\nimage = 'i'\n{t}"));
        let e = p("").unwrap().env.unwrap();
        assert_eq!((e.user.as_str(), e.pids_limit), ("host", 512));
        assert!(e.cpus.is_none() && e.memory.is_none() && e.runtime.is_none());
        for u in ["host", "root", "1000:1000"] {
            assert!(p(&format!("user = '{u}'")).is_ok(), "{u}");
        }
        for u in ["bob", "1000", "1000:", "-1:0"] {
            assert!(p(&format!("user = '{u}'")).is_err(), "{u}");
        }
        assert_eq!(p("cpus = 2.0").unwrap().env.unwrap().cpus, Some(2.0));
        assert!(p("cpus = -1").is_err());
        assert!(p("cpus = 0").is_err());
        assert!(p("memory = '4g'").is_ok() && p("memory = '512m'").is_ok());
        assert!(p("memory = 'lots'").is_err());
        assert!(p("pids_limit = 0").is_err());
        assert_eq!(p("pids_limit = 64").unwrap().env.unwrap().pids_limit, 64);
        assert_eq!(
            p("runtime = 'runsc'")
                .unwrap()
                .env
                .unwrap()
                .runtime
                .as_deref(),
            Some("runsc")
        );
    }

    #[test]
    fn rejects_unknown_keys_and_zero_attempts() {
        assert!(Config::parse("chekcs = []").is_err());
        assert!(Config::parse("max_attempts = 0").is_err());
    }

    #[test]
    fn limits_default_to_finish_mode_on_at_80_percent_with_an_hour_floor() {
        let c = Config::default();
        assert!(c.limits.finish_mode);
        assert_eq!(c.limits.finish_threshold, 0.8);
        assert_eq!(c.limits.finish_min_minutes_to_reset, 60);
    }

    #[test]
    fn limits_section_overrides_the_defaults() {
        let c = Config::parse(
            "[limits]\nfinish_mode = false\nfinish_threshold = 0.5\nfinish_min_minutes_to_reset = 15\n",
        )
        .unwrap();
        assert!(!c.limits.finish_mode);
        assert_eq!(c.limits.finish_threshold, 0.5);
        assert_eq!(c.limits.finish_min_minutes_to_reset, 15);
    }

    #[test]
    fn cleanup_defaults_and_parsing() {
        let c = Config::default();
        assert_eq!(c.cleanup.build_dirs_after_hours, 6);
        assert_eq!(c.cleanup.worktree_after_days, 3);
        assert!(c.cleanup.build_dirs.is_empty());
        let c = Config::parse(
            "[cleanup]\nbuild_dirs_after_hours = 1\nworktree_after_days = 7\nbuild_dirs = [\"out\"]\n",
        )
        .unwrap();
        assert_eq!(c.cleanup.build_dirs_after_hours, 1);
        assert_eq!(c.cleanup.worktree_after_days, 7);
        assert_eq!(c.cleanup.build_dirs, vec!["out".to_string()]);
    }

    #[test]
    fn suggests_a_rule_for_a_refused_call() {
        let bash = |c: &str| suggest_rule("Bash", &serde_json::json!({ "command": c }));
        assert_eq!(
            bash("cargo build 2>&1 | tail -50").as_deref(),
            Some("Bash(cargo build *)")
        );
        assert_eq!(
            bash("git commit -m x").as_deref(),
            Some("Bash(git commit *)")
        );
        assert_eq!(bash("git -C x log").as_deref(), Some("Bash(git *)"));
        assert_eq!(bash("which cargo").as_deref(), Some("Bash(which *)"));
        assert_eq!(bash("bash -lc 'which cargo'"), None);
        assert_eq!(bash("FOO=1 make"), None);
        assert_eq!(bash("./run.sh"), None);
        let fetch = serde_json::json!({ "url": "https://docs.rs/serde/latest" });
        assert_eq!(
            suggest_rule("WebFetch", &fetch).as_deref(),
            Some("WebFetch(domain:docs.rs)")
        );
        assert_eq!(
            suggest_rule("Write", &serde_json::json!({})).as_deref(),
            Some("Write")
        );
    }

    #[test]
    fn allows_a_tool_in_the_base_or_a_profile() {
        let text = "# keep me\n[agent]\nallowed_tools = [\"Bash(cargo *)\"]\n\n[agents.web]\ndescription = \"web\"\n";
        let out = allow_tool(text, None, "Bash(which *)").unwrap();
        assert!(out.contains("# keep me"));
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.agent.allowed_tools, ["Bash(cargo *)", "Bash(which *)"]);
        // Again: no duplicate.
        assert_eq!(allow_tool(&out, None, "Bash(which *)").unwrap(), out);

        let out = allow_tool(text, Some("web"), "Bash(pnpm test *)").unwrap();
        let c = Config::parse(&out).unwrap();
        assert_eq!(
            c.profile("web").unwrap().allowed_tools.unwrap(),
            ["Bash(cargo *)", "Bash(pnpm test *)"]
        );
        assert_eq!(c.agent.allowed_tools, ["Bash(cargo *)"]);

        // No file section and not built in: the base list, like the implementer.
        let out = allow_tool("", Some("implementer"), "Edit").unwrap();
        let mut want = Config::default().agent.allowed_tools;
        want.push("Edit".into());
        assert_eq!(Config::parse(&out).unwrap().agent.allowed_tools, want);
        assert!(allow_tool(text, Some("reviewer"), "Edit").is_err());
    }

    #[test]
    fn writes_knobs_and_keeps_comments() {
        let text = "# done means\nchecks = [\"make\"]\n\n[agent]\nmodel = \"sonnet\" # cheap\n";
        let c = Config::parse(text).unwrap();
        let mut k = c.knobs();
        assert_eq!(
            set_knobs(text, &k).unwrap(),
            text,
            "defaults change nothing"
        );
        k.max_cost_usd = 3.0;
        k.queue = true;
        k.review = true;
        k.land = Land::Merge;
        k.push = Push::Auto;
        k.ask = AskMode::Never;
        k.idle_minutes = 5;
        let out = set_knobs(text, &k).unwrap();
        assert!(out.starts_with("# done means\n"));
        assert!(out.contains("model = \"sonnet\" # cheap"));
        assert!(out.contains("max_cost_usd = 3\n"));
        assert!(out.contains("push = \"auto\""));
        assert!(out.contains("[chat]\nask = \"never\""));
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.knobs(), k);
        let mut back = k.clone();
        back.ask = AskMode::Auto;
        // Already in the file, so it is kept at its default rather than removed.
        assert!(set_knobs(&out, &back).unwrap().contains("ask = \"auto\""));
        // Back to no cap removes the line; merge without review is refused.
        k.max_cost_usd = 0.0;
        assert!(!set_knobs(&out, &k).unwrap().contains("max_cost_usd"));
        k.review = false;
        assert!(set_knobs(&out, &k).is_err());
        k.review = true;
        k.plan = true;
        let out = set_knobs(&out, &k).unwrap();
        assert!(out.contains("plan = true"));
        // Planning on its own without queueing is refused.
        k.queue = false;
        assert!(set_knobs(&out, &k).is_err());
    }

    #[test]
    fn sets_the_card_prefix() {
        let mut k = Config::default().knobs();
        assert_eq!(k.prefix, "");
        k.prefix = "HARN".into();
        let out = set_knobs("", &k).unwrap();
        assert!(out.contains("[board]\nprefix = \"HARN\""), "{out}");
        assert_eq!(Config::parse(&out).unwrap().board.prefix, "HARN");
        for bad in ["1AB", "A-B", "TOOLONGPREFIX"] {
            k.prefix = bad.into();
            assert!(set_knobs("", &k).is_err(), "{bad}");
        }
        k.prefix = String::new();
        assert!(!set_knobs(&out, &k).unwrap().contains("HARN"));
    }

    #[test]
    fn deploy_defaults_and_parsing() {
        let d = Config::default().deploy;
        assert_eq!(d.command, None);
        assert_eq!(d.when, DeployWhen::Manual);
        assert_eq!(d.timeout_minutes, 10);
        let c = Config::parse(
            "[deploy]\ncommand = \"./ship.sh\"\nwhen = \"auto\"\ntimeout_minutes = 3\n\
             health_url = \"http://localhost:1/up\"\nrollback = \"./back.sh\"",
        )
        .unwrap();
        assert_eq!(c.deploy.command.as_deref(), Some("./ship.sh"));
        assert_eq!(c.deploy.when, DeployWhen::Auto);
        assert_eq!(c.deploy.timeout_minutes, 3);
        assert_eq!(
            c.deploy.health_url.as_deref(),
            Some("http://localhost:1/up")
        );
        assert_eq!(c.deploy.rollback.as_deref(), Some("./back.sh"));
        let c = Config::parse("[deploy]\ncommand = \"x\"").unwrap();
        assert_eq!(c.deploy.when, DeployWhen::Manual);
    }

    #[test]
    fn deploy_rejects_bad_when_unknown_keys_and_zero_timeout() {
        assert!(Config::parse("[deploy]\nwhen = \"sometimes\"").is_err());
        assert!(Config::parse("[deploy]\nbogus = 1").is_err());
        assert!(Config::parse("[models]\nbogus = \"x\"").is_err());
        assert_eq!(Config::parse("").unwrap().models, ModelsConfig::default());
        let m = Config::parse("[models]\nlight = \"haiku\"\nheavy = \"opus\"")
            .unwrap()
            .models;
        assert_eq!(m.light.as_deref(), Some("haiku"));
        assert_eq!(m.standard, None);
        assert_eq!(m.heavy.as_deref(), Some("opus"));
        let all =
            Config::parse("[models]\nlight = \"a\"\nstandard = \"b\"\nheavy = \"c\"").unwrap();
        assert_eq!(all.models.standard.as_deref(), Some("b"));
        assert!(Config::parse("[deploy]\ntimeout_minutes = 0").is_err());
    }

    #[test]
    fn autopilot_plan_needs_queue() {
        assert!(Config::parse("[autopilot]\nplan = true").is_err());
        let c = Config::parse("[autopilot]\nqueue = true\nplan = true").unwrap();
        assert!(c.autopilot.plan);
        assert!(!Config::default().autopilot.plan);
    }

    #[test]
    fn verify_is_off_by_default_and_parses() {
        let c = Config::parse("").unwrap();
        assert!(!c.verify.enabled());
        assert_eq!(c.verify.ready_timeout_seconds, 60);
        assert_eq!(c.verify.agent, "verifier");
        let c =
            Config::parse("[verify]\nstart = \"npm start\"\nready_timeout_seconds = 5\n").unwrap();
        assert!(c.verify.enabled());
        assert_eq!(c.verify.start.as_deref(), Some("npm start"));
        assert_eq!(c.verify.ready_timeout_seconds, 5);
        let c = Config::parse("[verify]\nurl = \"http://x/\"\nagent = \"qa\"").unwrap();
        assert!(c.verify.enabled() && c.verify.agent == "qa");
        assert!(Config::parse("[verify]\nbogus = 1").is_err());
    }

    #[test]
    fn the_verifier_profile_cannot_edit() {
        let c = Config::parse("").unwrap().for_agent("verifier").unwrap();
        let t = &c.agent.allowed_tools;
        assert!(t.iter().any(|x| x == "Bash(curl *)"));
        assert!(!t
            .iter()
            .any(|x| x.starts_with("Edit") || x.starts_with("Write")));
        assert!(c.role.unwrap().prompt.contains("VERIFY:"));
    }

    #[test]
    fn autopilot_merges_only_with_review() {
        assert!(Config::parse("[autopilot]\nland = \"merge\"").is_err());
        let c =
            Config::parse("[autopilot]\nqueue = true\nland = \"merge\"\n[review]\nenabled = true")
                .unwrap();
        assert!(c.autopilot.queue);
        assert_eq!(c.autopilot.land, Land::Merge);
        assert_eq!(Config::default().autopilot.land, Land::Review);
        assert_eq!(Config::default().agent.idle_minutes, 10);
    }

    #[test]
    fn autopilot_opens_a_pull_request_only_with_review() {
        assert!(Config::parse("[autopilot]\nland = \"pr\"").is_err());
        let c = Config::parse("[autopilot]\nqueue = true\nland = \"pr\"\n[review]\nenabled = true")
            .unwrap();
        assert!(c.autopilot.queue);
        assert_eq!(c.autopilot.land, Land::Pr);
    }

    #[test]
    fn profiles_override_the_base_agent() {
        let c = Config::parse(
            "checks = [\"make test\"]\n[agent]\nmodel = \"sonnet\"\n\
             [agent.env]\nFOO = \"base\"\nKEEP = \"kept\"\n\
             [agents.web]\ndescription = \"frontend\"\nprompt = \"Use the design tokens.\"\n\
             checks = [\"npm test\"]\nskills = [\"docs/web.md\"]\n\
             [agents.web.env]\nFOO = \"override\"\n\
             [review]\nenabled = true\n",
        )
        .unwrap();
        assert!(c.review.enabled);
        assert_eq!(c.review.agent, "reviewer");
        let web = c.for_agent("web").unwrap();
        assert_eq!(web.checks, vec!["npm test"]);
        assert_eq!(
            web.agent.env.get("FOO").map(String::as_str),
            Some("override")
        );
        assert_eq!(web.agent.env.get("KEEP").map(String::as_str), Some("kept"));
        assert_eq!(
            web.agent.model.as_deref(),
            Some("sonnet"),
            "kept from [agent]"
        );
        let role = web.role.unwrap();
        assert_eq!(role.name, "web");
        assert_eq!(role.skills, vec!["docs/web.md"]);
        let rev = c.for_agent("reviewer").unwrap();
        assert_eq!(rev.agent.permission_mode, "default");
        assert!(rev.agent.allowed_tools.iter().all(|t| !t.contains("cargo")));
        assert_eq!(rev.checks, vec!["make test"]);
        assert!(c.for_agent("nope").is_err());
        let names: Vec<String> = c.profile_names().into_iter().map(|p| p.0).collect();
        assert_eq!(names, vec!["web", "planner", "reviewer"]);
        assert_eq!(c.agents["web"].paths, Vec::<String>::new());
    }

    #[test]
    fn bench_defaults_parse_and_reject_bad_values() {
        let d = Config::parse("").unwrap().bench;
        assert_eq!(d, BenchConfig::default());
        assert_eq!(d.suite, None);
        assert!(!d.gate);
        assert_eq!(d.every_hours, 0);
        assert_eq!(d.max_cost_usd, 0.0);
        let c = Config::parse(
            "[bench]\nsuite = \"bench\"\ngate = true\nevery_hours = 24\nmax_cost_usd = 5.5\n",
        )
        .unwrap();
        assert_eq!(c.bench.suite.as_deref(), Some("bench"));
        assert!(c.bench.gate);
        assert_eq!(c.bench.every_hours, 24);
        assert_eq!(c.bench.max_cost_usd, 5.5);
        assert!(Config::parse("[bench]\nsuite = \"b\"\nmax_cost_usd = -1\n").is_err());
        assert!(Config::parse("[bench]\nsuite = \"b\"\nevery_hours = -1\n").is_err());
        assert!(Config::parse("[bench]\nsuite = \"b\"\nbogus = 1\n").is_err());
        assert!(Config::parse("[bench]\nsuite = \" \"\n").is_err());
        assert!(Config::parse("[bench]\ngate = true\n").is_err());
        assert!(Config::parse("[bench]\nevery_hours = 2\n").is_err());
    }

    #[test]
    fn bench_gate_mode_and_repeat() {
        let d = Config::parse("").unwrap().bench;
        assert_eq!((d.gate_mode, d.repeat), (GateMode::AllPass, 1));
        let c = Config::parse(
            "[bench]\nsuite = \"b\"\ngate = true\ngate_mode = \"no-regression\"\nrepeat = 3\n",
        )
        .unwrap();
        assert_eq!(
            (c.bench.gate_mode, c.bench.repeat),
            (GateMode::NoRegression, 3)
        );
        for bad in [
            "suite = \"b\"\ngate = true\ngate_mode = \"sometimes\"",
            "suite = \"b\"\ngate = true\nrepeat = 0",
            "gate = true\ngate_mode = \"no-regression\"",
            "suite = \"b\"\ngate_mode = \"no-regression\"",
            "suite = \"b\"\ngate = true\ngate_mode = \"all-pass\"\nrepeat = 3",
        ] {
            assert!(
                Config::parse(&format!("[bench]\n{bad}\n")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = std::env::temp_dir().join("harn-config-missing");
        assert_eq!(Config::load(&dir).unwrap(), Config::default());
    }
}
