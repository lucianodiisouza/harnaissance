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
}

impl Default for Settings {
    fn default() -> Self {
        Self { max_parallel: 2 }
    }
}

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
        if s.max_parallel == 0 || s.max_parallel > 16 {
            bail!("maxParallel must be between 1 and 16");
        }
        write_json(&self.home.join("settings.json"), s)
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
        reg.save_settings(&Settings { max_parallel: 4 }).unwrap();
        assert_eq!(reg.settings().unwrap().max_parallel, 4);
        assert!(reg.save_settings(&Settings { max_parallel: 0 }).is_err());
    }
}
