//! Adding a project: look inside first, then add it with the reviewed
//! harn.toml, which also builds the repository map.

use std::process::Command;

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, Value) {
    let (code, v) = app.handle(&method, url, &body.to_string());
    (code, v)
}

#[test]
fn inspect_then_add_writes_the_toml_and_the_map() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("shop");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts": {"test": "vitest run"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("src/a.ts"), "export function add() {}\n").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let app = App::new(dir.path().join("home"));

    let (code, f) = call(
        &app,
        Method::Post,
        "/api/projects/inspect",
        json!({ "path": repo }),
    );
    assert_eq!(code, 200, "{f}");
    assert_eq!(f["name"], "shop");
    assert_eq!(f["stacks"][0]["name"], "Node");
    assert_eq!(f["hasToml"], false);
    assert!(f["registeredAs"].is_null());
    assert!(f["toml"].as_str().unwrap().contains("\"npm test\""));

    let (code, e) = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "toml": "checks = [" }),
    );
    assert_eq!(
        code, 400,
        "a broken toml is refused before anything is added: {e}"
    );
    assert!(!repo.join("harn.toml").exists());

    let toml = "checks = [\"npm test\"]\n";
    let (code, p) = call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "toml": toml }),
    );
    assert_eq!(code, 200, "{p}");
    assert_eq!(p["wroteToml"], true);
    assert_eq!(
        std::fs::read_to_string(repo.join("harn.toml")).unwrap(),
        toml
    );
    assert!(p["indexed"]["files"].as_u64().unwrap() >= 3);
    let map = std::fs::read_to_string(repo.join(".harn/index.md")).unwrap();
    assert!(map.contains("src/a.ts"), "{map}");

    let (_, f) = call(
        &app,
        Method::Post,
        "/api/projects/inspect",
        json!({ "path": repo.join("src") }),
    );
    assert_eq!(f["registeredAs"], "shop");
    assert_eq!(f["hasToml"], true);

    let (code, l) = call(
        &app,
        Method::Get,
        &format!("/api/fs/dirs?path={}", dir.path().display()),
        json!(null),
    );
    assert_eq!(code, 200, "{l}");
    let shop = l["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "shop")
        .unwrap();
    assert_eq!(shop["isRepo"], true);
}
