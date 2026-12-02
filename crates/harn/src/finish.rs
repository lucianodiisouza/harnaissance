//! Finish mode: near the Claude plan's usage limit, stop starting fresh work
//! and spend the remaining headroom finishing cards already in flight.

use crate::agent::RateLimit;
use crate::config::Limits;

/// Whether `rl`'s window is close enough to its limit, and far enough from
/// its reset, to hold new work back for it.
fn active_for(rl: &RateLimit, limits: &Limits, now: u64) -> bool {
    let near = rl.status == "allowed_warning"
        || rl.utilization.is_some_and(|u| u >= limits.finish_threshold);
    if !near {
        return false;
    }
    match rl.resets_at {
        Some(r) if r > now => {
            let minutes_to_reset = (r - now) / 60_000;
            minutes_to_reset > limits.finish_min_minutes_to_reset
        }
        // No reset known, or it already passed: nothing to hold work back for.
        _ => false,
    }
}

/// Whether any tracked window is close enough to its limit to hold new work
/// back, per `active_for`. Off entirely when `limits.finish_mode` is false.
pub fn active(observations: &[RateLimit], limits: &Limits, now: u64) -> bool {
    limits.finish_mode && observations.iter().any(|r| active_for(r, limits, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rl(status: &str, utilization: Option<f64>, resets_at: Option<u64>, kind: &str) -> RateLimit {
        RateLimit {
            status: status.into(),
            resets_at,
            kind: Some(kind.into()),
            utilization,
            at: 0,
        }
    }

    #[test]
    fn status_allowed_warning_triggers_regardless_of_utilization() {
        let limits = Limits::default();
        let r = rl(
            "allowed_warning",
            Some(0.1),
            Some(100 * 60_000),
            "five_hour",
        );
        assert!(active(&[r], &limits, 0));
    }

    #[test]
    fn status_allowed_does_not_trigger_below_the_threshold() {
        let limits = Limits::default();
        let r = rl("allowed", Some(0.5), Some(100 * 60_000), "five_hour");
        assert!(!active(&[r], &limits, 0));
    }

    #[test]
    fn status_rejected_with_high_utilization_still_triggers() {
        let limits = Limits::default();
        let r = rl("rejected", Some(0.95), Some(100 * 60_000), "five_hour");
        assert!(active(&[r], &limits, 0));
    }

    #[test]
    fn utilization_at_the_threshold_triggers() {
        let limits = Limits::default();
        let r = rl("allowed", Some(0.8), Some(100 * 60_000), "five_hour");
        assert!(active(&[r], &limits, 0));
    }

    #[test]
    fn utilization_just_below_the_threshold_does_not_trigger() {
        let limits = Limits::default();
        let r = rl("allowed", Some(0.79), Some(100 * 60_000), "five_hour");
        assert!(!active(&[r], &limits, 0));
    }

    #[test]
    fn a_reset_far_enough_away_triggers() {
        let limits = Limits::default();
        let now = 0u64;
        let resets_at = now + 61 * 60_000;
        let r = rl("allowed_warning", None, Some(resets_at), "five_hour");
        assert!(active(&[r], &limits, now));
    }

    #[test]
    fn a_reset_right_at_the_floor_does_not_trigger() {
        let limits = Limits::default();
        let now = 0u64;
        let resets_at = now + 60 * 60_000;
        let r = rl("allowed_warning", None, Some(resets_at), "five_hour");
        assert!(!active(&[r], &limits, now));
    }

    #[test]
    fn ninety_percent_resetting_in_twenty_minutes_does_not_trigger() {
        let limits = Limits::default();
        let now = 0u64;
        let resets_at = now + 20 * 60_000;
        let r = rl("allowed_warning", Some(0.9), Some(resets_at), "five_hour");
        assert!(!active(&[r], &limits, now));
    }

    #[test]
    fn an_unknown_reset_does_not_trigger() {
        let limits = Limits::default();
        let r = rl("allowed_warning", Some(0.95), None, "five_hour");
        assert!(!active(&[r], &limits, 0));
    }

    #[test]
    fn the_two_window_kinds_are_judged_independently() {
        let limits = Limits::default();
        let now = 0u64;
        let far = now + 120 * 60_000;
        let near_reset = now + 5 * 60_000;
        let five_hour = rl("allowed", Some(0.95), Some(near_reset), "five_hour");
        let seven_day = rl("allowed", Some(0.1), Some(far), "seven_day");
        // five_hour is near its limit but resets too soon; seven_day is far
        // from its own limit. Neither should trigger finish mode alone...
        assert!(!active(std::slice::from_ref(&five_hour), &limits, now));
        assert!(!active(std::slice::from_ref(&seven_day), &limits, now));
        // ...but a seven_day window that IS near its limit, with plenty of
        // time left, triggers even while five_hour would not have.
        let seven_day_near = rl("allowed_warning", Some(0.95), Some(far), "seven_day");
        assert!(active(&[five_hour, seven_day_near], &limits, now));
    }

    #[test]
    fn finish_mode_off_never_triggers() {
        let limits = Limits {
            finish_mode: false,
            ..Limits::default()
        };
        let r = rl("rejected", Some(1.0), Some(100 * 60_000), "five_hour");
        assert!(!active(&[r], &limits, 0));
    }
}
