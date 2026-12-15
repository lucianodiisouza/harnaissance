//! A labelled GitHub issue becomes exactly one Backlog card, polled through a
//! fake `gh`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// PATH is process-wide: the tests that fake `gh` take turns.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const FAKE_GH: &str = r#"#!/bin/sh
if [ "$1" = "issue" ] && [ "$2" = "list" ] && [ "$4" = "harn" ]; then
  echo '[{"number":5,"title":"Add a thing","body":"Please add it","url":"https://github.com/acme/widgets/issues/5"}]'
else
  echo "unexpected: $*" >&2
  exit 1
fi
"#;

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{url}: {v}");
    v
}

#[test]
fn a_labelled_issue_becomes_exactly_one_backlog_card() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap_or_default();
    // SAFETY: the tests of this binary take turns through ENV_LOCK.
    unsafe {
        std::env::set_var("PATH", format!("{}:{old}", bin.display()));
    }

    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "checks = []\nfixes = []\n[triggers.github]\nlabel = \"harn\"\npoll_seconds = 1\n",
    )
    .unwrap();
    let out = Command::new("sh")
        .arg("-c")
        .arg(
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
             && git config commit.gpgsign false && git add -A && git commit -qm init",
        )
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({"path": repo, "name": "p"}),
    );

    app.tick().unwrap();
    app.tick().unwrap();

    let all = call(&app, Method::Get, "/api/tasks?project=p", json!(null));
    let cards = all.as_array().unwrap();
    assert_eq!(cards.len(), 1, "{all}");
    let c = &cards[0];
    assert_eq!(c["column"], "backlog");
    assert_eq!(c["title"], "Add a thing");
    assert!(c["body"].as_str().unwrap().contains("Please add it"));
    assert!(c["body"]
        .as_str()
        .unwrap()
        .contains("https://github.com/acme/widgets/issues/5"));
    assert_eq!(c["source"]["kind"], "github");
    assert_eq!(c["source"]["externalId"], "acme/widgets#5");
    assert_eq!(
        c["source"]["url"],
        "https://github.com/acme/widgets/issues/5"
    );
}

const FAKE_GH_PR: &str = r#"#!/bin/sh
if [ "$1 $2" = "pr view" ]; then
  case "$5" in
    comments)
      echo '{"comments":[{"id":"IC_1","author":{"login":"ann"},"body":"@harn rename foo to bar"},{"id":"IC_2","author":{"login":"ann"},"body":"looks fine"},{"id":"IC_3","author":{"login":"harn[bot]"},"body":"@harn ignore me"}]}' ;;
    state)
      echo '{"state":"OPEN"}' ;;
    *)
      if [ -f "$GH_STATE/fail" ]; then
        echo '{"title":"t","url":"u","state":"OPEN","mergeable":"MERGEABLE","statusCheckRollup":[{"name":"build","conclusion":"FAILURE","detailsUrl":"https://github.com/acme/widgets/actions/runs/77/job/1"}]}'
      else
        echo '{"title":"t","url":"u","state":"OPEN","mergeable":"MERGEABLE","statusCheckRollup":[{"name":"build","conclusion":"SUCCESS"}]}'
      fi ;;
  esac
elif [ "$1 $2" = "run view" ]; then
  echo "compiling"
  echo "error: boom in build"
else
  exit 1
fi
"#;

#[test]
fn a_pr_comment_and_a_failing_ci_send_the_card_back() {
    use harn::board::{Board, Column, Task};
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH_PR).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap_or_default();
    // SAFETY: the tests of this binary take turns through ENV_LOCK.
    unsafe {
        std::env::set_var("PATH", format!("{}:{old}", bin.display()));
        std::env::set_var("GH_STATE", d.path());
    }

    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "checks = []\nfixes = []\n[triggers.github]\npoll_seconds = 0\ncomments = true\nci_fix = true\nci_fix_max = 1\n",
    )
    .unwrap();
    let out = Command::new("sh")
        .arg("-c")
        .arg(
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
             && git config commit.gpgsign false && git add -A && git commit -qm init",
        )
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());

    let app = App::new(d.path().join("home"));
    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({"path": repo, "name": "p"}),
    );
    let board = Board::open(&repo);
    let mut t = Task::new(p["id"].as_str().unwrap(), "ship", "", Column::Review, 1.0);
    t.pr_url = Some("https://github.com/acme/widgets/pull/1".into());
    // Paused, so the worker leaves it alone once it is back in Ready.
    t.paused = true;
    board.save(&mut t).unwrap();
    let get = || board.get(&t.id).unwrap().unwrap();
    let back_to_review = || {
        let mut c = get();
        c.column = Column::Review;
        board.save(&mut c).unwrap();
    };

    // One request from the human comment; the plain and the bot ones are ignored.
    app.tick().unwrap();
    let c = get();
    assert_eq!(c.column, Column::Ready);
    assert_eq!(c.feedback.as_deref(), Some("rename foo to bar"));
    assert_eq!(c.handled_comments, vec!["IC_1".to_string()]);

    // The same comment is never handled twice; passing CI changes nothing.
    back_to_review();
    app.tick().unwrap();
    assert_eq!(get().column, Column::Review);

    // A failing CI sends the card back once, with the check and its log.
    std::fs::write(d.path().join("fail"), "").unwrap();
    app.tick().unwrap();
    let c = get();
    assert_eq!(c.column, Column::Ready);
    let fb = c.feedback.unwrap();
    assert!(fb.contains("build") && fb.contains("error: boom"), "{fb}");
    assert_eq!(c.ci_fix_rounds, 1);

    // At the limit it stays in Review and says so, once.
    back_to_review();
    app.tick().unwrap();
    app.tick().unwrap();
    assert_eq!(get().column, Column::Review);
    let chat = board.chat(&t.id).unwrap();
    let notes = chat.iter().filter(|e| e.text.contains("limit")).count();
    assert_eq!(notes, 1, "{chat:?}");
    unsafe { std::env::set_var("PATH", old) };
}
