//! The deploy stage end to end with fake shell commands: an auto deploy after
//! a push, a failing deploy that rolls back and holds, and retry.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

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

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":2,"total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":50,"cache_creation_input_tokens":0,"cache_read_input_tokens":1000}}"#;

fn req(app: &App, method: Method, url: &str) -> (u16, Value) {
    app.handle(&method, url, &json!(null).to_string())
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn wait_until(app: &App, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let t = call(app, Method::Get, url, json!(null));
        if done(&t) {
            return t;
        }
        assert!(Instant::now() < deadline, "timed out: {t}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A repo with a bare `origin`, a fake agent and the given `[deploy]` body.
fn setup(push: &str, deploy: &str) -> (tempfile::TempDir, PathBuf, PathBuf, Arc<App>) {
    let d = tempfile::tempdir().unwrap();
    let (repo, bare) = (d.path().join("repo"), d.path().join("origin.git"));
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed > done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [autopilot]\npush = \"{push}\"\n[agent]\ncommand = \"{}\"\n[deploy]\n{deploy}\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        &format!(
            "git init -q --bare -b main {b} && git init -q -b main && git config user.email t@e.com \
             && git config user.name t && git config commit.gpgsign false && git add -A \
             && git commit -qm init && git remote add origin {b} && git push -q -u origin main",
            b = bare.display()
        ),
    );
    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    (d, repo, bare, app)
}

/// Runs one card to Review and merges it; returns the card's URL.
fn run_and_merge(app: &Arc<App>) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "fix it" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let t = wait_until(app, &url, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    call(app, Method::Post, &format!("{url}/merge"), json!(null));
    url
}

fn chat_text(app: &App, url: &str) -> String {
    call(app, Method::Get, &format!("{url}/chat"), json!(null)).to_string()
}

#[test]
fn an_auto_deploy_runs_after_the_push_and_posts_on_the_card() {
    // The deploy records what the remote has when it runs (cwd is the repo).
    let (d, repo, _bare, app) = setup(
        "auto",
        "command = \"git --git-dir=../origin.git rev-parse main > ../remote-at-deploy\"\nwhen = \"auto\"",
    );
    let seen = d.path().join("remote-at-deploy");
    let url = run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["last"].is_object()
    });
    assert_eq!(state["last"]["ok"], true, "{state}");
    assert_eq!(state["held"], false);
    assert!(state["log"].as_str().unwrap().contains("deploy succeeded"));
    // The push had reached the remote before the command ran.
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().trim(),
        sh(&repo, "git rev-parse HEAD")
    );
    assert!(chat_text(&app, &url).contains("Deployed "));
    let overview = call(
        &app,
        Method::Get,
        "/api/projects/demo/overview",
        json!(null),
    );
    assert_eq!(overview["deploy"]["last"]["ok"], true);
}

#[test]
fn a_failing_deploy_rolls_back_holds_and_retry_clears_it() {
    let (d, _repo, _bare, app) = setup(
        "off",
        "command = \"test -f ../ok\"\nwhen = \"auto\"\nrollback = \"touch ../rolled\"",
    );
    let (ok, rolled) = (d.path().join("ok"), d.path().join("rolled"));
    // Without a push the deploy runs right after the merge.
    let url = run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["last"].is_object()
    });
    assert_eq!(state["last"]["ok"], false, "{state}");
    assert_eq!(state["last"]["rolledBack"], true);
    assert_eq!(state["held"], true);
    assert!(rolled.exists());
    let chat = chat_text(&app, &url);
    assert!(chat.contains("Deploy failed"), "{chat}");
    let task = call(&app, Method::Get, &url, json!(null));
    assert_eq!(task["column"], "done");

    // Held: neither a manual start nor anything else goes through.
    let (code, v) = req(&app, Method::Post, "/api/projects/demo/deploy");
    assert_eq!(code, 409, "{v}");
    assert!(v.to_string().contains("deploys are held after a failure"));

    // Retry runs again and lifts the hold once it works.
    std::fs::write(&ok, "").unwrap();
    call(
        &app,
        Method::Post,
        "/api/projects/demo/deploy/retry",
        json!(null),
    );
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["last"]["ok"] == true
    });
    assert_eq!(state["held"], false);
    assert!(chat_text(&app, &url).contains("Deployed "));

    // Clear lifts a hold without deploying.
    std::fs::remove_file(&ok).unwrap();
    call(&app, Method::Post, "/api/projects/demo/deploy", json!(null));
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["held"] == true
    });
    assert_eq!(state["last"]["ok"], false);
    let state = call(
        &app,
        Method::Post,
        "/api/projects/demo/deploy/clear",
        json!(null),
    );
    assert_eq!(state["held"], false);
}

#[test]
fn without_a_deploy_section_nothing_deploys() {
    let (_d, _repo, _bare, app) = setup("off", "");
    run_and_merge(&app);
    let state = call(&app, Method::Get, "/api/projects/demo/deploy", json!(null));
    assert_eq!(state["configured"], false);
    assert!(state["last"].is_null());
    let (code, _) = req(&app, Method::Post, "/api/projects/demo/deploy");
    assert_eq!(code, 409);
}
