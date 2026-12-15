//! The project chat against a fake agent: a session answers, creates a card
//! through its actions, and the next message resumes the same CLI session.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn sh(dir: &Path, cmd: &str) {
    let ok = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "{cmd}");
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn settle(app: &App, url: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = call(app, Method::Get, url, json!(null));
        if v["session"]["busy"] == false {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Records its arguments; a fresh session creates a card, a resumed one
/// queues the card whose id is in `$HARN_TEST_DIR/card`.
const AGENT: &str = r#"#!/bin/sh
echo "$*" > "$HARN_TEST_DIR/args"
emit() { printf '{"type":"result","is_error":false,"result":"%s","session_id":"s9","num_turns":1,"total_cost_usd":0.02,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1"; }
case "$*" in
  *"--resume s9"*)
    id=$(cat "$HARN_TEST_DIR/card")
    emit "Queued it.\n\nACTIONS: [{\\\"do\\\": \\\"move\\\", \\\"id\\\": \\\"$id\\\", \\\"column\\\": \\\"ready\\\"}, {\\\"do\\\": \\\"move\\\", \\\"id\\\": \\\"nope\\\", \\\"column\\\": \\\"ready\\\"}]" ;;
  *)
    emit 'One card for that.\n\nACTIONS: [{\"do\": \"create\", \"title\": \"Write the changelog\", \"body\": \"In NOTES.md\"}]' ;;
esac
"#;

#[test]
fn a_session_answers_acts_on_the_board_and_resumes() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("[agent]\ncommand = \"{}\"\n", agent.display()),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    // SAFETY: the only test in this binary.
    unsafe { std::env::set_var("HARN_TEST_DIR", d.path()) };

    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "Fix the login form" }),
    );

    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "We need a changelog" }),
    );
    assert_eq!(s["title"], "We need a changelog");
    let url = format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap());
    let v = settle(&app, &url);

    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    assert!(args.contains("--permission-mode default"), "{args}");
    assert!(args.contains("--allowedTools Read Grep Glob"), "{args}");
    assert!(
        args.contains("[") && args.contains("] #1 P2 Fix the login form"),
        "the board is in the prompt: {args}"
    );
    assert!(!args.contains("--resume"));

    let e = v["entries"].as_array().unwrap();
    let kinds: Vec<String> = e
        .iter()
        .map(|x| {
            format!(
                "{}:{}",
                x["author"].as_str().unwrap(),
                x["kind"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(kinds, ["you:message", "harn:message", "harn:status"]);
    assert_eq!(e[1]["text"], "One card for that.");
    assert_eq!(e[2]["text"], "Created \"Write the changelog\" in Backlog.");
    let card = e[2]["meta"]["cards"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(v["session"]["claudeSession"], "s9");

    let t = call(
        &app,
        Method::Get,
        &format!("/api/tasks/{card}"),
        json!(null),
    );
    assert_eq!(t["column"], "backlog");
    assert_eq!(t["body"], "In NOTES.md");

    std::fs::write(d.path().join("card"), &card).unwrap();
    call(&app, Method::Post, &url, json!({ "text": "Start it" }));
    let v = settle(&app, &url);
    assert!(std::fs::read_to_string(d.path().join("args"))
        .unwrap()
        .contains("--resume s9"));
    let e = v["entries"].as_array().unwrap();
    assert_eq!(e.len(), 6);
    assert_eq!(
        e[5]["text"],
        "Moved \"Write the changelog\" to Ready.\nCould not do it: no card \"nope\" in this project or this answer"
    );
    let t = call(
        &app,
        Method::Get,
        &format!("/api/tasks/{card}"),
        json!(null),
    );
    assert_eq!(t["column"], "ready");
    assert!((v["session"]["costUsd"].as_f64().unwrap() - 0.04).abs() < 1e-9);

    let list = call(
        &app,
        Method::Get,
        "/api/projects/demo/sessions",
        json!(null),
    );
    assert_eq!(list.as_array().unwrap().len(), 1);
    call(&app, Method::Delete, &url, json!(null));
    let list = call(
        &app,
        Method::Get,
        "/api/projects/demo/sessions",
        json!(null),
    );
    assert!(list.as_array().unwrap().is_empty());
}

fn reply_line(text: &str) -> String {
    json!({
        "type": "result", "is_error": false, "result": text, "session_id": "s1",
        "num_turns": 1, "total_cost_usd": 0.0,
        "usage": { "input_tokens": 1, "output_tokens": 1 }
    })
    .to_string()
}

#[test]
fn product_requests_become_an_epic_and_scoped_ones_one_card() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let scoped = serde_json::to_string(&json!([
        { "do": "create", "title": "Fix the typo", "body": "In README" }
    ]))
    .unwrap();
    let product = serde_json::to_string(&json!([
        { "do": "create", "title": "Course site", "kind": "epic", "body": "Landing page" },
        { "do": "create", "title": "Design the page", "parent": "Course site" },
        { "do": "create", "title": "Build the page", "parent": "course site",
          "dependsOn": ["Design the page"] },
        { "do": "create", "title": "Broken", "parent": "No such card" }
    ]))
    .unwrap();
    std::fs::write(
        d.path().join("scoped.json"),
        reply_line(&format!("One card.\nACTIONS: {scoped}")),
    )
    .unwrap();
    std::fs::write(
        d.path().join("product.json"),
        reply_line(&format!("An epic.\nACTIONS: {product}")),
    )
    .unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *PRODUCT*) cat {dir}/product.json ;;\n  *) cat {dir}/scoped.json ;;\nesac\n",
            dir = d.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("[agent]\ncommand = \"{}\"\n", agent.display()),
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
    let cards = |app: &App| {
        call(app, Method::Get, "/api/tasks?project=demo", json!(null))
            .as_array()
            .unwrap()
            .clone()
    };

    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "SCOPED fix a typo" }),
    );
    settle(
        &app,
        &format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap()),
    );
    let all = cards(&app);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["title"], "Fix the typo");

    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "PRODUCT make a landing page for my course" }),
    );
    let v = settle(
        &app,
        &format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap()),
    );
    let status = v["entries"].as_array().unwrap().last().unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(status.contains("Could not do it"), "{status}");
    let all = cards(&app);
    assert_eq!(all.len(), 4, "{all:?}");
    let by = |title: &str| all.iter().find(|t| t["title"] == title).unwrap().clone();
    let (epic, design, build) = (
        by("Course site"),
        by("Design the page"),
        by("Build the page"),
    );
    assert_eq!(epic["kind"], "epic");
    assert_eq!(epic["column"], "backlog");
    assert_eq!(design["parent"], epic["id"]);
    assert_eq!(build["parent"], epic["id"]);
    assert_eq!(build["dependsOn"], json!([design["id"]]));
    assert!(
        all.iter().all(|t| t["column"] != "ready"),
        "no lone Ready card: {all:?}"
    );
}

