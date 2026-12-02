//! `SnapshotSchedule` admission.

use kopiur_api as api;

use api::snapshot_schedule::SnapshotScheduleSpec;

use super::decode::{decode_object_spec, raw_object};
use super::response::with_warnings;
use crate::error::{AdmissionError, AdmissionResult};
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};

// --- SnapshotSchedule ---------------------------------------------------------

pub(super) fn handle_snapshot_schedule(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotScheduleSpec = decode_object_spec(obj, "SnapshotSchedule")?;

    let mut errs = api::validate::validate_backup_schedule(&spec);
    // Admission-only: the jitter 24h cap and the non-negative
    // `startingDeadlineSeconds` rule, both tightenings over stored fields.
    errs.extend(api::validate::validate_backup_schedule_admission_extras(
        &spec,
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // No spec-mutating defaulting here: `schedule.runOnCreate` (false) and
    // `schedule.concurrencyPolicy` (Forbid) now carry real OpenAPI `default:`s in the
    // CRD schema (ADR-0005 §1), so the apiserver materializes them. The webhook writes
    // no user spec (the status-only-write invariant, ADR-0005 §14(d)) — a write-back
    // into spec makes Argo/Flux perpetually `OutOfSync`.

    // Non-blocking footgun warning for a sub-hourly cadence (issue #249): per-run
    // Snapshot CRs accumulate up to the retention window and each re-reconciles for
    // its whole life, so a sub-hourly schedule with a wide retention can pile up
    // thousands of CRs. A warning, not a rejection — sub-hourly is legitimate.
    let mut warnings: Vec<String> = api::validate::schedule_cr_growth_warning(&spec.schedule.cron)
        .into_iter()
        .collect();
    // #547: each run's Snapshot (and backup Job) is `<schedule>-<14 digits>`.
    if req.operation == Operation::Create
        && let Some(name) = obj.metadata.name.as_deref()
    {
        warnings.extend(api::validate::scheduled_job_name_length_warning(name));
    }
    Ok(with_warnings(resp, warnings))
}
