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

/// A comment on a pull request.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
}

/// The conversation comments on the pull request.
pub fn pr_comments(dir: &Path, url: &str) -> Result<Vec<Comment>> {
    pr_comments_with(dir, "gh", url)
}

fn pr_comments_with(dir: &Path, cmd: &str, url: &str) -> Result<Vec<Comment>> {
    let out = run(dir, cmd, &["pr", "view", url, "--json", "comments"])?;
    let v: Value = serde_json::from_str(&out).context("invalid gh pr view output")?;
    let items = v["comments"].as_array().cloned().unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|c| {
            Some(Comment {
                id: c["id"].as_str()?.to_string(),
                author: c["author"]["login"].as_str().unwrap_or("").to_string(),
                body: c["body"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect())
}

/// The log of the failed steps of the Actions run a check links to.
pub fn failed_log(dir: &Path, link: &str) -> Result<String> {
    failed_log_with(dir, "gh", link)
}

fn failed_log_with(dir: &Path, cmd: &str, link: &str) -> Result<String> {
    let id: String = link
        .split("/runs/")
        .nth(1)
        .map(|r| r.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    if id.is_empty() {
        bail!("no Actions run in the check link {link:?}");
    }
    run(dir, cmd, &["run", "view", &id, "--log-failed"])
}

/// An open GitHub issue, as `gh issue list` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
}

/// Open issues carrying `label`, at most 50.
pub fn list_issues(dir: &Path, label: &str) -> Result<Vec<Issue>> {
    list_issues_with(dir, "gh", label)
}

fn list_issues_with(dir: &Path, cmd: &str, label: &str) -> Result<Vec<Issue>> {
    let out = run(
        dir,
        cmd,
        &[
            "issue",
            "list",
            "--label",
            label,
            "--state",
            "open",
            "--json",
            "number,title,body,url",
            "--limit",
            "50",
        ],
    )?;
    let v: Value = serde_json::from_str(&out).context("invalid gh issue list output")?;
    let items = v.as_array().context("gh issue list: expected an array")?;
    let s = |n: &Value, k: &str| n[k].as_str().unwrap_or("").to_string();
    Ok(items
        .iter()
        .filter_map(|n| {
            Some(Issue {
                number: n["number"].as_u64()?,
                title: s(n, "title"),
                body: s(n, "body"),
                url: s(n, "url"),
            })
        })
        .collect())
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
    fn list_issues_passes_the_label_and_parses_the_json() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("args.log");
        let script = stub(
            d.path(),
            "fake-gh",
            &log,
            r#"[{"number":7,"title":"Fix it","body":null,"url":"https://github.com/a/b/issues/7"},{"title":"no number"}]"#,
        );
        let issues = list_issues_with(d.path(), &script.to_string_lossy(), "harn").unwrap();
        assert_eq!(
            issues,
            vec![Issue {
                number: 7,
                title: "Fix it".into(),
                body: String::new(),
                url: "https://github.com/a/b/issues/7".into()
            }]
        );
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "issue",
                "list",
                "--label",
                "harn",
                "--state",
                "open",
                "--json",
                "number,title,body,url",
                "--limit",
                "50"
            ],
        );
    }

    #[test]
    fn pr_comments_and_failed_log_use_gh() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("args.log");
        let script = stub(
            d.path(),
            "fake-gh",
            &log,
            r#"{"comments":[{"id":"IC_1","author":{"login":"ann"},"body":"@harn hi"},{"body":"no id"}]}"#,
        );
        let cs = pr_comments_with(d.path(), &script.to_string_lossy(), "u").unwrap();
        assert_eq!(
            cs,
            vec![Comment {
                id: "IC_1".into(),
                author: "ann".into(),
                body: "@harn hi".into()
            }]
        );
        failed_log_with(
            d.path(),
            &script.to_string_lossy(),
            "https://github.com/a/b/actions/runs/123/job/9",
        )
        .unwrap();
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            ["run", "view", "123", "--log-failed"]
        );
        assert!(failed_log_with(d.path(), "gh", "https://x/y").is_err());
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
