//! Runs the official Claude Code CLI in print mode inside the worktree.
//!
//! harn never reads, stores or forwards the user's Claude credentials: it only
//! starts the `claude` binary the user installed and logged into, and reads the
//! `stream-json` events it prints: each one goes to the live feed on stderr, and
//! the final `result` event carries usage and cost.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AgentConfig, AgentKind, Approver};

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
    /// The call's last `rate_limit_event`: "rejected" means the plan's
    /// limit stopped it, whatever the error text says.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RateLimit>,
    /// Tool calls the permission settings refused (the CLI cannot ask anyone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_denials: Vec<Denial>,
    /// The permission mode the CLI says it started in. A model without the
    /// `auto` classifier (haiku) silently starts in `default` instead.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Set when a queued [`Steer`] message stopped this call at a turn
    /// boundary: the next call resumes `session_id` with it as the prompt.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub steered: Option<String>,
}

/// One refused tool call, as the CLI's `result` event lists it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Denial {
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub tool_input: Value,
    /// Why the `auto` mode classifier refused it, such as "Undermining
    /// Oversight". None for a refusal by the permission rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Text the CLI puts in a tool result the `auto` classifier refused.
const CLASSIFIER_DENIAL: &str = "denied by the Claude Code auto mode classifier";

/// The classifier's reason in a refused tool result: `Reason: [X]` gives X.
pub fn classifier_reason(text: &str) -> Option<String> {
    if !text.contains(CLASSIFIER_DENIAL) {
        return None;
    }
    let after = text.split_once("Reason:").map(|(_, r)| r.trim_start())?;
    let reason = match after.strip_prefix('[') {
        Some(r) => r.split(']').next().unwrap_or(r),
        None => after.split(['.', '\n']).next().unwrap_or(after),
    };
    Some(reason.trim().to_string()).filter(|r| !r.is_empty())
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
    /// The last `rate_limit_event` of this call.
    pub rate_limit: Option<RateLimit>,
    pub turns: Vec<Turn>,
    pub result: Option<AgentResult>,
    turn_by_message_id: HashMap<String, usize>,
    tool_by_id: HashMap<String, usize>,
    /// Each tool call's name and input, for refusals found in its result.
    tool_input: HashMap<String, (String, Value)>,
    /// Calls the `auto` classifier refused, with its reason.
    pub classifier_denials: Vec<Denial>,
    /// From the `system`/`init` event.
    pub permission_mode: Option<String>,
    /// From the `system`/`init` event.
    pub session_id: Option<String>,
}

impl Collector {
    /// Feeds one parsed JSON line, via `adapter`'s reading of the event.
    pub fn push(&mut self, adapter: &dyn Adapter, event: &Value) {
        adapter.push(self, event);
    }

    /// The turn for a model message id, starting a new one the first time
    /// `id` is seen (adapters dedupe partial/updated messages by this id).
    pub fn turn_for_message(&mut self, id: &str) -> usize {
        match self.turn_by_message_id.get(id) {
            Some(&i) => i,
            None => {
                let i = self.turns.len();
                self.turns.push(Turn::default());
                self.turn_by_message_id.insert(id.to_string(), i);
                i
            }
        }
    }

    /// Replaces a turn's usage (messages report their running total, not a
    /// delta).
    pub fn set_turn_usage(&mut self, turn: usize, usage: Usage) {
        self.turns[turn].usage = usage;
    }

    /// Records a tool call made in `turn`, unless `tool_id` was already
    /// recorded. Returns whether it was added.
    pub fn add_tool(&mut self, turn: usize, tool_id: &str, name: String, detail: String) -> bool {
        if self.tool_by_id.contains_key(tool_id) {
            return false;
        }
        let idx = self.tools.len();
        self.tools.push(ToolCall {
            turn,
            name,
            detail,
            is_error: false,
        });
        self.tool_by_id.insert(tool_id.to_string(), idx);
        self.turns[turn].tool_calls += 1;
        true
    }

    /// Marks a previously recorded tool call as having failed or succeeded.
    pub fn mark_tool_result(&mut self, tool_id: &str, is_error: bool) {
        if let Some(&idx) = self.tool_by_id.get(tool_id) {
            self.tools[idx].is_error = is_error;
        }
    }

    /// Moves what was collected into the call's result. Classifier refusals
    /// join the CLI's own `permission_denials`, or carry their reason into a
    /// matching entry already there.
    pub fn finish(self, res: &mut AgentResult) {
        res.tools = self.tools;
        res.turns = self.turns;
        res.rate_limit = self.rate_limit;
        res.permission_mode = self.permission_mode;
        for d in self.classifier_denials {
            match res
                .permission_denials
                .iter_mut()
                .find(|x| x.tool_name == d.tool_name && x.tool_input == d.tool_input)
            {
                Some(x) => x.reason = d.reason,
                None => res.permission_denials.push(d),
            }
        }
    }

    pub fn set_result(&mut self, result: AgentResult) {
        self.result = Some(result);
    }

    pub fn set_rate_limit(&mut self, rate_limit: RateLimit) {
        let key = rate_limit.kind.clone().unwrap_or_else(|| "unknown".into());
        RATE_LIMITS.lock().unwrap().insert(key, rate_limit.clone());
        self.rate_limit = Some(rate_limit);
    }
}

/// How one agent CLI's call is built and its output read. `run_events`
/// dispatches on [`AgentKind`] to pick the implementation and otherwise
/// knows nothing CLI-specific.
pub trait Adapter {
    /// The argument list for the CLI, without the program name.
    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String>;
    /// Folds one parsed JSON line of the agent's output into `collector`.
    /// Only called for a CLI whose output is a `stream-json` event stream.
    fn push(&self, collector: &mut Collector, event: &Value);
    /// The live feed lines worth showing for one event. Only called for a
    /// CLI whose output is a `stream-json` event stream.
    fn feed(&self, event: &Value) -> Vec<String>;
    /// Builds the final result from the whole stdout and whether the
    /// process exited successfully, for a CLI with no event stream to
    /// collect from (`push`/`feed` are not called for it).
    fn parse(&self, stdout: &str, exit_ok: bool) -> Result<AgentResult>;
    /// The arguments that set reasoning effort to `level`, or `None` when
    /// this CLI has no such setting (the value is then ignored).
    fn effort_args(&self, _level: &str) -> Option<Vec<String>> {
        None
    }
    /// Whether this CLI is given `allowed_tools` and enforces it.
    fn allows_tools(&self) -> bool {
        false
    }
    /// Whether this CLI prints a `stream-json` event stream (`push` and
    /// `feed` are used) rather than plain text for `parse`.
    fn streams(&self) -> bool {
        false
    }
    /// Notes for the run log about settings in `cfg` this CLI cannot honor.
    fn config_notes(&self, _cfg: &AgentConfig) -> Vec<String> {
        Vec::new()
    }
    /// A run-log note replacing the generic `allowed_tools` one, for a CLI
    /// with its own wording. Only asked when `allowed_tools` is not empty.
    fn allowed_tools_note(&self, _cfg: &AgentConfig) -> Option<String> {
        None
    }
    /// A run-log note about a `max_cost_usd` the CLI's output cannot enforce.
    fn cost_note(&self, _max_cost_usd: f64) -> Option<String> {
        None
    }
    /// The result of a streaming call that ended without a `result` event,
    /// from the non-JSON lines it printed. `None`: report the generic error.
    fn missing_result(&self, _raw: &str, _exit_code: Option<i32>) -> Option<AgentResult> {
        None
    }
}

/// A note for the run log when `cfg` sets a `max_cost_usd` the adapter's CLI
/// cannot report spending against.
pub fn cost_note(adapter: &dyn Adapter, max_cost_usd: f64) -> Option<String> {
    if max_cost_usd > 0.0 {
        adapter.cost_note(max_cost_usd)
    } else {
        None
    }
}

/// A note for the run log when `cfg` sets an effort the adapter cannot pass.
pub fn effort_note(adapter: &dyn Adapter, cfg: &AgentConfig) -> Option<String> {
    let level = cfg.effort.as_deref()?;
    if adapter.effort_args(level).is_some() {
        return None;
    }
    Some(format!(
        "effort = \"{level}\" is ignored: {} has no effort setting",
        cfg.command
    ))
}

/// A note for the run log when `cfg` sets `allowed_tools` the adapter cannot
/// pass: the agent then runs with only its permission mode to limit it.
pub fn allowed_tools_note(adapter: &dyn Adapter, cfg: &AgentConfig) -> Option<String> {
    if cfg.allowed_tools.is_empty() || adapter.allows_tools() {
        return None;
    }
    if let Some(note) = adapter.allowed_tools_note(cfg) {
        return Some(note);
    }
    Some(format!(
        "allowed_tools is ignored: {} has no allow list, so permission_mode \"{}\" alone limits what it may run",
        cfg.command, cfg.permission_mode
    ))
}

/// The adapter for this project's configured agent.
pub fn adapter_for(kind: AgentKind) -> Box<dyn Adapter> {
    match kind {
        AgentKind::Claude => Box::new(ClaudeAdapter),
        AgentKind::Codex => Box::new(CodexAdapter),
        AgentKind::Agy => Box::new(AgyAdapter),
        AgentKind::Amp => Box::new(AmpAdapter),
        AgentKind::Cursor => Box::new(CursorAdapter),
    }
}

/// Today's only supported CLI: `claude -p ... --output-format stream-json`.
pub struct ClaudeAdapter;

impl Adapter for ClaudeAdapter {
    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String> {
        claude_args(cfg, req)
    }
    fn allows_tools(&self) -> bool {
        true
    }
    fn streams(&self) -> bool {
        true
    }

    fn push(&self, collector: &mut Collector, event: &Value) {
        if event["type"] == "rate_limit_event" {
            let now = crate::runlog::now_ms() as u64;
            if let Some(r) = RateLimit::parse(&event["rate_limit_info"], now) {
                collector.set_rate_limit(r);
            }
            return;
        }
        push_claude_event(collector, event);
    }

    fn feed(&self, event: &Value) -> Vec<String> {
        crate::feed::render(event)
    }

    fn parse(&self, stdout: &str, _exit_ok: bool) -> Result<AgentResult> {
        parse(stdout)
    }

    fn effort_args(&self, level: &str) -> Option<Vec<String>> {
        Some(vec!["--effort".into(), level.into()])
    }
}

/// Folds one Claude-style `stream-json` event (also what Amp prints) into
/// `collector`: assistant and user messages, `system`/`init` and `result`.
fn push_claude_event(collector: &mut Collector, event: &Value) {
    match event["type"].as_str() {
        Some("assistant") => push_assistant(collector, event),
        Some("user") => push_user(collector, event),
        Some("system") if event["subtype"] == "init" => {
            collector.permission_mode = event["permissionMode"].as_str().map(String::from);
            collector.session_id = event["session_id"].as_str().map(String::from);
        }
        Some("result") => {
            if let Ok(r) = serde_json::from_value::<AgentResult>(event.clone()) {
                collector.set_result(r);
            }
        }
        _ => {}
    }
}

