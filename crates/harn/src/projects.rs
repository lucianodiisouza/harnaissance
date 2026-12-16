//! The projects `harn serve` manages: git repositories registered by path in
//! `<home>/projects.json`, plus server settings in `<home>/settings.json`.
//! `<home>` is `$HARN_HOME`, or `~/.harn`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, bail, Context, Result};
use postgres::{Client, NoTls};
use serde::{Deserialize, Serialize};

use crate::slug::slugify;

/// The schema `Backend::Postgres` creates on every connection
/// (`CREATE TABLE IF NOT EXISTS`), kept in sync with
/// `packaging/postgres/schema.sql`.
const SCHEMA: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/postgres/schema.sql"
));

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// The group this project belongs to, if any. A project belongs to at
    /// most one group.
    #[serde(default)]
    pub group_id: Option<String>,
}

/// A product that spans several separate git repos (not a monorepo):
/// a name, an optional non-git parent folder, and the shared context files
/// (e.g. `HANDOFF.md`) agents working on its member projects should read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub name: String,
    pub root: Option<PathBuf>,
    pub context_files: Vec<String>,
}

/// Context files looked for under a group's `root`, kept when present.
const DEFAULT_CONTEXT_FILES: &[&str] = &["CLAUDE.md", "HANDOFF.md", "AGENTS.md"];

fn default_context_files(root: Option<&Path>) -> Vec<String> {
    let Some(root) = root else {
        return Vec::new();
    };
    DEFAULT_CONTEXT_FILES
        .iter()
        .filter(|f| root.join(f).exists())
        .map(|f| f.to_string())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Agents running at the same time, across all projects.
    pub max_parallel: u32,
    /// The worker starts no new card once agents spent this much (USD) in
    /// the last 24 hours, across all projects. 0 means no limit.
    pub daily_budget_usd: f64,
    /// The worker starts no new card while the disk holding the projects has
    /// less than this many GB free. 0 turns the guard off.
    pub min_free_gb: f64,
    /// Whether a card reaching Review or Failed sends a Web Push
    /// notification to every subscribed browser.
    pub notifications_enabled: bool,
    /// How `harn serve`'s HTTP API authenticates requests.
    pub auth: AuthSettings,
    /// Whether a daily digest push goes out across every project.
    pub digest_enabled: bool,
    /// The local hour (0-23) past which the daily digest is sent.
    pub digest_hour: u8,
    /// Whether card runs may fall back to the host when the sandbox or
    /// container cannot start.
    pub isolation: Isolation,
}

/// `Settings::isolation`: how strictly card runs must be isolated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Isolation {
    /// Run on the host when the sandbox or container cannot start.
    #[default]
    #[serde(rename = "best-effort")]
    BestEffort,
    /// A card fails unless it runs in a container or a working sandbox.
    #[serde(rename = "required")]
    Required,
}

impl Isolation {
    pub fn as_str(self) -> &'static str {
        match self {
            Isolation::BestEffort => "best-effort",
            Isolation::Required => "required",
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_parallel: 2,
            daily_budget_usd: 0.0,
            min_free_gb: 10.0,
            notifications_enabled: true,
            auth: AuthSettings::default(),
            digest_enabled: false,
            digest_hour: 8,
            isolation: Isolation::BestEffort,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// No authentication: today's default, for loopback/dev use.
    #[default]
    Off,
    /// A single admin username/password, with server-side sessions.
    Password,
    /// Trusts an authenticating reverse proxy (Tailscale, Cloudflare
    /// Access) in front of `harn serve`: an identity header is accepted
    /// only from a trusted proxy IP, per [`ProxySettings`].
    Proxy,
    /// Login through an OpenID Connect identity provider (Google,
    /// Authentik, Keycloak, ...), per [`OidcSettings`]. The password login
    /// stays available alongside it as the break-glass admin path.
    Oidc,
}

/// Config for `AuthMode::Oidc`. The client secret is never stored here:
/// it is read from the environment variable or the 0600 file named below.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OidcSettings {
    /// The provider's issuer URL; `/.well-known/openid-configuration` is
    /// fetched from it.
    pub issuer: String,
    pub client_id: String,
    /// Name of an environment variable holding the client secret.
    pub client_secret_env: Option<String>,
    /// Path of a file (mode 0600) holding the client secret.
    pub client_secret_file: Option<String>,
    /// Where the provider sends the browser back: this server's public
    /// `/api/auth/oidc/callback` URL.
    pub redirect_url: String,
    /// Exact email addresses allowed to log in.
    pub allowed_emails: Vec<String>,
    /// Email domains (`example.com`) whose every address may log in.
    pub allowed_domains: Vec<String>,
}

/// Config for `AuthMode::Proxy`: which header carries the authenticated
/// user, which proxy IPs may set it, and (for Cloudflare Access) how to
/// verify its JWT rather than trusting the header's claims unchecked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxySettings {
    /// The header the proxy sets with the authenticated user's identity,
    /// e.g. `Tailscale-User-Login` or `X-Forwarded-User`.
    pub header: String,
    /// IPs or CIDRs (e.g. `100.64.0.0/10`, `127.0.0.1`) allowed to set
    /// `header`; a request from any other address is unauthenticated.
    pub trusted_proxies: Vec<String>,
    /// Cloudflare Access team domain (e.g. `myteam.cloudflareaccess.com`).
    /// Set together with `cloudflare_audience` to also verify the
    /// `Cf-Access-Jwt-Assertion` header's JWT against Cloudflare's
    /// published JWKS, instead of trusting `header` alone.
    pub cloudflare_team_domain: Option<String>,
    /// The Access application's audience (AUD) tag, required to verify the
    /// JWT once `cloudflare_team_domain` is set.
    pub cloudflare_audience: Option<String>,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            header: "X-Forwarded-User".into(),
            trusted_proxies: Vec::new(),
            cloudflare_team_domain: None,
            cloudflare_audience: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthSettings {
    pub mode: AuthMode,
    /// When true, login is blocked until the admin account has an active
    /// (confirmed) TOTP factor; see `serve::App::auth_login`.
    pub require_totp: bool,
    /// How long a session cookie lasts after login.
    pub session_hours: u64,
    /// Config for `AuthMode::Proxy`.
    pub proxy: ProxySettings,
    /// Config for `AuthMode::Oidc`.
    pub oidc: OidcSettings,
    /// "Sign in with GitHub", on top of the password login above. The
    /// client id and secret are not here: see [`crate::github::client_id`].
    pub github: GithubAuthSettings,
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            mode: AuthMode::Off,
            require_totp: false,
            session_hours: 24 * 7,
            proxy: ProxySettings::default(),
            oidc: OidcSettings::default(),
            github: GithubAuthSettings::default(),
        }
    }
}

