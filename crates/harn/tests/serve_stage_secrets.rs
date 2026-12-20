//! Environment secrets reach the deploy command and nothing else: a fake
//! deploy prints one, a fake agent dumps its env, and the stored log, the API
//! and the card chat show `[redacted]` where the value was.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":2,"total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":50,"cache_creation_input_tokens":0,"cache_read_input_tokens":1000}}"#;
const VALUE: &str = "hunter2-deploy-value";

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

/// A repo with a fake agent that dumps its env, and the given `[deploy]`.
fn setup(deploy: &str) -> (tempfile::TempDir, Arc<App>) {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nenv > {}\necho fixed > done.txt\necho '{RESULT}'\n",
            d.path().join("agent-env").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [autopilot]\npush = \"off\"\n[agent]\ncommand = \"{}\"\n[deploy]\n{deploy}\n",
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
    (d, app)
}

/// Runs one card to Review and merges it (which starts the auto deploy).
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

#[test]
fn a_deploy_sees_its_secrets_and_every_surface_shows_stars() {
    let (d, app) = setup(
        "command = \"echo token=$API_KEY; echo $API_KEY > ../seen\"\nwhen = \"auto\"\n\
         environment = \"staging\"",
    );
    call(
        &app,
        Method::Put,
        "/api/projects/demo/secrets/staging/API_KEY",
        json!({ "value": VALUE }),
    );
    let url = run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["last"].is_object()
    });
    assert_eq!(state["last"]["ok"], true, "{state}");

    // The command saw the value...
    let seen = std::fs::read_to_string(d.path().join("seen")).unwrap();
    assert_eq!(seen.trim(), VALUE);
    // ...the agent never did...
    let agent_env = std::fs::read_to_string(d.path().join("agent-env")).unwrap();
    assert!(!agent_env.contains("API_KEY") && !agent_env.contains(VALUE));

    // ...and the log, the API and the card show stars instead.
    assert!(state["log"].as_str().unwrap().contains("token=[redacted]"));
    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null)).to_string();
    let overview = call(
        &app,
        Method::Get,
        "/api/projects/demo/overview",
        json!(null),
    )
    .to_string();
    let deploys = d.path().join("repo/.harn/deploys");
    let mut everything = vec![state.to_string(), chat, overview];
    for e in std::fs::read_dir(deploys).unwrap() {
        everything.push(std::fs::read_to_string(e.unwrap().path()).unwrap());
    }
    for text in everything {
        assert!(!text.contains(VALUE), "{text}");
    }
}

#[test]
fn an_environment_with_no_secrets_fails_the_deploy_naming_it() {
    let (d, app) = setup("command = \"touch ../ran\"\nwhen = \"auto\"\nenvironment = \"prod-eu\"");
    run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/deploy", |s| {
        s["running"] == false && s["last"].is_object()
    });
    assert_eq!(state["last"]["ok"], false, "{state}");
    assert!(state["last"]["reason"]
        .as_str()
        .unwrap()
        .contains("prod-eu"));
    assert!(!d.path().join("ran").exists());
}
