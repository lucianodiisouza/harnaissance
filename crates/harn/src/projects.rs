//! The projects `harn serve` manages: git repositories registered by path in
//! `<home>/projects.json`, plus server settings in `<home>/settings.json`.
//! `<home>` is `$HARN_HOME`, or `~/.harn`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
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
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// The [`Group`] this project belongs to, if any.
    #[serde(rename = "groupId", default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

/// A folder holding several repos (e.g. a product split into services),
/// registered in one step from "Add as group". Its members are ordinary
/// [`Project`]s whose `group_id` points back at it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Agents running at the same time, across all projects.
    pub max_parallel: u32,
    /// The worker starts no new card once agents spent this much (USD) in
    /// the last 24 hours, across all projects. 0 means no limit.
    pub daily_budget_usd: f64,
    /// How `harn serve`'s HTTP API authenticates requests.
    pub auth: AuthSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_parallel: 2,
            daily_budget_usd: 0.0,
            auth: AuthSettings::default(),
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
    /// Not implemented yet; reserved for a future TOTP second factor.
    pub require_totp: bool,
    /// How long a session cookie lasts after login.
    pub session_hours: u64,
    /// Config for `AuthMode::Proxy`.
    pub proxy: ProxySettings,
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            mode: AuthMode::Off,
            require_totp: false,
            session_hours: 24 * 7,
            proxy: ProxySettings::default(),
        }
    }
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
enum Backend {
    File,
    Postgres(Box<Mutex<Client>>),
}

pub struct Registry {
    home: PathBuf,
    backend: Backend,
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
                    "INSERT INTO projects (id, name, path, group_id) VALUES ($1, $2, $3, $4)",
                    &[
                        &p.id,
                        &p.name,
                        &p.path.to_string_lossy().into_owned(),
                        &p.group_id,
                    ],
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

    pub fn list_groups(&self) -> Result<Vec<Group>> {
        match &self.backend {
            Backend::File => read_json(&self.home.join("groups.json")),
            Backend::Postgres(client) => {
                let rows = client
                    .lock()
                    .unwrap()
                    .query("SELECT id, name, root FROM groups ORDER BY id", &[])?;
                Ok(rows
                    .into_iter()
                    .map(|r| Group {
                        id: r.get(0),
                        name: r.get(1),
                        root: PathBuf::from(r.get::<_, String>(2)),
                    })
                    .collect())
            }
        }
    }

    pub fn get_group(&self, id: &str) -> Result<Option<Group>> {
        Ok(self.list_groups()?.into_iter().find(|g| g.id == id))
    }

