//! The board end to end against a fake agent: a Ready task is picked by the
//! worker, lands in Review, and merging it brings the change to main.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::board::{Board, Column, Task};
use harn::git;
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// Tests that point the fake agent at their own `HARN_TEST_DIR` hold this for
/// their whole run: the variable is process-wide.
static TEST_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// `main`'s commit in a bare remote. An explicit `--git-dir` is required:
/// with `safe.bareRepository = explicit` (as set on some machines/CI), git
/// refuses to run inside a bare repo found only by directory discovery.
fn bare_head(bare: &Path) -> String {
    sh(bare, "git --git-dir=. rev-parse main")
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

/// A push subscription with real P-256 subscriber keys, so `push::notify`
/// really encrypts a payload for it, pointed at a fake push service the
/// test runs itself.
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

/// A fake push service: every `notify()` sent to its endpoint (`port`)
/// bumps the count the returned handle gives once stopped.
fn push_counter() -> (
    u16,
    std::sync::mpsc::Sender<()>,
    std::thread::JoinHandle<usize>,
) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let mut count = 0usize;
        while stop_rx.try_recv().is_err() {
            if let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) {
                let _ = req.respond(tiny_http::Response::empty(201));
                count += 1;
            }
        }
        count
    });
    (port, stop_tx, handle)
}

#[test]
fn a_card_reaching_review_sends_exactly_one_push() {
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
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
    let (port, stop_tx, received) = push_counter();

    call(
        &app,
        Method::Post,
        "/api/push/subscribe",
        fake_push_subscription(port),
    );

    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    assert_eq!(p["id"], "demo");
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "make done.txt say fixed" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);

    let task = wait_until(&app, &url, |t| t["column"] != "running");
    assert_eq!(task["column"], "review", "{task}");

    // Give the (local, synchronous) push send a moment to land, then a
    // moment more to make sure no second one follows.
    std::thread::sleep(Duration::from_millis(500));
    stop_tx.send(()).unwrap();
    assert_eq!(received.join().unwrap(), 1);
}

#[test]
fn a_card_reaching_failed_sends_exactly_one_push() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        "#!/bin/sh\necho '{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s1\",\"usage\":{}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"harn-no-such-tool --check\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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
    let (port, stop_tx, received) = push_counter();

    call(
        &app,
        Method::Post,
        "/api/push/subscribe",
        fake_push_subscription(port),
    );
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "anything" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);

    let task = wait_until(&app, &url, |t| t["column"] != "running");
    assert_eq!(task["column"], "failed", "{task}");

    std::thread::sleep(Duration::from_millis(500));
    stop_tx.send(()).unwrap();
    assert_eq!(received.join().unwrap(), 1);
}

#[test]
fn push_is_skipped_when_notifications_are_disabled() {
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
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
        Method::Put,
        "/api/settings",
        json!({ "notificationsEnabled": false }),
    );
    let (port, stop_tx, received) = push_counter();

    call(
        &app,
        Method::Post,
        "/api/push/subscribe",
        fake_push_subscription(port),
    );
    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    assert_eq!(p["id"], "demo");
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "make done.txt say fixed" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);

    let task = wait_until(&app, &url, |t| t["column"] != "running");
    assert_eq!(task["column"], "review", "{task}");

    std::thread::sleep(Duration::from_millis(500));
    stop_tx.send(()).unwrap();
    assert_eq!(
        received.join().unwrap(),
        0,
        "notificationsEnabled: false must suppress the push"
    );
}

#[test]
fn push_is_skipped_for_a_failed_card_when_notifications_are_disabled() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        "#!/bin/sh\necho '{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s1\",\"usage\":{}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"harn-no-such-tool --check\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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
        Method::Put,
        "/api/settings",
        json!({ "notificationsEnabled": false }),
    );
    let (port, stop_tx, received) = push_counter();

    call(
        &app,
        Method::Post,
        "/api/push/subscribe",
        fake_push_subscription(port),
    );
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "anything" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);

    let task = wait_until(&app, &url, |t| t["column"] != "running");
    assert_eq!(task["column"], "failed", "{task}");

    std::thread::sleep(Duration::from_millis(500));
    stop_tx.send(()).unwrap();
    assert_eq!(
        received.join().unwrap(),
        0,
        "notificationsEnabled: false must suppress the push even for a Failed card"
    );
}

#[test]
fn ready_task_runs_lands_in_review_and_merges() {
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
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    assert_eq!(p["id"], "demo");

    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "make done.txt say fixed" }),
    );
    assert_eq!(t["column"], "backlog");
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");

    // Backlog does not run; moving to Ready queues it.
    assert_eq!(app.tick().unwrap(), 0);
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);
    // Running cards cannot be dragged.
    let (code, _) = app.handle(
        &Method::Patch,
        &url,
        &json!({ "column": "backlog" }).to_string(),
    );
    assert_eq!(code, 409);

    let deadline = Instant::now() + Duration::from_secs(30);
    let task = loop {
        let t = call(&app, Method::Get, &url, json!(null));
        if t["column"] != "running" {
            break t;
        }
        assert!(Instant::now() < deadline, "task never finished");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(task["column"], "review", "{task}");
    assert_eq!(task["attempts"], 1);
    assert_eq!(task["runs"].as_array().unwrap().len(), 1);

    let log = task["runs"][0].as_str().unwrap();
    let run = call(
        &app,
        Method::Get,
        &format!("/api/projects/demo/runs/{log}"),
        json!(null),
    );
    assert_eq!(run["summary"]["status"], "passed");

    let diff = call(&app, Method::Get, &format!("{url}/diff"), json!(null));
    assert!(diff["patch"].as_str().unwrap().contains("+fixed"));

    let board = call(&app, Method::Get, "/api/projects", json!(null));
    assert_eq!(board[0]["counts"]["review"], 1);

    call(&app, Method::Post, &format!("{url}/merge"), json!(null));
    assert_eq!(
        std::fs::read_to_string(repo.join("done.txt")).unwrap(),
        "fixed\n"
    );
    let done = call(&app, Method::Get, &url, json!(null));
    assert_eq!(done["column"], "done");
    assert_eq!(done["landedSha"], sh(&repo, "git rev-parse HEAD"), "{done}");
    assert!(done["landedAt"].as_u64().unwrap() > 0, "{done}");
    assert!(
        sh(&repo, "git branch --list 'harn/*'").is_empty(),
        "branch removed"
    );
}

/// One fake `claude` for every role: the planner answers with a PLAN line,
/// the reviewer asks for changes once and then approves, the implementer
/// writes the file.
const ROLES_AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Plan this request"*)
    emit 'PLAN: {\"title\": \"Make done.txt say fixed\", \"body\": \"Write done.txt.\", \"agent\": \"writer\", \"subtasks\": [{\"title\": \"Document done.txt\", \"agent\": \"ghost\"}]}' ;;
  *"You are the reviewer"*)
    n=$(cat "$HARN_TEST_DIR/reviews" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$HARN_TEST_DIR/reviews"
    if [ "$n" = 1 ]; then emit 'VERDICT: {\"verdict\": \"changes\", \"comments\": [\"add a newline\"]}'
    else emit 'VERDICT: {\"verdict\": \"approve\"}'; fi ;;
  *)
    echo "$*" | grep -q "add a newline" && echo second >> "$HARN_TEST_DIR/implementer"
    echo "$*" | grep -q "asks for these changes" && echo changes >> "$HARN_TEST_DIR/implementer"
    echo fixed > done.txt; emit ok ;;
esac
"#;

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

