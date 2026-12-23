//! `spec.health` and `spec.concurrency`, shared by both repository kinds.

use crate::error::{ValidationError, ValidationResult};
use crate::repository::RepositoryHealthSpec;
use crate::validate::*;

/// `spec.health` rules shared by `Repository` and `ClusterRepository`
/// (ADR-0005 §13). The index-blob warning threshold must be non-negative: a
/// negative count is nonsensical, and `0` is the documented sentinel that
/// disables the warning (so it is allowed). `context` names the kind for the
/// message ("Repository" / "ClusterRepository").
pub fn validate_repository_health(
    health: Option<&RepositoryHealthSpec>,
    context: &str,
) -> ValidationResult {
    if let Some(h) = health
        && let Some(t) = h.index_blob_warn_threshold
        && t < 0
    {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{context} health.indexBlobWarnThreshold"),
            reason: format!("must be >= 0 (got {t}); 0 disables the warning"),
        });
    }
    if let Some(probe) = health.and_then(|h| h.probe.as_ref()) {
        if let Some(raw) = probe.interval.as_deref() {
            match crate::duration::parse_go_duration(raw) {
                None => {
                    return Err(ValidationError::InvalidFieldValue {
                        field: format!("{context} health.probe.interval"),
                        reason: format!(
                            "{raw:?} is not a valid duration. Fix: use a Go-style duration like \
                             30s, 5m, or 1h; omit the field for the default (30m)"
                        ),
                    });
                }
                Some(d) if d < crate::consts::MIN_HEALTH_PROBE_INTERVAL => {
                    return Err(ValidationError::InvalidFieldValue {
                        field: format!("{context} health.probe.interval"),
                        reason: format!(
                            "{raw:?} is shorter than the 30s minimum. Fix: use 30s or more \
                             (default 30m)"
                        ),
                    });
                }
                Some(_) => {}
            }
        }
        if let Some(t) = probe.failure_threshold
            && t < 1
        {
            return Err(ValidationError::InvalidFieldValue {
                field: format!("{context} health.probe.failureThreshold"),
                reason: format!(
                    "must be >= 1 (got {t}); it is how many failed probes in a row raise the \
                     warning"
                ),
            });
        }
    }
    Ok(())
}

/// `spec.concurrency` rules shared by `Repository` and `ClusterRepository`
/// (`context` names the kind for the message). `maxConcurrentDeleteJobs` must be
/// at least 1: 0 would never delete anything, and there is deliberately no
/// "unlimited" spelling. `maxConcurrentJobs` keeps its own contract (0 means
/// unlimited), so it is not checked here, and neither is
/// `maxConcurrentVerifyJobs` (#892): every value of it is meaningful — `0` is
/// its documented "unlimited" opt-out and any positive value is a cap — so
/// there is no value to refuse. Its resolver is
/// [`crate::consts::effective_max_concurrent_verify_jobs`].
pub fn validate_repository_concurrency(
    concurrency: Option<&crate::common::ConcurrencySpec>,
    context: &str,
) -> Vec<ValidationError> {
    concurrency
        .and_then(|c| c.max_concurrent_delete_jobs)
        .and_then(|n| {
            require_min(
                &format!("{context} spec.concurrency.maxConcurrentDeleteJobs"),
                i64::from(n),
                NumericBound::Count,
            )
        })
        .into_iter()
        .collect()
}