#[test]
fn without_checks_a_product_request_starts_with_a_setup_card() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let actions = serde_json::to_string(&json!([
        { "do": "create", "title": "Set up checks", "body": "Write checks in harn.toml" },
        { "do": "create", "title": "Build the page", "dependsOn": ["Set up checks"] },
        { "do": "create", "title": "Add a form", "dependsOn": ["Set up checks"] }
    ]))
    .unwrap();
    std::fs::write(
        d.path().join("reply.json"),
        reply_line(&format!("Setup first.\nACTIONS: {actions}")),
    )
    .unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho \"$*\" > {dir}/args\ncat {dir}/reply.json\n",
            dir = d.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("checks = []\n[agent]\ncommand = \"{}\"\n", agent.display()),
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
    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "make a landing page" }),
    );
    settle(
        &app,
        &format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap()),
    );
    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    assert!(args.contains("checks setup card"), "{args}");
    let all = call(&app, Method::Get, "/api/tasks?project=demo", json!(null))
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(all.len(), 3, "{all:?}");
    let by = |title: &str| all.iter().find(|t| t["title"] == title).unwrap().clone();
    let setup = by("Set up checks");
    assert_eq!(setup["dependsOn"], json!([]));
    for t in ["Build the page", "Add a form"] {
        assert_eq!(by(t)["dependsOn"], json!([setup["id"]]));
    }
}

