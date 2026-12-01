//! Reads run logs and eval results back for the board: a summary per run
//! (status, attempts, tokens, cost, last feed line) and the raw events.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Value};

use crate::runlog::now_ms;

/// A run with no `run_end` whose log changed this recently is still running.
const RUNNING_WINDOW_MS: u128 = 5 * 60 * 1000;

const USAGE_KEYS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
];

pub fn runs_dir(root: &Path) -> PathBuf {
    root.join(crate::git::HARN_DIR).join("runs")
}

pub fn evals_dir(root: &Path) -> PathBuf {
    root.join(crate::git::HARN_DIR).join("evals")
}

/// Parses a JSONL file, skipping a line that is being written right now.
pub fn read_jsonl(path: &Path) -> Result<Vec<Value>> {
    let text = std::fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

/// `*.jsonl` names in `dir`, newest first.
pub fn list_jsonl(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".jsonl"))
        .collect();
    names.sort();
    names.reverse();
    names
}

/// A safe log file name: no path separators, ends in `.jsonl`.
pub fn valid_log_name(name: &str) -> bool {
    name.ends_with(".jsonl")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.starts_with('.')
}

pub fn summary(path: &Path, events: &[Value]) -> Value {
    let find = |name: &str| events.iter().find(|e| e["event"] == name);
    let start = find("run_start");
    let end = find("run_end");
    let attempts: Vec<&Value> = events.iter().filter(|e| e["event"] == "attempt").collect();
    // Every agent call: implementer attempts and reviewer rounds.
    let calls: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "attempt" || e["event"] == "review")
        .collect();
    let mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let mut usage = serde_json::Map::new();
    for k in USAGE_KEYS {
        let n: u64 = calls
            .iter()
            .map(|a| a["agent"]["usage"][k].as_u64().unwrap_or(0))
            .sum();
        usage.insert(k.into(), json!(n));
    }
    let cost: f64 = calls
        .iter()
        .map(|a| a["agent"]["total_cost_usd"].as_f64().unwrap_or(0.0))
        .sum();
    let turns: u64 = calls
        .iter()
        .map(|a| a["agent"]["num_turns"].as_u64().unwrap_or(0))
        .sum();
    let status = match end {
        Some(e) => e["status"].clone(),
        None if now_ms().saturating_sub(mtime) < RUNNING_WINDOW_MS => json!("running"),
        None => json!("interrupted"),
    };
    let last_line = events
        .iter()
        .rev()
        .find(|e| e["event"] == "feed")
        .map(|e| e["line"].clone())
        .unwrap_or(Value::Null);
    let get = |v: Option<&Value>, k: &str| v.map(|v| v[k].clone()).unwrap_or(Value::Null);
    json!({
        "id": path.file_name().map(|n| n.to_string_lossy().into_owned()),
        "task": get(start, "task"),
        "branch": get(start, "branch"),
        "base": get(start, "base"),
        "model": start.map(|s| s["agent"]["model"].clone()).unwrap_or(Value::Null),
        "status": status,
        "startedAt": get(start, "ts_ms"),
        "endedAt": get(end, "ts_ms"),
        "updatedAt": mtime as u64,
        "attempts": end.and_then(|e| e["attempts"].as_u64()).unwrap_or(attempts.len() as u64),
        "maxAttempts": get(start, "max_attempts"),
        "turns": turns,
        "usage": usage,
        "costUsd": cost,
        "commits": end.map(|e| e["commits"].clone()).unwrap_or(json!([])),
        "lastLine": last_line,
    })
}

/// `{summary, events}` for one run log.
pub fn detail(root: &Path, name: &str) -> Result<Option<Value>> {
    if !valid_log_name(name) {
        return Ok(None);
    }
    let path = runs_dir(root).join(name);
    if !path.exists() {
        return Ok(None);
    }
    let events = read_jsonl(&path)?;
    Ok(Some(
        json!({ "summary": summary(&path, &events), "events": events }),
    ))
}

/// Every eval run, newest first: `{id, startedAt, cases}`.
pub fn evals(root: &Path) -> Result<Vec<Value>> {
    let dir = evals_dir(root);
    let mut out = Vec::new();
    for name in list_jsonl(&dir) {
        let cases: Vec<Value> = read_jsonl(&dir.join(&name))?
            .into_iter()
            .filter(|e| e["event"] == "case")
            .collect();
        let started: u64 = name
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        out.push(json!({ "id": name, "startedAt": started, "cases": cases }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_a_finished_run() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("1-x.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"event":"run_start","ts_ms":10,"task":"t","branch":"harn/t","base":"abc","max_attempts":3,"agent":{"model":"sonnet"}}"#,
                "\n",
                r#"{"event":"feed","ts_ms":11,"attempt":1,"line":"→ Bash ls"}"#,
                "\n",
                r#"{"event":"attempt","ts_ms":12,"n":1,"agent":{"usage":{"input_tokens":5,"output_tokens":7},"total_cost_usd":0.5,"num_turns":3}}"#,
                "\n",
                r#"{"event":"run_end","ts_ms":20,"status":"passed","attempts":1,"commits":["c1"]}"#,
                "\n{partial"
            ),
        )
        .unwrap();
        let events = read_jsonl(&path).unwrap();
        assert_eq!(events.len(), 4);
        let s = summary(&path, &events);
        assert_eq!(s["status"], "passed");
        assert_eq!(s["model"], "sonnet");
        assert_eq!(s["usage"]["output_tokens"], 7);
        assert_eq!(s["costUsd"], 0.5);
        assert_eq!(s["turns"], 3);
        assert_eq!(s["lastLine"], "→ Bash ls");
        assert_eq!(s["commits"][0], "c1");
    }

    #[test]
    fn rejects_unsafe_log_names() {
        assert!(valid_log_name("1-x.jsonl"));
        assert!(!valid_log_name("../x.jsonl"));
        assert!(!valid_log_name("x.json"));
    }
}