#[test]
fn planner_implementer_reviewer_and_change_request() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, ROLES_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\nmax_attempts = 3\n\
             [agent]\ncommand = \"{}\"\n\
             [agents.writer]\ndescription = \"writes files\"\nprompt = \"You write files.\"\n\
             [review]\nenabled = true\nmax_rounds = 3\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    // SAFETY: TEST_DIR_LOCK keeps the tests that use HARN_TEST_DIR apart.
    let _env = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { std::env::set_var("HARN_TEST_DIR", d.path()) };

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "roles" }),
    );
    let agents = call(&app, Method::Get, "/api/projects/roles/agents", json!(null));
    assert_eq!(agents["agents"][0]["name"], "writer");
    assert_eq!(agents["review"]["enabled"], true);

    // Planner: rewrites the card, keeps only known profiles, adds a subtask.
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "roles", "title": "the file thing" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Post, &format!("{url}/plan"), json!(null));
    let planned = wait_until(&app, &url, |t| t["planning"] == false);
    assert_eq!(planned["title"], "Make done.txt say fixed", "{planned}");
    assert_eq!(planned["agent"], "writer");
    let all = call(&app, Method::Get, "/api/tasks?project=roles", json!(null));
    let sub = all
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["parent"] == id.as_str())
        .expect("subtask");
    assert_eq!(sub["title"], "Document done.txt");
    assert!(sub["agent"].is_null(), "unknown profile dropped");

    // Implementer + reviewer: the first review sends it back, the second approves.
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let reviewed = wait_until(&app, &url, |t| {
        t["column"] != "running" && t["column"] != "ready"
    });
    assert_eq!(reviewed["column"], "review", "{reviewed}");
    assert_eq!(reviewed["review"]["verdict"], "approve");
    assert_eq!(reviewed["attempts"], 2);
    let log = reviewed["runs"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    let run = call(
        &app,
        Method::Get,
        &format!("/api/projects/roles/runs/{log}"),
        json!(null),
    );
    let reviews = run["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "review")
        .count();
    assert_eq!(reviews, 2);
    assert_eq!(run["events"][0]["role"], "writer");

    // A person asks for changes: same branch, the agent gets the comment.
    let branch = reviewed["branch"].clone();
    let back = call(
        &app,
        Method::Post,
        &format!("{url}/changes"),
        json!({ "text": "use caps" }),
    );
    assert_eq!(back["column"], "ready");
    app.tick().unwrap();
    let again = wait_until(&app, &url, |t| {
        t["column"] == "review"
            && t["feedback"].is_null()
            && t["runs"].as_array().unwrap().len() == 3
    });
    assert_eq!(again["branch"], branch);
    let calls = std::fs::read_to_string(d.path().join("implementer")).unwrap();
    assert_eq!(calls, "second\nchanges\n");

    // The card's conversation tells the whole story, in order.
    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null));
    let who: Vec<String> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{}:{}",
                e["author"].as_str().unwrap(),
                e["kind"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        who,
        vec![
            "you:message",
            "planner:spec",
            "writer:summary",
            "reviewer:review",
            "writer:summary",
            "reviewer:review",
            "harn:status",
            "you:message",
            "writer:summary",
            "reviewer:review",
            "harn:status",
        ],
        "{chat}"
    );
    assert!(chat[3]["text"].as_str().unwrap().contains("add a newline"));
    assert_eq!(chat[5]["meta"]["verdict"], "approve");

    // A message on a Review card is a change request; on a Done card it is refused.
    let r = call(
        &app,
        Method::Post,
        &format!("{url}/chat"),
        json!({ "text": "one more thing" }),
    );
    assert_eq!(r["task"]["column"], "ready");
    assert_eq!(r["task"]["feedback"], "one more thing");
}

/// A planner that names other cards by number in `depends_on_cards`.
const PLAN_DEPS_AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Plan this request"*)
    emit 'PLAN: {\"title\": \"Planned main\", \"body\": \"spec\", \"depends_on_cards\": [1, 3, 2, 4, 9999]}' ;;
esac
"#;

/// A valid card number (1) ends up as the real id on `dependsOn`; a self
/// reference (3, the card's own number), an epic (2), a number that would
/// create a cycle (4, which already depends on the card being planned), and
/// an unknown number (9999) are all silently dropped.
#[test]
fn planner_resolves_cross_card_dependencies_by_number_and_drops_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, PLAN_DEPS_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = []\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
        json!({ "path": repo, "name": "demo" }),
    );

    // #1: a plain card the planned card may legally depend on.
    let dep = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "dep card" }),
    );
    assert_eq!(dep["number"], 1);
    let dep_id = dep["id"].as_str().unwrap().to_string();

    // #2: an epic, which cannot be a dependency.
    let epic = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "epic card", "kind": "epic" }),
    );
    assert_eq!(epic["number"], 2);

    // #3: the card the planner is about to rewrite (its own number).
    let main = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "main card" }),
    );
    assert_eq!(main["number"], 3);
    let main_id = main["id"].as_str().unwrap().to_string();

    // #4: already depends on the main card, so the main card depending on
    // it back would be a cycle.
    let board = harn::board::Board::open(&repo);
    let mut downstream = harn::board::Task::new(
        "demo",
        "downstream card",
        "",
        harn::board::Column::Backlog,
        100.0,
    );
    downstream.depends_on = vec![main_id.clone()];
    board.save(&mut downstream).unwrap();
    assert_eq!(downstream.number, 4);

    let url = format!("/api/tasks/{main_id}");
    call(&app, Method::Post, &format!("{url}/plan"), json!(null));
    let planned = wait_until(&app, &url, |t| t["planning"] == false);
    assert_eq!(planned["title"], "Planned main", "{planned}");
    assert_eq!(
        planned["dependsOn"].as_array().unwrap(),
        &vec![Value::String(dep_id)],
        "{planned}"
    );
}

const PLAN_SELF_DEP_AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Plan this request"*)
    emit 'PLAN: {\"title\": \"Main\", \"body\": \"spec\", \"subtasks\": [{\"title\": \"Sub\", \"depends_on\": [0]}]}' ;;
esac
"#;

/// A subtask that lists its own index meant the main card: it depends on
/// the parent's id, never on itself.
#[test]
fn a_planned_subtask_never_depends_on_itself() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, PLAN_SELF_DEP_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = []\nfixes = []\n[agent]\ncommand = \"{}\"\n",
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
        json!({ "path": repo, "name": "demo" }),
    );
    let main = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "main card" }),
    );
    let main_id = main["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{main_id}");
    call(&app, Method::Post, &format!("{url}/plan"), json!(null));
    wait_until(&app, &url, |t| t["planning"] == false);
    let board = harn::board::Board::open(&repo);
    let sub = board
        .list()
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Sub")
        .expect("subtask created");
    assert_ne!(sub.depends_on, vec![sub.id.clone()]);
    assert_eq!(sub.depends_on, vec![main_id]);
}

#[test]
fn a_missing_check_program_fails_the_card_and_is_named_before_denials() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        "#!/bin/sh\necho x >> \"$(dirname \"$0\")/calls\"\n\
         echo '{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s1\",\"usage\":{},\
         \"permission_denials\":[{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"which cargo\"}}]}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"harn-no-such-tool --check\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "anything" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);
    let task = wait_until(&app, &url, |t| t["column"] != "running");

    assert_eq!(task["column"], "failed");
    let error = task["error"].as_str().unwrap();
    assert!(
        error.starts_with("check command not found: harn-no-such-tool."),
        "{error}"
    );
    assert_eq!(task["attempts"], 1);
    assert_eq!(
        std::fs::read_to_string(d.path().join("calls")).unwrap(),
        "x\n"
    );

    // The conversation says why, not "checks still failing".
    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null)).to_string();
    assert!(
        chat.contains("Check command not found: harn-no-such-tool."),
        "{chat}"
    );

    let denials = call(&app, Method::Get, &format!("{url}/denials"), json!(null));
    assert_eq!(denials["missing"]["name"], "harn-no-such-tool");
    assert_eq!(denials["missing"]["command"], "harn-no-such-tool --check");
    assert_eq!(denials["denials"].as_array().unwrap().len(), 1);
}

/// A repo with a bare `origin`, a fake agent that writes done.txt, and
/// `[autopilot] push = <push>`. Returns (tempdir, repo, bare, app).
fn pushing_repo(
    push: &str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::sync::Arc<App>,
) {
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
             [autopilot]\npush = \"{push}\"\n[agent]\ncommand = \"{}\"\n",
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

/// Runs one card to Review and merges it.
fn run_and_merge(app: &std::sync::Arc<App>) {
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
}

#[test]
fn auto_push_sends_the_merge_to_the_remote() {
    let (_d, repo, bare, app) = pushing_repo("auto");
    run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/push", |s| {
        s["run"]["pushing"] == false && s["run"]["at"].is_number()
    });
    assert_eq!(state["mode"], "auto");
    assert!(state["run"]["error"].is_null(), "{state}");
    assert_eq!(state["state"]["ahead"], 0);
    assert_eq!(bare_head(&bare), sh(&repo, "git rev-parse HEAD"));
    assert!(sh(&repo, "git log -1 --format=%s").starts_with("harn:"));
}

