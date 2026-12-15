//! Shells out to the `gh` CLI for GitHub pull requests.

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::Value;

fn run(dir: &Path, cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .current_dir(dir)
        .output()
        .context("failed to run gh")?;
    if !out.status.success() {
        bail!(
            "gh {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Opens a pull request for `branch` and returns its URL.
pub fn create_pr(dir: &Path, branch: &str, title: &str, body: &str) -> Result<String> {
    create_pr_with(dir, "gh", branch, title, body)
}

fn create_pr_with(dir: &Path, cmd: &str, branch: &str, title: &str, body: &str) -> Result<String> {
    let out = run(
        dir,
        cmd,
        &[
            "pr", "create", "--title", title, "--body", body, "--head", branch,
        ],
    )?;
    out.lines()
        .rev()
        .find(|l| l.starts_with("http"))
        .map(str::to_string)
        .with_context(|| format!("could not find a PR URL in gh's output: {out}"))
}

/// The pull request's state: `OPEN`, `MERGED` or `CLOSED`.
pub fn pr_state(dir: &Path, url: &str) -> Result<String> {
    pr_state_with(dir, "gh", url)
}

fn pr_state_with(dir: &Path, cmd: &str, url: &str) -> Result<String> {
    let out = run(dir, cmd, &["pr", "view", url, "--json", "state"])?;
    let v: Value = serde_json::from_str(&out).context("invalid gh pr view output")?;
    v["state"]
        .as_str()
        .map(str::to_string)
        .context("gh pr view: no state field")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `gh` that logs its arguments (one per line, so none are lost
    /// to word-splitting) to `log` and prints `output` on stdout.
    fn stub(
        dir: &std::path::Path,
        name: &str,
        log: &std::path::Path,
        output: &str,
    ) -> std::path::PathBuf {
        let script = dir.join(name);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do echo \"$a\"; done > \"{}\"\necho '{output}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn create_pr_parses_the_url_and_passes_the_right_arguments() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("args.log");
        let script = stub(
            d.path(),
            "fake-gh",
            &log,
            "https://github.com/acme/widgets/pull/42",
        );
        let url = create_pr_with(
            d.path(),
            &script.to_string_lossy(),
            "harn/x",
            "Add thing",
            "does a thing",
        )
        .unwrap();
        assert_eq!(url, "https://github.com/acme/widgets/pull/42");
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "pr",
                "create",
                "--title",
                "Add thing",
                "--body",
                "does a thing",
                "--head",
                "harn/x"
            ],
        );
    }

    #[test]
    fn pr_state_reads_the_state_field() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("args.log");
        let script = stub(d.path(), "fake-gh", &log, r#"{"state":"MERGED"}"#);
        let state = pr_state_with(
            d.path(),
            &script.to_string_lossy(),
            "https://github.com/acme/widgets/pull/42",
        )
        .unwrap();
        assert_eq!(state, "MERGED");
    }
}
