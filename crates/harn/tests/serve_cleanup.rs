//! The server trims idle cards, holds new cards on a low disk, and a trimmed
//! card runs again on its own branch.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::board::{Board, Column};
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

fn drive(app: &Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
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

fn min_free(app: &App, gb: f64) {
    call(
        app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 2, "minFreeGb": gb }),
    );
}

fn chat_texts(app: &App, id: &str) -> Vec<String> {
    call(
        app,
        Method::Get,
        &format!("/api/tasks/{id}/chat"),
        json!(null),
    )
    .as_array()
    .unwrap()
    .iter()
    .map(|c| c["text"].as_str().unwrap().to_string())
    .collect()
}

#[test]
fn idle_cards_are_trimmed_a_low_disk_holds_and_a_trimmed_card_runs_again() {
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
            "checks = [\"test -f notes.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n\
             [cleanup]\nbuild_dirs_after_hours = 0\nworktree_after_days = 365\n",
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
    min_free(&app, 0.0);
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
    let worktree = PathBuf::from(t["worktree"].as_str().unwrap());

    // Idle past the hour threshold: the build folders go, the worktree stays.
    std::fs::create_dir_all(worktree.join("node_modules/pkg")).unwrap();
    std::fs::write(worktree.join("node_modules/pkg/index.js"), vec![b'x'; 4096]).unwrap();
    app.trim_idle_cards();
    assert!(!worktree.join("node_modules").exists());
    assert!(worktree.exists(), "the worktree is younger than its limit");
    let t = call(&app, Method::Get, &url, json!(null));
    assert!(t["trimmed"]["buildDirsAt"].is_u64(), "{t}");
    assert!(t["trimmed"]["worktreeAt"].is_null(), "{t}");
    assert!(
        chat_texts(&app, &id)
            .iter()
            .any(|c| c.starts_with("Removed build folders (")),
        "{:?}",
        chat_texts(&app, &id)
    );

    // A low disk: idle worktrees go whatever their age, and nothing starts.
    min_free(&app, 1e9);
    let mut task = Board::open(&repo).get(&id).unwrap().unwrap();
    task.column = Column::Ready;
    task.feedback = Some("once more".into());
    Board::open(&repo).save(&mut task).unwrap();
    // Idle again: back to Review so the sweep sees a card at rest.
    task.column = Column::Review;
    Board::open(&repo).save(&mut task).unwrap();
    assert_eq!(app.tick().unwrap(), 0);
    let s = call(&app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "disk", "{s}");
    assert!(
        s["hold"]["reason"]
            .as_str()
            .unwrap()
            .contains("GB free, minimum 1000000000 GB"),
        "{s}"
    );
    assert!(
        !worktree.exists(),
        "the worktree was trimmed under pressure"
    );
    let t = call(&app, Method::Get, &url, json!(null));
    assert!(t["trimmed"]["worktreeAt"].is_u64(), "{t}");
    assert!(chat_texts(&app, &id)
        .iter()
        .any(|c| c == "Removed the worktree; the branch is kept"));

    // Send it back: held while the disk is low, running once space is back.
    let mut task = Board::open(&repo).get(&id).unwrap().unwrap();
    task.column = Column::Ready;
    Board::open(&repo).save(&mut task).unwrap();
    assert_eq!(app.tick().unwrap(), 0, "held");
    min_free(&app, 0.0);
    let s = call(&app, Method::Get, "/api/status", json!(null));
    assert!(s["hold"].is_null(), "{s}");
    let t = drive(&app, &url, |t| t["column"] == "review");
    assert_eq!(t["branch"], branch.as_str(), "same branch");
    assert!(worktree.exists(), "the worktree is back");
    assert!(t["trimmed"].is_null(), "{t}");

    // The overview shows the disk use, and cleanup frees it on demand.
    let projects = call(&app, Method::Get, "/api/projects", json!(null));
    assert!(projects[0]["disk"]["worktreesBytes"].as_u64().unwrap() > 0);
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    std::fs::write(worktree.join("target/out"), vec![b'x'; 4096]).unwrap();
    let r = call(&app, Method::Post, "/api/projects/p/cleanup", json!(null));
    assert!(r["buildDirsBytes"].as_u64().unwrap() >= 4096, "{r}");
    assert_eq!(r["worktreesRemoved"], 1, "{r}");
    assert!(r["freedBytes"].as_u64().unwrap() >= 4096, "{r}");
    assert!(!worktree.exists());
}
