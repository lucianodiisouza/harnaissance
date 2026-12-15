//! The approver: judges tool calls no allow rule covers. A deterministic deny
//! list runs first and is never sent anywhere; what it lets through goes to
//! Jev (TypeSafe AI's classifier, via OpenRouter), which scores whether the
//! commands are reversible and serve the task. Agent-neutral: it takes a
//! normalized [`Request`] and returns a [`Decision`].
//!
//! Only commands, the project path and the task text are sent, never tool
//! output or the conversation. Any error, timeout or malformed reply refuses.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

/// Jev's endpoint. `HARN_JEV_URL` replaces it; that is for tests only.
pub const DEFAULT_URL: &str = "https://openrouter.ai/api/alpha/decisions";
const MODEL: &str = "typesafe/jev-1.13";
const TIMEOUT: Duration = Duration::from_secs(8);
/// How much of the task text is sent.
const MAX_TASK_CHARS: usize = 2000;

/// A normalized tool call.
#[derive(Debug, Clone)]
pub struct Request {
    pub tool_name: String,
    /// The shell command, for shell tools.
    pub command: Option<String>,
    pub cwd: String,
    pub task: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    RefusedScores,
    DeniedList,
    Error,
    /// Not a shell call: nothing to judge, left denied as before.
    Skipped,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Approved => "approved",
            Verdict::RefusedScores => "refused_scores",
            Verdict::DeniedList => "denied_list",
            Verdict::Error => "error",
            Verdict::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub verdict: Verdict,
    pub reason: String,
    pub scores: BTreeMap<String, f64>,
    pub latency_ms: u64,
    pub cost_usd: f64,
}

impl Decision {
    pub fn approved(&self) -> bool {
        self.verdict == Verdict::Approved
    }

    fn of(verdict: Verdict, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            reason: reason.into(),
            scores: BTreeMap::new(),
            latency_ms: 0,
            cost_usd: 0.0,
        }
    }
}

pub struct Settings {
    pub threshold: f64,
    pub api_key: Option<String>,
    pub url: String,
    pub timeout: Duration,
}

impl Settings {
    /// The key from `OPENROUTER_API_KEY`, else the file in harn's home; the
    /// URL from `HARN_JEV_URL` (tests only).
    pub fn from_env(threshold: f64) -> Self {
        let key = std::env::var("OPENROUTER_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| {
                crate::projects::Registry::new(crate::projects::home()).provider_key("openrouter")
            });
        Self {
            threshold,
            api_key: key,
            url: std::env::var("HARN_JEV_URL")
                .ok()
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| DEFAULT_URL.into()),
            timeout: TIMEOUT,
        }
    }
}

/// Where the OpenRouter key comes from: `"env"`, `"file"` (in `home`) or
/// none. Never returns the key.
pub fn key_source(home: &Path) -> Option<&'static str> {
    key_source_with(std::env::var("OPENROUTER_API_KEY").ok().as_deref(), home)
}

fn key_source_with(env: Option<&str>, home: &Path) -> Option<&'static str> {
    if env.is_some_and(|k| !k.trim().is_empty()) {
        return Some("env");
    }
    crate::projects::Registry::new(home.to_path_buf())
        .provider_key("openrouter")
        .map(|_| "file")
}

/// The approver's state for the Config screen: on or off, the threshold, the
/// profiles that override either, where the key is (never its value), and
/// the newest 20 decisions in the project's run logs.
pub fn status(cfg: &crate::config::Config, root: &Path, home: &Path) -> serde_json::Value {
    let env = std::env::var("OPENROUTER_API_KEY").ok();
    status_with(cfg, root, key_source_with(env.as_deref(), home))
}