#[test]
fn merging_with_local_changes_in_files_the_card_does_not_touch() {
    let (_d, repo, bare, app) = pushing_repo("auto");
    std::fs::write(repo.join("notes.txt"), "mine\n").unwrap();
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(repo.join("harn.toml"), format!("{toml}# local\n")).unwrap();
    run_and_merge(&app);
    // The card landed, the checkout has it, and the local edits are intact.
    assert_eq!(
        std::fs::read_to_string(repo.join("done.txt")).unwrap(),
        "fixed\n"
    );
    assert!(std::fs::read_to_string(repo.join("harn.toml"))
        .unwrap()
        .ends_with("# local\n"));
    assert_eq!(
        sh(&repo, "git status --porcelain"),
        "M harn.toml\n?? notes.txt"
    );
    wait_until(&app, "/api/projects/demo/push", |s| {
        s["run"]["at"].is_number()
    });
    assert_eq!(
        sh(&bare, "git --git-dir=. rev-parse main"),
        sh(&repo, "git rev-parse HEAD")
    );
}

#[test]
fn merging_with_local_changes_in_a_file_the_card_touches() {
    let (_d, repo, bare, app) = pushing_repo("auto");
    // Untracked here, written by the card: never overwritten.
    std::fs::write(repo.join("done.txt"), "mine\n").unwrap();
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "fix it" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    wait_until(&app, &url, |t| t["column"] == "review");
    let r = call(&app, Method::Post, &format!("{url}/merge"), json!(null));
    assert_eq!(r["task"]["column"], "done", "{r}");
    assert!(r["checkout"].as_str().unwrap().contains("done.txt"), "{r}");
    assert_eq!(
        std::fs::read_to_string(repo.join("done.txt")).unwrap(),
        "mine\n"
    );
    // The branch moved anyway and went out with the push.
    assert_eq!(sh(&repo, "git show HEAD:done.txt"), "fixed");
    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null)).to_string();
    assert!(chat.contains("local changes in done.txt"), "{chat}");
    wait_until(&app, "/api/projects/demo/push", |s| {
        s["run"]["at"].is_number()
    });
    assert_eq!(
        sh(&bare, "git --git-dir=. rev-parse main"),
        sh(&repo, "git rev-parse HEAD")
    );
}

#[test]
fn manual_push_waits_for_the_button() {
    let (_d, repo, bare, app) = pushing_repo("manual");
    let before = bare_head(&bare);
    run_and_merge(&app);
    let state = call(&app, Method::Get, "/api/projects/demo/push", json!(null));
    assert_eq!(state["mode"], "manual");
    assert_eq!(state["state"]["ahead"], 1);
    assert!(state["run"]["at"].is_null());
    assert_eq!(bare_head(&bare), before);

    call(&app, Method::Post, "/api/projects/demo/push", json!(null));
    let state = wait_until(&app, "/api/projects/demo/push", |s| {
        s["run"]["at"].is_number()
    });
    assert_eq!(state["state"]["ahead"], 0, "{state}");
    assert_eq!(bare_head(&bare), sh(&repo, "git rev-parse HEAD"));
}

#[test]
fn a_refused_push_keeps_the_commits_and_says_why() {
    let (_d, repo, bare, app) = pushing_repo("auto");
    // The remote refuses every update to main.
    std::fs::write(
        bare.join("hooks/pre-receive"),
        "#!/bin/sh\necho 'main is protected' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        bare.join("hooks/pre-receive"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    run_and_merge(&app);
    let state = wait_until(&app, "/api/projects/demo/push", |s| {
        s["run"]["at"].is_number()
    });
    let error = state["run"]["error"].as_str().unwrap();
    assert!(error.contains("could not push main to origin"), "{error}");
    assert!(error.contains("main is protected"), "{error}");
    assert_eq!(state["state"]["ahead"], 1);
    assert_ne!(bare_head(&bare), sh(&repo, "git rev-parse HEAD"));
}

/// A repo whose fake agent waits for `<dir>/go` before writing `word` to
/// done.txt; the check wants "fixed". No reviewer, one attempt.
fn gated_repo(word: &str) -> (tempfile::TempDir, std::sync::Arc<App>) {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    let go = d.path().join("go");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nwhile [ ! -f '{}' ]; do sleep 0.05; done\necho {word} > done.txt\necho '{RESULT}'\n",
            go.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\nmax_attempts = 1\n\
             [review]\nenabled = false\n[agent]\ncommand = \"{}\"\n",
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

fn new_card(app: &App, title: &str, column: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": title }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    if column != "backlog" {
        call(app, Method::Patch, &url, json!({ "column": column }));
    }
    url
}

fn chat(app: &App, url: &str, text: &str) -> Value {
    call(
        app,
        Method::Post,
        &format!("{url}/chat"),
        json!({ "text": text }),
    )
}

#[test]
fn a_card_sent_back_goes_first_in_its_priority() {
    let (d, app) = gated_repo("fixed");
    std::fs::write(d.path().join("go"), "").unwrap();
    let card = new_card(&app, "the card", "ready");
    app.tick().unwrap();
    wait_until(&app, &card, |t| t["column"] == "review");
    // Two cards queue behind it while it waits in Review.
    let a = new_card(&app, "queued a", "ready");
    let b = new_card(&app, "queued b", "ready");
    let order = |url: &str| {
        call(&app, Method::Get, url, json!(null))["order"]
            .as_f64()
            .unwrap()
    };

    let t = chat(&app, &card, "rename the file")["task"].clone();
    assert_eq!(t["column"], "ready");
    assert_eq!(t["feedback"], "rename the file");
    assert!(
        order(&card) < order(&a).min(order(&b)),
        "a reviewed card goes first"
    );

    // Two slots: the next tick takes it and only one of the cards queued
    // before it.
    app.tick().unwrap();
    let col = |url: &str| call(&app, Method::Get, url, json!(null))["column"].clone();
    assert_eq!(col(&card), "running");
    assert_eq!(
        [col(&a), col(&b)].iter().filter(|c| **c == "ready").count(),
        1
    );
}

#[test]
fn review_only_runs_only_cards_sent_back_from_review() {
    let (d, app) = gated_repo("fixed");
    std::fs::write(d.path().join("go"), "").unwrap();
    let reviewed = new_card(&app, "reviewed", "ready");
    app.tick().unwrap();
    wait_until(&app, &reviewed, |t| t["column"] == "review");

    let info = call(&app, Method::Post, "/api/worker/review-only", json!(null));
    assert_eq!(info["reviewOnly"], true);
    let fresh = new_card(&app, "fresh", "ready");
    chat(&app, &reviewed, "rename the file");
    app.tick().unwrap();
    let col = |url: &str| call(&app, Method::Get, url, json!(null))["column"].clone();
    assert_eq!(col(&reviewed), "running");
    assert_eq!(col(&fresh), "ready", "a new card waits in review-only mode");
    wait_until(&app, &reviewed, |t| t["column"] == "review");
    app.tick().unwrap();
    assert_eq!(col(&fresh), "ready");

    let info = call(&app, Method::Post, "/api/worker/all", json!(null));
    assert_eq!(info["reviewOnly"], false);
    app.tick().unwrap();
    assert_eq!(col(&fresh), "running");
    wait_until(&app, &fresh, |t| t["column"] == "review");
}

#[test]
fn a_comment_while_running_sends_the_card_back_when_the_run_ends() {
    let (d, app) = gated_repo("fixed");
    let card = new_card(&app, "the card", "ready");
    let other = new_card(&app, "queued", "ready");
    call(&app, Method::Patch, &other, json!({ "column": "backlog" }));
    app.tick().unwrap();
    assert_eq!(
        call(&app, Method::Get, &card, json!(null))["column"],
        "running"
    );
    call(&app, Method::Patch, &other, json!({ "column": "ready" }));

    let r = chat(&app, &card, "also update the README");
    assert!(r["chat"]
        .to_string()
        .contains("Saved; it goes to the agent when this run reaches Review."));
    chat(&app, &card, "and keep it short");
    assert_eq!(
        call(&app, Method::Get, &card, json!(null))["pending"],
        "also update the README\n\nand keep it short"
    );

    std::fs::write(d.path().join("go"), "").unwrap();
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    // Checks passed, but the comments come first: no stop in Review.
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["feedback"], "also update the README\n\nand keep it short");
    assert!(t.get("pending").is_none_or(|p| p.is_null()));
    let order = |url: &str| {
        call(&app, Method::Get, url, json!(null))["order"]
            .as_f64()
            .unwrap()
    };
    assert!(order(&card) < order(&other));
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null)).to_string();
    assert!(chat.contains("first in line"), "{chat}");
}

