//! [`policy_fix_fallback`]: the remediation a policy refusal always ends in.

/// The remediation [`OpsError::PolicyInvalid`](super::OpsError::PolicyInvalid) appends when the validation
/// message carries no `Fix:` of its own, so the message always ends in one.
/// Empty when the validator already said what to do.
pub fn policy_fix_fallback(source: &kopiur_api::error::ValidationError) -> &'static str {
    if source.to_string().contains("Fix: ") {
        ""
    } else {
        ". Fix: correct the SnapshotPolicy's sources (its pvcSelector or source \
         paths) so they validate, then run it again"
    }
}
