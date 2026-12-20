//! `harn eval --compare A B`: per case and metric, whether B is better,
//! worse or within noise of A, from two eval result files.

use crate::runs::{self, USAGE_KEYS};
use crate::stats::t_crit;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Better,
    Worse,
    Noise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Both,
    OnlyA,
    OnlyB,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metric {
    pub a: f64,
    pub b: f64,
    pub diff: f64,
    /// 95% interval of `diff`; absent when a side has fewer than 2 runs (and
    /// for the pass rate, which is judged on counts).
    pub interval: Option<[f64; 2]>,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseCmp {
    pub name: String,
    pub route: Option<String>,
    pub presence: Presence,
    pub runs_a: usize,
    pub runs_b: usize,
    pub metrics: BTreeMap<String, Metric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Total {
    pub a: f64,
    pub b: f64,
    pub change_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Totals {
    /// Cases present in both files.
    pub cases: usize,
    pub passed: Total,
    pub tokens: Total,
    pub cost_usd: Total,
    pub turns: Total,
    pub duration_ms: Total,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub a: String,
    pub b: String,
    pub cases: Vec<CaseCmp>,
    pub totals: Totals,
    /// Some case's verdict is `worse` on some metric.
    pub worse: bool,
}

const METRICS: [&str; 5] = ["pass_rate", "tokens", "cost_usd", "turns", "duration_ms"];

#[derive(Debug, Clone, Default)]
struct Runs {
    passed: Vec<bool>,
    tokens: Vec<f64>,
    cost: Vec<f64>,
    turns: Vec<f64>,
    duration: Vec<f64>,
}

impl Runs {
    fn n(&self) -> usize {
        self.passed.len()
    }
    fn passes(&self) -> usize {
        self.passed.iter().filter(|p| **p).count()
    }
}

struct Group {
    key: String,
    base: String,
    route: Option<String>,
    runs: Runs,
}

/// The `case` lines of a result file, grouped by name in file order.
fn group(events: &[Value]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for e in events.iter().filter(|e| e["event"] == "case") {
        let Some(name) = e["name"].as_str() else {
            continue;
        };
        let route = e["route"].as_str().map(str::to_string);
        let i = match groups.iter().position(|g| g.key == name) {
            Some(i) => i,
            None => {
                let base = match &route {
                    Some(r) => name
                        .strip_suffix(&format!(" [{r}]"))
                        .unwrap_or(name)
                        .to_string(),
                    None => name.to_string(),
                };
                groups.push(Group {
                    key: name.to_string(),
                    base,
                    route,
                    runs: Runs::default(),
                });
                groups.len() - 1
            }
        };
        let r = &mut groups[i].runs;
        r.passed.push(e["status"] == "passed");
        r.tokens.push(
            USAGE_KEYS
                .iter()
                .map(|k| e["usage"][*k].as_u64().unwrap_or(0))
                .sum::<u64>() as f64,
        );
        r.cost.push(e["cost_usd"].as_f64().unwrap_or(0.0));
        r.turns.push(
            e["turns"]
                .as_f64()
                .or_else(|| e["attempts"].as_f64())
                .unwrap_or(0.0),
        );
        r.duration.push(e["duration_ms"].as_f64().unwrap_or(0.0));
    }
    groups
}

fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        0.0
    } else {
        xs.iter().sum::<f64>() / xs.len() as f64
    }
}

/// Sample variance (n - 1); 0 below two values.
fn variance(xs: &[f64]) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let m = mean(xs);
    xs.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (xs.len() - 1) as f64
}

/// A lower-is-better metric judged by the Welch interval of mean(B) - mean(A).
fn interval_metric(a: &[f64], b: &[f64]) -> Metric {
    let diff = mean(b) - mean(a);
    let mut m = Metric {
        a: mean(a),
        b: mean(b),
        diff,
        interval: None,
        verdict: Verdict::Noise,
    };
    if a.len() < 2 || b.len() < 2 {
        return m;
    }
    let (na, nb) = (a.len() as f64, b.len() as f64);
    let (ta, tb) = (variance(a) / na, variance(b) / nb);
    if ta == 0.0 && tb == 0.0 {
        m.interval = Some([diff, diff]);
        m.verdict = if diff.abs() < 1e-12 {
            Verdict::Noise
        } else if diff < 0.0 {
            Verdict::Better
        } else {
            Verdict::Worse
        };
        return m;
    }
    let se = (ta + tb).sqrt();
    let df = se.powi(4) / (ta * ta / (na - 1.0) + tb * tb / (nb - 1.0));
    let half = t_crit((df + 1e-9).floor() as usize) * se;
    let (lo, hi) = (diff - half, diff + half);
    m.interval = Some([lo, hi]);
    m.verdict = if lo > 0.0 {
        Verdict::Worse
    } else if hi < 0.0 {
        Verdict::Better
    } else {
        Verdict::Noise
    };
    m
}

