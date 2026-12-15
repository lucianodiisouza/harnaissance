//! `GET /api/projects/:id/approver`: the approver's state and recent decisions.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn git(dir: &Path, cmd: &str) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{cmd}");
}

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, String) {
    let (code, v) = app.handle(&method, url, &body.to_string());
    (code, v.to_string())
}

#[test]
fn status_lists_decisions_and_follows_the_key_without_leaking_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "[agent]\napprover = \"jev\"\n[agents.web]\napprover = \"off\"\n",
    )
    .unwrap();
    git(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let runs = repo.join(".harn").join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let events = [
        json!({"event": "attempt", "ts_ms": 1}),
        json!({"event": "approver", "ts_ms": 2, "command": "ls", "verdict": "approved",
               "scores": {"reversible": 0.99}, "reason": "ok"}),
        json!({"event": "approver", "ts_ms": 3, "command": "rm -rf /", "verdict": "denied_list",
               "scores": {}, "reason": "deny list"}),
    ];
    let text: Vec<String> = events.iter().map(|e| e.to_string()).collect();
    std::fs::write(runs.join("run-1.jsonl"), text.join("\n")).unwrap();

    let app = App::new(dir.path().join("home"));
    let (code, body) = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );
    assert_eq!(code, 200, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let url = format!("/api/projects/{id}/approver");

    std::env::remove_var("OPENROUTER_API_KEY");
    let (code, body) = call(&app, Method::Get, &url, json!({}));
    assert_eq!(code, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["on"], true);
    assert_eq!(v["profiles"], json!(["web"]));
    assert_eq!(v["keyPresent"], false);
    assert!(v["keySource"].is_null());
    let recent = v["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["command"], "rm -rf /");
    assert_eq!(recent[0]["verdict"], "denied_list");
    assert_eq!(recent[1]["scores"]["reversible"], 0.99);
    assert_eq!(recent[1]["at"], 2);

    std::env::set_var("OPENROUTER_API_KEY", "sk-secret-key-value");
    let (code, body) = call(&app, Method::Get, &url, json!({}));
    std::env::remove_var("OPENROUTER_API_KEY");
    assert_eq!(code, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["keyPresent"], true);
    assert_eq!(v["keySource"], "env");
    assert!(!body.contains("sk-secret-key-value"));
}
