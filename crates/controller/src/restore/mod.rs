//! The `Restore` reconciler (ADR §4.6, §4.7).
//!
//! Resolves the source (`snapshotRef` / `fromPolicy` / `identity`), pins
//! `status.resolved`, creates a restore mover `Job`, and handles the passive
//! populator mode (a PVC's `spec.dataSourceRef` points at the `Restore`).
//!
//! The source-mode dispatch is an **exhaustive `match`** over the externally
//! tagged `RestoreSource` enum (no `_ =>`), and [`default_on_missing`] /
//! [`populator_state`] are pure decisions, all unit-tested. The populator path
//! ([`drive_populator_restore`]) implements the full CSI volume-populator
//! handshake: restore into a controller-created **prime** PVC, then rebind its PV
//! to the claiming PVC (mirrors `kubernetes-csi/lib-volume-populator`).
//!
//! Layout: [`reconcile`] is the dispatch; the direct path is [`direct_target`]
//! → [`direct_restore`] (with [`target_pvc`] for its PVC); the populator path
//! is [`fanout`] → [`claim`] → [`claim_populate`] → [`prime`]. Both launch
//! through [`mover`]. Source resolution is [`resolve`] / [`claim_source`] /
//! [`recorded`], the repository and its readiness gate are [`repository`] /
//! [`readiness_gate`], and retries are [`retry`]. [`plan`] holds the pure
//! decisions.

use std::sync::Arc;

use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::{PhaseLabel, RepositoryRef};
use kopiur_api::expand::{populate_job_name, restore_source_path};
use kopiur_api::identity::{RecordedIdentity, RecordedLookup};
use kopiur_api::restore::ResolvedRestore;
use kopiur_api::snapshot::Snapshot;
use kopiur_api::{
    OnMissingSnapshot, ResolutionOutcome, Restore, RestoreClaimPhase, RestorePhase, RestoreSource,
    RestoreTarget, validate,
};
use kopiur_mover::workspec::{
    MoverOptions, MoverWorkSpec, RepositoryConnect, ResolvedIdentity as MoverIdentity, RestoreOp,
    RestoreSelection, RestoreSelector, SnapshotAnchor, TargetRef,
};

use crate::config;
use crate::consts::{
    ALLOW_PRIVILEGED_MOVER_ACTION, API_VERSION, CREDENTIALS_AVAILABLE_CONDITION,
    CREDENTIALS_PROJECTED_REASON, INHERIT_FALLBACK_REASON, MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION,
    MISSING_RECORDED_IDENTITY_REASON, MOVER_JOB_FAILED_REASON, MOVER_PERMITTED_CONDITION,
    MOVER_POD_WEDGED_REASON, NO_SNAPSHOT_CONTINUE_REASON, ORPHANED_PRIME_REAPED_REASON,
    POPULATE_HIJACKED_REASON, PRIVILEGED_MOVER_NOT_PERMITTED_REASON, RECORDED_APPLIED_REASON,
    RECORDED_PINNED_NO_UID_REASON, RECREATE_CLAIM_TO_RESTORE_ACTION,
    RESTORE_SECURITY_CONTEXT_COMPATIBLE_CONDITION, RESTORE_SNAPSHOT_NOT_FOUND_REASON,
    RESTORE_SOURCE_RESOLVED_REASON, SECURITY_CONTEXT_COMPATIBLE_REASON,
    SECURITY_CONTEXT_INHERITED_CONDITION, SET_EXPLICIT_MOVER_CONTEXT_ACTION,
    SOURCE_PATH_AMBIGUOUS_REASON,
};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs, VolumeMountSpec};

mod anchor;
mod artifacts;
mod claim;
mod claim_context;
mod claim_populate;
mod claim_source;
mod claimants;
mod creds_reap;
mod derived_path;
mod direct_restore;
mod direct_target;
mod fanout;
mod job_rejected;
mod mover;
mod plan;
mod prime;
mod readiness_gate;
mod reconcile;
mod recorded;
mod repository;
mod resolve;
mod retry;
mod security_context;
mod site;
mod target_pvc;

pub use plan::*;

