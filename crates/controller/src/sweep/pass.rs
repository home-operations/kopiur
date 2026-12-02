//! One sweep pass ([`run_sweep`]) and the leader-only periodic task
//! ([`spawn_sweep`]).

use std::collections::HashSet;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::ListParams;
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};

use kopiur_api::restore::Restore;
use kopiur_api::snapshot::Snapshot;

use super::batch_jobs::{
    batch_job_sweep_candidates, delete_batch_job_victims, list_all, list_all_snapshots,
};
use super::creds::{
    SecretMeta, delete_secret_victims, idle_restore_creds_candidates, idle_restore_uids,
    job_env_from_secret_names, legacy_creds_candidates, terminal_creds_candidates,
    terminal_snapshot_uids,
};
use super::groups::{delete_group_snapshot_victims, group_snapshot_candidates};
use super::work_spec::{delete_cm_victims, sweep_candidates};
use crate::config;
use crate::consts::{COMPONENT_LABEL, CREDS_COMPONENT, MANAGED_BY_LABEL, MANAGED_BY_VALUE};
use crate::controllers::scoped_api;
use crate::error::Result;
use crate::metrics::Metrics;
use crate::snapshot::finalizer_holding_snapshot_uids;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;
#[cfg(doc)]
use crate::consts::PROJECTED_AT_ANNOTATION;

/// What one sweep pass deleted, per victim kind — plus the live population it saw.
pub struct SweepOutcome {
    /// Orphaned mover work-spec ConfigMaps (#224).
    pub work_spec_cms: usize,
    /// Legacy per-run projected credential Secrets (#231).
    pub projected_secrets: usize,
    /// Stable per-CR copies whose owning `Snapshot` had finished (#240).
    pub terminal_creds_secrets: usize,
    /// Stable per-CR copies whose owning `Restore` was idle (#812). The Restore
    /// reconciler reaps these itself; a non-zero count means it missed one.
    pub restore_creds_secrets: usize,
    /// Leaked TERMINAL batch delete Jobs whose members all drained (M5a). Logged,
    /// never metered — the dispatcher owns the batch-Job outcome counter.
    pub batch_jobs: usize,
    /// Leaked shared `VolumeGroupSnapshot`s whose members are all gone (#346).
    pub group_snapshots: usize,
    /// Shared `VolumeGroupSnapshot`s alive at classification time, BEFORE this
    /// pass's deletes. Backs the live gauge: a delete counter alone cannot tell
    /// a healthy fleet from one quietly accumulating captures, which is exactly
    /// how the projected-Secret leak ran unseen for weeks.
    pub group_snapshots_live: usize,
    /// Projected credential Secrets alive at classification time, BEFORE this
    /// pass's deletes. Backs the `kopiur_projected_secrets` gauge — the population
    /// signal that was missing, and the reason this leak ran for weeks unseen: a
    /// counter of projections rises identically whether or not anything leaks.
    pub projected_secrets_live: usize,
}

