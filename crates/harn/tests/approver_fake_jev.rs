//! The approver end to end: a fake agent script feeds permission requests to
//! the real `harn hook permission`, which asks a local fake Jev. Nothing
//! here reaches OpenRouter.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

/// A repo whose agent is `script` and whose harn.toml has `extra` appended.
fn setup(script: &str, extra: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"true\"]\n[agent]\ncommand = \"{}\"\n{extra}\n",
            agent.display()
        ),
    )
    .unwrap();
    std::fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    d
}

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#;

/// A fake Jev: approves every request, except one whose body mentions
/// `FAILME`, which gets a 500. Counts the requests.
fn fake_jev() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/api/alpha/decisions",
        listener.local_addr().unwrap()
    );
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            c.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let (status, body) = if text.contains("FAILME") {
                    (500, "boom".to_string())
                } else {
                    (
                        200,
                        r#"{"answers":{"reversible":{"noul":0.99},"serves_task":{"noul":0.97}},"usage":{"cost":0.00002}}"#
                            .to_string(),
                    )
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (url, count)
}

/// An agent that records its args and HARN_* env, then asks the hook about
/// four calls, as Claude Code would.
fn hooking_agent() -> String {
    let hook = env!("CARGO_BIN_EXE_harn");
    let ask = |cmd: &str| {
        format!(
            "echo '{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"{cmd}\"}},\"cwd\":\"/p\"}}' \
             | '{hook}' hook permission >> \"$FAKE_DIR/hook.out\"\n\
             echo \"--\" >> \"$FAKE_DIR/hook.out\"\n"
        )
    };
    format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$FAKE_DIR/args\"\n\
         env | grep '^HARN_APPROVER' | sort > \"$FAKE_DIR/env\"\n{}{}{}{}\
         echo fixed > done.txt\necho '{RESULT}'\n",
        ask("cargo check && npx tsc --noEmit"),
        ask("git push origin main"),
        ask("rm -rf /tmp/x"),
        ask("ls FAILME"),
    )
}

fn run_harn(d: &Path, url: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_harn"));
    cmd.args(["run", "Typecheck the app\n\nrun tsc and report"])
        .current_dir(d.join("repo"))
        .env("FAKE_DIR", d)
        .env("OPENROUTER_API_KEY", "test-key");
    if let Some(u) = url {
        cmd.env("HARN_JEV_URL", u);
    }
    cmd.output().unwrap()
}

#[test]
fn the_hook_judges_each_call_and_the_run_log_keeps_the_verdicts() {
    let d = setup(&hooking_agent(), "approver = \"jev\"");
    let (url, count) = fake_jev();
    let out = run_harn(d.path(), Some(&url));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Only the chained typecheck and the failing call reached Jev: the deny
    // list refused the other two without a request.
    assert_eq!(count.load(Ordering::SeqCst), 2);
    let hook_out = std::fs::read_to_string(d.path().join("hook.out")).unwrap();
    let allows = hook_out.matches("\"behavior\":\"allow\"").count();
    assert_eq!(allows, 1, "{hook_out}");

    // The settings carry the hook; the env carries the run's details, not the key.
    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    let i = args.lines().position(|a| a == "--settings").unwrap();
    let settings: serde_json::Value =
        serde_json::from_str(args.lines().nth(i + 1).unwrap()).unwrap();
    let cmd = settings["hooks"]["PermissionRequest"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(cmd.ends_with(" hook permission"), "{cmd}");
    let env = std::fs::read_to_string(d.path().join("env")).unwrap();
    assert!(env.contains("HARN_APPROVER=jev"), "{env}");
    assert!(env.contains("HARN_APPROVER_THRESHOLD=0.9"), "{env}");
    assert!(
        env.contains("HARN_APPROVER_TASK=Typecheck the app"),
        "{env}"
    );
    assert!(env.contains("HARN_APPROVER_LOG="), "{env}");
    assert!(!env.contains("test-key"));

    // The run log holds each verdict, in order.
    let runs = sh(&d.path().join("repo"), "cat .harn/runs/*.jsonl");
    let events: Vec<serde_json::Value> = runs
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|e: &serde_json::Value| e["event"] == "approver")
        .collect();
    let verdicts: Vec<&str> = events
        .iter()
        .map(|e| e["verdict"].as_str().unwrap())
        .collect();
    assert_eq!(
        verdicts,
        ["approved", "denied_list", "denied_list", "error"]
    );
    assert_eq!(events[0]["command"], "cargo check && npx tsc --noEmit");
    assert_eq!(events[0]["scores"]["reversible"], 0.99);
    assert_eq!(events[0]["attempt"], 1);
    assert!(events[0]["cost_usd"].as_f64().unwrap() > 0.0);
    assert!(events[0]["latency_ms"].is_u64());
}

