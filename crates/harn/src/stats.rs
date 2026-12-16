//! Mean, sample standard deviation and a 95% confidence half-width, for
//! reporting repeated eval runs.

/// Two-sided 95% Student t values for df 1..=29.
const T95: [f64; 29] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
    2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
    2.052, 2.048, 2.045,
];

/// Two-sided 95% t value for `df` degrees of freedom: the table through 30,
/// 1.96 above.
pub fn t_crit(df: usize) -> f64 {
    match df {
        0 | 1 => T95[0],
        2..=29 => T95[df - 1],
        30 => 2.042,
        _ => 1.96,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub mean: f64,
    /// Sample standard deviation (n - 1); 0 for fewer than 2 values.
    pub sd: f64,
    /// Half-width of the 95% confidence interval of the mean.
    pub ci95: f64,
}

pub fn summarize(xs: &[f64]) -> Stats {
    let n = xs.len();
    if n == 0 {
        return Stats {
            n: 0,
            mean: 0.0,
            sd: 0.0,
            ci95: 0.0,
        };
    }
    let mean = xs.iter().sum::<f64>() / n as f64;
    if n == 1 {
        return Stats {
            n,
            mean,
            sd: 0.0,
            ci95: 0.0,
        };
    }
    let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
    let sd = var.sqrt();
    let t = if n <= 30 { T95[n - 2] } else { 1.96 };
    Stats {
        n,
        mean,
        sd,
        ci95: t * sd / (n as f64).sqrt(),
    }
}

/// `mean ± half-width` with `decimals` places.
pub fn plus_minus(s: &Stats, decimals: usize) -> String {
    format!("{:.d$} ± {:.d$}", s.mean, s.ci95, d = decimals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sample() {
        let s = summarize(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(s.n, 5);
        assert!((s.mean - 3.0).abs() < 1e-12);
        assert!((s.sd - 2.5f64.sqrt()).abs() < 1e-12);
        assert!((s.ci95 - 2.776 * 2.5f64.sqrt() / 5f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn t_table_edges() {
        assert_eq!(t_crit(1), 12.706);
        assert_eq!(t_crit(4), 2.776);
        assert_eq!(t_crit(30), 2.042);
        assert_eq!(t_crit(31), 1.96);
    }

    #[test]
    fn one_value_has_no_spread() {
        let s = summarize(&[4.0]);
        assert_eq!((s.n, s.mean, s.sd, s.ci95), (1, 4.0, 0.0, 0.0));
    }

    #[test]
    fn empty_is_zeros() {
        let s = summarize(&[]);
        assert_eq!((s.n, s.mean, s.sd, s.ci95), (0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn above_thirty_uses_normal() {
        let xs: Vec<f64> = (0..31).map(|i| i as f64).collect();
        let s = summarize(&xs);
        assert!((s.ci95 - 1.96 * s.sd / 31f64.sqrt()).abs() < 1e-12);
        let xs30: Vec<f64> = (0..30).map(|i| i as f64).collect();
        let s30 = summarize(&xs30);
        assert!((s30.ci95 - 2.045 * s30.sd / 30f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn plus_minus_formats() {
        let s = summarize(&[1.0, 3.0]);
        assert!(plus_minus(&s, 1).starts_with("2.0 ± "));
    }
}
