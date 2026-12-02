//! The steady-state pass of a `Ready` mover-bootstrapped repository, once for
//! both kinds: no Job to reflect and no re-run due.

use kube::runtime::controller::Action;

use kopiur_api::repository::resolve_index_blob_warn_threshold;

use super::BootstrapScope;
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// Re-evaluate maintenance coverage, mass-deletion and index-blob health before
/// parking — otherwise the repo's `MaintenanceConfigured` condition is only ever
/// written at the tail of a bootstrap, and a value written during a bootstrap
/// race freezes forever (#231). Cheap + idempotent; the status patch is skipped
/// when nothing changed.
///
/// Built on a FRESH read of the conditions, not the watch-cached object: a
/// Maintenance event can requeue us moments after the bootstrap finalize patched
/// `Bootstrapped` / `BackendReachable`, while the informer store still holds the
/// pre-patch copy — and the condition write below replaces the whole array, so a
/// stale copy would silently resurrect it and drop those conditions.
pub(crate) async fn steady_state_pass<R: RepoObject>(s: BootstrapScope<'_, R>) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        ..
    } = s;
    let fresh = api.get_opt(name).await?;
    let fresh_any = fresh.as_ref().map(R::any);
    let conditions = fresh.as_ref().map(R::conditions).unwrap_or_default();
    // Non-blocking MassDeletionHeld condition on the repo's steady-state
    // cadence (the ack-drain watch also lands here on an annotation edit).
    // Own guarded write, sourced from the FRESH conditions so it carries all
    // of them (no clobber) and is skipped when unchanged; ensure_maintenance
    // then builds on the folded array.
    let conditions = status::fold_mass_deletion(ctx, repo, &conditions).await;
    // Adopt a post-maintenance index-blob recount when it is fresher than
    // this repository's own bootstrap observation (#458). Without it the
    // `IndexBlobHealth` warning quotes a PRE-compaction count until the next
    // bootstrap Job happens to run — a day later on the catalog cadence — so
    // the repository reads "8000 index blobs, maintenance is not compacting
    // them" long after maintenance compacted it to a few hundred. Folded
    // into the SAME conditions array and the SAME guarded patch, because a
    // conditions write replaces the whole array. The Maintenance watch this
    // reconcile already has is what delivers the recount; nothing new is
    // needed to notice it.
    let fold = health::fold_index_blob_recount(
        conditions,
        fresh_any.and_then(|f| f.storage_stats()),
        io::observed_index_blobs(ctx, R::KIND, name, repo.referrer_ns())
            .as_ref()
            .map(|(count, observed_at)| (*count, observed_at.as_str())),
        resolve_index_blob_warn_threshold(repo.spec_health()),
        repo.meta().generation,
    );
    let mut status_patch = fold.status_patch();
    // #798: a repository that became Ready through a mover Job launched
    // before the credential stamp existed records none. Backfill it here,
    // once, with the password Secret's current revision — in the SAME
    // guarded patch, on the FRESH status. The Secret is read where the Job
    // loads it from (`job_ns`).
    if let Some(version) = io::credential_version_backfill(
        &ctx.client,
        io::CredentialRecord {
            phase: fresh_any.and_then(|f| f.phase()),
            observed_generation: fresh_any.and_then(|f| f.observed_generation()),
            generation: fresh.as_ref().and_then(|f| f.meta().generation),
            recorded_version: fresh_any.and_then(|f| f.resolved_credential_version()),
        },
        job_ns,
        &repo.any().encryption().password_secret_ref.name,
    )
    .await
    {
        status_patch["resolvedCredentialVersion"] = serde_json::Value::String(version);
    }
    let conditions = fold.conditions;
    let current = fresh.as_ref().and_then(R::status_json);
    io::patch_status_if_changed(api, name, current.as_ref(), status_patch).await?;
    if let Some(w) = fold.event {
        io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
    }
    status::ensure_repo_maintenance(ctx, repo, name, api, &conditions).await;
    Ok(Action::requeue(status::probe_aware_reconcile_interval(
        repo,
    )))
}
