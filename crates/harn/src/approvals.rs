//! `[approvals]` rules: steps autopilot must not take without a person.

use serde::{Deserialize, Serialize};

use crate::config::Approvals;
use crate::router::glob_match;

/// The autopilot step a hold is waiting to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Land,
    Pr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Waiting,
    Rejected,
}

/// A card held back for a person: which rule, which step, since when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    pub rule: String,
    pub step: Step,
    /// Epoch ms when the hold was set.
    pub since: u64,
    pub state: State,
}

/// The first rule of `approvals` that applies to a card that changed
/// `changed` and cost `cost_usd`, as a waiting hold for `step`.
pub fn check(
    approvals: &Approvals,
    changed: &[String],
    cost_usd: f64,
    step: Step,
    since: u64,
) -> Option<Hold> {
    let rule = path_rule(approvals, changed).or_else(|| cost_rule(approvals, cost_usd))?;
    Some(Hold {
        rule,
        step,
        since,
        state: State::Waiting,
    })
}

fn path_rule(approvals: &Approvals, changed: &[String]) -> Option<String> {
    for pattern in &approvals.paths {
        if let Some(f) = changed.iter().find(|f| glob_match(pattern, f)) {
            return Some(format!("paths: {pattern} matched {f}"));
        }
    }
    None
}

fn cost_rule(approvals: &Approvals, cost_usd: f64) -> Option<String> {
    (approvals.cost_usd > 0.0 && cost_usd > approvals.cost_usd).then(|| {
        format!(
            "cost_usd: ${cost_usd:.2} is above ${:.2}",
            approvals.cost_usd
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(paths: &[&str], cost: f64) -> Approvals {
        Approvals {
            deploy: Vec::new(),
            paths: paths.iter().map(|s| s.to_string()).collect(),
            cost_usd: cost,
        }
    }

    fn files(f: &[&str]) -> Vec<String> {
        f.iter().map(|s| s.to_string()).collect()
    }

    fn rule(a: &Approvals, f: &[&str], cost: f64) -> Option<String> {
        check(a, &files(f), cost, Step::Land, 1).map(|h| h.rule)
    }

    #[test]
    fn a_path_match_names_the_rule_and_file() {
        let a = rules(&["migrations/**"], 0.0);
        assert_eq!(
            rule(&a, &["src/a.rs", "migrations/001.sql"], 0.0).as_deref(),
            Some("paths: migrations/** matched migrations/001.sql")
        );
    }

    #[test]
    fn no_match_means_no_hold() {
        let a = rules(&["migrations/**"], 0.0);
        assert_eq!(rule(&a, &["src/a.rs"], 0.0), None);
    }

    #[test]
    fn double_star_spans_segments() {
        let a = rules(&["db/**/*.sql"], 0.0);
        assert!(rule(&a, &["db/x/y/z.sql"], 0.0).is_some());
        assert!(rule(&a, &["db/x/y/z.rs"], 0.0).is_none());
    }

    #[test]
    fn cost_over_holds_under_and_equal_do_not() {
        let a = rules(&[], 5.0);
        assert_eq!(
            rule(&a, &[], 6.2).as_deref(),
            Some("cost_usd: $6.20 is above $5.00")
        );
        assert_eq!(rule(&a, &[], 4.0), None);
        assert_eq!(rule(&a, &[], 5.0), None);
    }

    #[test]
    fn an_empty_config_never_holds() {
        let a = Approvals::default();
        assert_eq!(rule(&a, &["migrations/001.sql"], 100.0), None);
    }

    #[test]
    fn the_hold_carries_step_and_waits() {
        let a = rules(&[], 1.0);
        let h = check(&a, &[], 2.0, Step::Pr, 7).unwrap();
        assert_eq!((h.step, h.since, h.state), (Step::Pr, 7, State::Waiting));
    }
}
