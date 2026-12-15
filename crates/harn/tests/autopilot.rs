//! Autopilot and limits against a fake agent: planned cards queue and merge
//! on their own, a usage limit pauses the worker and requeues the card, and
//! the cost cap and the daily budget stop spending.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harn::board::{Board, Column, Task};
use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

/// State lives next to the script, so tests can run in parallel.
/// `limit` (holding a reset time in seconds) makes the next call hit the
/// usage limit; `broken` makes the implementer write nothing.
const AGENT: &str = r#"#!/bin/sh
D=$(dirname "$0")
emit() { printf '{"type":"result","is_error":%s,"result":"%s","session_id":"s1","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}\n' "$1" "$2"; }
if [ -f "$D/limit" ]; then r=$(cat "$D/limit"); rm "$D/limit"; printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}\n' "$r"; emit true "Claude AI usage limit reached|$r"; exit 0; fi
case "$*" in
  *"Plan this request"*)
    if [ -f "$D/session" ]; then rm "$D/session"; emit true "You've hit your session limit · resets 12am (America/Sao_Paulo)"; exit 0; fi
    emit false 'PLAN: {\"title\": \"Make done.txt say fixed\", \"body\": \"Write done.txt.\", \"subtasks\": [{\"title\": \"Check done.txt again\"}]}' ;;
  *"You are the reviewer"*)
    emit false 'VERDICT: {\"verdict\": \"approve\"}' ;;
  *"Add more tests for the eval suite"*)
    emit false 'On it. ACTIONS: [{\"do\": \"create\", \"title\": \"Add more tests for the eval suite\"}]' ;;
  *)
    [ -f "$D/broken" ] || echo fixed > done.txt; emit false ok ;;
esac
"#;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    app: Arc<App>,
}

fn setup(toml: &str) -> Env {
    setup_with("checks = [\"grep -q fixed done.txt\"]\n", toml)
}

fn setup_with(checks: &str, toml: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let agent = root.join("fake-agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "{checks}fixes = []\n{toml}\n[agent]\ncommand = \"{}\"\n",
            agent.display()
        ),
    )
    .unwrap();
    git(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(root.join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "p" }),
    );
    Env {
        _dir: dir,
        root,
        repo,
        app,
    }
}

