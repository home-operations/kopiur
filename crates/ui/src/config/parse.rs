//! Value parsers for the raw flag strings: empty-means-unset filtering,
//! comma lists, bind addresses and durations.

use super::ConfigError;
use std::net::SocketAddr;
use std::time::Duration;

/// An empty string means "unset": a chart routinely renders a nulled value as
/// `""`, and clap consults the environment before this filter can run.
pub(super) fn nonempty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.is_empty())
}

/// Split a comma-separated value, trimming each item and dropping empties, so
/// `" platform , sre ,"` is two groups rather than four with two blanks.
pub(super) fn csv(value: Option<&str>) -> Vec<String> {
    value
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a bind address, treating an empty value as the default.
pub(super) fn parse_addr(
    name: &'static str,
    value: &str,
    default: &'static str,
) -> Result<SocketAddr, ConfigError> {
    let value = if value.is_empty() { default } else { value };
    value
        .parse::<SocketAddr>()
        .map_err(|source| ConfigError::InvalidAddr {
            name,
            value: value.to_string(),
            source,
        })
}

/// Parse a duration, treating an empty value as the (always valid) default.
pub(super) fn parse_duration_or_default(
    name: &'static str,
    value: &str,
    default: &'static str,
) -> Result<Duration, ConfigError> {
    parse_duration(name, if value.is_empty() { default } else { value })
}

/// Parse `<whole number><unit>` where unit is `s`, `m` or `h`.
///
/// Hand-rolled rather than pulled from a crate because the accepted surface is
/// exactly what the chart documents, and anything else — a float, a bare number,
/// a unit we do not support — must be a startup error naming the env var rather
/// than a silently different timeout.
pub(super) fn parse_duration(name: &'static str, value: &str) -> Result<Duration, ConfigError> {
    let invalid = || ConfigError::InvalidDuration {
        name,
        value: value.to_string(),
    };

    let mut chars = value.chars();
    let unit = chars.next_back().ok_or_else(invalid)?;
    let digits = chars.as_str();
    let scale = match unit {
        's' => 1u64,
        'm' => 60,
        'h' => 3600,
        _ => return Err(invalid()),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let count: u64 = digits.parse().map_err(|_| invalid())?;
    let secs = count.checked_mul(scale).ok_or_else(invalid)?;
    Ok(Duration::from_secs(secs))
}
