//! Signed webhooks from GitHub and Slack: the HMAC, the signature checks, the
//! secrets kept in harn's home, and the reading of each event. What an event
//! does to the board is the server's, the same code polling uses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::auth::{constant_time_eq, write_private};
use crate::gh;

/// Name (and file name in harn's home) of the GitHub webhook secret.
pub const GITHUB: &str = "github-webhook-secret";
/// Name (and file name in harn's home) of the Slack signing secret.
pub const SLACK: &str = "slack-signing-secret";

/// Slack requests older (or newer) than this many seconds are refused.
pub const SLACK_MAX_AGE_SECS: i64 = 300;

pub fn is_secret_name(name: &str) -> bool {
    name == GITHUB || name == SLACK
}

fn path(home: &Path, name: &str) -> PathBuf {
    home.join(name)
}

/// The stored secret, if any. Webhooks are off without one.
pub fn secret(home: &Path, name: &str) -> Option<String> {
    if !is_secret_name(name) {
        return None;
    }
    std::fs::read_to_string(path(home, name))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Stores a secret in harn's home, readable by the owner only.
pub fn save_secret(home: &Path, name: &str, value: &str) -> Result<()> {
    if !is_secret_name(name) {
        bail!("unknown secret");
    }
    let value = value.trim();
    if value.is_empty() {
        bail!("the secret is empty");
    }
    std::fs::create_dir_all(home)?;
    write_private(&path(home, name), &format!("{value}\n"))
}

/// HMAC-SHA256 (RFC 2104) of `msg` under `key`.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `X-Hub-Signature-256`: `sha256=` and the hex HMAC of the raw body.
pub fn verify_github(secret: &str, body: &str, header: Option<&str>) -> bool {
    let Some(given) = header.and_then(|h| h.trim().strip_prefix("sha256=")) else {
        return false;
    };
    let want = hex(&hmac_sha256(secret.as_bytes(), body.as_bytes()));
    constant_time_eq(want.as_bytes(), given.to_lowercase().as_bytes())
}

/// `X-Slack-Signature`: `v0=` and the hex HMAC of `v0:<timestamp>:<body>`,
/// refused when the timestamp is more than five minutes from `now` (seconds).
pub fn verify_slack(
    secret: &str,
    timestamp: Option<&str>,
    signature: Option<&str>,
    body: &str,
    now: i64,
) -> bool {
    let (Some(ts), Some(sig)) = (timestamp, signature) else {
        return false;
    };
    let Ok(at) = ts.trim().parse::<i64>() else {
        return false;
    };
    if (now - at).abs() > SLACK_MAX_AGE_SECS {
        return false;
    }
    let Some(given) = sig.trim().strip_prefix("v0=") else {
        return false;
    };
    let base = format!("v0:{}:{body}", ts.trim());
    let want = hex(&hmac_sha256(secret.as_bytes(), base.as_bytes()));
    constant_time_eq(want.as_bytes(), given.to_lowercase().as_bytes())
}

/// What a GitHub delivery asks for.
#[derive(Debug, PartialEq)]
pub enum GithubEvent {
    /// An open issue with these labels (a new, labelled or reopened one).
    Issue {
        labels: Vec<String>,
        issue: gh::Issue,
    },
    /// A new comment on the pull request `pr_url`.
    Comment {
        pr_url: String,
        comment: gh::Comment,
    },
    /// A completed check suite that failed, on these pull requests.
    CiFailed {
        pr_urls: Vec<String>,
    },
    Ignored,
}

pub fn parse_github(event: &str, v: &Value) -> GithubEvent {
    let action = v["action"].as_str().unwrap_or("");
    match event {
        "issues" if matches!(action, "labeled" | "opened" | "reopened") => {
            let i = &v["issue"];
            if i["state"].as_str() != Some("open") || !i["pull_request"].is_null() {
                return GithubEvent::Ignored;
            }
            let (Some(number), Some(url)) = (i["number"].as_u64(), i["html_url"].as_str()) else {
                return GithubEvent::Ignored;
            };
            GithubEvent::Issue {
                labels: i["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l["name"].as_str().map(str::to_string))
                    .collect(),
                issue: gh::Issue {
                    number,
                    title: i["title"].as_str().unwrap_or("").to_string(),
                    body: i["body"].as_str().unwrap_or("").to_string(),
                    url: url.to_string(),
                },
            }
        }
        "issue_comment" if action == "created" => {
            let i = &v["issue"];
            let c = &v["comment"];
            if i["pull_request"].is_null() {
                return GithubEvent::Ignored;
            }
            let (Some(pr_url), Some(id)) = (i["html_url"].as_str(), c["node_id"].as_str()) else {
                return GithubEvent::Ignored;
            };
            GithubEvent::Comment {
                pr_url: pr_url.to_string(),
                comment: gh::Comment {
                    id: id.to_string(),
                    author: c["user"]["login"].as_str().unwrap_or("").to_string(),
                    body: c["body"].as_str().unwrap_or("").to_string(),
                },
            }
        }
        "check_suite" if action == "completed" => {
            if !matches!(
                v["check_suite"]["conclusion"].as_str(),
                Some("failure" | "timed_out")
            ) {
                return GithubEvent::Ignored;
            }
            let repo = v["repository"]["html_url"].as_str().unwrap_or("");
            let pr_urls: Vec<String> = v["check_suite"]["pull_requests"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["number"].as_u64())
                .map(|n| format!("{repo}/pull/{n}"))
                .collect();
            if repo.is_empty() || pr_urls.is_empty() {
                return GithubEvent::Ignored;
            }
            GithubEvent::CiFailed { pr_urls }
        }
        _ => GithubEvent::Ignored,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => match s.get(i + 1..i + 3).map(|h| u8::from_str_radix(h, 16)) {
                Some(Ok(x)) => {
                    out.push(x);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An `application/x-www-form-urlencoded` body, as Slack sends slash commands.
pub fn parse_form(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hmac_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // A key longer than the block is hashed first (RFC 4231 case 6).
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn github_signatures() {
        let sig = format!("sha256={}", hex(&hmac_sha256(b"s3", b"{}")));
        assert!(verify_github("s3", "{}", Some(&sig)));
        assert!(!verify_github("other", "{}", Some(&sig)));
        assert!(!verify_github("s3", "{ }", Some(&sig)));
        assert!(!verify_github("s3", "{}", None));
        assert!(!verify_github("s3", "{}", Some("sha256=")));
        assert!(!verify_github("s3", "{}", Some(&sig[7..])));
    }

    #[test]
    fn slack_signatures_and_age() {
        let sign = |ts: &str| {
            format!(
                "v0={}",
                hex(&hmac_sha256(b"k", format!("v0:{ts}:a=b").as_bytes()))
            )
        };
        let now = 1_000_000;
        let ts = now.to_string();
        assert!(verify_slack("k", Some(&ts), Some(&sign(&ts)), "a=b", now));
        assert!(!verify_slack("k", Some(&ts), Some(&sign(&ts)), "a=c", now));
        assert!(!verify_slack("z", Some(&ts), Some(&sign(&ts)), "a=b", now));
        assert!(!verify_slack("k", Some(&ts), None, "a=b", now));
        assert!(!verify_slack("k", None, Some(&sign(&ts)), "a=b", now));
        let old = (now - 301).to_string();
        assert!(!verify_slack(
            "k",
            Some(&old),
            Some(&sign(&old)),
            "a=b",
            now
        ));
        let edge = (now - 300).to_string();
        assert!(verify_slack(
            "k",
            Some(&edge),
            Some(&sign(&edge)),
            "a=b",
            now
        ));
    }

    #[test]
    fn secrets_are_stored_privately_and_checked_by_name() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(secret(d.path(), GITHUB), None);
        save_secret(d.path(), GITHUB, " abc \n").unwrap();
        assert_eq!(secret(d.path(), GITHUB).as_deref(), Some("abc"));
        assert!(save_secret(d.path(), SLACK, "  ").is_err());
        assert!(save_secret(d.path(), "../x", "v").is_err());
        assert_eq!(secret(d.path(), "../x"), None);
    }

    #[test]
    fn parses_forms() {
        let f = parse_form("text=fix+the%20bug&channel_id=C1&command=%2Fharn");
        assert_eq!(f["text"], "fix the bug");
        assert_eq!(f["command"], "/harn");
        assert_eq!(f["channel_id"], "C1");
        assert_eq!(parse_form("a=100%")["a"], "100%");
    }

    #[test]
    fn reads_github_events() {
        let issue = json!({"action":"labeled","issue":{"number":5,"title":"T","body":null,
            "state":"open","html_url":"https://github.com/a/b/issues/5","labels":[{"name":"harn"}]}});
        match parse_github("issues", &issue) {
            GithubEvent::Issue { labels, issue } => {
                assert_eq!(labels, vec!["harn"]);
                assert_eq!(issue.number, 5);
                assert_eq!(issue.body, "");
            }
            e => panic!("{e:?}"),
        }
        let closed =
            json!({"action":"labeled","issue":{"number":5,"state":"closed","html_url":"u"}});
        assert_eq!(parse_github("issues", &closed), GithubEvent::Ignored);
        let comment = json!({"action":"created",
            "issue":{"html_url":"https://github.com/a/b/pull/1","pull_request":{}},
            "comment":{"node_id":"IC_1","user":{"login":"ann"},"body":"@harn go"}});
        assert!(matches!(
            parse_github("issue_comment", &comment),
            GithubEvent::Comment { .. }
        ));
        let plain = json!({"action":"created","issue":{"html_url":"u"},"comment":{"node_id":"x"}});
        assert_eq!(parse_github("issue_comment", &plain), GithubEvent::Ignored);
        let suite = json!({"action":"completed","repository":{"html_url":"https://github.com/a/b"},
            "check_suite":{"conclusion":"failure","pull_requests":[{"number":1}]}});
        assert_eq!(
            parse_github("check_suite", &suite),
            GithubEvent::CiFailed {
                pr_urls: vec!["https://github.com/a/b/pull/1".into()]
            }
        );
        let ok = json!({"action":"completed","check_suite":{"conclusion":"success"}});
        assert_eq!(parse_github("check_suite", &ok), GithubEvent::Ignored);
        assert_eq!(parse_github("push", &json!({})), GithubEvent::Ignored);
    }
}
