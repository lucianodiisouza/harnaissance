//! Provider keys end to end: write-only routes, the Test call against a fake
//! provider, and a fake agent that sees only its own provider's key.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

const OPENAI: &str = "sk-openai-secret-1234";
const ANTHROPIC: &str = "sk-anthropic-secret-5678";

fn sh(dir: &std::path::Path, cmd: &str) {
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

/// Answers 200 to requests that carry the OpenAI key, 401 to the rest.
fn fake_provider() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let ok = String::from_utf8_lossy(&buf[..n]).contains(OPENAI);
            let status = if ok { "200 OK" } else { "401 Unauthorized" };
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
        }
    });
    url
}

fn req(app: &App, method: Method, url: &str, body: Value, seen: &mut String) -> (u16, Value) {
    let (code, v) = app.handle(&method, url, &body.to_string());
    seen.push_str(&v.to_string());
    (code, v)
}

#[test]
fn keys_are_write_only_and_reach_only_the_agent_that_names_the_provider() {
    std::env::set_var("HARN_PROVIDER_URL_OPENAI", fake_provider());
    let d = tempfile::tempdir().unwrap();
    let (repo, dump) = (d.path().join("repo"), d.path().join("env-dump"));
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    // The agent dumps its API key variables, and echoes its key in the result.
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho fixed > done.txt\nenv | grep _API_KEY > {}\n\
             echo \"{{\\\"type\\\":\\\"result\\\",\\\"is_error\\\":false,\\\"result\\\":\\\"key $OPENAI_API_KEY\\\",\\\"session_id\\\":\\\"s1\\\"}}\"\n",
            dump.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\nprovider = \"openai\"\n",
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
    let mut seen = String::new();
    let (code, _) = req(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
        &mut seen,
    );
    assert_eq!(code, 200);

    // Nothing stored yet.
    let (code, list) = req(&app, Method::Get, "/api/providers", json!(null), &mut seen);
    assert_eq!(code, 200);
    assert!(list.as_array().unwrap().iter().all(|p| p["set"] == false));

    // Errors: unknown id, empty key.
    let (code, _) = req(
        &app,
        Method::Put,
        "/api/providers/nope",
        json!({ "key": "k" }),
        &mut seen,
    );
    assert_eq!(code, 404);
    let (code, _) = req(
        &app,
        Method::Put,
        "/api/providers/openai",
        json!({ "key": "  " }),
        &mut seen,
    );
    assert_eq!(code, 400);

    // Store two keys; the status shows set, never the key.
    let (code, st) = req(
        &app,
        Method::Put,
        "/api/providers/openai",
        json!({ "key": OPENAI }),
        &mut seen,
    );
    assert_eq!(code, 200);
    assert_eq!(st["id"], "openai");
    assert_eq!(st["set"], true);
    assert!(st["setAt"].as_u64().unwrap() > 0);
    req(
        &app,
        Method::Put,
        "/api/providers/anthropic",
        json!({ "key": ANTHROPIC }),
        &mut seen,
    );
    let (_, list) = req(&app, Method::Get, "/api/providers", json!(null), &mut seen);
    let openai = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "openai")
        .unwrap();
    assert_eq!(openai["set"], true);
    assert_eq!(openai["name"], "OpenAI");

    // Test: the stored key works; a wrong key given in the body fails and is
    // not stored.
    let (code, t) = req(
        &app,
        Method::Post,
        "/api/providers/openai/test",
        json!(null),
        &mut seen,
    );
    assert_eq!((code, &t["ok"]), (200, &json!(true)), "{t}");
    let (code, t) = req(
        &app,
        Method::Post,
        "/api/providers/openai/test",
        json!({ "key": "sk-wrong" }),
        &mut seen,
    );
    assert_eq!(code, 200);
    assert_eq!(t["ok"], false);
    assert!(t["error"].as_str().unwrap().contains("401"), "{t}");
    let (code, _) = req(
        &app,
        Method::Post,
        "/api/providers/nope/test",
        json!(null),
        &mut seen,
    );
    assert_eq!(code, 404);

    // Run a card: the agent sees its own provider's key only.
    let (_, task) = req(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "fix it" }),
        &mut seen,
    );
    let url = format!("/api/tasks/{}", task["id"].as_str().unwrap());
    req(
        &app,
        Method::Patch,
        &url,
        json!({ "column": "ready" }),
        &mut seen,
    );
    app.tick().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, t) = req(&app, Method::Get, &url, json!(null), &mut seen);
        if t["column"] != "running" && t["column"] != "ready" {
            assert_eq!(t["column"], "review", "{t}");
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {t}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let env = std::fs::read_to_string(&dump).unwrap();
    assert!(env.contains(&format!("OPENAI_API_KEY={OPENAI}")), "{env}");
    assert!(!env.contains(ANTHROPIC), "{env}");
    req(
        &app,
        Method::Get,
        &format!("{url}/chat"),
        json!(null),
        &mut seen,
    );

    // Nothing the server says, and no run log, has a key.
    assert!(!seen.contains(OPENAI), "an API response has the key");
    assert!(!seen.contains(ANTHROPIC), "an API response has the key");
    let runs = repo.join(".harn/runs");
    let mut logs = 0;
    for e in std::fs::read_dir(&runs).unwrap() {
        let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
        assert!(!text.contains(OPENAI), "a run log has the key: {text}");
        assert!(!text.contains(ANTHROPIC), "a run log has the key");
        logs += 1;
    }
    assert!(logs > 0);

    // Delete clears it.
    let (code, st) = req(
        &app,
        Method::Delete,
        "/api/providers/openai",
        json!(null),
        &mut seen,
    );
    assert_eq!((code, &st["set"]), (200, &json!(false)));
    let (code, _) = req(
        &app,
        Method::Post,
        "/api/providers/openai/test",
        json!(null),
        &mut seen,
    );
    assert_eq!(code, 400);
}
