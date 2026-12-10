//! The controller fan-out: [`spawn_all`] registers every reconciler's primary,
//! owned, and referent watches — scoped to the install scope — and the small
//! watch-plumbing helpers ([`scoped_api`], [`referent_meta`]).
//!
//! Each controller's registration lives in a submodule by family:
//! [`backup`] (Snapshot / SnapshotSchedule / SnapshotPolicy), [`repos`]
//! (Repository / ClusterRepository), [`runs`] (Restore / Maintenance / the two
//! replications / browse sessions), all built from one shared [`Wiring`].

use std::sync::Arc;

use kube::runtime::reflector;
use kube::runtime::watcher::Config as WatcherConfig;
use kube::{Api, Client};

use kopiur_api::ClusterRepository;

use crate::config;
use crate::context::Context;
use crate::metrics::ResourceStores;

mod backup;
mod repos;
mod runs;
mod wiring;

use wiring::Wiring;
#[cfg(doc)]
use wiring::referent_meta;

/// The watcher config EVERY informer in the process shares — the controller
/// fan-out here and the standalone Maintenance reflector in `startup/informer.rs`.
///
/// One function so a watch-tuning decision cannot apply to only some of the
/// watchers: the Maintenance informer used to build its own
/// `WatcherConfig::default()` and silently opted out of `streamingLists`.
pub(crate) fn watcher_config(streaming_lists: bool) -> WatcherConfig {
    let mut cfg = WatcherConfig::default();
    // Stream the initial list via the WatchList API to cut peak memory on the
    // cluster-wide resync. Version-gated at startup — kube's watcher cannot
    // self-degrade on a pre-1.32 apiserver.
    if streaming_lists {
        cfg = cfg.streaming_lists();
    }
    // Serve initial LISTs from the apiserver's watch cache instead of forcing a
    // quorum read straight through to etcd.
    //
    // kube-runtime defaults to `ListSemantic::MostRecent`, whose own doc comment
    // names "congested Controller cases" as the reason to prefer `Any`. Kopiur
    // registers ~50 independent watchers (kube-rs shares no informers between
    // Controllers), so on a cold start the default meant ~50 simultaneous etcd
    // quorum reads — load that lands precisely when the control plane is already
    // struggling, which is how #319's restart storms fed themselves.
    //
    // Safe here because reconcilers are level-triggered and idempotent: a
    // slightly stale initial list is corrected by the watch stream that
    // immediately follows it, and no reconcile draws a conclusion from absence
    // alone. This is also what client-go's informers do by default.
    cfg = cfg.list_semantic(kube::runtime::watcher::ListSemantic::Any);
    cfg
}

/// A namespaced-kind `Api` matching the install scope: cluster-wide for
/// `installScope: cluster`, single-namespace for `installScope: namespaced`
/// (where Role-only RBAC makes a cluster-wide LIST a 403 — the bug that used
/// to leave namespaced installs silently inert).
pub(crate) fn scoped_api<K>(client: &Client, scope: &config::WatchScope) -> Api<K>
where
    K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope>,
    K::DynamicType: Default,
{
    match scope {
        config::WatchScope::Cluster => Api::all(client.clone()),
        config::WatchScope::Namespaced(ns) => Api::namespaced(client.clone(), ns),
    }
}

/// Spawn all nine controllers and join them. Split out so it can be driven
/// independently of the metrics server. The shared Maintenance informer that the
/// repo reconcilers read is set up separately in [`run`].
pub(crate) async fn spawn_all(
    client: Client,
    ctx: Arc<Context>,
    streaming_lists: bool,
    scope: config::WatchScope,
    reconcile_concurrency: Option<std::num::NonZeroU16>,
) {
    let w = Wiring::new(client, ctx, streaming_lists, scope, reconcile_concurrency);

    let (snapshot_store, snapshot_ctrl) = backup::snapshot_controller(&w);
    let sched_ctrl = backup::schedule_controller(&w);
    let (repo_store, repo_ctrl) = repos::repository_controller(&w);
    let crepo = repos::cluster_repository_controller(&w);
    let config_ctrl = backup::policy_controller(&w);
    let (restore_store, restore_ctrl) = runs::restore_controller(&w);
    let (maint_store, maint_ctrl) = runs::maintenance_controller(&w);
    let repl_ctrl = runs::repository_replication_controller(&w);
    let crepo_ref_store = crepo.as_ref().map(|(s, _)| s.clone());
    let srepl_ctrl = runs::snapshot_replication_controller(&w, &repo_store, crepo_ref_store);
    let ctx = &w.ctx;

    // Register the store-backed observable gauges (kopiur_resource_phase, the
    // per-Snapshot stat series, the per-policy "latest" family) and the
    // object-bound series (`metrics::bound`). Their callbacks
    // read these reflector caches at scrape time, so each series exists only while
    // its CR does. The reader handles are `Clone`d out of the controllers' own
    // stores; the watch closures above already hold their own clones. In
    // namespaced scope there is no ClusterRepository controller, so its gauge
    // reads a writer-less (permanently empty) store — no series, never panics.
    let crepo_metrics_store = crepo
        .as_ref()
        .map(|(store, _)| store.clone())
        .unwrap_or_else(|| reflector::store::<ClusterRepository>().0);
    // The SnapshotPolicy and SnapshotSchedule stores were published into the
    // context by their constructors above. A missing one degrades to an empty
    // store (its bound series are then never exported) rather than panicking.
    //
    // Every bound kind must read the store of the CONTROLLER that reconciles
    // it, never another informer over the same kind. A reflector writes an
    // object into its store before that store's controller can reconcile it,
    // so a value a reconcile records always finds its object live. A second
    // informer (e.g. the shared `ctx.maintenance_store`) can lag at startup,
    // and a scrape in that window would prune a live object's value until its
    // next reconcile.
    let empty = ResourceStores::empty();
    ctx.metrics.register_resource_observers(ResourceStores {
        snapshots: snapshot_store.clone(),
        repositories: repo_store.clone(),
        cluster_repositories: crepo_metrics_store,
        restores: restore_store.clone(),
        policies: ctx.config_store.get().cloned().unwrap_or(empty.policies),
        schedules: ctx.schedule_store.get().cloned().unwrap_or(empty.schedules),
        maintenances: maint_store,
    });

    let crepo_ctrl = async move {
        if let Some((_, fut)) = crepo {
            fut.await;
        }
    };
    let browse_ctrl = runs::browse_session_controller(&w);

    tokio::join!(
        snapshot_ctrl,
        sched_ctrl,
        repo_ctrl,
        crepo_ctrl,
        config_ctrl,
        restore_ctrl,
        maint_ctrl,
        repl_ctrl,
        srepl_ctrl,
        browse_ctrl,
    );
}
