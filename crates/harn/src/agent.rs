//! Runs the official Claude Code CLI in print mode inside the worktree.
//!
//! harn never reads, stores or forwards the user's Claude credentials: it only
//! starts the `claude` binary the user installed and logged into, and reads the
//! `stream-json` events it prints: each one goes to the live feed on stderr, and
//! the final `result` event carries usage and cost.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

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

/// Runs the agent, printing the live feed to stderr when `live` is set.
pub fn run(dir: &Path, cfg: &AgentConfig, req: &Request, live: bool) -> Result<AgentResult> {
    let start = Instant::now();
    let mut cmd = Command::new(&cfg.command);
    for var in inherited_session_vars(std::env::vars(), &cfg.keep_env) {
        cmd.env_remove(var);
    }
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
    let mut result = None;
    let stdout = child.stdout.take().context("agent stdout")?;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        if let Some(r) = parse_result(&line) {
            result = Some(r);
        } else if live {
            if let Ok(event) = serde_json::from_str(&line) {
                for l in crate::feed::render(&event) {
                    eprintln!("{l}");
                }
            }
        }
    }
    let status = child.wait()?;
    let Some(mut res) = result else {
        bail!(
            "agent did not print a JSON result (exit {:?})",
            status.code()
        );
    };
    res.duration_ms = start.elapsed().as_millis();
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
