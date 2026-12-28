//! Prometheus text output.

use crate::collect::Status;
use std::fmt::Write;

pub fn render(status: &Status) -> String {
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, value: Option<i64>| {
        if let Some(value) = value {
            let _ = write!(
                out,
                "# HELP tycho_{name} {help}\n# TYPE tycho_{name} gauge\ntycho_{name} {value}\n"
            );
        }
    };
    let missed = status
        .repos
        .values()
        .filter(|r| status.tracked.contains(&r.id));
    let missed = missed
        .flat_map(|r| &r.gaps)
        .map(|(a, b)| i64::from(b - a + 1))
        .sum();
    gauge(
        "last_success_timestamp_seconds",
        "End of the last collection without failures.",
        status.last_success,
    );
    gauge(
        "last_run_timestamp_seconds",
        "End of the last collection, with or without failures.",
        status.last_finished,
    );
    gauge(
        "failing",
        "Failures in the last collection.",
        Some(status.failing as i64),
    );
    gauge(
        "tracked_repositories",
        "Repositories being tracked.",
        Some(status.tracked.len() as i64),
    );
    gauge(
        "missed_days",
        "Days without star data, summed over tracked repositories.",
        Some(missed),
    );
    gauge(
        "github_rate_limit_remaining",
        "Requests GitHub still allows in this hour.",
        status.limits.remaining,
    );
    gauge(
        "github_token_expiry_timestamp_seconds",
        "When the first GitHub token expires. Absent if none does.",
        status.limits.token_expires,
    );
    out
}