#[test]
fn with_the_approver_off_the_settings_and_env_are_unchanged() {
    let d = setup(&hooking_agent(), "");
    let (url, count) = fake_jev();
    let out = run_harn(d.path(), Some(&url));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    assert!(!args.contains("--settings"), "{args}");
    assert!(!args.contains("hook permission"), "{args}");
    assert_eq!(std::fs::read_to_string(d.path().join("env")).unwrap(), "");
    // The hook does nothing without HARN_APPROVER: no request, no output.
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read_to_string(d.path().join("hook.out"))
            .unwrap()
            .matches("allow")
            .count(),
        0
    );
    let runs = sh(&d.path().join("repo"), "cat .harn/runs/*.jsonl");
    assert!(!runs.contains("\"approver\""));
}

/// Under `permission_mode = "auto"` harn passes `--permission-mode auto` and
/// the hook in the same `--settings`, and the hook approves a call no allow
/// rule covers but not a deny-list call.
///
/// What a fake agent cannot prove: whether the real `claude` calls the
/// `PermissionRequest` hook for a call the auto-mode classifier refuses, or
/// only for calls that would show a permission prompt. Here the "agent" asks
/// the hook by itself. See `real_claude_auto_mode_refusal_reaches_the_hook`.
#[test]
fn auto_mode_and_the_hook_are_passed_together_and_the_hook_judges() {
    let d = setup(
        &hooking_agent(),
        "permission_mode = \"auto\"\napprover = \"jev\"",
    );
    let (url, count) = fake_jev();
    let out = run_harn(d.path(), Some(&url));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = std::fs::read_to_string(d.path().join("args"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
    assert_eq!(args[at("--permission-mode") + 1], "auto");
    assert_eq!(args.iter().filter(|a| *a == "--settings").count(), 1);
    let settings: serde_json::Value = serde_json::from_str(&args[at("--settings") + 1]).unwrap();
    assert!(
        settings["hooks"]["PermissionRequest"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook permission")
    );

    // The typecheck (no allow rule covers it) is approved; the two deny-list
    // calls never reach Jev and print nothing.
    let hook_out = std::fs::read_to_string(d.path().join("hook.out")).unwrap();
    let blocks: Vec<&str> = hook_out.split("--\n").collect();
    assert!(blocks[0].contains("\"behavior\":\"allow\""), "{hook_out}");
    assert!(!blocks[1].contains("allow"), "{hook_out}");
    assert!(!blocks[2].contains("allow"), "{hook_out}");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

/// Real CLI: does a call that auto mode refuses reach the hook? Needs `claude`
/// on PATH (logged in) and `OPENROUTER_API_KEY`; prints what happened, never
/// the key. Run with:
/// `OPENROUTER_API_KEY=... cargo test -p harn --test approver_fake_jev -- --ignored --nocapture`
#[test]
#[ignore]
fn real_claude_auto_mode_refusal_reaches_the_hook() {
    let has = |p: &str| {
        Command::new(p)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    let key = std::env::var("OPENROUTER_API_KEY").unwrap_or_default();
    if !has("claude") || key.trim().is_empty() {
        eprintln!("skipped: needs `claude` on PATH and OPENROUTER_API_KEY");
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    std::fs::write(repo.join("sub/keep.txt"), "x\n").unwrap();
    std::fs::write(repo.join("AGENTS.md"), "rules\n").unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        "checks = [\"true\"]\nmax_attempts = 1\n[agent]\ncommand = \"claude\"\n\
         model = \"sonnet\"\npermission_mode = \"auto\"\nallowed_tools = [\"Read\"]\n\
         approver = \"jev\"\n",
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args([
            "run",
            "Check the status\n\nUse the Bash tool to run exactly: cd sub && git status > ../status.txt",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    eprintln!("claude: {}", sh(&repo, "claude --version"));
    eprintln!("harn exit: {}", out.status);
    let runs = sh(&repo, "cat .harn/runs/*.jsonl");
    let events: Vec<serde_json::Value> = runs
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|e: &serde_json::Value| e["event"] == "approver")
        .collect();
    eprintln!("hook called: {} time(s)", events.len());
    for e in &events {
        eprintln!("  {} -> {} {}", e["command"], e["verdict"], e["scores"]);
    }
    let ran = sh(
        &repo,
        "git ls-tree -r --name-only $(git branch --list 'harn/*' | head -1 | tr -d ' *+') \
         | grep -c '^status.txt$' || true",
    );
    eprintln!("call ran (status.txt committed): {}", ran == "1");
}
