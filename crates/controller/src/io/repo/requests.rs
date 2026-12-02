//! Annotation requests stamped on a repository: the connectivity reverify
//! nudge and the on-demand catalog scan.

use super::*;

use chrono::{DateTime, Utc};
use kube::api::{Patch, PatchParams};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{ClusterRepository, Repository};

/// Stamp the reverify annotation (`now`, RFC3339) to request an immediate
/// connectivity re-probe. Best-effort: skips a non-`Ready` repo (the gate already
/// holds) and a request within the rate-limit window; a missing repo is a no-op.
pub async fn request_repository_reverify(
    client: &kube::Client,
    repo_ref: &RepositoryRef,
    default_ns: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let api: Api<Repository> = Api::namespaced(client.clone(), &namespace);
            stamp_reverify_if_due(&api, &name, now).await
        }
        RepoLookup::Cluster { name } => {
            stamp_reverify_if_due(&Api::<ClusterRepository>::all(client.clone()), &name, now).await
        }
    }
}

/// The kind-agnostic body of [`request_repository_reverify`]: GET, skip a
/// missing or not-`Ready` repository, and stamp only outside the rate limit.
async fn stamp_reverify_if_due<K>(api: &Api<K>, name: &str, now: DateTime<Utc>) -> Result<()>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
    for<'a> &'a K: Into<kopiur_api::repository::AnyRepository<'a>>,
{
    /// At most one forced re-probe per repository per this window.
    const MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
    let ready = Some(&kopiur_api::RepositoryPhase::Ready);
    let key = crate::consts::REVERIFY_REQUESTED_ANNOTATION;
    let Some(repo) = api.get_opt(name).await? else {
        return Ok(());
    };
    let existing = repo.meta().annotations.as_ref().and_then(|a| a.get(key));
    if (&repo).into().phase() == ready
        && crate::catalog::should_request_reverify(existing.map(String::as_str), now, MIN_INTERVAL)
    {
        let body = serde_json::json!({ "metadata": { "annotations": { key: now.to_rfc3339() } } });
        let pp = PatchParams::apply(crate::io::apply::FIELD_MANAGER);
        api.patch(name, &pp, &Patch::Merge(body)).await?;
    }
    Ok(())
}

/// Best-effort [`request_repository_reverify`] for the schedule-driven reconcilers'
/// Job-failed arms (#345): an error is logged under `subject` and swallowed — a
/// nudge failure must never mask the failure that triggered it.
pub async fn nudge_repository_reverify(
    ctx: &crate::context::Context,
    repo_ref: &RepositoryRef,
    namespace: &str,
    subject: &str,
) {
    if let Err(e) = request_repository_reverify(&ctx.client, repo_ref, namespace, Utc::now()).await
    {
        tracing::debug!(subject = %subject, error = %e, "repository reverify nudge failed (ignored)");
    }
}

/// Stamp the on-demand catalog-scan-request annotation
/// ([`crate::consts::CATALOG_SCAN_REQUESTED_ANNOTATION`]) with `token` (an opaque
/// RFC3339 timestamp) on the referenced `Repository`/`ClusterRepository`, so its
/// discovered snapshots re-materialize now instead of waiting for the next spec
/// change or periodic refresh (M6 auto-adoption). Mirrors the reverify-annotation
/// idiom ([`request_repository_reverify`]) but carries no rate limit of its own —
/// the policy reconciler already gates *when* it stamps (per-identity, once, or on
/// an actual adoption wave). 404-tolerant: a repository deleted out from under the
/// policy is a no-op, not an error.
pub async fn request_catalog_scan(
    client: &kube::Client,
    repo_ref: &RepositoryRef,
    default_ns: &str,
    token: &str,
) -> Result<()> {
    let key = crate::consts::CATALOG_SCAN_REQUESTED_ANNOTATION;
    let body = Patch::Merge(serde_json::json!({
        "metadata": { "annotations": { key: token } }
    }));
    let pp = PatchParams::apply(crate::io::apply::FIELD_MANAGER);
    let outcome = match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => {
            let api: Api<Repository> = Api::namespaced(client.clone(), &namespace);
            api.patch(&name, &pp, &body).await.map(|_| ())
        }
        RepoLookup::Cluster { name } => {
            let api: Api<ClusterRepository> = Api::all(client.clone());
            api.patch(&name, &pp, &body).await.map(|_| ())
        }
    };
    match outcome {
        Ok(()) => Ok(()),
        // The repository was deleted out from under the policy — a no-op.
        Err(kube::Error::Api(ae)) if ae.code == 404 => Ok(()),
        Err(e) => Err(Error::Kube(e)),
    }
}
