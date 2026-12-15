//! The board as a team's work list: card numbers, priority, epics, the
//! project's card prefix, and the order the worker takes cards in.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// Plans every card the same way; implements by writing done.txt.
const AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Plan this request"*) emit 'PLAN: {\"title\": \"Planned\", \"body\": \"Write done.txt.\", \"subtasks\": []}' ;;
  *) echo fixed > done.txt; emit ok ;;
esac
"#;

struct Env {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    app: Arc<App>,
}

fn setup(toml: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = root.join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n{toml}\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    git(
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
    Env {
        _dir: dir,
        repo,
        app,
    }
}

fn git(dir: &Path, cmd: &str) {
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

fn code(app: &App, method: Method, url: &str, body: Value) -> u16 {
    app.handle(&method, url, &body.to_string()).0
}

fn card(app: &App, body: Value) -> Value {
    let mut b = json!({ "project": "p", "title": "a card" });
    b.as_object_mut()
        .unwrap()
        .extend(body.as_object().unwrap().clone());
    call(app, Method::Post, "/api/tasks", b)
}

fn get(app: &App, id: &Value) -> Value {
    call(
        app,
        Method::Get,
        &format!("/api/tasks/{}", id.as_str().unwrap()),
        json!(null),
    )
}

#[test]
fn cards_get_numbers_that_never_change() {
    let e = setup("");
    let a = card(&e.app, json!({}));
    let b = card(&e.app, json!({}));
    assert_eq!(
        (a["number"].as_u64(), b["number"].as_u64()),
        (Some(1), Some(2))
    );
    let url = format!("/api/tasks/{}", b["id"].as_str().unwrap());
    call(&e.app, Method::Delete, &url, json!(null));
    let c = card(&e.app, json!({}));
    assert_eq!(c["number"], 3, "a deleted card's number is not given again");
    let a = call(
        &e.app,
        Method::Patch,
        &format!("/api/tasks/{}", a["id"].as_str().unwrap()),
        json!({ "title": "renamed", "priority": 0 }),
    );
    assert_eq!(
        (a["number"].as_u64(), a["priority"].as_u64()),
        (Some(1), Some(0))
    );
}

#[test]
fn recover_numbers_cards_from_before_numbers() {
    let e = setup("");
    let board = e.repo.join(".harn/board");
    std::fs::create_dir_all(&board).unwrap();
    for (id, at) in [("old2", 20), ("old1", 10)] {
        std::fs::write(
            board.join(format!("{id}.json")),
            json!({ "id": id, "project": "p", "title": id, "column": "backlog",
                    "order": 1.0, "createdAt": at, "updatedAt": at })
            .to_string(),
        )
        .unwrap();
    }
    e.app.recover().unwrap();
    assert_eq!(get(&e.app, &json!("old1"))["number"], 1);
    let old2 = get(&e.app, &json!("old2"));
    assert_eq!(
        (old2["number"].as_u64(), old2["priority"].as_u64()),
        (Some(2), Some(2))
    );
    assert_eq!(card(&e.app, json!({}))["number"], 3);
}

#[test]
fn priority_is_checked_and_the_worker_takes_the_most_urgent_first() {
    let e = setup("");
    call(
        &e.app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 1, "dailyBudgetUsd": 0 }),
    );
    assert_eq!(
        code(
            &e.app,
            Method::Post,
            "/api/tasks",
            json!({ "project": "p", "title": "x", "priority": 4 })
        ),
        400
    );
    let low = card(&e.app, json!({ "column": "ready", "priority": 3 }));
    let normal = card(&e.app, json!({ "column": "ready" }));
    let urgent = card(&e.app, json!({ "column": "ready", "priority": 0 }));
    assert_eq!(normal["priority"], 2, "new cards are P2");
    assert_eq!(e.app.tick().unwrap(), 1);
    assert_eq!(get(&e.app, &urgent["id"])["column"], "running");
    assert_eq!(get(&e.app, &normal["id"])["column"], "ready");
    assert_eq!(get(&e.app, &low["id"])["column"], "ready");
}