/// Pass counts: needs at least 3 runs on each side, and a change of 2 passes.
fn pass_metric(a: &Runs, b: &Runs) -> Metric {
    let rate = |r: &Runs| r.passes() as f64 / r.n().max(1) as f64;
    let diff = b.passes() as f64 - a.passes() as f64;
    let verdict = if a.n().min(b.n()) < 3 {
        Verdict::Noise
    } else if diff <= -2.0 {
        Verdict::Worse
    } else if diff >= 2.0 {
        Verdict::Better
    } else {
        Verdict::Noise
    };
    Metric {
        a: rate(a),
        b: rate(b),
        diff: rate(b) - rate(a),
        interval: None,
        verdict,
    }
}

fn pct(a: f64, b: f64) -> Option<f64> {
    (a != 0.0).then(|| (b - a) / a * 100.0)
}

fn total(a: f64, b: f64) -> Total {
    Total {
        a,
        b,
        change_pct: pct(a, b),
    }
}

fn compare_groups(a_label: &str, b_label: &str, ga: Vec<Group>, gb: Vec<Group>) -> Comparison {
    let mut cases = Vec::new();
    let (mut pa, mut pb) = (0.0, 0.0);
    let mut sums = [(0.0, 0.0); 4];
    let mut both = 0;
    for g in &ga {
        let Some(h) = gb.iter().find(|h| h.key == g.key) else {
            cases.push(CaseCmp {
                name: g.base.clone(),
                route: g.route.clone(),
                presence: Presence::OnlyA,
                runs_a: g.runs.n(),
                runs_b: 0,
                metrics: BTreeMap::new(),
                note: None,
            });
            continue;
        };
        let (a, b) = (&g.runs, &h.runs);
        let series: [(&[f64], &[f64]); 4] = [
            (&a.tokens, &b.tokens),
            (&a.cost, &b.cost),
            (&a.turns, &b.turns),
            (&a.duration, &b.duration),
        ];
        let mut metrics = BTreeMap::new();
        metrics.insert(METRICS[0].to_string(), pass_metric(a, b));
        for (i, (x, y)) in series.iter().enumerate() {
            let m = interval_metric(x, y);
            sums[i].0 += m.a;
            sums[i].1 += m.b;
            metrics.insert(METRICS[i + 1].to_string(), m);
        }
        both += 1;
        pa += a.passes() as f64;
        pb += b.passes() as f64;
        let note = (a.n().min(b.n()) < 2)
            .then(|| "a side has fewer than 2 runs: pass --repeat N (N of 2 or more) to judge it, so intervals are n/a and verdicts are noise".to_string());
        cases.push(CaseCmp {
            name: g.base.clone(),
            route: g.route.clone(),
            presence: Presence::Both,
            runs_a: a.n(),
            runs_b: b.n(),
            metrics,
            note,
        });
    }
    for h in gb.iter().filter(|h| !ga.iter().any(|g| g.key == h.key)) {
        cases.push(CaseCmp {
            name: h.base.clone(),
            route: h.route.clone(),
            presence: Presence::OnlyB,
            runs_a: 0,
            runs_b: h.runs.n(),
            metrics: BTreeMap::new(),
            note: None,
        });
    }
    let worse = cases
        .iter()
        .any(|c| c.metrics.values().any(|m| m.verdict == Verdict::Worse));
    Comparison {
        a: a_label.to_string(),
        b: b_label.to_string(),
        cases,
        totals: Totals {
            cases: both,
            passed: total(pa, pb),
            tokens: total(sums[0].0, sums[0].1),
            cost_usd: total(sums[1].0, sums[1].1),
            turns: total(sums[2].0, sums[2].1),
            duration_ms: total(sums[3].0, sums[3].1),
        },
        worse,
    }
}