#[test]
fn an_ask_round_stores_questions_and_the_answers_lead_to_cards() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let ask = serde_json::to_string(&json!([
        { "do": "ask", "questions": [
            { "id": "hosting", "text": "Which hosting?", "why": "Sets the build",
              "options": ["Vercel", "Netlify"], "suggested": "Vercel", "free_text": true },
            { "id": "", "text": "dropped" }
        ] }
    ]))
    .unwrap();
    let create = serde_json::to_string(&json!([
        { "do": "create", "title": "Deploy to Vercel", "body": "Set it up" }
    ]))
    .unwrap();
    std::fs::write(
        d.path().join("ask.json"),
        reply_line(&format!("Two things.\nACTIONS: {ask}")),
    )
    .unwrap();
    std::fs::write(
        d.path().join("create.json"),
        reply_line(&format!("Done.\nACTIONS: {create}")),
    )
    .unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *\"--resume\"*) cat {dir}/create.json ;;\n  *) cat {dir}/ask.json ;;\nesac\n",
            dir = d.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("[agent]\ncommand = \"{}\"\n", agent.display()),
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
    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "Build me a site" }),
    );
    let url = format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap());
    let v = settle(&app, &url);
    let e = v["entries"].as_array().unwrap();
    assert_eq!(e.len(), 3, "{e:?}");
    assert_eq!(e[2]["author"], "harn");
    assert_eq!(e[2]["kind"], "questions");
    assert_eq!(e[2]["text"], "1. Which hosting?");
    let qs = e[2]["meta"]["questions"].as_array().unwrap();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0]["id"], "hosting");
    assert_eq!(qs[0]["suggested"], "Vercel");
    assert_eq!(qs[0]["options"], json!(["Vercel", "Netlify"]));
    assert_eq!(qs[0]["free_text"], true);

    call(
        &app,
        Method::Post,
        &url,
        json!({ "text": "Q: Which hosting?\nA: Vercel" }),
    );
    settle(&app, &url);
    let cards = call(&app, Method::Get, "/api/tasks?project=demo", json!(null));
    let cards = cards.as_array().unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["title"], "Deploy to Vercel");
}

#[test]
fn a_brief_action_creates_one_ready_card_and_updates_it_while_open() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let reply = |content: &str| {
        let actions =
            serde_json::to_string(&json!([{ "do": "brief", "content": content }])).unwrap();
        reply_line(&format!("Saved.\nACTIONS: {actions}"))
    };
    std::fs::write(
        d.path().join("first.json"),
        reply("# Brief\n\nAudience: teachers"),
    )
    .unwrap();
    std::fs::write(
        d.path().join("second.json"),
        reply("# Brief\n\nAudience: students"),
    )
    .unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *\"--resume\"*) cat {dir}/second.json ;;\n  *) cat {dir}/first.json ;;\nesac\n",
            dir = d.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "brief = \"notes/scope.md\"\n[agent]\ncommand = \"{}\"\n",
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
    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "Confirmed, save it" }),
    );
    let url = format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap());
    settle(&app, &url);
    let cards = |app: &App| {
        call(app, Method::Get, "/api/tasks?project=demo", json!(null))
            .as_array()
            .unwrap()
            .clone()
    };
    let all = cards(&app);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["title"], "Update the project brief");
    assert_eq!(all[0]["priority"], 1);
    let body = all[0]["body"].as_str().unwrap();
    assert!(body.contains("notes/scope.md"), "{body}");
    assert!(body.contains("Audience: teachers"), "{body}");

    call(
        &app,
        Method::Post,
        &url,
        json!({ "text": "Change the audience" }),
    );
    settle(&app, &url);
    let all = cards(&app);
    assert_eq!(all.len(), 1, "{all:?}");
    let body = all[0]["body"].as_str().unwrap();
    assert!(body.contains("Audience: students"), "{body}");
    assert!(!body.contains("teachers"), "{body}");
}

#[test]
fn the_ask_mode_reaches_the_prompt_per_message_and_resets() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let args = d.path().join("args-ask");
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\necho \"$*\" > {}\nprintf '%s\\n' '{}'\n",
            args.display(),
            reply_line("ok")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "[agent]\ncommand = \"{}\"\n\n[chat]\nask = \"never\"\n",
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
    let never = "Do not ask questions: choose sensible defaults";
    let always = "Ask first: before you create or plan any card";

    let s = call(
        &app,
        Method::Post,
        "/api/projects/demo/sessions",
        json!({ "text": "hello" }),
    );
    let url = format!("/api/projects/demo/sessions/{}", s["id"].as_str().unwrap());
    settle(&app, &url);
    let seen = std::fs::read_to_string(&args).unwrap();
    assert!(seen.contains(never) && !seen.contains(always), "{seen}");

    call(
        &app,
        Method::Post,
        &url,
        json!({ "text": "again", "ask": "always" }),
    );
    settle(&app, &url);
    let seen = std::fs::read_to_string(&args).unwrap();
    assert!(seen.contains(always) && !seen.contains(never), "{seen}");

    call(&app, Method::Post, &url, json!({ "text": "and again" }));
    settle(&app, &url);
    let seen = std::fs::read_to_string(&args).unwrap();
    assert!(seen.contains(never) && !seen.contains(always), "{seen}");

    let (code, _) = app.handle(
        &Method::Post,
        &url,
        &json!({ "text": "x", "ask": "maybe" }).to_string(),
    );
    assert_eq!(code, 400);
}
