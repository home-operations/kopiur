//! The repository controllers: namespaced `Repository` and, in cluster scope
//! only, `ClusterRepository`.

use futures::{Future, StreamExt};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Secret, Service, ServiceAccount};
use kube::core::PartialObjectMeta;
use kube::runtime::Controller;
use kube::runtime::reflector::{ObjectRef, Store};
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryKind;
use kopiur_api::{ClusterRepository, Maintenance, Repository};

use super::scoped_api;
use super::wiring::{Wiring, map_to_cluster_repository, publish_store, referent_meta};
use crate::{cluster_repository, repository, watch};

/// Register the `Repository` controller; returns its reflector store (read by
/// the `SnapshotReplication` referent join and the metrics observers) and its
/// run future.
pub(super) fn repository_controller(
    w: &Wiring,
) -> (Store<Repository>, impl Future<Output = ()> + use<>) {
    let Wiring {
        client,
        ctx,
        scope,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    // Repository/ClusterRepository additionally watch Maintenance: a Maintenance
    // create/delete maps to the repo it references and triggers an immediate
    // re-reconcile, so the MaintenanceConfigured condition/warning clears within
    // seconds instead of waiting for the 300s requeue. The mappers are exhaustive
    // over RepositoryKind (a Repository ref never triggers a ClusterRepository
    // reconcile and vice versa).
    // Repository/ClusterRepository additionally watch their credential `Secret`(s)
    // and TLS-CA `ConfigMap`: a content edit to a referenced Secret/ConfigMap does
    // NOT bump the repo's `generation`, so without these watches a fixed password
    // never re-triggers a connect (and the terminal-failure gate, keyed on the
    // Secret's `resourceVersion`, would only reopen on the 30-min heartbeat).
    let repo_api: Api<Repository> = scoped_api(client, scope);
    let repo_ctx = ctx.clone();
    let repo_ctrl = Controller::new(repo_api, cfg.clone()).with_config(ctrl_cfg.clone());
    let repo_store = repo_ctrl.store();
    publish_store(&ctx.repo_store, repo_store.clone());
    let repo_ctrl = repo_ctrl
        // Own the bootstrap Job (carries a controller ownerRef already): its
        // terminal state arrives as an EVENT instead of hoping a 15s poll lands
        // inside the Job's ttlSecondsAfterFinished window — a short TTL used to
        // reap the finished Job between polls, so the result was never read and
        // the repo churned Initializing + fresh bootstrap Jobs forever.
        .owns_with(scoped_api::<Job>(client, scope), (), owned_cfg.clone())
        // Own the optional kopia web-UI server children (`spec.server`): the
        // Repository owner-refs them in its own namespace, so an edit/delete of the
        // Deployment/Service/ConfigMap self-heals via owner-ref mapping. Scoped to
        // the managed-by label (the server builder stamps it) so we don't watch
        // every Deployment/Service in the cluster.
        .owns_with(
            scoped_api::<Deployment>(client, scope),
            (),
            owned_cfg.clone(),
        )
        .owns_with(scoped_api::<Service>(client, scope), (), owned_cfg.clone())
        .owns_with(
            scoped_api::<ConfigMap>(client, scope),
            (),
            owned_cfg.clone(),
        )
        .watches_stream(
            referent_meta::<Secret>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let store = repo_store.clone();
                move |s: PartialObjectMeta<Secret>| watch::secret_to_repositories(&store, &s)
            },
        )
        .watches_stream(
            referent_meta::<ConfigMap>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let store = repo_store.clone();
                move |cm: PartialObjectMeta<ConfigMap>| {
                    watch::configmap_to_repositories(&store, &cm)
                }
            },
        )
        // Workload identity: creating the `auth.workloadIdentity` ServiceAccount
        // un-sticks a repository blocked on the SA preflight immediately.
        .watches_stream(
            referent_meta::<ServiceAccount>(scoped_api(client, scope), cfg, &ctx.metrics),
            {
                let store = repo_store.clone();
                move |sa: PartialObjectMeta<ServiceAccount>| {
                    watch::serviceaccount_to_repositories(&store, &sa)
                }
            },
        )
        .watches(
            scoped_api::<Maintenance>(client, scope),
            cfg.clone(),
            |m: Maintenance| {
                let r = &m.spec.repository;
                match r.kind {
                    RepositoryKind::Repository => {
                        let ns = r.namespace.clone().or_else(|| m.namespace());
                        ns.map(|ns| ObjectRef::<Repository>::new(&r.name).within(&ns))
                    }
                    RepositoryKind::ClusterRepository => None,
                }
            },
        )
        .run(repository::reconcile, repository::error_policy, repo_ctx)
        .for_each(|res| async move {
            if let Err(e) = res {
                tracing::debug!(error = %e, "repository reconcile error");
            }
        });
    (repo_store, repo_ctrl)
}

