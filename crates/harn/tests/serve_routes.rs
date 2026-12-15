//! `GET /api/projects/{id}/routes`: route stats from the run logs.

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn call(app: &App, method: Method, url: &str, body: Value) -> (u16, Value) {
    app.handle(&method, url, &body.to_string())
}

#[test]
fn the_routes_endpoint_returns_one_row_per_route_and_kind() {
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
    let runs = repo.join(".harn/runs");
    std::fs::create_dir_all(&runs).unwrap();
    let lines = [
        json!({"event": "run_start", "ts_ms": 1000}),
        json!({"event": "route", "ts_ms": 1001, "role": "implementer", "kind": "docs", "route": "fast"}),
        json!({"event": "attempt", "agent": {"total_cost_usd": 0.5}}),
        json!({"event": "run_end", "ts_ms": 3000, "status": "passed", "attempts": 1}),
    ];
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    std::fs::write(runs.join("1.jsonl"), text.join("\n")).unwrap();

    let (c, v) = call(&app, Method::Get, "/api/projects/p/routes", json!(null));
    assert_eq!(c, 200);
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["route"], "fast");
    assert_eq!(rows[0]["kind"], "docs");
    assert_eq!(rows[0]["runs"], 1);
    assert_eq!(rows[0]["first_attempt_pass_rate"], 1.0);
    assert_eq!(rows[0]["avg_cost_usd"], 0.5);
    assert_eq!(rows[0]["avg_duration_ms"], 2000.0);
}
