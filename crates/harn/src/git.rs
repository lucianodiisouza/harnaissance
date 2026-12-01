//! Thin wrappers over the `git` CLI. One worktree and one branch per task.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// Where task worktrees live, relative to the repo root. Kept out of `git status`
/// through `.git/info/exclude`, so we never touch the user's `.gitignore`.
pub const HARN_DIR: &str = ".harn";

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .context("failed to run git")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn repo_root(dir: &Path) -> Result<PathBuf> {
    let root =
        git(dir, &["rev-parse", "--show-toplevel"]).context("not inside a git repository")?;
    Ok(PathBuf::from(root))
}

pub fn head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "HEAD"])
}

/// Resolves `rev` to a commit hash, failing clearly if it does not name a commit.
pub fn resolve_rev(dir: &Path, rev: &str) -> Result<String> {
    git(
        dir,
        &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
    )
    .with_context(|| format!("unknown revision: {rev}"))
}

fn branch_exists(root: &Path, branch: &str) -> bool {
    git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
}

#[derive(Debug, Clone)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
    /// The commit the branch started from.
    pub base: String,
}

/// Creates branch `harn/<slug>` (or `harn/<slug>-2`, `-3`… if taken) from `base`
/// (a resolved commit hash), checked out in `<root>/.harn/worktrees/<name>`.
pub fn create_worktree(root: &Path, slug: &str, base: &str) -> Result<Worktree> {
    exclude_harn_dir(root)?;
    let base = base.to_string();
    let mut name = slug.to_string();
    let mut n = 1;
    loop {
        let branch = format!("harn/{name}");
        let path = root.join(HARN_DIR).join("worktrees").join(&name);
        if !branch_exists(root, &branch) && !path.exists() {
            let path_str = path.to_str().context("worktree path is not UTF-8")?;
            git(
                root,
                &["worktree", "add", "-q", "-b", &branch, path_str, &base],
            )?;
            return Ok(Worktree { path, branch, base });
        }
        n += 1;
        name = format!("{slug}-{n}");
    }
}

/// Removes a worktree and deletes its branch. Used by `harn eval` to clean up
/// after each case.
pub fn remove_worktree(root: &Path, wt: &Worktree) -> Result<()> {
    let path_str = wt.path.to_str().context("worktree path is not UTF-8")?;
    git(root, &["worktree", "remove", "--force", path_str])?;
    git(root, &["branch", "-D", &wt.branch])?;
    Ok(())
}

fn exclude_harn_dir(root: &Path) -> Result<()> {
    let git_dir = PathBuf::from(git(root, &["rev-parse", "--git-common-dir"])?);
    let git_dir = if git_dir.is_absolute() {
        git_dir
    } else {
        root.join(git_dir)
    };
    let exclude = git_dir.join("info").join("exclude");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    let line = format!("/{HARN_DIR}/");
    if current.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    std::fs::create_dir_all(exclude.parent().unwrap())?;
    let sep = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::write(&exclude, format!("{current}{sep}{line}\n"))?;
    Ok(())
}

/// True if the worktree has staged, unstaged or untracked changes.
pub fn has_changes(dir: &Path) -> Result<bool> {
    Ok(!git(dir, &["status", "--porcelain"])?.is_empty())
}

/// Stages everything and commits. Returns the new commit hash.
pub fn commit_all(dir: &Path, message: &str) -> Result<String> {
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", message])?;
    head(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh repo with one commit, for tests.
    pub fn temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]).unwrap();
        git(p, &["config", "user.email", "harn@example.com"]).unwrap();
        git(p, &["config", "user.name", "harn test"]).unwrap();
        git(p, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(p.join("README.md"), "hi\n").unwrap();
        commit_all(p, "init").unwrap();
        dir
    }

    #[test]
    fn creates_worktree_on_new_branch_and_avoids_collisions() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();
        let a = create_worktree(&root, "do-thing", &base).unwrap();
        assert_eq!(a.branch, "harn/do-thing");
        assert!(a.path.join("README.md").exists());
        let b = create_worktree(&root, "do-thing", &base).unwrap();
        assert_eq!(b.branch, "harn/do-thing-2");
        assert_eq!(a.base, b.base);
        // The worktrees do not show up as changes in the main checkout.
        assert!(!has_changes(&root).unwrap());
    }

    #[test]
    fn commits_changes_in_worktree_only() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();
        let wt = create_worktree(&root, "x", &base).unwrap();
        assert!(!has_changes(&wt.path).unwrap());
        std::fs::write(wt.path.join("new.txt"), "x\n").unwrap();
        assert!(has_changes(&wt.path).unwrap());
        let sha = commit_all(&wt.path, "add new").unwrap();
        assert_ne!(sha, wt.base);
        assert_eq!(head(&root).unwrap(), wt.base);
    }

    #[test]
    fn worktree_from_older_base_excludes_later_files() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let old_base = head(&root).unwrap();
        std::fs::write(root.join("later.txt"), "later\n").unwrap();
        commit_all(&root, "add later").unwrap();

        let wt = create_worktree(&root, "from-old", &old_base).unwrap();
        assert_eq!(wt.base, old_base);
        assert!(!wt.path.join("later.txt").exists());
        assert!(wt.path.join("README.md").exists());
    }

    #[test]
    fn remove_worktree_deletes_path_and_branch() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();
        let wt = create_worktree(&root, "scratch", &base).unwrap();
        remove_worktree(&root, &wt).unwrap();
        assert!(!wt.path.exists());
        assert!(!branch_exists(&root, &wt.branch));
    }

    #[test]
    fn resolve_rev_fails_on_unknown_revision() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        assert!(resolve_rev(&root, "not-a-real-rev").is_err());
        assert!(resolve_rev(&root, "HEAD").is_ok());
    }
}
