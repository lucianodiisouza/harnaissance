//! A Slack message that mentions the bot becomes exactly one Backlog card,
//! and the thread hears about the card's column changes once each, against a
//! fake Slack server.
#![cfg(unix)]

use std::process::Command;
use std::sync::{Arc, Mutex};

use harn::board::{Board, Column};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::{Method, Response, Server};

const TOKEN: &str = "xoxb-very-secret";

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{url}: {v}");
    v
}

/// A fake Slack: serves `auth.test` and `conversations.history`, and records
/// every `chat.postMessage` body. Returns the base URL and the posts.
fn fake_slack(fail_posts: Arc<Mutex<bool>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let posts = Arc::new(Mutex::new(Vec::new()));
    let seen = posts.clone();
    std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let auth = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let ctype = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Content-Type"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let mut body = String::new();
            std::io::Read::read_to_string(req.as_reader(), &mut body).unwrap();
            let want_form = req.url() != "/chat.postMessage";
            let reply = if want_form != ctype.starts_with("application/x-www-form-urlencoded") {
                json!({"ok": false, "error": "invalid_arguments"})
            } else if req.url() == "/conversations.history" && body != "channel=C123&limit=100" {
                json!({"ok": false, "error": "channel_not_found"})
            } else if auth != format!("Bearer {TOKEN}") {
                json!({"ok": false, "error": "invalid_auth"})
            } else {
                match req.url() {
                    "/auth.test" => json!({"ok": true, "user_id": "UBOT"}),
                    "/conversations.history" => json!({"ok": true, "messages": [
                        {"ts": "100.1", "text": "<@UBOT> add a thing\nplease"},
                        {"ts": "100.2", "text": "chatter without a mention"},
                        {"ts": "100.3", "text": "<@UBOT> a reply", "thread_ts": "100.1"},
                        {"ts": "100.1", "text": "<@UBOT> add a thing\nplease"},
                    ]}),
                    "/chat.postMessage" => {
                        if *fail_posts.lock().unwrap() {
                            json!({"ok": false, "error": "channel_not_found"})
                        } else {
                            seen.lock()
                                .unwrap()
                                .push(serde_json::from_str(&body).unwrap());
                            json!({"ok": true})
                        }
                    }
                    other => json!({"ok": false, "error": format!("unknown {other}")}),
                }
            };
            let _ = req.respond(Response::from_string(reply.to_string()));
        }
    });
    (base, posts)
}

#[test]
fn a_mention_becomes_one_card_and_its_thread_hears_each_change_once() {
    let fail = Arc::new(Mutex::new(false));
    let (base, posts) = fake_slack(fail.clone());
    // SAFETY: this is the only test of this binary.
    unsafe {
        std::env::set_var("HARN_SLACK_API_BASE", &base);
    }

    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "checks = []\nfixes = []\n[triggers.slack]\nchannel = \"C123\"\npoll_seconds = 1\n",
    )
    .unwrap();
    let out = Command::new("sh")
        .arg("-c")
        .arg(
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
             && git config commit.gpgsign false && git add -A && git commit -qm init",
        )
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({"path": repo, "name": "p"}),
    );

    // Off until a token is stored.
    app.tick().unwrap();
    assert!(call(&app, Method::Get, "/api/tasks?project=p", json!(null))
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        call(&app, Method::Get, "/api/triggers/slack-token", json!(null)),
        json!({"present": false})
    );

    let put = call(
        &app,
        Method::Put,
        "/api/triggers/slack-token",
        json!({"token": TOKEN}),
    );
    assert_eq!(put, json!({"present": true}));
    assert!(!put.to_string().contains(TOKEN));

    app.tick().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    app.tick().unwrap();

    let all = call(&app, Method::Get, "/api/tasks?project=p", json!(null));
    let cards = all.as_array().unwrap();
    assert_eq!(cards.len(), 1, "{all}");
    let c = &cards[0];
    assert_eq!(c["column"], "backlog");
    assert_eq!(c["title"], "add a thing");
    assert_eq!(c["source"]["kind"], "slack");
    assert_eq!(c["source"]["externalId"], "C123:100.1");
    assert!(posts.lock().unwrap().is_empty());

    // Column changes reach the thread once each; a failing Slack does not
    // touch the card and is retried.
    let root = repo.clone();
    let board = Board::open(&root);
    let move_to = |column: Column| {
        let mut t = board.list().unwrap().remove(0);
        t.column = column;
        if column == Column::Done {
            t.landed_sha = Some("0123456789abcdef".into());
        }
        board.save(&mut t).unwrap();
    };
    move_to(Column::Running);
    *fail.lock().unwrap() = true;
    app.tick().unwrap();
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(board.list().unwrap()[0].column, Column::Running);
    *fail.lock().unwrap() = false;
    app.tick().unwrap();
    app.tick().unwrap();
    assert_eq!(posts.lock().unwrap().len(), 1);

    move_to(Column::Review);
    app.tick().unwrap();
    move_to(Column::Done);
    app.tick().unwrap();
    app.tick().unwrap();

    let sent = posts.lock().unwrap().clone();
    assert_eq!(sent.len(), 3, "{sent:?}");
    for s in &sent {
        assert_eq!(s["channel"], "C123");
        assert_eq!(s["thread_ts"], "100.1");
    }
    assert!(sent[0]["text"].as_str().unwrap().contains("running"));
    assert!(sent[1]["text"].as_str().unwrap().contains("review"));
    assert!(sent[2]["text"].as_str().unwrap().contains("0123456789"));
    assert!(!sent.iter().any(|s| s.to_string().contains(TOKEN)));

    // Still one card after all those polls.
    assert_eq!(board.list().unwrap().len(), 1);
}
