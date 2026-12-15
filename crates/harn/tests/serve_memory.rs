//! The memory API: list, edit, pin, delete and promote to AGENTS.md.

use harn::memory::{self, Entry, Kind};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, Value) {
    app.handle(&method, url, &body.to_string())
}

#[test]
fn list_edit_pin_delete_and_promote() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let ok = std::process::Command::new("sh")
        .arg("-c")
        .arg(
            "git init -q -b main && git config user.email t@e.com && git config user.name t \
             && git config commit.gpgsign false && git commit -q --allow-empty -m init",
        )
        .current_dir(&repo)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let app = App::new(dir.path().join("home"));
    let (c, _) = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );
    assert_eq!(c, 200);
    let root = repo.canonicalize().unwrap();
    memory::add(
        &repo,
        vec![
            Entry::new(Kind::Convention, "keep functions short", Some("3")),
            Entry::new(Kind::Command, "run make lint", None),
        ],
    )
    .unwrap();

    let url = "/api/projects/p/memory";
    let (c, v) = call(&app, Method::Get, url, json!(null));
    assert_eq!(c, 200);
    let list = v["entries"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let first = list.iter().find(|e| e["kind"] == "convention").unwrap();
    assert_eq!(first["text"], "keep functions short");
    assert_eq!(first["card"], "3");
    assert_eq!(first["pinned"], false);
    assert!(first["created"].as_u64().unwrap() > 0);
    let a = first["id"].as_str().unwrap().to_string();
    let b = list.iter().find(|e| e["kind"] == "command").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Edit and pin.
    let one = format!("{url}/{a}");
    let (c, v) = call(
        &app,
        Method::Patch,
        &one,
        json!({ "text": "keep functions small", "pinned": true }),
    );
    assert_eq!(c, 200);
    let e = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == a.as_str())
        .unwrap();
    assert_eq!(
        (e["text"].as_str(), e["pinned"].as_bool()),
        (Some("keep functions small"), Some(true))
    );

    // Errors: empty text is 400, an unknown entry is 404.
    assert_eq!(
        call(&app, Method::Patch, &one, json!({ "text": "  " })).0,
        400
    );
    let nope = format!("{url}/ffffffff");
    assert_eq!(
        call(&app, Method::Patch, &nope, json!({ "pinned": true })).0,
        404
    );
    assert_eq!(call(&app, Method::Delete, &nope, json!(null)).0, 404);
    assert_eq!(
        call(&app, Method::Post, &format!("{nope}/promote"), json!(null)).0,
        404
    );

    // Promote creates AGENTS.md and removes the entry.
    let (c, v) = call(&app, Method::Post, &format!("{one}/promote"), json!(null));
    assert_eq!(c, 200);
    assert!(v["path"].as_str().unwrap().ends_with("AGENTS.md"));
    let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert_eq!(agents, "## Learned\n\n- keep functions small\n");
    assert_eq!(memory::load(&repo).len(), 1);

    // Delete the other one.
    let (c, v) = call(&app, Method::Delete, &format!("{url}/{b}"), json!(null));
    assert_eq!(c, 200);
    assert!(v["entries"].as_array().unwrap().is_empty());
    assert_eq!(
        call(&app, Method::Delete, &format!("{url}/{b}"), json!(null)).0,
        404
    );
    assert_eq!(
        call(&app, Method::Get, "/api/projects/nope/memory", json!(null)).0,
        404
    );
}
