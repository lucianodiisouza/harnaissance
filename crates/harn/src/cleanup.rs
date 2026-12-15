//! Keeps harn's own disk use small: build folders and worktrees of idle cards
//! go away, the work stays on the card's branch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::git::{self, git, HARN_DIR};

/// Folders deleted from an idle worktree, besides the configured ones.
pub const BUILD_DIRS: [&str; 5] = ["target", "node_modules", ".next", "dist", "build"];

/// What [`trim_worktree`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trim {
    /// The worktree is gone; the branch is kept.
    Removed,
    /// Left alone, with the reason.
    Skipped(String),
}

/// Orphans found by [`orphans`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Orphans {
    /// Folders under `.harn/worktrees/` that no card owns.
    pub folders: Vec<PathBuf>,
    /// `harn/*` branches with no live card, already merged into the base.
    pub merged_branches: Vec<String>,
    /// `harn/*` branches with no card at all and work not merged. Reported
    /// only, never deleted.
    pub unmerged_branches: Vec<String>,
}

fn is_tracked(worktree: &Path, rel: &Path) -> bool {
    let rel = rel.to_string_lossy();
    // When git cannot answer, treat the path as tracked: never delete blind.
    git(worktree, &["ls-files", "--", &rel]).map_or(true, |o| !o.is_empty())
}

/// Bytes under `dir`, not following symlinks. Missing means 0.
pub fn disk_usage(dir: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| disk_usage(&e.path()))
        .sum::<u64>()
}

/// Free bytes on the filesystem holding `path` (`df -k`).
pub fn free_bytes(path: &Path) -> Result<u64> {
    let out = Command::new("df")
        .args(["-kP"])
        .arg(path)
        .output()
        .context("failed to run df")?;
    if !out.status.success() {
        bail!("df failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let kb: u64 = text
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|c| c.parse().ok())
        .context("cannot read df output")?;
    Ok(kb * 1024)
}

/// The build folders (`target`, `node_modules`, `.next`, `dist`, `build` and
/// `extra`) at the worktree root and one level down. A folder with a file git
/// tracks is left out.
fn build_dir_paths(worktree: &Path, extra: &[String]) -> Result<Vec<PathBuf>> {
    let names: HashSet<&str> = BUILD_DIRS
        .into_iter()
        .chain(extra.iter().map(String::as_str))
        .collect();
    let mut found = Vec::new();
    let mut parents = vec![PathBuf::new()];
    for e in std::fs::read_dir(worktree)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && name != ".git" && !names.contains(name.as_str()) {
            parents.push(PathBuf::from(name));
        }
    }
    for parent in parents {
        for name in &names {
            let rel = parent.join(name);
            let abs = worktree.join(&rel);
            let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                continue;
            };
            if meta.is_dir() && !is_tracked(worktree, &rel) {
                found.push(abs);
            }
        }
    }
    Ok(found)
}

/// Bytes the build folders of a worktree take now.
pub fn build_dirs_usage(worktree: &Path, extra: &[String]) -> u64 {
    build_dir_paths(worktree, extra)
        .map(|v| v.iter().map(|p| disk_usage(p)).sum())
        .unwrap_or(0)
}

/// Deletes the build folders (`target`, `node_modules`, `.next`, `dist`,
/// `build` and `extra`) at the worktree root and one level down. A folder
/// with a file git tracks is kept, and so is every uncommitted change.
/// Returns the bytes freed.
pub fn trim_build_dirs(worktree: &Path, extra: &[String]) -> Result<u64> {
    let mut freed = 0;
    for abs in build_dir_paths(worktree, extra)? {
        let size = disk_usage(&abs);
        if std::fs::remove_dir_all(&abs).is_ok() {
            freed += size;
        }
    }
    Ok(freed)
}

/// Removes an idle card's worktree and keeps its branch, only when the tree
/// is clean. A dirty tree is skipped and nothing is removed.
pub fn trim_worktree(root: &Path, worktree: &Path) -> Result<Trim> {
    if worktree.exists() && git::has_changes(worktree)? {
        return Ok(Trim::Skipped("uncommitted changes".into()));
    }
    git::remove_worktree_keep_branch(root, worktree)?;
    Ok(Trim::Removed)
}

/// Brings a card's worktree back from its kept branch, with the same branch
/// and base. `None` when the branch is gone or git refuses: the run then
/// starts over.
pub fn restore(root: &Path, path: &Path, branch: &str, base: &str) -> Option<git::Worktree> {
    if !git::branch_exists(root, branch) {
        return None;
    }
    git::restore_worktree(root, path, branch).ok()?;
    Some(git::Worktree {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        base: base.to_string(),
    })
}

/// What on disk no card accounts for. `live_branches` are the branches of
/// cards still on the board and not done; `done_or_deleted` are the branches
/// of cards that are Done or were deleted.
pub fn orphans(
    root: &Path,
    live_branches: &HashSet<String>,
    done_or_deleted: &HashSet<String>,
) -> Result<Orphans> {
    let mut found = Orphans::default();
    let dir = root.join(HARN_DIR).join("worktrees");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // The landing scratch tree is in use while a card lands.
            if name == "land-merge" || !e.path().is_dir() {
                continue;
            }
            if !live_branches.contains(&format!("harn/{name}")) {
                found.folders.push(e.path());
            }
        }
    }
    found.folders.sort();
    let merged: HashSet<String> = git(
        root,
        &[
            "branch",
            "--format=%(refname:short)",
            "--merged",
            "HEAD",
            "--list",
            "harn/*",
        ],
    )?
    .lines()
    .map(str::to_string)
    .collect();
    let all = git(
        root,
        &["branch", "--format=%(refname:short)", "--list", "harn/*"],
    )?;
    for b in all.lines().map(str::to_string) {
        if live_branches.contains(&b) {
            continue;
        }
        if merged.contains(&b) {
            found.merged_branches.push(b);
        } else if !done_or_deleted.contains(&b) {
            found.unmerged_branches.push(b);
        }
    }
    found.merged_branches.sort();
    found.unmerged_branches.sort();
    Ok(found)
}