fn git(dir: &Path, cmd: &str) -> String {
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

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

/// Runs the worker until `done` holds for `url`.
fn drive(app: &Arc<App>, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.tick().unwrap();
        let v = call(app, Method::Get, url, json!(null));
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn idle(app: &Arc<App>) {
    drive(app, "/api/status", |s| s["running"] == 0);
}

/// Waits until no run is in flight, without ticking: a tick could start a
/// requeued card again before the test reads it. A card's column changes
/// before its run is over, so tests that act on the card wait for this first.
fn settle(app: &Arc<App>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while call(app, Method::Get, "/api/status", json!(null))["running"] != 0 {
        assert!(Instant::now() < deadline, "timed out waiting for the run");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Pushes a chat session's `updatedAt` back in time, so a schedule check
/// sees it as overdue without waiting for real minutes to pass.
fn rewind(repo: &Path, id: &str, by_ms: u64) {
    let path = repo.join(".harn/chat").join(format!("{id}.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let t = v["updatedAt"].as_u64().unwrap();
    v["updatedAt"] = json!(t.saturating_sub(by_ms));
    std::fs::write(&path, v.to_string()).unwrap();
}

fn scheduled_runs(app: &App, sid: &str) -> Value {
    call(
        app,
        Method::Get,
        &format!("/api/projects/p/sessions/{sid}"),
        json!(null),
    )
}

/// Runs the worker until the goal session shows `n` automatic runs and has
/// finished answering.
fn wait_scheduled_runs(app: &Arc<App>, sid: &str, n: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = scheduled_runs(app, sid);
        let count = v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["text"] == "Running the standing goal.")
            .count();
        if count >= n && v["session"]["busy"] == false {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {v}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn new_card(app: &App, column: &str) -> String {
    let t = call(
        app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "the file thing", "column": column }),
    );
    t["id"].as_str().unwrap().to_string()
}

#[test]
fn autopilot_plans_queues_runs_and_merges() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nqueue = true\nland = \"merge\"");
    let id = new_card(&e.app, "backlog");
    let url = format!("/api/tasks/{id}");
    call(&e.app, Method::Post, &format!("{url}/plan"), json!(null));

    let t = drive(&e.app, &url, |t| t["column"] == "done");
    assert_eq!(t["title"], "Make done.txt say fixed");
    assert_eq!(git(&e.repo, "cat done.txt"), "fixed");
    let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
    let texts: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert!(
        texts.iter().any(|t| t.starts_with("Autopilot queued it")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.starts_with("Autopilot merged it")),
        "{texts:?}"
    );

    // The split-off card went to Ready too, and lands the same way.
    let all = call(&e.app, Method::Get, "/api/tasks?project=p", json!(null));
    let sub = all
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] != id.as_str())
        .unwrap();
    let sub_url = format!("/api/tasks/{}", sub["id"].as_str().unwrap());
    drive(&e.app, &sub_url, |t| t["column"] == "done");
}

#[test]
fn autopilot_plans_the_backlog_one_card_at_a_time() {
    let e = setup("[autopilot]\nqueue = true\nplan = true");
    let first = new_card(&e.app, "backlog");
    let second = new_card(&e.app, "backlog");
    let get = |id: &str| {
        call(
            &e.app,
            Method::Get,
            &format!("/api/tasks/{id}"),
            json!(null),
        )
    };

    // Ready is empty: the worker plans the top card only, and starts nothing.
    assert_eq!(e.app.tick().unwrap(), 0);
    assert_eq!(get(&first)["planning"], true);
    assert_eq!(get(&second)["planning"], false);
    e.app.tick().unwrap();
    assert_eq!(get(&second)["planning"], false, "one plan at a time");

    // Planned, queued and run; then the next card is planned the same way.
    drive(&e.app, &format!("/api/tasks/{first}"), |t| {
        t["column"] == "review"
    });
    let t = drive(&e.app, &format!("/api/tasks/{second}"), |t| {
        t["column"] != "backlog" && t["planning"] == false
    });
    assert_eq!(t["title"], "Make done.txt say fixed");
    let chat = call(
        &e.app,
        Method::Get,
        &format!("/api/tasks/{second}/chat"),
        json!(null),
    );
    assert!(chat.as_array().unwrap().iter().any(|c| c["text"]
        .as_str()
        .unwrap()
        .starts_with("Autopilot is planning it")));
    idle(&e.app);
}

#[test]
fn without_autopilot_plan_the_backlog_waits() {
    let e = setup("[autopilot]\nqueue = true");
    let id = new_card(&e.app, "backlog");
    assert_eq!(e.app.tick().unwrap(), 0);
    let t = call(
        &e.app,
        Method::Get,
        &format!("/api/tasks/{id}"),
        json!(null),
    );
    assert_eq!(t["planning"], false);
    assert_eq!(t["column"], "backlog");
}

#[test]
fn pausing_the_worker_holds_new_cards_until_run() {
    let e = setup("");
    new_card(&e.app, "ready");
    let s = call(&e.app, Method::Post, "/api/worker/pause", json!(null));
    assert_eq!(s["paused"], true);
    assert_eq!(e.app.tick().unwrap(), 0, "paused");
    let st = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(st["hold"]["kind"], "paused");

    // Kept across a restart: a new App on the same home is still paused.
    let again = App::new(e.root.join("home"));
    assert_eq!(again.tick().unwrap(), 0);

    call(&e.app, Method::Post, "/api/worker/run", json!(null));
    assert_eq!(e.app.tick().unwrap(), 1);
    idle(&e.app);
}

#[test]
fn usage_limit_pauses_the_worker_and_requeues_the_card() {
    let e = setup("");
    let reset = 4_102_444_800u64; // 2100-01-01, seconds
    std::fs::write(e.root.join("limit"), reset.to_string()).unwrap();
    let sessions = harn::assistant::Sessions::open(&e.repo);
    let chat = sessions.create("p", "what is running?").unwrap();
    let id = new_card(&e.app, "ready");
    let url = format!("/api/tasks/{id}");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);

    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    let branch = t["branch"]
        .as_str()
        .expect("the branch is kept so the next run resumes it")
        .to_string();
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "usage_limit", "{s}");
    assert_eq!(s["hold"]["until"], reset * 1000 + 60_000);
    // The CLI's own event says so too, with the window and the reset.
    assert_eq!(s["limit"]["status"], "rejected", "{s}");
    assert_eq!(s["limit"]["kind"], "five_hour");
    assert_eq!(s["limit"]["resetsAt"], reset * 1000);
    // And the project's chat has a line about it.
    let said: Vec<String> = sessions
        .entries(&chat.id)
        .unwrap()
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert!(
        said.iter()
            .any(|t| t.starts_with("Claude usage limit reached")),
        "{said:?}"
    );
    assert_eq!(e.app.tick().unwrap(), 0, "paused");

    call(&e.app, Method::Post, "/api/status/resume", json!(null));
    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert_eq!(t["attempts"], 2);
    assert_eq!(t["branch"], branch, "resumed on the same branch");
}

