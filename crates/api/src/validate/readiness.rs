//! Validators for the run-outcome surfaces: `spec.readiness.failureThreshold`
//! (`SnapshotSchedule`, `SnapshotPolicy`, `Maintenance`) and the
//! `SnapshotPolicy` `spec.trigger.manual` token.

use crate::error::{ValidationError, ValidationResult};
use crate::validate::{NumericBound, require_min};

/// `spec.readiness.failureThreshold` must be at least 1. The CRD schema carries
/// the same `minimum: 1`; this is the shared check behind it, so the webhook
/// and the controller refuse a stored `0` with the same message.
pub fn validate_failure_threshold(threshold: u32) -> Option<ValidationError> {
    require_min(
        "spec.readiness.failureThreshold",
        i64::from(threshold),
        NumericBound::FailureThreshold,
    )
}

/// A `spec.trigger.manual` token must be non-empty (not only whitespace) and at most
/// [`MAX_TRIGGER_TOKEN_BYTES`](crate::consts::MAX_TRIGGER_TOKEN_BYTES) bytes
/// (UTF-8 bytes, not characters).
///
/// ```
/// use kopiur_api::validate::validate_trigger_token;
///
/// assert!(validate_trigger_token("v1.2.3").is_ok());
/// assert!(validate_trigger_token("").is_err());
/// assert!(validate_trigger_token("   ").is_err());
/// assert!(validate_trigger_token(&"a".repeat(254)).is_err());
/// ```
pub fn validate_trigger_token(token: &str) -> ValidationResult {
    let max = crate::consts::MAX_TRIGGER_TOKEN_BYTES;
    let reason = if token.trim().is_empty() {
        "is empty, so it can never name a run. Fix: set a non-empty token (an image tag, a \
         release version or a timestamp), or remove spec.trigger.manual"
            .to_string()
    } else if token.len() > max {
        format!(
            "is {} bytes, over the {max}-byte limit. Fix: use a shorter token (an image tag, \
             a release version or a timestamp)",
            token.len()
        )
    } else {
        return Ok(());
    };
    Err(ValidationError::InvalidFieldValue {
        field: "spec.trigger.manual".to_string(),
        reason,
    })
}
