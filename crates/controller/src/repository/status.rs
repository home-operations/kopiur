//! Status writers and small helpers shared by both repository kinds (WI-26;
//! CTL-C-3): the seed-park and seeding-progress writers, the mass-deletion and
//! `Bootstrapped` condition folds, the managed-Maintenance projection, the
//! catalog gauges, and the bootstrap result read-back. Generic over
//! [`RepoObject`], so each exists once.

use std::time::Duration;

use k8s_openapi::api::core::v1::ConfigMap;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_mover::bootstrap::{BootstrapResult, RESULT_CONFIGMAP_KEY};

use super::shared::RepoObject;
use crate::catalog;
use crate::consts::REPOSITORY_BOOTSTRAPPED_CONDITION;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;
use crate::repo_seed;

/// Mirror a repository's catalog gauges. The lifecycle *phase* is no longer
/// written here: `kopiur_resource_phase` is a store-backed observable gauge (see
/// [`crate::metrics::Metrics::register_resource_observers`]), so a deleted
/// repository's series drops on its own. The freshest status is re-read on
/// success (the passed object is the pre-reconcile cache copy). The `namespace`
/// label is the repository's own, or empty for a cluster-scoped one.
pub(crate) async fn record_status_metrics<R: RepoObject>(repo: &R, ctx: &Context, ok: bool) {
    // `!ok` also covers a namespaced object with no namespace: its reconcile
    // fails with an `Invariant` before doing anything.
    if repo.meta().deletion_timestamp.is_some() || !ok {
        return;
    }
    let name = repo.name_any();
    if let Ok(Some(latest)) = repo.api(&ctx.client).get_opt(&name).await {
        let any = latest.any();
        let snapshots = any.storage_stats().and_then(|s| s.snapshot_count);
        let discovered = any.catalog().and_then(|c| c.discovered_backup_count);
        let foreign = any.catalog().and_then(|c| c.foreign_snapshot_count);
        if snapshots.is_some() || discovered.is_some() || foreign.is_some() {
            ctx.metrics
                .set_repo_catalog(&latest, snapshots, discovered, foreign);
        }
    }
}

/// Park this repository on a `spec.seed` source that is not usable yet (#380):
/// write `Seeded=False`/`WaitingForSeedSource` and re-check on the structural
/// cadence.
///
/// Built on a FRESH read of the conditions, not the watch-cached object: a
/// condition write replaces the whole array, and the cached copy can predate a
/// patch this same reconcile just made (the launch patch, the maintenance
/// fold). Guarded, so a repository sitting on a down source for a week writes
/// once and then stays byte-silent instead of hot-looping through its own
/// primary watch. The gate row is written FROM the registry
/// (`io::upsert_gate`), so the condition the CLI's doctor looks for and the one
/// stamped here cannot drift.
pub(crate) async fn park_on_seed_source<R: RepoObject>(
    repo: &R,
    api: &Api<R>,
    name: &str,
    gate: &kopiur_api::gates::StructuralGate,
    message: &str,
) -> Result<Action> {
    let fresh = api.get_opt(name).await?;
    let conditions = fresh.as_ref().map(R::conditions).unwrap_or_default();
    let generation = repo.meta().generation;
    let conditions = io::upsert_gate(&conditions, gate, message, generation);
    // kstatus: Reconciling, not Stalled — kopiur keeps re-checking and will seed
    // by itself the moment the source is usable, so a GitOps `wait` should hold
    // rather than fail.
    let conditions = io::set_ready(
        &conditions,
        generation,
        io::ReadyOutcome::Reconciling,
        gate.reason,
        message,
    );
    let current = fresh.as_ref().and_then(R::status_json);
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        // `Pending`, deliberately: the repository has been accepted and is
        // waiting on something outside itself. Not `Initializing` (nothing is
        // connecting), not `Degraded`/`Failed` (nothing has failed) — and the
        // phase must say SOMETHING, because the launch patch that would
        // otherwise set it is exactly what this park skips.
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    if wrote {
        // The reason, not a fixed sentence: this writer serves every park arm,
        // and only some of them are about the source being unusable.
        tracing::info!(
            repo = %name,
            repo_kind = R::KIND_STR,
            reason = gate.reason,
            "spec.seed cannot run yet; deferring the bootstrap"
        );
    }
    Ok(Action::requeue(Duration::from_secs(15)))
}

/// Write the `Seeded=False`/`Seeding` progress condition while a seeding
/// bootstrap Job is in flight (#380). Same fresh-read + guarded-write
/// discipline as [`park_on_seed_source`], for the same reasons.
pub(crate) async fn write_seeding_condition<R: RepoObject>(
    repo: &R,
    api: &Api<R>,
    name: &str,
) -> Result<()> {
    let Some(seed) = repo.any().spec_seed() else {
        return Ok(());
    };
    let message = repo_seed::seeding_message(
        &seed.from.describe(),
        kopiur_api::seed::seed_active_deadline_seconds(seed),
    );
    let fresh = api.get_opt(name).await?;
    let conditions = fresh.as_ref().map(R::conditions).unwrap_or_default();
    // Leave a RECORDED FAILURE standing rather than overwriting it with
    // `Seeding` on every relaunch. Each retry cycle would otherwise rewrite the
    // condition twice (`<class>` -> `Seeding` -> `<class>`), turning every
    // ~2-minute cycle into a fresh status transition — and the failure Event and
    // the `failed` metric are both gated on exactly that, so a dead seed source
    // would mint ~30 of each an hour instead of one per real change. It also
    // reports better: "the last attempt failed with X, and kopiur is retrying"
    // beats a bare "seeding".
    if repo_seed::seed_failure_recorded(&conditions) {
        return Ok(());
    }
    let conditions = io::upsert_gate(
        &conditions,
        &kopiur_api::gates::SEEDING_GATE,
        &message,
        repo.meta().generation,
    );
    let current = fresh.as_ref().and_then(R::status_json);
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await?;
    Ok(())
}

