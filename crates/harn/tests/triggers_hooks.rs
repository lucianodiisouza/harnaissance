//! Signed GitHub and Slack webhooks do what polling does, and unsigned or
//! stale ones change nothing.
#![cfg(unix)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use harn::board::{Board, Column, Task};
use harn::serve::{App, Auth};
use harn::webhooks::hmac_sha256;
use serde_json::{json, Value};
use tiny_http::Method;

const FAKE_GH: &str = r#"#!/bin/sh
if [ "$1 $2" = "pr view" ]; then
  echo '{"title":"t","url":"u","state":"OPEN","mergeable":"MERGEABLE","statusCheckRollup":[{"name":"build","conclusion":"FAILURE","detailsUrl":"https://github.com/acme/widgets/actions/runs/77/job/1"}]}'
elif [ "$1 $2" = "run view" ]; then
  echo "error: boom in build"
else
  exit 1
fi
"#;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn call(
    app: &App,
    method: Method,
    url: &str,
    body: &str,
    headers: &[(&str, String)],
) -> (u16, Value) {
    let auth = Auth {
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.clone()))
            .collect::<HashMap<_, _>>(),
        ..Auth::default()
    };
    let (code, v, _) = app.handle_authed(&method, url, body, auth);
    (code, v)
}

fn github(app: &App, event: &str, body: &Value, secret: &str) -> (u16, Value) {
    let b = body.to_string();
    let sig = format!(
        "sha256={}",
        hex(&hmac_sha256(secret.as_bytes(), b.as_bytes()))
    );
    call(
        app,
        Method::Post,
        "/api/hooks/github",
        &b,
        &[
            ("X-Hub-Signature-256", sig),
            ("X-GitHub-Event", event.into()),
        ],
    )
}

fn slack(app: &App, body: &str, secret: &str, ts: i64) -> (u16, Value) {
    let base = format!("v0:{ts}:{body}");
    let sig = format!(
        "v0={}",
        hex(&hmac_sha256(secret.as_bytes(), base.as_bytes()))
    );
    call(
        app,
        Method::Post,
        "/api/hooks/slack",
        body,
        &[
            ("X-Slack-Signature", sig),
            ("X-Slack-Request-Timestamp", ts.to_string()),
            ("Content-Type", "application/x-www-form-urlencoded".into()),
        ],
    )
}

