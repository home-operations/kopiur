//! `SnapshotPolicy.spec.verification` (ADR-0005 §4 / §15).

use crate::error::ValidationError;
use crate::snapshot_policy::{DeepVerification, QuickVerification, Verification};
use crate::validate::*;

/// Validate `spec.verification`, accumulating all problems.
pub(super) fn validate_verification(v: &Verification) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // Verification (ADR-0005 §4): override schedules must parse, and the optional
    // `successExpr` (ADR-0005 §15) must compile + trial-evaluate to a bool with no
    // out-of-scope variable — rejected at admission rather than at first verify run.
    if let Some(q) = &v.quick {
        errs.extend(validate_quick_verification(q));
    }
    if let Some(d) = &v.deep {
        errs.extend(validate_deep_verification(d));
    }
    if let Some(expr) = &v.success_expr
        && let Err(e) = crate::success_expr::validate_success_expr(expr)
    {
        errs.push(e);
    }
    errs
}

/// `spec.verification.quick`: its schedule and the `kopia snapshot verify` knobs.
fn validate_quick_verification(q: &QuickVerification) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // The flat `verification.quick.cron` shape moved under `quick.schedule`
    // (GitHub #174) — a required schedule would break decode of old persisted
    // objects, so `schedule` is Option and this validator is the gate that
    // rejects a re-apply of the old shape with an actionable pointer.
    match &q.schedule {
        None => errs.push(ValidationError::InvalidFieldValue {
            field: "spec.verification.quick.schedule".to_string(),
            reason: "`verification.quick.cron` moved to \
                     `verification.quick.schedule.cron`. Fix: move your \
                     cron/jitter/timezone fields under `schedule:`"
                .to_string(),
        }),
        Some(s) => {
            if let Err(e) = validate_cron(&s.cron) {
                errs.push(e);
            }
            if let Err(e) = validate_timezone(s.timezone.as_deref()) {
                errs.push(e);
            }
            if let Err(e) = validate_jitter(
                "spec.verification.quick.schedule.jitter",
                s.jitter.as_deref(),
            ) {
                errs.push(e);
            }
        }
    }
    // `kopia snapshot verify` tuning knobs: counts must be at least 1.
    // `maxErrors` is deliberately unconstrained — 0 is a valid, meaningful
    // value (kopia's own default, "stop at the first error").
    for (field, value) in [
        (
            "SnapshotPolicy spec.verification.quick.parallel",
            q.parallel,
        ),
        (
            "SnapshotPolicy spec.verification.quick.fileParallelism",
            q.file_parallelism,
        ),
        (
            "SnapshotPolicy spec.verification.quick.fileQueueLength",
            q.file_queue_length,
        ),
    ] {
        if let Some(p) = value
            && let Some(e) = require_min(field, p.into(), NumericBound::Count)
        {
            errs.push(e);
        }
    }
    errs
}

/// `spec.verification.deep`: its schedule and `restore --parallel`.
fn validate_deep_verification(d: &DeepVerification) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Err(e) = validate_cron(&d.schedule.cron) {
        errs.push(e);
    }
    if let Err(e) = validate_timezone(d.schedule.timezone.as_deref()) {
        errs.push(e);
    }
    if let Err(e) = validate_jitter(
        "spec.verification.deep.schedule.jitter",
        d.schedule.jitter.as_deref(),
    ) {
        errs.push(e);
    }
    // `restore --parallel` under the hood (deep verify IS a restore).
    if let Some(p) = d.parallel
        && let Some(e) = require_min(
            "SnapshotPolicy spec.verification.deep.parallel",
            p.into(),
            NumericBound::Count,
        )
    {
        errs.push(e);
    }
    errs
}
