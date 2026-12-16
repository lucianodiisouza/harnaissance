//! End-to-end `harn eval` against a fake agent script: a two-case suite where
//! one case passes and one fails its checks, run without network.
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

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":50,"cache_creation_input_tokens":0,"cache_read_input_tokens":1000}}"#;

#[test]
fn runs_suite_reports_results_and_cleans_up() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    // The fake agent always writes "fixed" to done.txt, regardless of the task.
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed > done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt || {{ echo 'error: not fixed'; exit 1; }}\"]\n\
             [agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let base = sh(&repo, "git rev-parse HEAD");

    let suite = d.path().join("suite.toml");
    std::fs::write(
        &suite,
        format!(
            r#"
[[case]]
name = "ok"
base = "{base}"
task = "make done.txt say fixed"

[[case]]
name = "bad"
base = "{base}"
task = "make done.txt say nope"
checks = ["grep -q nope done.txt"]
"#
        ),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args([
            "eval",
            "--suite",
            suite.to_str().unwrap(),
            "--max-attempts",
            "1",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.status.success(),
        "expected failure exit code, got success: {stdout}"
    );
    assert!(stdout.contains("ok"), "{stdout}");
    assert!(stdout.contains("passed"), "{stdout}");
    assert!(stdout.contains("bad"), "{stdout}");
    assert!(stdout.contains("failed"), "{stdout}");
    assert!(stdout.contains("1/2"), "{stdout}");

    // One results file with one line per case.
    let evals_dir = repo.join(".harn/evals");
    let entries: Vec<_> = std::fs::read_dir(&evals_dir).unwrap().collect();
    assert_eq!(entries.len(), 1, "{evals_dir:?}");
    let results_path = entries[0].as_ref().unwrap().path();
    let results = std::fs::read_to_string(&results_path).unwrap();
    let lines: Vec<serde_json::Value> = results
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["name"], "ok");
    assert_eq!(lines[0]["status"], "passed");
    assert_eq!(lines[0]["base"], base);
    assert!(lines[0]["turns"].is_u64(), "{}", lines[0]);
    assert!(lines[1]["turns"].is_u64(), "{}", lines[1]);
    assert!(lines[0]["log"].as_str().unwrap().contains(".harn/runs"));
    assert_eq!(lines[1]["name"], "bad");
    assert_eq!(lines[1]["status"], "failed");

    // Worktrees and branches were cleaned up.
    assert_eq!(sh(&repo, "git branch --list 'harn/*'"), "");
    let worktrees_dir = repo.join(".harn/worktrees");
    let remaining: Vec<_> = std::fs::read_dir(&worktrees_dir)
        .map(|rd| rd.collect())
        .unwrap_or_default();
    assert!(remaining.is_empty(), "{remaining:?}");
}

/// A relative `--suite` (or the default `evals/suite.toml`) resolves against
/// the repo root, not the process's cwd, so `harn eval` works the same from
/// a subdirectory as from the root. An absolute `--suite` path keeps working
/// unchanged either way.
#[test]
fn suite_path_resolves_against_repo_root_from_any_subdirectory() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed > done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();

    let sub = repo.join("sub");
    std::fs::create_dir(&sub).unwrap();

    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let base = sh(&repo, "git rev-parse HEAD");

    let evals_dir = repo.join("evals");
    std::fs::create_dir(&evals_dir).unwrap();
    std::fs::write(
        evals_dir.join("suite.toml"),
        format!(
            r#"
[[case]]
name = "ok"
base = "{base}"
task = "make done.txt say fixed"
"#
        ),
    )
    .unwrap();

    let run_default = |dir: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_harn"))
            .args(["eval", "--max-attempts", "1"])
            .current_dir(dir)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
        )
    };

    // Default suite path, resolved against the root, from a subdirectory.
    let (ok, stdout) = run_default(&sub);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("ok"), "{stdout}");
    assert!(stdout.contains("1/1"), "{stdout}");

    // Default suite path from the repo root still works as before.
    let (ok, stdout) = run_default(&repo);
    assert!(ok, "{stdout}");
    assert!(stdout.contains("1/1"), "{stdout}");

    // An absolute --suite path from a subdirectory is used as-is.
    let abs_suite = evals_dir.join("suite.toml");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args([
            "eval",
            "--suite",
            abs_suite.to_str().unwrap(),
            "--max-attempts",
            "1",
        ])
        .current_dir(&sub)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("1/1"), "{stdout}");
}

/// A fake agent that only does the right thing when its prompt carries the
/// seeded lesson: the case passes with memory and fails without, and the
/// report shows both rows.
#[test]
fn memory_case_passes_with_the_lesson_and_fails_without_it() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    // The prompt (including the context pack) arrives in argv.
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\ncase \"$*\" in *zebra-rule*) echo zebra > done.txt;; *) echo plain > done.txt;; esac\necho '{RESULT}'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q zebra done.txt\"]\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let base = sh(&repo, "git rev-parse HEAD");

    let suite = d.path().join("suite.toml");
    std::fs::write(
        &suite,
        format!(
            r#"
[[case]]
name = "lesson"
base = "{base}"
task = "write done.txt"
memory = ["follow the zebra-rule: done.txt must say zebra"]
"#
        ),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args([
            "eval",
            "--suite",
            suite.to_str().unwrap(),
            "--max-attempts",
            "1",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The control run failing does not fail the suite.
    assert!(out.status.success(), "{stdout}");
    let rows: Vec<&str> = stdout.lines().collect();
    let on = rows.iter().find(|l| l.starts_with("lesson ")).unwrap();
    let off = rows
        .iter()
        .find(|l| l.starts_with("lesson (no memory)"))
        .unwrap();
    assert!(on.contains("passed"), "{stdout}");
    assert!(off.contains("failed"), "{stdout}");

    // The eval leaves no memory behind.
    assert!(!repo.join(".harn/memory.md").exists());
}

#[test]
fn repeat_runs_each_case_n_times_and_reports_the_pass_rate() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        format!("#!/bin/sh\necho fixed > done.txt\necho '{RESULT}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let base = sh(&repo, "git rev-parse HEAD");
    let suite = d.path().join("suite.toml");
    std::fs::write(
        &suite,
        format!("[[case]]\nname = \"ok\"\nbase = \"{base}\"\ntask = \"make done.txt say fixed\"\n"),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args([
            "eval",
            "--suite",
            suite.to_str().unwrap(),
            "--max-attempts",
            "1",
            "--repeat",
            "2",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("2/2"), "{stdout}");
    assert!(stdout.contains('±'), "{stdout}");

    let evals_dir = repo.join(".harn/evals");
    let entry = std::fs::read_dir(&evals_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(entry.path())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["repeat"], 0);
    assert_eq!(lines[1]["repeat"], 1);

    let remaining: Vec<_> = std::fs::read_dir(repo.join(".harn/worktrees"))
        .map(|rd| rd.collect())
        .unwrap_or_default();
    assert!(remaining.is_empty(), "{remaining:?}");
}
