//! `{ "status": ... }` merge bodies the maintenance flow PATCHes onto the
//! `Maintenance` `.status`: the successful-run clocks, the lease-blocked
//! outcome, and the `MaintenanceFailed` condition. Pure, so every body is
//! unit-asserted without a cluster.

use kopiur_api::Diagnostic;
use kopiur_kopia::{KopiaError, MaintenanceMode};

use crate::error::KopiaOp;
use crate::workspec::MaintenanceOp;

/// What a successful maintenance run measured about the repository, for
/// [`maintenance_ran_body`]. A sub-object rather than positional `Option<i64>`
/// arguments so the two figures — which are both nullable integers — cannot be
/// silently transposed at a call site.
///
/// Every field is best-effort: `kopia maintenance run` emits no machine-readable
/// result, so each figure comes from a follow-up kopia call that must never turn
/// a successful run into a failed Job. `None` is therefore "not measured", and is
/// written as an omitted key, never as `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceObservations {
    /// Bytes of backend storage the run actually freed, from the
    /// `kopia maintenance info` run-history delta
    /// ([`kopiur_kopia::reclaimed_bytes_since`]).
    pub reclaimed_bytes: Option<i64>,
    /// Content-index blob count re-counted after the run (`kopia index list`).
    ///
    /// The repository reconcilers adopt this when it is newer than their own
    /// bootstrap observation, so the `IndexBlobHealth` warning stops quoting a
    /// pre-compaction number (#458).
    pub index_blob_count: Option<i64>,
}

/// `{ "status": ... }` body for a successful maintenance run. A full run also
/// advances the quick clock (full subsumes quick).
///
/// `lastContentReclaimedBytes` is stamped on **only the mode that actually
/// ran**, and is written on EVERY successful run — as a number when the run was
/// measured, and as an explicit `null` when it was not.
///
/// The `null` matters as much as the number. This is a merge patch, so an
/// omitted key leaves whatever was there before; a bumped `lastRunAt` beside the
/// PREVIOUS run's byte figure reads as "this run reclaimed 3.9 GB" for a run
/// whose figure is unknown, which is the exact class of lie #458 was filed
/// about. `null` removes the key instead, so an unmeasured run reports nothing
/// rather than someone else's number. Two paths reach it: a post-run
/// `maintenance info` that failed or timed out, and — permanently — a quick run
/// on a repository using the epoch index manager, which deletes no blobs.
///
/// The same reasoning covers the other direction: on a full run the subsumed
/// quick block also carries an explicit `null`, because its `lastRunAt` is being
/// bumped by a run that was not a quick run.
///
/// The field was previously hardcoded to `0`, which reported "reclaimed
/// nothing" for a run that freed gigabytes. `0` now means a measured zero, and
/// absent means unmeasured; they are never conflated.
pub fn maintenance_ran_body(
    op: &MaintenanceOp,
    now: &chrono::DateTime<chrono::Utc>,
    obs: &MaintenanceObservations,
) -> serde_json::Value {
    let ts = now.to_rfc3339();
    // The block for the mode that ran: it owns the measured figures. The key is
    // ALWAYS present — `null` when unmeasured, so the merge patch CLEARS a
    // previous run's figure rather than leaving it beside the new `lastRunAt`.
    let ran = serde_json::json!({
        "lastRunAt": ts,
        "lastContentReclaimedBytes": obs.reclaimed_bytes,
    });
    let mut status = serde_json::json!({
        "ownership": { "owner": op.owner, "claimedAt": ts },
        "conditions": [lease_condition_body("True", "LeaseClaimed", "maintenance lease claimed", now)],
    });
    // The recount is mode-independent — it describes the repository, not this
    // run's kind — so it sits at the top of the status rather than inside the
    // per-mode block, and carries its own timestamp so the repository
    // reconcilers can tell it apart from their own (older) bootstrap
    // observation. Omitted entirely when the recount did not complete: a `0`
    // here would read as a perfectly healthy index.
    if let Some(count) = obs.index_blob_count {
        status["observedIndexBlobs"] = serde_json::json!({ "count": count, "observedAt": ts });
    }
    match op.mode {
        MaintenanceMode::Quick => {
            status["quick"] = ran;
        }
        MaintenanceMode::Full => {
            // Clock-only for quick, plus the explicit clear described above.
            status["quick"] =
                serde_json::json!({ "lastRunAt": ts, "lastContentReclaimedBytes": null });
            status["full"] = ran;
        }
    }
    serde_json::json!({ "status": status })
}

/// `{ "status": ... }` body when the lease is held by another owner (yield /
/// prompt): record the observed holder and a `LeaseOwned=False` condition.
pub fn lease_blocked_body(owner: &str, reason: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {
            "ownership": { "owner": owner },
            "conditions": [lease_condition_body("False", reason, message, &chrono::Utc::now())],
        }
    })
}