use artifacts::*;
use claim::*;
use claim_context::*;
use claim_populate::*;
use claim_source::*;
use claimants::*;
use creds_reap::*;
use derived_path::*;
use direct_restore::*;
use direct_target::*;
use fanout::*;
use job_rejected::*;
use mover::*;
use prime::*;
use readiness_gate::*;
use reconcile::*;
use recorded::*;
use repository::*;
use resolve::*;
use retry::*;
use security_context::*;
use site::*;
use target_pvc::*;

/// The reconciler's production sources (paths relative to `src/`), for the
/// source-text guards elsewhere in the crate that scan it
/// (`io::tests::work_gate_parks`, `io::tests::stale_work_condition_clear`,
/// `snapshot::tests::snapdel_cache_and_throttle`). A new file in this module
/// belongs here — `tests::production_sources` fails until it is listed.
///
/// Out of scope, deliberately: test modules, and the pure decision layer
/// `plan.rs` + `plan/**` (no `ctx`, no kube IO, no work-spec assembly — none of
/// the guards' properties can occur there, and it was never scanned).
///
/// The pre-launch gate chain comes FIRST and in launch order
/// (`mover/security.rs`, then `mover/creds.rs`): the ordering guard compares
/// FIRST occurrences, so the files are concatenated in this order.
#[cfg(test)]
pub(crate) const PRODUCTION_SOURCES: &[(&str, &str)] = &[
    (
        "restore/mover/security.rs",
        include_str!("mover/security.rs"),
    ),
    ("restore/mover/creds.rs", include_str!("mover/creds.rs")),
    ("restore/mover.rs", include_str!("mover.rs")),
    (
        "restore/mover/identity.rs",
        include_str!("mover/identity.rs"),
    ),
    ("restore/mover/spec.rs", include_str!("mover/spec.rs")),
    ("restore/mod.rs", include_str!("mod.rs")),
    ("restore/reconcile.rs", include_str!("reconcile.rs")),
    ("restore/creds_reap.rs", include_str!("creds_reap.rs")),
    ("restore/direct_target.rs", include_str!("direct_target.rs")),
    ("restore/derived_path.rs", include_str!("derived_path.rs")),
    (
        "restore/direct_restore.rs",
        include_str!("direct_restore.rs"),
    ),
    ("restore/target_pvc.rs", include_str!("target_pvc.rs")),
    ("restore/resolve.rs", include_str!("resolve.rs")),
    ("restore/recorded.rs", include_str!("recorded.rs")),
    ("restore/repository.rs", include_str!("repository.rs")),
    (
        "restore/readiness_gate.rs",
        include_str!("readiness_gate.rs"),
    ),
    (
        "restore/security_context.rs",
        include_str!("security_context.rs"),
    ),
    ("restore/site.rs", include_str!("site.rs")),
    ("restore/fanout.rs", include_str!("fanout.rs")),
    ("restore/claimants.rs", include_str!("claimants.rs")),
    ("restore/claim_context.rs", include_str!("claim_context.rs")),
    ("restore/artifacts.rs", include_str!("artifacts.rs")),
    ("restore/claim.rs", include_str!("claim.rs")),
    (
        "restore/claim_populate.rs",
        include_str!("claim_populate.rs"),
    ),
    ("restore/claim_source.rs", include_str!("claim_source.rs")),
    ("restore/retry.rs", include_str!("retry.rs")),
    ("restore/prime.rs", include_str!("prime.rs")),
    ("restore/anchor.rs", include_str!("anchor.rs")),
    ("restore/job_rejected.rs", include_str!("job_rejected.rs")),
];

#[cfg(test)]
mod tests;

/// The source-resolution decision the reconcile loop acts on: a concrete snapshot
/// id (controller-resolved/pinned), a deliberate "no snapshot, come up empty"
/// (deploy-or-restore), or a selector the MOVER resolves in-Job (object stores,
/// where the controller can't list the backend in-process).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The source resolved to (or was pinned to) this kopia snapshot id.
    Snapshot(String),
    /// `onMissingSnapshot: Continue` with no matching snapshot — provision an empty volume.
    Empty,
    /// `fromPolicy`/`identity`-without-id on a backend the controller can't list
    /// in-process: dispatch the restore Job with this selector and let the mover
    /// resolve "latest"/offset/asOf (and pin `status.resolved` itself).
    Deferred(RestoreSelector),
}

