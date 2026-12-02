//! The project chat against a fake agent: a session answers, creates a card
//! through its actions, and the next message resumes the same CLI session.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn sh(dir: &Path, cmd: &str) {
    let ok = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "{cmd}");
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn settle(app: &App, url: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = call(app, Method::Get, url, json!(null));
        if v["session"]["busy"] == false {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Records its arguments; a fresh session creates a card, a resumed one
/// queues the card whose id is in `$HARN_TEST_DIR/card`.
const AGENT: &str = r#"#!/bin/sh
echo "$*" > "$HARN_TEST_DIR/args"
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s9","num_turns":1,"total_cost_usd":0.02,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"--resume s9"*)
    id=$(cat "$HARN_TEST_DIR/card")
    emit "Queued it.\n\nACTIONS: [{\\\"do\\\": \\\"move\\\", \\\"id\\\": \\\"$id\\\", \\\"column\\\": \\\"ready\\\"}, {\\\"do\\\": \\\"move\\\", \\\"id\\\": \\\"nope\\\", \\\"column\\\": \\\"ready\\\"}]" ;;
  *)
    emit 'One card for that.\n\nACTIONS: [{\"do\": \"create\", \"title\": \"Write the changelog\", \"body\": \"In NOTES.md\"}]' ;;
esac
"#;

#[test]
fn a_session_answers_acts_on_the_board_and_resumes() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("[agent]\ncommand = \"{}\"\n", agent.display()),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    // SAFETY: the only test in this binary.
    unsafe { std::env::set_var("HARN_TEST_DIR", d.path()) };

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "Fix the login form" }),
    );

    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "We need a changelog" }),
    );
    assert_eq!(s["title"], "We need a changelog");
    let url = format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap());
    let v = settle(&app, &url);

    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    assert!(args.contains("--permission-mode default"), "{args}");
    assert!(args.contains("--allowedTools Read Grep Glob"), "{args}");
    assert!(
        args.contains("[") && args.contains("] #1 P2 Fix the login form"),
        "the board is in the prompt: {args}"
    );
    assert!(!args.contains("--resume"));

    let e = v["entries"].as_array().unwrap();
    let kinds: Vec<String> = e
        .iter()
        .map(|x| {
            format!(
                "{}:{}",
                x["author"].as_str().unwrap(),
                x["kind"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(kinds, ["you:message", "harn:message", "harn:status"]);
    assert_eq!(e[1]["text"], "One card for that.");
    assert_eq!(e[2]["text"], "Created \"Write the changelog\" in Backlog.");
    let card = e[2]["meta"]["cards"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(v["session"]["claudeSession"], "s9");

    let t = call(
        &app,
        Method::Get,
        &format!("/api/tasks/{card}"),
        json!(null),
    );
    assert_eq!(t["column"], "backlog");
    assert_eq!(t["body"], "In NOTES.md");

    std::fs::write(d.path().join("card"), &card).unwrap();
    call(&app, Method::Post, &url, json!({ "text": "Start it" }));
    let v = settle(&app, &url);
    assert!(std::fs::read_to_string(d.path().join("args"))
        .unwrap()
        .contains("--resume s9"));
    let e = v["entries"].as_array().unwrap();
    assert_eq!(e.len(), 6);
    assert_eq!(
        e[5]["text"],
        "Moved \"Write the changelog\" to Ready.\nCould not do it: not found"
    );
    let t = call(
        &app,
        Method::Get,
        &format!("/api/tasks/{card}"),
        json!(null),
    );
    assert_eq!(t["column"], "ready");
    assert!((v["session"]["costUsd"].as_f64().unwrap() - 0.04).abs() < 1e-9);

    let list = call(
        &app,
        Method::Get,
        "/api/projects/demo/sessions",
        json!(null),
    );
    assert_eq!(list.as_array().unwrap().len(), 1);
    call(&app, Method::Delete, &url, json!(null));
    let list = call(
        &app,
        Method::Get,
        "/api/projects/demo/sessions",
        json!(null),
    );
    assert!(list.as_array().unwrap().is_empty());
}
