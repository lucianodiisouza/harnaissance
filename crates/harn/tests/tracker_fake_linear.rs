//! Tracker import and report-back end to end against a fake local Linear.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::{Method, Response, Server};

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}"#;
const KEY: &str = "lin_api_secret_value";

fn sh(dir: &Path, cmd: &str) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{cmd}");
}

fn call(app: &App, method: Method, url: &str, body: Value, seen: &mut String) -> (u16, Value) {
    let (code, v) = app.handle(&method, url, &body.to_string());
    seen.push_str(&v.to_string());
    (code, v)
}

/// A fake Linear: records each GraphQL call as "kind|authorization".
fn fake_linear(
    stop: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<String>>>,
) -> (String, std::thread::JoinHandle<()>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let h = std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(50)) else {
                continue;
            };
            let mut body = String::new();
            std::io::Read::read_to_string(req.as_reader(), &mut body).unwrap();
            let auth = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let reply = if body.contains("commentCreate") {
                log.lock().unwrap().push(format!("comment|{auth}"));
                json!({"data": {"commentCreate": {"success": true}}})
            } else if body.contains("issueUpdate") {
                log.lock().unwrap().push(format!("update|{auth}"));
                json!({"data": {"issueUpdate": {"success": true}}})
            } else if body.contains("workflowStates") {
                json!({"data": {"workflowStates": {"nodes": [{"id": "st1", "name": "Done", "type": "completed"}]}}})
            } else {
                log.lock().unwrap().push(format!("issues|{auth}"));
                let nodes: Vec<Value> = (1..=2)
                    .map(|i| {
                        json!({"id": format!("iss{i}"), "identifier": format!("ENG-{i}"),
                        "title": format!("Issue {i}"), "description": "d",
                        "url": format!("https://linear.app/x/ENG-{i}")})
                    })
                    .collect();
                json!({"data": {"issues": {"nodes": nodes}}})
            };
            let _ = req.respond(Response::from_string(reply.to_string()));
        }
    });
    (base, h)
}

fn scenario(done: bool, base_seen: &mut String) {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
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
             [agent]\ncommand = \"{}\"\n[tracker]\nkind = \"linear\"\nteam = \"ENG\"\ndone = {done}\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(d.path().join("home"));
    let seen = base_seen;
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({"path": repo, "name": "Demo"}),
        seen,
    );

    // No key yet: 409 with a message.
    let (code, v) = call(
        &app,
        Method::Post,
        "/api/projects/demo/tracker/import",
        json!(null),
        seen,
    );
    assert_eq!(code, 409, "{v}");
    let (_, v) = call(
        &app,
        Method::Get,
        "/api/projects/demo/tracker",
        json!(null),
        seen,
    );
    assert_eq!(
        (v["configured"].clone(), v["hasKey"].clone()),
        (json!(true), json!(false))
    );

    let (code, _) = call(
        &app,
        Method::Put,
        "/api/projects/demo/tracker/key",
        json!({"key": KEY}),
        seen,
    );
    assert_eq!(code, 200);
    let (_, v) = call(
        &app,
        Method::Get,
        "/api/projects/demo/tracker",
        json!(null),
        seen,
    );
    assert_eq!(v["hasKey"], true);
    assert_eq!(v["team"], "ENG");
    assert_eq!(v["done"], done);

    let (_, v) = call(
        &app,
        Method::Post,
        "/api/projects/demo/tracker/import",
        json!(null),
        seen,
    );
    assert_eq!(
        (v["created"].clone(), v["skipped"].clone()),
        (json!(2), json!(0))
    );
    let (_, v) = call(
        &app,
        Method::Post,
        "/api/projects/demo/tracker/import",
        json!(null),
        seen,
    );
    assert_eq!(
        (v["created"].clone(), v["skipped"].clone()),
        (json!(0), json!(2))
    );

    let (_, tasks) = call(
        &app,
        Method::Get,
        "/api/tasks?project=demo",
        json!(null),
        seen,
    );
    let tasks = tasks.as_array().unwrap().clone();
    assert_eq!(tasks.len(), 2, "{tasks:?}");
    assert!(tasks
        .iter()
        .all(|t| t["column"] == "backlog" && t["source"]["kind"] == "linear"));
    let id = tasks[0]["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Patch, &url, json!({"column": "ready"}), seen);
    assert_eq!(app.tick().unwrap(), 1);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, t) = call(&app, Method::Get, &url, json!(null), seen);
        if t["column"] != "running" {
            assert_eq!(t["column"], "review", "{t}");
            break;
        }
        assert!(Instant::now() < deadline, "task never finished");
        std::thread::sleep(Duration::from_millis(100));
    }
    let (code, _) = call(
        &app,
        Method::Post,
        &format!("{url}/merge"),
        json!(null),
        seen,
    );
    assert_eq!(code, 200);
    let (_, t) = call(&app, Method::Get, &url, json!(null), seen);
    assert_eq!(t["column"], "done");
    let (_, chat) = call(&app, Method::Get, &format!("{url}/chat"), json!(null), seen);
    assert!(!chat.to_string().contains("Could not report"), "{chat}");
}

#[test]
fn import_and_report_back_never_leak_the_key() {
    let stop = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let (base, handle) = fake_linear(stop.clone(), log.clone());
    // SAFETY: this file has a single test, so nothing else reads the env.
    unsafe {
        std::env::set_var("HARN_LINEAR_API_BASE", &base);
        std::env::remove_var("HARN_LINEAR_API_KEY");
    }
    let mut seen = String::new();

    scenario(true, &mut seen);
    let calls: Vec<String> = log.lock().unwrap().clone();
    let count = |k: &str| calls.iter().filter(|c| c.starts_with(k)).count();
    assert_eq!(count("comment"), 1, "{calls:?}");
    assert_eq!(count("update"), 1, "{calls:?}");
    assert!(calls.iter().all(|c| c.ends_with(KEY)), "{calls:?}");
    log.lock().unwrap().clear();

    scenario(false, &mut seen);
    let calls: Vec<String> = log.lock().unwrap().clone();
    let count = |k: &str| calls.iter().filter(|c| c.starts_with(k)).count();
    assert_eq!(count("comment"), 1, "{calls:?}");
    assert_eq!(count("update"), 0, "{calls:?}");

    assert!(!seen.contains(KEY), "the key leaked into an API response");
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
}
