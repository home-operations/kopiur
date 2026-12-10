//! The backup-side controllers: `Snapshot` (the run), `SnapshotSchedule`
//! (the trigger), and `SnapshotPolicy` (the recipe + GFS retention + verify).

use futures::{Future, StreamExt};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace};
use kube::Api;
use kube::api::ListParams;
use kube::core::PartialObjectMeta;
use kube::runtime::Controller;
use kube::runtime::reflector::Store;

use kopiur_api::{ClusterRepository, Repository, Snapshot, SnapshotPolicy, SnapshotSchedule};

use super::scoped_api;
use super::wiring::{Wiring, publish_store, referent_meta};
use crate::{snapshot, snapshot_policy, snapshot_schedule, watch};

/// Register the `Snapshot` controller; returns its reflector store (shared with
/// the metrics observers) and its run future.
pub(super) fn snapshot_controller(
    w: &Wiring,
) -> (Store<Snapshot>, impl Future<Output = ()> + use<>) {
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
    // Snapshot owns its mover Job + ConfigMap (reaped via owner-ref GC, §4.10), and
    // watches its `SnapshotPolicy` recipe so a policy edit (or a policy whose
    // repository just became Ready) re-runs the snapshot promptly instead of waiting
    // out its requeue.
    let snapshot_api: Api<Snapshot> = scoped_api(client, scope);
    let snapshot_ctx = ctx.clone();
    let snapshot_ctrl = Controller::new(snapshot_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let snapshot_store = snapshot_ctrl.store();
    publish_store(&ctx.snapshot_store, snapshot_store.clone());
    let mut snapshot_ctrl = snapshot_ctrl
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .owns_with(
            scoped_api::<ConfigMap>(client, scope),
            (),
            owned_cfg.clone(),
        )
        .watches(scoped_api::<SnapshotPolicy>(client, scope), cfg.clone(), {
            let store = snapshot_store.clone();
            move |p: SnapshotPolicy| watch::policy_to_snapshots(&store, &p)
        });
    // A Snapshot refused for an elevated mover waits on the namespace's
    // privileged-movers opt-in annotation — deliver that grant the moment it
    // lands instead of leaving the CR to its slow backstop requeue. Namespace
    // is cluster-scoped, so only in cluster scope; in a namespaced install the
    // opt-in check fails open anyway (io::namespace_allows_privileged_movers).
    if cluster_wide {
        snapshot_ctrl = snapshot_ctrl.watches_stream(
            referent_meta::<Namespace>(Api::all(client.clone()), cfg, &ctx.metrics),
            {
                let store = snapshot_store.clone();
                move |n: PartialObjectMeta<Namespace>| watch::namespace_to_snapshots(&store, &n)
            },
        );
    }
    // Repository -> Snapshot fan-in: one watch per repository kind (a single
    // apiserver watch stream) serving two disjoint consumer sets:
    // - Mass-deletion ack drain: when a Repository's `allow-mass-deletion`
    //   annotation (or `deletionProtection`) changes, re-reconcile the DELETING
    //   Snapshots that resolve to it so a held deletion proceeds at once, instead
    //   of waiting out its long `Held` requeue.
    // - Readiness-gate resume (#345): a Snapshot parked `Pending` behind the
    //   `repository_ready` gate resumes the moment the repository flips back to
    //   `Ready`, instead of on the gate's 15s requeue.
    // ClusterRepository is cluster-scoped, so its watch is registered only in
    // cluster scope (like the other kind-conditional watches).
    let mut snapshot_ctrl =
        snapshot_ctrl.watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = snapshot_store.clone();
            move |r: Repository| {
                let mut refs = watch::repository_to_deleting_snapshots(&store, &r);
                refs.extend(watch::repository_to_pending_snapshots(&store, &r));
                refs
            }
        });
    if cluster_wide {
        snapshot_ctrl = snapshot_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = snapshot_store.clone();
                move |r: ClusterRepository| {
                    let mut refs = watch::cluster_repository_to_deleting_snapshots(&store, &r);
                    refs.extend(watch::cluster_repository_to_pending_snapshots(&store, &r));
                    refs
                }
            },
        );
    }
    let snapshot_ctrl = snapshot_ctrl
        .run(snapshot::reconcile, snapshot::error_policy, snapshot_ctx)
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "snapshot reconcile error");
            }
        });
    (snapshot_store, snapshot_ctrl)
}