#[test]
fn a_comment_while_running_is_the_retry_when_the_run_fails() {
    let (d, app) = gated_repo("broken");
    let card = new_card(&app, "the card", "ready");
    app.tick().unwrap();
    chat(&app, &card, "the check wants the word fixed");
    std::fs::write(d.path().join("go"), "").unwrap();
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["feedback"], "the check wants the word fixed");
    assert!(t["error"].is_null());
}

#[test]
fn stopping_a_running_card_ends_its_process_tree_and_keeps_the_work() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    let pidfile = d.path().join("child.pid");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho wip > wip.txt\nsleep 300 &\necho $! > '{}'\nwait\n",
            pidfile.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = []\nfixes = []\nmax_attempts = 1\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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
    let card = new_card(&app, "the card", "backlog");
    let (code, v) = app.handle(&Method::Post, &format!("{card}/stop"), "{}");
    assert_eq!(code, 409, "{v}");
    call(&app, Method::Patch, &card, json!({ "column": "ready" }));
    app.tick().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(&pidfile).is_err() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let child = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();
    let alive = |pid: &str| {
        Command::new("sh")
            .arg("-c")
            .arg(format!("kill -0 {pid} 2>/dev/null"))
            .status()
            .unwrap()
            .success()
    };
    assert!(alive(&child));
    call(&app, Method::Post, &format!("{card}/stop"), json!({}));
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "failed", "{t}");
    assert_eq!(t["error"], "stopped by you");
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null)).to_string();
    assert!(chat.contains("Stopped by you."), "{chat}");
    let branch = t["branch"].as_str().unwrap();
    sh(&repo, &format!("git rev-parse --verify {branch}"));
    let wt = t["worktree"].as_str().unwrap();
    assert!(Path::new(wt).join("wip.txt").exists());
    let deadline = Instant::now() + Duration::from_secs(3);
    while alive(&child) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(&child), "the agent's child survived the stop");
    let (code, v) = app.handle(&Method::Post, &format!("{card}/stop"), "{}");
    assert_eq!(code, 409, "{v}");
}

/// A project whose agent is a Claude-like script that logs its arguments to
/// `args.log`: a first call prints the init event with session `sess-1`, then
/// waits for `go` (after `started`) and prints a tool result before hanging;
/// a call with `--resume` writes a file and finishes.
fn steer_repo(stop_after_tool: bool) -> (tempfile::TempDir, std::sync::Arc<App>, String) {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let dir = d.path().display();
    let result = r#"{"type":"result","is_error":false,"result":"ok","session_id":"sess-1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#;
    let tool = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}"#;
    let first = if stop_after_tool {
        format!("while [ ! -f '{dir}/go' ]; do sleep 0.05; done\necho '{tool}'\n")
    } else {
        String::new()
    };
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{dir}/args.log'\n\
             case \"$*\" in *--resume*) echo fixed > done.txt; echo '{result}'; exit 0;; esac\n\
             echo '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1\"}}'\n\
             sleep 1\ntouch '{dir}/started'\n{first}sleep 300\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = []\nfixes = []\nmax_attempts = 2\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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
    let card = new_card(&app, "the card", "ready");
    (d, app, card)
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_message_to_a_running_card_reaches_the_agent_at_its_next_turn() {
    let (d, app, card) = steer_repo(true);
    app.tick().unwrap();
    wait_for_file(&d.path().join("started"));
    let r = chat(&app, &card, "also use tabs");
    assert!(
        r["chat"]
            .to_string()
            .contains("Queued; it goes to the agent at its next turn."),
        "{r}"
    );
    std::fs::write(d.path().join("go"), "").unwrap();
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    assert_eq!(t["session"], "sess-1");
    assert!(t.get("pending").is_none_or(|p| p.is_null()), "{t}");
    let args = std::fs::read_to_string(d.path().join("args.log")).unwrap();
    assert_eq!(args.matches("--resume").count(), 1, "{args}");
    assert_eq!(args.matches("-p the card").count(), 1, "{args}");
    assert!(
        args.trim().ends_with("--resume sess-1 -p also use tabs"),
        "{args}"
    );
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null));
    let delivered = chat
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == "Delivered to the agent at its next turn.")
        .unwrap_or_else(|| panic!("{chat}"));
    assert!(delivered["meta"]["deliveredAt"].as_u64().unwrap() > 0);
}

#[test]
fn pausing_a_card_keeps_its_session_and_resume_continues_it() {
    let (d, app, card) = steer_repo(false);
    let backlog = new_card(&app, "idle", "backlog");
    let (code, v) = app.handle(&Method::Post, &format!("{backlog}/pause"), "{}");
    assert_eq!(code, 409, "{v}");
    app.tick().unwrap();
    wait_for_file(&d.path().join("started"));
    call(&app, Method::Post, &format!("{card}/pause"), json!({}));
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["paused"], true);
    assert_eq!(t["session"], "sess-1");
    assert!(t["branch"].is_string() && t["worktree"].is_string());
    let (code, v) = app.handle(&Method::Post, &format!("{card}/pause"), "{}");
    assert_eq!(code, 409, "{v}");
    // The worker leaves a paused card alone.
    assert_eq!(app.tick().unwrap(), 0);
    let r = call(&app, Method::Post, &format!("{card}/resume"), json!({}));
    assert!(r.get("paused").is_none_or(|p| p == false), "{r}");
    assert_eq!(app.tick().unwrap(), 1);
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    let args = std::fs::read_to_string(d.path().join("args.log")).unwrap();
    assert_eq!(args.matches("-p ").count(), 2, "{args}");
    assert!(
        args.trim()
            .ends_with("--resume sess-1 -p Continue where you left off."),
        "{args}"
    );
}