/// A value with a `/` or naming an existing path is used as given; a bare
/// name is a file under `<repo>/.harn/evals`.
pub fn resolve(root: &Path, value: &str) -> PathBuf {
    if value.contains('/') || Path::new(value).exists() {
        PathBuf::from(value)
    } else {
        runs::evals_dir(root).join(value)
    }
}

/// Compares the `case` lines of two result sets already in memory.
pub fn compare_events(a_label: &str, b_label: &str, a: &[Value], b: &[Value]) -> Comparison {
    compare_groups(a_label, b_label, group(a), group(b))
}

/// Compares two result files. An unreadable file is an error.
pub fn compare(root: &Path, a: &str, b: &str) -> Result<Comparison> {
    let load = |v: &str| -> Result<Vec<Group>> {
        let p = resolve(root, v);
        let events = runs::read_jsonl(&p).with_context(|| p.display().to_string())?;
        Ok(group(&events))
    };
    Ok(compare_groups(a, b, load(a)?, load(b)?))
}

fn num(metric: &str, x: f64) -> String {
    match metric {
        "pass_rate" => format!("{:.0}%", x * 100.0),
        "cost_usd" => format!("{x:.4}"),
        "duration_ms" => format!("{:.1}s", x / 1000.0),
        "turns" => format!("{x:.1}"),
        _ => format!("{x:.0}"),
    }
}