/// Mirrors `restart_resumes_an_autopilot_card_on_its_own_branch`: a rejected
/// limit should leave the worktree in place rather than clearing it, so the
/// next run picks the interrupted work back up instead of starting fresh.
#[test]
fn usage_limit_resumes_on_its_existing_worktree_after_the_pause() {
    let e = setup("");
    let reset = 4_102_444_800u64; // 2100-01-01, seconds
    std::fs::write(e.root.join("limit"), reset.to_string()).unwrap();
    let id = new_card(&e.app, "ready");
    let url = format!("/api/tasks/{id}");
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);

    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    let worktree = PathBuf::from(t["worktree"].as_str().expect("worktree kept"));
    assert!(worktree.exists(), "the worktree stays on disk");
    // Marks the worktree so a fresh one created for the resumed run would
    // not carry this file.
    std::fs::write(worktree.join("sentinel.txt"), "partial\n").unwrap();

    call(&e.app, Method::Post, "/api/status/resume", json!(null));
    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert_eq!(t["worktree"].as_str(), Some(worktree.to_str().unwrap()));
    assert!(
        worktree.join("sentinel.txt").exists(),
        "the resumed run reused the same worktree"
    );
}

/// A change request already pending when the limit hits must survive the
/// pause: not dropped, and not duplicated once the card runs again.
#[test]
fn usage_limit_with_pending_feedback_keeps_the_feedback_once() {
    let e = setup("");
    std::fs::write(e.root.join("broken"), "").unwrap();
    let id = new_card(&e.app, "ready");
    let url = format!("/api/tasks/{id}");
    let t = drive(&e.app, &url, |t| t["column"] == "failed");
    let branch = t["branch"]
        .as_str()
        .expect("a failed card keeps its branch")
        .to_string();
    // The card shows `failed` before its run has finished; a comment now
    // would race with the end of that run.
    settle(&e.app);

    call(
        &e.app,
        Method::Post,
        &format!("{url}/chat"),
        json!({ "text": "please also handle the edge case" }),
    );
    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["feedback"], "please also handle the edge case");

    std::fs::remove_file(e.root.join("broken")).unwrap();
    let reset = 4_102_444_800u64; // 2100-01-01, seconds
    std::fs::write(e.root.join("limit"), reset.to_string()).unwrap();
    assert_eq!(e.app.tick().unwrap(), 1);
    settle(&e.app);

    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["branch"], branch, "still the same branch");
    assert_eq!(
        t["feedback"], "please also handle the edge case",
        "kept, not dropped and not duplicated: {t}"
    );

    call(&e.app, Method::Post, "/api/status/resume", json!(null));
    let t = drive(&e.app, &url, |t| t["column"] == "review");
    assert_eq!(t["branch"], branch);
    assert!(t["feedback"].is_null(), "consumed by the run: {t}");
}