/// One sweep pass: list the kopiur-managed ConfigMaps, projected credential
/// Secrets, and Jobs within the install scope, select the orphans with the two
/// pure kernels, and delete them (per-item errors are logged and skipped —
/// degrade, don't crash). Returns the counts deleted.
///
/// Three guards close the classify→delete TOCTOU window for every victim kind:
/// - ConfigMaps and Secrets are listed BEFORE Jobs: a run spawned between the
///   lists shows up only in the Job list (keeping its objects), never the
///   reverse.
/// - Each delete carries a `resourceVersion` PRECONDITION pinned to the exact
///   object version the sweep classified. A run re-spawned during the delete loop
///   server-side-applies the SAME-NAMED object (same UID, same old
///   creationTimestamp — min-age can't help), and because the projection always
///   re-stamps [`PROJECTED_AT_ANNOTATION`] that write is never a no-op, so it
///   bumps the resourceVersion, the delete fails 409, and the live run is spared.
///   (Without that stamp the re-apply would be byte-identical, the apiserver would
///   skip the write, the resourceVersion would not move, and this precondition
///   would silently pass — deleting a Secret a live Job is about to load.)
/// - Snapshots are listed and only TERMINAL ones admit their copies, so a copy
///   belonging to a run still in flight is never a candidate however long that run
///   sits in hooks or CSI staging without a Job.
pub async fn run_sweep(
    client: &kube::Client,
    scope: &config::WatchScope,
    min_age_secs: i64,
) -> Result<SweepOutcome> {
    let managed = format!("{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}");
    let cm_api: Api<ConfigMap> = scoped_api(client, scope);
    let cms = cm_api
        .list(&ListParams::default().labels(&managed))
        .await?
        .items;
    // Metadata-only: the sweep never needs a credential's plaintext (see `SecretMeta`).
    let secret_api: Api<SecretMeta> = scoped_api(client, scope);
    let secrets = secret_api
        .list(
            &ListParams::default()
                .labels(&format!("{managed},{COMPONENT_LABEL}={CREDS_COMPONENT}")),
        )
        .await?
        .items;
    let snapshot_api: Api<Snapshot> = scoped_api(client, scope);
    let snapshots = list_all_snapshots(&snapshot_api).await?;
    // Listed BEFORE Jobs, like Snapshots: a restore that launches between the
    // lists shows up in the Job list (keeping its copy), never the reverse.
    let restore_api: Api<Restore> = scoped_api(client, scope);
    let restores = list_all(&restore_api).await?;
    let job_api: Api<Job> = scoped_api(client, scope);
    let jobs = job_api
        .list(&ListParams::default().labels(&managed))
        .await?
        .items;
    let live_set: HashSet<(String, String)> = jobs
        .iter()
        .map(|j| (j.namespace().unwrap_or_default(), j.name_any()))
        .collect();
    let live_creds_refs: HashSet<(String, String)> = jobs
        .iter()
        .flat_map(|j| {
            let ns = j.namespace().unwrap_or_default();
            job_env_from_secret_names(j)
                .into_iter()
                .map(move |name| (ns.clone(), name))
        })
        .collect();
    // Restore Jobs carry no TTL, so "any Job loads it" would shield a finished
    // restore's copy forever: for Restore-owned copies only a Job that can still
    // start a pod counts as a user.
    let active_creds_refs: HashSet<(String, String)> = jobs
        .iter()
        .filter(|j| crate::snapshot::job_terminal_state(j).is_none())
        .flat_map(|j| {
            let ns = j.namespace().unwrap_or_default();
            job_env_from_secret_names(j)
                .into_iter()
                .map(move |name| (ns.clone(), name))
        })
        .collect();
    let terminal = terminal_snapshot_uids(&snapshots);
    let idle_restores = idle_restore_uids(&restores);
    let finalizer_holding = finalizer_holding_snapshot_uids(&snapshots);
    let now = chrono::Utc::now().timestamp();

    // Shared VolumeGroupSnapshots. They deliberately carry NO ownerReferences
    // (see `io::group_staging`), so ownerRef GC can never reclaim one — if the
    // controller dies between the last member finishing and the reap, the
    // capture is immortal. This is that backstop.
    let group_api: Api<DynamicObject> = match scope {
        config::WatchScope::Cluster => Api::all_with(
            client.clone(),
            &crate::io::group_staging::volume_group_snapshot_ar(),
        ),
        config::WatchScope::Namespaced(ns) => Api::namespaced_with(
            client.clone(),
            ns,
            &crate::io::group_staging::volume_group_snapshot_ar(),
        ),
    };
    // A cluster without the group-snapshot API group (404) is the common case,
    // not an error: most clusters do not serve this Beta group.
    let groups = match group_api
        .list(&ListParams::default().labels(&managed))
        .await
    {
        Ok(list) => list.items,
        Err(kube::Error::Api(e)) if e.code == 404 => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let live_groups: HashSet<(String, String)> = snapshots
        .iter()
        .filter_map(|s| {
            let g = s.spec.source.as_ref()?.group.as_ref()?;
            Some((g.namespace.clone(), g.volume_group_snapshot_name.clone()))
        })
        .collect();

    Ok(SweepOutcome {
        projected_secrets_live: secrets.len(),
        group_snapshots_live: groups.len(),
        group_snapshots: delete_group_snapshot_victims(
            client,
            group_snapshot_candidates(&groups, &live_groups, min_age_secs, now),
        )
        .await,
        work_spec_cms: delete_cm_victims(
            client,
            sweep_candidates(&cms, &live_set, min_age_secs, now),
        )
        .await,
        projected_secrets: delete_secret_victims(
            client,
            legacy_creds_candidates(&secrets, &live_creds_refs, min_age_secs, now),
            "legacy per-run",
        )
        .await,
        terminal_creds_secrets: delete_secret_victims(
            client,
            terminal_creds_candidates(&secrets, &terminal, &live_creds_refs, min_age_secs, now),
            "finished-Snapshot",
        )
        .await,
        restore_creds_secrets: delete_secret_victims(
            client,
            idle_restore_creds_candidates(
                &secrets,
                &idle_restores,
                &active_creds_refs,
                min_age_secs,
                now,
            ),
            "idle-Restore",
        )
        .await,
        batch_jobs: delete_batch_job_victims(
            client,
            batch_job_sweep_candidates(&jobs, &finalizer_holding, min_age_secs, now),
        )
        .await,
    })
}

/// Spawn the periodic sweep as a background task. Call ONLY after leader
/// election is won (a single writer — mirroring the reconcilers). The first
/// pass runs shortly after startup so upgraded clusters heal promptly; later
/// passes run every `interval_secs`. `interval_secs == 0` disables the sweep
/// entirely (the config layer documents the knob). `central_namespace` is the
/// namespace central movers run in, when this install has one: each pass then
/// also runs [`crate::cache_sweep::run_cache_sweep`] there.
pub fn spawn_sweep(
    client: kube::Client,
    scope: config::WatchScope,
    metrics: Metrics,
    interval_secs: u64,
    min_age_secs: i64,
    central_namespace: Option<String>,
) {
    if interval_secs == 0 {
        tracing::info!("orphaned-object sweep disabled (interval 0)");
        return;
    }
    tokio::spawn(async move {
        // Short initial delay: let the watches/caches warm up and avoid piling
        // the sweep's LISTs onto the startup burst.
        let mut delay = std::time::Duration::from_secs(60);
        loop {
            tokio::time::sleep(delay).await;
            delay = std::time::Duration::from_secs(interval_secs);
            match run_sweep(&client, &scope, min_age_secs).await {
                Ok(outcome) => record_sweep_outcome(&metrics, &outcome),
                Err(e) => {
                    tracing::warn!(error = %e, "orphaned-object sweep failed; will retry next interval");
                }
            }
            // Central persistent cache claims carry no owner reference, so
            // nothing but their owner's finalizer and this pass deletes one.
            if let Some(central) = &central_namespace {
                sweep_central_caches(&client, central, min_age_secs).await;
            }
        }
    });
}

/// Meter and log one successful pass: the per-kind delete counters, the
/// leak-backstop log lines, and the two live-population gauges.
fn record_sweep_outcome(metrics: &Metrics, outcome: &SweepOutcome) {
    record_orphan_deletes(metrics, outcome);
    record_creds_reaps(metrics, outcome);
    log_leak_backstops(outcome);
    set_live_gauges(metrics, outcome);
}

/// The swept work-spec ConfigMaps and legacy per-run credential copies.
fn record_orphan_deletes(metrics: &Metrics, outcome: &SweepOutcome) {
    if outcome.work_spec_cms > 0 {
        metrics.inc_work_spec_cms_swept(outcome.work_spec_cms as u64);
        tracing::info!(
            deleted = outcome.work_spec_cms,
            "swept orphaned work-spec ConfigMaps"
        );
    }
    if outcome.projected_secrets > 0 {
        metrics.inc_projected_secrets_swept(outcome.projected_secrets as u64);
        tracing::info!(
            deleted = outcome.projected_secrets,
            "swept legacy per-run projected credential Secrets"
        );
    }
}

/// The reaped stable credential copies of finished Snapshots and idle Restores.
fn record_creds_reaps(metrics: &Metrics, outcome: &SweepOutcome) {
    if outcome.terminal_creds_secrets > 0 {
        metrics.inc_creds_secrets_reaped("sweep", outcome.terminal_creds_secrets as u64);
        tracing::info!(
            deleted = outcome.terminal_creds_secrets,
            "deleted projected credential Secrets of finished Snapshots"
        );
    }
    if outcome.restore_creds_secrets > 0 {
        metrics.inc_creds_secrets_reaped("sweep", outcome.restore_creds_secrets as u64);
        tracing::info!(
            deleted = outcome.restore_creds_secrets,
            "deleted projected credential Secrets of idle Restores"
        );
    }
}

/// The log-only leak backstops (batch delete Jobs, shared group snapshots).
fn log_leak_backstops(outcome: &SweepOutcome) {
    // Leak backstop only — NOT metered (the dispatcher owns the
    // batch-Job outcome counter; a second increment here would
    // double-count). Log so a persistent leak is still visible.
    if outcome.batch_jobs > 0 {
        tracing::info!(
            deleted = outcome.batch_jobs,
            "deleted leftover finished batch delete Jobs"
        );
    }
    // A leaked group is invisible otherwise: it has no
    // ownerReferences, so nothing but this sweep and the
    // per-member reap can ever remove one.
    if outcome.group_snapshots > 0 {
        tracing::info!(
            deleted = outcome.group_snapshots,
            "swept leaked shared VolumeGroupSnapshots (no live Snapshot referenced them)"
        );
    }
}

/// The live-population gauges, net of this pass's deletes.
fn set_live_gauges(metrics: &Metrics, outcome: &SweepOutcome) {
    metrics.set_group_snapshots_live(
        outcome
            .group_snapshots_live
            .saturating_sub(outcome.group_snapshots) as i64,
    );
    // The population gauge, not just the deltas: a rising gauge is
    // the regression alarm this leak had no way to trip.
    metrics.set_projected_secrets_live(outcome.projected_secrets_live.saturating_sub(
        outcome.projected_secrets + outcome.terminal_creds_secrets + outcome.restore_creds_secrets,
    ) as i64);
}

/// The central-mover persistent cache PVC sweep for one pass
/// ([`crate::cache_sweep::run_cache_sweep`]); failures warn and retry next
/// interval.
async fn sweep_central_caches(client: &kube::Client, central: &str, min_age_secs: i64) {
    match crate::cache_sweep::run_cache_sweep(client, central, min_age_secs).await {
        Ok(outcome) => {
            if outcome.central + outcome.predecessors + outcome.retired > 0 {
                tracing::info!(
                    central = outcome.central,
                    predecessors = outcome.predecessors,
                    retired = outcome.retired,
                    "swept unused persistent cache PVCs of central movers"
                );
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "central cache PVC sweep failed; will retry next interval");
        }
    }
}
