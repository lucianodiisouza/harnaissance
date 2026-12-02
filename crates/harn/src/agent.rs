//! Runs the official Claude Code CLI in print mode inside the worktree.
//!
//! harn never reads, stores or forwards the user's Claude credentials: it only
//! starts the `claude` binary the user installed and logged into, and reads the
//! `stream-json` events it prints: each one goes to the live feed on stderr, and
//! the final `result` event carries usage and cost.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::AgentConfig;

/// What one `claude -p` call reported.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentResult {
    /// Always `result`; tells the final event apart from the stream's others.
    #[serde(rename = "type", default, skip_serializing)]
    pub kind: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub num_turns: u32,
    #[serde(default)]
    pub total_cost_usd: f64,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default, skip_deserializing)]
    pub duration_ms: u128,
    /// Every `tool_use` block seen in the stream, in order.
    #[serde(default, skip_deserializing)]
    pub tools: Vec<ToolCall>,
    /// One entry per assistant message (model turn), in order.
    #[serde(default, skip_deserializing)]
    pub turns: Vec<Turn>,
    /// Tool calls the permission settings refused (the CLI cannot ask anyone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_denials: Vec<Denial>,
}

/// One refused tool call, as the CLI's `result` event lists it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Denial {
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
}

/// One `tool_use` block from the agent's stream, matched with its result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Index into `AgentResult::turns` of the message that made this call.
    pub turn: usize,
    pub name: String,
    pub detail: String,
    pub is_error: bool,
}

/// One assistant message (model turn): its token usage and how many tool
/// calls it made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    #[serde(flatten)]
    pub usage: Usage,
    pub tool_calls: u32,
}

/// Builds `AgentResult::tools` and `AgentResult::turns` from the
/// `stream-json` events of one agent call, one event at a time.
#[derive(Debug, Default)]
pub struct Collector {
    pub tools: Vec<ToolCall>,
    pub turns: Vec<Turn>,
    pub result: Option<AgentResult>,
    turn_by_message_id: HashMap<String, usize>,
    tool_by_id: HashMap<String, usize>,
}

impl Collector {
    pub fn push(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("assistant") => self.push_assistant(event),
            Some("user") => self.push_user(event),
            Some("result") => {
                if let Ok(r) = serde_json::from_value::<AgentResult>(event.clone()) {
                    self.result = Some(r);
                }
            }
            Some("rate_limit_event") => {
                let now = crate::runlog::now_ms() as u64;
                if let Some(r) = RateLimit::parse(&event["rate_limit_info"], now) {
                    *RATE_LIMIT.lock().unwrap() = Some(r);
                }
            }
            _ => {}
        }
    }

    fn push_assistant(&mut self, event: &Value) {
        let message = &event["message"];
        let id = message["id"].as_str().unwrap_or_default().to_string();
        let turn = match self.turn_by_message_id.get(&id) {
            Some(&i) => i,
            None => {
                let i = self.turns.len();
                self.turns.push(Turn::default());
                self.turn_by_message_id.insert(id, i);
                i
            }
        };
        if !message["usage"].is_null() {
            if let Ok(usage) = serde_json::from_value::<Usage>(message["usage"].clone()) {
                self.turns[turn].usage = usage;
            }
        }
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] != "tool_use" {
                continue;
            }
            let tool_id = block["id"].as_str().unwrap_or_default().to_string();
            if self.tool_by_id.contains_key(&tool_id) {
                continue;
            }
            let name = block["name"].as_str().unwrap_or("tool").to_string();
            let detail = crate::feed::tool_detail(block);
            let idx = self.tools.len();
            self.tools.push(ToolCall {
                turn,
                name,
                detail,
                is_error: false,
            });
            self.tool_by_id.insert(tool_id, idx);
            self.turns[turn].tool_calls += 1;
        }
    }

    fn push_user(&mut self, event: &Value) {
        for block in event["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] != "tool_result" {
                continue;
            }
            let tool_id = block["tool_use_id"].as_str().unwrap_or_default();
            if let Some(&idx) = self.tool_by_id.get(tool_id) {
                self.tools[idx].is_error = block["is_error"] == true;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_creation_input_tokens
            + self.cache_read_input_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
    }
}

pub struct Request<'a> {
    pub prompt: &'a str,
    /// Appended to Claude Code's own system prompt.
    pub system: &'a str,
    /// Continue this session instead of starting a new one (retries).
    pub resume: Option<&'a str>,
}

