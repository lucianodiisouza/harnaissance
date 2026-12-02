//! Updating a `harn serve` that runs from its own source checkout: pull,
//! build, then restart in place once no agent is working.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;

/// Where this binary was built from: `<repo>/target/<profile>/harn`.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub repo: PathBuf,
    pub release: bool,
}

impl Source {
    /// The checkout this binary came from, if it runs from one.
    pub fn of_this_binary() -> Option<Self> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        Self::of(&exe)
    }

    pub fn of(exe: &Path) -> Option<Self> {
        let profile = exe.parent()?;
        let release = match profile.file_name()?.to_str()? {
            "debug" => false,
            "release" => true,
            _ => return None,
        };
        let target = profile.parent()?;
        if target.file_name()? != "target" {
            return None;
        }
        let repo = target.parent()?;
        (repo.join("crates/harn/Cargo.toml").is_file() && repo.join(".git").exists()).then(|| {
            Self {
                repo: repo.to_path_buf(),
                release,
            }
        })
    }
}

/// What the update is doing, for the board.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// `idle`, `checking`, `pulling`, `building`, `waiting` (for running
    /// agents to finish), `restarting` or `failed`.
    pub step: String,
    /// One line on the last outcome or the current step.
    pub message: String,
    /// Commits on the upstream branch that are not here, after a check.
    pub behind: Option<u32>,
    /// The last lines of the command that failed.
    pub log: Vec<String>,
}

/// The checkout's commit, and whether it has local edits.
pub fn version(repo: &Path) -> Result<(String, bool)> {
    let head = git(repo, &["rev-parse", "--short", "HEAD"])?;
    let dirty = !git(repo, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    Ok((head, dirty))
}

/// Fetches and counts the upstream commits not here yet.
pub fn behind(repo: &Path) -> Result<u32> {
    git(repo, &["fetch", "--quiet"])?;
    let n = git(repo, &["rev-list", "--count", "HEAD..@{upstream}"])?;
    n.parse().context("rev-list --count")
}

/// Pulls (fast-forward only) and builds harn, and the web app when `web` is
/// the checkout's own `web/dist`. `step` reports progress.
pub fn pull_and_build(
    src: &Source,
    web: Option<&Path>,
    step: &mut dyn FnMut(&str, &str),
) -> Result<()> {
    let repo = &src.repo;
    step("pulling", "Pulling the latest commits");
    let before = git(repo, &["rev-parse", "HEAD"])?;
    git(repo, &["pull", "--ff-only", "--quiet"])?;
    let after = git(repo, &["rev-parse", "HEAD"])?;

    build_cargo(repo, src.release, step)?;

    let own_web = web
        .and_then(|w| w.canonicalize().ok())
        .is_some_and(|w| repo.join("web/dist").canonicalize().ok().as_deref() == Some(w.as_path()));
    if own_web {
        let deps_changed = before != after
            && !git(
                repo,
                &[
                    "diff",
                    "--name-only",
                    &before,
                    &after,
                    "--",
                    "web/package.json",
                    "web/package-lock.json",
                ],
            )?
            .is_empty();
        build_web_app(repo, deps_changed, step)?;
    }
    Ok(())
}

/// Builds the `harn` package in `repo` at whatever revision is checked out
/// there, returning the built binary's path. Shared by [`pull_and_build`]
/// and `versions::build_artifact`, which builds a worktree pinned to a
/// specific revision instead of pulling first.
pub fn build_cargo(
    repo: &Path,
    release: bool,
    step: &mut dyn FnMut(&str, &str),
) -> Result<PathBuf> {
    step("building", "Building harn");
    let cargo =
        find_cargo().ok_or_else(|| anyhow!("cargo not found: set CARGO or put it on PATH"))?;
    let mut build = Command::new(&cargo);
    build.args(["build", "-p", "harn"]).current_dir(repo);
    // A toolchain's cargo finds rustc next to it only through PATH.
    if let Some(dir) = cargo.parent() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path));
        build.env("PATH", std::env::join_paths(dirs)?);
    }
    if release {
        build.arg("--release");
    }
    run(build)?;
    let profile = if release { "release" } else { "debug" };
    Ok(repo.join("target").join(profile).join("harn"))
}

