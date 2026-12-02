//! RFC3339 parsing with the "malformed means absent" contract every status /
//! annotation timestamp reader wants: a bad value must lose a comparison or
//! leave a gauge unset, never abort a reconcile. Sites that must REPORT a
//! malformed value (`map_err` into an actionable error) parse it themselves.

use chrono::{DateTime, Utc};

/// Parse an RFC3339 instant into UTC; `None` when it is not one.
///
/// ```
/// use kopiur_api::common::parse_rfc3339_utc;
/// let t = parse_rfc3339_utc("2026-01-01T00:00:00+02:00").unwrap();
/// assert_eq!(t.to_rfc3339(), "2025-12-31T22:00:00+00:00");
/// assert_eq!(parse_rfc3339_utc("yesterday"), None);
/// ```
pub fn parse_rfc3339_utc(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Parse an RFC3339 instant into whole unix seconds; `None` when it is not one.
pub fn rfc3339_unix_secs(s: &str) -> Option<i64> {
    parse_rfc3339_utc(s).map(|t| t.timestamp())
}
