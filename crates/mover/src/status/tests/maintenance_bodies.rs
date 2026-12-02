//! Maintenance status bodies: which clock a run advances and how the
//! reclaimed-bytes and index-blob figures are reported (#458).

use super::*;
use crate::error::KopiaOp;
use crate::workspec::MaintenanceOp;
use kopiur_kopia::MaintenanceMode;

fn maint_op(mode: MaintenanceMode) -> MaintenanceOp {
    MaintenanceOp {
        mode,
        owner: "kopiur/prod/nas".into(),
        owner_aliases: Vec::new(),
        takeover_policy: kopiur_api::TakeoverPolicy::Never,
    }
}

#[test]
fn quick_run_advances_only_quick_clock() {
    let now = chrono::Utc::now();
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Quick),
        &now,
        &MaintenanceObservations {
            reclaimed_bytes: Some(4096),
            index_blob_count: None,
        },
    );
    assert!(body["status"]["quick"]["lastRunAt"].is_string());
    assert_eq!(body["status"]["quick"]["lastContentReclaimedBytes"], 4096);
    assert!(
        body["status"]["full"].is_null(),
        "a quick run must not stamp the full clock"
    );
    assert_eq!(body["status"]["ownership"]["owner"], "kopiur/prod/nas");
}

#[test]
fn full_run_subsumes_quick_clock() {
    let now = chrono::Utc::now();
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Full),
        &now,
        &MaintenanceObservations::default(),
    );
    // Full subsumes quick: both clocks advance so quick isn't immediately due.
    assert!(body["status"]["full"]["lastRunAt"].is_string());
    assert!(body["status"]["quick"]["lastRunAt"].is_string());
    assert_eq!(
        body["status"]["full"]["lastRunAt"],
        body["status"]["quick"]["lastRunAt"]
    );
}

/// #458: the reclaimed figure belongs to the mode that RAN. A full run must
/// not stamp it on `quick` — `crates/controller/src/maintenance/mod.rs` reads
/// `full.lastContentReclaimedBytes` for the gauge, and an operator reading
/// `quick` must not be shown a full run's bytes.
#[test]
fn full_run_stamps_reclaimed_bytes_only_on_full() {
    let now = chrono::Utc::now();
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Full),
        &now,
        &MaintenanceObservations {
            reclaimed_bytes: Some(3_900_000_000),
            index_blob_count: None,
        },
    );
    assert_eq!(
        body["status"]["full"]["lastContentReclaimedBytes"],
        3_900_000_000i64
    );
    // Explicit null, not the figure and not a leftover: the merge-patch
    // removes the key, so the subsumed quick clock carries no byte figure
    // that a quick run did not measure.
    assert!(
        body["status"]["quick"]["lastContentReclaimedBytes"].is_null(),
        "a full run must clear, never stamp, quick's reclaimed figure"
    );
    assert!(
        body["status"]["quick"]
            .as_object()
            .expect("quick is an object")
            .contains_key("lastContentReclaimedBytes"),
        "the clear must be an EXPLICIT null (merge-patch key removal), not an omission"
    );
}

/// An unmeasurable run (a quick run on an epoch repository, or a failed or
/// timed-out post-run `maintenance info`) must CLEAR the figure — not report
/// `0`, and not leave the previous run's number standing. An omitted key in
/// a merge patch is a no-op, so only an EXPLICIT null actually removes it:
/// the same treatment `full_run_stamps_reclaimed_bytes_only_on_full` pins
/// for the subsumed quick clock. Without it, a bumped `lastRunAt` sits
/// beside a stale byte figure — the #458 lie in a new costume.
#[test]
fn unmeasured_run_clears_reclaimed_bytes_rather_than_leaving_a_stale_figure() {
    let now = chrono::Utc::now();
    for mode in [MaintenanceMode::Quick, MaintenanceMode::Full] {
        let body = maintenance_ran_body(&maint_op(mode), &now, &MaintenanceObservations::default());
        let ran = match mode {
            MaintenanceMode::Quick => &body["status"]["quick"],
            MaintenanceMode::Full => &body["status"]["full"],
        };
        assert!(
            ran["lastContentReclaimedBytes"].is_null(),
            "{mode:?}: an unmeasured run must not claim a figure"
        );
        assert!(
            ran.as_object()
                .expect("run block")
                .contains_key("lastContentReclaimedBytes"),
            "{mode:?}: the clear must be an EXPLICIT null (merge-patch key removal), not \
                 an omission — an omitted key leaves the previous run's figure standing"
        );
        assert!(
            ran["lastRunAt"].is_string(),
            "{mode:?}: the clock still advances"
        );
    }
}