    /// Registers every repo in `repos` (reusing [`Self::add`]) and a new
    /// [`Group`] over `root`, then points each new project's `group_id` at
    /// it. Used by "Add as group": a non-git folder whose children are
    /// repos, added in one step.
    pub fn add_group(
        &self,
        root: &Path,
        name: Option<&str>,
        repos: &[PathBuf],
    ) -> Result<(Group, Vec<Project>)> {
        if repos.is_empty() {
            bail!("a group needs at least one repository");
        }
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                root.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "group".into())
            });
        let existing = self.list_groups()?;
        let base = slugify(&name);
        let mut id = base.clone();
        let mut n = 1;
        while existing.iter().any(|g| g.id == id) {
            n += 1;
            id = format!("{base}-{n}");
        }
        let group = Group { id, name, root };
        let projects: Vec<Project> = repos
            .iter()
            .map(|repo| self.add(repo, None))
            .collect::<Result<_>>()?;
        match &self.backend {
            Backend::File => {
                let mut all = existing;
                all.push(group.clone());
                write_json(&self.home.join("groups.json"), &all)?;
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "INSERT INTO groups (id, name, root) VALUES ($1, $2, $3)",
                    &[
                        &group.id,
                        &group.name,
                        &group.root.to_string_lossy().into_owned(),
                    ],
                )?;
            }
        }
        let updated: Vec<Project> = projects
            .iter()
            .map(|p| self.set_project_group(&p.id, Some(&group.id)))
            .collect::<Result<_>>()?;
        Ok((group, updated))
    }

    /// Adds or removes a project from a group. `group_id: None` removes it.
    pub fn set_project_group(&self, id: &str, group_id: Option<&str>) -> Result<Project> {
        if let Some(gid) = group_id {
            if self.get_group(gid)?.is_none() {
                bail!("no such group: {gid}");
            }
        }
        match &self.backend {
            Backend::File => {
                let mut all = self.list()?;
                let p = all
                    .iter_mut()
                    .find(|p| p.id == id)
                    .ok_or_else(|| anyhow::anyhow!("no such project: {id}"))?;
                p.group_id = group_id.map(String::from);
                let updated = p.clone();
                write_json(&self.home.join("projects.json"), &all)?;
                Ok(updated)
            }
            Backend::Postgres(client) => {
                let row = client
                    .lock()
                    .unwrap()
                    .query_opt(
                        "UPDATE projects SET group_id = $1 WHERE id = $2 \
                         RETURNING id, name, path, group_id",
                        &[&group_id, &id],
                    )?
                    .ok_or_else(|| anyhow::anyhow!("no such project: {id}"))?;
                Ok(Project {
                    id: row.get(0),
                    name: row.get(1),
                    path: PathBuf::from(row.get::<_, String>(2)),
                    group_id: row.get(3),
                })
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
                    "SELECT max_parallel, daily_budget_usd, auth_mode, require_totp, session_hours, proxy_settings \
                     FROM settings WHERE id = 1",
                    &[],
                )?;
                Ok(match row {
                    Some(r) => Settings {
                        max_parallel: r.get::<_, i32>(0) as u32,
                        daily_budget_usd: r.get(1),
                        auth: AuthSettings {
                            mode: match r.get::<_, String>(2).as_str() {
                                "password" => AuthMode::Password,
                                "proxy" => AuthMode::Proxy,
                                _ => AuthMode::Off,
                            },
                            require_totp: r.get(3),
                            session_hours: r.get::<_, i64>(4) as u64,
                            proxy: serde_json::from_str(&r.get::<_, String>(5)).unwrap_or_default(),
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
        match &self.backend {
            Backend::File => write_json(&self.home.join("settings.json"), s),
            Backend::Postgres(client) => {
                let mode = match s.auth.mode {
                    AuthMode::Off => "off",
                    AuthMode::Password => "password",
                    AuthMode::Proxy => "proxy",
                };
                let proxy = serde_json::to_string(&s.auth.proxy)?;
                client.lock().unwrap().execute(
                    "INSERT INTO settings (id, max_parallel, daily_budget_usd, auth_mode, require_totp, session_hours, proxy_settings) \
                     VALUES (1, $1, $2, $3, $4, $5, $6) \
                     ON CONFLICT (id) DO UPDATE SET max_parallel = $1, daily_budget_usd = $2, \
                     auth_mode = $3, require_totp = $4, session_hours = $5, proxy_settings = $6",
                    &[
                        &(s.max_parallel as i32),
                        &s.daily_budget_usd,
                        &mode,
                        &s.auth.require_totp,
                        &(s.auth.session_hours as i64),
                        &proxy,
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

    /// Test-only: clears every row so a run starts from a clean slate in a
    /// test database that persists data between `cargo test` invocations.
    #[cfg(test)]
    fn clear_postgres_for_test(&self) -> Result<()> {
        if let Backend::Postgres(client) = &self.backend {
            client
                .lock()
                .unwrap()
                .batch_execute("TRUNCATE projects, groups, settings, spend")?;
        }
        Ok(())
    }
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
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
    fn add_group_registers_members_and_can_be_left() {
        let home = tempfile::tempdir().unwrap();
        let reg = Registry::new(home.path().to_path_buf());
        let a = crate::git::tests::temp_repo();
        let b = crate::git::tests::temp_repo();
        let folder = tempfile::tempdir().unwrap();

        let (group, members) = reg
            .add_group(
                folder.path(),
                Some("Product"),
                &[a.path().to_path_buf(), b.path().to_path_buf()],
            )
            .unwrap();
        assert_eq!(group.id, "product");
        assert_eq!(members.len(), 2);
        assert!(members
            .iter()
            .all(|p| p.group_id.as_deref() == Some("product")));
        assert_eq!(reg.get_group("product").unwrap(), Some(group));

        let left = reg.set_project_group(&members[0].id, None).unwrap();
        assert_eq!(left.group_id, None);
        let listed = reg.list().unwrap();
        assert_eq!(
            listed
                .iter()
                .find(|p| p.id == members[0].id)
                .unwrap()
                .group_id,
            None
        );

        assert!(reg.set_project_group(&members[0].id, Some("nope")).is_err());
        assert!(reg.set_project_group("nope", Some("product")).is_err());
        assert!(reg.add_group(folder.path(), None, &[]).is_err());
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
}
