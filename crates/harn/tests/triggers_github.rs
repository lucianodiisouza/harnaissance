//! A labelled GitHub issue becomes exactly one Backlog card, polled through a
//! fake `gh`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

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
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap_or_default();
    // SAFETY: the only test in this binary, so nothing else reads PATH.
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
