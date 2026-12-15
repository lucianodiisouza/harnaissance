//! Landing a card's branch on the base without touching the user's checkout
//! first. The merge happens in a scratch worktree (checks run there when it is
//! a real merge), the base branch moves with a compare-and-swap `update-ref`,
//! and only then is the checkout brought along, file by file, skipping any
//! file the user has local changes in. Local changes never block a merge and
//! are never overwritten.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};

use crate::checks;
use crate::git::{exclude_harn_dir, git, HARN_DIR};

/// A merge failure a caller can tell apart from the rest: a real conflict,
/// recoverable only by rebasing the branch, as opposed to a transient
/// failure (a lost race, a flaky check) worth retrying as is.
#[derive(Debug, Clone, PartialEq)]
pub enum LandError {
    Conflict { base: String, files: Vec<String> },
}

impl std::fmt::Display for LandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LandError::Conflict { base, files } => write!(
                f,
                "conflicts with {base} in {}; send it back to the agent or merge by hand",
                files.join(", ")
            ),
        }
    }
}

impl std::error::Error for LandError {}

#[derive(Debug, Clone, PartialEq)]
pub struct Landed {
    /// The base branch that moved.
    pub base: String,
    /// Its new tip.
    pub head: String,
    /// Files changed by the merge that the checkout still has the user's own
    /// version of. Empty when the checkout was brought fully up to date.
    pub kept: Vec<String>,
}

impl Landed {
    /// What to tell the board about the checkout, if anything.
    pub fn checkout_note(&self) -> Option<String> {
        if self.kept.is_empty() {
            return None;
        }
        let n = self.kept.len();
        let shown: Vec<&str> = self.kept.iter().take(5).map(String::as_str).collect();
        let more = if n > 5 {
            format!(" and {} more", n - 5)
        } else {
            String::new()
        };
        Some(format!(
            "The checkout has local changes in {}{more}, so those were left as they are. \
             {} moved anyway; your copy of {} predates the merge. Compare with \
             `git diff HEAD -- <file>` and keep what you need before committing.",
            shown.join(", "),
            self.base,
            if n == 1 { "that file" } else { "those files" },
        ))
    }
}

fn lines(s: String) -> impl Iterator<Item = String> {
    s.lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Merges `branch` into the checked-out branch of `root`. A fast-forward
/// needs no checks (the branch already passed them); a real merge runs
/// `checks_` in a scratch worktree and lands only if they pass.
pub fn land(root: &Path, branch: &str, checks_: &[String]) -> Result<Landed> {
    let base = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| anyhow!("HEAD is detached: no branch to merge into"))?;
    let base_ref = format!("refs/heads/{base}");
    let old = git(root, &["rev-parse", &base_ref])?;
    let tip = git(root, &["rev-parse", &format!("{branch}^{{commit}}")])
        .with_context(|| format!("no branch {branch}"))?;

    let new = if git(root, &["merge-base", "--is-ancestor", &old, &tip]).is_ok() {
        tip
    } else {
        merge_in_scratch(root, &base, &old, branch, checks_)?
    };

    // Moves only if the base is still where we merged from.
    git(
        root,
        &[
            "update-ref",
            "-m",
            &format!("harn: merge {branch}"),
            &base_ref,
            &new,
            &old,
        ],
    )
    .with_context(|| format!("{base} moved while merging {branch}; try again"))?;

    let kept = bring_checkout(root, &old, &new)?;
    Ok(Landed {
        base,
        head: new,
        kept,
    })
}

