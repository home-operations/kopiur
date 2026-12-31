//! The optional kopia web-UI server: apply / migrate / tear down its children in
//! `spec.server.namespace`, and the deletion finalizer that cleans them up.

use crate::consts::{
    CLUSTER_REPOSITORY_LABEL, CLUSTER_REPOSITORY_UID_LABEL, SERVER_CLEANUP_FINALIZER,
};
use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::server::{
    ServerReconcileCtx, delete_mirrored_creds, generated_secret_name, reconcile_server,
    server_object_name, settle_server,
};
use kopiur_api::ClusterRepository;
use kopiur_api::repository::RepositoryRoute;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};
use std::collections::BTreeMap;

use super::{cluster_secret_namespace, password_location};
use crate::repository::shared::RepoObject;

/// Apply / migrate / tear down the optional kopia web-UI server for a
/// `ClusterRepository`. Children live in `spec.server.namespace` (cluster-scoped
/// owners can't own them), tracked by back-reference labels for `.watches()` and
/// finalizer cleanup.
pub(super) async fn reconcile_cluster_server(
    ctx: &Context,
    repo: &ClusterRepository,
    name: &str,
    api: &Api<ClusterRepository>,
) -> Result<()> {
    let route = repo.any().route()?;
    let storage = match &route {
        RepositoryRoute::Direct(storage) => storage,
        // `spec.server` is refused beside a kopia server, and the two cannot be swapped,
        // so there is nothing to host and nothing to tear down.
        RepositoryRoute::Server(_) => return Ok(()),
    };
    let cluster_server = repo.spec.server.as_ref();
    let desired_ns = cluster_server.map(|s| s.namespace.clone());
    let observed_ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone());

    let uid = repo.uid().unwrap_or_default();
    let extra_labels = BTreeMap::from([
        // Bounded (#887); mapped back to the CR through the store
        // (`watch::server_child_to_cluster_repository`), never read as a name.
        (
            CLUSTER_REPOSITORY_LABEL.to_string(),
            kopiur_api::naming::label_value(name),
        ),
        (CLUSTER_REPOSITORY_UID_LABEL.to_string(), uid),
    ]);

    // Which namespace each credential Secret is mirrored from is decided per-ref
    // by `server::plan_server_creds` (explicit ref namespace → operator namespace
    // → server namespace as last resort — the same rule the repository itself
    // uses via `cluster_secret_namespace`, so "absent" means ONE thing on a
    // ClusterRepository).
    let rc = ServerReconcileCtx {
        client: &ctx.client,
        instance: name,
        backend: &repo.spec.backend,
        encryption: storage.encryption(),
        server: cluster_server.map(|s| &s.server),
        read_only_mode: !repo.spec.mode.allows_writes(),
        target_namespace: desired_ns,
        observed_namespace: observed_ns,
        owner: None,
        extra_labels,
        repo_namespace: None,
        operator_namespace: ctx.operator_namespace.clone(),
        is_cluster: true,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        service_account: ctx.mover_service_account.as_deref(),
    };

    let reconciled = reconcile_server(&rc).await?;
    settle_server(ctx, api, repo, reconciled).await
}

/// On `ClusterRepository` deletion, tear down the server children in their
/// namespace (owner-ref GC can't, being cross-scope), then drop the finalizer.
pub(super) async fn handle_cluster_deletion(
    ctx: &Context,
    repo: &ClusterRepository,
    name: &str,
    api: &Api<ClusterRepository>,
) -> Result<Action> {
    if !repo
        .finalizers()
        .iter()
        .any(|f| f == SERVER_CLEANUP_FINALIZER)
    {
        return Ok(Action::await_change());
    }

    // The namespace to clean is the last-applied one (pinned to status), falling
    // back to the spec's target.
    let ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone())
        .or_else(|| repo.spec.server.as_ref().map(|s| s.namespace.clone()));

    if let Some(ns) = ns {
        io::delete_server_objects(
            &ctx.client,
            &ns,
            &server_object_name(name),
            Some(&generated_secret_name(name)),
        )
        .await?;
        delete_mirrored_creds(&ctx.client, &ns, name).await?;
        // A server named under the pre-#887 scheme (55-63-char name) may
        // have left objects the current names miss. The finalizer is HELD
        // until they are gone: once it is released nothing ever looks for
        // them again, and they are a running Deployment and copies of the
        // repository's credentials. The reason is recorded on the (still
        // present) object's status and returned, so it is retried and shows
        // as a Warning Event.
        let legacy = crate::server::reap_legacy_server_objects(
            &ctx.client,
            &ns,
            name,
            &repo.uid().unwrap_or_default(),
        )
        .await;
        crate::server::record_legacy_reap(ctx, api, repo, &legacy).await;
        if let Some(err) = legacy.unsettled {
            return Err(err);
        }
    }

    // An in-flight bootstrap Job outlives its `ClusterRepository` (#380). A
    // cluster-scoped owner cannot own a namespaced Job — Kubernetes forbids the
    // cross-scope ownerReference — so nothing GCs it, and a SEEDING bootstrap is
    // the case where that stops being cosmetic: it can run for 24h, holding a
    // pod and copying a whole repository into a backend nobody is managing any
    // more, long after the CR that asked for it is gone. Delete it here.
    //
    // Best-effort and separate from the Secret cleanup above: a Job that has
    // already finished (or was never created) is an ordinary miss, and cleanup
    // must not wedge a deletion.
    let password = password_location(repo);
    match cluster_secret_namespace(password, ctx.operator_namespace.as_deref()) {
        Ok(job_ns) => {
            // Both the current name and a pre-#547 uncapped one still in flight.
            let (current, legacy) = crate::naming::discovery_job_names(name);
            let names = std::iter::once(current).chain(legacy);
            for job_name in names {
                if let Err(e) = io::delete_mover_run(&ctx.client, &job_ns, &job_name).await {
                    tracing::warn!(
                        repo = %name, namespace = %job_ns, job = %job_name, error = %e,
                        "could not delete the bootstrap Job while finalizing the \
                         ClusterRepository; it may keep running until its own deadline"
                    );
                }
            }
        }
        // Not silently swallowed: if we cannot work out which namespace the Job
        // runs in, we cannot reap it, and a seeding Job can legitimately keep
        // running for 24h after its CR is gone. Never fatal — a deletion must
        // not wedge on cleanup — but it must be visible, because the leftover
        // pod is otherwise invisible from the (now-deleted) CR.
        Err(e) => tracing::warn!(
            repo = %name, error = %e, field = %password.field,
            "cannot find the bootstrap Job's namespace while deleting the ClusterRepository; \
             a running bootstrap or seeding Job may continue until its deadline. Fix: set the \
             namespace of the password reference (see `field`) or KOPIUR_NAMESPACE, then \
             delete the `<name>-discovery` Job by hand."
        ),
    }

    io::remove_finalizer(api, repo, SERVER_CLEANUP_FINALIZER).await?;
    Ok(Action::await_change())
}
