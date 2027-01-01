//! The run-side controllers that act on repositories: `Restore`,
//! `Maintenance`, `RepositoryReplication`, `SnapshotReplication`, and the
//! cluster-scope browse-session credential projector.

use futures::{Future, StreamExt};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, PersistentVolumeClaim, Secret};
use kube::Api;
use kube::core::PartialObjectMeta;
use kube::runtime::Controller;
use kube::runtime::reflector::Store;

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, Restore, SnapshotReplication,
};

use super::scoped_api;
use super::wiring::{Wiring, referent_meta};
use crate::{
    browse_session, maintenance, repository_replication, restore, snapshot_replication, watch,
};

/// Register the `Restore` controller; returns its reflector store (read by the
/// metrics observers) and its run future.
pub(super) fn restore_controller(w: &Wiring) -> (Store<Restore>, impl Future<Output = ()> + use<>) {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // Restore watches its repository so a restore blocked on a not-yet-Ready repo
    // proceeds the moment the repo connects, rather than on the restore's requeue.
    let restore_api: Api<Restore> = scoped_api(client, scope);
    let restore_ctx = ctx.clone();
    let restore_ctrl = Controller::new(restore_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let restore_store = restore_ctrl.store();
    let mut restore_ctrl = restore_ctrl
        // Own the mover Jobs (in-namespace ones are controller-owned by the
        // Restore). A Job going terminal is what lets the reconciler reclaim the
        // projected credential copy (#812) and move a failed run on promptly,
        // instead of on the next requeue. A central populate Job carries no
        // ownerRef and is still picked up by the requeue.
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = restore_store.clone();
            move |r: Repository| watch::repository_to_restores(&store, &r)
        })
        // Volume-populator handshake (ADR-0005 §9): a PVC claiming a populator Restore
        // re-enqueues it so the prime-PVC/rebind dance advances on the watch.
        .watches(
            scoped_api::<PersistentVolumeClaim>(client, scope),
            cfg.clone(),
            {
                let store = restore_store.clone();
                move |pvc: PersistentVolumeClaim| watch::pvc_to_restores(&store, &pvc)
            },
        );
    if cluster_wide {
        restore_ctrl = restore_ctrl
            .watches(
                Api::<ClusterRepository>::all(client.clone()),
                cfg.clone(),
                {
                    let store = restore_store.clone();
                    move |r: ClusterRepository| watch::cluster_repository_to_restores(&store, &r)
                },
            )
            // Same privileged-mover opt-in delivery as the Snapshot controller
            // (Namespace is cluster-scoped; see the note there).
            .watches_stream(
                referent_meta::<Namespace>(Api::all(client.clone()), cfg, &ctx.metrics),
                {
                    let store = restore_store.clone();
                    move |n: PartialObjectMeta<Namespace>| watch::namespace_to_restores(&store, &n)
                },
            );
    }
    let restore_ctrl = restore_ctrl
        .run(restore::reconcile, restore::error_policy, restore_ctx)
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "restore reconcile error");
            }
        });
    (restore_store, restore_ctrl)
}

/// Register the `Maintenance` controller; returns its reflector store (read by
/// the object-bound metrics) and its run future.
pub(super) fn maintenance_controller(
    w: &Wiring,
) -> (Store<Maintenance>, impl Future<Output = ()> + use<>) {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // Maintenance watches its repository (same Ready-gate prompting as the others).
    let maint_api: Api<Maintenance> = scoped_api(client, scope);
    let maint_ctx = ctx.clone();
    let maint_ctrl = Controller::new(maint_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let maint_store = maint_ctrl.store();
    let mut maint_ctrl = maint_ctrl
        // Own the per-slot maintenance Jobs (controller ownerRef already set):
        // a yield/run's terminal state must be OBSERVED (it records
        // `lastHandledAt`) — with only the 30s poll, a short Job TTL could reap
        // the finished Job between polls and the slot would re-fire unrecorded.
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = maint_store.clone();
            move |r: Repository| watch::repository_to_maintenances(&store, &r)
        });
    if cluster_wide {
        maint_ctrl = maint_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = maint_store.clone();
                move |r: ClusterRepository| watch::cluster_repository_to_maintenances(&store, &r)
            },
        );
    }

    let maint_ctrl = maint_ctrl
        .run(maintenance::reconcile, maintenance::error_policy, maint_ctx)
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "maintenance reconcile error");
            }
        });
    (maint_store, maint_ctrl)
}

