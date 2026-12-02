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

/// "Add as group": a non-git folder whose children are repos registers all
/// of them plus the group in one call, and a member can later leave it.
#[test]
fn adding_a_group_registers_every_repo_and_lets_one_leave() {
    let dir = tempfile::tempdir().unwrap();
    let product = dir.path().join("product");
    let web = product.join("web");
    let api = product.join("api");
    for repo in [&web, &api] {
        std::fs::create_dir_all(repo).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
    }
    let app = App::new(dir.path().join("home"));

    let (code, l) = call(
        &app,
        Method::Get,
        &format!("/api/fs/dirs?path={}", product.display()),
        json!(null),
    );
    assert_eq!(code, 200, "{l}");
    assert_eq!(l["isRepo"], false);
    assert!(l["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["isRepo"] == true));

    let (code, r) = call(
        &app,
        Method::Post,
        "/api/groups",
        json!({ "root": product, "name": "Product", "repos": [web, api] }),
    );
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["group"]["id"], "product");
    let members = r["projects"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|p| p["groupId"] == "product"));

    let (code, groups) = call(&app, Method::Get, "/api/groups", json!(null));
    assert_eq!(code, 200, "{groups}");
    assert_eq!(groups.as_array().unwrap().len(), 1);

    let web_id = members.iter().find(|p| p["name"] == "web").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, left) = call(
        &app,
        Method::Patch,
        &format!("/api/projects/{web_id}"),
        json!({ "groupId": null }),
    );
    assert_eq!(code, 200, "{left}");
    assert!(left["groupId"].is_null());

    let (code, e) = call(
        &app,
        Method::Patch,
        &format!("/api/projects/{web_id}"),
        json!({ "groupId": "no-such-group" }),
    );
    assert_eq!(code, 400, "{e}");
}
