//! Numeric lower bounds ([`NumericBound`], [`require_min`]) and the throttle
//! block built on them.

use crate::error::ValidationError;

/// The semantic class of a numeric lower-bound, so [`require_min`] can attach the
/// right minimum AND a one-line *why* without every caller re-deriving it — the
/// difference between the old terse `"must be >= 1 (got 0)"` and a message that
/// says why 0 is refused and what to do instead. Exhaustive `min`/`because`, so a
/// new bound cannot be added without deciding both (mirrors the type-safety
/// thesis: a knob's meaning is not free-text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericBound {
    /// A worker/parallelism count (`parallel`, `fileParallelism`, …). 0 does no work.
    Count,
    /// A per-second cap (bytes/s or ops/s). kopia reads an ABSENT field as "no limit".
    RatePerSecond,
    /// A megabyte size cap (e.g. `upload.limitMb`).
    Megabytes,
    /// A number of seconds — a Job/pod deadline.
    Seconds,
    /// A retry backoff count, which legitimately allows 0.
    BackoffCount,
    /// A consecutive-failure count that gates readiness (`readiness.failureThreshold`).
    FailureThreshold,
}

impl NumericBound {
    /// The inclusive minimum this bound enforces.
    pub fn min(self) -> i64 {
        match self {
            NumericBound::BackoffCount => 0,
            NumericBound::Count
            | NumericBound::RatePerSecond
            | NumericBound::Megabytes
            | NumericBound::Seconds
            | NumericBound::FailureThreshold => 1,
        }
    }

    /// Why the minimum exists — the `because` clause of the rejection message.
    pub fn because(self) -> &'static str {
        match self {
            NumericBound::Count => "0 would do no work; set a positive count",
            NumericBound::RatePerSecond => {
                "0 would stall the transfer; omit the field for no limit"
            }
            NumericBound::Megabytes => {
                "0 would cap the upload at nothing; omit the field to leave it uncapped"
            }
            NumericBound::Seconds => {
                "a non-positive deadline is rejected by the kubelet (or fails the pod immediately)"
            }
            NumericBound::BackoffCount => "a negative retry budget is meaningless",
            NumericBound::FailureThreshold => {
                "0 would gate Ready before any run has failed; use 1 to gate on the first failure"
            }
        }
    }
}

/// A numeric knob must meet its [`NumericBound`]'s minimum — the shared one-liner
/// behind every `Option<u32>` count / `Option<i64>` rate field (e.g.
/// `RepositoryReplication.spec.sync.parallel`), so the rule, its minimum, AND its
/// rationale are written once instead of re-derived per field. `field` names the
/// exact path for the message (e.g. `"RepositoryReplication spec.sync.parallel"`).
/// Callers only invoke this for a `Some` value — an absent knob is always valid
/// and never reaches this helper.
pub fn require_min(field: &str, value: i64, bound: NumericBound) -> Option<ValidationError> {
    let min = bound.min();
    (value < min).then(|| ValidationError::InvalidFieldValue {
        field: field.to_string(),
        reason: crate::message::Diagnostic::new(format!("must be at least {min} (got {value})"))
            .because(bound.because())
            .to_string(),
    })
}

/// Validate every SET knob of a [`Throttle`](crate::common::Throttle): a cap is a
/// positive rate, so each present field must be >= 1. `field` names the block's
/// path for the message (e.g. `"SnapshotReplication spec.migrate.throttle.source"`),
/// and each knob's own camelCase name is appended.
///
/// A `0` is refused rather than read as "unlimited": kopia's own "no limit" is the
/// ABSENT field, so accepting `0` would give one wire value two plausible meanings
/// (uncapped vs. stalled) — and the one it actually has in kopia is a hard stop.
/// Exhaustively destructured, so a fifth knob cannot be added without deciding its
/// bound here.
pub fn validate_throttle(field: &str, throttle: &crate::common::Throttle) -> Vec<ValidationError> {
    let crate::common::Throttle {
        upload_bytes_per_second,
        download_bytes_per_second,
        read_ops_per_second,
        write_ops_per_second,
    } = throttle;
    [
        ("uploadBytesPerSecond", upload_bytes_per_second),
        ("downloadBytesPerSecond", download_bytes_per_second),
        ("readOpsPerSecond", read_ops_per_second),
        ("writeOpsPerSecond", write_ops_per_second),
    ]
    .into_iter()
    .filter_map(|(knob, value)| {
        value.and_then(|v| require_min(&format!("{field}.{knob}"), v, NumericBound::RatePerSecond))
    })
    .collect()
}
