//! Terminal-run tails: reclaiming the projected credential copies (#240) and
//! backfilling the resolved pins a pre-feature Snapshot lacks (#255).

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, ResourceExt};

use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

use super::{capture_job, pinned_projection, plan, staged_teardown_ready};

/// Whether this Snapshot's projected credential copies have already been reclaimed.
pub(super) fn creds_reaped(backup: &Snapshot) -> bool {
    backup
        .status
        .as_ref()
        .and_then(|s| s.cleanup.as_ref())
        .and_then(|c| c.creds_reaped_at.as_ref())
        .is_some()
}

/// Reclaim the run's projected credential copies now that no mover Job can read
/// them, and stamp `status.cleanup.credsReapedAt`. Returns whether the reap is
/// settled — `false` asks the caller to come back (the Job is not terminal yet, or a
/// copy could not be removed).
///
/// A projected copy is only needed while a mover Job can load it via `envFrom` —
/// minutes. But it is owner-ref'd to this `Snapshot`, which owns the kopia snapshot
/// via a finalizer and so lives for the entire retention window. Without an explicit
/// reap, ownerRef GC leaves a live copy of the repository password and backend keys
/// sitting in the workload namespace for months (#240).
///
/// **The Job gate is load-bearing.** The mover PATCHes its terminal phase from *inside
/// the pod*, before that pod exits and before the Job controller marks the Job
/// terminal; with the default `backoffLimit` the Job can still schedule a replacement
/// pod that re-reads these very Secrets. Reaping under an Active Job would strand it in
/// `CreateContainerConfigError`. This is the same hazard, and the same gate, as the
/// staged-source teardown (#103).
///
/// **The stamp is load-bearing too.** A terminal Snapshot is re-reconciled every 10
/// minutes for its whole retention window, so an ungated probe would re-issue these
/// GETs per Snapshot, forever, only to rediscover there is nothing to do —
/// `pin_job_may_exist` (`pin_jobs.rs`) exists for exactly that reason. Stamped once, this
/// is a no-op thereafter (the `run_post_hooks_once` pattern).
pub(super) async fn reap_backup_creds_once(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    site: &io::MoverSite,
) -> Result<bool> {
    if creds_reaped(backup) {
        return Ok(true);
    }
    let owner_uid = backup.uid().unwrap_or_default();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), site.namespace(namespace));
    if !staged_teardown_ready(
        capture_job(&job_api, site, name, &owner_uid)
            .await?
            .as_ref(),
    ) {
        return Ok(false);
    }
    let secrets: Api<Secret> = Api::namespaced(ctx.client.clone(), namespace);
    let outcome = io::reap_projection(
        &secrets,
        &io::CredsPrefix::snapshot_backup(name),
        &owner_uid,
        namespace,
        "run finished",
    )
    .await;
    if !outcome.settled {
        return Ok(false);
    }
    if outcome.deleted > 0 {
        ctx.metrics
            .inc_creds_secrets_reaped("terminal", outcome.deleted as u64);
    }
    // Stamped even when nothing was projected (the common same-namespace case): the
    // stamp records that cleanup RAN, which is what makes every later reconcile free.
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "cleanup": { "credsReapedAt": chrono::Utc::now().to_rfc3339() }
        }),
    )
    .await?;
    Ok(true)
}

/// Backfill `status.resolved.credentialProjection` and/or `status.resolved.repository`
/// onto a `Snapshot` that ran before either pin existed.
///
/// The credential-projection pin is written at job-creation time (`resolved_run_status`),
/// so every run from that version on carries it; a `Snapshot` that already succeeded under
/// an older operator has none and would strand its finalizer the moment its `SnapshotPolicy`
/// is deleted (#255). The repository pin exists for a different consumer: the mass-deletion
/// breaker counts pending destructive deletions PER REPOSITORY straight from the `Snapshot`
/// store, keyed on this pin — a pre-#255 `Snapshot` without it would be invisible to that
/// per-repo count and fall into the conservative unpinned ("unknown") bucket forever. Every
/// `Snapshot` reconciles at least once on operator startup and lands here, so backfilling
/// from this branch converts the whole existing fleet before any recipe can disappear.
///
/// Idempotent and independently gated per pin (`needs_projection`/`needs_repository`): a
/// `Snapshot` needing only one is patched with only that key, and the guard for each is false
/// forever after its first backfill. Cost: at most one `SnapshotPolicy` GET per legacy
/// `Snapshot`, once. The one case that re-GETs per steady-state pass is a legacy `Snapshot`
/// whose recipe is ALREADY gone — a shrinking, already-stuck set — and even then the
/// repository pin is deliberately left unset (tolerated: the conservative unpinned bucket
/// covers it) rather than blocking on a recipe that will never come back.
pub(super) async fn backfill_projection_pin(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
) -> Result<()> {
    let has_snapshot = backup
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .is_some();
    // Credential projection only matters once there is a kopia snapshot for a
    // finalizer to delete; the repository pin has no such gate — it matters
    // the moment the Snapshot exists, so the breaker can attribute it.
    let needs_projection = pinned_projection(backup).is_none() && has_snapshot;
    let needs_repository = plan::needs_repository_backfill(backup);
    if !needs_projection && !needs_repository {
        return Ok(());
    }
    let Some(policy_ref) = backup.spec.policy_ref.as_ref() else {
        return Ok(());
    };
    let cfg_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
    let Some(config) = cfg_api.get_opt(&policy_ref.name).await? else {
        return Ok(());
    };
    // The row's effective repository (the spec pin for a multi-repo child).
    // A pre-feature row of a now-multi-repo policy has NO pin, so its
    // repository is unknowable — the repository half is SKIPPED (never
    // guessed; `backfill_patch_body` documents the contract). The projection
    // half still backfills.
    let repo_ref =
        match kopiur_api::snapshot::effective_repository_ref(backup, &config.spec, cfg_ns) {
            Ok(r) => Some(r),
            Err(kopiur_api::error::ValidationError::Snapshot(
                kopiur_api::error::SnapshotError::MultiRepoSnapshotUnpinned { .. },
            )) => None,
            Err(other) => return Err(Error::Validation(other.to_string())),
        };
    let Some(body) = plan::backfill_patch_body(
        &config,
        namespace,
        needs_projection,
        needs_repository,
        repo_ref.as_ref(),
    ) else {
        return Ok(());
    };
    io::patch_status(api, name, body).await?;
    tracing::info!(
        backup = %name,
        needs_projection,
        needs_repository,
        "backfilled resolved pin(s) onto a Snapshot that predates them"
    );
    Ok(())
}
