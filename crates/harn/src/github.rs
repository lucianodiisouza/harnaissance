//! "Sign in with GitHub": GitHub's OAuth app flow (an opaque access token,
//! no ID token or OIDC discovery document), and the allowlist that decides
//! whether a logged-in GitHub user may get a `harn serve` session. Session
//! creation and the HTTP routes are in `serve.rs`; this module only talks to
//! GitHub and checks the allowlist.

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::projects::GithubAuthSettings;

/// Overridable so tests can point at a fake local server instead of
/// `github.com`.
fn oauth_base() -> String {
    std::env::var("HARN_GITHUB_OAUTH_BASE").unwrap_or_else(|_| "https://github.com".into())
}

/// Overridable so tests can point at a fake local server instead of
/// `api.github.com`.
fn api_base() -> String {
    std::env::var("HARN_GITHUB_API_BASE").unwrap_or_else(|_| "https://api.github.com".into())
}

/// `env_var`, else the trimmed contents of `<home>/<file_name>` (expected to
/// be 0600, written by an operator), else `None`. Keeps the OAuth app's
/// client id and secret out of settings.json, which the server hands back
/// to the browser.
fn secret(home: &Path, env_var: &str, file_name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(env_var) {
        let v = v.trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    std::fs::read_to_string(home.join(file_name))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn client_id(home: &Path) -> Option<String> {
    secret(home, "HARN_GITHUB_CLIENT_ID", "github_client_id")
}

pub fn client_secret(home: &Path) -> Option<String> {
    secret(home, "HARN_GITHUB_CLIENT_SECRET", "github_client_secret")
}

/// The OAuth app is fully set up: both halves of its credentials, and a
/// base URL to build the callback with.
pub fn configured(home: &Path, settings: &GithubAuthSettings) -> bool {
    !settings.base_url.trim().is_empty()
        && client_id(home).is_some()
        && client_secret(home).is_some()
}

/// The GitHub calls `serve.rs`'s callback route needs, once it already has
/// an authorization code: trait so tests can fake GitHub's answers without
/// a reachable network, which `Http` (the only real implementation) needs.
pub trait Client: Send + Sync {
    fn exchange_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_uri: &str,
    ) -> Result<String>;
    fn fetch_username(&self, token: &str) -> Result<String>;
    fn fetch_org_logins(&self, token: &str) -> Result<Vec<String>>;
    fn is_team_member(&self, token: &str, org: &str, team: &str, username: &str) -> Result<bool>;
}

/// The real GitHub, reached over HTTP (or `HARN_GITHUB_*_BASE`, for tests
/// that can open a local listening socket).
pub struct Http;

impl Client for Http {
    fn exchange_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_uri: &str,
    ) -> Result<String> {
        exchange_code(client_id, client_secret, code, redirect_uri)
    }

    fn fetch_username(&self, token: &str) -> Result<String> {
        fetch_username(token)
    }

    fn fetch_org_logins(&self, token: &str) -> Result<Vec<String>> {
        fetch_org_logins(token)
    }

    fn is_team_member(&self, token: &str, org: &str, team: &str, username: &str) -> Result<bool> {
        is_team_member(token, org, team, username)
    }
}

/// Where to send the browser to start the GitHub OAuth flow.
pub fn authorize_url(client_id: &str, state: &str, redirect_uri: &str) -> String {
    format!(
        "{}/login/oauth/authorize?client_id={}&redirect_uri={}&state={}&scope=read%3Aorg",
        oauth_base(),
        urlencode(client_id),
        urlencode(redirect_uri),
        urlencode(state),
    )
}