pub fn render(c: &Comparison) -> String {
    let mut out = format!("A: {}\nB: {}\n", c.a, c.b);
    for case in c.cases.iter().filter(|k| k.presence == Presence::Both) {
        let label = match &case.route {
            Some(r) => format!("{} [{r}]", case.name),
            None => case.name.clone(),
        };
        out.push_str(&format!(
            "\n{label} (runs: A {}, B {})\n{:<12} {:>12} {:>12} {:>12} {:>24} {:>8}\n",
            case.runs_a, case.runs_b, "metric", "A", "B", "diff", "95% interval", "verdict"
        ));
        for k in METRICS {
            let m = &case.metrics[k];
            let iv = match m.interval {
                Some([lo, hi]) => format!("[{}, {}]", num(k, lo), num(k, hi)),
                None => "n/a".to_string(),
            };
            let verdict = format!("{:?}", m.verdict).to_lowercase();
            out.push_str(&format!(
                "{k:<12} {:>12} {:>12} {:>12} {iv:>24} {verdict:>8}\n",
                num(k, m.a),
                num(k, m.b),
                num(k, m.diff),
            ));
        }
        if let Some(n) = &case.note {
            out.push_str(&format!("note: {n}\n"));
        }
    }
    let t = &c.totals;
    out.push_str(&format!(
        "\ntotals over {} case(s) in both:\n{:<12} {:>12} {:>12} {:>10}\n",
        t.cases, "metric", "A", "B", "change"
    ));
    for (k, v) in [
        ("passed", &t.passed),
        ("tokens", &t.tokens),
        ("cost_usd", &t.cost_usd),
        ("turns", &t.turns),
        ("duration_ms", &t.duration_ms),
    ] {
        let f = |x: f64| match k {
            "passed" | "tokens" => format!("{x:.0}"),
            _ => num(k, x),
        };
        let ch = v
            .change_pct
            .map(|p| format!("{p:+.1}%"))
            .unwrap_or_else(|| "n/a".to_string());
        out.push_str(&format!("{k:<12} {:>12} {:>12} {ch:>10}\n", f(v.a), f(v.b)));
    }
    for (p, label) in [
        (Presence::OnlyA, "only in A"),
        (Presence::OnlyB, "only in B"),
    ] {
        for case in c.cases.iter().filter(|k| k.presence == p) {
            let route = case
                .route
                .as_ref()
                .map(|r| format!(" [{r}]"))
                .unwrap_or_default();
            out.push_str(&format!("{label}: {}{route}\n", case.name));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(name: &str, status: &str, cost: f64) -> Value {
        json!({"event": "case", "name": name, "status": status, "cost_usd": cost,
               "usage": {"input_tokens": 10, "output_tokens": 5}, "attempts": 2,
               "duration_ms": 1000})
    }

    fn cmp(a: Vec<Value>, b: Vec<Value>) -> Comparison {
        compare_groups("A", "B", group(&a), group(&b))
    }

    fn verdict(c: &Comparison, m: &str) -> Verdict {
        c.cases[0].metrics[m].verdict
    }

    fn costs(xs: &[f64]) -> Vec<Value> {
        xs.iter().map(|c| line("x", "passed", *c)).collect()
    }

    #[test]
    fn welch_hand_check() {
        let m = interval_metric(&[10.0, 12.0, 14.0], &[20.0, 22.0, 24.0]);
        let [lo, hi] = m.interval.unwrap();
        assert!((m.diff - 10.0).abs() < 1e-9);
        assert!((lo - 5.467).abs() < 1e-3, "{lo}");
        assert!((hi - 14.533).abs() < 1e-3, "{hi}");
        assert_eq!(m.verdict, Verdict::Worse);
    }

    #[test]
    fn clearly_lower_cost_is_better() {
        let c = cmp(costs(&[1.0, 1.1, 0.9]), costs(&[0.2, 0.25, 0.15]));
        assert_eq!(verdict(&c, "cost_usd"), Verdict::Better);
        assert!(!c.worse);
    }

    #[test]
    fn overlapping_samples_are_noise() {
        let c = cmp(costs(&[1.0, 1.4, 0.8]), costs(&[1.1, 0.9, 1.3]));
        assert_eq!(verdict(&c, "cost_usd"), Verdict::Noise);
    }

    #[test]
    fn zero_variance_uses_the_sign() {
        let m = interval_metric(&[1.0, 1.0], &[1.0, 1.0]);
        assert_eq!(m.verdict, Verdict::Noise);
        let m = interval_metric(&[1.0, 1.0], &[2.0, 2.0]);
        assert_eq!(m.verdict, Verdict::Worse);
    }

    #[test]
    fn a_case_missing_from_b_is_only_in_a_and_not_in_totals() {
        let a = vec![line("x", "passed", 1.0), line("gone", "passed", 5.0)];
        let b = vec![line("x", "passed", 2.0)];
        let c = cmp(a, b);
        let gone = c.cases.iter().find(|k| k.name == "gone").unwrap();
        assert_eq!(gone.presence, Presence::OnlyA);
        assert_eq!(c.totals.cases, 1);
        assert_eq!(c.totals.cost_usd.a, 1.0);
        assert!(render(&c).contains("only in A: gone"));
    }

    fn runs_with(passes: usize, n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| line("x", if i < passes { "passed" } else { "failed" }, 1.0))
            .collect()
    }

    #[test]
    fn pass_rate_needs_a_drop_of_two_and_three_runs() {
        let v = |pa, pb, n| verdict(&cmp(runs_with(pa, n), runs_with(pb, n)), "pass_rate");
        assert_eq!(v(5, 3, 5), Verdict::Worse);
        assert_eq!(v(5, 4, 5), Verdict::Noise);
        assert_eq!(v(2, 0, 2), Verdict::Noise);
        assert_eq!(v(3, 5, 5), Verdict::Better);
    }

    #[test]
    fn one_run_is_noise_with_a_note() {
        let c = cmp(costs(&[1.0]), costs(&[9.0]));
        assert_eq!(verdict(&c, "cost_usd"), Verdict::Noise);
        assert!(c.cases[0].metrics["cost_usd"].interval.is_none());
        assert!(c.cases[0].note.as_ref().unwrap().contains("--repeat"));
    }

    #[test]
    fn turns_fall_back_to_attempts_and_non_case_lines_are_ignored() {
        let mut with_turns = line("x", "passed", 1.0);
        with_turns["turns"] = json!(7);
        let g = group(&[
            with_turns,
            line("x", "passed", 1.0),
            json!({"event": "stopped"}),
        ]);
        assert_eq!(g[0].runs.turns, [7.0, 2.0]);
        assert_eq!(g[0].runs.tokens, [15.0, 15.0]);
    }

    #[test]
    fn the_route_suffix_is_dropped_from_the_shown_name() {
        let mut l = line("x [fast]", "passed", 1.0);
        l["route"] = json!("fast");
        let g = group(&[l]);
        assert_eq!(
            (g[0].base.as_str(), g[0].route.as_deref()),
            ("x", Some("fast"))
        );
    }

    #[test]
    fn a_bare_name_resolves_under_evals() {
        let root = Path::new("/r");
        assert_eq!(
            resolve(root, "no-such-file-for-harn.jsonl"),
            root.join(".harn/evals/no-such-file-for-harn.jsonl")
        );
        assert_eq!(resolve(root, "a/b.jsonl"), PathBuf::from("a/b.jsonl"));
    }
}