/// A project (no agent needed: these tests call `recover` directly) with
/// `autopilot.queue` on or off, for the restart-recovery tests below.
fn recover_repo(
    autopilot_queue: bool,
) -> (tempfile::TempDir, std::path::PathBuf, std::sync::Arc<App>) {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let autopilot = if autopilot_queue {
        "[autopilot]\nqueue = true\n"
    } else {
        ""
    };
    std::fs::write(
        repo.join("harn.toml"),
        format!("checks = []\nfixes = []\n{autopilot}"),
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
    (d, repo, app)
}

/// A running card with a real worktree/branch/base, as if left by a server
/// killed mid-run.
fn running_card_with_branch(repo: &Path, wt: &git::Worktree) -> (Board, Task) {
    let board = Board::open(repo);
    let mut t = Task::new("demo", "the card", "", Column::Running, 1.0);
    t.worktree = Some(wt.path.clone());
    t.branch = Some(wt.branch.clone());
    t.base = Some(wt.base.clone());
    board.save(&mut t).unwrap();
    (board, t)
}

#[test]
fn restart_resumes_an_autopilot_card_on_its_own_branch() {
    let (_d, repo, app) = recover_repo(true);
    let base = git::head(&repo).unwrap();
    let wt = git::create_worktree(&repo, "resume-test", &base).unwrap();
    // Work the killed run already committed, before the restart.
    std::fs::write(wt.path.join("partial.txt"), "work\n").unwrap();
    sh(&wt.path, "git add -A && git commit -qm partial");
    let (board, t) = running_card_with_branch(&repo, &wt);

    app.recover().unwrap();

    let after = board.get(&t.id).unwrap().unwrap();
    assert_eq!(after.column, Column::Ready);
    assert_eq!(after.worktree, Some(wt.path.clone()));
    assert_eq!(after.branch, Some(wt.branch.clone()));
    assert_eq!(after.base, Some(wt.base.clone()));
    assert!(wt.path.exists(), "the worktree is kept on disk");
    let chat = board.chat(&t.id).unwrap();
    assert!(
        chat.iter()
            .any(|c| c.text.contains("Continuing on its branch")),
        "{chat:?}"
    );
}

#[test]
fn restart_falls_back_to_clearing_the_branch_when_the_worktree_is_gone() {
    let (_d, repo, app) = recover_repo(true);
    let base = git::head(&repo).unwrap();
    let wt = git::create_worktree(&repo, "resume-gone", &base).unwrap();
    // `.harn/worktrees` was removed between restarts.
    std::fs::remove_dir_all(&wt.path).unwrap();
    let (board, t) = running_card_with_branch(&repo, &wt);

    app.recover().unwrap();

    let after = board.get(&t.id).unwrap().unwrap();
    assert_eq!(after.column, Column::Ready);
    assert!(after.worktree.is_none());
    assert!(after.branch.is_none());
    assert!(after.base.is_none());
    let chat = board.chat(&t.id).unwrap();
    assert!(
        chat.iter()
            .any(|c| c.text.contains("Back in Ready to start over")),
        "{chat:?}"
    );
}

#[test]
fn restart_fails_a_non_autopilot_card_and_keeps_its_branch() {
    let (_d, repo, app) = recover_repo(false);
    let base = git::head(&repo).unwrap();
    let wt = git::create_worktree(&repo, "resume-manual", &base).unwrap();
    let (board, t) = running_card_with_branch(&repo, &wt);

    app.recover().unwrap();

    let after = board.get(&t.id).unwrap().unwrap();
    assert_eq!(after.column, Column::Failed);
    assert_eq!(after.worktree, Some(wt.path.clone()));
    assert_eq!(after.branch, Some(wt.branch.clone()));
    assert_eq!(after.base, Some(wt.base.clone()));
    assert_eq!(
        after.error.as_deref(),
        Some("interrupted: the server stopped while this task ran")
    );
    assert!(wt.path.exists());
}

#[test]
fn a_resumed_run_continues_on_the_kept_branch_instead_of_a_fresh_one() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed >> done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n",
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

    let base = git::head(&repo).unwrap();
    let wt = git::create_worktree(&repo, "kept", &base).unwrap();
    std::fs::write(wt.path.join("partial.txt"), "earlier work\n").unwrap();
    sh(
        &wt.path,
        "git add -A && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git commit -qm partial",
    );

    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "resume me" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    // As `recover` would leave it after a restart: back in Ready, branch kept.
    let board = Board::open(&repo);
    let mut task = board.get(&id).unwrap().unwrap();
    task.worktree = Some(wt.path.clone());
    task.branch = Some(wt.branch.clone());
    task.base = Some(wt.base.clone());
    task.column = Column::Ready;
    board.save(&mut task).unwrap();

    app.tick().unwrap();
    let done = wait_until(&app, &url, |t| {
        t["column"] != "running" && t["column"] != "ready"
    });
    assert_eq!(done["column"], "review", "{done}");
    assert_eq!(done["branch"], wt.branch);
    assert_eq!(
        done["worktree"].as_str().unwrap(),
        wt.path.to_string_lossy()
    );

    // The branch still carries the commit made before the restart.
    let log = sh(&wt.path, "git log --oneline");
    assert!(log.contains("partial"), "{log}");
}

/// A task created without a `source` defaults to local; one created with a
/// `source` keeps it verbatim, and a later PATCH cannot change it.
#[test]
fn a_task_carries_its_source_set_only_at_creation() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init --allow-empty",
    );

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );

    let local = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "a local card" }),
    );
    assert_eq!(local["source"], json!({ "kind": "local" }));

    let imported = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({
            "project": "demo",
            "title": "an imported card",
            "source": { "kind": "linear", "externalId": "LIN-42", "url": "https://linear.app/x/LIN-42" },
        }),
    );
    assert_eq!(
        imported["source"],
        json!({ "kind": "linear", "externalId": "LIN-42", "url": "https://linear.app/x/LIN-42" })
    );

    let url = format!("/api/tasks/{}", imported["id"].as_str().unwrap());
    let patched = call(
        &app,
        Method::Patch,
        &url,
        json!({ "title": "renamed", "source": { "kind": "jira" } }),
    );
    assert_eq!(patched["title"], "renamed");
    assert_eq!(
        patched["source"],
        json!({ "kind": "linear", "externalId": "LIN-42", "url": "https://linear.app/x/LIN-42" }),
        "a PATCH body's source is ignored"
    );
}

// ---- landing does not hold the global lock ----

/// A project whose checks log `start`/`end` around a 2 s sleep once `mark`
/// exists, so the agent's own runs stay fast. Returns the repo.
fn slow_project(d: &Path, app: &App, name: &str, log: &Path, mark: &Path) -> std::path::PathBuf {
    let repo = d.join(name);
    std::fs::create_dir(&repo).unwrap();
    let agent = d.join(format!("{name}-agent"));
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed > done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = ['[ ! -f {m} ] || {{ echo start >> {l}; sleep 2; echo end >> {l}; }}', \
             'grep -q fixed done.txt']\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{a}\"\n",
            m = mark.display(),
            l = log.display(),
            a = agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    call(
        app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": name }),
    );
    repo
}

/// Runs a card of `project` to Review; returns its merge url.
fn card_in_review(app: &std::sync::Arc<App>, project: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": project, "title": "fix it" }),
    );
    let url = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let t = wait_until(app, &url, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    url
}

/// Moves `main` so the card needs a real merge, with checks.
fn move_main(repo: &Path) {
    sh(repo, "git commit -q --allow-empty -m moved");
}

