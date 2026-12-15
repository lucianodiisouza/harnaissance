//! Routes in runs: a usage limit cools down only the route that hit it, the
//! card finishes on the next route and records it, and the worker pauses only
//! when no route is left.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// The model in the call picks the route. `limit-a`, `limit-b` and `limit`
/// (each holding a reset time in seconds) make the next call on that route
/// hit the usage limit.
const AGENT: &str = r#"#!/bin/sh
D=$(dirname "$0")
emit() { printf '{"type":"result","is_error":%s,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1" "$2"; }
limit() { r=$(cat "$D/$1"); rm "$D/$1"; printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}\n' "$r"; emit true "Claude AI usage limit reached|$r"; exit 0; }
case "$*" in
  *"--model model-a"*) [ -f "$D/limit-a" ] && limit limit-a ;;
  *"--model model-b"*) [ -f "$D/limit-b" ] && limit limit-b ;;
  *) [ -f "$D/limit" ] && limit limit ;;
esac
echo fixed > done.txt
emit false ok
"#;

const ROUTES: &str = r#"
[[routing.routes]]
name = "route-a"
agent = "claude"
model = "model-a"
when = { role = "implementer" }
[[routing.routes]]
name = "route-b"
agent = "claude"
model = "model-b"
when = { role = "implementer" }
"#;

const RESET: u64 = 4_102_444_800; // 2100-01-01, seconds

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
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
    Env {
        _dir: dir,
        root,
        app,
    }
}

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

/// Waits until no run is in flight, without ticking.
fn settle(app: &Arc<App>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while call(app, Method::Get, "/api/status", json!(null))["running"] != 0 {
        assert!(Instant::now() < deadline, "timed out waiting for the run");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs the worker until `done` holds for `url`.
fn drive(app: &Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.tick().unwrap();
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn new_card(app: &App) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "the file thing", "column": "ready" }),
    );
    t["id"].as_str().unwrap().to_string()
}

/// The route recorded for the implementer on the card.
fn implementer_route(t: &Value) -> Option<String> {
    t["routes"]
        .as_array()?
        .iter()
        .rfind(|r| r["role"] == "implementer")
        .and_then(|r| r["route"].as_str().map(String::from))
}

#[test]
fn a_limited_route_cools_down_and_the_card_finishes_on_the_next_one() {
    let e = setup(ROUTES);
    std::fs::write(e.root.join("limit-a"), RESET.to_string()).unwrap();
    let id = new_card(&e.app);
    let url = format!("/api/tasks/{id}");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);

    // Route A hit its limit: the card is back in Ready and the worker is not paused.
    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(implementer_route(&t).as_deref(), Some("route-a"), "{t}");
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert!(s["hold"].is_null(), "no worker pause: {s}");

    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert_eq!(implementer_route(&t).as_deref(), Some("route-b"), "{t}");
    assert_eq!(t["model"], "model-b");
    let record = t["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["route"] == "route-b")
        .unwrap();
    assert!(
        record["reason"]
            .as_str()
            .unwrap()
            .contains("route-a skipped"),
        "the reason names the skipped route: {record}"
    );
    settle(&e.app);

    // The run log has the route events.
    let logs = std::fs::read_dir(e.root.join("repo/.harn/runs")).unwrap();
    let all: String = logs
        .filter_map(|f| std::fs::read_to_string(f.unwrap().path()).ok())
        .collect();
    assert!(all.contains("\"event\":\"route\""), "{all}");
    assert!(all.contains("\"route\":\"route-b\""), "{all}");
}

#[test]
fn the_worker_pauses_only_when_every_route_is_limited() {
    let e = setup(ROUTES);
    std::fs::write(e.root.join("limit-a"), RESET.to_string()).unwrap();
    std::fs::write(e.root.join("limit-b"), RESET.to_string()).unwrap();
    let id = new_card(&e.app);
    let url = format!("/api/tasks/{id}");

    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert!(s["hold"].is_null(), "route B is still free: {s}");

    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "usage_limit", "{s}");
    assert_eq!(s["hold"]["until"], RESET * 1000 + 60_000);
    assert_eq!(
        call(&e.app, Method::Get, &url, json!(null))["column"],
        "ready"
    );
    assert_eq!(e.app.tick().unwrap(), 0, "paused");
}

#[test]
fn without_routing_a_card_runs_as_before_and_a_limit_pauses_the_worker() {
    let e = setup("");
    let id = new_card(&e.app);
    let url = format!("/api/tasks/{id}");
    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert_eq!(implementer_route(&t).as_deref(), Some("standard"), "{t}");
    settle(&e.app);

    std::fs::write(e.root.join("limit"), RESET.to_string()).unwrap();
    let id = new_card(&e.app);
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "usage_limit", "{s}");
    let t = call(
        &e.app,
        Method::Get,
        &format!("/api/tasks/{id}"),
        json!(null),
    );
    assert_eq!(t["column"], "ready", "{t}");
}
