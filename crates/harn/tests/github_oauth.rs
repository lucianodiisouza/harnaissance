//! "Sign in with GitHub" against `App::handle_authed`. The allowlist
//! decision itself (org/team membership, allowed usernames) is unit-tested
//! against `harn::github::allowed` directly; these tests cover what the
//! HTTP routes do around it: gating on configuration, and the one-time
//! `state` value, without needing a reachable GitHub (this environment
//! cannot open a listening socket to fake one).

use harn::projects::{AuthMode, AuthSettings, GithubAuthSettings, Settings};
use harn::serve::App;
use serde_json::Value;
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str) -> (u16, Value, Vec<(String, String)>) {
    app.handle_authed(&method, url, "", harn::serve::Auth::default())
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