/// Exchanges an authorization `code` for an access token.
pub fn exchange_code(
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<String> {
    let url = format!("{}/login/oauth/access_token", oauth_base());
    let body = serde_json::json!({
        "client_id": client_id,
        "client_secret": client_secret,
        "code": code,
        "redirect_uri": redirect_uri,
    });
    let text = ureq::post(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "harn")
        .content_type("application/json")
        .send(body.to_string())
        .context("exchanging the GitHub code for a token")?
        .body_mut()
        .read_to_string()
        .context("reading GitHub's token response")?;
    let res: Value = serde_json::from_str(&text).context("parsing GitHub's token response")?;
    if let Some(err) = res.get("error").and_then(Value::as_str) {
        bail!("GitHub rejected the code: {err}");
    }
    res.get("access_token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .context("GitHub's token response had no access_token")
}

/// The login of the user the access token belongs to.
pub fn fetch_username(token: &str) -> Result<String> {
    let text = ureq::get(&format!("{}/user", api_base()))
        .header("Authorization", &format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "harn")
        .call()
        .context("fetching the GitHub user")?
        .body_mut()
        .read_to_string()
        .context("reading GitHub's user response")?;
    let res: Value = serde_json::from_str(&text).context("parsing GitHub's user response")?;
    res.get("login")
        .and_then(Value::as_str)
        .map(str::to_string)
        .context("GitHub's user response had no login")
}

/// The logins of every org the access token's user belongs to.
pub fn fetch_org_logins(token: &str) -> Result<Vec<String>> {
    let text = ureq::get(&format!("{}/user/orgs?per_page=100", api_base()))
        .header("Authorization", &format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "harn")
        .call()
        .context("fetching the user's GitHub orgs")?
        .body_mut()
        .read_to_string()
        .context("reading GitHub's orgs response")?;
    let res: Value = serde_json::from_str(&text).context("parsing GitHub's orgs response")?;
    Ok(res
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|o| o.get("login").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// Whether `username` is an active member of `org`'s `team` (its slug).
pub fn is_team_member(token: &str, org: &str, team: &str, username: &str) -> Result<bool> {
    let url = format!(
        "{}/orgs/{}/teams/{}/memberships/{}",
        api_base(),
        urlencode(org),
        urlencode(team),
        urlencode(username),
    );
    match ureq::get(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "harn")
        .call()
    {
        Ok(mut r) => {
            let text = r
                .body_mut()
                .read_to_string()
                .context("reading team membership")?;
            let v: Value = serde_json::from_str(&text).context("parsing team membership")?;
            Ok(v.get("state").and_then(Value::as_str) == Some("active"))
        }
        Err(ureq::Error::StatusCode(404)) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Whether a GitHub user is let in under `cfg`: an explicitly allowed
/// username, or membership of the allowed org (and, if also set, its
/// allowed team). With neither `allowed_users` nor `allowed_org` set,
/// nobody is let in: an unconfigured allowlist denies rather than opens the
/// door to any GitHub account.
pub fn allowed(
    username: &str,
    orgs: &[String],
    team_member: bool,
    cfg: &GithubAuthSettings,
) -> bool {
    if cfg
        .allowed_users
        .iter()
        .any(|u| u.eq_ignore_ascii_case(username))
    {
        return true;
    }
    let org = cfg.allowed_org.trim();
    if org.is_empty() {
        return false;
    }
    if !orgs.iter().any(|o| o.eq_ignore_ascii_case(org)) {
        return false;
    }
    let team = cfg.allowed_team.trim();
    team.is_empty() || team_member
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(users: &[&str], org: &str, team: &str) -> GithubAuthSettings {
        GithubAuthSettings {
            allowed_users: users.iter().map(|s| s.to_string()).collect(),
            allowed_org: org.into(),
            allowed_team: team.into(),
            base_url: "http://localhost".into(),
        }
    }

    #[test]
    fn an_allowed_username_needs_no_org() {
        let c = cfg(&["alice"], "", "");
        assert!(allowed("Alice", &[], false, &c), "case-insensitive");
        assert!(!allowed("bob", &[], false, &c));
    }

    #[test]
    fn with_no_users_or_org_nobody_is_allowed() {
        let c = cfg(&[], "", "");
        assert!(!allowed("alice", &["anything".into()], true, &c));
    }

    #[test]
    fn org_membership_is_required_when_configured() {
        let c = cfg(&[], "acme", "");
        assert!(!allowed("alice", &[], false, &c), "not in any org");
        assert!(!allowed("alice", &["other-co".into()], false, &c));
        assert!(allowed("alice", &["acme".into()], false, &c));
        assert!(
            allowed("alice", &["ACME".into()], false, &c),
            "case-insensitive org"
        );
    }

    #[test]
    fn a_required_team_is_checked_on_top_of_org_membership() {
        let c = cfg(&[], "acme", "platform");
        assert!(
            !allowed("alice", &["acme".into()], false, &c),
            "in the org but not the team"
        );
        assert!(allowed("alice", &["acme".into()], true, &c));
    }

    #[test]
    fn an_allowed_username_bypasses_an_org_requirement() {
        let c = cfg(&["alice"], "acme", "platform");
        assert!(allowed("alice", &[], false, &c));
    }

    #[test]
    fn client_id_and_secret_come_from_env_or_a_file_under_home() {
        let home = tempfile::tempdir().unwrap();
        assert!(client_id(home.path()).is_none());
        std::fs::write(home.path().join("github_client_id"), "abc123\n").unwrap();
        assert_eq!(client_id(home.path()).unwrap(), "abc123");
    }

    #[test]
    fn configured_needs_a_base_url_and_both_credential_halves() {
        let home = tempfile::tempdir().unwrap();
        let mut c = GithubAuthSettings {
            base_url: "http://localhost:4100".into(),
            ..Default::default()
        };
        assert!(!configured(home.path(), &c), "no credentials yet");
        std::fs::write(home.path().join("github_client_id"), "id").unwrap();
        std::fs::write(home.path().join("github_client_secret"), "secret").unwrap();
        assert!(configured(home.path(), &c));
        c.base_url.clear();
        assert!(!configured(home.path(), &c), "no base url");
    }
}