#[test]
fn cost_cap_stops_a_card_and_the_daily_budget_stops_the_worker() {
    let e = setup("max_attempts = 5\nmax_cost_usd = 0.015");
    std::fs::write(e.root.join("broken"), "").unwrap();
    call(
        &e.app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 2, "dailyBudgetUsd": 0.015 }),
    );
    let id = new_card(&e.app, "ready");
    let url = format!("/api/tasks/{id}");
    let t = drive(&e.app, &url, |t| t["column"] == "failed");
    assert_eq!(t["attempts"], 2, "{t}");
    assert!(
        t["error"].as_str().unwrap().contains("cost cap reached"),
        "{t}"
    );

    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "budget", "{s}");
    assert!((s["spent24h"].as_f64().unwrap() - 0.02).abs() < 1e-9);
    call(&e.app, Method::Patch, &url, json!({ "column": "ready" }));
    assert_eq!(e.app.tick().unwrap(), 0, "over the daily budget");

    // Without the daily budget, the card's own cap still stops it before it runs.
    call(
        &e.app,
        Method::Put,
        "/api/settings",
        json!({ "maxParallel": 2, "dailyBudgetUsd": 0 }),
    );
    let t = drive(&e.app, &url, |t| t["column"] == "failed");
    assert!(t["error"].as_str().unwrap().contains("already cost"), "{t}");
}

#[test]
fn an_epic_moves_to_done_with_its_last_card() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nqueue = true\nland = \"merge\"");
    let epic = call(
        &e.app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "the epic", "kind": "epic" }),
    );
    let epic_url = format!("/api/tasks/{}", epic["id"].as_str().unwrap());
    let child = call(
        &e.app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "p", "title": "the file thing", "column": "ready", "parent": epic["id"] }),
    );
    drive(
        &e.app,
        &format!("/api/tasks/{}", child["id"].as_str().unwrap()),
        |t| t["column"] == "done",
    );
    let epic = call(&e.app, Method::Get, &epic_url, json!(null));
    assert_eq!(epic["column"], "done");
    let chat = call(
        &e.app,
        Method::Get,
        &format!("{epic_url}/chat"),
        json!(null),
    );
    assert!(chat
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["text"] == "Every card in this epic is done."));
}

#[test]
fn the_session_limit_while_planning_is_a_wait_not_an_error() {
    let e = setup("[autopilot]\nqueue = true\nplan = true");
    std::fs::write(e.root.join("session"), "").unwrap();
    let id = new_card(&e.app, "backlog");
    let url = format!("/api/tasks/{id}");
    e.app.tick().unwrap();
    let t = drive(&e.app, &url, |t| t["planning"] == false);

    // Still in Backlog, with no error, so autopilot plans it again.
    assert_eq!(t["column"], "backlog", "{t}");
    assert!(t["error"].is_null(), "{t}");
    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["hold"]["kind"], "usage_limit", "{s}");
    let until = s["hold"]["until"].as_u64().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(
        until > now && until <= now + 86_400_000 + 60_000,
        "waits for the next midnight in São Paulo: {until}"
    );
    assert_eq!(e.app.tick().unwrap(), 0, "paused");
    assert_eq!(
        call(&e.app, Method::Get, &url, json!(null))["planning"],
        false
    );

    // After the reset (here: resume) the planner runs again and queues it.
    call(&e.app, Method::Post, "/api/status/resume", json!(null));
    let t = drive(&e.app, &url, |t| t["column"] != "backlog");
    assert_eq!(t["title"], "Make done.txt say fixed");
}

