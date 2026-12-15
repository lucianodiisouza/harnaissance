use harn::serve::App;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str) -> Value {
    let (code, v) = app.handle(&method, url, &json!({}).to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn script(dir: &std::path::Path, name: &str, version: &str) {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_catalog_is_served_and_refresh_redetects() {
    let bin = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    script(bin.path(), "claude", "1.2.3 (Claude Code)");
    script(bin.path(), "codex", "codex-cli 0.9.0");
    std::env::set_var("PATH", bin.path());
    let app = App::new(home.path().to_path_buf());

    let v = call(&app, Method::Get, "/api/agent-catalog");
    let agents = v["agents"].as_array().unwrap();
    let find = |v: &[Value], n: &str| v.iter().find(|a| a["command"] == n).cloned().unwrap();
    assert_eq!(find(agents, "claude")["found"], true);
    assert_eq!(find(agents, "claude")["version"], "1.2.3 (Claude Code)");
    assert_eq!(find(agents, "codex")["found"], true);

    std::fs::remove_file(bin.path().join("codex")).unwrap();
    // Not refreshed yet: the cache still says found.
    let v = call(&app, Method::Get, "/api/agent-catalog");
    assert_eq!(
        find(v["agents"].as_array().unwrap(), "codex")["found"],
        true
    );
    call(&app, Method::Post, "/api/agent-catalog/refresh");
    let v = call(&app, Method::Get, "/api/agent-catalog");
    let agents = v["agents"].as_array().unwrap();
    assert_eq!(find(agents, "codex")["found"], false);
    assert_eq!(find(agents, "claude")["found"], true);
}
