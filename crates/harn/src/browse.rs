//! Finding a repository to add without typing its path: the git
//! repositories under the usual code folders, and a folder listing to walk
//! the disk. Folders only, never file contents. The server listens on
//! localhost, so this shows the person their own disk.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use serde::Serialize;

/// Folders under `$HOME` where code usually lives, searched two levels deep.
const CODE_ROOTS: &[&str] = &[
    "code",
    "Code",
    "dev",
    "Dev",
    "Developer",
    "src",
    "projects",
    "Projects",
    "repos",
    "work",
    "git",
    "GitHub",
    "Documents",
    "Documents/projects",
    "Documents/Projects",
    "Documents/GitHub",
    "Desktop",
];

/// Never descended into.
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "Library",
    "Pods",
];

const MAX_REPOS: usize = 400;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
    /// Last change to the repository's git metadata, ms since the epoch.
    pub modified: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Dir {
    pub name: String,
    pub path: PathBuf,
    pub is_repo: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    pub is_repo: bool,
    pub dirs: Vec<Dir>,
}

fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

fn hidden_or_skipped(name: &str) -> bool {
    name.starts_with('.') || SKIP.contains(&name)
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !hidden_or_skipped(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    out.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    out
}

fn modified(repo: &Path) -> u64 {
    let git = repo.join(".git");
    [git.join("index"), git.join("HEAD"), git]
        .iter()
        .find_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Git repositories in the code folders under `home`, a code folder itself
/// included, most recently touched first. A repository's own subfolders are
/// not searched.
pub fn find_repos(home: &Path) -> Vec<Repo> {
    let mut found: Vec<PathBuf> = Vec::new();
    // Canonical paths: on a case-insensitive disk `code` and `Code` are one folder.
    let visit = |dir: &Path, found: &mut Vec<PathBuf>| {
        if is_repo(dir) {
            let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
            if !found.contains(&dir) {
                found.push(dir);
            }
            return false;
        }
        true
    };
    for root in CODE_ROOTS {
        let root = home.join(root);
        if !root.is_dir() || !visit(&root, &mut found) {
            continue;
        }
        for a in subdirs(&root) {
            if !visit(&a, &mut found) {
                continue;
            }
            for b in subdirs(&a) {
                visit(&b, &mut found);
            }
        }
        if found.len() >= MAX_REPOS {
            break;
        }
    }
    let mut repos: Vec<Repo> = found
        .into_iter()
        .take(MAX_REPOS)
        .map(|p| Repo {
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            modified: modified(&p),
            path: p,
        })
        .collect();
    repos.sort_by_key(|r| std::cmp::Reverse(r.modified));
    repos
}

/// The folders inside `dir`, hidden ones left out.
pub fn list(dir: &Path) -> Result<Listing> {
    let dir = dir
        .canonicalize()
        .with_context(|| format!("{} does not exist", dir.display()))?;
    anyhow::ensure!(dir.is_dir(), "{} is not a folder", dir.display());
    let dirs = subdirs(&dir)
        .into_iter()
        .map(|p| Dir {
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_repo: is_repo(&p),
            path: p,
        })
        .collect();
    Ok(Listing {
        parent: dir.parent().map(Path::to_path_buf),
        is_repo: is_repo(&dir),
        path: dir,
        dirs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_repos_two_levels_down_and_not_inside_them() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for d in [
            "code/a/.git",
            "code/a/sub/.git",
            "code/group/b/.git",
            "code/group/deeper/c/.git",
            "code/node_modules/x/.git",
            "Documents/projects/d/.git",
        ] {
            std::fs::create_dir_all(h.join(d)).unwrap();
        }
        let mut names: Vec<String> = find_repos(h).into_iter().map(|r| r.name).collect();
        names.sort();
        assert_eq!(names, ["a", "b", "d"]);
    }

    #[test]
    fn lists_folders_and_marks_repos() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for d in ["r/.git", "plain", ".hidden"] {
            std::fs::create_dir_all(h.join(d)).unwrap();
        }
        std::fs::write(h.join("file.txt"), "").unwrap();
        let l = list(h).unwrap();
        let dirs: Vec<(&str, bool)> = l
            .dirs
            .iter()
            .map(|d| (d.name.as_str(), d.is_repo))
            .collect();
        assert_eq!(dirs, [("plain", false), ("r", true)]);
        assert!(!l.is_repo);
        assert!(list(&h.join("r")).unwrap().is_repo);
        assert!(list(&h.join("nope")).is_err());
    }
}