fn lines(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn merge_in_thread(app: &std::sync::Arc<App>, url: &str) -> std::thread::JoinHandle<(u16, Value)> {
    let (app, url) = (app.clone(), format!("{url}/merge"));
    std::thread::spawn(move || app.handle(&Method::Post, &url, "null"))
}

#[test]
fn reads_do_not_wait_for_a_landing_and_its_checks() {
    let d = tempfile::tempdir().unwrap();
    let (log, mark) = (d.path().join("log"), d.path().join("mark"));
    let app = App::new(d.path().join("home"));
    let repo = slow_project(d.path(), &app, "demo", &log, &mark);
    let url = card_in_review(&app, "demo");
    move_main(&repo);
    std::fs::write(&mark, "").unwrap();

    let h = merge_in_thread(&app, &url);
    let deadline = Instant::now() + Duration::from_secs(10);
    while lines(&log).is_empty() {
        assert!(Instant::now() < deadline, "checks never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let t0 = Instant::now();
    call(&app, Method::Get, "/api/tasks?project=demo", json!(null));
    call(&app, Method::Get, &url, json!(null));
    assert!(
        t0.elapsed() < Duration::from_millis(900),
        "{:?}",
        t0.elapsed()
    );
    assert_eq!(lines(&log), ["start"], "checks should still be running");

    let (code, v) = h.join().unwrap();
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["task"]["column"], "done");
}

#[test]
fn cards_of_one_project_land_one_at_a_time_but_projects_in_parallel() {
    let d = tempfile::tempdir().unwrap();
    let (log, mark) = (d.path().join("log"), d.path().join("mark"));
    let app = App::new(d.path().join("home"));
    let repo = slow_project(d.path(), &app, "demo", &log, &mark);
    let (log2, mark2) = (d.path().join("log2"), d.path().join("mark2"));
    let other = slow_project(d.path(), &app, "other", &log2, &mark2);
    let (a, b) = (card_in_review(&app, "demo"), card_in_review(&app, "demo"));
    let c = card_in_review(&app, "other");
    for r in [&repo, &other] {
        move_main(r);
    }
    std::fs::write(&mark, "").unwrap();
    std::fs::write(&mark2, "").unwrap();

    // Same project: never overlapping.
    let hs = [merge_in_thread(&app, &a), merge_in_thread(&app, &b)];
    // Another project meanwhile: its checks run at the same time.
    let hc = merge_in_thread(&app, &c);
    for h in hs {
        let (code, v) = h.join().unwrap();
        assert_eq!(code, 200, "{v}");
    }
    assert_eq!(hc.join().unwrap().0, 200);
    assert_eq!(lines(&log), ["start", "end", "start", "end"]);
    assert_eq!(lines(&log2), ["start", "end"]);
}

#[test]
fn a_card_commented_while_it_lands_is_not_marked_done() {
    let d = tempfile::tempdir().unwrap();
    let (log, mark) = (d.path().join("log"), d.path().join("mark"));
    let app = App::new(d.path().join("home"));
    let repo = slow_project(d.path(), &app, "demo", &log, &mark);
    let url = card_in_review(&app, "demo");
    move_main(&repo);
    std::fs::write(&mark, "").unwrap();

    let h = merge_in_thread(&app, &url);
    let deadline = Instant::now() + Duration::from_secs(10);
    while lines(&log).is_empty() {
        assert!(Instant::now() < deadline, "checks never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    chat(&app, &url, "one more thing");
    let (code, v) = h.join().unwrap();
    assert_eq!(code, 200, "{v}");

    let t = call(&app, Method::Get, &url, json!(null));
    assert_ne!(t["column"], "done", "{t}");
    assert_ne!(t["column"], "review", "{t}");
    let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null));
    assert!(chat.to_string().contains("was merged"), "{chat}");
}

/// A repo registered as project `demo`, with a fake agent that logs its
/// argv (including `--append-system-prompt`) to a log path baked into the
/// script itself, so parallel tests don't race over a shared env var.
fn group_test_repo(d: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = d.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let log = d.join("agent.log");
    let agent = d.join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\n\
             echo fixed > done.txt\necho '{RESULT}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    (repo, log)
}

/// Runs a single card to completion (out of the `running` column) and
/// returns its run log name.
fn run_one_card(app: &std::sync::Arc<App>, title: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": title }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let task = loop {
        let t = call(app, Method::Get, &url, json!(null));
        if t["column"] != "running" {
            break t;
        }
        assert!(Instant::now() < deadline, "task never finished");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(task["column"], "review", "{task}");
    task["runs"][0].as_str().unwrap().to_string()
}

#[test]
fn a_group_s_shared_context_file_reaches_the_agent_and_the_run_log() {
    let d = tempfile::tempdir().unwrap();
    let group_root = d.path().join("group");
    std::fs::create_dir(&group_root).unwrap();
    std::fs::write(group_root.join("HANDOFF.md"), "shared handoff notes").unwrap();

    let (repo, log) = group_test_repo(d.path());
    let app = App::new(d.path().join("home"));
    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    assert_eq!(p["id"], "demo");

    app.reg
        .add_group("Team", Some(&group_root), &["demo".to_string()])
        .unwrap();

    let log_name = run_one_card(&app, "make done.txt say fixed");

    let argv = std::fs::read_to_string(&log).unwrap();
    assert!(
        argv.contains("shared handoff notes"),
        "the shared file's content should reach the agent: {argv}"
    );

    let p = call(&app, Method::Get, "/api/projects", json!(null));
    let path = p[0]["path"].as_str().unwrap();
    let detail = harn::runs::detail(Path::new(path), &log_name)
        .unwrap()
        .unwrap();
    let start = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event"] == "run_start")
        .unwrap();
    assert_eq!(start["shared_context_files"], json!(["HANDOFF.md"]));
}

#[test]
fn a_project_outside_any_group_sees_no_shared_context() {
    let d = tempfile::tempdir().unwrap();
    let (repo, log) = group_test_repo(d.path());
    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    // A group exists, but this project was never assigned to it.
    let group_root = d.path().join("group");
    std::fs::create_dir(&group_root).unwrap();
    std::fs::write(group_root.join("HANDOFF.md"), "shared handoff notes").unwrap();
    app.reg.add_group("Team", Some(&group_root), &[]).unwrap();

    let log_name = run_one_card(&app, "make done.txt say fixed");

    let argv = std::fs::read_to_string(&log).unwrap();
    assert!(!argv.contains("shared handoff notes"), "{argv}");

    let p = call(&app, Method::Get, "/api/projects", json!(null));
    let path = p[0]["path"].as_str().unwrap();
    let detail = harn::runs::detail(Path::new(path), &log_name)
        .unwrap()
        .unwrap();
    let start = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event"] == "run_start")
        .unwrap();
    assert_eq!(start["shared_context_files"], json!([]));
}

const GROUP_PLAN_AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Plan this request"*)
    emit 'PLAN: {\"title\": \"Plan the feature\", \"body\": \"spec\", \"subtasks\": [{\"title\": \"Relay endpoint\", \"project\": \"relay\"}, {\"title\": \"App calls relay\", \"project\": \"app\", \"depends_on\": [0]}, {\"title\": \"Bogus project\", \"project\": \"nope\"}]}' ;;
  *)
    echo fixed > done.txt; emit ok ;;
esac
"#;

/// A card in one repo of a group is planned into per-repo subtasks: each
/// lands on its project's board, the app's waits for the relay's, and an
/// unknown project falls back to the planning card's own.
#[test]
fn planner_splits_a_group_card_into_per_repo_cards_in_dependency_order() {
    let d = tempfile::tempdir().unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, GROUP_PLAN_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let app = App::new(d.path().join("home"));
    let mut repos = Vec::new();
    for name in ["app", "relay"] {
        let repo = d.path().join(name);
        std::fs::create_dir(&repo).unwrap();
        std::fs::write(
            repo.join("harn.toml"),
            format!(
                "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
                 [agent]\ncommand = \"{}\"\n",
                agent.display()
            ),
        )
        .unwrap();
        sh(
            &repo,
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
             && git config commit.gpgsign false && git add -A && git commit -qm init",
        );
        call(
            &app,
            Method::Post,
            "/api/projects",
            json!({ "path": repo, "name": name }),
        );
        repos.push(repo);
    }
    app.reg
        .add_group("Team", None, &["app".to_string(), "relay".to_string()])
        .unwrap();

    let main = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "app", "title": "relay endpoint and app call" }),
    );
    let url = format!("/api/tasks/{}", main["id"].as_str().unwrap());
    call(&app, Method::Post, &format!("{url}/plan"), json!(null));
    wait_until(&app, &url, |t| t["planning"] == false);

    let app_cards = Board::open(&repos[0]).list().unwrap();
    let relay_cards = Board::open(&repos[1]).list().unwrap();
    let find = |cards: &[Task], title: &str| cards.iter().find(|t| t.title == title).cloned();
    let relay = find(&relay_cards, "Relay endpoint").expect("relay card on relay's board");
    let calls = find(&app_cards, "App calls relay").expect("app card on app's board");
    let bogus = find(&app_cards, "Bogus project").expect("unknown project falls back");
    assert_eq!(relay.project, "relay");
    assert_eq!(calls.project, "app");
    assert_eq!(bogus.project, "app");
    assert_eq!(calls.depends_on, vec![relay.id.clone()]);
    assert!(find(&relay_cards, "App calls relay").is_none());

    for id in [&relay.id, &calls.id] {
        call(
            &app,
            Method::Patch,
            &format!("/api/tasks/{id}"),
            json!({ "column": "ready" }),
        );
    }
    // Only the relay card can run first.
    assert_eq!(app.tick().unwrap(), 1);
    let relay_url = format!("/api/tasks/{}", relay.id);
    wait_until(&app, &relay_url, |t| t["column"] == "review");
    let calls_url = format!("/api/tasks/{}", calls.id);
    assert_eq!(
        call(&app, Method::Get, &calls_url, json!(null))["column"],
        "ready"
    );
    call(
        &app,
        Method::Post,
        &format!("{relay_url}/merge"),
        json!(null),
    );
    assert_eq!(app.tick().unwrap(), 1);
    wait_until(&app, &calls_url, |t| t["column"] == "review");
    call(
        &app,
        Method::Post,
        &format!("{calls_url}/merge"),
        json!(null),
    );
    assert!(repos[0].join("done.txt").is_file());
    assert!(repos[1].join("done.txt").is_file());
}