#[test]
fn signed_hooks_do_what_polling_does_and_bad_ones_change_nothing() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap_or_default();
    // SAFETY: this binary has one test.
    unsafe { std::env::set_var("PATH", format!("{}:{old}", bin.display())) };

    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "checks = []\nfixes = []\n[triggers.github]\nlabel = \"harn\"\ncomments = true\nci_fix = true\nci_fix_max = 1\npoll_seconds = 100000\n[triggers.slack]\nchannel = \"C1\"\n",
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
    let (_, p) = call(
        &app,
        Method::Post,
        "/api/projects",
        &json!({"path": repo, "name": "p"}).to_string(),
        &[],
    );
    let pid = p["id"].as_str().unwrap().to_string();
    let board = Board::open(&repo);
    let cards = || board.list().unwrap();

    // Off until a secret is stored.
    let issue = json!({"action":"labeled","issue":{"number":5,"title":"Add a thing","body":"Please",
        "state":"open","html_url":"https://github.com/acme/widgets/issues/5","labels":[{"name":"harn"}]}});
    assert_eq!(github(&app, "issues", &issue, "gh-secret").0, 404);

    // Secrets are set through the API and never come back.
    for (name, value) in [
        ("github-webhook-secret", "gh-secret"),
        ("slack-signing-secret", "sl-secret"),
    ] {
        let (c, v) = call(
            &app,
            Method::Put,
            &format!("/api/triggers/{name}"),
            &json!({"secret": value}).to_string(),
            &[],
        );
        assert_eq!(c, 200);
        assert_eq!(v, json!({"present": true}));
        let (_, v) = call(&app, Method::Get, &format!("/api/triggers/{name}"), "", &[]);
        assert_eq!(v, json!({"present": true}));
        assert!(!v.to_string().contains(value));
    }
    assert_eq!(
        call(&app, Method::Put, "/api/triggers/other", "{}", &[]).0,
        404
    );

    // A bad or missing signature is a 401 and nothing changes.
    assert_eq!(github(&app, "issues", &issue, "wrong").0, 401);
    let (c, _) = call(
        &app,
        Method::Post,
        "/api/hooks/github",
        &issue.to_string(),
        &[("X-GitHub-Event", "issues".into())],
    );
    assert_eq!(c, 401);
    assert!(cards().is_empty());

    // A labelled issue becomes one card, however often it is delivered.
    assert_eq!(github(&app, "issues", &issue, "gh-secret").0, 200);
    assert_eq!(github(&app, "issues", &issue, "gh-secret").0, 200);
    let all = cards();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].column, Column::Backlog);
    assert_eq!(all[0].title, "Add a thing");
    assert_eq!(all[0].source.external_id.as_deref(), Some("acme/widgets#5"));
    // An issue without the project's label is not imported.
    let other = json!({"action":"labeled","issue":{"number":6,"title":"x","state":"open",
        "html_url":"https://github.com/acme/widgets/issues/6","labels":[{"name":"bug"}]}});
    assert_eq!(github(&app, "issues", &other, "gh-secret").0, 200);
    assert_eq!(cards().len(), 1);

    // A PR comment sends the Review card back.
    let mut t = Task::new(&pid, "ship", "", Column::Review, 1.0);
    t.pr_url = Some("https://github.com/acme/widgets/pull/1".into());
    t.paused = true;
    board.save(&mut t).unwrap();
    let get = || board.get(&t.id).unwrap().unwrap();
    let comment = |id: &str, who: &str, body: &str| {
        json!({"action":"created",
            "issue":{"html_url":"https://github.com/acme/widgets/pull/1","pull_request":{}},
            "comment":{"node_id":id,"user":{"login":who},"body":body}})
    };
    github(
        &app,
        "issue_comment",
        &comment("IC_2", "ann", "looks fine"),
        "gh-secret",
    );
    assert_eq!(get().column, Column::Review);
    assert_eq!(
        github(
            &app,
            "issue_comment",
            &comment("IC_1", "ann", "@harn rename foo"),
            "wrong"
        )
        .0,
        401
    );
    assert_eq!(get().column, Column::Review);
    assert_eq!(
        github(
            &app,
            "issue_comment",
            &comment("IC_1", "ann", "@harn rename foo"),
            "gh-secret"
        )
        .0,
        200
    );
    let c = get();
    assert_eq!(c.column, Column::Ready);
    assert_eq!(c.feedback.as_deref(), Some("rename foo"));
    assert_eq!(c.handled_comments, vec!["IC_1".to_string()]);

    // A failed check suite sends it back once with the log.
    let mut c = get();
    c.column = Column::Review;
    board.save(&mut c).unwrap();
    let suite = json!({"action":"completed","repository":{"html_url":"https://github.com/acme/widgets"},
        "check_suite":{"conclusion":"failure","pull_requests":[{"number":1}]}});
    assert_eq!(github(&app, "check_suite", &suite, "gh-secret").0, 200);
    let c = get();
    assert_eq!(c.column, Column::Ready);
    assert!(c.feedback.unwrap().contains("error: boom"));
    assert_eq!(c.ci_fix_rounds, 1);

    // A slash command creates a card; a stale timestamp is a 401.
    let now = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()) as i64;
    let form = "command=%2Fharn&text=add+a+login+page&channel_id=C1";
    let before = cards().len();
    assert_eq!(slack(&app, form, "sl-secret", now - 600).0, 401);
    assert_eq!(slack(&app, form, "wrong", now).0, 401);
    assert_eq!(cards().len(), before);
    let (c, v) = slack(&app, form, "sl-secret", now);
    assert_eq!(c, 200, "{v}");
    assert!(v["text"].as_str().unwrap().contains("add a login page"));
    let made: Vec<_> = cards()
        .into_iter()
        .filter(|t| t.title == "add a login page")
        .collect();
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].column, Column::Backlog);
    assert_eq!(made[0].body, "add a login page");

    unsafe { std::env::set_var("PATH", old) };
}
