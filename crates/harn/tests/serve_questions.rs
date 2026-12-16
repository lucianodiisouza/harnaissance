//! Cards that ask: the planner or an agent asks on the card, the card waits
//! for the person (or the autopilot timeout) while other cards keep running,
//! and the answers resume the same card.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// Every call is logged in `prompts`. A card titled "needs a choice" asks on
/// its first call and passes once a prompt carries the answer. The planner
/// asks once when `planner-asks` exists, then plans once the request carries
/// the answers.
const AGENT: &str = r#"#!/bin/sh
D=$(dirname "$0")
echo "$*" >> "$D/prompts"
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
ASK='Need to know. ASK: [{\"id\":\"hosting\",\"text\":\"Where is it hosted?\",\"options\":[\"Vercel\",\"Netlify\"],\"suggested\":\"Vercel\"},{\"id\":\"style\",\"text\":\"Which style?\"}]'
case "$*" in
  *"Plan this request"*)
    case "$*" in
      *"The person answered your questions"*) emit 'PLAN: {\"title\": \"Planned after answers\", \"body\": \"Do it.\"}' ;;
      *) if [ -f "$D/planner-asks" ]; then emit "$ASK"; else emit 'PLAN: {\"title\": \"Planned\", \"body\": \"Do it.\"}'; fi ;;
    esac ;;
  *"needs a choice"*)
    case "$*" in
      *"A: Vercel"*) echo fixed > done.txt; emit ok ;;
      *) emit "$ASK" ;;
    esac ;;
  *) echo fixed > done.txt; emit ok ;;
esac
"#;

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

fn settle(app: &Arc<App>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while call(app, Method::Get, "/api/status", json!(null))["running"] != 0 {
        assert!(Instant::now() < deadline, "timed out waiting for the run");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ticks the worker until `done` holds for `url`.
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

/// Polls without ticking, so nothing is picked up meanwhile.
fn wait(app: &App, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn new_card(app: &App, title: &str, column: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": title, "column": column }),
    );
    t["id"].as_str().unwrap().to_string()
}

fn answers() -> Value {
    json!({ "answers": [
        { "id": "hosting", "text": "Vercel" },
        { "id": "style", "text": "Minimal" },
    ] })
}

fn chat_texts(app: &App, id: &str) -> Vec<String> {
    call(
        app,
        Method::Get,
        &format!("/api/tasks/{id}/chat"),
        json!(null),
    )
    .as_array()
    .unwrap()
    .iter()
    .map(|c| c["text"].as_str().unwrap().to_string())
    .collect()
}

fn prompts(e: &Env) -> String {
    std::fs::read_to_string(e.root.join("prompts")).unwrap_or_default()
}

#[test]
fn a_waiting_card_lets_others_run_and_the_answer_resumes_it() {
    let e = setup("");
    let first = new_card(&e.app, "needs a choice", "ready");
    let url = format!("/api/tasks/{first}");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);

    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["questions"].as_array().unwrap().len(), 2, "{t}");
    assert!(t["questionsAt"].as_u64().is_some());
    assert!(t["branch"].is_string() && t["session"].is_string(), "{t}");
    assert_eq!(e.app.tick().unwrap(), 0, "a waiting card is not picked");

    // Not answered fully, unknown ids and empty answers are refused.
    let post = |body: Value| {
        e.app
            .handle(&Method::Post, &format!("{url}/answer"), &body.to_string())
    };
    assert_eq!(
        post(json!({ "answers": [{ "id": "hosting", "text": "x" }] })).0,
        400
    );
    assert_eq!(
        post(json!({ "answers": [{ "id": "nope", "text": "x" }] })).0,
        400
    );
    assert_eq!(
        post(
            json!({ "answers": [{ "id": "hosting", "text": " " }, { "id": "style", "text": "y" }] })
        )
        .0,
        400
    );

    // Another card runs to Review meanwhile.
    let other = new_card(&e.app, "plain card", "ready");
    let o = drive(&e.app, &format!("/api/tasks/{other}"), |t| {
        t["column"] == "review"
    });
    assert_eq!(o["column"], "review");
    assert!(call(&e.app, Method::Get, &url, json!(null))["questions"].is_array());

    let (code, _) = post(answers());
    assert_eq!(code, 200);
    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert!(t["questions"].is_null(), "{t}");
    assert!(prompts(&e).contains("A: Vercel"), "{}", prompts(&e));
    assert_eq!(post(answers()).0, 409, "no longer waiting");
}

#[test]
fn a_planner_that_asks_is_answered_and_then_plans() {
    let e = setup("[autopilot]\nqueue = true");
    std::fs::write(e.root.join("planner-asks"), "").unwrap();
    let id = new_card(&e.app, "build the site", "backlog");
    let url = format!("/api/tasks/{id}");
    call(&e.app, Method::Post, &format!("{url}/plan"), json!(null));

    let t = wait(&e.app, &url, |t| t["questions"].is_array());
    assert_eq!(t["column"], "backlog", "{t}");
    assert_eq!(t["planning"], false, "{t}");
    let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
    assert!(chat
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "questions" && c["meta"]["questions"].is_array()));
    assert_eq!(e.app.tick().unwrap(), 0);
    assert_eq!(
        call(&e.app, Method::Get, &url, json!(null))["planning"],
        false,
        "autopilot-less worker does not plan a waiting card"
    );

    call(&e.app, Method::Post, &format!("{url}/answer"), answers());
    let t = wait(&e.app, &url, |t| {
        t["planning"] == false && t["column"] == "ready"
    });
    assert_eq!(t["title"], "Planned after answers", "{t}");
    assert!(t["questions"].is_null());
}

#[test]
fn the_autopilot_timeout_takes_the_suggested_answers() {
    let e = setup("[autopilot]\nanswer_after_minutes = 0");
    let id = new_card(&e.app, "needs a choice", "ready");
    let url = format!("/api/tasks/{id}");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);
    assert!(call(&e.app, Method::Get, &url, json!(null))["questions"].is_array());

    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert!(t["questions"].is_null(), "{t}");
    let texts = chat_texts(&e.app, &id);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("took the suggested answers") && t.contains("A: Vercel")),
        "{texts:?}"
    );
    let p = prompts(&e);
    assert!(
        p.contains("A: Vercel") && p.contains("Use your best judgment"),
        "{p}"
    );
}

fn fake_push_subscription(port: u16) -> Value {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let secret = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let p256dh = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_bytes());
    let mut auth = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut auth);
    json!({
        "endpoint": format!("http://127.0.0.1:{port}/push"),
        "p256dh": p256dh,
        "auth": URL_SAFE_NO_PAD.encode(auth),
    })
}

#[test]
fn a_waiting_card_sends_exactly_one_push() {
    let e = setup("");
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let counter = std::thread::spawn(move || {
        let mut count = 0usize;
        while stop_rx.try_recv().is_err() {
            if let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) {
                let _ = req.respond(tiny_http::Response::empty(201));
                count += 1;
            }
        }
        count
    });
    call(
        &e.app,
        Method::Post,
        "/api/push/subscribe",
        fake_push_subscription(port),
    );
    let id = new_card(&e.app, "needs a choice", "ready");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);
    for _ in 0..5 {
        e.app.tick().unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    stop_tx.send(()).unwrap();
    assert_eq!(counter.join().unwrap(), 1);
    assert!(call(
        &e.app,
        Method::Get,
        &format!("/api/tasks/{id}"),
        json!(null)
    )["questions"]
        .is_array());
}