/// Two seeded eval runs of one suite under different harn versions: the
/// newer one's API entry names the case that went from passed to failed.
#[test]
fn evals_flag_a_regression_against_the_previous_version() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git commit -q --allow-empty -m init",
    );
    let evals = repo.join(".harn/evals");
    std::fs::create_dir_all(&evals).unwrap();
    let case = |status: &str, ver: &str| {
        format!(
            "{{\"event\":\"case\",\"name\":\"c1\",\"status\":\"{status}\",\"suite\":\"bench\",\"harn_version\":\"{ver}\",\"cost_usd\":0.1,\"duration_ms\":1000}}\n"
        )
    };
    std::fs::write(evals.join("100.jsonl"), case("passed", "0.1.0")).unwrap();
    std::fs::write(evals.join("200.jsonl"), case("failed", "0.2.0")).unwrap();

    let app = App::new(d.path().join("home"));
    let p = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    let id = p["id"].as_str().unwrap();
    let runs = call(
        &app,
        Method::Get,
        &format!("/api/projects/{id}/evals"),
        json!({}),
    );
    assert_eq!(runs[0]["id"], "200.jsonl");
    assert_eq!(runs[0]["harnVersion"], "0.2.0");
    assert_eq!(runs[0]["regressions"][0]["name"], "c1");
    assert!(runs[1]["regressions"].as_array().unwrap().is_empty());
}

#[test]
fn allow_resumes_a_blocked_card_on_its_branch_and_the_next_run_finishes() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    // The first call is refused a command and writes the wrong word; after
    // that the agent gets through.
    std::fs::write(
        &agent,
        "#!/bin/sh\nmarker=\"$(dirname \"$0\")/calls\"\n\
         if [ -f \"$marker\" ]; then echo fixed > done.txt; echo '{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s2\",\"usage\":{}}'; \
         else echo x > \"$marker\"; echo broken > done.txt; \
         echo '{\"type\":\"result\",\"is_error\":false,\"result\":\"blocked\",\"session_id\":\"s1\",\"usage\":{},\
         \"permission_denials\":[{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"git log -1\"}}]}'; fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\nmax_attempts = 1\n\
             [review]\nenabled = false\n[agent]\ncommand = \"{}\"\n",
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
    let card = new_card(&app, "the card", "ready");
    assert_eq!(app.tick().unwrap(), 1);
    let failed = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(failed["column"], "failed", "{failed}");
    let branch = failed["branch"].clone();
    assert!(branch.is_string());

    let r = call(
        &app,
        Method::Post,
        &format!("{card}/allow"),
        json!({ "rule": "Bash(git log *)" }),
    );
    assert_eq!(r["rule"], "Bash(git log *)");
    assert_eq!(r["task"]["column"], "ready");
    assert_eq!(r["task"]["branch"], branch);
    let note = "Bash(git log *) is now allowed; continue where you stopped.";
    assert_eq!(r["task"]["feedback"], note);
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null)).to_string();
    assert!(chat.contains(note), "{chat}");

    // A second Allow on a card already in Ready neither moves nor repeats it.
    let r = call(
        &app,
        Method::Post,
        &format!("{card}/allow"),
        json!({ "rule": "Bash(git show *)" }),
    );
    assert_eq!(r["task"]["feedback"], note);
    assert_eq!(r["task"]["column"], "ready");

    assert_eq!(app.tick().unwrap(), 1);
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    assert_eq!(t["branch"], branch);
}

#[test]
fn allow_on_a_running_card_saves_the_rule_and_leaves_it_running() {
    let (d, app) = gated_repo("fixed");
    let card = new_card(&app, "the card", "ready");
    app.tick().unwrap();
    let r = call(
        &app,
        Method::Post,
        &format!("{card}/allow"),
        json!({ "rule": "Bash(git log *)" }),
    );
    assert_eq!(r["task"]["column"], "running");
    assert!(r["task"]["pending"].is_null());
    assert!(r["task"]["feedback"].is_null());
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null)).to_string();
    assert!(chat.contains("applies to the next run"), "{chat}");
    let saved = std::fs::read_to_string(d.path().join("repo/.harn/allow.toml")).unwrap();
    assert!(saved.contains("Bash(git log *)"), "{saved}");
    assert_eq!(
        call(&app, Method::Get, &card, json!(null))["column"],
        "running"
    );
    std::fs::write(d.path().join("go"), "").unwrap();
    wait_until(&app, &card, |t| t["column"] != "running");
}

/// A repo with `[env]` (services + cache) and a fake `docker` that runs
/// `exec`s on the host and logs every other call (all its arguments).
fn docker_repo() -> (tempfile::TempDir, std::path::PathBuf, std::sync::Arc<App>) {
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
    let log = d.path().join("docker.log");
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(
        bin.join("docker"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = exec ]; then\n  shift\n  while [ $# -gt 0 ]; do\n    \
             case \"$1\" in\n      -w) cd \"$2\" || exit 1; shift 2 ;;\n      -e) export \"$2\"; shift 2 ;;\n      --user) shift 2 ;;\n      \
             *) break ;;\n    esac\n  done\n  shift\n  exec \"$@\"\nfi\necho \"$*\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("docker"), std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: only these docker tests read a fake docker from PATH.
    unsafe {
        std::env::set_var(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
    };
    std::fs::write(repo.join("compose.yml"), "services: {}\n").unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\n[review]\nenabled = false\n\
             [agent]\ncommand = \"{}\"\n[env]\nimage = \"img:1\"\nservices = \"compose.yml\"\n\
             cache = [\"/cache\"]\n",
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
    (d, log, app)
}

#[test]
fn landing_or_discarding_a_card_removes_its_container_and_compose_project() {
    let (d, log, app) = docker_repo();
    let _keep = &d;
    let first = new_card(&app, "first card", "ready");
    app.tick().unwrap();
    wait_until(&app, &first, |t| t["column"] == "review");
    let started = std::fs::read_to_string(&log).unwrap();
    assert!(
        started.contains("compose -p harn-repo-first-card -f"),
        "{started}"
    );
    assert!(started.contains("up -d --wait"), "{started}");
    assert!(
        started.contains("--network harn-repo-first-card_default"),
        "{started}"
    );
    assert!(
        started.contains("harn-cache-repo-cache:/cache"),
        "{started}"
    );

    // The run's own teardown is behind us: what follows is the land's.
    std::fs::write(&log, "").unwrap();
    call(&app, Method::Post, &format!("{first}/merge"), json!(null));
    let landed = std::fs::read_to_string(&log).unwrap();
    assert!(landed.contains("rm -f harn-harn-first-card"), "{landed}");
    assert!(
        landed.contains("compose -p harn-repo-first-card down -v"),
        "{landed}"
    );
    assert!(!landed.contains("volume rm"), "{landed}");

    let second = new_card(&app, "second card", "ready");
    app.tick().unwrap();
    wait_until(&app, &second, |t| t["column"] == "review");
    std::fs::write(&log, "").unwrap();
    call(
        &app,
        Method::Post,
        &format!("{second}/discard"),
        json!(null),
    );
    let discarded = std::fs::read_to_string(&log).unwrap();
    assert!(
        discarded.contains("rm -f harn-harn-second-card"),
        "{discarded}"
    );
    assert!(
        discarded.contains("compose -p harn-repo-second-card down -v"),
        "{discarded}"
    );
    assert!(!discarded.contains("volume rm"), "{discarded}");
}

#[test]
fn taking_over_a_stopped_card_and_handing_it_back_continues_from_the_hand_edit() {
    let (d, app, card) = steer_repo(false);
    let editor = d.path().join("fake-editor");
    std::fs::write(
        &editor,
        format!("#!/bin/sh\necho \"$1\" > '{}/opened'\n", d.path().display()),
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    let toml = d.path().join("repo/harn.toml");
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.insert_str(0, &format!("editor = \"{}\"\n", editor.display()));
    std::fs::write(&toml, text).unwrap();

    app.tick().unwrap();
    wait_for_file(&d.path().join("started"));
    let open = |a: harn::serve::Auth| {
        app.handle_authed(
            &Method::Post,
            &format!("{card}/open"),
            r#"{"target":"editor"}"#,
            a,
        )
        .0
    };
    // Running: refused until the card is stopped.
    assert_eq!(open(harn::serve::Auth::default()), 409);
    let (code, v) = app.handle(&Method::Post, &format!("{card}/handback"), "{}");
    assert_eq!(code, 409, "{v}");
    call(&app, Method::Post, &format!("{card}/stop"), json!({}));
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "failed", "{t}");
    let worktree = std::path::PathBuf::from(t["worktree"].as_str().unwrap());

    // Not from this machine: refused even with no login in the way.
    let remote = harn::serve::Auth {
        peer: Some("10.0.0.5".parse().unwrap()),
        ..Default::default()
    };
    assert_eq!(open(remote), 403);
    assert_eq!(open(harn::serve::Auth::default()), 200);
    wait_for_file(&d.path().join("opened"));
    let opened = std::fs::read_to_string(d.path().join("opened")).unwrap();
    assert_eq!(opened.trim(), worktree.display().to_string());

    let info = call(&app, Method::Get, "/api/server", json!(null));
    assert_eq!(info["local"], true, "{info}");

    // The next run finishes at once and records its prompt.
    let result = r#"{"type":"result","is_error":false,"result":"ok","session_id":"sess-2","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#;
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}/args.log'\necho '{result}'\n",
            d.path().display()
        ),
    )
    .unwrap();
    std::fs::write(worktree.join("by-hand.txt"), "mine\n").unwrap();
    let t = call(&app, Method::Post, &format!("{card}/handback"), json!({}));
    assert_eq!(t["column"], "ready", "{t}");
    let last = sh(&worktree, "git log -1 --format=%s");
    assert_eq!(last, "harn: changes by hand");
    assert_eq!(sh(&worktree, "git status --porcelain"), "");
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null));
    assert!(chat.to_string().contains("changes by hand"), "{chat}");

    assert_eq!(app.tick().unwrap(), 1);
    let t = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(t["column"], "review", "{t}");
    let args = std::fs::read_to_string(d.path().join("args.log")).unwrap();
    assert!(
        args.lines()
            .last()
            .unwrap()
            .contains("changed files by hand"),
        "{args}"
    );
    // Handing back a card in Review with nothing to commit adds no commit.
    let before = sh(&worktree, "git rev-parse HEAD");
    call(&app, Method::Post, &format!("{card}/handback"), json!({}));
    assert_eq!(sh(&worktree, "git rev-parse HEAD"), before);
}

