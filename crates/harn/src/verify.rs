//! Verification: start the app in the card's worktree, have a read-only
//! verifier agent walk the acceptance criteria against it, and always kill
//! the app's whole process group afterwards. The same verifier runs a short
//! smoke check against a deployed URL.

use std::collections::BTreeMap;
use std::fs::File;
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent::{self, ToolCall, Usage};
use crate::config::{Config, VerifyConfig};

pub const VERIFY_MARKER: &str = "VERIFY:";

/// One acceptance criterion and how the app did against it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Criterion {
    pub criterion: String,
    pub pass: bool,
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub screenshots: Vec<String>,
}

fn unreadable(why: &str) -> Vec<Criterion> {
    vec![Criterion {
        criterion: "verifier result".into(),
        pass: false,
        evidence: why.into(),
        screenshots: Vec::new(),
    }]
}

/// Reads `VERIFY: {"results": [...]}` from the verifier's final message (the
/// last marker wins). Anything unreadable is one failed criterion.
pub fn parse_results(text: &str) -> Vec<Criterion> {
    #[derive(Deserialize)]
    struct V {
        results: Vec<Criterion>,
    }
    if !text.contains(VERIFY_MARKER) {
        return unreadable("the verifier's answer has no VERIFY: line");
    }
    match crate::planner::parse_marked::<V>(text, VERIFY_MARKER) {
        Some(v) if !v.results.is_empty() => v.results,
        Some(_) => unreadable("the VERIFY: line has no results"),
        None => unreadable("the VERIFY: line is not valid JSON"),
    }
}

/// A free TCP port on localhost.
pub fn free_port() -> Result<u16> {
    let l = TcpListener::bind("127.0.0.1:0").context("no free port")?;
    Ok(l.local_addr()?.port())
}

fn subst(s: &str, port: u16) -> String {
    s.replace("{port}", &port.to_string())
}

/// The app's process: `sh -c start` in its own process group, output in a
/// file. Dropping it kills the whole group.
pub struct App {
    child: Child,
    out: PathBuf,
    killed: bool,
    /// Secret values hidden from the output the app wrote.
    secrets: Vec<String>,
}

impl App {
    /// `env` is passed to the app (and only to it) on top of `PORT`.
    pub fn start(
        dir: &Path,
        cmd: &str,
        port: u16,
        out: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let file = File::create(out).with_context(|| out.display().to_string())?;
        let child = Command::new("sh")
            .args(["-c", cmd])
            .current_dir(dir)
            .envs(env)
            .env("PORT", port.to_string())
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file)
            .spawn()
            .context("could not start `sh`")?;
        Ok(Self {
            child,
            out: out.to_path_buf(),
            killed: false,
            secrets: env.values().cloned().collect(),
        })
    }

    /// The last 4 KB the app wrote.
    pub fn output_tail(&self) -> String {
        let bytes = std::fs::read(&self.out).unwrap_or_default();
        let from = bytes.len().saturating_sub(4096);
        crate::secrets::redact(
            String::from_utf8_lossy(&bytes[from..]).trim(),
            &self.secrets,
        )
    }

    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    pub fn kill(&mut self) {
        if self.killed {
            return;
        }
        self.killed = true;
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
        crate::secrets::redact_file(&self.out, &self.secrets);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.kill();
    }
}

/// True when `url` answers with anything but a server error.
fn answers(url: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    agent
        .get(url)
        .call()
        .is_ok_and(|r| r.status().as_u16() < 500)
}

/// Polls `url` until it answers, the app exits or `timeout` passes. The error
/// says why and carries the app's last output.
pub fn wait_ready(
    mut app: Option<&mut App>,
    url: &str,
    timeout: Duration,
    interval: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if answers(url) {
            return Ok(());
        }
        let tail = |a: &Option<&mut App>| {
            a.as_ref()
                .map(|a| format!("\nLast output of `start`:\n{}", a.output_tail()))
                .unwrap_or_default()
        };
        if let Some(a) = app.as_deref_mut() {
            if a.exited() {
                return Err(format!(
                    "the app exited before {url} answered{}",
                    tail(&app)
                ));
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "the app never became ready: {url} did not answer within {}s{}",
                timeout.as_secs(),
                tail(&app)
            ));
        }
        std::thread::sleep(interval.min(left));
    }
}

/// How a verification went.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub url: String,
    /// Set when the app never became ready.
    pub error: Option<String>,
    pub results: Vec<Criterion>,
    pub cost_usd: f64,
    pub usage: Usage,
    pub tools: Vec<ToolCall>,
    pub shots: PathBuf,
}

