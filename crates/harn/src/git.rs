//! Thin wrappers over the `git` CLI. One worktree and one branch per task.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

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

pub fn branch_exists(root: &Path, branch: &str) -> bool {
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

/// Serializes `git worktree add` calls process-wide. `App::tick` (serve.rs)
/// spawns one thread per picked task and each calls `create_worktree`; without
/// this lock, concurrent calls race both on picking a free branch/path name
/// (the check-then-act below) and inside `git` itself, which can corrupt its
/// own `.git/worktrees/<name>/commondir` bookkeeping when two `worktree add`
/// run at once against the same repo (verified in
/// `concurrent_create_worktree_with_distinct_slugs_all_succeed`, which fails
/// intermittently without this lock even though every slug is distinct).
static WORKTREE_LOCK: Mutex<()> = Mutex::new(());

/// Creates branch `harn/<slug>` (or `harn/<slug>-2`, `-3`… if taken) from `base`
/// (a resolved commit hash), checked out in `<root>/.harn/worktrees/<name>`.
pub fn create_worktree(root: &Path, slug: &str, base: &str) -> Result<Worktree> {
    let _guard = WORKTREE_LOCK.lock().unwrap();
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

/// Puts a worktree back at `path` from an existing `branch` (no `-b`), after
/// [`remove_worktree_keep_branch`] took it away.
pub fn restore_worktree(root: &Path, path: &Path, branch: &str) -> Result<()> {
    let _guard = WORKTREE_LOCK.lock().unwrap();
    let path_str = path.to_str().context("worktree path is not UTF-8")?;
    git(root, &["worktree", "prune"])?;
    git(root, &["worktree", "add", "-q", path_str, branch])?;
    Ok(())
}

/// Removes only the worktree, keeping its branch. Refuses when the tree has
/// uncommitted changes.
pub fn remove_worktree_keep_branch(root: &Path, path: &Path) -> Result<()> {
    if path.exists() && has_changes(path)? {
        bail!("{} has uncommitted changes", path.display());
    }
    let _guard = WORKTREE_LOCK.lock().unwrap();
    let path_str = path.to_str().context("worktree path is not UTF-8")?;
    if path.exists() {
        git(root, &["worktree", "remove", "--force", path_str])?;
    }
    git(root, &["worktree", "prune"])?;
    Ok(())
}

/// Keeps `.harn/` out of git through `.git/info/exclude`.
pub fn exclude_harn_dir(root: &Path) -> Result<()> {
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

/// Repo-relative paths of tracked files plus untracked files that are not
/// ignored, for the index.
pub fn list_files(root: &Path) -> Result<Vec<PathBuf>> {
    let out = git(
        root,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )?;
    Ok(out.lines().map(PathBuf::from).collect())
}

/// Blob ids recorded in git's index right now, keyed by repo-relative path.
/// Valid for a file's current contents only when the file is not dirty (see
/// [`dirty_files`]).
pub fn index_hashes(root: &Path) -> Result<HashMap<PathBuf, String>> {
    let out = git(root, &["ls-files", "-s"])?;
    let mut map = HashMap::new();
    for line in out.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let Some(hash) = meta.split_whitespace().nth(1) else {
            continue;
        };
        map.insert(PathBuf::from(path), hash.to_string());
    }
    Ok(map)
}

/// Repo-relative paths of tracked files whose working copy differs from
/// git's index.
pub fn dirty_files(root: &Path) -> Result<HashSet<PathBuf>> {
    let out = git(root, &["diff", "--name-only"])?;
    Ok(out.lines().map(PathBuf::from).collect())
}

/// Git blob ids for the given files' current working-tree contents,
/// computed in one batched `git hash-object` call.
pub fn hash_object_batch(root: &Path, paths: &[PathBuf]) -> Result<HashMap<PathBuf, String>> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin-paths"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to run git hash-object")?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .context("no stdin for git hash-object")?;
        for p in paths {
            writeln!(stdin, "{}", p.display())?;
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let hashes = String::from_utf8_lossy(&out.stdout);
    Ok(paths
        .iter()
        .cloned()
        .zip(hashes.lines().map(str::to_string))
        .collect())
}

/// Creates `dir` if needed and runs `git init -b main` in it.
pub fn init(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    git(dir, &["init", "-q", "-b", "main"])?;
    Ok(())
}

/// Stages everything and makes the first commit, with a fallback identity
/// so it works where git has no global `user.name`/`user.email`. A real
/// configured identity wins. Returns the commit hash.
pub fn first_commit(dir: &Path, message: &str) -> Result<String> {
    git(dir, &["add", "-A"])?;
    let name = git(dir, &["config", "user.name"]).unwrap_or_default();
    let email = git(dir, &["config", "user.email"]).unwrap_or_default();
    let mut args: Vec<&str> = Vec::new();
    if name.is_empty() {
        args.extend(["-c", "user.name=harn"]);
    }
    if email.is_empty() {
        args.extend(["-c", "user.email=harn@localhost"]);
    }
    args.extend(["commit", "-q", "--allow-empty", "-m", message]);
    git(dir, &args)?;
    head(dir)
}

/// Stages everything and commits. Returns the new commit hash.
pub fn commit_all(dir: &Path, message: &str) -> Result<String> {
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", message])?;
    head(dir)
}

/// `git diff --stat` and the full patch of `branch` against `base`.
pub fn diff(root: &Path, base: &str, branch: &str) -> Result<(String, String)> {
    // Three dots: against the merge base, so main moving on never reads as the
    // branch deleting main's newer work.
    let range = format!("{base}...{branch}");
    let stat = git(root, &["diff", "--stat", &range])?;
    let patch = git(root, &["diff", &range])?;
    Ok((stat, patch))
}

/// Pushes `branch` to `origin`, creating or updating the remote branch.
pub fn push(dir: &Path, branch: &str) -> Result<()> {
    git(dir, &["push", "-u", "origin", branch])?;
    Ok(())
}

/// Merges `branch` into the branch checked out at `root`: fast-forward when
/// possible, a merge commit otherwise. On a conflict the merge is aborted and
/// the checkout is left as it was. Returns the new HEAD.
pub fn merge(root: &Path, branch: &str) -> Result<String> {
    if git(root, &["merge", "--ff-only", "-q", branch]).is_err() {
        let msg = format!("harn: merge {branch}");
        if let Err(e) = git(root, &["merge", "--no-ff", "-q", "-m", &msg, branch]) {
            let _ = git(root, &["merge", "--abort"]);
            return Err(e.context(format!("could not merge {branch}")));
        }
    }
    head(root)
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
    fn init_makes_a_repo_on_main_with_one_commit() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("a").join("b");
        init(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# b\n").unwrap();
        first_commit(&dir, "Initial commit").unwrap();
        assert_eq!(
            git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
            "main"
        );
        assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]).unwrap(), "1");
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
    fn diffs_and_merges_a_task_branch() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();
        let wt = create_worktree(&root, "edit", &base).unwrap();
        std::fs::write(wt.path.join("new.txt"), "x\n").unwrap();
        commit_all(&wt.path, "add new").unwrap();
        let (stat, patch) = diff(&root, &base, &wt.branch).unwrap();
        assert!(stat.contains("new.txt"));
        assert!(patch.contains("+x"));
        let new_head = merge(&root, &wt.branch).unwrap();
        assert_eq!(new_head, head(&wt.path).unwrap(), "fast-forward");
        assert!(root.join("new.txt").exists());
        remove_worktree(&root, &wt).unwrap();
    }

    #[test]
    fn diff_ignores_work_main_gained_after_the_branch_was_cut() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();
        let wt = create_worktree(&root, "edit", &base).unwrap();
        std::fs::write(wt.path.join("mine.txt"), "mine\n").unwrap();
        commit_all(&wt.path, "mine").unwrap();
        std::fs::write(root.join("newer.txt"), "newer\n").unwrap();
        commit_all(&root, "main moves on").unwrap();
        let (stat, patch) = diff(&root, "main", &wt.branch).unwrap();
        assert!(stat.contains("mine.txt"));
        assert!(patch.contains("+mine"));
        assert!(
            !patch.contains("newer"),
            "main's newer work is not in the diff"
        );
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

    /// Mirrors `max_parallel`'s cap: this many tasks can be picked at once,
    /// each calling `create_worktree` for its own card.
    #[test]
    fn concurrent_create_worktree_with_distinct_slugs_all_succeed() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();

        let results: Vec<_> = std::thread::scope(|scope| {
            (0..16)
                .map(|i| {
                    let root = &root;
                    let base = &base;
                    scope.spawn(move || create_worktree(root, &format!("task-{i}"), base))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });

        let worktrees: Vec<Worktree> = results
            .into_iter()
            .map(|r| r.expect("distinct slugs never collide, even run concurrently"))
            .collect();
        let branches: HashSet<_> = worktrees.iter().map(|w| w.branch.clone()).collect();
        let paths: HashSet<_> = worktrees.iter().map(|w| w.path.clone()).collect();
        assert_eq!(branches.len(), 16, "every branch is distinct");
        assert_eq!(paths.len(), 16, "every path is distinct");
    }

    /// The actual race window: two task IDs are always unique in practice, but
    /// if the same slug were ever reused concurrently, `WORKTREE_LOCK`
    /// serializes the whole check-then-act-and-add sequence per call, so the
    /// retry loop's `-2`, `-3`… fallback always sees an up-to-date picture and
    /// every call still succeeds with a distinct branch.
    #[test]
    fn concurrent_create_worktree_with_the_same_slug_all_succeed() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let base = head(&root).unwrap();

        let results: Vec<_> = std::thread::scope(|scope| {
            (0..16)
                .map(|_| {
                    let root = &root;
                    let base = &base;
                    scope.spawn(move || create_worktree(root, "dup", base))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });

        let worktrees: Vec<Worktree> = results
            .into_iter()
            .map(|r| r.expect("the lock serializes same-slug retries so every call succeeds"))
            .collect();
        let branches: HashSet<_> = worktrees.iter().map(|w| w.branch.clone()).collect();
        assert_eq!(branches.len(), 16, "every branch is distinct");
    }

    #[test]
    fn push_sends_the_branch_to_origin() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "--bare"]).unwrap();
        git(
            &root,
            &["remote", "add", "origin", &origin.path().to_string_lossy()],
        )
        .unwrap();
        let base = head(&root).unwrap();
        let wt = create_worktree(&root, "ship", &base).unwrap();
        std::fs::write(wt.path.join("new.txt"), "x\n").unwrap();
        commit_all(&wt.path, "add new").unwrap();

        push(&wt.path, &wt.branch).unwrap();

        let remote_branches = git(&root, &["ls-remote", "--heads", "origin"]).unwrap();
        assert!(remote_branches.contains(&wt.branch));
    }

    #[test]
    fn resolve_rev_fails_on_unknown_revision() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        assert!(resolve_rev(&root, "not-a-real-rev").is_err());
        assert!(resolve_rev(&root, "HEAD").is_ok());
    }

    #[test]
    fn list_files_includes_tracked_and_untracked_not_ignored() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("untracked.txt"), "x\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "x\n").unwrap();
        let files = list_files(&root).unwrap();
        assert!(files.contains(&PathBuf::from("README.md")));
        assert!(files.contains(&PathBuf::from("untracked.txt")));
        assert!(!files.contains(&PathBuf::from("ignored.txt")));
    }

    #[test]
    fn index_hashes_and_dirty_files_reflect_working_tree_state() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let hashes = index_hashes(&root).unwrap();
        assert!(hashes.contains_key(&PathBuf::from("README.md")));
        assert!(dirty_files(&root).unwrap().is_empty());

        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        assert!(dirty_files(&root)
            .unwrap()
            .contains(&PathBuf::from("README.md")));
    }

    #[test]
    fn hash_object_batch_matches_index_hash_for_clean_file() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        let hashes = index_hashes(&root).unwrap();
        let expected = hashes.get(&PathBuf::from("README.md")).unwrap();
        let computed = hash_object_batch(&root, &[PathBuf::from("README.md")]).unwrap();
        assert_eq!(computed.get(&PathBuf::from("README.md")).unwrap(), expected);
    }
}