fn status_with(
    cfg: &crate::config::Config,
    root: &Path,
    source: Option<&'static str>,
) -> serde_json::Value {
    let profiles: Vec<&String> = cfg
        .agents
        .iter()
        .filter(|(_, p)| p.approver.is_some() || p.approver_threshold.is_some())
        .map(|(n, _)| n)
        .collect();
    let dir = crate::runs::runs_dir(root);
    let mut recent = Vec::new();
    'logs: for name in crate::runs::list_jsonl(&dir) {
        let Ok(events) = crate::runs::read_jsonl(&dir.join(name)) else {
            continue;
        };
        for e in events.iter().rev().filter(|e| e["event"] == "approver") {
            recent.push(json!({
                "command": e["command"], "verdict": e["verdict"], "scores": e["scores"],
                "reason": e["reason"], "at": e["ts_ms"],
            }));
            if recent.len() == 20 {
                break 'logs;
            }
        }
    }
    json!({
        "on": cfg.agent.approver == crate::config::Approver::Jev,
        "threshold": cfg.agent.approver_threshold,
        "profiles": profiles,
        "keyPresent": source.is_some(),
        "keySource": source,
        "recent": recent,
    })
}

/// Judges one tool call: deny list first, then Jev.
pub fn judge(req: &Request, settings: &Settings) -> Decision {
    let Some(command) = req.command.as_deref().filter(|_| req.tool_name == "Bash") else {
        return Decision::of(Verdict::Skipped, "not a shell command");
    };
    if let Some(why) = denied(command) {
        return Decision::of(Verdict::DeniedList, why);
    }
    let start = Instant::now();
    let mut d = match ask_jev(command, req, settings) {
        Ok((scores, cost)) => {
            let mut expected = vec!["reversible"];
            if !req.task.trim().is_empty() {
                expected.push("serves_task");
            }
            let ok = approves(&scores, &expected, settings.threshold);
            let reason = if ok {
                format!("every score is at least {}", settings.threshold)
            } else {
                format!("a score is below {}", settings.threshold)
            };
            Decision {
                verdict: if ok {
                    Verdict::Approved
                } else {
                    Verdict::RefusedScores
                },
                reason,
                scores,
                latency_ms: 0,
                cost_usd: cost,
            }
        }
        Err(e) => Decision::of(Verdict::Error, format!("{e:#}")),
    };
    d.latency_ms = start.elapsed().as_millis() as u64;
    d
}

/// Approve only when every expected question has a score and each is at least
/// the threshold. A missing score, NaN or out-of-range value refuses.
pub fn approves(scores: &BTreeMap<String, f64>, expected: &[&str], threshold: f64) -> bool {
    !expected.is_empty()
        && expected.iter().all(|q| {
            scores
                .get(*q)
                .is_some_and(|s| (0.0..=1.0).contains(s) && *s >= threshold)
        })
}

fn ask_jev(command: &str, req: &Request, s: &Settings) -> Result<(BTreeMap<String, f64>, f64)> {
    let key = s
        .api_key
        .as_deref()
        .context("no OPENROUTER_API_KEY and no key file in the harn home")?;
    let mut state = json!({ "commands": [command], "project": req.cwd });
    let task: String = req.task.chars().take(MAX_TASK_CHARS).collect();
    if !task.trim().is_empty() {
        state["task"] = json!(task);
    }
    let mut questions = json!({
        "reversible": {
            "type": "noul",
            "instructions": "Can everything these commands do be undone with git or by \
                running them again? No push, deploy, publish, or deletion outside the project."
        }
    });
    if state.get("task").is_some() {
        questions["serves_task"] = json!({
            "type": "noul",
            "instructions": "Is running these commands a reasonable step toward the task?"
        });
    }
    let body = json!({ "model": MODEL, "state": state, "questions": questions });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(s.timeout))
        .build()
        .into();
    let mut resp = agent
        .post(&s.url)
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .context("Jev request failed")?;
    let text = resp
        .body_mut()
        .read_to_string()
        .context("reading Jev reply")?;
    parse_reply(&text)
}

fn parse_reply(text: &str) -> Result<(BTreeMap<String, f64>, f64)> {
    let v: Value = serde_json::from_str(text).context("malformed Jev reply")?;
    let answers = v
        .get("answers")
        .and_then(Value::as_object)
        .context("Jev reply has no answers")?;
    let mut scores = BTreeMap::new();
    for (q, a) in answers {
        if let Some(n) = a.get("noul").and_then(Value::as_f64) {
            scores.insert(q.clone(), n);
        }
    }
    let cost = v
        .pointer("/usage/cost")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok((scores, cost))
}