impl Outcome {
    pub fn passed(&self) -> bool {
        self.error.is_none() && !self.results.is_empty() && self.results.iter().all(|r| r.pass)
    }

    /// One line for a card note or an error field.
    pub fn summary(&self) -> String {
        if let Some(e) = &self.error {
            return e.clone();
        }
        let bad: Vec<String> = self
            .results
            .iter()
            .filter(|r| !r.pass)
            .map(|r| format!("{}: {}", r.criterion, r.evidence))
            .collect();
        if bad.is_empty() {
            format!(
                "{} of {} checks passed",
                self.results.len(),
                self.results.len()
            )
        } else {
            format!(
                "{} of {} failed: {}",
                bad.len(),
                self.results.len(),
                bad.join("; ")
            )
        }
    }

    /// The `verify` run-log event fields.
    pub fn event(&self) -> Value {
        json!({
            "url": self.url,
            "passed": self.passed(),
            "error": self.error,
            "results": self.results,
            "screenshots_dir": self.shots,
            "cost_usd": self.cost_usd,
        })
    }
}

/// What goes back to the implementer when verification failed.
pub fn feedback_prompt(o: &Outcome) -> String {
    if let Some(e) = &o.error {
        return format!(
            "The checks passed, but the app could not be verified. Fix it so the app starts \
             and answers, then stop.\n\n{e}"
        );
    }
    let list: String = o
        .results
        .iter()
        .filter(|r| !r.pass)
        .map(|r| format!("- {}: {}\n", r.criterion, r.evidence))
        .collect();
    format!(
        "The checks passed, but running the app showed acceptance criteria that fail. \
         Fix each, then stop.\n\n{list}"
    )
}

fn system_prompt(cfg: &Config, task: Option<&str>, url: &str, shots: &Path) -> String {
    let role = cfg
        .role
        .as_ref()
        .map(|r| r.prompt.trim().to_string())
        .unwrap_or_default();
    let job = match task {
        Some(t) => format!(
            "Walk every acceptance criterion of this card against the running app and report \
             one result per criterion.\n\nCard:\n{t}\n"
        ),
        None => "This is a smoke check of a deployed app, with no criteria: confirm that the \
                 URL loads and shows no obvious errors. Report one result per thing you \
                 checked.\n"
            .to_string(),
    };
    format!(
        "{role}\n\nThe app is at {url}.\n{job}\nSave screenshots in {} and list their paths \
         in a \"screenshots\" array of the result. End with the line `{VERIFY_MARKER}` \
         followed by JSON {{\"results\": [{{\"criterion\": \"...\", \"pass\": true, \
         \"evidence\": \"...\"}}]}}.",
        shots.display()
    )
}

/// Runs the verifier agent once and reads its criteria.
fn ask(
    dir: &Path,
    cfg: &Config,
    system: &str,
    shots: &Path,
    on_feed: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    let req = agent::Request {
        prompt: "Verify the running app.",
        system,
        resume: None,
        approver: None,
    };
    let res = agent::run(dir, &cfg.agent, &req, on_feed)?;
    let mut results = if res.is_error {
        unreadable(&format!("verifier error: {}", res.result))
    } else {
        parse_results(&res.result)
    };
    for r in &mut results {
        for s in &mut r.screenshots {
            if Path::new(s.as_str()).is_relative() {
                *s = shots.join(&*s).display().to_string();
            }
        }
    }
    Ok(Outcome {
        results,
        cost_usd: res.total_cost_usd,
        usage: res.usage,
        tools: res.tools,
        shots: shots.to_path_buf(),
        ..Outcome::default()
    })
}

/// Starts the app, waits for it, has the verifier walk the card's criteria
/// and kills the app's process group, whatever happens. `cfg` is the config
/// with the verifier profile applied; `env` goes to the start command only.
pub fn verify(
    dir: &Path,
    cfg: &Config,
    v: &VerifyConfig,
    task: &str,
    shots: &Path,
    env: &BTreeMap<String, String>,
    on_feed: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    std::fs::create_dir_all(shots).with_context(|| shots.display().to_string())?;
    let port = free_port()?;
    let url = subst(v.url.as_deref().unwrap_or("http://127.0.0.1:{port}/"), port);
    let mut app = match &v.start {
        Some(cmd) => Some(App::start(
            dir,
            &subst(cmd, port),
            port,
            &shots.join("server.log"),
            env,
        )?),
        None => None,
    };
    let ready = wait_ready(
        app.as_mut(),
        &url,
        Duration::from_secs(v.ready_timeout_seconds),
        Duration::from_millis(250),
    );
    if let Err(error) = ready {
        return Ok(Outcome {
            url,
            error: Some(error),
            shots: shots.to_path_buf(),
            ..Outcome::default()
        });
    }
    // `app` is dropped, and its group killed, on every path from here.
    let system = system_prompt(cfg, Some(task), &url, shots);
    let mut out = ask(dir, cfg, &system, shots, on_feed)?;
    out.url = url;
    Ok(out)
}