#[test]
fn a_standing_goal_fires_on_schedule_and_refills_the_backlog() {
    const GOAL: &str = "Add more tests for the eval suite";
    let e = setup(&format!(
        "[autopilot]\nqueue = true\ngoal = \"{GOAL}\"\ngoal_every_minutes = 1"
    ));

    // The first tick creates the goal session, but the interval has not
    // elapsed yet, so it does not fire.
    e.app.tick().unwrap();
    let sessions = call(&e.app, Method::Get, "/api/projects/p/sessions", json!(null));
    let sessions = sessions.as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let sid = sessions[0]["id"].as_str().unwrap().to_string();
    assert_eq!(sessions[0]["busy"], false);
    e.app.tick().unwrap();
    assert_eq!(
        call(&e.app, Method::Get, "/api/projects/p/sessions", json!(null))
            .as_array()
            .unwrap()
            .len(),
        1,
        "still just the one goal session"
    );

    // Wind the clock back: the goal is overdue, so the next tick fires it.
    rewind(&e.repo, &sid, 2 * 60_000);
    e.app.tick().unwrap();
    let detail = wait_scheduled_runs(&e.app, &sid, 1);
    assert!(
        detail["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["text"] == "On it."),
        "{detail}"
    );
    let tasks = call(&e.app, Method::Get, "/api/tasks?project=p", json!(null));
    assert_eq!(tasks.as_array().unwrap().len(), 1, "{tasks}");
    assert_eq!(tasks[0]["title"], GOAL, "{tasks}");
    assert_eq!(tasks[0]["column"], "backlog");

    // Ticking right away does not fire it a second time.
    e.app.tick().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    e.app.tick().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        scheduled_runs(&e.app, &sid)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["text"] == "Running the standing goal.")
            .count(),
        1,
        "not due again yet"
    );

    // After another interval, it fires once more.
    rewind(&e.repo, &sid, 2 * 60_000);
    e.app.tick().unwrap();
    wait_scheduled_runs(&e.app, &sid, 2);
    let tasks = call(&e.app, Method::Get, "/api/tasks?project=p", json!(null));
    assert_eq!(tasks.as_array().unwrap().len(), 2, "{tasks}");
}

/// A card approved for autopilot merge whose branch now conflicts with the
/// base: instead of rotting in Review, it is sent back to Ready with
/// feedback asking the agent to rebase, and the attempt is counted.
#[test]
fn a_merge_conflict_requeues_the_card_for_a_rebase() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nland = \"merge\"");
    std::fs::write(e.repo.join("done.txt"), "orig\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm orig");

    git(&e.repo, "git checkout -qb harn/conflict");
    std::fs::write(e.repo.join("done.txt"), "branch\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm branch");
    git(&e.repo, "git checkout -q main");
    std::fs::write(e.repo.join("done.txt"), "main\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm main-change");

    let board = Board::open(&e.repo);
    let mut t = Task::new("p", "conflicting card", "", Column::Review, 1.0);
    t.branch = Some("harn/conflict".into());
    // In the past: due for an automatic retry on the very first tick.
    t.land_retry_at = Some(1);
    board.save(&mut t).unwrap();
    let url = format!("/api/tasks/{}", t.id);

    // Requeued for a rebase, then (since nothing but harn drives it) picked
    // up again right away: a fresh run, this time against the real conflict,
    // so it lands after all.
    let out = drive(&e.app, &url, |v| v["column"] == "done");
    assert_ne!(
        out["branch"], "harn/conflict",
        "the old, still-conflicting branch was abandoned"
    );

    // The card is Done before autopilot posts its note: wait for the note.
    let deadline = Instant::now() + Duration::from_secs(30);
    let chat = loop {
        let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
        let posted = chat.as_array().unwrap().iter().any(|c| {
            c["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Autopilot merged it"))
        });
        if posted || Instant::now() > deadline {
            break chat;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let texts: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("Conflicts with main")
            && t.contains("sent back to rebase (attempt 1/5)")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.starts_with("Autopilot merged it")),
        "{texts:?}"
    );
    assert_eq!(git(&e.repo, "cat done.txt"), "fixed");
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A transient merge failure (here: the branch is gone) is not the card's
/// fault either: it is retried with backoff, left in Review, instead of
/// being sent back to the agent like a real conflict.
#[test]
fn a_transient_land_failure_retries_with_backoff() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nland = \"merge\"");
    let board = Board::open(&e.repo);
    let mut t = Task::new("p", "branch disappeared", "", Column::Review, 1.0);
    // No branch at all: `try_land` bails with a plain message, not a
    // `LandError::Conflict`, so this is the transient path.
    t.land_retry_at = Some(1);
    board.save(&mut t).unwrap();
    let url = format!("/api/tasks/{}", t.id);

    let out = drive(&e.app, &url, |v| v["landAttempts"] == 1);
    assert_eq!(out["column"], "review", "stays put, no person needed yet");
    let retry_at = out["landRetryAt"].as_u64().expect("a retry is scheduled");
    assert!(retry_at > now_ms(), "the retry is in the future");

    let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
    let texts: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Could not merge it") && t.contains("attempt 1/5")),
        "{texts:?}"
    );
}

