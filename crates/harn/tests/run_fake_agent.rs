//! End-to-end `harn run` against a fake agent script, so the whole loop
//! (worktree, retry with feedback, commit, log) runs without network.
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

/// A repo whose agent is `script` and whose only check needs `done.txt` to say "fixed".
fn setup(script: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = d.path().join("fake-agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt || {{ echo 'error: done.txt is not fixed'; exit 1; }}\"]\n\
             [agent]\ncommand = \"{}\"\n",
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

const RESULT: &str = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":2,"total_cost_usd":0.01,"usage":{"input_tokens":100,"output_tokens":50,"cache_creation_input_tokens":0,"cache_read_input_tokens":1000}}"#;

#[test]
fn retries_with_feedback_then_commits_on_branch() {
    // First call writes a wrong file; the resumed call fixes it.
    let d = setup(&format!(
        "#!/bin/sh\nprintf '%s\\n---\\n' \"$*\" >> \"$FAKE_LOG\"\n\
         echo '{{\"type\":\"assistant\",\"message\":{{\"id\":\"m1\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}},\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{{\"command\":\"ls\"}}}}]}}}}'\n\
         case \"$*\" in *--resume*) echo fixed > done.txt ;; *) echo broken > done.txt ;; esac\n\
         echo '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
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
    assert!(stdout.contains("status:   passed"));
    assert!(stdout.contains("attempts: 2"));
    assert!(stdout.contains("tokens:   2300"));
    assert!(stdout.contains("cost:     $0.0200"));
    assert!(stdout.contains("tools:    Bash 2"));

    // The second call resumed the session and got only the compressed error.
    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<&str> = calls.split("---\n").filter(|c| !c.is_empty()).collect();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("--append-system-prompt") && calls[0].contains("rules"));
    assert!(calls[0].contains("- AGENTS.md (1 lines)"));
    assert!(calls[1].contains("--resume s1"));
    assert!(calls[1].contains("error: done.txt is not fixed"));
    assert!(!calls[1].contains("--append-system-prompt"));

    // One verified commit on the task branch; main is untouched.
    let branch = "harn/make-done-txt-say-fixed";
    assert_eq!(sh(&repo, &format!("git show {branch}:done.txt")), "fixed");
    assert_eq!(
        sh(&repo, &format!("git rev-list --count main..{branch}")),
        "1"
    );
    assert!(sh(&repo, &format!("git log -1 --format=%B {branch}")).contains("Harn-Attempt: 2"));
    assert!(!repo.join("done.txt").exists());
    assert_eq!(sh(&repo, "git status --porcelain"), "");

    // The run log has start, two attempts and end.
    let runs = sh(&repo, "cat .harn/runs/*.jsonl");
    let all: Vec<serde_json::Value> = runs
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // The live feed is logged too, line by line, while the agent runs.
    let feed: Vec<&serde_json::Value> = all.iter().filter(|e| e["event"] == "feed").collect();
    assert!(!feed.is_empty());
    assert_eq!(feed[0]["attempt"], 1);
    // Each attempt logs the route it ran on; without `[routing]` that is `standard`.
    let routes: Vec<&serde_json::Value> = all.iter().filter(|e| e["event"] == "route").collect();
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[0]["route"], "standard");
    assert_eq!(routes[0]["role"], "implementer");
    let events: Vec<serde_json::Value> = all
        .into_iter()
        .filter(|e| e["event"] != "feed" && e["event"] != "route")
        .collect();
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["run_start", "attempt", "attempt", "run_end"]);
    assert_eq!(events[1]["passed"], false);
    assert_eq!(events[3]["status"], "passed");

    // Each attempt's tool call and the turn that made it are recorded.
    let tools = &events[1]["agent"]["tools"];
    assert_eq!(tools[0]["name"], "Bash");
    assert_eq!(tools[0]["detail"], "Bash ls");
    assert_eq!(tools[0]["turn"], 0);
    assert_eq!(events[1]["agent"]["turns"][0]["tool_calls"], 1);
}

#[test]
fn agent_error_stops_without_retrying() {
    let d = setup(
        "#!/bin/sh\necho x >> \"$FAKE_LOG\"\n\
         echo '{\"type\":\"result\",\"is_error\":true,\"result\":\"Not logged in\",\"usage\":{}}'\n",
    );
    let repo = d.path().join("repo");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "anything"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success());
    assert!(stdout.contains("status:   agent error"));
    assert!(stdout.contains("error:    Not logged in"));
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn agent_does_not_inherit_parent_claude_code_session() {
    let d = setup(&format!(
        "#!/bin/sh\nenv | grep -E '^(CLAUDE|ANTHROPIC)' | sort > \"$FAKE_LOG\"\n\
         echo fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let log = d.path().join("agent.env");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "fix it"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SIMPLE", "1")
        .env("ANTHROPIC_BASE_URL", "http://proxy.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(!seen.contains("CLAUDE"), "{seen}");
    assert!(seen.contains("ANTHROPIC_BASE_URL=http://proxy.test"));
}

#[test]
fn configured_env_vars_are_passed_to_the_agent() {
    let d = setup(&format!(
        "#!/bin/sh\necho \"$ANTHROPIC_BASE_URL\" > \"$FAKE_LOG\"\n\
         echo fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("{toml}\n[agent.env]\nANTHROPIC_BASE_URL = \"https://openrouter.test\"\n"),
    )
    .unwrap();
    sh(&repo, "git commit -qam 'set env'");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "fix it"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "https://openrouter.test"
    );
}

#[test]
fn a_missing_check_command_fails_at_once() {
    let d = setup(&format!(
        "#!/bin/sh\necho x >> \"$FAKE_LOG\"\necho fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    let toml = toml.replace(
        &toml[..toml.find('\n').unwrap()],
        "checks = [\"harn-no-such-tool build\"]",
    );
    std::fs::write(repo.join("harn.toml"), toml).unwrap();
    sh(&repo, "git commit -qam 'missing tool'");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "anything"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success());
    assert!(stdout.contains("status:   failed"), "{stdout}");
    assert!(
        stdout.contains("check command not found: harn-no-such-tool"),
        "{stdout}"
    );
    // One agent call: the other attempts would hit the same missing program.
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn sandbox_reaches_the_agent_as_settings() {
    let d = setup(&format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$FAKE_LOG\"\n\
         echo fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(repo.join("harn.toml"), format!("{toml}sandbox = true\n")).unwrap();
    sh(&repo, "git commit -qam sandbox");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    if harn::agent::sandbox_unavailable().is_some() {
        assert!(!args.contains(&"--settings".to_string()));
        return;
    }
    let i = args.iter().position(|a| a == "--settings").unwrap();
    let v: serde_json::Value = serde_json::from_str(&args[i + 1]).unwrap();
    assert_eq!(v["sandbox"]["enabled"], true);
    assert_eq!(v["sandbox"]["autoAllowBashIfSandboxed"], true);
    // The prompt tells the agent where it is and how to run commands.
    let all = args.join("\n");
    assert!(
        all.contains("without `cd`") && all.contains("one command per shell call"),
        "{all}"
    );
}

/// A `docker` on PATH that records what it is asked and, for `exec`, runs
/// the command on the host (in `-w`, with the `-e` variables).
fn fake_docker(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let docker = bin.join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\n\
         if [ \"$1\" = exec ]; then\n\
           shift\n\
           while [ $# -gt 0 ]; do\n\
             case \"$1\" in\n\
               -w) cd \"$2\" || exit 1; shift 2 ;;\n\
               -e) export \"$2\"; shift 2 ;;\n\
               --user) shift 2 ;;\n\
               *) break ;;\n\
             esac\n\
           done\n\
           shift\n\
           echo \"exec $1 $3\" | head -n 1 >> \"$DOCKER_LOG\"\n\
           exec \"$@\"\n\
         fi\n\
         echo \"$1\" >> \"$DOCKER_LOG\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn path_with(bin: &Path) -> String {
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

const FIXING_AGENT: &str = "#!/bin/sh\necho fixed > done.txt\n";

#[test]
fn env_runs_the_agent_and_checks_through_docker_in_order() {
    let d = setup(&format!("{FIXING_AGENT}echo '{RESULT}'\n"));
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("fixes = []\n{toml}\n[env]\nimage = \"img:1\"\n"),
    )
    .unwrap();
    sh(&repo, "git commit -qam env");
    let bin = fake_docker(d.path());
    let log = d.path().join("docker.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("PATH", path_with(&bin))
        .env("DOCKER_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let at = |pred: &dyn Fn(&str) -> bool| lines.iter().position(|l| pred(l)).unwrap();
    let start = at(&|l| l == "run");
    let agent = at(&|l| l.starts_with("exec ") && l.contains("fake-agent"));
    let check = at(&|l| l.starts_with("exec sh grep -q fixed"));
    let last = lines.len() - 1;
    assert!(start < agent && agent < check && check < last, "{lines:?}");
    assert_eq!(lines[last], "rm", "{lines:?}");
}

#[test]
fn without_env_docker_is_never_called() {
    let d = setup(&format!("{FIXING_AGENT}echo '{RESULT}'\n"));
    let repo = d.path().join("repo");
    let bin = fake_docker(d.path());
    let log = d.path().join("docker.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("PATH", path_with(&bin))
        .env("DOCKER_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!log.exists());
}

#[test]
fn project_memory_reaches_the_agent_prompt() {
    let d = setup(&format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\necho fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    std::fs::create_dir_all(repo.join(".harn")).unwrap();
    std::fs::write(
        repo.join(".harn/memory.md"),
        "- [command] always run the zebra-lint before checks <!-- id=a1 hits=1 t=1 -->\n",
    )
    .unwrap();
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prompt = std::fs::read_to_string(&log).unwrap();
    assert!(
        prompt.contains("<file path=\".harn/memory.md\">"),
        "{prompt}"
    );
    assert!(
        prompt.contains("- [command] always run the zebra-lint before checks"),
        "{prompt}"
    );
}

#[test]
fn retrieval_puts_the_file_the_task_is_about_in_the_context_and_the_log() {
    let d = setup(&format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\necho fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/ledger.rs"),
        "// reconcile invoices against payments\npub fn reconcile(invoices: &[u32]) -> u32 {\n    invoices.iter().sum()\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/colors.rs"),
        "pub fn palette() -> Vec<&'static str> {\n    vec![\"red\", \"green\"]\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/network.rs"),
        "pub fn connect(host: &str) -> bool {\n    !host.is_empty()\n}\n",
    )
    .unwrap();
    sh(&repo, "git add -A && git commit -qm files");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make the reconcile of invoices handle empty input"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let runs = sh(&repo, "cat .harn/runs/*.jsonl");
    let start: serde_json::Value = runs
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|e| e["event"] == "run_start")
        .unwrap();
    let retrieved = start["retrieved"].as_array().unwrap();
    assert_eq!(retrieved[0]["path"], "src/ledger.rs", "{retrieved:?}");
    assert!(retrieved[0]["score"].as_f64().unwrap() > 0.0);
    assert!(!retrieved[0]["why"].as_str().unwrap().is_empty());
    assert!(retrieved.iter().all(|r| r["path"] != "src/colors.rs"));
    let prompt = std::fs::read_to_string(&log).unwrap();
    assert!(prompt.contains("<file path=\"src/ledger.rs\">"), "{prompt}");
}

#[test]
fn a_retry_after_failed_checks_runs_on_the_heavy_model_and_logs_why() {
    let d = setup(&format!(
        "#!/bin/sh\nprintf '%s\\n---\\n' \"$*\" >> \"$FAKE_LOG\"\n\
         case \"$*\" in *--resume*) echo fixed > done.txt ;; *) echo broken > done.txt ;; esac\n\
         echo '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("{toml}\n[models]\nlight = \"tier-light\"\nstandard = \"tier-standard\"\nheavy = \"tier-heavy\"\n"),
    )
    .unwrap();
    sh(&repo, "git commit -qam models");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<&str> = calls.split("---\n").filter(|c| !c.is_empty()).collect();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("--model tier-standard"), "{}", calls[0]);
    assert!(calls[1].contains("--model tier-heavy"), "{}", calls[1]);

    let runs = sh(&repo, "cat .harn/runs/*.jsonl");
    let events: Vec<serde_json::Value> = runs
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|e: &serde_json::Value| e["event"] == "attempt")
        .collect();
    assert_eq!(events[0]["model"]["model_tier"], "standard");
    assert_eq!(events[1]["model"]["model"], "tier-heavy");
    assert_eq!(events[1]["model"]["model_tier"], "heavy");
    assert_eq!(
        events[1]["model"]["model_reason"],
        "heavy: attempt 2 failed checks"
    );
}

#[test]
fn the_project_brief_reaches_the_agent_prompt() {
    let d = setup(&format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\necho fixed > done.txt\necho '{RESULT}'\n"
    ));
    let repo = d.path().join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(
        repo.join("docs/brief.md"),
        "Hosting is decided: zebra-cloud\n",
    )
    .unwrap();
    sh(&repo, "git add -A && git commit -qm brief");
    let log = d.path().join("agent.log");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "make done.txt say fixed"])
        .current_dir(&repo)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prompt = std::fs::read_to_string(&log).unwrap();
    assert!(prompt.contains("<file path=\"docs/brief.md\">"), "{prompt}");
    assert!(
        prompt.contains("Hosting is decided: zebra-cloud"),
        "{prompt}"
    );
}

#[test]
fn a_card_that_reads_the_web_needs_isolation_before_the_agent_starts() {
    let d = setup("#!/bin/sh\ntouch \"$FAKE_MARK\"\necho fixed > done.txt\n");
    let repo = d.path().join("repo");
    let toml = std::fs::read_to_string(repo.join("harn.toml")).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!("{toml}sandbox = false\nallowed_tools = [\"WebSearch\", \"Bash(ls *)\"]\n"),
    )
    .unwrap();
    sh(&repo, "git commit -qam web");
    let mark = d.path().join("agent-ran");
    let out = Command::new(env!("CARGO_BIN_EXE_harn"))
        .args(["run", "research something"])
        .current_dir(&repo)
        .env("FAKE_MARK", &mark)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("sandbox is off")
            && text.contains("sandbox = true")
            && text.contains("[env]"),
        "{text}"
    );
    assert!(!mark.exists(), "the agent must not start");
}
