//! `GET /api/outcomes`: reverts and follow-up fixes of landed cards.

use std::path::Path;

use harn::board::{Board, Column, Task};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, url: &str) -> (u16, Value) {
    app.handle(&Method::Get, url, "")
}

fn sh(dir: &Path, script: &str, date: Option<&str>) -> String {
    let mut c = std::process::Command::new("sh");
    c.arg("-c").arg(script).current_dir(dir);
    if let Some(d) = date {
        c.env("GIT_COMMITTER_DATE", d).env("GIT_AUTHOR_DATE", d);
    }
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Merges a one-file branch into main and returns the merge commit.
fn merged(repo: &Path, name: &str) -> String {
    sh(
        repo,
        &format!(
            "git checkout -q -b {name} && echo {name} > {name}.txt && git add -A \
             && git commit -q -m 'add {name}' && git checkout -q main \
             && echo m-{name} > m-{name}.txt && git add -A && git commit -q -m 'main {name}' \
             && git merge -q --no-ff -m 'harn: merge {name}' {name} && git rev-parse HEAD"
        ),
        None,
    )
}

#[test]
fn outcomes_report_a_reverted_and_a_clean_card() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git commit -q --allow-empty -m init",
        None,
    );
    let a = merged(&repo, "a");
    let b = merged(&repo, "b");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let reverted_at = format!("{} +0000", now - 9 * 86_400);
    sh(
        &repo,
        &format!("git revert --no-edit -m 1 {a}"),
        Some(&reverted_at),
    );

    let app = App::new(dir.path().join("home"));
    let (c, _) = app.handle(
        &Method::Post,
        "/api/projects",
        &json!({ "path": repo, "name": "p" }).to_string(),
    );
    assert_eq!(c, 200);
    let board = Board::open(&repo);
    for (n, sha) in [(1, &a), (2, &b)] {
        let mut t = Task::new("p", &format!("card {n}"), "", Column::Done, n as f64);
        t.landed_sha = Some(sha.clone());
        t.landed_at = Some((now - 10 * 86_400) * 1000);
        t.cost_usd = 1.0;
        board.save(&mut t).unwrap();
    }

    let (c, v) = call(&app, "/api/outcomes?project=p&days=7");
    assert_eq!(c, 200, "{v}");
    assert_eq!(v["rows"].as_array().unwrap().len(), 2);
    assert_eq!(v["totals"]["landed"], 2);
    assert_eq!(v["totals"]["pct_reverted"], 50.0);
    assert_eq!(v["totals"]["cost_per_landed"], 1.0);
    let reverted = v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["reverted"] == true)
        .count();
    assert_eq!(reverted, 1);

    let (c, v) = call(&app, "/api/outcomes?project=nope");
    assert_eq!(c, 200);
    assert!(v["rows"].as_array().unwrap().is_empty());

    let (c, _) = call(&app, "/api/outcomes?project=p&days=soon");
    assert_eq!(c, 400);
}