/// After enough failed transient retries, autopilot stops trying and leaves
/// the card for a person instead of retrying forever.
#[test]
fn autopilot_gives_up_after_too_many_land_retries() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nland = \"merge\"");
    let board = Board::open(&e.repo);
    let mut t = Task::new("p", "branch disappeared", "", Column::Review, 1.0);
    t.land_attempts = 5; // already at the cap
    t.land_retry_at = Some(1);
    board.save(&mut t).unwrap();
    let url = format!("/api/tasks/{}", t.id);

    let out = drive(&e.app, &url, |v| v["landAttempts"] == 6);
    assert_eq!(out["column"], "review", "left for a person");
    assert!(out["landRetryAt"].is_null(), "stops retrying on its own");

    let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
    let texts: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("could not merge it after 5 attempts")
                && t.contains("waits in Review")),
        "{texts:?}"
    );
}

/// Same cap, for the rebase-requeue path: after enough conflicting rebases,
/// autopilot stops sending the card back and leaves it in Review instead.
#[test]
fn autopilot_gives_up_after_too_many_rebase_requeues() {
    let e = setup("[review]\nenabled = true\n[autopilot]\nland = \"merge\"");
    std::fs::write(e.repo.join("done.txt"), "orig\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm orig");
    git(&e.repo, "git checkout -qb harn/conflict");
    std::fs::write(e.repo.join("done.txt"), "branch\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm branch");
    git(&e.repo, "git checkout -q main");
    std::fs::write(e.repo.join("done.txt"), "main\n").unwrap();
    git(&e.repo, "git add -A && git commit -qm main-change");

    let board = Board::open(&e.repo);
    let mut t = Task::new("p", "conflicting card", "", Column::Review, 1.0);
    t.branch = Some("harn/conflict".into());
    t.land_attempts = 5; // already at the cap
    t.land_retry_at = Some(1);
    board.save(&mut t).unwrap();
    let url = format!("/api/tasks/{}", t.id);

    let out = drive(&e.app, &url, |v| v["landAttempts"] == 6);
    assert_eq!(
        out["column"], "review",
        "left in review for a person, not requeued again"
    );
    assert!(out["feedback"].is_null(), "no new feedback was sent");

    let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
    let texts: Vec<&str> = chat
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Still conflicts with main")
                && t.contains("after 5 automatic rebases")),
        "{texts:?}"
    );
}