fn merge_in_scratch(
    root: &Path,
    base: &str,
    old: &str,
    branch: &str,
    checks_: &[String],
) -> Result<String> {
    exclude_harn_dir(root)?;
    let wt = root.join(HARN_DIR).join("worktrees").join("land-merge");
    let wt_s = wt.to_string_lossy().into_owned();
    if wt.exists() {
        let _ = git(root, &["worktree", "remove", "--force", &wt_s]);
        let _ = std::fs::remove_dir_all(&wt);
    }
    let _ = git(root, &["worktree", "prune"]);
    git(
        root,
        &["worktree", "add", "--quiet", "--detach", &wt_s, old],
    )?;
    let merged = (|| -> Result<String> {
        let msg = format!("harn: merge {branch}");
        if git(&wt, &["merge", "--no-ff", "--quiet", "-m", &msg, branch]).is_err() {
            let files = git(&wt, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
            let _ = git(&wt, &["merge", "--abort"]);
            let files: Vec<String> = files.lines().map(String::from).collect();
            if files.is_empty() {
                bail!("could not merge {branch} into {base}");
            }
            return Err(LandError::Conflict {
                base: base.to_string(),
                files,
            }
            .into());
        }
        let results = checks::run_all(&wt, checks_, None)?;
        if !results.iter().all(|r| r.ok) {
            bail!(
                "merged with {base}, the checks fail:\n{}",
                checks::feedback(&results)
            );
        }
        git(&wt, &["rev-parse", "HEAD"])
    })();
    let _ = git(root, &["worktree", "remove", "--force", &wt_s]);
    merged
}

/// The base already points at `new`; moves the index and the files from
/// `old` to `new`, except files the user has local changes in. Returns those.
fn bring_checkout(root: &Path, old: &str, new: &str) -> Result<Vec<String>> {
    let changed: Vec<String> = lines(git(
        root,
        &["diff", "--name-only", "--no-renames", old, new],
    )?)
    .collect();
    // HEAD is `new` now, but the checkout still holds `old`: compare to that.
    let unstaged: HashSet<String> = lines(git(root, &["diff", "--name-only"])?).collect();
    let staged: HashSet<String> =
        lines(git(root, &["diff", "--name-only", "--cached", old])?).collect();
    let untracked: HashSet<String> =
        lines(git(root, &["ls-files", "--others", "--exclude-standard"])?).collect();
    let local = |p: &String| unstaged.contains(p) || staged.contains(p) || untracked.contains(p);
    let mut kept: Vec<String> = changed.iter().filter(|p| local(p)).cloned().collect();
    kept.sort();

    if kept.is_empty() {
        // Two-tree merge: keeps unrelated staged and unstaged work.
        if git(root, &["read-tree", "-m", "-u", old, new]).is_ok() {
            return Ok(kept);
        }
    }
    for p in &changed {
        let in_new = git(root, &["cat-file", "-e", &format!("{new}:{p}")]).is_ok();
        if !local(p) {
            if in_new {
                git(root, &["checkout", new, "--", p])?;
            } else {
                let _ = std::fs::remove_file(root.join(p));
                let _ = git(
                    root,
                    &["rm", "--cached", "--quiet", "--ignore-unmatch", "--", p],
                );
            }
        } else if !staged.contains(p) && !untracked.contains(p) {
            // Index to the new tip, the user's file untouched: `git diff`
            // then shows exactly how their copy differs from the merge.
            git(root, &["reset", "--quiet", new, "--", p])?;
        }
        // Staged by the user: their index entry stays as it is.
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{commit_all, tests::temp_repo};

    /// A card branch off main that changes `file`.
    fn card(root: &Path, name: &str, file: &str, text: &str) {
        git(root, &["checkout", "-q", "-b", name]).unwrap();
        std::fs::write(root.join(file), text).unwrap();
        commit_all(root, &format!("card {name}")).unwrap();
        git(root, &["checkout", "-q", "main"]).unwrap();
    }

    fn read(root: &Path, file: &str) -> String {
        std::fs::read_to_string(root.join(file)).unwrap()
    }

    #[test]
    fn fast_forward_with_a_clean_checkout() {
        let repo = temp_repo();
        let r = repo.path();
        card(r, "harn/a", "a.txt", "card\n");
        let l = land(r, "harn/a", &["exit 1".into()]).unwrap();
        // A fast-forward skips the checks: the branch already passed them.
        assert_eq!(l.head, git(r, &["rev-parse", "harn/a"]).unwrap());
        assert_eq!(read(r, "a.txt"), "card\n");
        assert_eq!(git(r, &["status", "--porcelain"]).unwrap(), "");
        assert!(l.checkout_note().is_none());
    }

    #[test]
    fn local_changes_in_an_untouched_file_stay_and_the_checkout_moves() {
        let repo = temp_repo();
        let r = repo.path();
        card(r, "harn/a", "a.txt", "card\n");
        std::fs::write(r.join("README.md"), "mine\n").unwrap();
        std::fs::write(r.join("scratch.txt"), "untracked\n").unwrap();
        let l = land(r, "harn/a", &[]).unwrap();
        assert!(l.kept.is_empty());
        assert_eq!(read(r, "a.txt"), "card\n");
        assert_eq!(read(r, "README.md"), "mine\n");
        assert_eq!(read(r, "scratch.txt"), "untracked\n");
        let st = git(r, &["status", "--porcelain"]).unwrap();
        assert_eq!(st, "M README.md\n?? scratch.txt");
    }

    #[test]
    fn local_changes_in_a_touched_file_are_kept_and_the_ref_moves_anyway() {
        let repo = temp_repo();
        let r = repo.path();
        card(r, "harn/a", "README.md", "card\n");
        // A second file the card touches, clean here: it still updates.
        git(r, &["checkout", "-q", "harn/a"]).unwrap();
        std::fs::write(r.join("b.txt"), "card b\n").unwrap();
        commit_all(r, "card b").unwrap();
        git(r, &["checkout", "-q", "main"]).unwrap();
        std::fs::write(r.join("README.md"), "mine\n").unwrap();

        let l = land(r, "harn/a", &[]).unwrap();
        assert_eq!(git(r, &["rev-parse", "main"]).unwrap(), l.head);
        assert_eq!(l.kept, vec!["README.md".to_string()]);
        assert_eq!(read(r, "README.md"), "mine\n");
        assert_eq!(read(r, "b.txt"), "card b\n");
        let note = l.checkout_note().unwrap();
        assert!(
            note.contains("README.md") && note.contains("main moved"),
            "{note}"
        );
        // Only the user's file differs from the new tip.
        assert_eq!(git(r, &["status", "--porcelain"]).unwrap(), "M README.md");
    }

    #[test]
    fn a_real_merge_runs_the_checks_in_a_scratch_worktree() {
        let repo = temp_repo();
        let r = repo.path();
        card(r, "harn/a", "a.txt", "card\n");
        std::fs::write(r.join("base.txt"), "base\n").unwrap();
        commit_all(r, "base moved").unwrap();
        let before = git(r, &["rev-parse", "main"]).unwrap();

        let e = land(r, "harn/a", &["exit 1".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("checks fail"), "{e:#}");
        assert_eq!(git(r, &["rev-parse", "main"]).unwrap(), before);

        let l = land(r, "harn/a", &["test -f a.txt && test -f base.txt".into()]).unwrap();
        assert!(git(r, &["log", "-1", "--format=%s", "main"])
            .unwrap()
            .starts_with("harn: merge harn/a"));
        assert_eq!(read(r, "a.txt"), "card\n");
        assert!(l.kept.is_empty());
        assert_eq!(git(r, &["status", "--porcelain"]).unwrap(), "");
        assert_eq!(
            git(r, &["worktree", "list", "--porcelain"])
                .unwrap()
                .matches("worktree ")
                .count(),
            1
        );
    }

    #[test]
    fn a_conflict_leaves_everything_as_it_was() {
        let repo = temp_repo();
        let r = repo.path();
        card(r, "harn/a", "README.md", "card\n");
        std::fs::write(r.join("README.md"), "base\n").unwrap();
        commit_all(r, "base").unwrap();
        let before = git(r, &["rev-parse", "main"]).unwrap();
        let e = land(r, "harn/a", &[]).unwrap_err();
        assert!(
            format!("{e:#}").contains("conflicts with main in README.md"),
            "{e:#}"
        );
        match e.downcast_ref::<LandError>() {
            Some(LandError::Conflict { base, files }) => {
                assert_eq!(base, "main");
                assert_eq!(files, &["README.md".to_string()]);
            }
            other => panic!("expected a Conflict, got {other:?}"),
        }
        assert_eq!(git(r, &["rev-parse", "main"]).unwrap(), before);
        assert_eq!(git(r, &["status", "--porcelain"]).unwrap(), "");
    }
}
