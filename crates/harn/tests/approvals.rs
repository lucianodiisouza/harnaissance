//! `[approvals]` against a fake agent: autopilot holds a risky card in
//! Review, one push says so, and a person approves or rejects it.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// Implements every card by adding `done.txt` and `migrations/001.sql`.
const AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"You are the reviewer"*) emit 'VERDICT: {\"verdict\": \"approve\"}' ;;
  *) echo fixed > done.txt; mkdir -p migrations; echo "select 1;" > migrations/001.sql; emit ok ;;
esac
"#;

struct Env {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    pushes: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<usize>)>,
}

impl Env {
    /// Stops the fake push service and returns how many pushes it got.
    fn pushes(&mut self) -> usize {
        std::thread::sleep(Duration::from_millis(500));
        let (stop, handle) = self.pushes.take().unwrap();
        stop.send(()).unwrap();
        handle.join().unwrap()
    }
}

fn sh(dir: &Path, cmd: &str) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{cmd}");
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn code(app: &App, url: &str) -> u16 {
    app.handle(&Method::Post, url, "{}").0
}

fn setup(toml: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = root.join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = true\n\
             [autopilot]\nland = \"merge\"\n{toml}\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(root.join("home"));

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let mut count = 0usize;
        while stop_rx.try_recv().is_err() {
            if let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) {
                let _ = req.respond(tiny_http::Response::empty(201));
                count += 1;
            }
        }
        count
    });
    let secret = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let mut auth = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut auth);
    call(
        &app,
        Method::Post,
        "/api/push/subscribe",
        json!({
            "endpoint": format!("http://127.0.0.1:{port}/push"),
            "p256dh": URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_bytes()),
            "auth": URL_SAFE_NO_PAD.encode(auth),
        }),
    );
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );
    Env {
        _dir: dir,
        app,
        pushes: Some((stop_tx, handle)),
    }
}

fn drive(app: &Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.tick().unwrap();
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn settle(app: &Arc<App>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while call(app, Method::Get, "/api/status", json!(null))["running"] != 0 {
        assert!(Instant::now() < deadline, "timed out waiting for the run");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn new_card(app: &App) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "add a migration", "column": "ready" }),
    );
    t["id"].as_str().unwrap().to_string()
}

#[test]
fn a_path_rule_holds_the_card_and_approve_merges_it() {
    let mut e = setup("[approvals]\npaths = [\"migrations/**\"]");
    let id = new_card(&e.app);
    let url = format!("/api/tasks/{id}");
    let t = drive(&e.app, &url, |t| t["hold"]["state"] == "waiting");
    settle(&e.app);
    assert_eq!(t["column"], "review", "{t}");
    assert_eq!(
        t["hold"]["rule"],
        "paths: migrations/** matched migrations/001.sql"
    );
    assert_eq!(t["hold"]["step"], "land");
    // Autopilot leaves it alone.
    for _ in 0..5 {
        e.app.tick().unwrap();
    }
    assert_eq!(
        call(&e.app, Method::Get, &url, json!(null))["column"],
        "review"
    );

    let out = call(&e.app, Method::Post, &format!("{url}/approve"), json!({}));
    assert_eq!(out["task"]["column"], "done", "{out}");
    assert!(out["task"].get("hold").is_none());
    assert_eq!(code(&e.app, &format!("{url}/approve")), 409);
    assert_eq!(code(&e.app, &format!("{url}/reject")), 409);
    // One push for review, one for the approval; nothing else.
    assert_eq!(e.pushes(), 2);
}

#[test]
fn a_cost_rule_holds_and_reject_keeps_autopilot_from_merging() {
    let mut e = setup("[approvals]\ncost_usd = 0.005");
    let id = new_card(&e.app);
    let url = format!("/api/tasks/{id}");
    let t = drive(&e.app, &url, |t| t["hold"]["state"] == "waiting");
    settle(&e.app);
    assert!(t["hold"]["rule"]
        .as_str()
        .unwrap()
        .starts_with("cost_usd: $"));

    let out = call(&e.app, Method::Post, &format!("{url}/reject"), json!({}));
    assert_eq!(out["task"]["hold"]["state"], "rejected");
    assert_eq!(code(&e.app, &format!("{url}/approve")), 409);
    for _ in 0..5 {
        e.app.tick().unwrap();
    }
    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "review", "{t}");
    assert_eq!(e.pushes(), 2);
}

#[test]
fn without_matching_rules_a_card_still_merges_on_its_own() {
    let e = setup("[approvals]\npaths = [\"infra/**\"]\ncost_usd = 0");
    let id = new_card(&e.app);
    let t = drive(&e.app, &format!("/api/tasks/{id}"), |t| {
        t["column"] == "done"
    });
    assert!(t.get("hold").is_none(), "{t}");
}
