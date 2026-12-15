//! Getting merged work to the remote. Never a force push: when the remote
//! moved, its commits come in through a merge made in a scratch worktree,
//! the checks run there like on a card, and only then does the branch move
//! and get pushed. Anything that goes wrong leaves the local commits as they
//! were, still waiting to be pushed.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;

use crate::checks;
use crate::git::git;

pub const REMOTE: &str = "origin";

/// The checked-out branch against its copy on the remote, as of the last fetch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub remote: String,
    pub branch: String,
    /// Local commits the remote does not have.
    pub ahead: u32,
    /// Remote commits not here yet.
    pub behind: u32,
}

fn branch(root: &Path) -> Option<String> {
    git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()
}

/// None when the repo has no `remote` or HEAD is detached.
pub fn state(root: &Path, remote: &str) -> Result<Option<State>> {
    if git(root, &["remote", "get-url", remote]).is_err() {
        return Ok(None);
    }
    let Some(branch) = branch(root) else {
        return Ok(None);
    };
    let theirs = format!("refs/remotes/{remote}/{branch}");
    let (ahead, behind) = if git(root, &["rev-parse", "--verify", "--quiet", &theirs]).is_ok() {
        let out = git(
            root,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("HEAD...{theirs}"),
            ],
        )?;
        let mut n = out.split_whitespace().map(|n| n.parse().unwrap_or(0));
        (n.next().unwrap_or(0), n.next().unwrap_or(0))
    } else {
        // Never pushed: every commit is new to the remote.
        (
            git(root, &["rev-list", "--count", "HEAD"])?
                .parse()
                .unwrap_or(0),
            0,
        )
    };
    Ok(Some(State {
        remote: remote.into(),
        branch,
        ahead,
        behind,
    }))
}

fn is_ancestor(root: &Path, a: &str, b: &str) -> bool {
    git(root, &["merge-base", "--is-ancestor", a, b]).is_ok()
}