/// Builds `repo/web`, installing its packages first when `install_deps` is
/// set or `node_modules` is missing. Returns `web/dist`.
pub fn build_web_app(
    repo: &Path,
    install_deps: bool,
    step: &mut dyn FnMut(&str, &str),
) -> Result<PathBuf> {
    let web_dir = repo.join("web");
    if install_deps || !web_dir.join("node_modules").exists() {
        step("building", "Installing the web app's packages");
        run(npm(&web_dir, &["ci"]))?;
    }
    step("building", "Building the web app");
    run(npm(&web_dir, &["run", "build"]))?;
    Ok(web_dir.join("dist"))
}

/// Replaces this process with a fresh run of the same binary and arguments.
#[cfg(unix)]
pub fn restart() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // Only returns on failure.
    let e = Command::new(exe).args(args).exec();
    Err(e).context("restart")
}

/// No `exec` outside Unix: run the new binary, wait for it, exit with its code.
#[cfg(not(unix))]
pub fn restart() -> Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let status = Command::new(exe).args(args).status().context("restart")?;
    std::process::exit(status.code().unwrap_or(1));
}

fn npm(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("npm");
    c.args(args).current_dir(dir);
    c
}

/// Homebrew installs rustup keg-only: its cargo is not linked into PATH.
const BREW_RUSTUP: &[&str] = &["/opt/homebrew/opt/rustup/bin", "/usr/local/opt/rustup/bin"];

/// A `PATH` with cargo's folder in front, when `path` has no cargo of its
/// own; None when it already has one, or `cargo` is unknown. A server started
/// by launchd or a GUI gets a short PATH, and every check and agent inherits it.
pub fn path_with_cargo(path: Option<&OsStr>, cargo: Option<&Path>) -> Option<OsString> {
    let path = path.unwrap_or_default();
    if std::env::split_paths(path).any(|d| d.join("cargo").is_file()) {
        return None;
    }
    let dir = cargo?.parent()?;
    let dirs = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(path));
    std::env::join_paths(dirs).ok()
}

/// Where cargo is: `$CARGO`, then `PATH`, `~/.cargo/bin`, Homebrew's
/// keg-only rustup, then the rustup toolchains.
pub fn find_cargo() -> Option<PathBuf> {
    if let Some(c) = std::env::var_os("CARGO") {
        return Some(c.into());
    }
    let on_path = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("cargo"))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut toolchains: Vec<PathBuf> = std::fs::read_dir(home.join(".rustup/toolchains"))
        .map(|d| d.flatten().map(|e| e.path().join("bin/cargo")).collect())
        .unwrap_or_default();
    // Stable first.
    toolchains.sort_by_key(|p| !p.to_string_lossy().contains("/stable-"));
    on_path
        .into_iter()
        .chain([home.join(".cargo/bin/cargo")])
        .chain(BREW_RUSTUP.iter().map(|d| Path::new(d).join("cargo")))
        .chain(toolchains)
        .find(|p| p.is_file())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    c.args(args).current_dir(repo);
    run(c)
}

/// Runs `c`; on failure the error carries the last lines of its output.
fn run(mut c: Command) -> Result<String> {
    let what = format!("{:?}", c.get_program());
    let out = c.output().with_context(|| format!("cannot start {what}"))?;
    if !out.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let tail: Vec<&str> = text
            .lines()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        bail!(
            "{} {}\n{}",
            what.trim_matches('"'),
            out.status,
            tail.join("\n")
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_cargo_in_front_only_when_path_has_none() {
        let d = tempfile::tempdir().unwrap();
        let (bin, other) = (d.path().join("rustup/bin"), d.path().join("usr/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let cargo = bin.join("cargo");
        std::fs::write(&cargo, "").unwrap();
        let short = std::env::join_paths([&other]).unwrap();

        let path = path_with_cargo(Some(&short), Some(&cargo)).unwrap();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(dirs, [bin.clone(), other.clone()]);
        // Already there, or nothing to add: PATH stays as it is.
        assert_eq!(path_with_cargo(Some(&path), Some(&cargo)), None);
        assert_eq!(path_with_cargo(Some(&short), None), None);
        assert!(path_with_cargo(None, Some(&cargo)).is_some());
    }

    #[test]
    fn finds_the_checkout_a_binary_was_built_in() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("crates/harn")).unwrap();
        std::fs::write(repo.join("crates/harn/Cargo.toml"), "").unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let s = Source::of(&repo.join("target/release/harn")).unwrap();
        assert_eq!(s.repo, repo);
        assert!(s.release);
        assert!(!Source::of(&repo.join("target/debug/harn")).unwrap().release);
        assert_eq!(Source::of(&repo.join("bin/harn")), None);
        assert_eq!(Source::of(Path::new("/usr/local/bin/harn")), None);
    }
}
