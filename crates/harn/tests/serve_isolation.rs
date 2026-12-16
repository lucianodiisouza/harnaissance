//! `isolation = "required"` fails a card that would run on the host, before
//! any agent starts; `best-effort` runs it as before.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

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

fn drive(app: &Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.tick().unwrap();
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) && call(app, Method::Get, "/api/status", json!(null))["running"] == 0 {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn isolation(app: &App, mode: &str) {
    call(
        app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 2, "minFreeGb": 0, "isolation": mode }),
    );
}

fn card(app: &App, title: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": title, "column": "ready" }),
    );
    format!("/api/tasks/{}", t["id"].as_str().unwrap())
}

#[test]
fn required_fails_a_card_that_would_run_on_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let marker = root.join("marker");
    let agent = root.join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho run >> notes.txt\necho run >> {}\n\
             printf '{{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s1\",\"num_turns\":1,\"total_cost_usd\":0.01,\"usage\":{{\"input_tokens\":10,\"output_tokens\":5}}}}\\n'\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let toml = |extra: &str| {
        format!(
            "checks = [\"test -f notes.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\nsandbox = false\n{extra}",
            agent.display()
        )
    };
    std::fs::write(repo.join("harn.toml"), toml("")).unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    // A docker that is installed but refuses every call.
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let docker = bin.join("docker");
    std::fs::write(&docker, "#!/bin/sh\necho no daemon >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A codex that leaves the same marker when it runs, for the routed agent.
    // The catalog's probes (`--version`, `login status`) leave none.
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version|login) exit 0 ;; esac\necho run >> {}\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{old}", bin.display()));

    let app = App::new(root.join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );

    // Required, no [env], no sandbox: failed before the agent starts.
    isolation(&app, "required");
    let url = card(&app, "first card");
    let t = drive(&app, &url, |t| t["column"] == "failed");
    let err = t["error"].as_str().unwrap_or_default();
    assert!(err.contains("isolation is required"), "{t}");
    assert!(
        err.contains("[env]") && err.contains("Settings > Isolation"),
        "{err}"
    );
    assert!(!marker.exists(), "the agent must not start");

    // Best-effort runs it as before.
    isolation(&app, "best-effort");
    let url = card(&app, "second card");
    drive(&app, &url, |t| t["column"] == "review");
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();

    // Required with an [env] container that cannot start: no agent either.
    std::fs::write(
        repo.join("harn.toml"),
        toml("[env]\nimage = \"nope:latest\"\n"),
    )
    .unwrap();
    isolation(&app, "required");
    let url = card(&app, "third card");
    let t = drive(&app, &url, |t| t["column"] == "failed");
    assert!(
        t["error"]
            .as_str()
            .unwrap_or_default()
            .contains("container:"),
        "{t}"
    );
    assert!(!marker.exists(), "the agent must not start");

    // Required, a sandboxed Claude base agent, but a route that switches the
    // implementer to Codex: the routed agent is not isolated, so no run.
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"test -f notes.txt\"]\nfixes = []\n\
             [[routing.routes]]\nname = \"codex\"\nagent = \"codex\"\nwhen = {{ role = \"implementer\" }}\n\
             [agent]\ncommand = \"{}\"\nsandbox = true\n",
            agent.display()
        ),
    )
    .unwrap();
    let url = card(&app, "fourth card");
    let t = drive(&app, &url, |t| t["column"] == "failed");
    let err = t["error"].as_str().unwrap_or_default();
    assert!(err.contains("isolation is required"), "{t}");
    if harn::agent::sandbox_unavailable().is_none() {
        // The base agent passed the first gate; the route check stopped it.
        assert!(err.contains("would run on the host"), "{err}");
    }
    assert!(!marker.exists(), "the routed agent must not start");
}
