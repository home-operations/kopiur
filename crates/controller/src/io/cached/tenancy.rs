//! `ClusterRepository` tenancy enforcement for consumers (issue #677): the
//! pure `allowedNamespaces` decision and its launch-side enforcement point.

use kube::Api;

use kopiur_api::common::RepositoryRef;

use crate::context::Context;
use crate::error::{Error, Result};

use super::fetch_cluster_repository;

/// **Pure.** The controller-side `ClusterRepository` tenancy decision for a
/// consumer in `consumer_ns`: `None` = permitted, `Some(message)` = refused with
/// an actionable what/why/fix message.
///
/// Evaluated by the SAME fail-closed shared validator the admission webhook uses
/// ([`kopiur_api::validate::validate_consumer_against_cluster_repo`]), so the two
/// enforcement points cannot disagree. `labels` are the consumer namespace's
/// labels (`None` = unresolved; a `Selector` gate then refuses).
pub fn consumer_tenancy_refusal(
    consumer_ns: &str,
    repo_name: &str,
    allowed: &kopiur_api::AllowedNamespaces,
    labels: Option<&std::collections::BTreeMap<String, String>>,
) -> Option<String> {
    kopiur_api::validate::validate_consumer_against_cluster_repo(
        consumer_ns,
        repo_name,
        allowed,
        labels,
    )
    .err()
    .map(|e| {
        format!(
            "{e}. Fix: an administrator adds namespace `{consumer_ns}` to \
             `spec.allowedNamespaces` of ClusterRepository `{repo_name}` (this object then \
             reconciles automatically), or point this object at a repository its namespace may \
             use"
        )
    })
}

/// Enforce a `ClusterRepository`'s `allowedNamespaces` gate for a CONSUMER in
/// `consumer_ns` before any work is done against the repository (issue #677).
///
/// The admission webhook is the first enforcement point, but it ADMITS a consumer
/// whose `ClusterRepository` does not exist yet (GitOps apply order must not be
/// enforced at admission), so there was no gate to evaluate then. This is the
/// second enforcement point that makes admitting safe: a tenant cannot pre-create
/// a consumer for a repository name and inherit access when an administrator later
/// creates a `ClusterRepository` that does not allow its namespace. It also means
/// narrowing `allowedNamespaces` stops new work for consumers it no longer admits.
///
/// - A namespaced `Repository` ref is not gated (same as admission).
/// - Repository absent → [`Error::MissingDependency`] (the caller's usual park).
/// - Refused → [`Error::BlockedOnGrant`]: the grant is an administrator's edit of
///   the watched `ClusterRepository`, so the edit re-enqueues this consumer.
///
/// Launch-side only — deletion/finalizer paths must NOT call this: tearing down
/// data a consumer already owns never needs (and must never be blocked by) a
/// grant it may since have lost.
pub async fn ensure_consumer_tenancy(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    consumer_ns: &str,
) -> Result<()> {
    use kopiur_api::AllowedNamespaces;
    use kopiur_api::common::RepositoryKind;
    match repo_ref.kind {
        RepositoryKind::Repository => Ok(()),
        RepositoryKind::ClusterRepository => {
            let name = &repo_ref.name;
            let repo = fetch_cluster_repository(ctx, name)
                .await?
                .ok_or_else(|| Error::MissingDependency(format!("ClusterRepository {name}")))?;
            // Labels only matter to a Selector gate; never let a Namespace read
            // block a List/All gate.
            let labels = match &repo.spec.allowed_namespaces {
                AllowedNamespaces::Selector(_) => {
                    let nss: Api<k8s_openapi::api::core::v1::Namespace> =
                        Api::all(ctx.client.clone());
                    nss.get_opt(consumer_ns)
                        .await?
                        .map(|ns| ns.metadata.labels.unwrap_or_default())
                }
                AllowedNamespaces::List(_) | AllowedNamespaces::All(_) => None,
            };
            match consumer_tenancy_refusal(
                consumer_ns,
                name,
                &repo.spec.allowed_namespaces,
                labels.as_ref(),
            ) {
                None => Ok(()),
                Some(message) => Err(Error::BlockedOnGrant(message)),
            }
        }
    }
}