/// `{ "status": ... }` body for a failed maintenance step: kopia invocation `op`
/// failed with `source`. The condition names the step that ACTUALLY failed
/// ([`maintenance_step`]) — a bad-credentials connect must never read "throttle
/// failed" — and its class comes from `source`, the same class the mover's
/// [`MoverError::Kopia`](crate::error::MoverError::Kopia) exits with, so the
/// controller's retry hint cannot drift from the message.
pub fn maintenance_failed_body(op: KopiaOp, source: &KopiaError) -> serde_json::Value {
    maintenance_failure_body(source.class(), maintenance_step(op))
}

/// The step word a `MaintenanceFailed` condition names for a failed `op`.
/// Exhaustive: a new [`KopiaOp`] cannot compile until it decides how it reads
/// in a maintenance condition. Ops the maintenance flow never runs name
/// themselves by their stable label.
pub fn maintenance_step(op: KopiaOp) -> &'static str {
    match op {
        KopiaOp::MaintenanceConnect => "connect",
        KopiaOp::ThrottleSet => "throttle",
        KopiaOp::MaintenanceSetClient => "set-client identity",
        KopiaOp::MaintenanceInfo => "info",
        KopiaOp::MaintenanceSetOwner => "ownership claim",
        KopiaOp::MaintenanceRun => "run",
        KopiaOp::RepositoryConnect
        | KopiaOp::PolicySet
        | KopiaOp::PolicyReplace
        | KopiaOp::SnapshotCreate
        | KopiaOp::SnapshotRestore
        | KopiaOp::SnapshotDelete
        | KopiaOp::SnapshotPin
        | KopiaOp::BatchDeleteSnapshotList
        | KopiaOp::VerifyConnect
        | KopiaOp::SnapshotVerify
        | KopiaOp::QuickVerifySnapshotList
        | KopiaOp::RestoreSnapshotList
        | KopiaOp::RestorePathProbe
        | KopiaOp::DeepVerifySnapshotList
        | KopiaOp::DeepVerifyRestore
        | KopiaOp::ReplicateConnect
        | KopiaOp::RepositorySyncTo
        | KopiaOp::BrowseConnect
        | KopiaOp::SnapshotReplicateSourceConnect
        | KopiaOp::SnapshotReplicateDestConnect
        | KopiaOp::SourcePasswordProbe
        | KopiaOp::SnapshotMigrate
        | KopiaOp::SourceSnapshotList
        | KopiaOp::DestSnapshotList
        | KopiaOp::SourcePolicyExport
        | KopiaOp::DestPolicyList
        | KopiaOp::DestPolicyImport
        | KopiaOp::DestRetentionPin
        | KopiaOp::SeedSourceConnect
        | KopiaOp::SeedLocalConnect
        | KopiaOp::SeedSourcePasswordProbe
        | KopiaOp::SeedSourceSnapshotList
        | KopiaOp::SeedLocalSnapshotList
        | KopiaOp::SeedSyncTo
        | KopiaOp::SeedMigrate
        | KopiaOp::SeedLocalCreate => op.as_str(),
    }
}

/// The one `MaintenanceFailed` condition body, so no failure path can drift in
/// reason, wording or timestamp shape. `step` names which maintenance step
/// failed ([`maintenance_step`]), so the condition tells them apart.
///
/// The message is built from the STABLE per-class [`summary`](kopiur_kopia::KopiaErrorClass::summary)
/// — not the raw error `Display` — for the same two reasons repository conditions
/// use it (see `repository.rs`): it is actionable per class, and it is byte-stable
/// across repeated failures, so re-patching an unchanged `MaintenanceFailed` does
/// not churn status. The volatile kopia detail (stderr tail, exit code) stays in
/// the Job/pod logs. This replaces the old triple-nested
/// `maintenance failed (class X): <op> failed (class X): kopia … failed (…): …`.
fn maintenance_failure_body(class: kopiur_kopia::KopiaErrorClass, step: &str) -> serde_json::Value {
    let message = Diagnostic::new(format!("kopia maintenance {step} failed"))
        .because(class.summary())
        .to_string();
    serde_json::json!({
        "status": {
            "conditions": [lease_condition_body(
                "False",
                "MaintenanceFailed",
                &message,
                &chrono::Utc::now(),
            )],
        }
    })
}

/// A single `LeaseOwned` condition. The body carries it as a one-element
/// `conditions` array, but the reporter never sends that array verbatim: it is
/// upserted into the LIVE conditions (`patch_raw` → `conditions_merge`), so the
/// controller's `Ready`/`Reconciling`/`Stalled`/`LastRunSucceeded` survive (#871).
pub fn lease_condition_body(
    status: &str,
    reason: &str,
    message: &str,
    now: &chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    serde_json::json!({
        "type": kopiur_api::maintenance::LEASE_OWNED_CONDITION,
        "status": status,
        "reason": reason,
        "message": message,
        "lastTransitionTime": now.to_rfc3339(),
        "observedGeneration": 0,
    })
}
