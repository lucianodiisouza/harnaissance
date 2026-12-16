//! Reads run logs and eval results back for the board: a summary per run
//! (status, attempts, tokens, cost, last feed line) and the raw events.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Value};

use crate::runlog::now_ms;

/// A run with no `run_end` whose log changed this recently is still running.
const RUNNING_WINDOW_MS: u128 = 5 * 60 * 1000;

pub const USAGE_KEYS: [&str; 4] = [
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

/// Growth in cost or time that counts as a regression: more than 25% and at
/// least this much in absolute terms.
const GROWTH: f64 = 0.25;
const MIN_COST_USD: f64 = 0.05;
const MIN_MS: f64 = 30_000.0;

fn str_of(run: &Value, key: &str) -> String {
    run[key].as_str().unwrap_or("").to_string()
}

fn grew(now: f64, before: f64, min_diff: f64) -> bool {
    now - before >= min_diff && now > before * (1.0 + GROWTH)
}

/// Compares a run with an earlier one: per-case deltas and `regressions`
/// (a case that passed before and now does not, or whose cost or time grew
/// by more than 25% and at least $0.05 / 30 s). No previous run: no deltas.
pub fn compare(latest: &Value, previous: Option<&Value>) -> Value {
    let Some(prev) = previous else {
        return json!({ "previous": null, "deltas": [], "regressions": [] });
    };
    let empty = Vec::new();
    let before = prev["cases"].as_array().unwrap_or(&empty);
    let mut deltas = Vec::new();
    let mut regressions = Vec::new();
    for c in latest["cases"].as_array().unwrap_or(&empty) {
        let Some(b) = before.iter().find(|b| b["name"] == c["name"]) else {
            continue;
        };
        let (cost, cost0) = (
            c["cost_usd"].as_f64().unwrap_or(0.0),
            b["cost_usd"].as_f64().unwrap_or(0.0),
        );
        let (ms, ms0) = (
            c["duration_ms"].as_f64().unwrap_or(0.0),
            b["duration_ms"].as_f64().unwrap_or(0.0),
        );
        let (status, status0) = (str_of(c, "status"), str_of(b, "status"));
        let mut reasons = Vec::new();
        if status0 == "passed" && status != "passed" {
            reasons.push(format!("{status0} → {status}"));
        }
        if grew(cost, cost0, MIN_COST_USD) {
            reasons.push("cost".to_string());
        }
        if grew(ms, ms0, MIN_MS) {
            reasons.push("time".to_string());
        }
        deltas.push(json!({
            "name": c["name"], "status": status, "previousStatus": status0,
            "costUsd": cost - cost0, "durationMs": ms - ms0,
        }));
        if !reasons.is_empty() {
            regressions.push(json!({ "name": c["name"], "reasons": reasons }));
        }
    }
    json!({
        "previous": prev["id"],
        "deltas": deltas,
        "regressions": regressions,
    })
}

/// Every eval run, newest first: `{id, startedAt, suite, harnVersion, cases,
/// previous, deltas, regressions}`. `suite` and `harnVersion` come from the
/// case events (empty on old logs); the previous run is the newest earlier
/// run of the same suite with a different version.
pub fn evals(root: &Path) -> Result<Vec<Value>> {
    let dir = evals_dir(root);
    let mut out: Vec<Value> = Vec::new();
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
        let first = |key: &str| {
            cases
                .iter()
                .find_map(|c| c[key].as_str())
                .unwrap_or("")
                .to_string()
        };
        out.push(json!({
            "id": name, "startedAt": started, "suite": first("suite"),
            "harnVersion": first("harn_version"), "cases": cases,
        }));
    }
    for i in 0..out.len() {
        let prev = out[i + 1..]
            .iter()
            .find(|p| p["suite"] == out[i]["suite"] && p["harnVersion"] != out[i]["harnVersion"]);
        let cmp = compare(&out[i], prev);
        out[i]["previous"] = cmp["previous"].clone();
        out[i]["deltas"] = cmp["deltas"].clone();
        out[i]["regressions"] = cmp["regressions"].clone();
    }
    Ok(out)
}

