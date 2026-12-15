//! A card whose worktree was trimmed gets it back from its branch and keeps
//! working on it: same branch, earlier commits still in the log.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::board::{Board, Column};
use harn::cleanup::{trim_worktree, Trim};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

const AGENT: &str = r#"#!/bin/sh
echo "run $$" >> notes.txt
printf '{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n'
"#;

fn sh(dir: &Path, cmd: &str) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{cmd}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn drive(app: &std::sync::Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.tick().unwrap();
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) && call(app, Method::Get, "/api/status", json!(null))["running"] == 0 {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_trimmed_card_runs_again_on_its_own_branch() {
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
            "checks = [\"test -f notes.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "write the notes", "column": "ready" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    let t = drive(&app, &url, |t| t["column"] == "review");
    let branch = t["branch"].as_str().unwrap().to_string();
    let worktree = std::path::PathBuf::from(t["worktree"].as_str().unwrap());
    let first = sh(&repo, &format!("git rev-parse {branch}"));

    // Idle: the worktree goes, the branch stays.
    assert_eq!(trim_worktree(&repo, &worktree).unwrap(), Trim::Removed);
    assert!(!worktree.exists());

    // Back to Ready with a comment: the run restores the worktree.
    let board = Board::open(&repo);
    let mut task = board.get(&id).unwrap().unwrap();
    task.column = Column::Ready;
    task.feedback = Some("once more".into());
    board.save(&mut task).unwrap();
    let t = drive(&app, &url, |t| t["column"] == "review");

    assert_eq!(t["branch"], branch.as_str(), "same branch name");
    assert!(worktree.exists(), "worktree is back");
    let log = sh(&repo, &format!("git log --format=%H {branch}"));
    assert!(
        log.contains(&first),
        "the earlier commit is still in the log"
    );
    assert_eq!(sh(&worktree, "git rev-parse --abbrev-ref HEAD"), branch);
}