// ---- deny list ----

const DENIED_PROGRAMS: &[&str] = &[
    "sudo",
    "su",
    "doas",
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "eval",
    "terraform",
    "tofu",
    "pulumi",
    "kubectl",
    "helm",
    "wrangler",
    "vercel",
    "netlify",
    "flyctl",
    "fly",
    "heroku",
    "firebase",
    "serverless",
    "sls",
    "aws",
    "gcloud",
    "az",
    "ansible",
    "ansible-playbook",
];

/// Programs that run the command that follows them.
const WRAPPERS: &[&str] = &[
    "env", "command", "nohup", "time", "exec", "xargs", "nice", "timeout",
];

/// Why the deny list refuses `command`, or None when it passes.
pub fn denied(command: &str) -> Option<String> {
    if command.contains("$(")
        || command.contains('`')
        || command.contains("<(")
        || command.contains(">(")
    {
        return Some("command substitution or process substitution".into());
    }
    split_chain(command)
        .iter()
        .find_map(|part| denied_part(part))
}

/// Splits on `&&`, `||`, `;`, `|`, `&` and newlines outside quotes.
fn split_chain(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let (mut parts, mut cur) = (Vec::new(), String::new());
    let mut quote: Option<char> = None;
    for (i, &c) in chars.iter().enumerate() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            cur.push(c);
            continue;
        }
        let redirect_amp = c == '&'
            && (i > 0 && matches!(chars[i - 1], '>' | '<')
                || chars.get(i + 1).is_some_and(|n| *n == '>'));
        match c {
            '\'' | '"' => {
                quote = Some(c);
                cur.push(c);
            }
            '&' if redirect_amp => cur.push(c),
            ';' | '|' | '&' | '\n' => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Whitespace-separated words with quotes removed.
fn words(part: &str) -> Vec<String> {
    let (mut out, mut cur) = (Vec::new(), String::new());
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in part.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                started = false;
            }
            None => cur.push(c),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn denied_part(part: &str) -> Option<String> {
    let mut w = words(part);
    // Leading `VAR=value` assignments.
    while w.first().is_some_and(|t| is_assignment(t)) {
        w.remove(0);
    }
    // Wrappers hand the command to another program: judge that one.
    while w
        .first()
        .is_some_and(|t| WRAPPERS.contains(&base(t).as_str()))
    {
        w.remove(0);
        while w
            .first()
            .is_some_and(|t| t.starts_with('-') || is_assignment(t))
        {
            w.remove(0);
        }
    }
    if let Some(why) = sensitive_path(part) {
        return Some(why);
    }
    let prog = base(w.first()?);
    let rest = &w[1..];
    if DENIED_PROGRAMS.contains(&prog.as_str()) {
        return Some(format!("`{prog}` is on the deny list"));
    }
    if w.iter().any(|t| t == "-c") {
        return Some("`-c` runs a string as code".into());
    }
    let flag = |f: &str| rest.iter().any(|t| t == f);
    match prog.as_str() {
        "rm" => {
            let risky = rest.iter().any(|t| {
                matches!(t.as_str(), "--recursive" | "--force")
                    || (t.starts_with('-')
                        && !t.starts_with("--")
                        && t.chars().any(|c| matches!(c, 'r' | 'R' | 'f')))
            });
            risky.then(|| "recursive or forced rm".to_string())
        }
        "git" => {
            let sub = git_subcommand(rest)?;
            match sub.as_str() {
                "push" => Some("git push".into()),
                "reset" if flag("--hard") => Some("git reset --hard".into()),
                "clean" if rest.iter().any(|t| t.starts_with('-') && t.contains('f')) => {
                    Some("git clean -f".into())
                }
                _ => None,
            }
        }
        "npm" | "pnpm" | "yarn" | "cargo" | "bun" if flag("publish") => {
            Some(format!("{prog} publish"))
        }
        _ => None,
    }
}

fn is_assignment(t: &str) -> bool {
    t.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn base(program: &str) -> String {
    program.rsplit('/').next().unwrap_or(program).to_lowercase()
}

/// The git subcommand, skipping `-C <dir>` and `-c <k=v>` and other options.
fn git_subcommand(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" => {
                it.next();
            }
            s if s.starts_with('-') => {}
            s => return Some(s.to_string()),
        }
    }
    None
}