/// Register the `RepositoryReplication` controller; returns its run future.
pub(super) fn repository_replication_controller(w: &Wiring) -> impl Future<Output = ()> + use<> {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // RepositoryReplication owns its per-slot mover Jobs + ConfigMaps (ADR-0005 §13(d)),
    // watches its *source* repository (Ready-gate prompting), and its *destination*
    // credential Secret (a dest password/auth fix re-triggers the mirror promptly).
    let repl_api: Api<RepositoryReplication> = scoped_api(client, scope);
    let repl_ctx = ctx.clone();
    let repl_ctrl = Controller::new(repl_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let repl_store = repl_ctrl.store();
    let mut repl_ctrl = repl_ctrl
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .owns_with(
            scoped_api::<ConfigMap>(client, scope),
            (),
            owned_cfg.clone(),
        )
        .watches_stream(
            referent_meta::<Secret>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let store = repl_store.clone();
                move |s: PartialObjectMeta<Secret>| watch::secret_to_replications(&store, &s)
            },
        )
        // The destination backend's `tls.caBundleRef` ConfigMap: creating (or
        // fixing) the CA bundle re-triggers a replication blocked on it, the
        // same shape as the destination credential Secret watch above.
        .watches_stream(
            referent_meta::<ConfigMap>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let store = repl_store.clone();
                move |cm: PartialObjectMeta<ConfigMap>| {
                    watch::configmap_to_replications(&store, &cm)
                }
            },
        )
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = repl_store.clone();
            move |r: Repository| watch::repository_to_replications(&store, &r)
        });
    if cluster_wide {
        repl_ctrl = repl_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = repl_store.clone();
                move |r: ClusterRepository| watch::cluster_repository_to_replications(&store, &r)
            },
        );
    }

    repl_ctrl
        .run(
            repository_replication::reconcile,
            repository_replication::error_policy,
            repl_ctx,
        )
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "repository_replication reconcile error");
            }
        })
}

/// Register the `SnapshotReplication` controller. Its Secret/ConfigMap
/// referent join reads the `Repository` store and, in cluster scope, the
/// `ClusterRepository` store. Returns its run future.
pub(super) fn snapshot_replication_controller(
    w: &Wiring,
    repo_store: &Store<Repository>,
    crepo_ref_store: Option<Store<ClusterRepository>>,
) -> impl Future<Output = ()> + use<> {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // SnapshotReplication (issue #368) owns its per-slot mover Jobs, watches BOTH
    // endpoint repositories (a source OR destination flipping Ready resumes a
    // waiting replication), and watches Secrets/ConfigMaps through a two-hop
    // join (secret → referencing repository → replications targeting it) —
    // both endpoints are repository CRs here, so unlike RepositoryReplication
    // there is no inline destination backend to match directly.

    let srepl_api: Api<SnapshotReplication> = scoped_api(client, scope);
    let srepl_ctx = ctx.clone();
    let srepl_ctrl = Controller::new(srepl_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let srepl_store = srepl_ctrl.store();
    let mut srepl_ctrl = srepl_ctrl
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = srepl_store.clone();
            move |r: Repository| watch::repository_to_snapshot_replications(&store, &r)
        })
        .watches_stream(
            referent_meta::<Secret>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let srepl = srepl_store.clone();
                let repos = repo_store.clone();
                let crepos = crepo_ref_store.clone();
                let operator_ns = ctx.operator_namespace.clone();
                move |s: PartialObjectMeta<Secret>| {
                    let mut out = watch::secret_to_snapshot_replications(&srepl, &repos, &s);
                    if let Some(cr) = &crepos {
                        out.extend(watch::secret_to_snapshot_replications_via_cluster(
                            &srepl,
                            cr,
                            &s,
                            operator_ns.as_deref(),
                        ));
                    }
                    out
                }
            },
        )
        .watches_stream(
            referent_meta::<ConfigMap>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let srepl = srepl_store.clone();
                let repos = repo_store.clone();
                let crepos = crepo_ref_store.clone();
                move |cm: PartialObjectMeta<ConfigMap>| {
                    let mut out = watch::configmap_to_snapshot_replications(&srepl, &repos, &cm);
                    if let Some(cr) = &crepos {
                        out.extend(watch::configmap_to_snapshot_replications_via_cluster(
                            &srepl, cr, &cm,
                        ));
                    }
                    out
                }
            },
        );
    if cluster_wide {
        srepl_ctrl = srepl_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = srepl_store.clone();
                move |r: ClusterRepository| {
                    watch::cluster_repository_to_snapshot_replications(&store, &r)
                }
            },
        );
    }

    srepl_ctrl
        .run(
            snapshot_replication::reconcile,
            snapshot_replication::error_policy,
            srepl_ctx,
        )
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "snapshot_replication reconcile error");
            }
        })
}

/// The browse-session credential projector's run future (a no-op outside
/// cluster scope). Built lazily inside the future, like the original inline
/// block.
pub(super) fn browse_session_controller(w: &Wiring) -> impl Future<Output = ()> + use<> {
    let browse_client = w.client.clone();
    let browse_ctx = w.ctx.clone();
    let cfg = w.cfg.clone();
    let ctrl_cfg = w.ctrl_cfg.clone();
    let cluster_wide = w.cluster_wide;
    // Browse sessions that load a ClusterRepository's credentials from another
    // namespace: copy them in, under the gates a backup's projection passes.
    // Only projected session Jobs are watched, and only where ClusterRepositories
    // are reconciled at all (a namespaced install has none).
    async move {
        if !cluster_wide {
            return;
        }
        let selector = format!(
            "{}={},{}={}",
            kopiur_api::consts::SESSION_LABEL,
            kopiur_api::consts::SESSION_BROWSE,
            kopiur_api::consts::SESSION_CREDS_LABEL,
            kopiur_api::consts::SESSION_CREDS_PROJECTED,
        );
        Controller::new(
            Api::<Job>::all(browse_client),
            cfg.clone().labels(&selector),
        )
        .with_config(ctrl_cfg.clone())
        .run(
            browse_session::reconcile,
            browse_session::error_policy,
            browse_ctx,
        )
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "browse session reconcile error");
            }
        })
        .await;
    }
}