/// Register the `ClusterRepository` controller — in cluster scope only (`None`
/// otherwise); returns its reflector store and run future.
pub(super) fn cluster_repository_controller(
    w: &Wiring,
) -> Option<(Store<ClusterRepository>, impl Future<Output = ()> + use<>)> {
    let Wiring {
        client,
        ctx,
        cfg,
        owned_cfg,
        ctrl_cfg,
        ..
    } = w;
    let cluster_wide = w.cluster_wide;
    // ClusterRepository is a cluster-scoped kind: its controller (and every
    // referent watch that feeds it) exists ONLY in cluster scope. A namespaced
    // install's Role RBAC cannot even read the kind — the docs have always
    // said it is not reconciled there; now the watch registration matches.

    if cluster_wide {
        let crepo_api: Api<ClusterRepository> = Api::all(client.clone());
        let crepo_ctx = ctx.clone();
        let crepo_ctrl = Controller::new(crepo_api, cfg.clone()).with_config(ctrl_cfg.clone());
        let crepo_store = crepo_ctrl.store();
        // Cluster scope only: a namespaced install has no ClusterRepository
        // controller, so `ctx.crepo_store` stays UNSET there and every
        // ClusterRepository point read falls through to the live API
        // (preserving the namespaced-install 403 behavior — never "missing").
        publish_store(&ctx.crepo_store, crepo_store.clone());
        let crepo_ctrl = crepo_ctrl
            // Own the bootstrap Job — same prompt-terminal-observation rationale as
            // the Repository controller above.
            .owns_with(Api::<Job>::all(client.clone()), (), owned_cfg.clone())
            // The kopia web-UI server children (`spec.server`) are namespaced and cannot
            // carry an ownerReference to a cluster-scoped owner, so `.owns()` would never
            // fire. Map child events back to the parent via the back-reference label
            // instead (scoped to the managed-by label, same as everything else).
            .watches(Api::<Deployment>::all(client.clone()), owned_cfg.clone(), {
                let store = crepo_store.clone();
                move |d: Deployment| map_to_cluster_repository(&store, d)
            })
            .watches(Api::<Service>::all(client.clone()), owned_cfg.clone(), {
                let store = crepo_store.clone();
                move |s: Service| map_to_cluster_repository(&store, s)
            })
            .watches_stream(
                referent_meta::<Secret>(Api::all(client.clone()), cfg, &ctx.metrics),
                {
                    let store = crepo_store.clone();
                    let operator_ns = ctx.operator_namespace.clone();
                    move |s: PartialObjectMeta<Secret>| {
                        watch::secret_to_cluster_repositories(&store, &s, operator_ns.as_deref())
                    }
                },
            )
            .watches_stream(
                referent_meta::<ConfigMap>(Api::all(client.clone()), cfg, &ctx.metrics),
                {
                    let store = crepo_store.clone();
                    move |cm: PartialObjectMeta<ConfigMap>| {
                        watch::configmap_to_cluster_repositories(&store, &cm)
                    }
                },
            )
            // Workload identity: same SA-preflight un-stick as the Repository
            // controller (name-only match; movers run in many namespaces).
            .watches_stream(
                referent_meta::<ServiceAccount>(Api::all(client.clone()), cfg, &ctx.metrics),
                {
                    let store = crepo_store.clone();
                    move |sa: PartialObjectMeta<ServiceAccount>| {
                        watch::serviceaccount_to_cluster_repositories(&store, &sa)
                    }
                },
            )
            .watches(
                Api::<Maintenance>::all(client.clone()),
                cfg.clone(),
                |m: Maintenance| {
                    let r = &m.spec.repository;
                    match r.kind {
                        RepositoryKind::ClusterRepository => {
                            Some(ObjectRef::<ClusterRepository>::new(&r.name))
                        }
                        RepositoryKind::Repository => None,
                    }
                },
            )
            .run(
                cluster_repository::reconcile,
                cluster_repository::error_policy,
                crepo_ctx,
            )
            .for_each(|res| async move {
                if let Err(e) = res {
                    tracing::debug!(error = %e, "cluster_repository reconcile error");
                }
            });
        Some((crepo_store, crepo_ctrl))
    } else {
        None
    }
}