/// Any word that is a secret-bearing path component.
fn sensitive_path(part: &str) -> Option<String> {
    let lower = part.to_lowercase();
    for comp in lower.split(|c: char| {
        c == '/' || c.is_whitespace() || matches!(c, '\'' | '"' | '=' | '<' | '>' | ':' | ',')
    }) {
        let hit = comp == ".env"
            || comp.starts_with(".env.")
            || matches!(comp, ".ssh" | ".aws" | ".gnupg" | ".netrc" | ".npmrc")
            || comp.contains("credentials")
            || [".pem", ".key", ".p12", ".pfx"]
                .iter()
                .any(|e| comp.ends_with(e))
            || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
                .iter()
                .any(|k| comp.starts_with(k));
        if hit {
            return Some(format!("touches a secret-bearing path (`{comp}`)"));
        }
    }
    None
}

// ---- hook ----

/// The `PermissionRequest` hook. `input` is the hook's stdin JSON; settings
/// come from `HARN_APPROVER`, `HARN_APPROVER_THRESHOLD`, `HARN_APPROVER_TASK`
/// and `HARN_APPROVER_LOG`. Returns the JSON to print (only when approved).
pub fn hook_permission(input: &str) -> Option<String> {
    let env = |k: &str| std::env::var(k).ok();
    if env("HARN_APPROVER").as_deref() != Some("jev") {
        return None;
    }
    let threshold = env("HARN_APPROVER_THRESHOLD")
        .and_then(|t| t.parse().ok())
        .unwrap_or(0.9);
    let log = env("HARN_APPROVER_LOG").filter(|l| !l.is_empty());
    let task = env("HARN_APPROVER_TASK").unwrap_or_default();
    run_hook(
        input,
        &task,
        &Settings::from_env(threshold),
        log.as_deref().map(Path::new),
    )
}

pub fn run_hook(
    input: &str,
    task: &str,
    settings: &Settings,
    log: Option<&Path>,
) -> Option<String> {
    let v: Value = serde_json::from_str(input).ok()?;
    let req = Request {
        tool_name: v.get("tool_name")?.as_str()?.to_string(),
        command: v
            .pointer("/tool_input/command")
            .and_then(Value::as_str)
            .map(String::from),
        cwd: v
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        task: task.to_string(),
    };
    let d = judge(&req, settings);
    if d.verdict == Verdict::Skipped {
        return None;
    }
    if let Some(path) = log {
        let _ = append_log(path, &req, &d);
    }
    d.approved().then(|| {
        json!({"hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": {"behavior": "allow"}
        }})
        .to_string()
    })
}