/// The non-secret half of `[auth.github]`: who is allowed in, and where this
/// server is reachable at (to build the OAuth callback URL). The client id
/// and secret live outside settings.json, in an env var or a 0600 file under
/// `home` (see [`crate::github`]), so they are never written to disk in
/// plain settings or shipped to the browser.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GithubAuthSettings {
    /// GitHub usernames (case-insensitive) let in regardless of org/team.
    pub allowed_users: Vec<String>,
    /// If set, a user must belong to this GitHub org.
    pub allowed_org: String,
    /// If set (with `allowed_org`), a user must also belong to this team
    /// (its slug) within that org.
    pub allowed_team: String,
    /// This server's own base URL, e.g. `https://harn.example.com`, used to
    /// build the OAuth callback URL registered with the GitHub app.
    pub base_url: String,
}

/// One charge in `~/.harn/spend.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spend {
    pub ts: u64,
    pub project: String,
    /// `run`, `plan` or `chat`.
    pub what: String,
    pub usd: f64,
}

const DAY_MS: u64 = 24 * 3600 * 1000;

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("HARN_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    base.join(".harn")
}

/// Where `Registry` keeps projects, settings and spend: local JSON/JSONL
/// files under `home`, or a Postgres database when `DATABASE_URL` is set.
/// `paused`/`set_paused` always use `home`: that is a local worker flag, not
/// registry state shared across a hosted deployment.
pub(crate) enum Backend {
    File,
    Postgres(Box<Mutex<Client>>),
}

pub struct Registry {
    home: PathBuf,
    pub(crate) backend: Backend,
}