/// The Amp CLI (`amp --execute <prompt> --stream-json`). Its stream follows
/// Claude Code's `stream-json`, so parsing is shared. Cannot do: per-tool
/// allow lists, USD cost (`total_cost_usd` stays 0.0), reasoning effort, a
/// model flag or an appended system prompt (the system text is folded into
/// the prompt). `permission_mode` is `acceptEdits` (Amp's default in execute
/// mode) or `bypassPermissions` (`--dangerously-allow-all`); anything else is
/// rejected when harn.toml loads. `--stream-json-thinking` is never passed.
/// Docs: https://ampcode.com/docs/cli/streaming-json and
/// https://ampcode.com/docs/cli/execute-mode.
pub struct AmpAdapter;

impl Adapter for AmpAdapter {
    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        if let Some(id) = req.resume {
            a.extend(["threads".into(), "continue".into(), id.into()]);
        }
        let prompt = if req.system.is_empty() {
            req.prompt.to_string()
        } else {
            format!("{}\n\n{}", req.system, req.prompt)
        };
        a.extend(["--execute".into(), prompt, "--stream-json".into()]);
        if cfg.permission_mode == "bypassPermissions" {
            a.push("--dangerously-allow-all".into());
        }
        a.extend(cfg.extra_args.iter().cloned());
        a
    }

    fn push(&self, collector: &mut Collector, event: &Value) {
        push_claude_event(collector, event);
        // A failed run has `error` instead of `result`.
        if event["type"] == "result" {
            if let (Some(r), Some(e)) = (collector.result.as_mut(), event["error"].as_str()) {
                if r.result.is_empty() {
                    r.result = e.to_string();
                }
            }
        }
    }

    fn feed(&self, event: &Value) -> Vec<String> {
        crate::feed::render(event)
    }

    fn parse(&self, stdout: &str, _exit_ok: bool) -> Result<AgentResult> {
        parse(stdout)
    }

    fn streams(&self) -> bool {
        true
    }

    fn config_notes(&self, cfg: &AgentConfig) -> Vec<String> {
        let mut n = Vec::new();
        if !cfg.allowed_tools.is_empty() {
            n.push(format!(
                "allowed_tools is ignored: amp cannot enforce an allow list, so permission_mode \"{}\" alone limits what it may run",
                cfg.permission_mode
            ));
        }
        if cfg.model.is_some() {
            n.push("model is ignored: amp has no documented model flag".into());
        }
        if cfg.sandbox {
            n.push("sandbox does not apply to amp".into());
        }
        if cfg.approver != Approver::Off {
            n.push("approver does not apply to amp".into());
        }
        n.push(
            "amp reports no USD cost: cost shows as 0 and max_cost_usd cannot stop this card"
                .into(),
        );
        n
    }
}

/// The Codex CLI (`codex exec`), in non-interactive mode. Codex prints plain
/// text rather than a `stream-json` event stream, so this adapter only has a
/// single-line result to show: no live tool-call feed, no cost reporting
/// (Codex does not print one, so `total_cost_usd` is always 0.0), and no
/// session resume (`--resume` is Claude-only and has no Codex equivalent, so
/// `req.resume` is ignored).
pub struct CodexAdapter;

impl Adapter for CodexAdapter {
    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String> {
        let mut a: Vec<String> = vec!["exec".into(), "--skip-git-repo-check".into()];
        // Codex has no `--allowedTools` equivalent to let specific commands
        // through; its sandbox is coarser, so `permission_mode` picks one of
        // Codex's own approval levels instead.
        a.push(match cfg.permission_mode.as_str() {
            "bypassPermissions" => "--dangerously-bypass-approvals-and-sandbox".into(),
            "acceptEdits" => "--full-auto".into(),
            _ => "--sandbox=read-only".into(),
        });
        if let Some(m) = &cfg.model {
            a.extend(["--model".into(), m.clone()]);
        }
        if let Some(e) = cfg.effort.as_deref().and_then(|l| self.effort_args(l)) {
            a.extend(e);
        }
        a.extend(cfg.extra_args.iter().cloned());
        // Codex exec has no flag for extra system instructions, so they are
        // folded into the prompt itself.
        let prompt = if req.system.is_empty() {
            req.prompt.to_string()
        } else {
            format!("{}\n\n{}", req.system, req.prompt)
        };
        a.push(prompt);
        a
    }

    fn push(&self, _collector: &mut Collector, _event: &Value) {}

    fn feed(&self, _event: &Value) -> Vec<String> {
        Vec::new()
    }

    fn parse(&self, stdout: &str, exit_ok: bool) -> Result<AgentResult> {
        Ok(AgentResult {
            is_error: !exit_ok,
            result: stdout.trim().to_string(),
            total_cost_usd: 0.0,
            ..Default::default()
        })
    }

    /// Codex takes effort as a config override (`-c model_reasoning_effort=...`).
    fn effort_args(&self, level: &str) -> Option<Vec<String>> {
        Some(vec![
            "-c".into(),
            format!("model_reasoning_effort=\"{level}\""),
        ])
    }
}

/// The Antigravity CLI (`agy -p ... --output-format stream-json`), in
/// non-interactive print mode. `agy` prints NDJSON events (`init`,
/// `step_update`, `result`) with conversation ID, turn count and token usage,
/// but does not report USD cost (`total_cost_usd` is always 0.0).
pub struct AgyAdapter;

impl Adapter for AgyAdapter {
    fn streams(&self) -> bool {
        true
    }

    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String> {
        let mut a: Vec<String> = vec!["--output-format".into(), "stream-json".into()];
        // `agy` has no `--allowedTools` flag; `permission_mode` maps to its
        // `--mode` values or `--dangerously-skip-permissions`.
        match cfg.permission_mode.as_str() {
            "bypassPermissions" => a.push("--dangerously-skip-permissions".into()),
            "acceptEdits" | "accept-edits" => a.extend(["--mode".into(), "accept-edits".into()]),
            "auto" => a.extend(["--mode".into(), "auto".into()]),
            _ => a.extend(["--mode".into(), "plan".into()]),
        }
        if let Some(m) = &cfg.model {
            a.extend(["--model".into(), m.clone()]);
        }
        if let Some(id) = req.resume {
            a.extend(["--resume".into(), id.into()]);
        }
        if cfg.sandbox {
            a.push("--sandbox".into());
        }
        a.extend(cfg.extra_args.iter().cloned());
        // `agy` has no `--append-system-prompt` flag, so system instructions
        // are folded into the prompt itself.
        let prompt = if req.system.is_empty() {
            req.prompt.to_string()
        } else {
            format!("{}\n\n{}", req.system, req.prompt)
        };
        a.extend(["-p".into(), prompt]);
        a
    }

    fn push(&self, collector: &mut Collector, event: &Value) {
        match event["event"].as_str() {
            Some("init") => {
                collector.permission_mode =
                    event["init"]["permission_mode"].as_str().map(String::from);
                collector.session_id = event["conversation_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from);
            }
            Some("step_update") => {
                let su = &event["step_update"];
                if su["step_type"] == "agent_response" && !su["usage"].is_null() {
                    let id = su["step_index"]
                        .as_u64()
                        .map(|i| i.to_string())
                        .unwrap_or_default();
                    let turn = collector.turn_for_message(&id);
                    collector.set_turn_usage(turn, agy_usage(&su["usage"]));
                }
            }
            Some("result") => {
                if let Some(r) = parse_agy_result_value(&event["result"]) {
                    collector.set_result(r);
                }
            }
            _ => {}
        }
    }

    fn feed(&self, _event: &Value) -> Vec<String> {
        Vec::new()
    }

    fn parse(&self, stdout: &str, exit_ok: bool) -> Result<AgentResult> {
        let mut res = stdout
            .lines()
            .rev()
            .find_map(parse_agy_line)
            .context("agent did not print a JSON result")?;
        if !exit_ok {
            res.is_error = true;
        }
        Ok(res)
    }
}

fn agy_usage(v: &Value) -> Usage {
    Usage {
        input_tokens: v["input_tokens"].as_u64().unwrap_or(0),
        output_tokens: v["output_tokens"].as_u64().unwrap_or(0),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: v["cache_read_tokens"].as_u64().unwrap_or(0),
    }
}

fn parse_agy_result_value(v: &Value) -> Option<AgentResult> {
    if !v.is_object() {
        return None;
    }
    let status = v["status"].as_str()?;
    let error = v["error"].as_str().unwrap_or("").trim();
    let response = v["response"].as_str().unwrap_or("").trim();
    let is_error = status != "SUCCESS" || !error.is_empty();
    let result = if is_error && !error.is_empty() {
        error.to_string()
    } else if !response.is_empty() {
        response.to_string()
    } else {
        error.to_string()
    };
    let session_id = v["conversation_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    Some(AgentResult {
        kind: "result".into(),
        session_id,
        is_error,
        result,
        num_turns: v["num_turns"].as_u64().unwrap_or(0) as u32,
        total_cost_usd: 0.0,
        usage: agy_usage(&v["usage"]),
        ..Default::default()
    })
}

fn parse_agy_line(line: &str) -> Option<AgentResult> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v["event"] == "result" {
        parse_agy_result_value(&v["result"])
    } else {
        parse_agy_result_value(&v)
    }
}

/// The Cursor CLI (`cursor-agent -p --output-format stream-json`). It prints
/// `system`/`init`, `assistant`, `tool_call` (started and completed) and a
/// final `result` event. It reports no USD cost, cannot enforce
/// `allowed_tools`, has no effort setting and no system-prompt flag.
pub struct CursorAdapter;

const CURSOR_HEADLESS_HINT: &str =
    "cursor-agent failed (a team admin may have disabled headless mode): ";

/// A tool call's display name and one-line detail from a `tool_call` event,
/// whose `tool_call` object is keyed by tool (`readToolCall`, `shellToolCall`).
fn cursor_tool(event: &Value) -> Option<(String, String, &Value)> {
    let (key, body) = event["tool_call"].as_object()?.iter().next()?;
    let base = key.strip_suffix("ToolCall").unwrap_or(key);
    let mut name = base.to_string();
    if let Some(c) = name.get_mut(..1) {
        c.make_ascii_uppercase();
    }
    let args = &body["args"];
    let detail = [
        "command",
        "path",
        "pattern",
        "globPattern",
        "query",
        "url",
        "description",
    ]
    .iter()
    .find_map(|k| args[*k].as_str())
    .unwrap_or("");
    let first = detail.trim().lines().next().unwrap_or("").trim();
    Some((
        name.clone(),
        format!("{name} {first}").trim_end().to_string(),
        body,
    ))
}