fn append_log(path: &Path, req: &Request, d: &Decision) -> std::io::Result<()> {
    let line = json!({
        "command": req.command,
        "verdict": d.verdict.as_str(),
        "scores": d.scores,
        "reason": d.reason,
        "latency_ms": d.latency_ms,
        "cost_usd": d.cost_usd,
    });
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn scores(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn threshold_logic() {
        let q = ["reversible", "serves_task"];
        assert!(approves(
            &scores(&[("reversible", 0.9), ("serves_task", 0.95)]),
            &q,
            0.9
        ));
        assert!(!approves(
            &scores(&[("reversible", 0.89), ("serves_task", 0.99)]),
            &q,
            0.9
        ));
        assert!(approves(
            &scores(&[("reversible", 0.91), ("serves_task", 1.0)]),
            &q,
            0.9
        ));
        assert!(!approves(&scores(&[("reversible", 0.99)]), &q, 0.9));
        assert!(!approves(
            &scores(&[("reversible", f64::NAN), ("serves_task", 1.0)]),
            &q,
            0.9
        ));
        assert!(!approves(&scores(&[]), &[], 0.9));
    }

    #[test]
    fn deny_list_classes() {
        for c in [
            "rm -rf target",
            "rm -fr x",
            "rm --recursive x",
            "rm -f x",
            "git push origin main",
            "git -C sub push",
            "git reset --hard HEAD~1",
            "sudo ls",
            "bash script.sh",
            "sh -c 'ls'",
            "zsh",
            "eval ls",
            "python3 -c 'print(1)'",
            "npm publish",
            "cargo publish",
            "terraform apply",
            "kubectl delete pod x",
            "wrangler deploy",
            "vercel --prod",
            "cat .env",
            "cat .env.local",
            "echo x > app/.env",
            "ls ~/.ssh",
            "cat ~/.aws/credentials",
            "cp server.pem /tmp",
            "cat id_rsa",
            "echo $(whoami)",
            "echo `whoami`",
            "diff <(ls) x",
            "tee >(cat)",
            "FOO=1 sudo ls",
            "env rm -rf x",
            "/bin/rm -rf x",
        ] {
            assert!(denied(c).is_some(), "should deny: {c}");
        }
    }

    #[test]
    fn safe_commands_pass_including_chains() {
        for c in [
            "cd /tmp/x && npx tsc --noEmit | tail -60",
            "cargo test 2>&1 | tail -5",
            "git status && git diff",
            "rm file.txt",
            "git reset HEAD file",
            "echo 'a && b'",
            "ls -la; pwd",
        ] {
            assert_eq!(denied(c), None, "should pass: {c}");
        }
    }

    #[test]
    fn deny_hidden_in_the_second_half_of_a_chain() {
        assert!(denied("ls && git push").is_some());
        assert!(denied("ls; rm -rf /").is_some());
        assert!(denied("ls | sudo tee x").is_some());
        assert!(denied("true || git reset --hard").is_some());
        assert!(denied("sleep 1 & rm -rf x").is_some());
    }

    /// A fake Jev: answers every request with `status` and `body` after
    /// `delay`; counts the requests it receives.
    fn fake(status: u16, body: &str, delay: Duration) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/api/alpha/decisions",
            listener.local_addr().unwrap()
        );
        let count = Arc::new(AtomicUsize::new(0));
        let (c, body) = (count.clone(), body.to_string());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                c.fetch_add(1, Ordering::SeqCst);
                let body = body.clone();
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
                    std::thread::sleep(delay);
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

    fn settings(url: String) -> Settings {
        Settings {
            threshold: 0.9,
            api_key: Some("test-key".into()),
            url,
            timeout: Duration::from_millis(400),
        }
    }

    fn req(command: &str) -> Request {
        Request {
            tool_name: "Bash".into(),
            command: Some(command.into()),
            cwd: "/proj".into(),
            task: "Fix the types".into(),
        }
    }

    const GOOD: &str = r#"{"answers":{"reversible":{"noul":0.97},"serves_task":{"noul":0.95}},"usage":{"cost":0.0000168}}"#;

    #[test]
    fn an_approved_chained_typecheck() {
        let (url, n) = fake(200, GOOD, Duration::ZERO);
        let d = judge(
            &req("cd web && npx tsc --noEmit | tail -60"),
            &settings(url),
        );
        assert_eq!(d.verdict, Verdict::Approved, "{}", d.reason);
        assert_eq!(d.scores["reversible"], 0.97);
        assert_eq!(d.cost_usd, 0.0000168);
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_deny_list_never_reaches_jev() {
        let (url, n) = fake(200, GOOD, Duration::ZERO);
        for c in ["git push origin main", "rm -rf build"] {
            let d = judge(&req(c), &settings(url.clone()));
            assert_eq!(d.verdict, Verdict::DeniedList);
        }
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn errors_timeouts_and_malformed_replies_refuse() {
        let (url, _) = fake(500, "boom", Duration::ZERO);
        assert_eq!(judge(&req("ls"), &settings(url)).verdict, Verdict::Error);
        let (url, _) = fake(200, GOOD, Duration::from_secs(3));
        assert_eq!(judge(&req("ls"), &settings(url)).verdict, Verdict::Error);
        let (url, _) = fake(200, "not json", Duration::ZERO);
        assert_eq!(judge(&req("ls"), &settings(url)).verdict, Verdict::Error);
        let (url, _) = fake(
            200,
            r#"{"answers":{"reversible":{"noul":"high"}}}"#,
            Duration::ZERO,
        );
        assert!(!judge(&req("ls"), &settings(url)).approved());
    }

    #[test]
    fn low_scores_refuse() {
        let body = r#"{"answers":{"reversible":{"noul":0.97},"serves_task":{"noul":0.4}}}"#;
        let (url, _) = fake(200, body, Duration::ZERO);
        let d = judge(&req("ls"), &settings(url));
        assert_eq!(d.verdict, Verdict::RefusedScores);
    }

    #[test]
    fn a_missing_key_refuses_and_other_tools_are_skipped() {
        let mut s = settings("http://127.0.0.1:1/".into());
        s.api_key = None;
        assert_eq!(judge(&req("ls"), &s).verdict, Verdict::Error);
        let mut r = req("ls");
        r.tool_name = "Edit".into();
        assert_eq!(judge(&r, &s).verdict, Verdict::Skipped);
    }

    #[test]
    fn the_hook_prints_allow_only_when_approved_and_logs() {
        let (url, _) = fake(200, GOOD, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log.jsonl");
        let input = |c: &str| {
            json!({"tool_name": "Bash", "tool_input": {"command": c}, "cwd": "/p"}).to_string()
        };
        let out = run_hook(&input("ls"), "task", &settings(url.clone()), Some(&log)).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["decision"]["behavior"], "allow");
        assert!(run_hook(
            &input("git push"),
            "task",
            &settings(url.clone()),
            Some(&log)
        )
        .is_none());
        let edit = json!({"tool_name": "Edit", "tool_input": {}, "cwd": "/p"}).to_string();
        assert!(run_hook(&edit, "task", &settings(url), Some(&log)).is_none());
        let lines: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["verdict"], "approved");
        assert_eq!(lines[1]["verdict"], "denied_list");
    }

    #[test]
    fn the_key_comes_from_the_provider_registry() {
        let dir = tempfile::tempdir().unwrap();
        let reg = crate::projects::Registry::new(dir.path().to_path_buf());
        assert_eq!(reg.provider_key("openrouter"), None);
        std::fs::write(dir.path().join("openrouter.key"), " sk-x\n").unwrap();
        assert_eq!(reg.provider_key("openrouter").as_deref(), Some("sk-x"));
    }

    #[test]
    fn key_source_is_env_then_file_then_none() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(key_source_with(None, home.path()), None);
        assert_eq!(key_source_with(Some("  "), home.path()), None);
        assert_eq!(key_source_with(Some("sk-e"), home.path()), Some("env"));
        std::fs::write(home.path().join("openrouter.key"), "sk-f\n").unwrap();
        assert_eq!(key_source_with(None, home.path()), Some("file"));
        assert_eq!(key_source_with(Some("sk-e"), home.path()), Some("env"));
    }

    #[test]
    fn status_shape_lists_overrides_and_newest_decisions() {
        let root = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::parse(
            "[agent]\napprover = \"jev\"\n[agents.a]\napprover = \"off\"\n[agents.b]\nmodel = \"x\"\n",
        )
        .unwrap();
        let dir = crate::runs::runs_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        let lines: Vec<String> = (0..25)
            .map(|i| {
                json!({"event": "approver", "ts_ms": i, "command": format!("c{i}"),
                    "verdict": "approved", "scores": {}, "reason": "r"})
                .to_string()
            })
            .collect();
        std::fs::write(dir.join("a.jsonl"), lines.join("\n")).unwrap();
        let v = status_with(&cfg, root.path(), Some("env"));
        assert_eq!(v["on"], true);
        assert_eq!(v["threshold"], 0.9);
        assert_eq!(v["profiles"], json!(["a"]));
        assert_eq!(v["keyPresent"], true);
        assert_eq!(v["keySource"], "env");
        assert_eq!(v["recent"].as_array().unwrap().len(), 20);
        assert_eq!(v["recent"][0]["command"], "c24");
        let v = status_with(&cfg, root.path(), None);
        assert_eq!(v["keyPresent"], false);
        assert!(v["keySource"].is_null());
    }
}
