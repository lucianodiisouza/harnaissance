//! The deploy stage: the project's own shell command, an optional health
//! check and an optional rollback, with a per-project log and held state.
//!
//! Health checks shell out to `curl -fsS` (there is no TLS client in harn),
//! so `curl` must be on the PATH when `health_url` is set. Everything lives
//! under `<repo>/.harn/deploys/`: one `<start-ms>.log` per deploy and
//! `state.json` with the hold and the last outcome.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::Deploy;

/// How the last deploy ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Last {
    pub started: u64,
    pub ended: u64,
    pub ok: bool,
    pub reason: Option<String>,
    pub rolled_back: bool,
    /// Short commit that was deployed.
    pub sha: Option<String>,
    /// The card that triggered it, if any.
    pub card: Option<String>,
    /// File name under the deploys directory.
    pub log: String,
}

/// Persistent per-project deploy state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    /// Set by a failed deploy; blocks every start until cleared.
    pub held: bool,
    pub last: Option<Last>,
}

pub fn dir(root: &Path) -> PathBuf {
    root.join(crate::git::HARN_DIR).join("deploys")
}

pub fn load_state(root: &Path) -> State {
    std::fs::read_to_string(dir(root).join("state.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_state(root: &Path, state: &State) -> Result<()> {
    std::fs::create_dir_all(dir(root))?;
    std::fs::write(
        dir(root).join("state.json"),
        serde_json::to_string_pretty(state)?,
    )?;
    Ok(())
}

/// The last 64 KB of a deploy log, or empty when there is none.
pub fn read_log(root: &Path, name: &str) -> String {
    if name.contains('/') || name.contains("..") {
        return String::new();
    }
    let Ok(bytes) = std::fs::read(dir(root).join(name)) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(64 * 1024);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

fn now_ms() -> u64 {
    crate::runlog::now_ms() as u64
}

fn note(log: &mut File, msg: &str) {
    let _ = writeln!(log, "[{}] {msg}", now_ms());
}

/// Runs `cmd` through `sh -c` in `root`, output appended to `log`. The whole
/// process group is killed once `deadline` passes.
fn shell(
    root: &Path,
    cmd: &str,
    env: &BTreeMap<String, String>,
    log: &File,
    deadline: Instant,
) -> Result<(), String> {
    let mut child = Command::new("sh")
        .args(["-c", cmd])
        .envs(env)
        .current_dir(root)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log.try_clone().map_err(|e| e.to_string())?)
        .spawn()
        .map_err(|e| format!("could not start `sh`: {e}"))?;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => {
                return Err(match s.code() {
                    Some(c) => format!("command exited with status {c}"),
                    None => "command was killed by a signal".into(),
                })
            }
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .status();
            let _ = child.kill();
            let _ = child.wait();
            return Err("timed out".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Polls `url` with `curl -fsS` until it answers 2xx or `deadline` passes.
fn health(
    url: &str,
    env: &BTreeMap<String, String>,
    log: &mut File,
    interval: Duration,
    deadline: Instant,
) -> Result<(), String> {
    loop {
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let ok = Command::new("curl")
            .args(["-fsS", "-m", "5", "-o", "/dev/null", url])
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            note(log, &format!("health check {url}: ok"));
            return Ok(());
        }
        note(log, &format!("health check {url}: not 2xx yet"));
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("health check never answered 2xx".into());
        }
        std::thread::sleep(interval.min(left));
    }
}

/// Runs the deploy to the end and returns how it went; the caller saves the
/// state. A failure runs `rollback` when set. `env` is the stage's secrets
/// (or why they could not be had, which fails the deploy); the command, the
/// rollback and the health check get them as env vars, and every value is
/// replaced by `[redacted]` in the log and the reason.
pub fn execute(
    root: &Path,
    d: &Deploy,
    timeout: Duration,
    interval: Duration,
    card: Option<&str>,
    env: Result<BTreeMap<String, String>, String>,
) -> Last {
    let started = now_ms();
    let name = format!("{started}.log");
    let sha = crate::git::git(root, &["rev-parse", "--short=10", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string());
    let mut last = Last {
        started,
        ended: started,
        ok: false,
        reason: None,
        rolled_back: false,
        sha,
        card: card.map(str::to_string),
        log: name.clone(),
    };
    let opened = std::fs::create_dir_all(dir(root)).and_then(|_| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir(root).join(&name))
    });
    let mut log = match opened {
        Ok(f) => f,
        Err(e) => {
            last.reason = Some(format!("cannot write the deploy log: {e}"));
            return last;
        }
    };
    let Some(cmd) = d.command.as_deref() else {
        last.reason = Some("no deploy command".into());
        return last;
    };
    let env = match env {
        Ok(e) => e,
        Err(reason) => {
            note(&mut log, &format!("deploy failed: {reason}"));
            last.reason = Some(reason);
            last.ended = now_ms();
            return last;
        }
    };
    let values: Vec<String> = env.values().cloned().collect();
    let log_path = dir(root).join(&name);
    let scrub = || crate::secrets::redact_file(&log_path, &values);
    let deadline = Instant::now() + timeout;
    note(&mut log, &format!("deploy started: {cmd}"));
    let mut result = shell(root, cmd, &env, &log, deadline);
    scrub();
    if result.is_ok() {
        if let Some(url) = d.health_url.as_deref() {
            result = health(url, &env, &mut log, interval, deadline);
            scrub();
        }
    }
    match result {
        Ok(()) => {
            last.ok = true;
            note(&mut log, "deploy succeeded");
        }
        Err(reason) => {
            note(&mut log, &format!("deploy failed: {reason}"));
            if let Some(rb) = d.rollback.as_deref() {
                note(&mut log, &format!("rolling back: {rb}"));
                let rolled = shell(root, rb, &env, &log, Instant::now() + timeout);
                scrub();
                match rolled {
                    Ok(()) => {
                        last.rolled_back = true;
                        note(&mut log, "rollback succeeded");
                    }
                    Err(e) => note(&mut log, &format!("rollback failed: {e}")),
                }
            }
            last.reason = Some(crate::secrets::redact(&reason, &values));
        }
    }
    last.ended = now_ms();
    note(&mut log, &format!("ended ok={}", last.ok));
    scrub();
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(50);

    fn d(cmd: &str) -> Deploy {
        Deploy {
            command: Some(cmd.into()),
            ..Deploy::default()
        }
    }

    fn run(root: &Path, d: &Deploy, secs: u64) -> Last {
        execute(
            root,
            d,
            Duration::from_secs(secs),
            TICK,
            Some("c1"),
            Ok(BTreeMap::new()),
        )
    }

    #[test]
    fn success_logs_and_reports_ok() {
        let t = tempfile::tempdir().unwrap();
        let last = run(t.path(), &d("echo shipping"), 10);
        assert!(last.ok);
        assert_eq!(last.card.as_deref(), Some("c1"));
        let log = read_log(t.path(), &last.log);
        assert!(log.contains("shipping") && log.contains("deploy succeeded"));
    }

    #[test]
    fn a_failing_command_rolls_back() {
        let t = tempfile::tempdir().unwrap();
        let mut dep = d("exit 3");
        dep.rollback = Some("echo rolled > back.txt".into());
        let last = run(t.path(), &dep, 10);
        assert!(!last.ok && last.rolled_back);
        assert!(last.reason.unwrap().contains("status 3"));
        assert!(t.path().join("back.txt").exists());
        assert!(read_log(t.path(), &last.log).contains("rollback succeeded"));
    }

    #[test]
    fn a_slow_command_is_killed_at_the_timeout() {
        let t = tempfile::tempdir().unwrap();
        let mut dep = d("sleep 30");
        dep.rollback = Some("touch back.txt".into());
        let start = Instant::now();
        let mut last = execute(
            t.path(),
            &dep,
            Duration::from_millis(300),
            TICK,
            None,
            Ok(BTreeMap::new()),
        );
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(!last.ok && last.rolled_back);
        assert_eq!(last.reason.take().as_deref(), Some("timed out"));
    }

    #[test]
    fn the_health_check_fails_then_passes() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        // A file:// URL answers once the file exists; the command creates it late.
        let flag = t.path().join("up");
        let mut dep = d(&format!("(sleep 0.5; touch {}) &", flag.display()));
        dep.health_url = Some(format!("file://{}", flag.display()));
        let last = run(t.path(), &dep, 20);
        assert!(last.ok, "{:?}", last.reason);
        let log = read_log(t.path(), &last.log);
        assert!(log.contains("not 2xx yet") && log.contains(": ok"));
    }

    #[test]
    fn a_health_check_that_never_passes_fails_the_deploy() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let mut dep = d("true");
        dep.health_url = Some(format!("file://{}/missing", t.path().display()));
        let last = execute(
            t.path(),
            &dep,
            Duration::from_millis(400),
            TICK,
            None,
            Ok(BTreeMap::new()),
        );
        assert!(!last.ok);
        assert!(last.reason.unwrap().contains("health check"));
    }

    #[test]
    fn secrets_reach_the_command_and_never_the_log() {
        let t = tempfile::tempdir().unwrap();
        let env = BTreeMap::from([("DEPLOY_KEY".to_string(), "hunter2-value".to_string())]);
        let dep = d("echo using $DEPLOY_KEY; echo \"$DEPLOY_KEY\" > seen.txt; exit 4");
        let last = execute(t.path(), &dep, Duration::from_secs(10), TICK, None, Ok(env));
        assert_eq!(
            std::fs::read_to_string(t.path().join("seen.txt"))
                .unwrap()
                .trim(),
            "hunter2-value"
        );
        let log = read_log(t.path(), &last.log);
        assert!(
            log.contains("using [redacted]") && !log.contains("hunter2"),
            "{log}"
        );
    }

    #[test]
    fn missing_secrets_fail_the_deploy_without_running_it() {
        let t = tempfile::tempdir().unwrap();
        let dep = d("touch ran");
        let last = execute(
            t.path(),
            &dep,
            Duration::from_secs(10),
            TICK,
            None,
            Err("environment \"staging\" has no stored secrets".into()),
        );
        assert!(!last.ok && !t.path().join("ran").exists());
        assert!(last.reason.unwrap().contains("staging"));
    }

    #[test]
    fn state_round_trips_and_defaults_to_not_held() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(load_state(t.path()), State::default());
        let s = State {
            held: true,
            last: None,
        };
        save_state(t.path(), &s).unwrap();
        assert!(load_state(t.path()).held);
    }
}