/// #458: the post-run index-blob recount rides the same body, at the TOP of
/// the status (it describes the repository, not the run's kind) and with its
/// own timestamp so the repository reconcilers can compare it against their
/// bootstrap observation.
#[test]
fn ran_body_carries_the_index_blob_recount_with_its_own_timestamp() {
    let now = ts();
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Full),
        &now,
        &MaintenanceObservations {
            reclaimed_bytes: Some(1),
            index_blob_count: Some(312),
        },
    );
    assert_eq!(body["status"]["observedIndexBlobs"]["count"], 312);
    assert_eq!(
        body["status"]["observedIndexBlobs"]["observedAt"],
        now.to_rfc3339()
    );
    // It is NOT nested under the per-mode blocks: a quick and a full run
    // observe the same repository.
    assert!(body["status"]["full"].get("observedIndexBlobs").is_none());
    assert!(body["status"]["quick"].get("observedIndexBlobs").is_none());
}

/// A recount that timed out or failed must leave the key absent — `0` would
/// read as a perfectly healthy index and silently clear a real warning.
#[test]
fn unmeasured_recount_omits_observed_index_blobs() {
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Quick),
        &ts(),
        &MaintenanceObservations {
            reclaimed_bytes: Some(0),
            index_blob_count: None,
        },
    );
    assert!(
        body["status"]
            .as_object()
            .expect("status")
            .get("observedIndexBlobs")
            .is_none(),
        "an unmeasured recount must not publish a zero count"
    );
}

/// A measured zero is a real observation and must be reported as `0`, which
/// is exactly why `None` may not also be written as `0`.
#[test]
fn measured_zero_is_reported() {
    let body = maintenance_ran_body(
        &maint_op(MaintenanceMode::Quick),
        &chrono::Utc::now(),
        &MaintenanceObservations {
            reclaimed_bytes: Some(0),
            index_blob_count: None,
        },
    );
    assert_eq!(body["status"]["quick"]["lastContentReclaimedBytes"], 0);
}

/// MOV-3: the `MaintenanceFailed` condition names the step that ACTUALLY
/// failed — a bad-credentials connect no longer reads "throttle failed", nor a
/// set-client / info / set-owner failure "run failed" — and the message stays
/// byte-stable across repeated failures (no status churn).
#[test]
fn maintenance_failed_body_names_the_failing_step() {
    let auth = KopiaError::NonZeroExit {
        args: "x".into(),
        code: Some(1),
        class: KopiaErrorClass::AuthFailure,
        stderr_tail: "invalid repository password".into(),
    };
    let message = |op: KopiaOp| {
        maintenance_failed_body(op, &auth)["status"]["conditions"][0]["message"]
            .as_str()
            .expect("message is a string")
            .to_string()
    };
    for (op, step) in [
        (KopiaOp::MaintenanceConnect, "connect"),
        (KopiaOp::ThrottleSet, "throttle"),
        (KopiaOp::MaintenanceSetClient, "set-client identity"),
        (KopiaOp::MaintenanceInfo, "info"),
        (KopiaOp::MaintenanceSetOwner, "ownership claim"),
        (KopiaOp::MaintenanceRun, "run"),
    ] {
        assert_eq!(maintenance_step(op), step);
        let first = message(op);
        assert!(
            first.starts_with(&format!("kopia maintenance {step} failed")),
            "{op:?} must name step {step:?}: {first}"
        );
        assert!(
            first.contains(KopiaErrorClass::AuthFailure.summary()),
            "{first}"
        );
        assert_eq!(first, message(op), "{op:?} message must be byte-stable");
    }
}