/// The argument list for `claude`, without the program name.
///
/// `--allowedTools` is variadic, so it goes first (the next `--flag` ends it),
/// and the prompt goes last, right after `-p`.
pub fn args(cfg: &AgentConfig, req: &Request) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    if !cfg.allowed_tools.is_empty() {
        a.push("--allowedTools".into());
        a.extend(cfg.allowed_tools.iter().cloned());
    }
    // stream-json needs --verbose in print mode.
    a.extend([
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
    ]);
    a.extend(["--permission-mode".into(), cfg.permission_mode.clone()]);
    if let Some(m) = &cfg.model {
        a.extend(["--model".into(), m.clone()]);
    }
    if let Some(id) = req.resume {
        a.extend(["--resume".into(), id.into()]);
    }
    if !req.system.is_empty() {
        a.extend(["--append-system-prompt".into(), req.system.into()]);
    }
    a.extend(cfg.extra_args.iter().cloned());
    a.extend(["-p".into(), req.prompt.into()]);
    a
}

/// The final `result` event in a line of agent output, if this line is one.
pub fn parse_result(line: &str) -> Option<AgentResult> {
    serde_json::from_str::<AgentResult>(line.trim())
        .ok()
        .filter(|r| r.kind == "result")
}

/// The last `result` event in the whole output.
pub fn parse(stdout: &str) -> Result<AgentResult> {
    stdout
        .lines()
        .rev()
        .find_map(parse_result)
        .context("agent did not print a JSON result")
}

/// Variables a parent Claude Code session leaves in our environment (session
/// ids, messaging socket, bare mode…). The agent should start like it does in
/// the user's own terminal, so these are dropped. Nothing is removed unless
/// `CLAUDECODE` is set, and `ANTHROPIC_*` (the user's provider config) is kept.
pub fn inherited_session_vars<I>(env: I, keep: &[String]) -> Vec<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let env: Vec<(String, String)> = env.into_iter().collect();
    if !env.iter().any(|(k, _)| k == "CLAUDECODE") {
        return Vec::new();
    }
    let mut vars: Vec<String> = env
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| k == "CLAUDECODE" || k.starts_with("CLAUDE_"))
        .filter(|k| !keep.contains(k))
        .collect();
    vars.sort();
    vars
}

/// What the CLI last said about the plan's usage limit (`rate_limit_event`
/// in its stream). It comes with the calls it makes anyway, so knowing it is
/// free; harn never estimates usage itself.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    /// "allowed", "allowed_warning" (near the limit) or "rejected".
    pub status: String,
    /// Epoch ms the window resets, when given.
    pub resets_at: Option<u64>,
    /// The window, e.g. "five_hour" or "seven_day".
    pub kind: Option<String>,
    /// How much of the window is used, 0 to 1, when given.
    pub utilization: Option<f64>,
    /// Epoch ms it was seen.
    pub at: u64,
}

static RATE_LIMIT: std::sync::Mutex<Option<RateLimit>> = std::sync::Mutex::new(None);

impl RateLimit {
    pub fn parse(info: &Value, now: u64) -> Option<Self> {
        let status = info["status"].as_str()?.to_string();
        let resets_at = info["resetsAt"].as_f64().map(|t| t as u64).map(|t| {
            if t < 1_000_000_000_000 {
                t * 1000
            } else {
                t
            }
        });
        let utilization = info["utilization"]
            .as_f64()
            .map(|u| if u > 1.0 { u / 100.0 } else { u });
        Some(Self {
            status,
            resets_at,
            kind: info["rateLimitType"].as_str().map(String::from),
            utilization,
            at: now,
        })
    }

    /// Near the limit or at it, and the window has not reset yet.
    pub fn worth_showing(&self, now: u64) -> bool {
        self.status != "allowed" && self.resets_at.is_none_or(|r| r > now)
    }
}

/// The last `rate_limit_event` any agent call printed, while it still matters.
pub fn rate_limit(now: u64) -> Option<RateLimit> {
    RATE_LIMIT
        .lock()
        .unwrap()
        .clone()
        .filter(|r| r.worth_showing(now))
}