/// Removes the orphan folders and the merged orphan branches, then prunes.
/// Unmerged branches are never touched. Returns how many things went away.
pub fn sweep_orphans(root: &Path, found: &Orphans) -> Result<usize> {
    let mut n = 0;
    for f in &found.folders {
        if let Some(s) = f.to_str() {
            let _ = git(root, &["worktree", "remove", "--force", s]);
        }
        if !f.exists() || std::fs::remove_dir_all(f).is_ok() {
            n += 1;
        }
    }
    git(root, &["worktree", "prune"])?;
    for b in &found.merged_branches {
        if git(root, &["branch", "-d", b]).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{commit_all, tests::temp_repo};

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn worktree(root: &Path, slug: &str) -> git::Worktree {
        let base = git::head(root).unwrap();
        git::create_worktree(root, slug, &base).unwrap()
    }

    #[test]
    fn untracked_build_dirs_go_tracked_ones_and_changes_stay() {
        let repo = temp_repo();
        let wt = worktree(repo.path(), "a");
        write(&wt.path.join("build/keep.txt"), "tracked");
        write(&wt.path.join("src.txt"), "one");
        commit_all(&wt.path, "add").unwrap();
        write(&wt.path.join("target/x.bin"), "0123456789");
        write(&wt.path.join("web/node_modules/y.js"), "abc");
        write(&wt.path.join("custom/z"), "zz");
        write(&wt.path.join("src.txt"), "modified");
        write(&wt.path.join("notes.txt"), "untracked file");

        let freed = trim_build_dirs(&wt.path, &["custom".into()]).unwrap();
        assert_eq!(freed, 10 + 3 + 2);
        assert!(!wt.path.join("target").exists());
        assert!(!wt.path.join("web/node_modules").exists());
        assert!(!wt.path.join("custom").exists());
        assert!(wt.path.join("build/keep.txt").exists(), "tracked stays");
        assert_eq!(
            std::fs::read_to_string(wt.path.join("src.txt")).unwrap(),
            "modified"
        );
        assert!(wt.path.join("notes.txt").exists());
    }

    #[test]
    fn a_clean_worktree_is_removed_and_its_branch_kept_a_dirty_one_is_skipped() {
        let repo = temp_repo();
        let r = repo.path();
        let wt = worktree(r, "a");
        write(&wt.path.join("f.txt"), "dirty");
        assert!(matches!(
            trim_worktree(r, &wt.path).unwrap(),
            Trim::Skipped(_)
        ));
        assert!(wt.path.exists());

        commit_all(&wt.path, "work").unwrap();
        assert_eq!(trim_worktree(r, &wt.path).unwrap(), Trim::Removed);
        assert!(!wt.path.exists());
        assert!(git::branch_exists(r, &wt.branch));

        let back = restore(r, &wt.path, &wt.branch, &wt.base).unwrap();
        assert_eq!(back.base, wt.base);
        assert!(wt.path.join("f.txt").exists());
        assert!(restore(r, &wt.path.join("x"), "harn/nope", "b").is_none());
    }

    #[test]
    fn orphans_are_found_in_three_classes_and_only_two_are_swept() {
        let repo = temp_repo();
        let r = repo.path();
        // Owned by a live card.
        let live = worktree(r, "live");
        // A folder no card owns, with a merged branch.
        let orphan = worktree(r, "orphan");
        // A merged branch with no worktree.
        git(r, &["branch", "harn/merged"]).unwrap();
        // An unmerged branch with no card.
        git(r, &["checkout", "-q", "-b", "harn/unmerged"]).unwrap();
        write(&r.join("u.txt"), "u");
        commit_all(r, "unmerged work").unwrap();
        git(r, &["checkout", "-q", "main"]).unwrap();

        let live_set: HashSet<String> = [live.branch.clone()].into();
        let found = orphans(r, &live_set, &HashSet::new()).unwrap();
        assert_eq!(found.folders, vec![orphan.path.clone()]);
        assert_eq!(
            found.merged_branches,
            vec!["harn/merged".to_string(), orphan.branch.clone()]
        );
        assert_eq!(found.unmerged_branches, vec!["harn/unmerged".to_string()]);

        let done: HashSet<String> = ["harn/unmerged".to_string()].into();
        assert!(orphans(r, &live_set, &done)
            .unwrap()
            .unmerged_branches
            .is_empty());

        sweep_orphans(r, &found).unwrap();
        assert!(!orphan.path.exists());
        assert!(live.path.exists());
        assert!(!git::branch_exists(r, "harn/merged"));
        assert!(!git::branch_exists(r, &orphan.branch));
        assert!(git::branch_exists(r, "harn/unmerged"));
        assert!(git::branch_exists(r, &live.branch));
    }

    #[test]
    fn sizes_and_free_space() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("a/b.txt"), "12345");
        write(&d.path().join("c.txt"), "123");
        assert_eq!(disk_usage(d.path()), 8);
        assert_eq!(disk_usage(&d.path().join("missing")), 0);
        assert!(free_bytes(d.path()).unwrap() > 0);
    }
}