#[test]
fn epics_never_run_and_are_not_planned() {
    let e = setup("[autopilot]\nqueue = true\nplan = true");
    assert_eq!(
        code(
            &e.app,
            Method::Post,
            "/api/tasks",
            json!({ "project": "p", "title": "e", "kind": "epic", "column": "ready" })
        ),
        400
    );
    let epic = card(
        &e.app,
        json!({ "title": "epic", "kind": "epic", "priority": 0 }),
    );
    let task = card(&e.app, json!({ "parent": epic["id"] }));
    let eurl = format!("/api/tasks/{}", epic["id"].as_str().unwrap());
    assert_eq!(
        code(&e.app, Method::Patch, &eurl, json!({ "column": "ready" })),
        409
    );
    assert_eq!(
        code(&e.app, Method::Post, &format!("{eurl}/plan"), json!(null)),
        409
    );
    // Autopilot plans the task, not the epic above it.
    e.app.tick().unwrap();
    let planned = |id: &Value| {
        let chat = call(
            &e.app,
            Method::Get,
            &format!("/api/tasks/{}/chat", id.as_str().unwrap()),
            json!(null),
        );
        chat.as_array().unwrap().iter().any(|c| {
            c["text"]
                .as_str()
                .unwrap()
                .starts_with("Autopilot is planning it")
        })
    };
    assert!(planned(&task["id"]));
    assert!(!planned(&epic["id"]));
}

#[test]
fn parents_must_be_on_the_board_and_not_below_the_card() {
    let e = setup("");
    let epic = card(&e.app, json!({ "kind": "epic" }));
    let task = card(&e.app, json!({ "parent": epic["id"] }));
    let sub = card(&e.app, json!({ "parent": task["id"] }));
    let eurl = format!("/api/tasks/{}", epic["id"].as_str().unwrap());
    assert_eq!(
        code(&e.app, Method::Patch, &eurl, json!({ "parent": sub["id"] })),
        400,
        "a cycle"
    );
    assert_eq!(
        code(
            &e.app,
            Method::Patch,
            &eurl,
            json!({ "parent": epic["id"] })
        ),
        400
    );
    assert_eq!(
        code(&e.app, Method::Patch, &eurl, json!({ "parent": "nope" })),
        400
    );
    // Deleting the epic leaves its cards on their own.
    call(&e.app, Method::Delete, &eurl, json!(null));
    assert_eq!(get(&e.app, &task["id"])["parent"], Value::Null);
    assert_eq!(get(&e.app, &sub["id"])["parent"], task["id"]);
}

#[test]
fn the_project_sets_its_card_prefix() {
    let e = setup("");
    let projects = call(&e.app, Method::Get, "/api/projects", json!(null));
    assert_eq!(projects[0]["prefix"], "");
    let url = "/api/projects/p/knobs";
    let mut k = call(&e.app, Method::Get, url, json!(null));
    k["prefix"] = json!("HARN");
    call(&e.app, Method::Put, url, k.clone());
    let projects = call(&e.app, Method::Get, "/api/projects", json!(null));
    assert_eq!(projects[0]["prefix"], "HARN");
    k["prefix"] = json!("no-dash");
    assert_eq!(code(&e.app, Method::Put, url, k), 400);
}

#[test]
fn ready_cards_naming_the_same_file_do_not_run_together() {
    let e = setup("");
    std::fs::create_dir_all(e.repo.join("src")).unwrap();
    std::fs::write(e.repo.join("src/shared.rs"), "fn x() {}\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm shared");
    call(
        &e.app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 2, "dailyBudgetUsd": 0 }),
    );
    let a = card(
        &e.app,
        json!({ "column": "ready", "body": "Edit src/shared.rs", "priority": 0 }),
    );
    let b = card(
        &e.app,
        json!({ "column": "ready", "body": "Also edit src/shared.rs" }),
    );
    assert_eq!(a["touches"], json!(["src/shared.rs"]));
    assert_eq!(b["touches"], json!(["src/shared.rs"]));
    assert_eq!(e.app.tick().unwrap(), 1, "the second card is held");
    assert_eq!(get(&e.app, &b["id"])["column"], "ready");
}