/// Register the `SnapshotSchedule` controller (and its one-shot empty-cluster
/// sync probe); returns its run future.
pub(super) fn schedule_controller(w: &Wiring) -> impl Future<Output = ()> + use<> {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // SnapshotSchedule owns the Snapshot CRs it creates, and watches SnapshotPolicy
    // (by `policyRef` or `policySelector`) so a new/relabeled/edited policy is picked
    // up promptly rather than only on the schedule's periodic re-list.
    let sched_api: Api<SnapshotSchedule> = scoped_api(client, scope);
    let sched_ctx = ctx.clone();
    let sched_ctrl = Controller::new(sched_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let sched_store = sched_ctrl.store();
    publish_store(&ctx.schedule_store, sched_store.clone());
    // Empty-cluster schedule sync (IMPORTANT-3b): `mark_schedule_synced` flips
    // ONLY from a SnapshotSchedule reconcile, which never runs on a cluster with
    // zero SnapshotSchedules — leaving the FIRE-path schedule exclusion
    // (`fire_eligible`, IMPORTANT-3a) armed indefinitely after a restart (the
    // incident shape: only the schedule deleted, operator restarts). A one-shot
    // bounded authoritative LIST breaks that: an EMPTY list proves the store
    // trivially synced (nothing to be behind on) and flips the flag; a non-empty
    // list is left to the reconcile; a LIST error leaves it unsynced (fail-safe).
    // A bounded LIST, never `wait_until_ready` (single-waker hazard — see the M4b
    // flip-from-reconcile fix rationale).
    {
        let sched_api: Api<SnapshotSchedule> = scoped_api(client, scope);
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let count = sched_api
                .list(&ListParams::default().limit(1))
                .await
                .map(|l| l.items.len());
            if snapshot::empty_schedule_list_proves_synced(count.as_ref().ok().copied()) {
                ctx.mark_schedule_synced();
            } else if let Err(e) = &count {
                tracing::warn!(
                    error = %e,
                    "could not list SnapshotSchedules at startup; waiting for a reconcile to mark \
                     the schedule cache synced"
                );
            }
        });
    }
    let mut sched_ctrl = sched_ctrl
        .owns(scoped_api::<Snapshot>(client, scope), cfg.clone())
        .watches(scoped_api::<SnapshotPolicy>(client, scope), cfg.clone(), {
            let store = sched_store.clone();
            move |p: SnapshotPolicy| watch::policy_to_schedules(&store, &p)
        })
        // A schedule with no `spec.schedule.timezone` inherits its cron timezone
        // from its target policies' repository `scheduleDefaults.timezone`. Watch
        // Repository/ClusterRepository so an edit to that default re-triggers the
        // affected schedules promptly (recomputing any stale pinned slot) instead of
        // waiting out the requeue — the schedule reconciler never reads its
        // generation, so nothing else would notice the change.
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = sched_store.clone();
            move |r: Repository| watch::repository_to_schedules(&store, &r)
        });
    if cluster_wide {
        sched_ctrl = sched_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = sched_store.clone();
                move |r: ClusterRepository| watch::cluster_repository_to_schedules(&store, &r)
            },
        );
    }

    sched_ctrl
        .run(
            snapshot_schedule::reconcile,
            snapshot_schedule::error_policy,
            sched_ctx,
        )
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "schedule reconcile error");
            }
        })
}

/// Register the `SnapshotPolicy` controller; returns its reflector store (shared
/// with the metrics observers) and its run future.
pub(super) fn policy_controller(
    w: &Wiring,
) -> (Store<SnapshotPolicy>, impl Future<Output = ()> + use<>) {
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
    // SnapshotPolicy owns the verification mover Jobs + ConfigMaps it spawns
    // (ADR-0005 §4), so they're GC'd with the policy and a Job event re-triggers the
    // reconcile (the verify scheduler).
    let config_api: Api<SnapshotPolicy> = scoped_api(client, scope);
    let config_ctx = ctx.clone();
    let config_ctrl = Controller::new(config_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let config_store = config_ctrl.store();
    publish_store(&ctx.config_store, config_store.clone());
    let mut config_ctrl = config_ctrl
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        .owns_with(
            scoped_api::<ConfigMap>(client, scope),
            (),
            owned_cfg.clone(),
        )
        // A produced `Snapshot` carries its owning policy in the config label. Watch
        // Snapshots so GFS retention (ADR §4.4) reconciles PROMPTLY when one is created
        // or deleted — without this the policy only re-runs on its periodic requeue, so
        // a new snapshot's prune (and a pinned snapshot's exemption) lags by minutes.
        // Metadata-only (#382 M4): the mapper reads just the label + namespace, so
        // decoding full Snapshot objects here tripled the full-collection Snapshot
        // watch streams for nothing (the primary reflector keeps the only full one;
        // `.owns(Snapshot)` on the schedule controller is already metadata via kube).
        .watches_stream(
            referent_meta::<Snapshot>(scoped_api(client, scope), cfg, &ctx.metrics),
            |s| watch::snapshot_meta_to_policy(&s),
        )
        // Watch the backing repository: when it becomes Ready (e.g. a credential was
        // fixed) the policy re-reconciles at once instead of waiting out its requeue.
        .watches(scoped_api::<Repository>(client, scope), cfg.clone(), {
            let store = config_store.clone();
            move |r: Repository| watch::repository_to_policies(&store, &r)
        });
    if cluster_wide {
        config_ctrl = config_ctrl.watches(
            Api::<ClusterRepository>::all(client.clone()),
            cfg.clone(),
            {
                let store = config_store.clone();
                move |r: ClusterRepository| watch::cluster_repository_to_policies(&store, &r)
            },
        );
    }

    let config_ctrl = config_ctrl
        .run(
            snapshot_policy::reconcile,
            snapshot_policy::error_policy,
            config_ctx,
        )
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "snapshot_policy reconcile error");
            }
        });
    (config_store, config_ctrl)
}