/// One row per (route, card kind) over the finished runs in `.harn/runs`:
/// `{route, kind, runs, first_attempt_pass_rate, avg_attempts,
/// avg_review_rounds, avg_cost_usd, avg_duration_ms}`, sorted by kind, then
/// route. A run is grouped by the last implementer `route` event (route and
/// card kind); logs without one go under `unknown`. Runs without a
/// `run_end` (running or interrupted) are left out.
pub fn route_stats(root: &Path) -> Result<Vec<Value>> {
    #[derive(Default)]
    struct Acc {
        runs: f64,
        first: f64,
        attempts: f64,
        rounds: f64,
        cost: f64,
        ms: f64,
    }
    let dir = runs_dir(root);
    let mut groups: std::collections::BTreeMap<(String, String), Acc> = Default::default();
    for name in list_jsonl(&dir) {
        let events = read_jsonl(&dir.join(&name))?;
        let Some(end) = events.iter().find(|e| e["event"] == "run_end") else {
            continue;
        };
        let start = events.iter().find(|e| e["event"] == "run_start");
        let routed = events.iter().rev().find(|e| {
            e["event"] == "route" && e["role"].as_str().is_none_or(|r| r == "implementer")
        });
        let field = |k: &str| {
            routed
                .and_then(|e| e[k].as_str())
                .unwrap_or("unknown")
                .to_string()
        };
        let calls = events
            .iter()
            .filter(|e| e["event"] == "attempt" || e["event"] == "review");
        let attempts = end["attempts"]
            .as_u64()
            .unwrap_or_else(|| events.iter().filter(|e| e["event"] == "attempt").count() as u64);
        let a = groups.entry((field("kind"), field("route"))).or_default();
        a.runs += 1.0;
        if end["status"] == "passed" && attempts == 1 {
            a.first += 1.0;
        }
        a.attempts += attempts as f64;
        a.rounds += events.iter().filter(|e| e["event"] == "review").count() as f64;
        a.cost += calls
            .map(|c| c["agent"]["total_cost_usd"].as_f64().unwrap_or(0.0))
            .sum::<f64>();
        let (t0, t1) = (
            start.and_then(|s| s["ts_ms"].as_u64()),
            end["ts_ms"].as_u64(),
        );
        if let (Some(t0), Some(t1)) = (t0, t1) {
            a.ms += t1.saturating_sub(t0) as f64;
        }
    }
    Ok(groups
        .into_iter()
        .map(|((kind, route), a)| {
            json!({
                "route": route,
                "kind": kind,
                "runs": a.runs as u64,
                "first_attempt_pass_rate": a.first / a.runs,
                "avg_attempts": a.attempts / a.runs,
                "avg_review_rounds": a.rounds / a.runs,
                "avg_cost_usd": a.cost / a.runs,
                "avg_duration_ms": a.ms / a.runs,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, cases: &[(&str, &str, f64, f64)]) -> Value {
        let cases: Vec<Value> = cases
            .iter()
            .map(|(n, st, cost, ms)| json!({"name": n, "status": st, "cost_usd": cost, "duration_ms": ms}))
            .collect();
        json!({"id": id, "cases": cases})
    }

    fn names(v: &Value) -> Vec<String> {
        v["regressions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn compare_flags_pass_to_fail() {
        let old = run(
            "a",
            &[("x", "passed", 0.1, 1000.0), ("y", "failed", 0.1, 1000.0)],
        );
        let new = run(
            "b",
            &[("x", "failed", 0.1, 1000.0), ("y", "failed", 0.1, 1000.0)],
        );
        assert_eq!(names(&compare(&new, Some(&old))), vec!["x"]);
        let new = run("b", &[("x", "timeout", 0.1, 1000.0)]);
        assert_eq!(names(&compare(&new, Some(&old))), vec!["x"]);
    }

    #[test]
    fn compare_cost_growth_needs_both_thresholds() {
        let old = run("a", &[("x", "passed", 1.0, 1000.0)]);
        let over = run("b", &[("x", "passed", 1.3, 1000.0)]);
        assert_eq!(names(&compare(&over, Some(&old))), vec!["x"]);
        let under = run("b", &[("x", "passed", 1.2, 1000.0)]);
        assert!(names(&compare(&under, Some(&old))).is_empty());
        // 100% growth but under $0.05 absolute.
        let tiny_old = run("a", &[("x", "passed", 0.01, 1000.0)]);
        let tiny = run("b", &[("x", "passed", 0.02, 1000.0)]);
        assert!(names(&compare(&tiny, Some(&tiny_old))).is_empty());
        // Time: over 25% and 30 s.
        let slow_old = run("a", &[("x", "passed", 0.0, 100_000.0)]);
        let slow = run("b", &[("x", "passed", 0.0, 140_000.0)]);
        assert_eq!(names(&compare(&slow, Some(&slow_old))), vec!["x"]);
    }

    #[test]
    fn compare_without_a_previous_run_has_no_regressions() {
        let new = run("b", &[("x", "failed", 9.0, 9e6)]);
        let c = compare(&new, None);
        assert!(names(&c).is_empty());
        assert!(c["deltas"].as_array().unwrap().is_empty());
    }

    #[test]
    fn evals_pairs_runs_by_suite_and_version_and_tolerates_old_lines() {
        let d = tempfile::tempdir().unwrap();
        let dir = evals_dir(d.path());
        std::fs::create_dir_all(&dir).unwrap();
        let line = |extra: &str, status: &str| {
            format!(
                "{{\"event\":\"case\",\"name\":\"x\",\"status\":\"{status}\",\"cost_usd\":0.1,\"duration_ms\":10{extra}}}\n"
            )
        };
        let v = |ver: &str| format!(",\"suite\":\"bench\",\"harn_version\":\"{ver}\"");
        std::fs::write(dir.join("1.jsonl"), line("", "passed")).unwrap();
        std::fs::write(dir.join("2.jsonl"), line(&v("0.1"), "passed")).unwrap();
        std::fs::write(dir.join("3.jsonl"), line(&v("0.1"), "passed")).unwrap();
        std::fs::write(dir.join("4.jsonl"), line(&v("0.2"), "failed")).unwrap();
        let runs = evals(d.path()).unwrap();
        assert_eq!(runs[0]["id"], "4.jsonl");
        assert_eq!(runs[0]["harnVersion"], "0.2");
        assert_eq!(runs[0]["previous"], "3.jsonl");
        assert_eq!(names(&runs[0]), vec!["x"]);
        assert!(runs[1]["regressions"].as_array().unwrap().is_empty());
        let old = runs.iter().find(|r| r["id"] == "1.jsonl").unwrap();
        assert_eq!(old["suite"], "");
        assert_eq!(old["harnVersion"], "");
        assert!(old["previous"].is_null());
    }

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

    fn write_run(root: &Path, name: &str, lines: &[Value]) {
        let dir = runs_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(dir.join(name), text.join("\n")).unwrap();
    }

    fn log(
        route: Option<(&str, &str)>,
        attempts: u64,
        status: &str,
        reviews: u64,
        cost: f64,
        ms: u64,
        end: bool,
    ) -> Vec<Value> {
        let mut v = vec![json!({"event": "run_start", "ts_ms": 1000})];
        if let Some((k, r)) = route {
            v.push(json!({"event": "route", "ts_ms": 1001, "role": "implementer", "kind": k, "route": r}));
        }
        for _ in 0..attempts {
            v.push(json!({"event": "attempt", "agent": {"total_cost_usd": cost}}));
        }
        for _ in 0..reviews {
            v.push(json!({"event": "review", "agent": {"total_cost_usd": 0.0}}));
        }
        if end {
            v.push(json!({"event": "run_end", "ts_ms": 1000 + ms, "status": status, "attempts": attempts}));
        }
        v
    }

    #[test]
    fn route_stats_groups_by_kind_and_route() {
        let dir = std::env::temp_dir().join(format!("harn-rs-{}-{}", std::process::id(), now_ms()));
        let a = Some(("code", "fast"));
        write_run(&dir, "1.jsonl", &log(a, 1, "passed", 1, 0.5, 2000, true));
        write_run(&dir, "2.jsonl", &log(a, 2, "passed", 0, 0.25, 4000, true));
        write_run(&dir, "3.jsonl", &log(a, 3, "failed", 2, 0.5, 6000, true));
        write_run(&dir, "4.jsonl", &log(a, 1, "passed", 0, 9.0, 1, false));
        write_run(
            &dir,
            "5.jsonl",
            &log(Some(("docs", "deep")), 1, "passed", 0, 1.0, 100, true),
        );
        write_run(&dir, "6.jsonl", &log(None, 1, "passed", 0, 2.0, 300, true));
        let rows = route_stats(&dir).unwrap();
        let key: Vec<(String, String)> = rows
            .iter()
            .map(|r| {
                (
                    r["kind"].as_str().unwrap().into(),
                    r["route"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            key,
            [("code", "fast"), ("docs", "deep"), ("unknown", "unknown")]
                .map(|(k, r)| (k.to_string(), r.to_string()))
        );
        let f = &rows[0];
        assert_eq!(f["runs"], 3);
        assert!((f["first_attempt_pass_rate"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert!((f["avg_attempts"].as_f64().unwrap() - 2.0).abs() < 1e-9);
        assert!((f["avg_review_rounds"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        // 0.5 + (2 * 0.25) + (3 * 0.5) = 2.5 over 3 runs
        assert!((f["avg_cost_usd"].as_f64().unwrap() - 2.5 / 3.0).abs() < 1e-9);
        assert!((f["avg_duration_ms"].as_f64().unwrap() - 4000.0).abs() < 1e-9);
        assert_eq!(rows[1]["first_attempt_pass_rate"], 1.0);
        assert_eq!(rows[2]["runs"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
