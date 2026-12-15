//! `[bench] every_hours` against a fake agent: the server tick starts one
//! background bench run when the suite's last result is old enough, not twice,
//! not while the worker is paused, and the run stops at `max_cost_usd`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

const AGENT: &str = r#"#!/bin/sh
echo done > a.txt
printf '{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n'
"#;

const SUITE: &str = r#"
[[case]]
name = "one"
fixture = "f"
pass = "test -f a.txt"
timeout_secs = 120
cards = [{ title = "First", body = "write a.txt" }]

[[case]]
name = "two"
fixture = "f"
pass = "test -f a.txt"
timeout_secs = 120
cards = [{ title = "Second", body = "write a.txt" }]
"#;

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

fn results(repo: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(repo.join(".harn/evals"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Waits until `n` result files exist and each ended with a `stopped` line.
fn wait_for(repo: &Path, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let files = results(repo);
        if files.len() >= n
            && files.iter().all(|f| {
                std::fs::read_to_string(f)
                    .unwrap_or_default()
                    .contains("\"stopped\"")
            })
        {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {files:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_due_suite_runs_once_in_the_background_and_stops_at_the_cost_cap() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let fixture = repo.join("evals/fixtures/f");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(
        fixture.join("harn.toml"),
        "checks = [\"true\"]\nfixes = []\nmax_attempts = 1\n",
    )
    .unwrap();
    std::fs::write(repo.join("evals/bench.toml"), SUITE).unwrap();
    let agent = dir.path().join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"true\"]\nfixes = []\n[bench]\nsuite = \"bench\"\nevery_hours = 1\n\
             max_cost_usd = 0.005\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(dir.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );

    // Never run: due. Two ticks in a row start one run, not two.
    app.tick().unwrap();
    app.tick().unwrap();
    wait_for(&repo, 1);
    let files = results(&repo);
    assert_eq!(files.len(), 1, "{files:?}");
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(text.matches("\"event\":\"case\"").count(), 1, "{text}");
    assert!(text.contains("cost cap reached"), "{text}");

    // A fresh result: not due.
    app.tick().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(results(&repo).len(), 1);

    // Rewind the last result two hours; a paused worker still does not run it.
    std::fs::rename(&files[0], repo.join(".harn/evals/1000.jsonl")).unwrap();
    call(&app, Method::Post, "/api/worker/pause", json!(null));
    app.tick().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(results(&repo).len(), 1, "paused");

    call(&app, Method::Post, "/api/worker/run", json!(null));
    app.tick().unwrap();
    wait_for(&repo, 2);
    assert_eq!(results(&repo).len(), 2);
}