/// If an agent error is the provider's usage or rate limit, when it resets:
/// `Some(Some(epoch_ms))` when the message says, `Some(None)` when it does
/// not. `None` for any other error.
pub fn usage_limit(message: &str) -> Option<Option<u64>> {
    let m = message.to_lowercase();
    let hit = [
        "usage limit",
        "limit reached",
        "rate limit",
        "rate_limit",
        "overloaded",
        "429",
        "quota",
    ]
    .iter()
    .any(|k| m.contains(k));
    if !hit {
        return None;
    }
    // `Claude AI usage limit reached|1767225600`: seconds since the epoch.
    let reset = message
        .rsplit_once('|')
        .and_then(|(_, n)| n.trim().parse::<u64>().ok())
        .map(|s| if s < 1_000_000_000_000 { s * 1000 } else { s });
    Some(reset)
}

/// Runs the agent, handing each live feed line to `on_feed` as it happens.
/// A call that runs past `timeout_minutes`, or prints nothing for
/// `idle_minutes`, is killed and reported as an agent error.
pub fn run(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_feed: &mut dyn FnMut(&str),
) -> Result<AgentResult> {
    let min = |m: u64| Duration::from_secs(m * 60);
    run_limited(
        dir,
        cfg,
        req,
        on_feed,
        min(cfg.timeout_minutes),
        min(cfg.idle_minutes),
    )
}

fn span(d: Duration) -> String {
    if d.as_secs() >= 60 {
        format!("{} minutes", d.as_secs() / 60)
    } else {
        format!("{} ms", d.as_millis())
    }
}

/// [`run`] with explicit limits; a zero duration means no limit.
pub fn run_limited(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_feed: &mut dyn FnMut(&str),
    total: Duration,
    idle: Duration,
) -> Result<AgentResult> {
    let mut on_event = |event: &Value| {
        for l in crate::feed::render(event) {
            on_feed(&l);
        }
    };
    run_events(dir, cfg, req, &mut on_event, total, idle)
}

/// Like [`run`], handing over every `stream-json` event as it arrives
/// instead of rendered feed lines.
pub fn run_streaming(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_event: &mut dyn FnMut(&Value),
) -> Result<AgentResult> {
    let min = |m: u64| Duration::from_secs(m * 60);
    run_events(
        dir,
        cfg,
        req,
        on_event,
        min(cfg.timeout_minutes),
        min(cfg.idle_minutes),
    )
}

/// The text written so far, from the partial-message events
/// `--include-partial-messages` adds. Every message of the turn adds to it
/// (a blank line between them), so what was shown never disappears when a
/// tool call starts a new message.
#[derive(Debug, Default)]
pub struct Draft {
    pub text: String,
    new_message: bool,
}

impl Draft {
    /// Feeds one event; true when the text changed.
    pub fn push(&mut self, event: &Value) -> bool {
        if event["type"] != "stream_event" {
            return false;
        }
        let e = &event["event"];
        match e["type"].as_str() {
            Some("message_start") => {
                self.new_message = true;
                false
            }
            Some("content_block_delta") if e["delta"]["type"] == "text_delta" => {
                let t = e["delta"]["text"].as_str().unwrap_or("");
                if t.is_empty() {
                    return false;
                }
                if std::mem::take(&mut self.new_message) && !self.text.is_empty() {
                    self.text.push_str("\n\n");
                }
                self.text.push_str(t);
                !t.is_empty()
            }
            _ => false,
        }
    }
}

