//! Password login, sessions, and CSRF against `App::handle_authed`, the
//! same entry point `respond()` uses once a request's headers are read.

use harn::auth;
use harn::projects::{AuthMode, AuthSettings, Settings};
use harn::serve::{App, Auth};
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str, body: Value, auth: Auth) -> (u16, Value) {
    let (code, v, _) = app.handle_authed(&method, url, &body.to_string(), auth);
    (code, v)
}

fn set_password_mode(app: &App) {
    app.reg
        .save_settings(&Settings {
            auth: AuthSettings {
                mode: AuthMode::Password,
                ..AuthSettings::default()
            },
            ..Settings::default()
        })
        .unwrap();
}

fn cookie_header(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_string()
}

#[test]
fn mode_off_needs_no_cookie_anywhere() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth::default(),
    );
    assert_eq!(code, 200);
}

#[test]
fn setup_login_and_logout() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    set_password_mode(&app);

    // No cookie: every /api/* route except setup/login is unauthorized.
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth::default(),
    );
    assert_eq!(code, 401);

    // A wrong setup token is rejected.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/setup",
        json!({ "token": "nope", "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 401);

    let token = auth::create_setup_token(app.reg.home()).unwrap();
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/setup",
        json!({ "token": token, "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 200);

    // The token cannot be used twice.
    let token2 = auth::create_setup_token(app.reg.home()).unwrap();
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/setup",
        json!({ "token": token2, "username": "admin2", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 409, "an admin already exists");

    // Wrong password: unauthorized.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/login",
        json!({ "username": "admin", "password": "wrong" }),
        Auth::default(),
    );
    assert_eq!(code, 401);

    // Correct password: a session cookie and a CSRF token.
    let (code, v, extra) = app.handle_authed(
        &Method::Post,
        "/api/auth/login",
        &json!({ "username": "admin", "password": "hunter22" }).to_string(),
        Auth::default(),
    );
    assert_eq!(code, 200);
    let csrf = v["csrf"].as_str().unwrap().to_string();
    let set_cookie = extra
        .iter()
        .find(|(k, _)| k == "Set-Cookie")
        .map(|(_, v)| v.clone())
        .unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie = cookie_header(&set_cookie);

    // The cookie alone is enough for a GET.
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth {
            cookie: Some(&cookie),
            csrf: None,
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 200);

    // A POST with the cookie but no CSRF token is forbidden.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/worker/pause",
        Value::Null,
        Auth {
            cookie: Some(&cookie),
            csrf: None,
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 403);

    // ...and so is a garbage CSRF token.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/worker/pause",
        Value::Null,
        Auth {
            cookie: Some(&cookie),
            csrf: Some("garbage"),
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 403);

    // The right CSRF token alongside the cookie is accepted.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/worker/pause",
        Value::Null,
        Auth {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 200);

    // Logout invalidates the session.
    let (code, _, _) = app.handle_authed(
        &Method::Post,
        "/api/auth/logout",
        "{}",
        Auth {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 200);
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth {
            cookie: Some(&cookie),
            csrf: None,
            bearer: None,
            ..Auth::default()
        },
    );
    assert_eq!(code, 401, "the old cookie no longer works");
}

#[test]
fn repeated_failures_are_rate_limited_then_reset_by_a_success() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    set_password_mode(&app);
    let token = auth::create_setup_token(app.reg.home()).unwrap();
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/setup",
        json!({ "token": token, "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 200);

    let bad_login = || {
        call(
            &app,
            Method::Post,
            "/api/auth/login",
            json!({ "username": "admin", "password": "wrong" }),
            Auth::default(),
        )
        .0
    };

    let mut last = 0;
    for _ in 0..6 {
        last = bad_login();
    }
    assert_eq!(last, 429, "the 6th consecutive failure is rate limited");

    // A correct login is itself blocked while the backoff window is still
    // open (the limiter guards the key before checking the password)...
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/login",
        json!({ "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 429);

    std::thread::sleep(std::time::Duration::from_secs(2));

    // ...but once the window passes, a success resets the counter: four
    // more failures right after (fewer than the five needed to block) are
    // not rate limited, which would not hold if the earlier failures were
    // still being counted.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/login",
        json!({ "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    assert_eq!(code, 200);
    for _ in 0..4 {
        assert_eq!(bad_login(), 401, "the reset counter is not blocked yet");
    }
}

#[test]
fn an_api_token_authenticates_like_a_session_until_it_is_revoked() {
    let d = tempfile::tempdir().unwrap();
    let app = App::new(d.path().join("home"));
    set_password_mode(&app);
    let token = auth::create_setup_token(app.reg.home()).unwrap();
    call(
        &app,
        Method::Post,
        "/api/auth/setup",
        json!({ "token": token, "username": "admin", "password": "hunter22" }),
        Auth::default(),
    );
    let (_, v, extra) = app.handle_authed(
        &Method::Post,
        "/api/auth/login",
        &json!({ "username": "admin", "password": "hunter22" }).to_string(),
        Auth::default(),
    );
    let csrf = v["csrf"].as_str().unwrap().to_string();
    let cookie = cookie_header(&extra.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1);
    let session = Auth {
        cookie: Some(&cookie),
        csrf: Some(&csrf),
        bearer: None,
        ..Auth::default()
    };

    // Creating a token needs a session, same as any other mutating route.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/auth/tokens",
        json!({ "name": "ci" }),
        Auth::default(),
    );
    assert_eq!(code, 401);

    let (code, v) = call(
        &app,
        Method::Post,
        "/api/auth/tokens",
        json!({ "name": "ci" }),
        session.clone(),
    );
    assert_eq!(code, 200);
    let id = v["id"].as_str().unwrap().to_string();
    let raw = v["token"].as_str().unwrap().to_string();
    assert!(raw.starts_with("harn_"));

    // The listing never shows the raw token or its hash.
    let (code, v) = call(
        &app,
        Method::Get,
        "/api/auth/tokens",
        Value::Null,
        session.clone(),
    );
    assert_eq!(code, 200);
    assert_eq!(v[0]["id"], json!(id));
    assert!(v[0].get("token").is_none());
    assert!(v[0].get("hash").is_none());

    // The bearer token alone, with no cookie, authenticates a GET...
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth {
            cookie: None,
            csrf: None,
            bearer: Some(&raw),
            ..Auth::default()
        },
    );
    assert_eq!(code, 200);

    // ...and a mutating route, with no CSRF token needed.
    let (code, _) = call(
        &app,
        Method::Post,
        "/api/worker/pause",
        Value::Null,
        Auth {
            cookie: None,
            csrf: None,
            bearer: Some(&raw),
            ..Auth::default()
        },
    );
    assert_eq!(code, 200);

    // An unknown bearer token is unauthorized.
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth {
            cookie: None,
            csrf: None,
            bearer: Some("harn_nope"),
            ..Auth::default()
        },
    );
    assert_eq!(code, 401);

    // Revoking it needs a session too, and then the token no longer works.
    let (code, _) = call(
        &app,
        Method::Delete,
        &format!("/api/auth/tokens/{id}"),
        Value::Null,
        session,
    );
    assert_eq!(code, 200);
    let (code, _) = call(
        &app,
        Method::Get,
        "/api/projects",
        Value::Null,
        Auth {
            cookie: None,
            csrf: None,
            bearer: Some(&raw),
            ..Auth::default()
        },
    );
    assert_eq!(code, 401, "the revoked token no longer authenticates");
}
