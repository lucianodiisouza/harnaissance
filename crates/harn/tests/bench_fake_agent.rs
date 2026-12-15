//! `harn bench` against a fake agent: a two-card case with a dependency lands
//! both cards and passes, a case whose agent writes nothing is recorded as
//! failed, and the result lines carry the benchmark fields.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use harn::bench::{self, BenchStatus};
use harn::config::Config;

const AGENT: &str = r#"#!/bin/sh
emit() { printf '{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":2,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n'; }
case "$*" in
  *WRITE_A*) echo a > a.txt ;;
  *WRITE_B*) echo b > b.txt ;;
esac
emit
"#;

const SUITE: &str = r#"
[[case]]
name = "lands-two-cards"
fixture = "lands"
pass = ["test -f a.txt", "test -f b.txt"]
timeout_secs = 120
cards = [
  { title = "First", body = "WRITE_A" },
  { title = "Second", body = "WRITE_B", depends_on = [0] },
]

[[case]]
name = "writes-nothing"
fixture = "nothing"
pass = "test -f c.txt"
timeout_secs = 120
cards = [{ title = "Idle", body = "NOTHING" }]
"#;

fn sh(dir: &Path, cmd: &str) {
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
}

#[test]
fn two_dependent_cards_land_and_an_idle_agent_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    for (name, check) in [("lands", "test -f a.txt"), ("nothing", "test -f c.txt")] {
        let f = root.join("evals/fixtures").join(name);
        std::fs::create_dir_all(&f).unwrap();
        std::fs::write(
            f.join("harn.toml"),
            format!("checks = [\"{check}\"]\nfixes = []\nmax_attempts = 1\n"),
        )
        .unwrap();
    }
    sh(
        &root,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let agent = dir.path().join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = Config::parse(&format!("[agent]\ncommand = \"{}\"\n", agent.display())).unwrap();

    let cases = bench::parse(SUITE).unwrap();
    let selected = bench::filter(&cases, &[]).unwrap();
    let summary = bench::run_suite(&root, "fake", &selected, &cfg).unwrap();

    let by = |n: &str| summary.reports.iter().find(|r| r.name == n).unwrap();
    let lands = by("lands-two-cards");
    assert_eq!(lands.status, BenchStatus::Passed);
    assert_eq!((lands.cards.landed, lands.cards.total), (2, 2));
    assert_eq!(by("writes-nothing").status, BenchStatus::Failed);
    assert!(!summary.all_passed());

    let text = std::fs::read_to_string(&summary.results_log).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    let l = &lines[0];
    assert_eq!(l["event"], "case");
    assert_eq!(l["suite"], "fake");
    assert_eq!(l["status"], "passed");
    assert!(l["harn_version"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(l["turns"].as_u64().unwrap() >= 2, "{l}");
    assert!(l["cost_usd"].as_f64().unwrap() > 0.0, "{l}");
    assert!(l["duration_ms"].as_u64().is_some());
    assert_eq!(l["cards"]["landed"], 2);
    assert_eq!(lines[1]["status"], "failed");
    assert!(bench::render(&summary).contains("1/2"));
}