fn run_events(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_event: &mut dyn FnMut(&Value),
    total: Duration,
    idle: Duration,
) -> Result<AgentResult> {
    let start = Instant::now();
    let mut cmd = Command::new(&cfg.command);
    for var in inherited_session_vars(std::env::vars(), &cfg.keep_env) {
        cmd.env_remove(var);
    }
    cmd.envs(&cfg.env);
    let mut child = cmd
        .args(args(cfg, req))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| {
            format!(
                "failed to start `{}`; is it installed and on PATH?",
                cfg.command
            )
        })?;
    let mut collector = Collector::default();
    let stdout = child.stdout.take().context("agent stdout")?;
    // Lines come from a reader thread so a silent or runaway agent can be
    // stopped even while its children still hold the pipe open.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut last = Instant::now();
    let mut killed = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                last = Instant::now();
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                collector.push(&event);
                on_event(&event);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let why = if !total.is_zero() && start.elapsed() >= total {
                    Some(format!("stopped: still running after {}", span(total)))
                } else if !idle.is_zero() && last.elapsed() >= idle {
                    Some(format!("stopped: no output for {} (stuck)", span(idle)))
                } else {
                    None
                };
                if why.is_some() {
                    let _ = child.kill();
                    killed = why;
                    break;
                }
            }
        }
    }
    let status = child.wait()?;
    if let Some(why) = killed {
        let mut res = collector.result.unwrap_or_default();
        res.is_error = true;
        res.result = why;
        res.duration_ms = start.elapsed().as_millis();
        res.tools = collector.tools;
        res.turns = collector.turns;
        return Ok(res);
    }
    let Some(mut res) = collector.result else {
        bail!(
            "agent did not print a JSON result (exit {:?})",
            status.code()
        );
    };
    res.duration_ms = start.elapsed().as_millis();
    res.tools = collector.tools;
    res.turns = collector.turns;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn draft_keeps_the_text_of_every_message() {
        let ev = |e: Value| json!({ "type": "stream_event", "event": e });
        let delta = |t: &str| {
            ev(
                json!({ "type": "content_block_delta", "delta": { "type": "text_delta", "text": t } }),
            )
        };
        let mut d = Draft::default();
        assert!(!d.push(&ev(json!({ "type": "message_start" }))));
        assert!(d.push(&delta("Let me look")));
        assert!(!d.push(&json!({ "type": "assistant", "message": {} })));
        assert!(!d.push(&ev(json!({ "type": "message_start" }))));
        assert!(!d.push(&delta("")));
        assert!(d.push(&delta("It has ")));
        assert!(d.push(&delta("two cards.")));
        assert!(!d.push(&ev(json!({ "type": "content_block_delta", "delta": { "type": "input_json_delta", "partial_json": "{" } }))));
        assert_eq!(d.text, "Let me look\n\nIt has two cards.");
    }

    const SAMPLE: &str = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":4,"result":"Done.","session_id":"abc","total_cost_usd":0.0123,"usage":{"input_tokens":10,"output_tokens":200,"cache_creation_input_tokens":1000,"cache_read_input_tokens":5000,"service_tier":"standard"},"extra":1}"#;

    #[test]
    fn parses_claude_json() {
        let r = parse(&format!("noise\n{SAMPLE}\n")).unwrap();
        assert_eq!(r.session_id.as_deref(), Some("abc"));
        assert_eq!(r.num_turns, 4);
        assert!(!r.is_error);
        assert_eq!(r.usage.total(), 6210);
        assert!((r.total_cost_usd - 0.0123).abs() < 1e-9);
    }

    #[test]
    fn reads_the_rate_limit_event() {
        let ev = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1767225600, "rateLimitType": "five_hour", "utilization": 0.91
        }});
        let r = RateLimit::parse(&ev["rate_limit_info"], 1).unwrap();
        assert_eq!(r.resets_at, Some(1_767_225_600_000));
        assert_eq!(r.kind.as_deref(), Some("five_hour"));
        assert!(r.worth_showing(1_767_225_599_000));
        assert!(!r.worth_showing(1_767_225_600_001), "reset passed");
        let ok = RateLimit::parse(&serde_json::json!({"status": "allowed"}), 1).unwrap();
        assert!(!ok.worth_showing(1));
        assert_eq!(RateLimit::parse(&serde_json::json!({}), 1), None);

        // The collector keeps the last one for the whole process.
        let mut c = Collector::default();
        c.push(&ev);
        assert_eq!(rate_limit(1).unwrap().status, "allowed_warning");
    }

    #[test]
    fn spots_usage_limits() {
        assert_eq!(
            usage_limit("Claude AI usage limit reached|1767225600"),
            Some(Some(1_767_225_600_000))
        );
        assert_eq!(usage_limit("5-hour limit reached ∙ resets 3pm"), Some(None));
        assert_eq!(usage_limit("API Error: 429 rate_limit_error"), Some(None));
        assert_eq!(usage_limit("tool failed: file not found"), None);
    }

    #[test]
    fn kills_an_agent_that_goes_quiet() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("slow");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"type\":\"system\"}'\nsleep 5\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            ..AgentConfig::default()
        };
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
        };
        let t = Instant::now();
        let res = run_limited(
            d.path(),
            &cfg,
            &req,
            &mut |_| {},
            Duration::ZERO,
            Duration::from_millis(400),
        )
        .unwrap();
        assert!(res.is_error);
        assert!(res.result.contains("no output"), "{}", res.result);
        assert!(t.elapsed() < Duration::from_secs(3));
        let res = run_limited(
            d.path(),
            &cfg,
            &req,
            &mut |_| {},
            Duration::from_millis(300),
            Duration::ZERO,
        )
        .unwrap();
        assert!(res.result.contains("still running"), "{}", res.result);
    }

    #[test]
    fn rejects_non_json_and_non_result_events() {
        assert!(parse("hello").is_err());
        assert!(parse(r#"{"type":"assistant","message":{}}"#).is_err());
    }

    #[test]
    fn builds_args() {
        let cfg = AgentConfig {
            model: Some("sonnet".into()),
            ..AgentConfig::default()
        };
        let a = args(
            &cfg,
            &Request {
                prompt: "do it",
                system: "ctx",
                resume: Some("s1"),
            },
        );
        let s = a.join(" ");
        assert!(s.starts_with(
            "--allowedTools Bash(cargo *) Bash(git status *) Bash(git diff *) --output-format stream-json --verbose"
        ));
        assert!(s.ends_with("--model sonnet --resume s1 --append-system-prompt ctx -p do it"));
        let a = args(
            &AgentConfig::default(),
            &Request {
                prompt: "x",
                system: "",
                resume: None,
            },
        );
        assert!(!a.contains(&"--append-system-prompt".to_string()));
        assert!(!a.contains(&"--resume".to_string()));
    }

    fn env(pairs: &[&str]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|k| (k.to_string(), "1".to_string()))
            .collect()
    }

    #[test]
    fn drops_parent_session_vars_only_when_nested() {
        let nested = env(&[
            "CLAUDECODE",
            "CLAUDE_CODE_SIMPLE",
            "CLAUDE_CODE_MESSAGING_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "ANTHROPIC_BASE_URL",
            "PATH",
        ]);
        assert_eq!(
            inherited_session_vars(nested.clone(), &[]),
            [
                "CLAUDECODE",
                "CLAUDE_CODE_MESSAGING_TOKEN",
                "CLAUDE_CODE_SIMPLE",
                "CLAUDE_CODE_USE_BEDROCK"
            ]
        );
        let keep = vec!["CLAUDE_CODE_USE_BEDROCK".to_string()];
        assert!(!inherited_session_vars(nested, &keep).contains(&keep[0]));
        let terminal = env(&["CLAUDE_CODE_USE_BEDROCK", "PATH"]);
        assert!(inherited_session_vars(terminal, &[]).is_empty());
    }

    #[test]
    fn sums_usage() {
        let mut u = Usage {
            input_tokens: 1,
            ..Usage::default()
        };
        u.add(&Usage {
            output_tokens: 2,
            cache_read_input_tokens: 3,
            ..Usage::default()
        });
        assert_eq!(u.total(), 6);
    }

    #[test]
    fn collector_tracks_tools_and_turns_and_dedupes_messages() {
        use serde_json::json;

        let events = [
            // First event for message m1: no tool use yet.
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 5}, "content": [
                {"type": "text", "text": "thinking"},
            ]}}),
            // Same message id, now with a tool call and updated usage: harn
            // should update the existing turn rather than add a new one.
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 20}, "content": [
                {"type": "text", "text": "thinking"},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}},
            ]}}),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": "boom"},
            ]}}),
            json!({"type": "assistant", "message": {"id": "m2", "usage": {"input_tokens": 2, "output_tokens": 3}, "content": [
                {"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "src/main.rs"}},
            ]}}),
            serde_json::from_str::<Value>(SAMPLE).unwrap(),
        ];

        let mut c = Collector::default();
        for e in &events {
            c.push(e);
        }

        assert_eq!(c.turns.len(), 2);
        assert_eq!(c.turns[0].usage.output_tokens, 20);
        assert_eq!(c.turns[0].tool_calls, 1);
        assert_eq!(c.turns[1].tool_calls, 1);

        assert_eq!(
            c.tools,
            [
                ToolCall {
                    turn: 0,
                    name: "Bash".into(),
                    detail: "Bash cargo test".into(),
                    is_error: true,
                },
                ToolCall {
                    turn: 1,
                    name: "Read".into(),
                    detail: "Read src/main.rs".into(),
                    is_error: false,
                },
            ]
        );

        assert_eq!(c.result.unwrap().session_id.as_deref(), Some("abc"));
    }
}
