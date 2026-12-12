//! Executing the retention selections (`super::retention`) against the
//! apiserver: the single→multi spec-pin backfill, the `Unchanged` / failed-manual
//! history bounds, and the GFS prune with its `status.retention` summary. Every
//! delete goes through the stamp-then-delete idiom so the Snapshot finalizer
//! classifies it as an operator prune.

use std::collections::BTreeSet;

use chrono::Utc;
use kube::Api;

use kopiur_api::Snapshot;
use kopiur_api::common::Retention;
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::snapshot_policy::RetentionSummary;

use super::reconcile::PolicyPass;
use super::retention::{
    backups_to_delete, executable_prunes, manual_failed_snapshots_to_prune,
    partition_retention_prune, repository_pin_backfill_patches, unchanged_snapshots_to_prune,
};
use crate::error::Result;
use crate::io;

/// What a prune pass acts over: the child population, where to write, and the
/// READY repository subset that bounds repo-touching deletes (#368 M10).
pub(super) struct PruneScope<'a> {
    pub(super) backup_api: &'a Api<Snapshot>,
    pub(super) backups: &'a [Snapshot],
    pub(super) ready_keys: &'a BTreeSet<String>,
    pub(super) all_ready: bool,
    /// The policy's name, for logs.
    pub(super) policy: &'a str,
    /// The #871 fold guard for the failed-manual bound: whether a row's
    /// outcome is already recorded in the policy's `status.runOutcome`.
    pub(super) folded_through: &'a (dyn Fn(&Snapshot) -> bool + Sync),
    /// #871: the in-flight `spec.trigger.manual` token's children
    /// ([`super::trigger_gate::trigger_prune_hold`]), never pruned this pass.
    pub(super) trigger_hold: &'a BTreeSet<String>,
}

impl PruneScope<'_> {
    /// [`executable_prunes`] over this scope, minus the trigger hold.
    fn executable(&self, selected: Vec<String>) -> Vec<String> {
        let mut out = executable_prunes(selected, self.backups, self.ready_keys, self.all_ready);
        out.retain(|name| !self.trigger_hold.contains(name));
        out
    }
}

/// Server-side-apply ONLY `spec.repository` onto a child `Snapshot`, under a
/// dedicated field manager. A dedicated manager (not the shared apply manager)
/// is load-bearing: SSA treats an apply as the manager's FULL intent, so
/// applying this one field under the minting manager would shed its ownership
/// of every other spec field. Force is safe — no other manager claims
/// `spec.repository` on a produced child (mint stamps it only on new
/// multi-repo children, under the same value).
async fn backfill_spec_repository_pin(
    api: &Api<Snapshot>,
    cr_name: &str,
    body: serde_json::Value,
) -> Result<()> {
    use kube::api::{Patch, PatchParams};
    let mut patch = body;
    patch["apiVersion"] = serde_json::json!(kopiur_api::consts::API_VERSION);
    patch["kind"] = serde_json::json!("Snapshot");
    patch["metadata"] = serde_json::json!({ "name": cr_name });
    api.patch(
        cr_name,
        &PatchParams::apply("kopiur-repo-pin-backfill").force(),
        &Patch::Apply(&patch),
    )
    .await?;
    Ok(())
}

/// Execute [`repository_pin_backfill_patches`] (multi-repo policies only — the
/// caller gates on the shape).
pub(super) async fn backfill_repository_pins(scope: &PruneScope<'_>) -> Result<()> {
    for (cr_name, body) in repository_pin_backfill_patches(scope.backups) {
        backfill_spec_repository_pin(scope.backup_api, &cr_name, body).await?;
        tracing::info!(config = %scope.policy, backup = %cr_name, "backfilled spec.repository pin from status.resolved (single→multi edit)");
    }
    Ok(())
}

/// Bound the history rows GFS never sees: `Unchanged` runs, then failed MANUAL
/// runs, each by the flat `failedJobsHistoryLimit` default.
pub(super) async fn prune_history_rows(scope: &PruneScope<'_>, is_multi: bool) -> Result<()> {
    let unchanged_prunes = scope.executable(unchanged_snapshots_to_prune(
        scope.backups,
        kopiur_api::consts::effective_failed_jobs_history_limit(None),
        is_multi,
    ));
    for cr_name in unchanged_prunes {
        // #382 C2: the selection may be store-derived — trust the cache to
        // SELECT, verify live before DESTROYING. Gone/terminating rows skip.
        if !io::confirm_row_live(scope.backup_api, &cr_name).await? {
            continue;
        }
        // Stamp `pruned-by` THEN delete, exactly like every other operator
        // prune, so the finalizer classifies it as ours and the mass-deletion
        // breaker stays out of the way.
        io::annotate_then_delete_snapshot(scope.backup_api, &cr_name, PrunedBy::FailedHistory)
            .await?;
        tracing::info!(config = %scope.policy, backup = %cr_name, "pruned Unchanged Snapshot (history limit)");
    }

    // Failed MANUAL runs: no schedule bounds them, so the policy does, by the
    // flat default (#695). Same execution idiom as the `Unchanged` bound above.
    let manual_failed_prunes = scope.executable(manual_failed_snapshots_to_prune(
        scope.backups,
        kopiur_api::consts::effective_failed_jobs_history_limit(None),
        scope.folded_through,
    ));
    for cr_name in manual_failed_prunes {
        if !io::confirm_row_live(scope.backup_api, &cr_name).await? {
            continue;
        }
        io::annotate_then_delete_snapshot(scope.backup_api, &cr_name, PrunedBy::FailedHistory)
            .await?;
        tracing::info!(config = %scope.policy, backup = %cr_name, "pruned failed manual Snapshot (failedJobsHistoryLimit default)");
    }
    Ok(())
}

