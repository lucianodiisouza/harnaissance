//! GitHub's view of the PRs harn opened for its cards: CI and review state,
//! fetched and cached through the `gh` CLI, and merging from the inbox.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One check GitHub ran on the PR (a check run or a status context).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub conclusion: String,
    /// Where GitHub shows the check (an Actions run URL for workflow checks).
    #[serde(default)]
    pub link: String,
}

impl Check {
    /// True when the check failed, errored, timed out or was cancelled.
    pub fn failed(&self) -> bool {
        FAILING.contains(&self.conclusion.as_str())
    }
}

/// What `gh pr view` says about a PR right now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStatus {
    pub title: String,
    pub url: String,
    pub state: String,
    pub mergeable: String,
    pub checks: Vec<Check>,
    /// False if any check failed, errored, timed out or was cancelled; true
    /// otherwise, including when a PR has no checks at all.
    pub checks_ok: bool,
}

const FAILING: [&str; 4] = ["FAILURE", "ERROR", "CANCELLED", "TIMED_OUT"];

/// Parses `gh pr view --json state,mergeable,statusCheckRollup,title,url`'s
/// output. Each entry of `statusCheckRollup` is either a check run (`name`,
/// `conclusion`) or a status context (`context`, `state`); both shapes are
/// read the same way here.
pub fn parse(json: &str) -> Result<PrStatus> {
    let v: Value = serde_json::from_str(json).context("invalid gh pr view output")?;
    let str_field = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let checks: Vec<Check> = v["statusCheckRollup"]
        .as_array()
        .map(|rollup| {
            rollup
                .iter()
                .map(|c| Check {
                    name: c["name"]
                        .as_str()
                        .or_else(|| c["context"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                    conclusion: c["conclusion"]
                        .as_str()
                        .or_else(|| c["state"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                    link: c["detailsUrl"]
                        .as_str()
                        .or_else(|| c["targetUrl"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let checks_ok = !checks
        .iter()
        .any(|c| FAILING.contains(&c.conclusion.as_str()));
    Ok(PrStatus {
        title: str_field("title"),
        url: str_field("url"),
        state: str_field("state"),
        mergeable: str_field("mergeable"),
        checks,
        checks_ok,
    })
}

/// Shells out to `gh pr view <url>` for the PR's current state.
pub fn fetch(url: &str) -> Result<PrStatus> {
    let out = Command::new("gh")
        .args([
            "pr",
            "view",
            url,
            "--json",
            "state,mergeable,statusCheckRollup,title,url",
        ])
        .output()
        .context("failed to run gh pr view")?;
    if !out.status.success() {
        bail!(
            "gh pr view {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// Squash-merges the PR on GitHub.
pub fn merge(url: &str) -> Result<()> {
    let out = Command::new("gh")
        .args(["pr", "merge", url, "--squash"])
        .output()
        .context("failed to run gh pr merge")?;
    if !out.status.success() {
        bail!(
            "gh pr merge {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Caches each PR's status for a short TTL, so polling the inbox view does
/// not shell out to `gh` on every request.
pub struct Cache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, PrStatus)>>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new(Duration::from_secs(25))
    }
}

impl Cache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The cached status for `url` if it is still fresh; otherwise calls
    /// `fetch` and caches what it returns.
    pub fn get(&self, url: &str, fetch: impl FnOnce() -> Result<PrStatus>) -> Result<PrStatus> {
        if let Some((at, status)) = self.entries.lock().unwrap().get(url) {
            if at.elapsed() < self.ttl {
                return Ok(status.clone());
            }
        }
        let status = fetch()?;
        self.entries
            .lock()
            .unwrap()
            .insert(url.to_string(), (Instant::now(), status.clone()));
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "title": "Add retry to the worker",
        "url": "https://github.com/acme/widget/pull/42",
        "state": "OPEN",
        "mergeable": "MERGEABLE",
        "statusCheckRollup": [
            {"__typename": "CheckRun", "name": "build", "conclusion": "SUCCESS"},
            {"__typename": "StatusContext", "context": "ci/lint", "state": "SUCCESS"}
        ]
    }"#;

    #[test]
    fn parses_a_passing_pr() {
        let s = parse(FIXTURE).unwrap();
        assert_eq!(s.title, "Add retry to the worker");
        assert_eq!(s.state, "OPEN");
        assert_eq!(s.mergeable, "MERGEABLE");
        assert_eq!(s.checks.len(), 2);
        assert_eq!(s.checks[0].name, "build");
        assert_eq!(s.checks[1].name, "ci/lint");
        assert!(s.checks_ok);
    }

    #[test]
    fn a_failing_check_is_not_ok() {
        let json = FIXTURE.replace("\"conclusion\": \"SUCCESS\"", "\"conclusion\": \"FAILURE\"");
        let s = parse(&json).unwrap();
        assert!(!s.checks_ok);
    }

    #[test]
    fn no_checks_is_ok() {
        let json = r#"{"title":"x","url":"u","state":"OPEN","mergeable":"MERGEABLE"}"#;
        let s = parse(json).unwrap();
        assert!(s.checks.is_empty());
        assert!(s.checks_ok);
    }

    #[test]
    fn caches_within_the_ttl_without_refetching() {
        let cache = Cache::new(Duration::from_secs(30));
        let calls = std::cell::Cell::new(0);
        let status = parse(FIXTURE).unwrap();

        let a = cache
            .get("https://github.com/acme/widget/pull/42", || {
                calls.set(calls.get() + 1);
                Ok(status.clone())
            })
            .unwrap();
        let b = cache
            .get("https://github.com/acme/widget/pull/42", || {
                calls.set(calls.get() + 1);
                Ok(status.clone())
            })
            .unwrap();

        assert_eq!(calls.get(), 1, "the second call hit the cache");
        assert_eq!(a, status);
        assert_eq!(b, status);
    }

    #[test]
    fn refetches_once_the_ttl_elapses() {
        let cache = Cache::new(Duration::from_millis(1));
        let calls = std::cell::Cell::new(0);
        let status = parse(FIXTURE).unwrap();
        let fetch = || {
            calls.set(calls.get() + 1);
            Ok(status.clone())
        };
        cache.get("u", fetch).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        cache.get("u", fetch).unwrap();
        assert_eq!(calls.get(), 2);
    }
}