/// One fake `claude` for every role: the implementer fails its first attempt
/// and fixes it on any feedback, the reviewer asks for changes on every
/// first review of a card, and the distilling step answers with a LESSONS line.
const LESSONS_AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"Distill at most"*)
    echo called >> "$HARN_TEST_DIR/distilled"
    emit 'LESSONS: {\"lessons\": [{\"kind\": \"convention\", \"text\": \"Never leave scratch files in the tree.\"}]}' ;;
  *"You are the reviewer"*)
    n=$(cat "$HARN_TEST_DIR/reviews" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$HARN_TEST_DIR/reviews"
    if [ $((n % 2)) = 1 ]; then emit 'VERDICT: {\"verdict\": \"changes\", \"comments\": [\"remove the scratch file\"]}'
    else emit 'VERDICT: {\"verdict\": \"approve\"}'; fi ;;
  *)
    echo y >> n.txt
    if echo "$*" | grep -Eq "The checks failed|asked for changes"; then rm -f bad.txt; else echo x > bad.txt; fi
    emit ok ;;
esac
"#;

#[test]
fn a_landed_card_leaves_its_lessons_in_memory_once() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, LESSONS_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"test ! -e bad.txt\"]\nfixes = []\nmax_attempts = 3\n\
             [agent]\ncommand = \"{}\"\n\
             [review]\nenabled = true\nmax_rounds = 3\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    // SAFETY: TEST_DIR_LOCK keeps the tests that use HARN_TEST_DIR apart.
    let _env = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { std::env::set_var("HARN_TEST_DIR", d.path()) };
    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "demo" }),
    );

    let mut numbers = Vec::new();
    for title in ["first thing", "second thing"] {
        let url = new_card(&app, title, "ready");
        app.tick().unwrap();
        let t = wait_until(&app, &url, |t| {
            t["column"] != "running" && t["column"] != "ready"
        });
        assert_eq!(t["column"], "review", "{t}");
        numbers.push(t["number"].as_u64().unwrap());
        call(&app, Method::Post, &format!("{url}/merge"), json!(null));
        // The step runs after the merge, in the background.
        let deadline = Instant::now() + Duration::from_secs(30);
        let seen = numbers.len();
        while std::fs::read_to_string(d.path().join("distilled"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < seen
            || (seen == 2 && harn::memory::load(&repo).iter().all(|e| e.hits == 0))
        {
            assert!(Instant::now() < deadline, "no lessons after card {seen}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    let entries = harn::memory::load(&repo);
    assert_eq!(entries.len(), 1, "the same lesson is not added twice");
    assert_eq!(entries[0].text, "Never leave scratch files in the tree.");
    assert_eq!(
        entries[0].card.as_deref(),
        Some(numbers[0].to_string().as_str())
    );
    assert_eq!(entries[0].hits, 1);
    let file = std::fs::read_to_string(repo.join(".harn/memory.md")).unwrap();
    assert!(
        file.contains("[convention] Never leave scratch files"),
        "{file}"
    );
}

#[test]
fn a_card_that_reads_the_web_is_never_landed_by_autopilot() {
    // The sandbox is what isolates the research card here; without it the
    // card would (rightly) fail before the agent starts.
    if harn::agent::sandbox_unavailable().is_some() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"You are the reviewer"*) emit 'VERDICT: {\"verdict\": \"approve\"}' ;;
  *) echo fixed > "f-$$.txt"; emit ok ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"ls f-*.txt\"]\nfixes = []\n\
             [agent]\ncommand = \"{}\"\nsandbox = true\n\
             [agents.researcher]\ndescription = \"reads the web\"\n\
             allowed_tools = [\"WebSearch\", \"Bash(ls *)\"]\n\
             [review]\nenabled = true\nmax_rounds = 1\n\
             [autopilot]\nland = \"merge\"\n",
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
        json!({ "path": repo, "name": "web" }),
    );
    let head = sh(&repo, "git rev-parse main");

    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "web", "title": "research it", "agent": "researcher" }),
    );
    let id = t["id"].as_str().unwrap().to_string();
    let url = format!("/api/tasks/{id}");
    call(&app, Method::Patch, &url, json!({ "column": "ready" }));
    app.tick().unwrap();
    let card = wait_until(&app, &url, |t| {
        t["column"] != "running" && t["column"] != "ready"
    });
    assert_eq!(card["column"], "review", "{card}");
    assert_eq!(card["review"]["verdict"], "approve");
    // The status is posted right after the card moves; give it a moment.
    let chat = loop {
        let chat = call(&app, Method::Get, &format!("{url}/chat"), json!(null)).to_string();
        if chat.contains("read web content: a person merges this") {
            break chat;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(chat.contains("a person merges this"));
    let all = call(&app, Method::Get, "/api/tasks?project=web", json!(null));
    assert_eq!(all[0]["readsWeb"], true, "{all}");
    assert_eq!(sh(&repo, "git rev-parse main"), head);

    // A person can still merge it.
    call(&app, Method::Post, &format!("{url}/merge"), json!(null));
    assert_eq!(call(&app, Method::Get, &url, json!(null))["column"], "done");
    assert_ne!(sh(&repo, "git rev-parse main"), head);

    // A normal card with the same config still merges by itself.
    let n = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "web", "title": "plain work" }),
    );
    let nurl = format!("/api/tasks/{}", n["id"].as_str().unwrap());
    call(&app, Method::Patch, &nurl, json!({ "column": "ready" }));
    app.tick().unwrap();
    let done = wait_until(&app, &nurl, |t| t["column"] == "done");
    assert_eq!(done["column"], "done");
}