/// A short smoke check of a deployed `url`: no criteria, no app to start.
pub fn smoke(
    dir: &Path,
    cfg: &Config,
    url: &str,
    shots: &Path,
    on_feed: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    std::fs::create_dir_all(shots).with_context(|| shots.display().to_string())?;
    let system = system_prompt(cfg, None, url, shots);
    let mut out = ask(dir, cfg, &system, shots, on_feed)?;
    out.url = url.to_string();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn have_python() -> bool {
        Command::new("python3").arg("--version").output().is_ok()
    }

    const SERVER: &str = "python3 -m http.server {port} --bind 127.0.0.1";

    /// A config whose agent is a script answering `text` as its final result.
    fn fake(dir: &Path, text: &str) -> Config {
        let script = dir.join("fake-agent");
        let result = json!({
            "type": "result", "is_error": false, "result": text,
            "session_id": "s", "num_turns": 1, "total_cost_usd": 0.02,
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        std::fs::write(&script, format!("#!/bin/sh\necho '{result}'\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cfg = Config::default();
        cfg.agent.command = script.display().to_string();
        cfg.for_agent("verifier").unwrap()
    }

    fn alive(pid: &str) -> bool {
        Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn gone_soon(pid: &str) -> bool {
        for _ in 0..40 {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn parses_the_last_verify_line() {
        let t = "notes\nVERIFY: {\"results\": [{\"criterion\": \"a\", \"pass\": false, \"evidence\": \"x\"}]}\n\
                 VERIFY: {\"results\": [{\"criterion\": \"a\", \"pass\": true, \"evidence\": \"y\", \"screenshots\": [\"a.png\"]}]}\nbye";
        let r = parse_results(t);
        assert_eq!(r.len(), 1);
        assert!(r[0].pass && r[0].evidence == "y" && r[0].screenshots == ["a.png"]);
    }

    #[test]
    fn evidence_that_quotes_the_marker_does_not_hide_the_results() {
        let t = "VERIFY: {\"results\": [{\"criterion\": \"a\", \"pass\": true, \
                 \"evidence\": \"the page shows VERIFY: {ok}\"}]}";
        let r = parse_results(t);
        assert_eq!(r.len(), 1);
        assert!(r[0].pass);
    }

    #[test]
    fn an_unreadable_result_is_a_failure() {
        for t in [
            "all good",
            "VERIFY: nope",
            "VERIFY: {\"results\": []}",
            "VERIFY: {\"results\": [{\"criterion\": 1}]}",
        ] {
            let r = parse_results(t);
            assert_eq!(r.len(), 1, "{t}");
            assert!(!r[0].pass, "{t}");
        }
    }

    #[test]
    fn the_app_gets_the_secrets_and_its_output_hides_them() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out.log");
        let env = BTreeMap::from([("DB_PASS".to_string(), "hunter2-value".to_string())]);
        let mut app = App::start(t.path(), "echo pw=$DB_PASS", 1, &out, &env).unwrap();
        for _ in 0..100 {
            if !app.output_tail().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(app.output_tail(), "pw=[redacted]");
        app.kill();
        assert!(!std::fs::read_to_string(&out).unwrap().contains("hunter2"));
    }

    #[test]
    fn port_placeholders_are_replaced() {
        assert_eq!(
            subst("run {port} http://h:{port}", 81),
            "run 81 http://h:81"
        );
        let a = free_port().unwrap();
        assert!(a > 0);
    }

    #[test]
    fn the_app_gets_ready_and_is_killed_with_its_group() {
        if !have_python() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let port = free_port().unwrap();
        let pidfile = t.path().join("pid");
        // The server is a grandchild of `sh`, so only a group kill reaches it.
        let cmd = format!(
            "{} & echo $! > {}; wait",
            subst(SERVER, port),
            pidfile.display()
        );
        let mut app = App::start(
            t.path(),
            &cmd,
            port,
            &t.path().join("out.log"),
            &BTreeMap::new(),
        )
        .unwrap();
        let url = format!("http://127.0.0.1:{port}/");
        wait_ready(
            Some(&mut app),
            &url,
            Duration::from_secs(20),
            Duration::from_millis(100),
        )
        .unwrap();
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        assert!(alive(&pid));
        drop(app);
        assert!(gone_soon(&pid), "the server outlived the app");
    }

    #[test]
    fn an_app_that_never_answers_times_out_and_is_killed() {
        let t = tempfile::tempdir().unwrap();
        let port = free_port().unwrap();
        let pidfile = t.path().join("pid");
        let cmd = format!(
            "echo booting; sleep 30 & echo $! > {}; wait",
            pidfile.display()
        );
        let mut app = App::start(
            t.path(),
            &cmd,
            port,
            &t.path().join("out.log"),
            &BTreeMap::new(),
        )
        .unwrap();
        let err = wait_ready(
            Some(&mut app),
            &format!("http://127.0.0.1:{port}/"),
            Duration::from_millis(600),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(
            err.contains("never became ready") && err.contains("booting"),
            "{err}"
        );
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        drop(app);
        assert!(gone_soon(&pid));
    }

    #[test]
    fn an_app_that_exits_is_reported_with_its_output() {
        let t = tempfile::tempdir().unwrap();
        let port = free_port().unwrap();
        let mut app = App::start(
            t.path(),
            "echo boom >&2; exit 3",
            port,
            &t.path().join("out.log"),
            &BTreeMap::new(),
        )
        .unwrap();
        let err = wait_ready(
            Some(&mut app),
            &format!("http://127.0.0.1:{port}/"),
            Duration::from_secs(20),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(err.contains("exited") && err.contains("boom"), "{err}");
    }

    #[test]
    fn verify_reports_not_ready_without_calling_the_agent() {
        let t = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.agent.command = "/nonexistent/agent".into();
        let cfg = cfg.for_agent("verifier").unwrap();
        let v = VerifyConfig {
            start: Some("echo nope; exit 1".into()),
            ..VerifyConfig::default()
        };
        let o = verify(
            t.path(),
            &cfg,
            &v,
            "task",
            &t.path().join("s"),
            &BTreeMap::new(),
            &mut |_| {},
        )
        .unwrap();
        assert!(!o.passed());
        assert!(o.error.as_deref().unwrap().contains("nope"));
        assert!(feedback_prompt(&o).contains("nope"));
    }

    #[test]
    fn verify_kills_the_app_when_the_verifier_errors() {
        if !have_python() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.agent.command = "/nonexistent/agent".into();
        let cfg = cfg.for_agent("verifier").unwrap();
        let pidfile = t.path().join("pid");
        let v = VerifyConfig {
            start: Some(format!(
                "{} & echo $! > {}; wait",
                SERVER,
                pidfile.display()
            )),
            ready_timeout_seconds: 20,
            ..VerifyConfig::default()
        };
        let r = verify(
            t.path(),
            &cfg,
            &v,
            "task",
            &t.path().join("s"),
            &BTreeMap::new(),
            &mut |_| {},
        );
        assert!(r.is_err());
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        assert!(gone_soon(&pid), "the server outlived a verifier error");
    }

    #[test]
    fn verify_walks_the_criteria_against_the_app() {
        if !have_python() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = fake(
            t.path(),
            "VERIFY: {\"results\": [{\"criterion\": \"home\", \"pass\": false, \"evidence\": \"blank\", \"screenshots\": [\"home.png\"]}]}",
        );
        let v = VerifyConfig {
            start: Some(SERVER.into()),
            ready_timeout_seconds: 20,
            ..VerifyConfig::default()
        };
        let shots = t.path().join("shots");
        let o = verify(
            t.path(),
            &cfg,
            &v,
            "do it",
            &shots,
            &BTreeMap::new(),
            &mut |_| {},
        )
        .unwrap();
        assert!(!o.passed());
        assert!((o.cost_usd - 0.02).abs() < 1e-9);
        assert!(o.results[0].screenshots[0].starts_with(shots.to_str().unwrap()));
        assert!(feedback_prompt(&o).contains("home: blank"));
        assert_eq!(o.event()["passed"], false);
    }

    #[test]
    fn smoke_has_no_criteria_and_only_the_url() {
        let t = tempfile::tempdir().unwrap();
        let cfg = fake(
            t.path(),
            "VERIFY: {\"results\": [{\"criterion\": \"loads\", \"pass\": true, \"evidence\": \"200\"}]}",
        );
        let o = smoke(
            t.path(),
            &cfg,
            "https://example.test/",
            &t.path().join("s"),
            &mut |_| {},
        )
        .unwrap();
        assert!(o.passed());
        assert_eq!(o.url, "https://example.test/");
        let p = system_prompt(&cfg, None, "https://example.test/", t.path());
        assert!(p.contains("smoke check") && !p.contains("Card:"));
    }
}
