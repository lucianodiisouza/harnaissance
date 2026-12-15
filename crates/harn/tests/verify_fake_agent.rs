//! End-to-end verification against a fake agent and a fake server: a failing
//! criterion sends the card back once, then it passes, and no server is left.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn sh(dir: &Path, cmd: &str) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const AGENT: &str = r##"#!/bin/sh
printf '%s\n---\n' "$*" >> "$FAKE_LOG"
case "$*" in
*"You are the verifier"*)
  if grep -q fixed app.txt; then P=true; E=fixed; else P=false; E=broken; fi
  echo '{"type":"result","is_error":false,"result":"VERIFY: {\"results\": [{\"criterion\": \"app says fixed\", \"pass\": '$P', \"evidence\": \"'$E'\"}]}","session_id":"v1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
  ;;
*)
  echo ok > done.txt
  case "$*" in *--resume*) echo fixed > app.txt ;; *) echo broken > app.txt ;; esac
  echo '{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'
  ;;
esac
"##;

#[test]
fn a_failing_criterion_sends_the_card_back_once_then_passes() {
    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pids = d.path().join("pids");
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"test -f done.txt\"]\n\
             [agent]\ncommand = \"{}\"\n\
             [verify]\nstart = \"python3 -m http.server {{port}} --bind 127.0.0.1 & echo $! >> {}; wait\"\n\
             ready_timeout_seconds = 30\n",
            agent.display(),
            pids.display()
        ),
    )
    .unwrap();
    std::fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make app.txt say fixed"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("status:   passed"), "{stdout}");
    assert!(stdout.contains("attempts: 2"), "{stdout}");

    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<&str> = calls.split("---\n").filter(|c| !c.is_empty()).collect();
    // implement, verify (fails), fix, verify (passes)
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[2].contains("--resume s1") && calls[2].contains("app says fixed: broken"));

    let runs = sh(&repo, "cat .harn/runs/*.jsonl");
    let verifies: Vec<serde_json::Value> = runs
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e["event"] == "verify")
        .collect();
    assert_eq!(verifies.len(), 2);
    assert_eq!(verifies[0]["passed"], false);
    assert_eq!(verifies[0]["results"][0]["evidence"], "broken");
    assert_eq!(verifies[1]["passed"], true);
    assert!(Path::new(verifies[1]["screenshots_dir"].as_str().unwrap()).is_dir());

    // Every server the run started is gone.
    for pid in std::fs::read_to_string(&pids).unwrap().lines() {
        let mut gone = false;
        for _ in 0..40 {
            let alive = Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success();
            if !alive {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(gone, "server {pid} is still running");
    }
}