/// Pushes the checked-out branch. When the remote has commits we lack, they
/// are merged in a scratch worktree, `checks` run there, and the branch
/// fast-forwards to that merge before the push. Returns what happened, for
/// the board.
pub fn push(root: &Path, remote: &str, checks_: &[String]) -> Result<String> {
    let branch = branch(root).ok_or_else(|| anyhow!("HEAD is detached: no branch to push"))?;
    let spec = format!("{branch}:{branch}");
    let first = match git(root, &["push", "--quiet", remote, &spec]) {
        Ok(_) => return Ok(format!("Pushed {branch} to {remote}.")),
        Err(e) => e,
    };
    // Why did it fail? Only a remote that moved is something we can fix.
    if git(root, &["fetch", "--quiet", remote, &branch]).is_err() {
        return Err(first.context(format!("could not push {branch} to {remote}")));
    }
    let theirs = format!("refs/remotes/{remote}/{branch}");
    if is_ancestor(root, &theirs, "HEAD") {
        // The remote did not move: auth, a protected branch, the network.
        return Err(first.context(format!("could not push {branch} to {remote}")));
    }
    if is_ancestor(root, "HEAD", &theirs) {
        git(root, &["merge", "--ff-only", "--quiet", &theirs])
            .context("the remote is ahead and the checkout could not fast-forward")?;
        return Ok(format!(
            "Nothing to push: {branch} caught up with {remote}."
        ));
    }

    let ours = git(root, &["rev-parse", "HEAD"])?;
    // Next to the cards' worktrees, which git and the index already skip.
    crate::git::exclude_harn_dir(root)?;
    let wt = root
        .join(crate::git::HARN_DIR)
        .join("worktrees")
        .join("push-merge");
    if wt.exists() {
        let _ = git(
            root,
            &["worktree", "remove", "--force", &wt.to_string_lossy()],
        );
        let _ = std::fs::remove_dir_all(&wt);
    }
    let wt_s = wt.to_string_lossy().into_owned();
    git(
        root,
        &["worktree", "add", "--quiet", "--detach", &wt_s, &theirs],
    )?;
    let merged = (|| -> Result<String> {
        let msg = format!("harn: merge {remote}/{branch}");
        if let Err(e) = git(&wt, &["merge", "--no-ff", "--quiet", "-m", &msg, &ours]) {
            let _ = git(&wt, &["merge", "--abort"]);
            return Err(e.context(format!(
                "{remote}/{branch} moved and its commits conflict with ours; merge them by hand"
            )));
        }
        let results = checks::run_all(&wt, checks_, None)?;
        if !results.iter().all(|r| r.ok) {
            bail!(
                "{remote}/{branch} moved, and with its commits merged the checks fail:\n{}",
                checks::feedback(&results)
            );
        }
        git(&wt, &["rev-parse", "HEAD"])
    })();
    let _ = git(root, &["worktree", "remove", "--force", &wt_s]);
    let merged = merged?;
    // Ours is a parent of the merge, so this only moves the branch forward.
    git(root, &["merge", "--ff-only", "--quiet", &merged])
        .context("could not move the checkout to the merge with the remote")?;
    git(root, &["push", "--quiet", remote, &spec])
        .with_context(|| format!("could not push {branch} to {remote}"))?;
    Ok(format!(
        "Pushed {branch} to {remote}, after merging the commits the remote had."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{commit_all, tests::temp_repo};

    /// A repo cloned from a bare remote, both with one commit.
    fn with_remote() -> (tempfile::TempDir, tempfile::TempDir) {
        let repo = temp_repo();
        let bare = tempfile::tempdir().unwrap();
        let b = bare.path().to_string_lossy().into_owned();
        git(bare.path(), &["init", "--quiet", "--bare", "-b", "main"]).unwrap();
        git(repo.path(), &["remote", "add", "origin", &b]).unwrap();
        git(repo.path(), &["push", "--quiet", "-u", "origin", "main"]).unwrap();
        (repo, bare)
    }

    /// Another clone that pushes `file` to the remote.
    fn someone_pushes(bare: &Path, file: &str) {
        let other = tempfile::tempdir().unwrap();
        let o = other.path();
        git(o, &["clone", "--quiet", &bare.to_string_lossy(), "."]).unwrap();
        git(o, &["config", "user.email", "o@example.com"]).unwrap();
        git(o, &["config", "user.name", "other"]).unwrap();
        git(o, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(o.join(file), "theirs\n").unwrap();
        commit_all(o, "theirs").unwrap();
        git(o, &["push", "--quiet", "origin", "main"]).unwrap();
    }

    fn commit(root: &Path, file: &str) {
        std::fs::write(root.join(file), "ours\n").unwrap();
        commit_all(root, &format!("harn: {file}")).unwrap();
    }

    /// `--git-dir` makes this an explicit bare operation: some setups (e.g.
    /// `safe.bareRepository = explicit`) refuse a bare repo found only by
    /// `cwd`.
    fn remote_head(bare: &Path) -> String {
        // `--git-dir` names the bare repo explicitly; newer git's
        // `safe.bareRepository` check otherwise refuses to treat the cwd as
        // one.
        git(bare, &["--git-dir=.", "rev-parse", "main"]).unwrap()
    }

    #[test]
    fn no_remote_has_no_state() {
        let repo = temp_repo();
        assert_eq!(state(repo.path(), REMOTE).unwrap(), None);
    }

    #[test]
    fn counts_and_pushes_local_commits() {
        let (repo, bare) = with_remote();
        let r = repo.path();
        commit(r, "a.txt");
        commit(r, "b.txt");
        assert_eq!(state(r, REMOTE).unwrap().unwrap().ahead, 2);
        let msg = push(r, REMOTE, &[]).unwrap();
        assert!(msg.starts_with("Pushed main to origin"), "{msg}");
        assert_eq!(state(r, REMOTE).unwrap().unwrap().ahead, 0);
        assert_eq!(
            remote_head(bare.path()),
            git(r, &["rev-parse", "HEAD"]).unwrap()
        );
    }

    #[test]
    fn merges_a_remote_that_moved_then_pushes_when_checks_pass() {
        let (repo, bare) = with_remote();
        let r = repo.path();
        someone_pushes(bare.path(), "theirs.txt");
        commit(r, "ours.txt");
        let msg = push(
            r,
            REMOTE,
            &["test -f theirs.txt && test -f ours.txt".into()],
        )
        .unwrap();
        assert!(msg.contains("after merging"), "{msg}");
        // Both sides are in the checkout and on the remote, with no force.
        assert!(r.join("theirs.txt").exists() && r.join("ours.txt").exists());
        let head = git(r, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(remote_head(bare.path()), head);
        assert!(git(r, &["log", "-1", "--format=%s"])
            .unwrap()
            .starts_with("harn: merge origin/main"));
        assert_eq!(
            git(r, &["worktree", "list", "--porcelain"])
                .unwrap()
                .matches("worktree ")
                .count(),
            1
        );
    }

    #[test]
    fn failing_checks_or_a_conflict_leave_everything_as_it_was() {
        let (repo, bare) = with_remote();
        let r = repo.path();
        someone_pushes(bare.path(), "theirs.txt");
        commit(r, "ours.txt");
        let before = git(r, &["rev-parse", "HEAD"]).unwrap();
        let remote_before = remote_head(bare.path());

        let e = push(r, REMOTE, &["exit 1".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("checks fail"), "{e:#}");
        assert_eq!(git(r, &["rev-parse", "HEAD"]).unwrap(), before);
        assert_eq!(remote_head(bare.path()), remote_before);

        // Same file on both sides: a conflict, never resolved for us.
        someone_pushes(bare.path(), "same.txt");
        commit(r, "same.txt");
        let e = push(r, REMOTE, &[]).unwrap_err();
        assert!(format!("{e:#}").contains("conflict"), "{e:#}");
        let s = state(r, REMOTE).unwrap().unwrap();
        assert_eq!((s.ahead, s.behind), (2, 2));
        assert_eq!(git(r, &["status", "--porcelain"]).unwrap(), "");
    }

    #[test]
    fn behind_only_fast_forwards() {
        let (repo, bare) = with_remote();
        someone_pushes(bare.path(), "theirs.txt");
        // A push of nothing new succeeds; fetch shows we are behind.
        let r = repo.path();
        git(r, &["fetch", "--quiet", "origin"]).unwrap();
        assert_eq!(state(r, REMOTE).unwrap().unwrap().behind, 1);
    }
}
