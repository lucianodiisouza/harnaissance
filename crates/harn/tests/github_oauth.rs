//! "Sign in with GitHub" against `App::handle_authed`. The allowlist math
//! itself (org/team membership, allowed usernames) is unit-tested against
//! `harn::github::allowed` directly; these tests drive the actual
//! `/api/auth/github/callback` route end to end, through `App::set_github_client`,
//! a fake standing in for GitHub (this environment cannot open a listening
//! socket to run a real fake HTTP server), so the full route logic —
//! state check, allowlist check, and session creation — runs for real.

use anyhow::{bail, Result};
use harn::github;
use harn::projects::{AuthMode, AuthSettings, GithubAuthSettings, Settings};
use harn::serve::App;
use serde_json::Value;
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str) -> (u16, Value, Vec<(String, String)>) {
    app.handle_authed(&method, url, "", harn::serve::Auth::default())
}

/// A fake GitHub: the "code" sent through the callback is treated directly
/// as the access token and the username, so each test picks its user by
/// the `code` it sends. `acme-org` is the only org any user belongs to,
/// and `alice` is its only `platform` team member.
struct FakeGithub;

impl github::Client for FakeGithub {
    fn exchange_code(
        &self,
        _client_id: &str,
        _client_secret: &str,
        code: &str,
        _redirect_uri: &str,
    ) -> Result<String> {
        if code == "bad-code" {
            bail!("GitHub rejected the code: bad_verification_code");
        }
        Ok(code.to_string())
    }

    fn fetch_username(&self, token: &str) -> Result<String> {
        Ok(token.to_string())
    }

    fn fetch_org_logins(&self, token: &str) -> Result<Vec<String>> {
        Ok(match token {
            "alice" | "carol" => vec!["acme-org".into()],
            _ => vec![],
        })
    }

    fn is_team_member(&self, _token: &str, org: &str, team: &str, username: &str) -> Result<bool> {
        Ok(org == "acme-org" && team == "platform" && username == "alice")
    }
}

/// Starts the flow and returns the `state` GitHub would echo back.
fn login_state(app: &App) -> String {
    let (code, v, _) = call(app, Method::Get, "/api/auth/github/login");
    assert_eq!(code, 200, "{v}");
    let url = v["url"].as_str().unwrap();
    url.split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string()
}

fn app_with(github: GithubAuthSettings) -> (tempfile::TempDir, std::sync::Arc<App>) {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    std::fs::create_dir_all(app.reg.home()).unwrap();
    std::fs::write(app.reg.home().join("github_client_id"), "cid").unwrap();
    std::fs::write(app.reg.home().join("github_client_secret"), "csecret").unwrap();
    app.reg
        .save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Password,
                github,
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();
    app.set_github_client(FakeGithub);
    (d, app)
}

#[test]
fn an_allowed_username_signs_in_with_no_org_or_team_configured() {
    let (_d, app) = app_with(GithubAuthSettings {
        allowed_users: vec!["Bob".into()],
        base_url: "http://localhost:4100".into(),
        ..Default::default()
    });
    let state = login_state(&app);
    let (code, v, extra) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=bob&state={state}"),
    );
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["username"], "bob");
    assert!(
        extra.iter().any(|(k, _)| k == "Set-Cookie"),
        "a session was created"
    );

    // The state is one-time: replaying it is rejected, and does not touch
    // GitHub again (the fake would need a second valid code otherwise).
    let (code, _, _) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=bob&state={state}"),
    );
    assert_eq!(code, 400);
}

#[test]
fn a_user_outside_the_configured_org_gets_403_and_no_session() {
    let (_d, app) = app_with(GithubAuthSettings {
        allowed_org: "acme-org".into(),
        base_url: "http://localhost:4100".into(),
        ..Default::default()
    });
    let state = login_state(&app);
    // "dave" is not in any org, per `FakeGithub::fetch_org_logins`.
    let (code, v, extra) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=dave&state={state}"),
    );
    assert_eq!(code, 403, "{v}");
    assert!(
        !extra.iter().any(|(k, _)| k == "Set-Cookie"),
        "no session for a user outside the allowlist"
    );

    // A member of the org, with no team required, does get in.
    let state2 = login_state(&app);
    let (code, v, extra) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=carol&state={state2}"),
    );
    assert_eq!(code, 200, "{v}");
    assert!(extra.iter().any(|(k, _)| k == "Set-Cookie"));
}

#[test]
fn a_required_team_is_also_checked() {
    let (_d, app) = app_with(GithubAuthSettings {
        allowed_org: "acme-org".into(),
        allowed_team: "platform".into(),
        base_url: "http://localhost:4100".into(),
        ..Default::default()
    });

    // "carol" is in the org but not the team.
    let state = login_state(&app);
    let (code, _, extra) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=carol&state={state}"),
    );
    assert_eq!(code, 403);
    assert!(!extra.iter().any(|(k, _)| k == "Set-Cookie"));

    // "alice" is in both the org and the team.
    let state2 = login_state(&app);
    let (code, v, extra) = call(
        &app,
        Method::Get,
        &format!("/api/auth/github/callback?code=alice&state={state2}"),
    );
    assert_eq!(code, 200, "{v}");
    assert!(extra.iter().any(|(k, _)| k == "Set-Cookie"));
}

#[test]
fn login_404s_until_the_client_id_secret_and_base_url_are_all_set() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    app.reg
        .save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Password,
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();
    let (code, _, _) = call(&app, Method::Get, "/api/auth/github/login");
    assert_eq!(code, 404, "no client id/secret and no base_url yet");

    std::fs::write(app.reg.home().join("github_client_id"), "cid").unwrap();
    std::fs::write(app.reg.home().join("github_client_secret"), "csecret").unwrap();
    app.reg
        .save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Password,
                github: GithubAuthSettings {
                    allowed_users: vec!["bob".into()],
                    base_url: "http://localhost:4100".into(),
                    ..Default::default()
                },
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();
    let (code, v, _) = call(&app, Method::Get, "/api/auth/github/login");
    assert_eq!(code, 200, "{v}");
    let url = v["url"].as_str().unwrap();
    assert!(url.starts_with("https://github.com/login/oauth/authorize?"));
    assert!(url.contains("client_id=cid"));
    assert!(url.contains("state="));
}

#[test]
fn callback_rejects_a_missing_or_unknown_state_without_touching_github() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    std::fs::create_dir_all(app.reg.home()).unwrap();
    std::fs::write(app.reg.home().join("github_client_id"), "cid").unwrap();
    std::fs::write(app.reg.home().join("github_client_secret"), "csecret").unwrap();
    app.reg
        .save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Password,
                github: GithubAuthSettings {
                    allowed_users: vec!["bob".into()],
                    base_url: "http://localhost:4100".into(),
                    ..Default::default()
                },
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();

    let (code, _, _) = call(&app, Method::Get, "/api/auth/github/callback?code=x");
    assert_eq!(code, 400, "no state at all");

    let (code, _, _) = call(
        &app,
        Method::Get,
        "/api/auth/github/callback?code=x&state=never-issued",
    );
    assert_eq!(code, 400, "a state nobody started a login with");
}