impl Registry {
    /// Local files under `home`, or Postgres when `DATABASE_URL` is set and
    /// reachable; falls back to local files (with a message on stderr) if
    /// the database is configured but connecting fails, so a bad
    /// `DATABASE_URL` cannot take `harn serve` down entirely.
    pub fn new(home: PathBuf) -> Self {
        let url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|u| !u.trim().is_empty());
        match Self::try_connect(home.clone(), url.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "harn: could not use DATABASE_URL, falling back to local files under {}: {e:#}",
                    home.display()
                );
                Self {
                    home,
                    backend: Backend::File,
                }
            }
        }
    }

    /// Builds a registry explicitly: Postgres when `database_url` is
    /// `Some`, local files otherwise. Used by tests so they can pick a
    /// backend without touching the process-wide `DATABASE_URL` env var.
    pub fn try_connect(home: PathBuf, database_url: Option<&str>) -> Result<Self> {
        let backend = match database_url {
            Some(url) => {
                let mut client =
                    Client::connect(url, NoTls).with_context(|| format!("connecting to {url}"))?;
                client.batch_execute(SCHEMA)?;
                Backend::Postgres(Box::new(Mutex::new(client)))
            }
            None => Backend::File,
        };
        Ok(Self { home, backend })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn list(&self) -> Result<Vec<Project>> {
        match &self.backend {
            Backend::File => read_json(&self.home.join("projects.json")),
            Backend::Postgres(client) => {
                let rows = client.lock().unwrap().query(
                    "SELECT id, name, path, group_id FROM projects ORDER BY id",
                    &[],
                )?;
                Ok(rows
                    .into_iter()
                    .map(|r| Project {
                        id: r.get(0),
                        name: r.get(1),
                        path: PathBuf::from(r.get::<_, String>(2)),
                        group_id: r.get(3),
                    })
                    .collect())
            }
        }
    }

    pub fn get(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.list()?.into_iter().find(|p| p.id == id))
    }

    /// Registers the git repository containing `path`. The id is a slug of
    /// `name` (default: the folder name), made unique.
    pub fn add(&self, path: &Path, name: Option<&str>) -> Result<Project> {
        let root = crate::git::repo_root(path)
            .with_context(|| format!("{} is not inside a git repository", path.display()))?;
        let all = self.list()?;
        if let Some(p) = all.iter().find(|p| p.path == root) {
            bail!("{} is already registered as {}", root.display(), p.id);
        }
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                root.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "project".into())
            });
        let base = slugify(&name);
        let mut id = base.clone();
        let mut n = 1;
        while all.iter().any(|p| p.id == id) || id == "all" {
            n += 1;
            id = format!("{base}-{n}");
        }
        let p = Project {
            id,
            name,
            path: root,
            group_id: None,
        };
        match &self.backend {
            Backend::File => {
                let mut all = all;
                all.push(p.clone());
                write_json(&self.home.join("projects.json"), &all)?;
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "INSERT INTO projects (id, name, path) VALUES ($1, $2, $3)",
                    &[&p.id, &p.name, &p.path.to_string_lossy().into_owned()],
                )?;
            }
        }
        Ok(p)
    }

    /// Forgets a project. Its repository and `.harn/` stay as they are.
    pub fn remove(&self, id: &str) -> Result<bool> {
        match &self.backend {
            Backend::File => {
                let mut all = self.list()?;
                let before = all.len();
                all.retain(|p| p.id != id);
                if all.len() == before {
                    return Ok(false);
                }
                write_json(&self.home.join("projects.json"), &all)?;
                self.remove_secrets_file(id);
                Ok(true)
            }
            Backend::Postgres(client) => {
                let n = client
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM projects WHERE id = $1", &[&id])?;
                Ok(n > 0)
            }
        }
    }

    // ---- groups -------------------------------------------------------

    pub fn list_groups(&self) -> Result<Vec<Group>> {
        match &self.backend {
            Backend::File => read_json(&self.home.join("groups.json")),
            Backend::Postgres(client) => {
                let rows = client.lock().unwrap().query(
                    "SELECT id, name, root, context_files FROM groups ORDER BY id",
                    &[],
                )?;
                Ok(rows
                    .into_iter()
                    .map(|r| {
                        let root: Option<String> = r.get(2);
                        let context_files: String = r.get(3);
                        Group {
                            id: r.get(0),
                            name: r.get(1),
                            root: root.map(PathBuf::from),
                            context_files: serde_json::from_str(&context_files).unwrap_or_default(),
                        }
                    })
                    .collect())
            }
        }
    }

    pub fn get_group(&self, id: &str) -> Result<Option<Group>> {
        Ok(self.list_groups()?.into_iter().find(|g| g.id == id))
    }

    /// Registers a group from an optional non-git parent folder and the ids
    /// of projects already on the board. Each id must exist and not
    /// already belong to another group.
    pub fn add_group(
        &self,
        name: &str,
        root: Option<&Path>,
        project_ids: &[String],
    ) -> Result<Group> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a group name is required");
        }
        let all = self.list()?;
        for id in project_ids {
            let p = all
                .iter()
                .find(|p| &p.id == id)
                .ok_or_else(|| anyhow!("no such project: {id}"))?;
            if let Some(g) = &p.group_id {
                bail!("{id} is already in group {g}");
            }
        }
        let groups = self.list_groups()?;
        let base = slugify(name);
        let mut id = base.clone();
        let mut n = 1;
        while groups.iter().any(|g| g.id == id) {
            n += 1;
            id = format!("{base}-{n}");
        }
        let g = Group {
            id,
            name: name.to_string(),
            root: root.map(Path::to_path_buf),
            context_files: default_context_files(root),
        };
        match &self.backend {
            Backend::File => {
                let mut groups = groups;
                groups.push(g.clone());
                write_json(&self.home.join("groups.json"), &groups)?;
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "INSERT INTO groups (id, name, root, context_files) VALUES ($1, $2, $3, $4)",
                    &[
                        &g.id,
                        &g.name,
                        &g.root.as_ref().map(|r| r.to_string_lossy().into_owned()),
                        &serde_json::to_string(&g.context_files)?,
                    ],
                )?;
            }
        }
        for pid in project_ids {
            self.set_project_group(pid, Some(&g.id))?;
        }
        Ok(g)
    }

    /// Renames a group, changes its root, or changes its context files.
    /// `None` leaves a field unchanged.
    pub fn update_group(
        &self,
        id: &str,
        name: Option<&str>,
        root: Option<Option<&Path>>,
        context_files: Option<Vec<String>>,
    ) -> Result<Group> {
        let mut groups = self.list_groups()?;
        let g = groups
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or_else(|| anyhow!("no such group: {id}"))?;
        if let Some(name) = name {
            let name = name.trim();
            if name.is_empty() {
                bail!("a group name is required");
            }
            g.name = name.to_string();
        }
        if let Some(root) = root {
            g.root = root.map(Path::to_path_buf);
        }
        if let Some(cf) = context_files {
            g.context_files = cf;
        }
        let g = g.clone();
        match &self.backend {
            Backend::File => write_json(&self.home.join("groups.json"), &groups)?,
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "UPDATE groups SET name = $2, root = $3, context_files = $4 WHERE id = $1",
                    &[
                        &g.id,
                        &g.name,
                        &g.root.as_ref().map(|r| r.to_string_lossy().into_owned()),
                        &serde_json::to_string(&g.context_files)?,
                    ],
                )?;
            }
        }
        Ok(g)
    }

    /// Forgets a group. Clears `group_id` on every member; the projects
    /// themselves stay registered.
    pub fn remove_group(&self, id: &str) -> Result<bool> {
        for p in self.list()? {
            if p.group_id.as_deref() == Some(id) {
                self.set_project_group(&p.id, None)?;
            }
        }
        match &self.backend {
            Backend::File => {
                let mut groups = self.list_groups()?;
                let before = groups.len();
                groups.retain(|g| g.id != id);
                if groups.len() == before {
                    return Ok(false);
                }
                write_json(&self.home.join("groups.json"), &groups)?;
                Ok(true)
            }
            Backend::Postgres(client) => {
                let n = client
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM groups WHERE id = $1", &[&id])?;
                Ok(n > 0)
            }
        }
    }

    /// Moves a single existing project into `group_id`, or out of its group
    /// when `None`. Rejects moving a project already in a different group.
    pub fn set_project_group(&self, project_id: &str, group_id: Option<&str>) -> Result<Project> {
        if let Some(gid) = group_id {
            let all = self.list()?;
            let p = all
                .iter()
                .find(|p| p.id == project_id)
                .ok_or_else(|| anyhow!("no such project: {project_id}"))?;
            if let Some(existing) = &p.group_id {
                if existing != gid {
                    bail!("{project_id} is already in group {existing}");
                }
            }
            if self.get_group(gid)?.is_none() {
                bail!("no such group: {gid}");
            }
        }
        match &self.backend {
            Backend::File => {
                let mut all = self.list()?;
                let p = all
                    .iter_mut()
                    .find(|p| p.id == project_id)
                    .ok_or_else(|| anyhow!("no such project: {project_id}"))?;
                p.group_id = group_id.map(String::from);
                write_json(&self.home.join("projects.json"), &all)?;
                Ok(all.into_iter().find(|p| p.id == project_id).unwrap())
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "UPDATE projects SET group_id = $2 WHERE id = $1",
                    &[&project_id, &group_id],
                )?;
                self.get(project_id)?
                    .ok_or_else(|| anyhow!("no such project: {project_id}"))
            }
        }
    }

    /// Like [`spent_since_day_before`](Self::spent_since_day_before), but
    /// only over spend attributed to `project_ids`: for a group's combined
    /// 24-hour spend.
    pub fn spent_since_day_before_by(&self, project_ids: &[String], now: u64) -> Result<f64> {
        if project_ids.is_empty() {
            return Ok(0.0);
        }
        match &self.backend {
            Backend::File => {
                let text = match std::fs::read_to_string(self.home.join("spend.jsonl")) {
                    Ok(t) => t,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0.0),
                    Err(e) => return Err(e.into()),
                };
                Ok(text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Spend>(l).ok())
                    .filter(|s| s.ts + DAY_MS > now && project_ids.contains(&s.project))
                    .map(|s| s.usd)
                    .sum())
            }
            Backend::Postgres(client) => {
                let since = now.saturating_sub(DAY_MS) as i64;
                let row = client.lock().unwrap().query_one(
                    "SELECT COALESCE(SUM(usd), 0) FROM spend WHERE ts > $1 AND project = ANY($2)",
                    &[&since, &project_ids],
                )?;
                Ok(row.get(0))
            }
        }
    }

    pub fn settings(&self) -> Result<Settings> {
        match &self.backend {
            Backend::File => {
                let path = self.home.join("settings.json");
                if !path.exists() {
                    return Ok(Settings::default());
                }
                read_json(&path)
            }
            Backend::Postgres(client) => {
                let row = client.lock().unwrap().query_opt(
                    "SELECT max_parallel, daily_budget_usd, auth_mode, require_totp, session_hours, proxy_settings, oidc_settings, notifications_enabled, digest_enabled, digest_hour, \
                     github_allowed_users, github_allowed_org, github_allowed_team, github_base_url, min_free_gb, isolation \
                     FROM settings WHERE id = 1",
                    &[],
                )?;
                Ok(match row {
                    Some(r) => Settings {
                        max_parallel: r.get::<_, i32>(0) as u32,
                        daily_budget_usd: r.get(1),
                        min_free_gb: r.get(14),
                        notifications_enabled: r.get(7),
                        auth: AuthSettings {
                            mode: match r.get::<_, String>(2).as_str() {
                                "password" => AuthMode::Password,
                                "proxy" => AuthMode::Proxy,
                                "oidc" => AuthMode::Oidc,
                                _ => AuthMode::Off,
                            },
                            require_totp: r.get(3),
                            session_hours: r.get::<_, i64>(4) as u64,
                            proxy: serde_json::from_str(&r.get::<_, String>(5)).unwrap_or_default(),
                            oidc: serde_json::from_str(&r.get::<_, String>(6)).unwrap_or_default(),
                            github: GithubAuthSettings {
                                allowed_users: r.get(10),
                                allowed_org: r.get(11),
                                allowed_team: r.get(12),
                                base_url: r.get(13),
                            },
                        },
                        digest_enabled: r.get(8),
                        digest_hour: r.get::<_, i16>(9) as u8,
                        isolation: match r.get::<_, String>(15).as_str() {
                            "required" => Isolation::Required,
                            _ => Isolation::BestEffort,
                        },
                    },
                    None => Settings::default(),
                })
            }
        }
    }

    pub fn save_settings(&self, s: &Settings) -> Result<()> {
        // 16 is a sane upper bound on how many agents run at once, not a
        // concurrency limit `git::create_worktree` needs: concurrent worktree
        // creation against one repo is serialized there (see
        // `git::WORKTREE_LOCK`), verified with 16 concurrent calls in
        // `git::tests::concurrent_create_worktree_with_the_same_slug_all_succeed`.
        if s.max_parallel == 0 || s.max_parallel > 16 {
            bail!("maxParallel must be between 1 and 16");
        }
        if s.daily_budget_usd.is_nan() || s.daily_budget_usd < 0.0 {
            bail!("dailyBudgetUsd cannot be negative");
        }
        if s.min_free_gb.is_nan() || s.min_free_gb < 0.0 {
            bail!("minFreeGb cannot be negative");
        }
        if s.digest_hour > 23 {
            bail!("digestHour must be between 0 and 23");
        }
        match &self.backend {
            Backend::File => write_json(&self.home.join("settings.json"), s),
            Backend::Postgres(client) => {
                let mode = match s.auth.mode {
                    AuthMode::Off => "off",
                    AuthMode::Password => "password",
                    AuthMode::Proxy => "proxy",
                    AuthMode::Oidc => "oidc",
                };
                let proxy = serde_json::to_string(&s.auth.proxy)?;
                let oidc = serde_json::to_string(&s.auth.oidc)?;
                client.lock().unwrap().execute(
                    "INSERT INTO settings (id, max_parallel, daily_budget_usd, auth_mode, require_totp, session_hours, proxy_settings, oidc_settings, notifications_enabled, digest_enabled, digest_hour, \
                     github_allowed_users, github_allowed_org, github_allowed_team, github_base_url, min_free_gb, isolation) \
                     VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
                     ON CONFLICT (id) DO UPDATE SET max_parallel = $1, daily_budget_usd = $2, \
                     auth_mode = $3, require_totp = $4, session_hours = $5, proxy_settings = $6, oidc_settings = $7, \
                     notifications_enabled = $8, digest_enabled = $9, digest_hour = $10, \
                     github_allowed_users = $11, github_allowed_org = $12, github_allowed_team = $13, github_base_url = $14, min_free_gb = $15, isolation = $16",
                    &[
                        &(s.max_parallel as i32),
                        &s.daily_budget_usd,
                        &mode,
                        &s.auth.require_totp,
                        &(s.auth.session_hours as i64),
                        &proxy,
                        &oidc,
                        &s.notifications_enabled,
                        &s.digest_enabled,
                        &(s.digest_hour as i16),
                        &s.auth.github.allowed_users,
                        &s.auth.github.allowed_org,
                        &s.auth.github.allowed_team,
                        &s.auth.github.base_url,
                        &s.min_free_gb,
                        &s.isolation.as_str(),
                    ],
                )?;
                Ok(())
            }
        }
    }

    /// Paused from the board: the worker starts nothing new. Kept across
    /// restarts. Always local: a worker-process flag, not registry state.
    pub fn paused(&self) -> bool {
        self.home.join("paused").exists()
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        let path = self.home.join("paused");
        if paused {
            std::fs::create_dir_all(&self.home)?;
            std::fs::write(&path, "")?;
        } else if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// Review-only mode: the worker runs only cards that already have a
    /// branch (sent back from Review, or retried), plans nothing from
    /// Backlog and fires no standing goals.
    pub fn review_only(&self) -> bool {
        self.home.join("review-only").exists()
    }

    pub fn set_review_only(&self, on: bool) -> Result<()> {
        let path = self.home.join("review-only");
        if on {
            std::fs::create_dir_all(&self.home)?;
            std::fs::write(&path, "")?;
        } else if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// The date ("YYYY-MM-DD", local) the daily digest was last sent, if
    /// ever. Kept across restarts so a missed tick still sends once that
    /// day, and a restart does not resend the same day's digest.
    pub fn digest_last_sent(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(self.home.join("digest_last_sent")) {
            Ok(s) => Ok(Some(s.trim().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn set_digest_last_sent(&self, date: &str) -> Result<()> {
        std::fs::create_dir_all(&self.home)?;
        std::fs::write(self.home.join("digest_last_sent"), date)?;
        Ok(())
    }

    /// Records what an agent call cost.
    pub fn spend(&self, project: &str, what: &str, usd: f64) -> Result<()> {
        if usd <= 0.0 {
            return Ok(());
        }
        let ts = crate::runlog::now_ms() as u64;
        match &self.backend {
            Backend::File => {
                use std::io::Write;
                std::fs::create_dir_all(&self.home)?;
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.home.join("spend.jsonl"))?;
                let s = Spend {
                    ts,
                    project: project.into(),
                    what: what.into(),
                    usd,
                };
                writeln!(f, "{}", serde_json::to_string(&s)?)?;
                Ok(())
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "INSERT INTO spend (ts, project, what, usd) VALUES ($1, $2, $3, $4)",
                    &[&(ts as i64), &project, &what, &usd],
                )?;
                Ok(())
            }
        }
    }

    pub fn vapid_public_key(&self) -> Result<String> {
        Ok(crate::push::vapid_keys(&self.home)?.public_key)
    }

    pub fn push_subscribe(&self, sub: crate::push::Subscription) -> Result<()> {
        crate::push::add_subscription(&self.home, sub)
    }

    pub fn push_unsubscribe(&self, endpoint: &str) -> Result<bool> {
        crate::push::remove_subscription(&self.home, endpoint)
    }

    /// Sends a notification to every subscribed browser; logs but does not
    /// fail on a send error (an expired subscription, a network hiccup).
    pub fn notify_push(&self, title: &str, body: &str) {
        let subs = match crate::push::subscriptions(&self.home) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("push: could not read subscriptions: {e:#}");
                return;
            }
        };
        for sub in &subs {
            if let Err(e) = crate::push::notify(&self.home, sub, title, body) {
                eprintln!("push: send failed for {}: {e:#}", sub.endpoint);
            }
        }
    }

    /// What agents cost in the 24 hours before `now` (epoch ms).
    pub fn spent_since_day_before(&self, now: u64) -> Result<f64> {
        match &self.backend {
            Backend::File => {
                let text = match std::fs::read_to_string(self.home.join("spend.jsonl")) {
                    Ok(t) => t,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0.0),
                    Err(e) => return Err(e.into()),
                };
                Ok(text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Spend>(l).ok())
                    .filter(|s| s.ts + DAY_MS > now)
                    .map(|s| s.usd)
                    .sum())
            }
            Backend::Postgres(client) => {
                let since = now.saturating_sub(DAY_MS) as i64;
                let row = client.lock().unwrap().query_one(
                    "SELECT COALESCE(SUM(usd), 0) FROM spend WHERE ts > $1",
                    &[&since],
                )?;
                Ok(row.get(0))
            }
        }
    }

    fn provider_key_path(&self, id: &str) -> PathBuf {
        self.home.join("providers").join(format!("{id}.key"))
    }

    /// The stored key for a provider, if any. For OpenRouter an old
    /// `openrouter.key` in harn's home is copied to `providers/` on first
    /// read (the old file stays).
    pub fn provider_key(&self, id: &str) -> Option<String> {
        crate::providers::get(id)?;
        match &self.backend {
            Backend::File => {
                let path = self.provider_key_path(id);
                if id == "openrouter" && !path.exists() {
                    let old = std::fs::read_to_string(self.home.join("openrouter.key")).ok()?;
                    let key = old.trim();
                    if key.is_empty() {
                        return None;
                    }
                    let _ = std::fs::create_dir_all(path.parent()?);
                    let _ = crate::auth::write_private(&path, key);
                    return Some(key.to_string());
                }
                let key = std::fs::read_to_string(path).ok()?;
                let key = key.trim();
                (!key.is_empty()).then(|| key.to_string())
            }
            Backend::Postgres(client) => {
                let row = client
                    .lock()
                    .unwrap()
                    .query_opt("SELECT key FROM provider_keys WHERE id = $1", &[&id])
                    .ok()??;
                Some(row.get::<_, String>(0)).filter(|k| !k.is_empty())
            }
        }
    }

    /// Stores a provider's key. Unknown ids and empty keys are rejected.
    pub fn set_provider_key(&self, id: &str, key: &str) -> Result<()> {
        let key = crate::providers::validate(id, key)?;
        match &self.backend {
            Backend::File => {
                let path = self.provider_key_path(id);
                std::fs::create_dir_all(path.parent().context("no parent dir")?)?;
                crate::auth::write_private(&path, &key)
            }
            Backend::Postgres(client) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                client.lock().unwrap().execute(
                    "INSERT INTO provider_keys (id, key, set_at) VALUES ($1, $2, $3) \
                     ON CONFLICT (id) DO UPDATE SET key = $2, set_at = $3",
                    &[&id, &key, &now],
                )?;
                Ok(())
            }
        }
    }

    /// Removes a provider's key. For OpenRouter the old `openrouter.key` is
    /// removed too, or it would come back through the migration.
    pub fn clear_provider_key(&self, id: &str) -> Result<()> {
        if crate::providers::get(id).is_none() {
            bail!("unknown provider: {id}");
        }
        match &self.backend {
            Backend::File => {
                let mut paths = vec![self.provider_key_path(id)];
                if id == "openrouter" {
                    paths.push(self.home.join("openrouter.key"));
                }
                for p in paths {
                    match std::fs::remove_file(&p) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e).with_context(|| p.display().to_string()),
                    }
                }
                Ok(())
            }
            Backend::Postgres(client) => {
                client
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM provider_keys WHERE id = $1", &[&id])?;
                Ok(())
            }
        }
    }

    /// Which providers have a key, never the key itself.
    pub fn provider_status(&self) -> Vec<crate::providers::Status> {
        crate::providers::PROVIDERS
            .iter()
            .map(|p| {
                let set = self.provider_key(p.id).is_some();
                let set_at = if !set {
                    None
                } else {
                    match &self.backend {
                        Backend::File => std::fs::metadata(self.provider_key_path(p.id))
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64),
                        Backend::Postgres(client) => client
                            .lock()
                            .unwrap()
                            .query_opt("SELECT set_at FROM provider_keys WHERE id = $1", &[&p.id])
                            .ok()
                            .flatten()
                            .map(|r| r.get::<_, i64>(0) as u64),
                    }
                };
                crate::providers::Status {
                    id: p.id.into(),
                    name: p.name.into(),
                    set,
                    set_at,
                }
            })
            .collect()
    }

    /// Test-only: clears every row so a run starts from a clean slate in a
    /// test database that persists data between `cargo test` invocations.
    #[cfg(test)]
    fn clear_postgres_for_test(&self) -> Result<()> {
        if let Backend::Postgres(client) = &self.backend {
            client.lock().unwrap().batch_execute(
                "TRUNCATE groups, projects, settings, spend, provider_keys CASCADE",
            )?;
        }
        Ok(())
    }
}

