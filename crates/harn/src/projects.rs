//! The projects `harn serve` manages: git repositories registered by path in
//! `<home>/projects.json`, plus server settings in `<home>/settings.json`.
//! `<home>` is `$HARN_HOME`, or `~/.harn`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::slug::slugify;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthSettings {
    pub mode: AuthMode,
    /// When true, login is blocked until the admin account has an active
    /// (confirmed) TOTP factor; see `serve::App::auth_login`.
    pub require_totp: bool,
    /// How long a session cookie lasts after login.
    pub session_hours: u64,
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            mode: AuthMode::Off,
            require_totp: false,
            session_hours: 24 * 7,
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

pub struct Registry {
    home: PathBuf,
}

impl Registry {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn list(&self) -> Result<Vec<Project>> {
        read_json(&self.home.join("projects.json"))
    }

    pub fn get(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.list()?.into_iter().find(|p| p.id == id))
    }

    /// Registers the git repository containing `path`. The id is a slug of
    /// `name` (default: the folder name), made unique.
    pub fn add(&self, path: &Path, name: Option<&str>) -> Result<Project> {
        let root = crate::git::repo_root(path)
            .with_context(|| format!("{} is not inside a git repository", path.display()))?;
        let mut all = self.list()?;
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
        };
        all.push(p.clone());
        write_json(&self.home.join("projects.json"), &all)?;
        Ok(p)
    }

    /// Forgets a project. Its repository and `.harn/` stay as they are.
    pub fn remove(&self, id: &str) -> Result<bool> {
        let mut all = self.list()?;
        let before = all.len();
        all.retain(|p| p.id != id);
        if all.len() == before {
            return Ok(false);
        }
        write_json(&self.home.join("projects.json"), &all)?;
        Ok(true)
    }

    pub fn settings(&self) -> Result<Settings> {
        let path = self.home.join("settings.json");
        if !path.exists() {
            return Ok(Settings::default());
        }
        read_json(&path)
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
        write_json(&self.home.join("settings.json"), s)
    }

    /// Paused from the board: the worker starts nothing new. Kept across
    /// restarts.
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
        use std::io::Write;
        if usd <= 0.0 {
            return Ok(());
        }
        std::fs::create_dir_all(&self.home)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("spend.jsonl"))?;
        let s = Spend {
            ts: crate::runlog::now_ms() as u64,
            project: project.into(),
            what: what.into(),
            usd,
        };
        writeln!(f, "{}", serde_json::to_string(&s)?)?;
        Ok(())
    }

    /// What agents cost in the 24 hours before `now` (epoch ms).
    pub fn spent_since_day_before(&self, now: u64) -> Result<f64> {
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
}