/// The GFS prune under `retention`, then the guarded `status.retention` summary.
pub(super) async fn enforce_gfs_retention(
    pass: &PolicyPass<'_>,
    scope: &PruneScope<'_>,
    retention: &Retention,
    is_multi: bool,
) -> Result<()> {
    let selected = backups_to_delete(scope.backups, retention, is_multi);
    // Split the selected set: normal (live) prunes get stamp-then-delete;
    // an ALREADY-terminating selected CR that lacks a valid pruned-by
    // annotation (an old-operator prune straddling this upgrade) is
    // reclassified by stamping the annotation only, so its finalizer drains
    // as a prune rather than being held as an external mass deletion.
    let (to_delete, to_stamp_only) = partition_retention_prune(scope.backups, &selected);
    // Execute deletes only against the READY repo subset (#368 M10): a
    // delete fires the Snapshot finalizer, which contacts the row's
    // repository — against a down repo that parks the row in `Deleting`
    // for nothing. Deferred rows are re-selected next pass. `to_stamp_only`
    // is NOT filtered: a stamp is a pure annotation write (the row is
    // already terminating), and deferring it would hold the very
    // reclassification that keeps breaker-held drains moving.
    let to_delete = scope.executable(to_delete);
    for cr_name in &to_delete {
        // #382 C2: live-verify each store-selected row before destruction —
        // a row that vanished (or started terminating) since the reflector
        // snapshot must not be re-deleted.
        if !io::confirm_row_live(scope.backup_api, cr_name).await? {
            continue;
        }
        // Stamp `pruned-by: retention` THEN delete, so the finalizer bypasses
        // the mass-deletion breaker + cascade guard (this is an operator prune,
        // never an external deletion). 404-tolerant + idempotent internally.
        io::annotate_then_delete_snapshot(scope.backup_api, cr_name, PrunedBy::Retention).await?;
        tracing::info!(config = %scope.policy, backup = %cr_name, "pruned backup (GFS retention)");
    }
    for cr_name in &to_stamp_only {
        io::stamp_pruned_by(scope.backup_api, cr_name, PrunedBy::Retention).await?;
        tracing::info!(config = %scope.policy, backup = %cr_name, "marked a Snapshot already being deleted as a retention prune");
    }
    // `active` = live snapshots that survive GFS (all selected are being
    // removed one way or another, so subtract the full selected set — the
    // same count the pre-partition code reported).
    let active = scope.backups.len().saturating_sub(selected.len());
    let prior = pass
        .config
        .status
        .as_ref()
        .and_then(|s| s.retention.as_ref());
    let summary = retention_summary(prior, active, to_delete.len());
    pass.patch_guarded(serde_json::json!({ "retention": summary }))
        .await
}

/// **Pure.** The `status.retention` body for this pass.
///
/// Only stamp `lastPruneAt`/`lastPruneDeleted` when a prune actually
/// happened. Writing `now()` on every reconcile made the status differ each
/// pass → resourceVersion bump → watch event → self-triggered reconcile (the
/// same hot-loop class as the repo bug). Between prunes the PRIOR values are
/// carried forward (a JSON merge would preserve them anyway), so the desired
/// object compares equal to the stored one and the guarded write is skipped.
///
/// Built from the CRD's own `RetentionSummary` so the field names cannot
/// drift from the structural schema: this used to write the pre-rename
/// `activeBackupCount`, which the apiserver SILENTLY PRUNED (the schema
/// field is `activeSnapshotCount`) — caught by the retention e2e.
fn retention_summary(
    prior: Option<&RetentionSummary>,
    active: usize,
    deleted: usize,
) -> RetentionSummary {
    let pruned = deleted > 0;
    RetentionSummary {
        active_snapshot_count: Some(active as i64),
        last_prune_at: if pruned {
            Some(Utc::now().to_rfc3339())
        } else {
            prior.and_then(|r| r.last_prune_at.clone())
        },
        last_prune_deleted: if pruned {
            Some(deleted as i64)
        } else {
            prior.and_then(|r| r.last_prune_deleted)
        },
    }
}
