//! The on-request persistent cache reset
//! ([`kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION`]): retire and delete
//! every persistent kopia cache PVC of a policy, then record the request as
//! honored. Independent of the rest of the reconcile.

use chrono::Utc;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::SnapshotPolicy;

use crate::context::Context;
use crate::error::Result;
use crate::io;

/// How soon a policy with a pending cache reset is reconciled again: the reset
/// continues when the grace period of its claims is over, or when a mover Job
/// that mounts one of them finishes, and no watch reports either.
pub(super) const CACHE_RESET_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a cache reset stands after one reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CacheReset {
    /// No request, or the request is done.
    Settled,
    /// The claims are retired, and at least one is still kept.
    Pending,
}

/// Run [`honor_cache_reset`] for a live policy. A policy that is being deleted
/// has its claims deleted by its finalizer.
pub(super) async fn cache_reset_step(config: &SnapshotPolicy, ctx: &Context) -> Result<CacheReset> {
    let (Some(namespace), None) = (config.namespace(), &config.metadata.deletion_timestamp) else {
        return Ok(CacheReset::Settled);
    };
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &namespace);
    honor_cache_reset(ctx, &api, config, &namespace, &config.name_any()).await
}

/// The cache-reset request on `config` that has not been acted on yet: the value
/// of [`kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION`], unless
/// `status.cache.resetRequestHonored` already holds it. Pure.
pub(super) fn pending_cache_reset(config: &SnapshotPolicy) -> Option<&str> {
    let requested = config
        .annotations()
        .get(kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION)?;
    let honored = config
        .status
        .as_ref()
        .and_then(|s| s.cache.as_ref())
        .and_then(|c| c.reset_request_honored.as_deref());
    (honored != Some(requested.as_str())).then_some(requested.as_str())
}

/// Act on a pending cache-reset request ([`pending_cache_reset`]): delete every
/// persistent cache PVC of this policy, beside it and in the operator
/// namespace, then record the request as honored. The claims are retired
/// first and deleted after a grace period, once no unfinished mover Job mounts
/// them ([`crate::cache_sweep::retire_and_delete`]), so the request stays
/// [`CacheReset::Pending`] for at least that long. A run that starts in
/// between uses a per-run volume ([`io::CachePvcClaim::Terminating`]).
///
/// The request exists for central claims, which the policy's author cannot
/// delete. It covers the in-namespace ones too, so it means one thing whatever
/// the repository's `execution.mode` is.
async fn honor_cache_reset(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<CacheReset> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let Some(requested) = pending_cache_reset(config) else {
        return Ok(CacheReset::Settled);
    };
    let uid = config.uid().unwrap_or_default();
    let mut claims = Vec::new();
    if let Ok(central) = io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    ) {
        let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), &central);
        let ours = ListParams::default().labels(&format!("{}={uid}", io::CENTRAL_POLICY_UID_LABEL));
        for pvc in pvcs.list(&ours).await?.items {
            claims.push((pvcs.clone(), pvc));
        }
    }
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let caches = ListParams::default().labels(&format!(
        "{}={}",
        io::CACHE_PVC_COMPONENT_LABEL,
        io::CACHE_PVC_COMPONENT
    ));
    for pvc in pvcs.list(&caches).await?.items {
        if crate::cache_sweep::is_in_namespace_cache_of(&pvc, &uid) {
            claims.push((pvcs.clone(), pvc));
        }
    }
    // A claim is not deleted from under a mover: it is retired, kept for a
    // grace period, and deleted once no unfinished Job mounts it.
    let retirement =
        crate::cache_sweep::retire_and_delete(&ctx.client, &claims, Utc::now().timestamp()).await?;
    if retirement.waiting > 0 {
        io::publish_normal_event(
            ctx,
            config,
            "CacheResetPending",
            "Delete",
            "A cache reset was requested. No new run mounts the persistent kopia cache PVCs of \
             this SnapshotPolicy any more. Kopiur deletes each one a minute after that, or \
             when the mover Job that still mounts it finishes.",
        )
        .await;
        return Ok(CacheReset::Pending);
    }
    io::patch_status(
        api,
        name,
        serde_json::json!({ "cache": { "resetRequestHonored": requested } }),
    )
    .await?;
    io::publish_normal_event(
        ctx,
        config,
        "CacheReset",
        "Delete",
        "Deleted this SnapshotPolicy's persistent kopia cache PVCs, as the \
         cache-reset-requested-at annotation asked. The next run creates them again and starts \
         with an empty cache. No backup data is lost.",
    )
    .await;
    tracing::info!(policy = %name, %namespace, "reset the persistent mover cache on request");
    Ok(CacheReset::Settled)
}