pub(crate) fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let dir = path.parent().context("no parent dir")?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_keys_set_status_and_clear() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert!(reg.provider_status().iter().all(|s| !s.set));
        assert!(reg.set_provider_key("nope", "k").is_err());
        assert!(reg.set_provider_key("openai", "  ").is_err());
        assert!(reg.clear_provider_key("nope").is_err());
        reg.set_provider_key("openai", " sk-1\n").unwrap();
        assert_eq!(reg.provider_key("openai").as_deref(), Some("sk-1"));
        assert_eq!(reg.provider_key("google"), None);
        let status = reg.provider_status();
        let openai = status.iter().find(|s| s.id == "openai").unwrap();
        assert!(openai.set && openai.set_at.is_some());
        assert!(!serde_json::to_string(&status).unwrap().contains("sk-1"));
        reg.clear_provider_key("openai").unwrap();
        assert_eq!(reg.provider_key("openai"), None);
        reg.clear_provider_key("openai").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn provider_key_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        reg.set_provider_key("anthropic", "k").unwrap();
        let mode = std::fs::metadata(home.path().join("providers/anthropic.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_old_openrouter_key_file_is_migrated() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("openrouter.key"), " sk-old\n").unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert_eq!(reg.provider_key("openrouter").as_deref(), Some("sk-old"));
        assert!(home.path().join("providers/openrouter.key").exists());
        assert!(home.path().join("openrouter.key").exists());
        reg.set_provider_key("openrouter", "sk-new").unwrap();
        assert_eq!(reg.provider_key("openrouter").as_deref(), Some("sk-new"));
    }

    #[test]
    fn adds_lists_and_removes_projects() {
        let home = tempfile::tempdir().unwrap();
        let repo = crate::git::tests::temp_repo();
        let reg = Registry::new(home.path().to_path_buf());
        assert!(reg.list().unwrap().is_empty());
        let p = reg.add(repo.path(), Some("My App")).unwrap();
        assert_eq!(p.id, "my-app");
        assert_eq!(p.path, crate::git::repo_root(repo.path()).unwrap());
        assert!(reg.add(repo.path(), None).is_err(), "same repo twice");
        assert_eq!(reg.get("my-app").unwrap(), Some(p));
        assert!(reg.remove("my-app").unwrap());
        assert!(!reg.remove("my-app").unwrap());
        let not_repo = tempfile::tempdir().unwrap();
        assert!(reg.add(not_repo.path(), None).is_err());
    }

    #[test]
    fn review_only_turns_on_and_off() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert!(!reg.review_only());
        reg.set_review_only(true).unwrap();
        assert!(reg.review_only());
        reg.set_review_only(true).unwrap();
        reg.set_review_only(false).unwrap();
        assert!(!reg.review_only());
        reg.set_review_only(false).unwrap();
    }

    #[test]
    fn isolation_defaults_to_best_effort_round_trips_and_rejects_unknown() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert_eq!(reg.settings().unwrap().isolation, Isolation::BestEffort);
        assert_eq!(
            serde_json::to_value(Settings::default()).unwrap()["isolation"],
            "best-effort"
        );
        reg.save_settings(&Settings {
            isolation: Isolation::Required,
            ..Settings::default()
        })
        .unwrap();
        assert_eq!(reg.settings().unwrap().isolation, Isolation::Required);
        let err = serde_json::from_str::<Settings>(r#"{"isolation":"sometimes"}"#).unwrap_err();
        assert!(err.to_string().contains("sometimes"), "{err}");
    }

    #[test]
    fn settings_default_and_validate() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert_eq!(reg.settings().unwrap().max_parallel, 2);
        let s = |n| Settings {
            max_parallel: n,
            ..Settings::default()
        };
        reg.save_settings(&s(4)).unwrap();
        assert_eq!(reg.settings().unwrap().max_parallel, 4);
        assert!(reg.save_settings(&s(0)).is_err());
        assert!(reg
            .save_settings(&Settings {
                daily_budget_usd: -1.0,
                ..s(2)
            })
            .is_err());
        for bad in [-1.0, f64::NAN] {
            assert!(reg
                .save_settings(&Settings {
                    min_free_gb: bad,
                    ..s(2)
                })
                .is_err());
        }
        assert_eq!(Settings::default().min_free_gb, 10.0);
        reg.save_settings(&Settings {
            min_free_gb: 0.0,
            ..s(2)
        })
        .unwrap();
        assert!(reg
            .save_settings(&Settings {
                digest_hour: 24,
                ..s(2)
            })
            .is_err());

        reg.save_settings(&Settings {
            auth: AuthSettings {
                github: GithubAuthSettings {
                    allowed_users: vec!["alice".into(), "bob".into()],
                    allowed_org: "acme-org".into(),
                    allowed_team: "platform".into(),
                    base_url: "https://harn.example.com".into(),
                },
                ..AuthSettings::default()
            },
            ..s(2)
        })
        .unwrap();
        assert_eq!(
            reg.settings().unwrap().auth.github,
            GithubAuthSettings {
                allowed_users: vec!["alice".into(), "bob".into()],
                allowed_org: "acme-org".into(),
                allowed_team: "platform".into(),
                base_url: "https://harn.example.com".into(),
            }
        );
    }

    #[test]
    fn digest_last_sent_round_trips() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        assert_eq!(reg.digest_last_sent().unwrap(), None);
        reg.set_digest_last_sent("2026-12-01").unwrap();
        assert_eq!(
            reg.digest_last_sent().unwrap(),
            Some("2026-12-01".to_string())
        );
    }

    #[test]
    fn proxy_auth_settings_round_trip() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let proxy = ProxySettings {
            header: "Tailscale-User-Login".into(),
            trusted_proxies: vec!["100.64.0.0/10".into(), "127.0.0.1".into()],
            cloudflare_team_domain: Some("myteam.cloudflareaccess.com".into()),
            cloudflare_audience: Some("my-aud".into()),
        };
        reg.save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Proxy,
                proxy: proxy.clone(),
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();
        let loaded = reg.settings().unwrap();
        assert_eq!(loaded.auth.mode, AuthMode::Proxy);
        assert_eq!(loaded.auth.proxy, proxy);
    }

    #[test]
    fn sums_the_last_day_of_spend() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        reg.spend("a", "run", 1.5).unwrap();
        reg.spend("b", "chat", 0.25).unwrap();
        reg.spend("b", "chat", 0.0).unwrap();
        let now = crate::runlog::now_ms() as u64;
        assert!((reg.spent_since_day_before(now).unwrap() - 1.75).abs() < 1e-9);
        assert_eq!(
            reg.spent_since_day_before(now + DAY_MS + 1000).unwrap(),
            0.0
        );
    }

    #[test]
    fn add_group_registers_and_rejects_bad_ids() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let repo_a = crate::git::tests::temp_repo();
        let repo_b = crate::git::tests::temp_repo();
        let a = reg.add(repo_a.path(), Some("a")).unwrap();
        let b = reg.add(repo_b.path(), Some("b")).unwrap();

        let g = reg
            .add_group("My Product", None, &[a.id.clone(), b.id.clone()])
            .unwrap();
        assert_eq!(g.id, "my-product");
        assert_eq!(g.context_files, Vec::<String>::new());
        let members: Vec<Project> = reg
            .list()
            .unwrap()
            .into_iter()
            .filter(|p| p.group_id.as_deref() == Some(g.id.as_str()))
            .collect();
        assert_eq!(members.len(), 2);

        assert!(
            reg.add_group("Other", None, &["nope".into()]).is_err(),
            "unknown project id"
        );
        assert!(
            reg.add_group("Other", None, std::slice::from_ref(&a.id))
                .is_err(),
            "already in a group"
        );
    }

    #[test]
    fn remove_group_clears_membership_but_keeps_the_projects() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let repo = crate::git::tests::temp_repo();
        let p = reg.add(repo.path(), Some("a")).unwrap();
        let g = reg
            .add_group("Product", None, std::slice::from_ref(&p.id))
            .unwrap();

        assert!(reg.remove_group(&g.id).unwrap());
        assert!(!reg.remove_group(&g.id).unwrap());
        assert!(reg.get_group(&g.id).unwrap().is_none());
        let still = reg.get(&p.id).unwrap().unwrap();
        assert_eq!(
            still,
            Project {
                group_id: None,
                ..p.clone()
            }
        );
    }

    #[test]
    fn set_project_group_moves_a_project_in_and_out() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let repo = crate::git::tests::temp_repo();
        let p = reg.add(repo.path(), Some("a")).unwrap();
        let g = reg.add_group("Product", None, &[]).unwrap();

        let updated = reg.set_project_group(&p.id, Some(&g.id)).unwrap();
        assert_eq!(updated.group_id, Some(g.id.clone()));
        let updated = reg.set_project_group(&p.id, None).unwrap();
        assert_eq!(updated.group_id, None);
    }

    #[test]
    fn ungrouped_projects_are_unaffected() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let repo = crate::git::tests::temp_repo();
        let p = reg.add(repo.path(), Some("a")).unwrap();
        assert_eq!(p.group_id, None);
        assert_eq!(reg.list().unwrap(), vec![p.clone()]);
        assert!(reg.remove(&p.id).unwrap());
    }

    /// Mirrors the three tests above against a real Postgres database, so
    /// the Postgres backend is checked for the same behavior as the file
    /// one. Needs a reachable database: run with
    /// `DATABASE_URL=postgres://... cargo test -- --ignored`. Skips (rather
    /// than panicking) when `DATABASE_URL` is unset, so plain `cargo test
    /// --ignored` runs still pass without a database around.
    fn postgres_registry() -> Option<(tempfile::TempDir, Registry)> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::try_connect(home.path().to_path_buf(), Some(&url)).unwrap();
        reg.clear_postgres_for_test().unwrap();
        Some((home, reg))
    }

    #[test]
    #[ignore]
    fn adds_lists_and_removes_projects_postgres() {
        let Some((_home, reg)) = postgres_registry() else {
            eprintln!("skipping: DATABASE_URL is not set");
            return;
        };
        let repo = crate::git::tests::temp_repo();
        assert!(reg.list().unwrap().is_empty());
        let p = reg.add(repo.path(), Some("My App")).unwrap();
        assert_eq!(p.id, "my-app");
        assert_eq!(p.path, crate::git::repo_root(repo.path()).unwrap());
        assert!(reg.add(repo.path(), None).is_err(), "same repo twice");
        assert_eq!(reg.get("my-app").unwrap(), Some(p));
        assert!(reg.remove("my-app").unwrap());
        assert!(!reg.remove("my-app").unwrap());
    }

    #[test]
    #[ignore]
    fn settings_default_and_validate_postgres() {
        let Some((_home, reg)) = postgres_registry() else {
            eprintln!("skipping: DATABASE_URL is not set");
            return;
        };
        assert_eq!(reg.settings().unwrap().max_parallel, 2);
        let s = |n| Settings {
            max_parallel: n,
            ..Settings::default()
        };
        reg.save_settings(&s(4)).unwrap();
        assert_eq!(reg.settings().unwrap().max_parallel, 4);
        assert!(reg.save_settings(&s(0)).is_err());
        assert!(reg
            .save_settings(&Settings {
                daily_budget_usd: -1.0,
                ..s(2)
            })
            .is_err());

        reg.save_settings(&Settings {
            auth: AuthSettings {
                github: GithubAuthSettings {
                    allowed_users: vec!["alice".into(), "bob".into()],
                    allowed_org: "acme-org".into(),
                    allowed_team: "platform".into(),
                    base_url: "https://harn.example.com".into(),
                },
                ..AuthSettings::default()
            },
            ..s(2)
        })
        .unwrap();
        assert_eq!(
            reg.settings().unwrap().auth.github,
            GithubAuthSettings {
                allowed_users: vec!["alice".into(), "bob".into()],
                allowed_org: "acme-org".into(),
                allowed_team: "platform".into(),
                base_url: "https://harn.example.com".into(),
            }
        );
    }

    #[test]
    #[ignore]
    fn groups_round_trip_postgres() {
        let Some((_home, reg)) = postgres_registry() else {
            eprintln!("skipping: DATABASE_URL is not set");
            return;
        };
        let repo_a = crate::git::tests::temp_repo();
        let repo_b = crate::git::tests::temp_repo();
        let a = reg.add(repo_a.path(), Some("a")).unwrap();
        let b = reg.add(repo_b.path(), Some("b")).unwrap();

        let g = reg
            .add_group("My Product", None, &[a.id.clone(), b.id.clone()])
            .unwrap();
        assert_eq!(g.id, "my-product");
        let members: Vec<Project> = reg
            .list()
            .unwrap()
            .into_iter()
            .filter(|p| p.group_id.as_deref() == Some(g.id.as_str()))
            .collect();
        assert_eq!(members.len(), 2);

        let updated = reg
            .update_group(&g.id, Some("Renamed"), None, None)
            .unwrap();
        assert_eq!(updated.name, "Renamed");

        assert!(reg.remove_group(&g.id).unwrap());
        let still = reg.get(&a.id).unwrap().unwrap();
        assert_eq!(still.group_id, None);
    }

    #[test]
    #[ignore]
    fn sums_the_last_day_of_spend_postgres() {
        let Some((_home, reg)) = postgres_registry() else {
            eprintln!("skipping: DATABASE_URL is not set");
            return;
        };
        reg.spend("a", "run", 1.5).unwrap();
        reg.spend("b", "chat", 0.25).unwrap();
        reg.spend("b", "chat", 0.0).unwrap();
        let now = crate::runlog::now_ms() as u64;
        assert!((reg.spent_since_day_before(now).unwrap() - 1.75).abs() < 1e-9);
        assert_eq!(
            reg.spent_since_day_before(now + DAY_MS + 1000).unwrap(),
            0.0
        );
    }

    #[test]
    #[ignore]
    fn digest_settings_persist_postgres() {
        let Some((_home, reg)) = postgres_registry() else {
            eprintln!("skipping: DATABASE_URL is not set");
            return;
        };
        reg.save_settings(&Settings {
            digest_enabled: true,
            digest_hour: 6,
            ..Settings::default()
        })
        .unwrap();
        let s = reg.settings().unwrap();
        assert!(s.digest_enabled);
        assert_eq!(s.digest_hour, 6);
    }
}