/// Near the usage limit, autopilot finishes a card already in flight (a
/// branch with a change request pending) and holds a fresh card and a
/// backlog card back; once the limit eases, both run as normal. Driven
/// through the manual override rather than a real `rate_limit_event`: see
/// the per-kind tracking tests in `agent.rs` and the threshold/reset-floor
/// tests in `finish.rs` for the event-parsing side of this.
#[test]
fn near_the_limit_finishes_in_flight_work_and_holds_fresh_cards_back() {
    let e = setup("[autopilot]\nqueue = true\nplan = true");

    // A second registered project: the override forces finish mode on for both.
    let other = e.root.join("other");
    std::fs::create_dir(&other).unwrap();
    git(
        &other,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
         && git config commit.gpgsign false && echo x > f && git add -A && git commit -qm init",
    );
    let added = call(
        &e.app,
        Method::Post,
        "/api/projects",
        json!({ "path": other, "name": "other" }),
    );
    let second_id = added["id"].as_str().unwrap().to_string();
    let first_id = call(&e.app, Method::Get, "/api/projects", json!(null))
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .find(|id| *id != second_id)
        .unwrap();

    // A card already in flight: it has a branch, and a change request
    // waiting for the next run (tier 1).
    std::fs::write(e.root.join("broken"), "").unwrap();
    let feedback_id = new_card(&e.app, "ready");
    let feedback_url = format!("/api/tasks/{feedback_id}");
    drive(&e.app, &feedback_url, |t| t["column"] == "failed");
    std::fs::remove_file(e.root.join("broken")).unwrap();
    call(
        &e.app,
        Method::Post,
        &format!("{feedback_url}/chat"),
        json!({ "text": "please also handle the edge case" }),
    );
    let t = call(&e.app, Method::Get, &feedback_url, json!(null));
    assert_eq!(t["column"], "ready", "{t}");
    assert_eq!(t["feedback"], "please also handle the edge case");

    // A fresh Ready card with no branch yet, and an unplanned backlog card.
    let fresh_id = new_card(&e.app, "ready");
    let fresh_url = format!("/api/tasks/{fresh_id}");
    let backlog_id = new_card(&e.app, "backlog");
    let backlog_url = format!("/api/tasks/{backlog_id}");

    // The usage-limit windows (`agent::rate_limits`) are process-global, so
    // asserting on them here would be at the mercy of every other test in
    // this binary that also reports a usage-limit event. The manual
    // override drives the same `App::finish_active` decision deterministically.
    e.app.set_finish_override(Some(true));

    assert_eq!(
        e.app.tick().unwrap(),
        1,
        "only the in-flight card starts; the fresh one has no branch yet"
    );
    idle(&e.app);

    let fresh = call(&e.app, Method::Get, &fresh_url, json!(null));
    assert_eq!(
        fresh["column"], "ready",
        "held back with no branch: {fresh}"
    );
    let backlog = call(&e.app, Method::Get, &backlog_url, json!(null));
    assert_eq!(backlog["column"], "backlog");
    assert_eq!(
        backlog["planning"], false,
        "not planned while finishing: {backlog}"
    );
    let finished = call(&e.app, Method::Get, &feedback_url, json!(null));
    assert_eq!(finished["column"], "review", "{finished}");

    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert_eq!(s["finishMode"]["kind"], "finish_mode", "{s}");
    let mut listed: Vec<&str> = s["finishMode"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    listed.sort();
    let mut both = vec![first_id.as_str(), second_id.as_str()];
    both.sort();
    assert_eq!(listed, both, "{s}");

    // The limit eases: back to automatic (no window is currently near it).
    e.app.set_finish_override(None);

    let s = call(&e.app, Method::Get, "/api/status", json!(null));
    assert!(s["finishMode"].is_null(), "{s}");

    let fresh = drive(&e.app, &fresh_url, |t| t["column"] == "review");
    assert_eq!(fresh["column"], "review");
    let backlog = drive(&e.app, &backlog_url, |t| t["column"] == "review");
    assert_eq!(
        backlog["column"], "review",
        "planned, run and landed in review once finish mode lifted"
    );
}

/// Without any `checks`, a passed and approved card never merges on its own:
/// it stays in Review with a note saying why. A person can still merge it.
#[test]
fn without_checks_autopilot_leaves_the_card_in_review() {
    let e = setup_with(
        "checks = []\n",
        "[review]\nenabled = true\n[autopilot]\nqueue = true\nland = \"merge\"",
    );
    let id = new_card(&e.app, "ready");
    let url = format!("/api/tasks/{id}");
    drive(&e.app, &url, |t| t["column"] == "review");
    idle(&e.app);
    let deadline = Instant::now() + Duration::from_secs(30);
    let texts = loop {
        let chat = call(&e.app, Method::Get, &format!("{url}/chat"), json!(null));
        let texts: Vec<String> = chat
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["text"].as_str().unwrap().to_string())
            .collect();
        if texts
            .iter()
            .any(|t| t.starts_with("No checks are configured"))
            || Instant::now() > deadline
        {
            break texts;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        texts.iter().any(|t| t == "No checks are configured, so autopilot will not merge this. Add checks in harn.toml or accept the proposal in Config."),
        "{texts:?}"
    );
    let t = call(&e.app, Method::Get, &url, json!(null));
    assert_eq!(t["column"], "review", "{t}");
    call(&e.app, Method::Post, &format!("{url}/merge"), json!(null));
    assert_eq!(git(&e.repo, "cat done.txt"), "fixed");
}
