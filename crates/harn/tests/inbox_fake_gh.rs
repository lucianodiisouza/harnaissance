//! The PR inbox against a faked `gh` CLI: cards with a PR show GitHub's
//! status across two projects, and merging one moves it to Done.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use harn::board::{Board, Column, Task};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// PATH is process-wide: the tests that fake `gh` take turns.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn sh(dir: &Path, cmd: &str) {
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
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

/// `gh pr view <url>` answers from a fixed table by url suffix; `gh pr merge
/// <url>` appends the url to `$MERGE_LOG`.
const FAKE_GH: &str = r#"#!/bin/sh
if [ "$1 $2" = "pr view" ]; then
  case "$3" in
    */pull/1) echo '{"title":"PR one","url":"'"$3"'","state":"OPEN","mergeable":"MERGEABLE","statusCheckRollup":[{"name":"build","conclusion":"SUCCESS"}]}' ;;
    */pull/2) echo '{"title":"PR two","url":"'"$3"'","state":"OPEN","mergeable":"MERGEABLE","statusCheckRollup":[{"name":"build","conclusion":"FAILURE"}]}' ;;
    *) exit 1 ;;
  esac
elif [ "$1 $2" = "pr merge" ]; then
  echo "$3" >> "$MERGE_LOG"
else
  exit 1
fi
"#;

/// Installs the fake `gh` once for every test in this binary (they run in
/// parallel and share the process's PATH) and returns the merge log's path.
fn fake_gh() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<(tempfile::TempDir, std::path::PathBuf)> =
        std::sync::OnceLock::new();
    let (_, log) = DIR.get_or_init(|| {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, FAKE_GH).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = d.path().join("merged");
        let old_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: runs once, inside `get_or_init`, before any test reads
        // PATH or MERGE_LOG through `fake_gh`.
        unsafe {
            std::env::set_var("PATH", format!("{}:{old_path}", bin.display()));
            std::env::set_var("MERGE_LOG", &log);
        }
        (d, log)
    });
    log.clone()
}

/// Sets `t`'s column and `pr_url` directly on the board, bypassing the
/// manual-move rules in `PATCH /api/tasks/:id` (a card only ever gets a PR
/// through the (separate) PR-opening flow, never a drag).
fn give_pr(repo: &Path, id: &str, pr_url: &str) -> Task {
    let board = Board::open(repo);
    let mut t = board.get(id).unwrap().unwrap();
    t.column = Column::Review;
    t.pr_url = Some(pr_url.to_string());
    board.save(&mut t).unwrap();
    t
}

/// Puts the fake `gh` first on PATH, once for the whole test binary (tests
/// run in parallel and PATH is process-wide), and returns the merge log.
fn fake_gh() -> std::path::PathBuf {
    static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, FAKE_GH).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = dir.join("merged");
        let old_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: runs once, before either test reads PATH or MERGE_LOG.
        unsafe {
            std::env::set_var("PATH", format!("{}:{old_path}", bin.display()));
            std::env::set_var("MERGE_LOG", &log);
        }
        log
    })
    .clone()
}

#[test]
fn lists_pr_backed_cards_and_merges_one() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let merge_log = fake_gh();

    let repo_a = d.path().join("a");
    let repo_b = d.path().join("b");
    for repo in [&repo_a, &repo_b] {
        std::fs::create_dir(repo).unwrap();
        std::fs::write(repo.join("harn.toml"), "checks = []\nfixes = []\n").unwrap();
        sh(
            repo,
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
                   && git config commit.gpgsign false && git add -A && git commit -qm init",
        );
    }

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo_a, "name": "A" }),
    );
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo_b, "name": "B" }),
    );

    let ta = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "a", "title": "card with a green PR" }),
    );
    let tb = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "b", "title": "card with a failing PR" }),
    );
    give_pr(
        &repo_a,
        ta["id"].as_str().unwrap(),
        "https://github.com/x/y/pull/1",
    );
    give_pr(
        &repo_b,
        tb["id"].as_str().unwrap(),
        "https://github.com/x/y/pull/2",
    );

    // A plain backlog card with no PR never shows up in the inbox.
    call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "a", "title": "no pr here" }),
    );

    let inbox = call(&app, Method::Get, "/api/inbox", json!(null));
    let rows = inbox.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{inbox}");
    let row_a = rows
        .iter()
        .find(|r| r["id"] == ta["id"])
        .expect("card a in the inbox");
    assert_eq!(row_a["pr"]["title"], "PR one");
    assert_eq!(row_a["pr"]["checksOk"], true);
    let row_b = rows
        .iter()
        .find(|r| r["id"] == tb["id"])
        .expect("card b in the inbox");
    assert_eq!(row_b["pr"]["checksOk"], false, "{row_b}");

    let merged = call(
        &app,
        Method::Post,
        &format!("/api/inbox/{}/merge", ta["id"].as_str().unwrap()),
        json!(null),
    );
    assert_eq!(merged["column"], "done", "{merged}");
    assert_eq!(
        std::fs::read_to_string(&merge_log).unwrap(),
        "https://github.com/x/y/pull/1\n"
    );

    let inbox = call(&app, Method::Get, "/api/inbox", json!(null));
    assert_eq!(inbox.as_array().unwrap().len(), 1, "{inbox}");
}

#[test]
fn task_endpoints_attach_the_pr_status() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    fake_gh();

    let repo = d.path().join("a");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("harn.toml"), "checks = []\nfixes = []\n").unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "A" }),
    );
    let with = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "a", "title": "has a pr" }),
    );
    let broken = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "a", "title": "lookup fails" }),
    );
    let id = with["id"].as_str().unwrap();
    give_pr(&repo, id, "https://github.com/x/y/pull/1");
    give_pr(
        &repo,
        broken["id"].as_str().unwrap(),
        "https://github.com/x/y/pull/99",
    );

    let one = call(&app, Method::Get, &format!("/api/tasks/{id}"), json!(null));
    assert_eq!(one["pr"]["title"], "PR one", "{one}");
    assert_eq!(one["pr"]["checksOk"], true);

    let all = call(&app, Method::Get, "/api/tasks?project=a", json!(null));
    let rows = all.as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(row["pr"]["title"], "PR one");
    let bad = rows.iter().find(|r| r["id"] == broken["id"]).unwrap();
    assert!(bad.get("pr").is_none_or(|p| p.is_null()), "{bad}");
}