/// Fold the non-blocking `MassDeletionHeld` condition into `conditions` from the
/// live Snapshot store (ADR-0005 §6; delegates to the shared
/// [`crate::snapshot::repo_mass_deletion_conditions`]). Returns `conditions`
/// unchanged when the store is unset/unsynced.
pub(crate) async fn fold_mass_deletion<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    conditions: &[Condition],
) -> Vec<Condition> {
    crate::snapshot::repo_mass_deletion_conditions(
        ctx,
        &repo.repository_ref(),
        repo.mass_deletion_ack_raw(),
        repo.spec_deletion_protection(),
        repo.spec_on_namespace_delete(),
        conditions,
        repo.meta().generation,
    )
    .await
}

/// Project this repository's `spec.maintenance` into its managed `Maintenance`
/// CR and refresh the `MaintenanceConfigured` condition (ADR §3.7; §11: a
/// ReadOnly repository serves restores only and runs no maintenance).
///
/// `conditions` is the set to build on — the FRESHLY patched one on every path
/// that just wrote conditions (a status patch replaces the whole array, so
/// building on the cached object there would drop the `Bootstrapped`/`Ready`/
/// `Connected` entries written moments earlier), or a fresh read elsewhere.
///
/// Called on every reconcile that gets far enough to know the repo's state,
/// including the steady-state pass of an already-`Ready` mover-bootstrapped
/// repo. That last one is #231: the condition used to be written only at the
/// tail of a bootstrap, so a value written during a bootstrap race (the informer
/// store had not yet seen the just-applied Maintenance, or the apply
/// transiently failed) froze — reading `MaintenanceDisabled` for days while the
/// managed `Maintenance` sat right there, owned and running.
pub(crate) async fn ensure_repo_maintenance<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    api: &Api<R>,
    conditions: &[Condition],
) {
    let runner = io::MaintenanceRunner::of(repo.any());
    match runner {
        io::MaintenanceRunner::Operator | io::MaintenanceRunner::NotOperator => {
            if !repo.any().mode().allows_writes() {
                return;
            }
        }
        // Says who runs it, whatever the mode.
        io::MaintenanceRunner::Server => {}
    }
    let placement = repo.maintenance_placement(ctx);
    io::ensure_maintenance(
        ctx,
        api,
        repo,
        &io::event_ref(repo),
        R::KIND,
        R::KIND_STR,
        repo.metric_ns(),
        repo.referrer_ns(),
        placement.as_deref(),
        name,
        runner,
        repo.spec_maintenance(),
        repo.any().identity_cluster(),
        conditions,
        repo.meta().generation,
    )
    .await;
}

/// Upsert the `Bootstrapped` condition onto the repository's existing conditions.
pub(crate) fn bootstrap_condition<R: RepoObject>(
    repo: &R,
    status: bool,
    reason: &str,
    message: &str,
) -> Vec<Condition> {
    io::upsert_condition(
        repo.any().conditions(),
        REPOSITORY_BOOTSTRAPPED_CONDITION,
        status,
        reason,
        message,
        repo.meta().generation,
    )
}

/// The steady-state requeue, shortened to the health-probe cadence when the
/// probe is enabled (so a sub-5m probe interval actually fires on time,
/// independent of `catalog.periodicRefresh`).
pub(crate) fn probe_aware_reconcile_interval<R: RepoObject>(repo: &R) -> Duration {
    use kopiur_api::repository::RepositoryHealthProbeSpec as Probe;
    let base = catalog::reconcile_interval(repo.spec_catalog());
    if Probe::enabled(repo.spec_health()) {
        base.min(Probe::effective_interval(repo.spec_health()))
    } else {
        base
    }
}

/// Delete a finished bootstrap Job + its result ConfigMap, tolerating a 404 (the
/// kube TTL controller may have reaped it first). Used to consume a probe Job
/// exactly once.
pub(crate) async fn delete_bootstrap_job(
    ctx: &Context,
    job_ns: &str,
    job_name: &str,
) -> Result<()> {
    io::delete_mover_run(&ctx.client, job_ns, job_name).await
}

/// Read the [`BootstrapResult`] the mover wrote into the work-spec ConfigMap.
/// `Ok(None)` if the ConfigMap or the result key is not (yet) present.
pub(crate) async fn read_bootstrap_result(
    ctx: &Context,
    namespace: &str,
    cm_name: &str,
) -> Result<Option<BootstrapResult>> {
    let cm_api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let Some(cm) = cm_api.get_opt(cm_name).await? else {
        return Ok(None);
    };
    parse_bootstrap_result(&cm, cm_name)
}

/// The pure half of [`read_bootstrap_result`]: the result a ConfigMap carries
/// under [`RESULT_CONFIGMAP_KEY`], `Ok(None)` when the key is absent, and an
/// `Invariant` error naming the ConfigMap when the JSON does not parse.
pub(crate) fn parse_bootstrap_result(
    cm: &ConfigMap,
    cm_name: &str,
) -> Result<Option<BootstrapResult>> {
    let Some(raw) = cm.data.as_ref().and_then(|d| d.get(RESULT_CONFIGMAP_KEY)) else {
        return Ok(None);
    };
    let result: BootstrapResult = serde_json::from_str(raw)
        .map_err(|e| Error::Invariant(format!("parsing bootstrap result for {cm_name}: {e}")))?;
    Ok(Some(result))
}
