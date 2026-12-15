//! Starting a project from an empty folder, through the API.

use std::process::Command;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// PATH is process-wide: the fake `gh` goes first on it once, for the whole
/// test binary, and fails like a logged-out `gh`.
fn fake_gh() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let bin = tempfile::tempdir().unwrap().keep().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, "#!/bin/sh\necho 'gh: not logged in' >&2\nexit 1\n").unwrap();
        Command::new("chmod").arg("+x").arg(&gh).status().unwrap();
        let old = std::env::var("PATH").unwrap_or_default();
        // SAFETY: runs once, before any test in this binary spawns `gh`.
        unsafe { std::env::set_var("PATH", format!("{}:{old}", bin.display())) };
    });
}

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, Value) {
    app.handle(&method, url, &body.to_string())
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}");
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn starting_a_project_commits_registers_and_queues_the_setup_card() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("code");
    let app = App::new(dir.path().join("home"));

    let (code, p) = call(
        &app,
        Method::Post,
        "/api/projects/start",
        json!({ "parent": parent, "name": "My Shop!", "description": "A shop API in Rust" }),
    );
    assert_eq!(code, 200, "{p}");
    let root = parent.join("my-shop");
    assert_eq!(p["name"], "My Shop!");
    assert_eq!(p["wroteToml"], true);
    assert!(p["githubError"].is_null());
    assert_eq!(git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git(&root, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme.contains("# My Shop!") && readme.contains("A shop API in Rust"));
    assert!(root.join("AGENTS.md").exists());
    assert!(root.join("harn.toml").exists());

    assert_eq!(p["task"]["title"], "Set up the project");
    assert_eq!(p["task"]["column"], "backlog");
    assert!(p["task"]["body"]
        .as_str()
        .unwrap()
        .contains("## Acceptance criteria"));

    let (_, list) = call(&app, Method::Get, "/api/projects", json!({}));
    assert_eq!(list.as_array().unwrap().len(), 1);

    let id = p["id"].as_str().unwrap();
    let (code, t) = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": id, "title": "Add a health endpoint" }),
    );
    assert_eq!(code, 200, "{t}");

    // The same folder again is refused: it is a registered project.
    let (code, e) = call(
        &app,
        Method::Post,
        "/api/projects/start",
        json!({ "parent": parent, "name": "my shop" }),
    );
    assert_eq!(code, 400, "{e}");
    // A folder inside it is inside another repository.
    let (code, e) = call(
        &app,
        Method::Post,
        "/api/projects/start",
        json!({ "parent": root, "name": "sub" }),
    );
    assert_eq!(code, 400, "{e}");
    assert!(e["error"].as_str().unwrap().contains("git repository"));
    assert!(!root.join("sub").exists());
}

#[test]
fn a_non_empty_folder_keeps_its_files_and_no_card_without_a_description() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("code");
    std::fs::create_dir_all(parent.join("old")).unwrap();
    std::fs::write(parent.join("old/README.md"), "mine\n").unwrap();
    std::fs::write(parent.join("old/notes.txt"), "notes\n").unwrap();
    let app = App::new(dir.path().join("home"));

    let (code, p) = call(
        &app,
        Method::Post,
        "/api/projects/start",
        json!({ "parent": parent, "name": "old" }),
    );
    assert_eq!(code, 200, "{p}");
    assert!(p["task"].is_null());
    let root = parent.join("old");
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "notes\n"
    );
    assert!(!root.join("AGENTS.md").exists());
}

#[test]
fn a_failing_gh_still_leaves_the_local_project() {
    fake_gh();
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("code");
    let app = App::new(dir.path().join("home"));

    let (code, p) = call(
        &app,
        Method::Post,
        "/api/projects/start",
        json!({ "parent": parent, "name": "pub", "github": { "enabled": true, "private": true } }),
    );
    assert_eq!(code, 200, "{p}");
    assert!(p["githubError"].as_str().unwrap().contains("not logged in"));
    assert_eq!(
        git(&parent.join("pub"), &["rev-list", "--count", "HEAD"]),
        "1"
    );
}
