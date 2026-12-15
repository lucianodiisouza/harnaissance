//! Per-project environment secrets over HTTP: values go in, never come out.

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, Value) {
    app.handle(&method, url, &body.to_string())
}

#[test]
fn set_list_replace_and_delete_never_return_a_value() {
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

    let url = "/api/projects/p/secrets";
    let one = "/api/projects/p/secrets/staging/API_KEY";
    let (c, v) = call(&app, Method::Put, one, json!({ "value": "s3cr3t-one" }));
    assert_eq!((c, v.to_string().contains("s3cr3t")), (200, false));
    call(
        &app,
        Method::Put,
        "/api/projects/p/secrets/staging/DB_URL",
        json!({ "value": "postgres://u:s3cr3t-db@h/d" }),
    );
    call(
        &app,
        Method::Put,
        "/api/projects/p/secrets/production/API_KEY",
        json!({ "value": "s3cr3t-prod" }),
    );

    let (c, v) = call(&app, Method::Get, url, json!(null));
    assert_eq!(c, 200);
    assert!(!v.to_string().contains("s3cr3t"));
    let envs = v["environments"].as_array().unwrap();
    assert_eq!(envs.len(), 2);
    let staging = envs.iter().find(|e| e["name"] == "staging").unwrap();
    assert_eq!(staging["secrets"].as_array().unwrap().len(), 2);
    let first = staging["secrets"][0]["setAt"].as_u64().unwrap();
    assert!(first > 0);

    std::thread::sleep(std::time::Duration::from_millis(5));
    let (c, _) = call(&app, Method::Put, one, json!({ "value": "s3cr3t-two" }));
    assert_eq!(c, 200);
    let (_, v) = call(&app, Method::Get, url, json!(null));
    assert!(!v.to_string().contains("s3cr3t"));
    let staging = v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "staging")
        .unwrap()
        .clone();
    assert_eq!(staging["secrets"].as_array().unwrap().len(), 2);
    assert!(staging["secrets"][0]["setAt"].as_u64().unwrap() > first);

    // Bad input is a 400 that does not echo the value.
    let (c, v) = call(&app, Method::Put, one, json!({ "value": "" }));
    assert_eq!(c, 400);
    let (c, v2) = call(
        &app,
        Method::Put,
        "/api/projects/p/secrets/staging/lower",
        json!({ "value": "s3cr3t-x" }),
    );
    assert_eq!(c, 400);
    assert!(!v.to_string().contains("s3cr3t") && !v2.to_string().contains("s3cr3t"));
    assert_eq!(call(&app, Method::Put, one, json!({ "value": 5 })).0, 400);

    assert_eq!(call(&app, Method::Delete, one, json!(null)).0, 200);
    assert_eq!(call(&app, Method::Delete, one, json!(null)).0, 404);
    let env = "/api/projects/p/secrets/production";
    assert_eq!(call(&app, Method::Delete, env, json!(null)).0, 200);
    assert_eq!(call(&app, Method::Delete, env, json!(null)).0, 404);
    let (_, v) = call(&app, Method::Get, url, json!(null));
    let envs = v["environments"].as_array().unwrap();
    assert_eq!(envs.len(), 1);
    assert_eq!(envs[0]["secrets"].as_array().unwrap().len(), 1);

    // Removing the project removes its secrets.
    assert_eq!(
        call(&app, Method::Delete, "/api/projects/p", json!(null)).0,
        200
    );
    assert!(!dir.path().join("home/secrets/p.json").exists());
    assert_eq!(call(&app, Method::Get, url, json!(null)).0, 404);
}