fn cursor_result(v: &Value) -> AgentResult {
    let is_error = v["is_error"].as_bool().unwrap_or(false)
        || v["subtype"].as_str().is_some_and(|s| s != "success");
    AgentResult {
        kind: "result".into(),
        session_id: v["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        is_error,
        result: v["result"].as_str().unwrap_or("").to_string(),
        total_cost_usd: 0.0,
        ..Default::default()
    }
}

/// The error result for a call that printed no `result` event: the CLI's own
/// lines, behind a hint about headless mode.
fn cursor_failure(raw: &str, exit_code: Option<i32>) -> AgentResult {
    let text = raw.trim();
    let text = if text.is_empty() {
        format!("no output (exit {exit_code:?})")
    } else {
        text.to_string()
    };
    AgentResult {
        kind: "result".into(),
        is_error: true,
        result: format!("{CURSOR_HEADLESS_HINT}{text}"),
        ..Default::default()
    }
}

impl Adapter for CursorAdapter {
    fn streams(&self) -> bool {
        true
    }

    fn args(&self, cfg: &AgentConfig, req: &Request) -> Vec<String> {
        let mut a: Vec<String> = vec!["-p".into(), "--output-format".into(), "stream-json".into()];
        // `Config::parse` rejects other modes; the two that edit pass --force.
        if matches!(
            cfg.permission_mode.as_str(),
            "acceptEdits" | "bypassPermissions"
        ) {
            a.push("--force".into());
        }
        if let Some(m) = &cfg.model {
            a.extend(["--model".into(), m.clone()]);
        }
        if let Some(id) = req.resume {
            a.extend(["--resume".into(), id.into()]);
        }
        a.extend(cfg.extra_args.iter().cloned());
        // No system-prompt flag: fold it into the prompt, which comes last.
        a.push(if req.system.is_empty() {
            req.prompt.to_string()
        } else {
            format!("{}\n\n{}", req.system, req.prompt)
        });
        a
    }

    fn allowed_tools_note(&self, _cfg: &AgentConfig) -> Option<String> {
        Some("allowed_tools is ignored: cursor-agent cannot enforce it".into())
    }

    fn cost_note(&self, _max_cost_usd: f64) -> Option<String> {
        Some("max_cost_usd cannot stop this card: cursor-agent reports no USD cost".into())
    }

    fn push(&self, collector: &mut Collector, event: &Value) {
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                collector.session_id = event["session_id"].as_str().map(String::from);
                collector.permission_mode = event["permissionMode"].as_str().map(String::from);
            }
            Some("tool_call") => {
                let id = event["call_id"].as_str().unwrap_or_default();
                let Some((name, detail, body)) = cursor_tool(event) else {
                    return;
                };
                match event["subtype"].as_str() {
                    Some("started") => {
                        let turn = collector.turn_for_message("cursor");
                        collector.add_tool(turn, id, name, detail);
                    }
                    Some("completed") => {
                        let r = &body["result"];
                        let failed = ["error", "failure", "rejected"]
                            .iter()
                            .any(|k| !r[*k].is_null());
                        collector.mark_tool_result(id, failed);
                    }
                    _ => {}
                }
            }
            Some("result") => {
                let mut r = cursor_result(event);
                if r.session_id.is_none() {
                    r.session_id = collector.session_id.clone();
                }
                collector.set_result(r);
            }
            _ => {}
        }
    }

    fn feed(&self, event: &Value) -> Vec<String> {
        match event["type"].as_str() {
            Some("assistant") => event["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| crate::feed::text_line(b["text"].as_str().unwrap_or("")))
                .collect(),
            Some("tool_call") if event["subtype"] == "started" => cursor_tool(event)
                .map(|(_, detail, _)| crate::feed::tool_line_of(&detail))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn parse(&self, stdout: &str, exit_ok: bool) -> Result<AgentResult> {
        let found = stdout.lines().rev().find_map(|l| {
            let v: Value = serde_json::from_str(l.trim()).ok()?;
            (v["type"] == "result").then(|| cursor_result(&v))
        });
        Ok(match found {
            Some(mut r) => {
                if !exit_ok {
                    r.is_error = true;
                }
                r
            }
            None => {
                let plain: Vec<&str> = stdout
                    .lines()
                    .filter(|l| serde_json::from_str::<Value>(l.trim()).is_err())
                    .collect();
                cursor_failure(&plain.join("\n"), None)
            }
        })
    }

    fn missing_result(&self, raw: &str, exit_code: Option<i32>) -> Option<AgentResult> {
        Some(cursor_failure(raw, exit_code))
    }
}

fn push_assistant(collector: &mut Collector, event: &Value) {
    let message = &event["message"];
    let id = message["id"].as_str().unwrap_or_default();
    let turn = collector.turn_for_message(id);
    if !message["usage"].is_null() {
        if let Ok(usage) = serde_json::from_value::<Usage>(message["usage"].clone()) {
            collector.set_turn_usage(turn, usage);
        }
    }
    for block in message["content"].as_array().into_iter().flatten() {
        if block["type"] != "tool_use" {
            continue;
        }
        let tool_id = block["id"].as_str().unwrap_or_default();
        let name = block["name"].as_str().unwrap_or("tool").to_string();
        let detail = crate::feed::tool_detail(block);
        collector
            .tool_input
            .insert(tool_id.to_string(), (name.clone(), block["input"].clone()));
        collector.add_tool(turn, tool_id, name, detail);
    }
}

fn push_user(collector: &mut Collector, event: &Value) {
    for block in event["message"]["content"].as_array().into_iter().flatten() {
        if block["type"] != "tool_result" {
            continue;
        }
        let tool_id = block["tool_use_id"].as_str().unwrap_or_default();
        let is_error = block["is_error"] == true;
        collector.mark_tool_result(tool_id, is_error);
        if !is_error {
            continue;
        }
        let text = match &block["content"] {
            Value::String(t) => t.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        if let Some(reason) = classifier_reason(&text) {
            let (name, input) = collector
                .tool_input
                .get(tool_id)
                .cloned()
                .unwrap_or_else(|| ("tool".into(), Value::Null));
            collector.classifier_denials.push(Denial {
                tool_name: name,
                tool_input: input,
                reason: Some(reason),
            });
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

/// A handle to stop a running call: clones share one flag. Setting it makes
/// the agent loop and any running check kill their process group.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A message for a running agent, delivered at its next turn: when a tool call
/// has just finished, the agent is stopped and the next call resumes the same
/// session with the message as its prompt. Clones share one slot. It also
/// carries the session id: given at the start for a resumed run, and set as
/// soon as the agent's init event prints it.
#[derive(Clone, Default)]
pub struct Steer(Arc<SteerInner>);

type OnDeliver = Box<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct SteerInner {
    state: Mutex<SteerState>,
    steerable: bool,
    on_deliver: Option<OnDeliver>,
}

#[derive(Default)]
struct SteerState {
    message: Option<String>,
    session: Option<String>,
}

impl Steer {
    /// `steerable` is false for agents that cannot resume a session; their
    /// messages stay in the slot for the caller to fall back on. `on_deliver`
    /// runs with the text once it was handed to the agent.
    pub fn new(session: Option<String>, steerable: bool, on_deliver: Option<OnDeliver>) -> Self {
        Self(Arc::new(SteerInner {
            state: Mutex::new(SteerState {
                message: None,
                session,
            }),
            steerable,
            on_deliver,
        }))
    }

    pub fn steerable(&self) -> bool {
        self.0.steerable
    }

    /// Queues `text` after any message still waiting.
    pub fn send(&self, text: &str) {
        let mut st = self.0.state.lock().unwrap();
        st.message = Some(match st.message.take() {
            Some(old) => format!("{old}\n\n{text}"),
            None => text.to_string(),
        });
    }

    /// The message nobody took, leaving the slot empty.
    pub fn take_unsent(&self) -> Option<String> {
        self.0.state.lock().unwrap().message.take()
    }

    pub fn session(&self) -> Option<String> {
        self.0.state.lock().unwrap().session.clone()
    }

    fn set_session(&self, id: &str) {
        self.0.state.lock().unwrap().session = Some(id.to_string());
    }

    /// The waiting message, if the session is known and can be resumed.
    fn deliver(&self) -> Option<String> {
        if !self.0.steerable {
            return None;
        }
        let msg = self.0.state.lock().unwrap().message.take()?;
        if let Some(f) = &self.0.on_deliver {
            f(&msg);
        }
        Some(msg)
    }
}

/// True when `event` is a `user` event carrying a tool result: a tool call
/// just ended.
fn ends_tool_call(event: &Value) -> bool {
    event["type"] == "user"
        && event["message"]["content"]
            .as_array()
            .is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"))
}

/// Makes `cmd` the leader of its own process group (Unix), so a cancel can
/// end its descendants too.
pub fn own_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Kills `child`, and its whole process group when it leads one.
pub fn kill_tree(child: &mut Child, grouped: bool) {
    #[cfg(unix)]
    if grouped {
        // `/bin/kill`, not `sh -c "kill ..."`: dash (Debian and Ubuntu's
        // `sh`) rejects the `--` its builtin needs before a negative pid, so
        // the group was never killed there.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = grouped;
    let _ = child.kill();
}

/// Kills the processes of this user still running inside the harn worktree
/// `dir` once its agent call is over, such as `yes >/dev/null &` load an
/// agent started and never stopped. Those left the agent's process group
/// (each shell command gets its own), so [`kill_tree`] does not reach them.
/// Only a path under `.harn/worktrees/` qualifies, so a run in the user's
/// own checkout never touches their shells or editors. Returns the pids
/// killed.
pub fn reap_strays(dir: &Path) -> Vec<u32> {
    if !in_harn_worktree(dir) {
        return Vec::new();
    }
    let Ok(dir) = dir.canonicalize() else {
        return Vec::new();
    };
    let mut keep = vec![std::process::id()];
    #[cfg(unix)]
    keep.push(std::os::unix::process::parent_id());
    let pids = strays(&process_cwds(), &dir, &keep);
    if !pids.is_empty() {
        let _ = Command::new("kill")
            .arg("-KILL")
            .args(pids.iter().map(u32::to_string))
            .stderr(Stdio::null())
            .status();
    }
    pids
}

fn in_harn_worktree(dir: &Path) -> bool {
    let parts: Vec<_> = dir.components().map(|c| c.as_os_str()).collect();
    parts
        .windows(3)
        .any(|w| w[0] == crate::git::HARN_DIR && w[1] == "worktrees" && !w[2].is_empty())
}

/// The pids in `procs` whose working directory is `dir` or below it, less
/// those in `keep`.
fn strays(procs: &[(u32, PathBuf)], dir: &Path, keep: &[u32]) -> Vec<u32> {
    procs
        .iter()
        .filter(|(pid, cwd)| !keep.contains(pid) && cwd.starts_with(dir))
        .map(|(pid, _)| *pid)
        .collect()
}

/// The working directory of every process this user can see.
fn process_cwds() -> Vec<(u32, PathBuf)> {
    if let Ok(entries) = std::fs::read_dir("/proc") {
        let found: Vec<_> = entries
            .flatten()
            .filter_map(|e| {
                let pid = e.file_name().to_str()?.parse().ok()?;
                Some((pid, std::fs::read_link(e.path().join("cwd")).ok()?))
            })
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    let uid = Command::new("id").arg("-u").output();
    let Ok(uid) = uid else { return Vec::new() };
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_string();
    let out = Command::new("lsof")
        .args(["-a", "-d", "cwd", "-u", &uid, "-Fpn"])
        .stderr(Stdio::null())
        .output();
    out.map(|o| parse_lsof_cwds(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// Reads `lsof -Fpn` output: a `p<pid>` line, then `n<path>` for its cwd.
fn parse_lsof_cwds(out: &str) -> Vec<(u32, PathBuf)> {
    let mut found = Vec::new();
    let mut pid = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(n), Some(p)) = (line.strip_prefix('n'), pid) {
            found.push((p, PathBuf::from(n)));
        }
    }
    found
}

pub struct Request<'a> {
    pub prompt: &'a str,
    /// Appended to Claude Code's own system prompt.
    pub system: &'a str,
    /// Continue this session instead of starting a new one (retries).
    pub resume: Option<&'a str>,
    /// Set for attempts the approver takes part in (see [`ApproverRun`]).
    pub approver: Option<ApproverRun<'a>>,
}

/// What the approver hook needs for one agent call.
#[derive(Debug, Clone, Copy)]
pub struct ApproverRun<'a> {
    /// The card's title and a slice of its spec; never tool output.
    pub task: &'a str,
    /// File the hook appends its decisions to.
    pub log: &'a Path,
}

/// The shell command Claude Code runs for the `PermissionRequest` hook: this
/// very binary, so there is nothing else to install.
fn hook_command() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "harn".into());
    let plain = exe
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+:@".contains(c));
    let exe = if plain {
        exe
    } else {
        format!("'{}'", exe.replace('\'', "'\\''"))
    };
    format!("{exe} hook permission")
}

/// Whether this call has the approver hook.
fn approver_on(cfg: &AgentConfig, req: &Request) -> bool {
    // The hook is this binary, which a container does not have.
    cfg.approver == Approver::Jev && req.approver.is_some() && cfg.container.is_none()
}

/// Whether Claude Code's own sandbox is turned on: asked for, startable, and
/// not redundant (a container is already the boundary).
fn sandbox_on(cfg: &AgentConfig) -> bool {
    cfg.sandbox && cfg.container.is_none() && sandbox_unavailable().is_none()
}

/// The program and arguments that start the agent: the CLI itself, or
/// `docker exec ...` running it in the card's container with `cfg.env`.
fn agent_command(cfg: &AgentConfig, req: &Request) -> (String, Vec<String>) {
    let args = adapter_for(cfg.kind).args(cfg, req);
    match &cfg.container {
        None => (cfg.command.clone(), args),
        Some(c) => {
            let envs: Vec<(String, String)> = cfg
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut a = crate::container::exec_args(c, &envs, &cfg.command, &args);
            // Provider keys go by name (`-e NAME`): the value comes from
            // docker's own environment (see `run_events`), not the argv.
            let at = 3 + 2 * envs.len();
            for (i, k) in cfg.provider_env.0.keys().enumerate() {
                a.splice(at + 2 * i..at + 2 * i, ["-e".to_string(), k.clone()]);
            }
            ("docker".into(), a)
        }
    }
}

/// The argument list for `claude`, without the program name.
///
/// `--allowedTools` is variadic, so it goes first (the next `--flag` ends it),
/// and the prompt goes last, right after `-p`.
fn claude_args(cfg: &AgentConfig, req: &Request) -> Vec<String> {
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
    if let Some(e) = cfg
        .effort
        .as_deref()
        .and_then(|l| ClaudeAdapter.effort_args(l))
    {
        a.extend(e);
    }
    if let Some(id) = req.resume {
        a.extend(["--resume".into(), id.into()]);
    }
    if !req.system.is_empty() {
        a.extend(["--append-system-prompt".into(), req.system.into()]);
    }
    let sandboxed = sandbox_on(cfg);
    let hooked = approver_on(cfg, req);
    if sandboxed || hooked {
        let mut settings = if sandboxed {
            sandbox_settings()
        } else {
            serde_json::json!({})
        };
        if hooked {
            settings["hooks"] = serde_json::json!({
                "PermissionRequest": [{
                    "hooks": [{ "type": "command", "command": hook_command(), "timeout": 20 }]
                }]
            });
        }
        a.extend(["--settings".into(), settings.to_string()]);
    }
    a.extend(cfg.extra_args.iter().cloned());
    a.extend(["-p".into(), req.prompt.into()]);
    a
}

/// Hosts a sandboxed agent may reach: package registries, GitHub for git
/// dependencies, and the API.
pub const SANDBOX_DOMAINS: &[&str] = &[
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "registry.npmjs.org",
    "github.com",
    "api.anthropic.com",
];

/// Claude Code settings that turn its sandbox on for the agent's shell. The
/// sandbox already allows writes in the working directory (the card's
/// worktree, with its own `target/`); the package caches are added here.
/// Commands may not opt out of it, and sandboxed ones run without a prompt.
pub fn sandbox_settings() -> Value {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut write: Vec<String> = [
        ".cargo/registry",
        ".cargo/git",
        ".cargo/.package-cache",
        ".cargo/.package-cache-mutate",
        ".cargo/.global-cache",
        ".npm",
    ]
    .iter()
    .map(|p| format!("{home}/{p}"))
    .collect();
    if let Ok(t) = std::env::var("CARGO_TARGET_DIR") {
        write.push(t);
    }
    serde_json::json!({
        "sandbox": {
            "enabled": true,
            "autoAllowBashIfSandboxed": true,
            "allowUnsandboxedCommands": false,
            "filesystem": { "allowWrite": write },
            "network": { "allowedDomains": SANDBOX_DOMAINS },
        }
    })
}

/// Why Claude Code's sandbox cannot start here, or None when it can: macOS
/// needs `sandbox-exec`, Linux `bwrap` and `socat`.
pub fn sandbox_unavailable() -> Option<String> {
    let on_path = |name: &str| {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
    };
    match std::env::consts::OS {
        "macos" if Path::new("/usr/bin/sandbox-exec").is_file() => None,
        "macos" => Some("sandbox-exec is missing".into()),
        "linux" => {
            let missing: Vec<&str> = ["bwrap", "socat"]
                .into_iter()
                .filter(|n| !on_path(n))
                .collect();
            (!missing.is_empty()).then(|| format!("{} not installed", missing.join(" and ")))
        }
        os => Some(format!("not supported on {os}")),
    }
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

/// The latest observation per window kind ("five_hour", "seven_day", ...), so
/// an event for one window never overwrites what was last seen for another.
static RATE_LIMITS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, RateLimit>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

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
/// Windows are tracked separately (see [`RATE_LIMITS`]); this picks the most
/// recently observed one still worth showing, for callers that only want one.
pub fn rate_limit(now: u64) -> Option<RateLimit> {
    RATE_LIMITS
        .lock()
        .unwrap()
        .values()
        .filter(|r| r.worth_showing(now))
        .max_by_key(|r| r.at)
        .cloned()
}

/// Every window's last observation, regardless of whether it is still worth
/// showing: callers that decide per-window (like finish mode) need the raw
/// data, including a reset that has already passed.
pub fn rate_limits() -> Vec<RateLimit> {
    RATE_LIMITS.lock().unwrap().values().cloned().collect()
}

/// An agent call stopped by the plan's limit, as an error a caller can tell
/// apart: it is a wait, not a failure of the work.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitHit {
    /// Epoch ms, when known.
    pub reset: Option<u64>,
    pub message: String,
}

impl std::fmt::Display for LimitHit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for LimitHit {}

/// When a call was stopped by the plan's usage or rate limit, when it
/// resets: `Some(Some(epoch_ms))` when known, `Some(None)` when not. The
/// CLI's `rate_limit_event` with status "rejected" decides on its own; the
/// error text is the fallback.
pub fn limit_hit(res: &AgentResult, now: u64) -> Option<Option<u64>> {
    if let Some(r) = res.rate_limit.as_ref().filter(|r| r.status == "rejected") {
        let from_text = usage_limit_at(&res.result, now).flatten();
        return Some(r.resets_at.or(from_text));
    }
    if !res.is_error {
        return None;
    }
    usage_limit_at(&res.result, now)
}

/// If an agent error is the provider's usage or rate limit, when it resets:
/// `Some(Some(epoch_ms))` when the message says, `Some(None)` when it does
/// not. `None` for any other error.
pub fn usage_limit(message: &str) -> Option<Option<u64>> {
    usage_limit_at(message, crate::runlog::now_ms() as u64)
}

fn usage_limit_at(message: &str, now: u64) -> Option<Option<u64>> {
    let m = message.to_lowercase();
    let hit = [
        "usage limit",
        "session limit",
        "weekly limit",
        "limit reached",
        "rate limit",
        "rate_limit",
        "overloaded",
        "429",
        "quota",
    ]
    .iter()
    .any(|k| m.contains(k))
        || (m.contains("hit your") && m.contains("limit"));
    if !hit {
        return None;
    }
    // `Claude AI usage limit reached|1767225600`: seconds since the epoch.
    let stamp = message
        .rsplit_once('|')
        .and_then(|(_, n)| n.trim().parse::<u64>().ok())
        .map(|s| if s < 1_000_000_000_000 { s * 1000 } else { s });
    // `resets 12am (America/Sao_Paulo)`, `resets 3pm`, `resets 3:30pm`.
    Some(stamp.or_else(|| {
        let (h, min, tz) = parse_resets(&m)?;
        let offset = utc_offset_minutes(tz.as_deref())?;
        Some(next_clock(now, offset, h, min))
    }))
}

/// The hour (0-23), minute and time zone of a "resets 3pm (Area/City)".
fn parse_resets(m: &str) -> Option<(u32, u32, Option<String>)> {
    let rest = &m[m.find("resets ")? + "resets ".len()..];
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
        .collect();
    let (clock, pm) = if let Some(c) = word.strip_suffix("pm") {
        (c, true)
    } else {
        (word.strip_suffix("am")?, false)
    };
    let (h, min) = match clock.split_once(':') {
        Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None => (clock.parse::<u32>().ok()?, 0),
    };
    if !(1..=12).contains(&h) || min > 59 {
        return None;
    }
    let h = h % 12 + if pm { 12 } else { 0 };
    // The zone keeps its case in the original text, but IANA names are
    // looked up case-sensitively: rebuild it from the lowercased one.
    let tz = rest
        .split_once('(')
        .and_then(|(_, t)| t.split_once(')'))
        .map(|(t, _)| {
            t.split('/')
                .map(|part| {
                    part.split('_')
                        .map(|w| {
                            let mut c = w.chars();
                            c.next()
                                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                                .unwrap_or_default()
                        })
                        .collect::<Vec<_>>()
                        .join("_")
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .filter(|t| !t.is_empty());
    Some((h, min, tz))
}

/// Minutes east of UTC now, for `tz` (an IANA name) or the system's zone.
fn utc_offset_minutes(tz: Option<&str>) -> Option<i64> {
    let mut cmd = Command::new("date");
    cmd.arg("+%z");
    if let Some(tz) = tz {
        cmd.env("TZ", tz);
    }
    let out = cmd.output().ok()?;
    let z = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (sign, digits) = match z.split_at_checked(1)? {
        ("-", d) => (-1, d),
        ("+", d) => (1, d),
        _ => return None,
    };
    let h: i64 = digits.get(..2)?.parse().ok()?;
    let m: i64 = digits.get(2..4)?.parse().ok()?;
    Some(sign * (h * 60 + m))
}

/// The next time after `now` (epoch ms) the clock reads `hour:minute` in a
/// zone `offset` minutes east of UTC.
fn next_clock(now: u64, offset: i64, hour: u32, minute: u32) -> u64 {
    const DAY: i64 = 86_400_000;
    let local = now as i64 + offset * 60_000;
    let midnight = local - local.rem_euclid(DAY);
    let mut at = midnight + (hour as i64 * 60 + minute as i64) * 60_000;
    if at <= local {
        at += DAY;
    }
    (at - offset * 60_000) as u64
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
    run_cancel(dir, cfg, req, on_feed, None)
}

/// [`run`] that also stops, killing the agent's process group, once `cancel`
/// is set.
pub fn run_cancel(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_feed: &mut dyn FnMut(&str),
    cancel: Option<&Cancel>,
) -> Result<AgentResult> {
    run_steered(dir, cfg, req, on_feed, cancel, None)
}

/// [`run_cancel`] that also hands a message from `steer` to the agent at its
/// next turn: the call ends early with `AgentResult::steered` set.
pub fn run_steered(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_feed: &mut dyn FnMut(&str),
    cancel: Option<&Cancel>,
    steer: Option<&Steer>,
) -> Result<AgentResult> {
    let min = |m: u64| Duration::from_secs(m * 60);
    let adapter = adapter_for(cfg.kind);
    let mut on_event = |event: &Value| {
        for l in adapter.feed(event) {
            on_feed(&l);
        }
    };
    run_events(
        dir,
        cfg,
        req,
        &mut on_event,
        min(cfg.timeout_minutes),
        min(cfg.idle_minutes),
        cancel,
        steer,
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
    let adapter = adapter_for(cfg.kind);
    let mut on_event = |event: &Value| {
        for l in adapter.feed(event) {
            on_feed(&l);
        }
    };
    run_events(dir, cfg, req, &mut on_event, total, idle, None, None)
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
        None,
        None,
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

#[allow(clippy::too_many_arguments)]
fn run_events(
    dir: &Path,
    cfg: &AgentConfig,
    req: &Request,
    on_event: &mut dyn FnMut(&Value),
    total: Duration,
    idle: Duration,
    cancel: Option<&Cancel>,
    steer: Option<&Steer>,
) -> Result<AgentResult> {
    let start = Instant::now();
    let adapter = adapter_for(cfg.kind);
    let (program, args) = agent_command(cfg, req);
    let mut cmd = Command::new(&program);
    // In a container, `docker exec` passes `cfg.env` itself and the parent's
    // session variables never get in.
    if cfg.container.is_none() {
        for var in inherited_session_vars(std::env::vars(), &cfg.keep_env) {
            cmd.env_remove(var);
        }
        cmd.envs(&cfg.env);
    }
    // The chosen provider's key, for this call only; `docker exec -e NAME`
    // reads it from here too.
    cmd.envs(&cfg.provider_env.0);
    if let (true, Some(run)) = (approver_on(cfg, req), &req.approver) {
        // The API key is not set here: the hook reads it from the
        // environment harn already has, or the key file.
        cmd.env("HARN_APPROVER", cfg.approver.as_str())
            .env(
                "HARN_APPROVER_THRESHOLD",
                cfg.approver_threshold.to_string(),
            )
            .env("HARN_APPROVER_TASK", run.task)
            .env("HARN_APPROVER_LOG", run.log);
    }
    let grouped = cancel.is_some() || steer.is_some();
    if grouped {
        own_group(&mut cmd);
    }
    let mut child = cmd
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("failed to start `{program}`; is it installed and on PATH?"))?;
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
    let streams_json = adapter.streams();
    let mut steered = None;
    // Codex prints plain text, not `stream-json` events: there is nothing to
    // feed the collector or `on_event`, so its lines are just kept for the
    // final result.
    let mut raw_output = String::new();
    loop {
        if cancel.is_some_and(Cancel::is_set) {
            kill_tree(&mut child, grouped);
            killed = Some("stopped by you".to_string());
            break;
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                last = Instant::now();
                if !streams_json {
                    raw_output.push_str(&line);
                    raw_output.push('\n');
                    continue;
                }
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    // Not an event: a CLI's own message, kept for a failed call.
                    if raw_output.len() < 16 * 1024 {
                        raw_output.push_str(&line);
                        raw_output.push('\n');
                    }
                    continue;
                };
                collector.push(adapter.as_ref(), &event);
                on_event(&event);
                if let (Some(st), Some(id)) = (steer, collector.session_id.as_deref()) {
                    st.set_session(id);
                    if ends_tool_call(&event) {
                        if let Some(msg) = st.deliver() {
                            kill_tree(&mut child, grouped);
                            steered = Some(msg);
                            break;
                        }
                    }
                }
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
                    kill_tree(&mut child, grouped);
                    killed = why;
                    break;
                }
            }
        }
    }
    let status = child.wait()?;
    if let Some(msg) = steered {
        let mut res = collector.result.take().unwrap_or_default();
        res.session_id = collector.session_id.clone();
        res.steered = Some(msg);
        res.duration_ms = start.elapsed().as_millis();
        collector.finish(&mut res);
        return Ok(res);
    }
    if let Some(why) = killed {
        let mut res = collector.result.take().unwrap_or_default();
        res.is_error = true;
        res.result = why;
        res.duration_ms = start.elapsed().as_millis();
        collector.finish(&mut res);
        return Ok(res);
    }
    if !streams_json {
        let mut res = adapter.parse(&raw_output, status.success())?;
        res.duration_ms = start.elapsed().as_millis();
        return Ok(res);
    }
    // Stopped by the plan's limit before it could print a result.
    let rejected = collector
        .rate_limit
        .as_ref()
        .is_some_and(|r| r.status == "rejected");
    if collector.result.is_none() && rejected {
        collector.result = Some(AgentResult {
            is_error: true,
            result: "Claude usage limit reached".into(),
            ..Default::default()
        });
    }
    if collector.result.is_none() {
        collector.result = adapter.missing_result(&raw_output, status.code());
    }
    let Some(mut res) = collector.result.take() else {
        bail!(
            "agent did not print a JSON result (exit {:?})",
            status.code()
        );
    };
    res.duration_ms = start.elapsed().as_millis();
    collector.finish(&mut res);
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsof_cwd_lines() {
        let out = "p12\nfcwd\nn/a/b\np34\nfcwd\nn/c d\n";
        assert_eq!(
            parse_lsof_cwds(out),
            vec![(12, PathBuf::from("/a/b")), (34, PathBuf::from("/c d"))]
        );
    }

    #[test]
    fn strays_are_inside_dir_and_not_kept() {
        let procs = vec![
            (1, PathBuf::from("/r/.harn/worktrees/x")),
            (2, PathBuf::from("/r/.harn/worktrees/x/sub")),
            (3, PathBuf::from("/r/.harn/worktrees/x-2")),
            (4, PathBuf::from("/r")),
            (5, PathBuf::from("/r/.harn/worktrees/x")),
        ];
        let dir = Path::new("/r/.harn/worktrees/x");
        assert_eq!(strays(&procs, dir, &[5]), vec![1, 2]);
    }

    #[test]
    fn only_harn_worktrees_are_reaped() {
        assert!(in_harn_worktree(Path::new("/r/.harn/worktrees/x")));
        assert!(!in_harn_worktree(Path::new("/r")));
        assert!(!in_harn_worktree(Path::new("/r/.harn/worktrees")));
        assert!(reap_strays(Path::new("/")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn reap_strays_kills_a_left_behind_background_process() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join(".harn/worktrees/card");
        std::fs::create_dir_all(&wt).unwrap();
        let out = Command::new("sh")
            .args(["-c", "sleep 300 >/dev/null 2>&1 & echo $!"])
            .current_dir(&wt)
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let alive = || {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(alive());
        assert!(reap_strays(&wt).contains(&pid));
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !alive()
        });
        assert!(gone, "sleep {pid} still running");
    }

    #[test]
    fn classifier_refusals_carry_their_reason_and_the_mode_is_kept() {
        let mut c = Collector::default();
        let a = ClaudeAdapter;
        c.push(
            &a,
            &serde_json::json!({"type":"system","subtype":"init","permissionMode":"auto"}),
        );
        c.push(
            &a,
            &serde_json::json!({"type":"assistant","message":{"id":"m1","content":[
            {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"git push --force"}}]}}),
        );
        c.push(&a, &serde_json::json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t1","is_error":true,"content":
             "Permission for this action was denied by the Claude Code auto mode classifier. Reason: [Undermining Oversight]. If you have other tasks..."}]}}));
        let mut res = AgentResult::default();
        c.finish(&mut res);
        assert_eq!(res.permission_mode.as_deref(), Some("auto"));
        assert_eq!(res.permission_denials.len(), 1);
        let d = &res.permission_denials[0];
        assert_eq!(d.tool_name, "Bash");
        assert_eq!(d.tool_input["command"], "git push --force");
        assert_eq!(d.reason.as_deref(), Some("Undermining Oversight"));
        assert_eq!(classifier_reason("boom"), None);
    }

    fn plain_req() -> Request<'static> {
        Request {
            prompt: "p",
            system: "",
            resume: None,
            approver: None,
        }
    }

    #[test]
    fn effort_reaches_each_adapter_in_its_own_flag() {
        let mut cfg = AgentConfig::default();
        let has = |a: &[String], pair: [&str; 2]| a.windows(2).any(|w| w == pair);
        let plain = ClaudeAdapter.args(&cfg, &plain_req());
        assert!(!plain.iter().any(|s| s == "--effort"));
        cfg.effort = Some("high".into());
        assert!(has(
            &ClaudeAdapter.args(&cfg, &plain_req()),
            ["--effort", "high"]
        ));

        let mut cfg = AgentConfig {
            kind: AgentKind::Codex,
            ..AgentConfig::default()
        };
        let plain = CodexAdapter.args(&cfg, &plain_req());
        assert!(!plain.iter().any(|s| s.contains("model_reasoning_effort")));
        cfg.effort = Some("low".into());
        assert!(has(
            &CodexAdapter.args(&cfg, &plain_req()),
            ["-c", "model_reasoning_effort=\"low\""]
        ));
    }

    struct NoEffort;
    impl Adapter for NoEffort {
        fn args(&self, _: &AgentConfig, _: &Request) -> Vec<String> {
            Vec::new()
        }
        fn push(&self, _: &mut Collector, _: &Value) {}
        fn feed(&self, _: &Value) -> Vec<String> {
            Vec::new()
        }
        fn parse(&self, _: &str, _: bool) -> Result<AgentResult> {
            Ok(AgentResult::default())
        }
    }

    #[test]
    fn an_adapter_without_effort_gets_a_note_only_when_effort_is_set() {
        let mut cfg = AgentConfig::default();
        assert_eq!(effort_note(&NoEffort, &cfg), None);
        cfg.effort = Some("high".into());
        let note = effort_note(&NoEffort, &cfg).unwrap();
        assert!(note.contains("ignored"));
        assert_eq!(effort_note(&ClaudeAdapter, &cfg), None);
    }

    #[test]
    fn without_a_container_the_command_is_the_agent_itself() {
        let cfg = AgentConfig::default();
        let (program, args) = agent_command(&cfg, &plain_req());
        assert_eq!(program, "claude");
        assert_eq!(args, claude_args(&cfg, &plain_req()));
    }

    #[test]
    fn with_a_container_the_agent_runs_through_docker_exec() {
        let mut cfg = AgentConfig::default();
        cfg.env.insert("FOO".into(), "bar".into());
        cfg.container = Some(crate::container::Container {
            name: "harn-x".into(),
            workdir: "/w/x".into(),
            ..Default::default()
        });
        let inner = claude_args(&cfg, &plain_req());
        let (program, args) = agent_command(&cfg, &plain_req());
        assert_eq!(program, "docker");
        assert_eq!(args[..6], ["exec", "-w", "/w/x", "-e", "FOO=bar", "harn-x"]);
        assert_eq!(args[6], "claude");
        assert_eq!(args[7..], inner[..]);
    }

    #[test]
    fn a_container_skips_the_claude_sandbox_settings() {
        let mut cfg = AgentConfig {
            sandbox: true,
            ..AgentConfig::default()
        };
        // Where the sandbox can start it is on without a container...
        assert_eq!(sandbox_on(&cfg), sandbox_unavailable().is_none());
        // ...and never with one, so no `--settings` goes to the agent.
        cfg.container = Some(crate::container::Container {
            name: "harn-x".into(),
            workdir: "/w/x".into(),
            ..Default::default()
        });
        assert!(!sandbox_on(&cfg));
        assert!(!claude_args(&cfg, &plain_req()).contains(&"--settings".to_string()));
    }

    fn settings_of(a: &[String]) -> Option<Value> {
        let i = a.iter().position(|x| x == "--settings")?;
        serde_json::from_str(&a[i + 1]).ok()
    }

    #[test]
    fn approver_adds_the_hook_to_the_settings() {
        let log = std::path::PathBuf::from("/tmp/a.jsonl");
        let req = Request {
            prompt: "p",
            system: "",
            resume: None,
            approver: Some(ApproverRun {
                task: "t",
                log: &log,
            }),
        };
        let plain = Request {
            prompt: "p",
            system: "",
            resume: None,
            approver: None,
        };
        // Off: no hook, the args are what they were.
        let mut cfg = AgentConfig::default();
        assert_eq!(claude_args(&cfg, &req), claude_args(&cfg, &plain));
        assert!(!claude_args(&cfg, &req).contains(&"--settings".to_string()));
        // Jev alone: one --settings with only the hook.
        cfg.approver = Approver::Jev;
        let v = settings_of(&claude_args(&cfg, &req)).unwrap();
        let cmd = v["hooks"]["PermissionRequest"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(cmd.ends_with(" hook permission"), "{cmd}");
        assert!(v.get("sandbox").is_none());
        // Without the run's details there is nothing to hook.
        assert!(settings_of(&claude_args(&cfg, &plain)).is_none());
        // Jev with the sandbox: merged into one JSON.
        cfg.sandbox = true;
        let a = claude_args(&cfg, &req);
        assert_eq!(a.iter().filter(|x| *x == "--settings").count(), 1);
        if sandbox_unavailable().is_none() {
            let v = settings_of(&a).unwrap();
            assert_eq!(v["sandbox"]["enabled"], true);
            assert!(v["hooks"]["PermissionRequest"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .ends_with(" hook permission"));
        }
    }

    #[test]
    fn sandbox_goes_in_settings_only_when_asked() {
        let req = Request {
            prompt: "p",
            system: "",
            resume: None,
            approver: None,
        };
        let mut cfg = AgentConfig::default();
        assert!(!claude_args(&cfg, &req).contains(&"--settings".to_string()));
        cfg.sandbox = true;
        let a = claude_args(&cfg, &req);
        if sandbox_unavailable().is_none() {
            let i = a.iter().position(|x| x == "--settings").unwrap();
            let v: Value = serde_json::from_str(&a[i + 1]).unwrap();
            assert_eq!(v["sandbox"]["enabled"], true);
            assert_eq!(v["sandbox"]["autoAllowBashIfSandboxed"], true);
            assert_eq!(v["sandbox"]["allowUnsandboxedCommands"], false);
            assert!(v["sandbox"]["network"]["allowedDomains"]
                .as_array()
                .unwrap()
                .contains(&"index.crates.io".into()));
            assert!(v["sandbox"]["filesystem"]["allowWrite"][0]
                .as_str()
                .unwrap()
                .ends_with("/.cargo/registry"));
            // The allowed tools still go along, for a sandbox that fails.
            assert_eq!(a[0], "--allowedTools");
        }
    }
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
        c.push(&ClaudeAdapter, &ev);
        assert_eq!(rate_limit(1).unwrap().status, "allowed_warning");
    }

    #[test]
    fn tracks_the_latest_observation_per_window_kind() {
        // Kinds unique to this test: `RATE_LIMITS` is process-global, and
        // other tests (e.g. `reads_the_rate_limit_event`) also write
        // "five_hour"/"seven_day" and run concurrently.
        let window_a = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "rejected", "resetsAt": 1767225600, "rateLimitType": "test_window_a", "utilization": 1.0
        }});
        let window_b = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1767400000, "rateLimitType": "test_window_b", "utilization": 0.85
        }});
        let mut c = Collector::default();
        c.push(&ClaudeAdapter, &window_a);
        c.push(&ClaudeAdapter, &window_b);
        let kinds: std::collections::HashSet<Option<String>> =
            rate_limits().into_iter().map(|r| r.kind).collect();
        assert!(kinds.contains(&Some("test_window_a".to_string())));
        assert!(kinds.contains(&Some("test_window_b".to_string())));
        // A later test_window_b event does not clobber the earlier
        // test_window_a one.
        let still_there = rate_limits()
            .into_iter()
            .find(|r| r.kind.as_deref() == Some("test_window_a"))
            .unwrap();
        assert_eq!(still_there.status, "rejected");
    }

    #[test]
    fn spots_usage_limits() {
        assert_eq!(
            usage_limit("Claude AI usage limit reached|1767225600"),
            Some(Some(1_767_225_600_000))
        );
        // A clock time is read as the next time it comes around.
        assert!(matches!(
            usage_limit("5-hour limit reached ∙ resets 3pm"),
            Some(Some(_))
        ));
        assert_eq!(usage_limit("API Error: 429 rate_limit_error"), Some(None));
        assert_eq!(usage_limit("tool failed: file not found"), None);
    }

    #[test]
    fn reads_the_session_limit_and_its_reset_time() {
        let msg = "You've hit your session limit · resets 12am (America/Sao_Paulo)";
        // 2026-12-01 23:40 in São Paulo (UTC-3) is 02:40 UTC on the 2nd.
        let now = 1_796_179_200_000; // 2026-12-02T02:40:00Z
        let at = usage_limit_at(msg, now).unwrap().unwrap();
        assert_eq!(at, 1_796_180_400_000, "midnight in São Paulo, 03:00 UTC");
        assert_eq!(parse_resets("resets 3:30pm"), Some((15, 30, None)));
        assert_eq!(parse_resets("resets 12pm"), Some((12, 0, None)));
        assert_eq!(parse_resets("resets soon"), None);
        assert_eq!(next_clock(0, 0, 0, 0), 86_400_000, "strictly after now");
        assert!(usage_limit("You've hit your weekly limit").is_some());

        // The CLI's own event decides, even when the text says nothing.
        let mut res = AgentResult {
            is_error: true,
            result: "something went wrong".into(),
            ..Default::default()
        };
        assert_eq!(limit_hit(&res, now), None);
        res.rate_limit = RateLimit::parse(
            &serde_json::json!({"status": "rejected", "resetsAt": 1_796_180_400}),
            now,
        );
        assert_eq!(limit_hit(&res, now), Some(Some(1_796_180_400_000)));
        res.result = msg.into();
        res.rate_limit = None;
        assert_eq!(limit_hit(&res, now), Some(Some(1_796_180_400_000)));
    }

    #[test]
    #[cfg(unix)]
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
            approver: None,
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
    #[cfg(unix)]
    fn a_cancel_kills_the_agent_and_its_children() {
        use std::os::unix::fs::PermissionsExt;
        let alive = |pid: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(format!("kill -0 {pid} 2>/dev/null"))
                .status()
                .unwrap()
                .success()
        };
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("child.pid");
        let script = d.path().join("agent");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 300 &\necho $! > '{}'\necho $$ > '{}.agent'\nwait\n",
                pidfile.display(),
                pidfile.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            ..AgentConfig::default()
        };
        let cancel = Cancel::new();
        let handle = {
            let (cancel, pidfile) = (cancel.clone(), pidfile.clone());
            std::thread::spawn(move || {
                let agent = pidfile.with_extension("pid.agent");
                while std::fs::read_to_string(&pidfile).is_err() || !agent.exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::thread::sleep(Duration::from_millis(100));
                cancel.cancel();
            })
        };
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
            approver: None,
        };
        let t = Instant::now();
        let res = run_cancel(d.path(), &cfg, &req, &mut |_| {}, Some(&cancel)).unwrap();
        handle.join().unwrap();
        assert!(res.is_error);
        assert_eq!(res.result, "stopped by you");
        assert!(t.elapsed() < Duration::from_secs(3));
        let child = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        let agent = std::fs::read_to_string(pidfile.with_extension("pid.agent"))
            .unwrap()
            .trim()
            .to_string();
        let deadline = Instant::now() + Duration::from_secs(3);
        while (alive(&child) || alive(&agent)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(&child), "the child survived the cancel");
        assert!(!alive(&agent), "the agent survived the cancel");
    }

    #[test]
    #[cfg(unix)]
    fn a_steer_message_stops_the_agent_after_a_tool_call_and_resumes_the_session() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("args.log");
        let script = d.path().join("agent");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in *--resume*) echo '{{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"s1\"}}'; exit 0;; esac\necho '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}}'\necho '{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"x\"}}]}}}}'\nsleep 30\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            ..AgentConfig::default()
        };
        let delivered = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&delivered);
        let steer = Steer::new(
            None,
            true,
            Some(Box::new(move |m| seen.lock().unwrap().push(m.to_string()))),
        );
        steer.send("use tabs");
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
            approver: None,
        };
        let t = Instant::now();
        let res = run_steered(d.path(), &cfg, &req, &mut |_| {}, None, Some(&steer)).unwrap();
        assert!(t.elapsed() < Duration::from_secs(10));
        assert_eq!(res.steered.as_deref(), Some("use tabs"));
        assert_eq!(res.session_id.as_deref(), Some("s1"));
        assert_eq!(steer.session().as_deref(), Some("s1"));
        assert_eq!(*delivered.lock().unwrap(), vec!["use tabs".to_string()]);
        let req = Request {
            prompt: "use tabs",
            resume: Some("s1"),
            ..req
        };
        let res = run_steered(d.path(), &cfg, &req, &mut |_| {}, None, Some(&steer)).unwrap();
        assert_eq!(res.steered, None);
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(args.lines().nth(1).unwrap().contains("--resume s1"));
        assert!(args.lines().nth(1).unwrap().ends_with("-p use tabs"));
    }

    #[test]
    fn a_steer_message_for_an_agent_that_cannot_resume_stays_queued() {
        let steer = Steer::new(None, false, None);
        steer.send("a");
        steer.send("b");
        assert_eq!(steer.deliver(), None);
        assert_eq!(steer.take_unsent().as_deref(), Some("a\n\nb"));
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
        let a = ClaudeAdapter.args(
            &cfg,
            &Request {
                prompt: "do it",
                system: "ctx",
                resume: Some("s1"),
                approver: None,
            },
        );
        let s = a.join(" ");
        assert!(s.starts_with(
            "--allowedTools Bash(cargo *) Bash(git status *) Bash(git diff *) Bash(git log *)"
        ));
        assert!(s.contains("Bash(git ls-files *) --output-format stream-json --verbose"));
        assert!(s.ends_with("--model sonnet --resume s1 --append-system-prompt ctx -p do it"));
        let a = ClaudeAdapter.args(
            &AgentConfig::default(),
            &Request {
                prompt: "x",
                system: "",
                resume: None,
                approver: None,
            },
        );
        assert!(!a.contains(&"--append-system-prompt".to_string()));
        assert!(!a.contains(&"--resume".to_string()));
    }

    #[test]
    fn codex_adapter_builds_args() {
        let cfg = AgentConfig {
            kind: AgentKind::Codex,
            model: Some("gpt-5-codex".into()),
            permission_mode: "acceptEdits".into(),
            ..AgentConfig::default()
        };
        let a = CodexAdapter.args(
            &cfg,
            &Request {
                prompt: "do it",
                system: "ctx",
                resume: Some("ignored"),
                approver: None,
            },
        );
        assert_eq!(
            a,
            [
                "exec",
                "--skip-git-repo-check",
                "--full-auto",
                "--model",
                "gpt-5-codex",
                "ctx\n\ndo it",
            ]
        );
    }

    fn amp_req<'a>(system: &'a str, resume: Option<&'a str>) -> Request<'a> {
        Request {
            prompt: "do it",
            system,
            resume,
            approver: None,
        }
    }

    fn amp_cfg(mode: &str) -> AgentConfig {
        AgentConfig {
            kind: AgentKind::Amp,
            command: "amp".into(),
            permission_mode: mode.into(),
            ..AgentConfig::default()
        }
    }

    #[test]
    fn amp_adapter_builds_args() {
        let a = AmpAdapter.args(&amp_cfg("acceptEdits"), &amp_req("ctx", None));
        assert_eq!(a, ["--execute", "ctx\n\ndo it", "--stream-json"]);
        let a = AmpAdapter.args(&amp_cfg("bypassPermissions"), &amp_req("", Some("T-1")));
        assert_eq!(
            a,
            [
                "threads",
                "continue",
                "T-1",
                "--execute",
                "do it",
                "--stream-json",
                "--dangerously-allow-all"
            ]
        );
        assert!(!a.iter().any(|x| x == "--stream-json-thinking"));
    }

    const AMP_INIT: &str =
        r#"{"type":"system","subtype":"init","cwd":"/x","session_id":"T-1","tools":[]}"#;
    const AMP_TOOL: &str = r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":3,"output_tokens":2},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},"session_id":"T-1"}"#;
    const AMP_TOOL_ERR: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"nope","is_error":true}]},"session_id":"T-1"}"#;
    const AMP_OK: &str = r#"{"type":"result","subtype":"success","duration_ms":5,"is_error":false,"num_turns":2,"result":"All done","session_id":"T-1"}"#;
    const AMP_FAIL: &str = r#"{"type":"result","subtype":"error_during_execution","duration_ms":5,"is_error":true,"num_turns":1,"error":"boom","session_id":"T-1"}"#;

    #[test]
    fn amp_adapter_collects_events_and_feeds() {
        let mut c = Collector::default();
        for l in [AMP_INIT, AMP_TOOL, AMP_TOOL_ERR, AMP_OK] {
            c.push(&AmpAdapter, &serde_json::from_str(l).unwrap());
        }
        assert_eq!(c.session_id.as_deref(), Some("T-1"));
        assert_eq!(c.tools.len(), 1);
        assert_eq!(c.tools[0].name, "Bash");
        assert!(c.tools[0].is_error);
        assert_eq!(c.turns.len(), 1);
        let r = c.result.unwrap();
        assert_eq!(r.result, "All done");
        assert_eq!(r.total_cost_usd, 0.0);
        let ev: Value = serde_json::from_str(AMP_TOOL).unwrap();
        assert!(!AmpAdapter.feed(&ev).is_empty());
        let mut c = Collector::default();
        c.push(&AmpAdapter, &serde_json::from_str(AMP_FAIL).unwrap());
        let r = c.result.unwrap();
        assert!(r.is_error);
        assert_eq!(r.result, "boom");
    }

    #[test]
    fn amp_adapter_parses_results() {
        let r = AmpAdapter
            .parse(&format!("{AMP_INIT}\n{AMP_OK}\n"), true)
            .unwrap();
        assert!(!r.is_error);
        assert_eq!(r.result, "All done");
        assert_eq!(r.session_id.as_deref(), Some("T-1"));
        let bad = r#"{"type":"result","is_error":true,"result":"denied","session_id":"T-1"}"#;
        let r = AmpAdapter.parse(bad, false).unwrap();
        assert!(r.is_error);
        assert_eq!(r.result, "denied");
        assert_eq!(r.total_cost_usd, 0.0);
    }

    #[test]
    fn amp_config_notes_cover_what_it_cannot_do() {
        let notes = AmpAdapter.config_notes(&amp_cfg("acceptEdits"));
        assert!(notes.iter().any(|n| n.contains("allowed_tools is ignored")));
        assert!(notes.iter().any(|n| n.contains("max_cost_usd")));
        let mut cfg = amp_cfg("acceptEdits");
        cfg.allowed_tools.clear();
        let notes = AmpAdapter.config_notes(&cfg);
        assert_eq!(notes.len(), 1);
        assert!(ClaudeAdapter.config_notes(&cfg).is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn runs_a_fake_amp_script() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let run = |last: &str| {
            let script = d.path().join("amp");
            let body = format!(
                "#!/bin/sh\ncat <<'EOF'\n{AMP_INIT}\n{AMP_TOOL}\n{AMP_TOOL_ERR}\n{last}\nEOF\n"
            );
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let cfg = AgentConfig {
                command: script.display().to_string(),
                ..amp_cfg("acceptEdits")
            };
            let mut seen = 0;
            let res = run_limited(
                d.path(),
                &cfg,
                &amp_req("", None),
                &mut |e| {
                    seen += usize::from(!e.is_empty());
                },
                Duration::ZERO,
                Duration::ZERO,
            )
            .unwrap();
            (res, seen)
        };
        let (res, seen) = run(AMP_OK);
        assert!(!res.is_error);
        assert_eq!(res.result, "All done");
        assert_eq!(res.session_id.as_deref(), Some("T-1"));
        assert_eq!(res.tools.len(), 1);
        assert!(seen > 0);
        let (res, _) = run(AMP_FAIL);
        assert!(res.is_error);
        assert_eq!(res.result, "boom");
    }

    #[test]
    fn codex_adapter_parses_output() {
        let res = CodexAdapter.parse("some thinking\nDone.\n", true).unwrap();
        assert_eq!(res.result, "some thinking\nDone.");
        assert!(!res.is_error);
        assert_eq!(res.total_cost_usd, 0.0);

        let res = CodexAdapter.parse("boom", false).unwrap();
        assert!(res.is_error);
        assert_eq!(res.result, "boom");
    }

    #[test]
    #[cfg(unix)]
    fn runs_a_fake_codex_script() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("codex");
        std::fs::write(&script, "#!/bin/sh\necho 'All done.'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            kind: AgentKind::Codex,
            ..AgentConfig::default()
        };
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
            approver: None,
        };
        let res = run_limited(
            d.path(),
            &cfg,
            &req,
            &mut |_| {},
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap();
        assert!(!res.is_error);
        assert_eq!(res.result, "All done.");
        assert_eq!(res.total_cost_usd, 0.0);
    }

    #[test]
    fn allowed_tools_note_only_for_adapters_without_an_allow_list() {
        let mut cfg = AgentConfig {
            command: "agy".into(),
            kind: AgentKind::Agy,
            permission_mode: "auto".into(),
            allowed_tools: Vec::new(),
            ..AgentConfig::default()
        };
        assert_eq!(allowed_tools_note(&AgyAdapter, &cfg), None);
        cfg.allowed_tools = vec!["Read".into()];
        let note = allowed_tools_note(&AgyAdapter, &cfg).unwrap();
        assert!(note.contains("agy has no allow list"), "{note}");
        assert!(note.contains("\"auto\""), "{note}");
        assert_eq!(allowed_tools_note(&ClaudeAdapter, &cfg), None);
    }

    #[test]
    fn agy_adapter_builds_args() {
        let cfg = AgentConfig {
            kind: AgentKind::Agy,
            model: Some("gemini-4-neon".into()),
            permission_mode: "acceptEdits".into(),
            sandbox: true,
            extra_args: vec!["--effort".into(), "medium".into()],
            ..AgentConfig::default()
        };
        let a = AgyAdapter.args(
            &cfg,
            &Request {
                prompt: "do it",
                system: "ctx",
                resume: Some("conv-1"),
                approver: None,
            },
        );
        assert_eq!(
            a,
            [
                "--output-format",
                "stream-json",
                "--mode",
                "accept-edits",
                "--model",
                "gemini-4-neon",
                "--resume",
                "conv-1",
                "--sandbox",
                "--effort",
                "medium",
                "-p",
                "ctx\n\ndo it",
            ]
        );

        let bypass = AgentConfig {
            kind: AgentKind::Agy,
            permission_mode: "bypassPermissions".into(),
            ..AgentConfig::default()
        };
        let a = AgyAdapter.args(
            &bypass,
            &Request {
                prompt: "x",
                system: "",
                resume: None,
                approver: None,
            },
        );
        assert_eq!(
            a,
            [
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions",
                "-p",
                "x",
            ]
        );

        let readonly = AgentConfig {
            kind: AgentKind::Agy,
            permission_mode: "default".into(),
            ..AgentConfig::default()
        };
        let a = AgyAdapter.args(
            &readonly,
            &Request {
                prompt: "review",
                system: "",
                resume: None,
                approver: None,
            },
        );
        assert_eq!(
            a,
            [
                "--output-format",
                "stream-json",
                "--mode",
                "plan",
                "-p",
                "review",
            ]
        );
    }

    #[test]
    fn agy_adapter_parses_output() {
        let ok_stream = concat!(
            r#"{"event":"init","conversation_id":"c1","init":{"permission_mode":"auto"}}"#,
            "\n",
            r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Done.\n","num_turns":2,"usage":{"input_tokens":100,"output_tokens":20,"cache_read_tokens":5}}}"#,
            "\n"
        );
        let res = AgyAdapter.parse(ok_stream, true).unwrap();
        assert!(!res.is_error);
        assert_eq!(res.session_id.as_deref(), Some("c1"));
        assert_eq!(res.result, "Done.");
        assert_eq!(res.num_turns, 2);
        assert_eq!(res.total_cost_usd, 0.0);
        assert_eq!(res.usage.input_tokens, 100);
        assert_eq!(res.usage.output_tokens, 20);
        assert_eq!(res.usage.cache_read_input_tokens, 5);

        let err_stream = r#"{"event":"result","result":{"conversation_id":"","status":"ERROR","response":"","error":"bad model","num_turns":0,"usage":{}}}"#;
        let res = AgyAdapter.parse(err_stream, false).unwrap();
        assert!(res.is_error);
        assert_eq!(res.session_id, None);
        assert_eq!(res.result, "bad model");
    }

    #[test]
    fn agy_adapter_collects_init_turns_and_result() {
        use serde_json::json;

        let events = [
            json!({"event": "init", "conversation_id": "c1", "init": {"permission_mode": "auto"}}),
            json!({"event": "step_update", "step_update": {
                "step_index": 1, "state": "DONE", "step_type": "agent_response",
                "usage": {"input_tokens": 50, "output_tokens": 10, "cache_read_tokens": 2}
            }}),
            json!({"event": "result", "result": {
                "conversation_id": "c1", "status": "SUCCESS", "response": "OK\n",
                "num_turns": 1,
                "usage": {"input_tokens": 50, "output_tokens": 10, "cache_read_tokens": 2}
            }}),
        ];
        let mut c = Collector::default();
        for e in &events {
            c.push(&AgyAdapter, e);
        }
        assert_eq!(c.permission_mode.as_deref(), Some("auto"));
        assert_eq!(c.session_id.as_deref(), Some("c1"));
        assert_eq!(c.turns.len(), 1);
        assert_eq!(c.turns[0].usage.input_tokens, 50);
        assert_eq!(c.turns[0].usage.output_tokens, 10);
        assert_eq!(c.turns[0].usage.cache_read_input_tokens, 2);
        let res = c.result.unwrap();
        assert_eq!(res.session_id.as_deref(), Some("c1"));
        assert_eq!(res.result, "OK");
    }

    #[test]
    #[cfg(unix)]
    fn runs_a_fake_agy_script() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("agy");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"event\":\"init\",\"conversation_id\":\"c1\",\"init\":{\"permission_mode\":\"auto\"}}'\necho '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"All done.\",\"num_turns\":1,\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"cache_read_tokens\":0}}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            kind: AgentKind::Agy,
            ..AgentConfig::default()
        };
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
            approver: None,
        };
        let res = run_limited(
            d.path(),
            &cfg,
            &req,
            &mut |_| {},
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap();
        assert!(!res.is_error);
        assert_eq!(res.session_id.as_deref(), Some("c1"));
        assert_eq!(res.result, "All done.");
        assert_eq!(res.permission_mode.as_deref(), Some("auto"));
        assert_eq!(res.total_cost_usd, 0.0);
    }

    #[test]
    #[cfg(windows)]
    fn runs_a_fake_agy_script() {
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("agy.cmd");
        std::fs::write(
            &script,
            "@echo off\r\necho {\"event\":\"init\",\"conversation_id\":\"c1\",\"init\":{\"permission_mode\":\"auto\"}}\r\necho {\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"All done.\",\"num_turns\":1,\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"cache_read_tokens\":0}}}\r\n",
        )
        .unwrap();
        let cfg = AgentConfig {
            command: script.display().to_string(),
            kind: AgentKind::Agy,
            ..AgentConfig::default()
        };
        let req = Request {
            prompt: "x",
            system: "",
            resume: None,
            approver: None,
        };
        let res = run_limited(
            d.path(),
            &cfg,
            &req,
            &mut |_| {},
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap();
        assert!(!res.is_error);
        assert_eq!(res.session_id.as_deref(), Some("c1"));
        assert_eq!(res.result, "All done.");
        assert_eq!(res.permission_mode.as_deref(), Some("auto"));
        assert_eq!(res.total_cost_usd, 0.0);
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
            c.push(&ClaudeAdapter, e);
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

    fn cursor_cfg(mode: &str) -> AgentConfig {
        AgentConfig {
            kind: AgentKind::Cursor,
            command: "cursor-agent".into(),
            permission_mode: mode.into(),
            model: Some("m1".into()),
            extra_args: vec!["--x".into()],
            ..AgentConfig::default()
        }
    }

    #[test]
    fn cursor_args_put_the_prompt_last_and_map_the_permission_mode() {
        let req = Request {
            prompt: "do it",
            system: "rules",
            resume: Some("sess-1"),
            approver: None,
        };
        assert_eq!(
            CursorAdapter.args(&cursor_cfg("acceptEdits"), &req),
            [
                "-p",
                "--output-format",
                "stream-json",
                "--force",
                "--model",
                "m1",
                "--resume",
                "sess-1",
                "--x",
                "rules\n\ndo it"
            ]
        );
        for mode in ["default", "plan"] {
            let a = CursorAdapter.args(&cursor_cfg(mode), &plain_req());
            assert!(!a.contains(&"--force".to_string()), "{mode}");
            assert!(!a.contains(&"--resume".to_string()));
            assert_eq!(a.last().unwrap(), "p");
        }
        let a = CursorAdapter.args(&cursor_cfg("bypassPermissions"), &plain_req());
        assert!(a.contains(&"--force".to_string()));
    }

    fn cursor_events() -> Vec<Value> {
        use serde_json::json;
        vec![
            json!({"type":"system","subtype":"init","session_id":"cs-1","model":"auto","permissionMode":"default"}),
            json!({"type":"user","message":{"content":[{"type":"text","text":"hi"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"Looking.\nMore."}]}}),
            json!({"type":"tool_call","subtype":"started","call_id":"c1","tool_call":{"readToolCall":{"args":{"path":"src/main.rs"}}}}),
            json!({"type":"tool_call","subtype":"completed","call_id":"c1","tool_call":{"readToolCall":{"args":{"path":"src/main.rs"},"result":{"success":{}}}}}),
            json!({"type":"tool_call","subtype":"started","call_id":"c2","tool_call":{"shellToolCall":{"args":{"command":"cargo test"}}}}),
            json!({"type":"tool_call","subtype":"completed","call_id":"c2","tool_call":{"shellToolCall":{"args":{"command":"cargo test"},"result":{"error":{"message":"x"}}}}}),
            json!({"type":"result","subtype":"success","is_error":false,"result":"All done.","duration_ms":10,"session_id":"cs-1"}),
        ]
    }

    #[test]
    fn cursor_events_are_collected_shown_and_parsed() {
        let mut c = Collector::default();
        let mut lines = Vec::new();
        for e in cursor_events() {
            c.push(&CursorAdapter, &e);
            lines.extend(CursorAdapter.feed(&e));
        }
        assert_eq!(c.session_id.as_deref(), Some("cs-1"));
        assert_eq!(c.tools.len(), 2);
        assert_eq!(c.tools[0].detail, "Read src/main.rs");
        assert!(!c.tools[0].is_error);
        assert_eq!(c.tools[1].detail, "Shell cargo test");
        assert!(c.tools[1].is_error);
        assert_eq!(
            lines,
            [
                "  │ Looking.",
                "  → Read src/main.rs",
                "  → Shell cargo test"
            ]
        );
        let res = c.result.unwrap();
        assert!(!res.is_error);
        assert_eq!(res.result, "All done.");
        assert_eq!(res.total_cost_usd, 0.0);
        assert_eq!(res.session_id.as_deref(), Some("cs-1"));

        let out: String = cursor_events().iter().map(|e| format!("{e}\n")).collect();
        assert_eq!(CursorAdapter.parse(&out, true).unwrap().result, "All done.");
        let bad =
            serde_json::json!({"type":"result","subtype":"error","is_error":true,"result":"boom"});
        let r = CursorAdapter.parse(&format!("{bad}\n"), true).unwrap();
        assert!(r.is_error && r.result == "boom");
    }

    #[test]
    fn cursor_without_a_result_reports_the_cli_message() {
        let r = CursorAdapter
            .parse("Headless mode is disabled by your team admin\n", false)
            .unwrap();
        assert!(r.is_error);
        assert!(r
            .result
            .contains("Headless mode is disabled by your team admin"));
        assert!(r
            .result
            .contains("team admin may have disabled headless mode"));
    }

    #[cfg(unix)]
    fn fake_cursor(dir: &Path, body: &str) -> AgentConfig {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("cursor-agent");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        AgentConfig {
            command: script.display().to_string(),
            kind: AgentKind::Cursor,
            ..AgentConfig::default()
        }
    }

    #[test]
    #[cfg(unix)]
    fn runs_a_fake_cursor_script_and_shows_it_live() {
        let d = tempfile::tempdir().unwrap();
        let lines: String = cursor_events().iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(d.path().join("events.jsonl"), lines).unwrap();
        let cfg = fake_cursor(
            d.path(),
            &format!("cat {}/events.jsonl", d.path().display()),
        );
        let mut seen = Vec::new();
        let res =
            run_streaming(d.path(), &cfg, &plain_req(), &mut |e| seen.push(e.clone())).unwrap();
        assert!(!res.is_error);
        assert_eq!(res.result, "All done.");
        assert_eq!(res.session_id.as_deref(), Some("cs-1"));
        assert_eq!(res.tools.len(), 2);
        assert_eq!(seen.len(), cursor_events().len());

        let mut feed = Vec::new();
        let res = run_limited(
            d.path(),
            &cfg,
            &plain_req(),
            &mut |l| feed.push(l.to_string()),
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(res.result, "All done.");
        assert_eq!(feed.len(), 3);
    }

    #[test]
    #[cfg(unix)]
    fn a_failed_fake_cursor_run_carries_the_cli_message() {
        let d = tempfile::tempdir().unwrap();
        let cfg = fake_cursor(d.path(), "echo 'Headless mode is disabled'; exit 1");
        let res = run_streaming(d.path(), &cfg, &plain_req(), &mut |_| {}).unwrap();
        assert!(res.is_error);
        assert!(
            res.result.contains("Headless mode is disabled"),
            "{}",
            res.result
        );
    }

    #[test]
    fn cursor_notes_appear_only_for_cursor() {
        let cur = cursor_cfg("acceptEdits");
        let note = allowed_tools_note(&CursorAdapter, &cur).unwrap();
        assert!(note.contains("allowed_tools is ignored: cursor-agent cannot enforce it"));
        assert!(cost_note(&CursorAdapter, 3.0)
            .unwrap()
            .contains("no USD cost"));
        assert_eq!(cost_note(&CursorAdapter, 0.0), None);
        let mut with_effort = cur.clone();
        with_effort.effort = Some("high".into());
        assert!(effort_note(&CursorAdapter, &with_effort).is_some());
        let claude = AgentConfig::default();
        assert!(!claude.allowed_tools.is_empty());
        assert_eq!(allowed_tools_note(&ClaudeAdapter, &claude), None);
        assert_eq!(cost_note(&ClaudeAdapter, 3.0), None);
        let codex = AgentConfig {
            kind: AgentKind::Codex,
            command: "codex".into(),
            ..AgentConfig::default()
        };
        assert!(!allowed_tools_note(&CodexAdapter, &codex)
            .unwrap()
            .contains("cannot enforce"));
        assert_eq!(cost_note(&CodexAdapter, 3.0), None);
        assert!(ClaudeAdapter.streams() && CursorAdapter.streams() && !CodexAdapter.streams());
    }
}