/// The already-pinned resolution decision for a DIRECT-target restore, or `None`
/// when the source still has to be resolved. Pure + exhaustive, so the
/// data-safety invariant (ADR §4.6: "pinned once, never re-resolved") lives in
/// one testable place. Cases:
/// - `resolution: NoSnapshot` pinned → [`Resolution::Empty`] (a later snapshot never retargets).
/// - `kopiaSnapshotID` pinned (with or without the newer `resolution: Snapshot`, so a
///   legacy pin written before that field existed still reads correctly) → [`Resolution::Snapshot`].
/// - Otherwise → `None` (resolve now).
///
/// It takes NO phase. A direct restore is TERMINAL at the reconcile guard once
/// `Completed`/`Failed` ([`phase_is_terminal_at_guard`]), so it can never reach
/// resolution in a settled phase, and there is nothing here to back-fill from.
/// The populator's
/// three-way `Completed` reading — including the pre-fix back-fill and the #233
/// already-bound carve-out — is per claim now, in
/// [`plan::claim_pinned_decision`], keyed on the claim's own pin and phase
/// rather than on the whole `Restore`'s (#443).
fn pinned_decision(resolved: Option<&ResolvedRestore>) -> Option<Resolution> {
    match resolved {
        Some(r) if r.resolution == Some(ResolutionOutcome::NoSnapshot) => Some(Resolution::Empty),
        Some(r) => r.kopia_snapshot_id.clone().map(Resolution::Snapshot),
        None => None,
    }
}

/// Reconcile a `Restore`.
#[tracing::instrument(skip(restore, ctx), fields(kind = "Restore", namespace = %restore.namespace().unwrap_or_default(), name = %restore.name_any()))]
pub async fn reconcile(restore: Arc<Restore>, ctx: Arc<Context>) -> Result<Action> {
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        restore.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&restore, &ctx)),
    )
    .await;
    let result = crate::io::surface_unreadable_repository(
        &ctx.client,
        restore.as_ref(),
        crate::io::HeldCondition::Ready,
        result,
    )
    .await;
    // Reclaim the projected credential copy once no mover Job of this Restore
    // can still load it (#812). One call site for every path: a finished direct
    // restore, a populator between claims, a parked one. Cleanup never fails a
    // reconcile that succeeded.
    if result.is_ok()
        && let Err(e) = reap_restore_creds_once(&ctx, &restore).await
    {
        tracing::warn!(error = %e, "could not reclaim the restore's projected credentials; will retry");
    }
    ctx.metrics
        .record_reconcile("Restore", start.elapsed().as_secs_f64());
    // The Restore lifecycle phase is a store-backed observable gauge
    // (`kopiur_resource_phase`, see
    // [`crate::metrics::Metrics::register_resource_observers`]); nothing to mirror
    // here.
    //
    // Duration is a different story, and was the one gauge in the whole crate
    // that could never survive a restart: it is an imperative gauge written once
    // at the Job-completion site, and a finished Restore never re-runs its mover,
    // so the series vanished for good on every process restart. Re-derive it from
    // the pinned status timing instead.
    reseed_restore_duration(&restore, &ctx);
    result
}

/// Derive the repository a `Snapshot` belongs to, for `Restore.spec.repository`
/// derivation (the CRD documents `repository` as derived-from-source for
/// `snapshotRef`). The pure rule lives in the api crate
/// ([`kopiur_api::snapshot::repository_ref_for`], with its tests) because the
/// `kubectl kopiur` browse data-plane shares it; re-exported here for
/// controller callers.
pub(crate) use kopiur_api::snapshot::repository_ref_for as repository_ref_from_snapshot;

/// `error_policy` for the `Restore` controller.
pub fn error_policy(obj: Arc<Restore>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("Restore", obj.as_ref(), err, &ctx)
}
