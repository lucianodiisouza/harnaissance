//! A fake agent prints a project secret it was given through `[agent] env`
//! and the stored provider key. The run log, the live feed and the card chat
//! show `[redacted]` where the values were.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

const TOKEN: &str = "staging-token-value-123";
const KEY: &str = "sk-provider-key-456789";

fn sh(dir: &Path, cmd: &str) {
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

#[test]
fn run_log_feed_and_chat_never_show_the_secrets() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    // The agent prints both values in a message and in its final result.
    let agent = d.path().join("fake-agent");
    let script = r##"#!/bin/sh
echo fixed > done.txt
MSG="leaked $API_TOKEN and $OPENAI_API_KEY"
echo "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\"$MSG\"}]}}"
echo "{\"type\":\"result\",\"is_error\":false,\"result\":\"$MSG\",\"session_id\":\"s1\",\"num_turns\":1,\"total_cost_usd\":0.01,\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}"
"##;
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [autopilot]\npush = \"off\"\n[agent]\ncommand = \"{}\"\nprovider = \"openai\"\n\
             [agent.env]\nAPI_TOKEN = \"{TOKEN}\"\n",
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
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    call(
        &app,
        Method::Put,
        "/api/projects/demo/secrets/staging/API_TOKEN",
        json!({ "value": TOKEN }),
    );
    call(
        &app,
        Method::Put,
        "/api/providers/openai",
        json!({ "key": KEY }),
    );

    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "fix it" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let t = call(&app, Method::Get, &url, json!(null));
        if t["column"] != "running" {
            assert_eq!(t["column"], "review", "{t}");
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {t}");
        std::thread::sleep(Duration::from_millis(100));
    }

    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null)).to_string();
    let live = call(&app, Method::Get, &format!("{url}/live"), json!(null)).to_string();
    let runs = repo.join(".harn/runs");
    let mut logs = String::new();
    for e in std::fs::read_dir(runs).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "jsonl") {
            logs.push_str(&std::fs::read_to_string(p).unwrap());
        }
    }
    // The agent did print the text, so the log has the feed with the mask.
    assert!(logs.contains("[redacted]"), "{logs}");
    assert!(chat.contains("[redacted]"), "{chat}");
    for (what, text) in [("run log", &logs), ("chat", &chat), ("live", &live)] {
        assert!(
            !text.contains(TOKEN) && !text.contains(KEY),
            "{what} leaked: {text}"
        );
    }
}
