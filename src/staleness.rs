//! Staleness scoring for ranking items by reclaim priority.

use crate::config::StalenessConfig;

pub fn compute_staleness(
    size_bytes: u64,
    last_modified: Option<i64>,
    now: i64,
    config: &StalenessConfig,
) -> f64 {
    let age_days = match last_modified {
        Some(ts) => ((now - ts).max(0) as f64) / 86400.0,
        None => return size_bytes as f64,
    };
    let factor = config
        .brackets
        .iter()
        .rev()
        .find(|b| age_days >= b.days as f64)
        .map(|b| b.factor)
        .unwrap_or(config.default_factor);
    size_bytes as f64 * factor
}

pub fn staleness_label(active: Option<bool>, age_days: Option<f64>) -> &'static str {
    if active == Some(true) {
        return "active";
    }
    match age_days {
        None => "unknown",
        Some(d) if d < 7.0 => "fresh",
        Some(d) if d < 30.0 => "cooling",
        Some(d) if d < 90.0 => "stale",
        Some(d) if d < 180.0 => "very stale",
        _ => "dormant",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_grows_with_age() {
        let now = 100_000_000;
        for (days, expected) in [
            (Some(10), 0.0),
            (Some(45), 500.0),
            (Some(120), 1000.0),
            (Some(200), 2000.0),
            (None, 1000.0),
        ] {
            let modified = days.map(|d| now - d * 86400);
            let score = compute_staleness(1000, modified, now, &StalenessConfig::default());
            assert_eq!(score, expected, "{days:?} days");
        }
    }

    #[test]
    fn labels_match_brackets() {
        assert_eq!(staleness_label(Some(true), Some(500.0)), "active");
        assert_eq!(staleness_label(None, None), "unknown");
        assert_eq!(staleness_label(Some(false), Some(1.0)), "fresh");
        assert_eq!(staleness_label(Some(false), Some(10.0)), "cooling");
        assert_eq!(staleness_label(Some(false), Some(45.0)), "stale");
        assert_eq!(staleness_label(Some(false), Some(120.0)), "very stale");
        assert_eq!(staleness_label(Some(false), Some(200.0)), "dormant");
    }
}
