//! Cross-namespace `ClusterRepository` tenancy enforcement (ADR §3.2).
//!
//! The validating webhook is the FIRST enforcement point for `allowedNamespaces`
//! on a `ClusterRepository`: consumer CRs (`SnapshotPolicy`, `Restore`,
//! `Maintenance`, both replication kinds, a seeding `Repository`) that reference
//! a `ClusterRepository` have their namespace gated here. The controller is the
//! second: it re-evaluates the same gate before it does work against the
//! repository, which is what lets admission defer the check when the repository
//! does not exist yet (issue #677).
//!
//! ## Pure core + thin IO (mirrors the api-crate pattern)
//!
//! - [`evaluate_tenancy`] — a **pure function** taking the resolved
//!   `ClusterRepository` spec + the consumer namespace's labels as inputs, a typed
//!   adapter over the shared fail-closed
//!   [`api::validate::validate_consumer_against_cluster_repo`]:
//!   * `matchExpressions` are evaluated; an unknown operator denies.
//!   * labels unresolvable → deny (fail closed).
//! - [`resolve_tenancy_inputs`] — the **thin IO caller** that fetches the
//!   `ClusterRepository` and the consumer `Namespace`'s labels via a
//!   [`kube::Client`], then calls [`evaluate_tenancy`]. Any fetch failure (client
//!   absent, namespace not found, API error) becomes a deny — EXCEPT a
//!   `ClusterRepository` that does not exist (yet): that is
//!   [`TenancyDecision::RepoMissing`], which the handlers ADMIT with a warning
//!   (issue #677). There is no gate to evaluate until the repository exists, and
//!   GitOps apply order must not be enforced at admission; the controller
//!   re-evaluates the same gate (via the shared
//!   [`api::validate::validate_consumer_against_cluster_repo`]) before it does any
//!   work against the repository, so admitting here never opens the boundary.

use kopiur_api as api;

use crate::referent::{self, Referent};
use api::cluster_repository::{AllowedNamespaces, ClusterRepository};
use k8s_openapi::api::core::v1::Namespace;
use kube::{Api, Client};
use std::collections::BTreeMap;

/// Why a `ClusterRepository` tenancy check rejected a consumer reference. One
/// typed variant per denial mode (ADR §5.5) — each `Display` is the exact
/// user-facing reason surfaced verbatim in the `kubectl apply` rejection, and
/// the fail-closed resolver errors keep their `kube::Error` source.
#[derive(Debug, thiserror::Error)]
pub enum TenancyDenial {
    /// The consumer namespace is simply not in the gate (list miss, `All(false)`,
    /// or an unsatisfied selector).
    #[error(
        "namespace {consumer_namespace:?} is not in the allowedNamespaces of ClusterRepository \
         {repo_name:?}"
    )]
    NotAllowed {
        /// The consumer CR's namespace.
        consumer_namespace: String,
        /// The referenced `ClusterRepository`.
        repo_name: String,
    },

    /// A `Selector` gate could not be evaluated because the namespace's labels
    /// were unresolvable (fail-closed).
    #[error(
        "ClusterRepository {repo_name:?} selects namespaces by label, but the labels of \
         namespace {consumer_namespace:?} could not be read; denying"
    )]
    SelectorLabelsUnresolved {
        /// The consumer CR's namespace.
        consumer_namespace: String,
        /// The referenced `ClusterRepository`.
        repo_name: String,
    },

    /// The webhook has no Kubernetes client to resolve the gate (fail-closed).
    #[error(
        "cannot check ClusterRepository {repo_name:?} access for namespace \
         {consumer_namespace:?}: the webhook has no Kubernetes client; denying"
    )]
    NoClient {
        /// The consumer CR's namespace.
        consumer_namespace: String,
        /// The referenced `ClusterRepository`.
        repo_name: String,
    },

    /// The referenced `ClusterRepository` could not be fetched (fail-closed).
    #[error(
        "cannot read ClusterRepository {repo_name:?} (referenced from namespace \
         {consumer_namespace:?}): {source}; denying"
    )]
    RepoUnresolvable {
        /// The consumer CR's namespace.
        consumer_namespace: String,
        /// The referenced `ClusterRepository`.
        repo_name: String,
        /// The kube fetch failure.
        #[source]
        source: Box<kube::Error>,
    },

    /// The consumer namespace's labels could not be fetched for a `Selector`
    /// gate (fail-closed).
    #[error(
        "cannot read the labels of namespace {consumer_namespace:?} for ClusterRepository \
         {repo_name:?}: {source}; denying"
    )]
    NamespaceLabelsUnresolvable {
        /// The consumer CR's namespace.
        consumer_namespace: String,
        /// The referenced `ClusterRepository`.
        repo_name: String,
        /// The kube fetch failure.
        #[source]
        source: Box<kube::Error>,
    },

    /// The admission request carried no consumer namespace at all (fail-closed).
    #[error(
        "the admission request has no namespace, so ClusterRepository access cannot be \
         checked; denying"
    )]
    NoConsumerNamespace,
}

/// The outcome of a tenancy evaluation. `Deny` carries the typed reason whose
/// `Display` is surfaced verbatim in the `kubectl apply` rejection.
#[derive(Debug)]
pub enum TenancyDecision {
    /// The consumer namespace is permitted to reference the `ClusterRepository`.
    Allow,
    /// The reference is rejected for the given typed reason.
    Deny(TenancyDenial),
    /// The referenced `ClusterRepository` does not exist (the API server answered
    /// 404). Admitted with a warning (issue #677): the gate is evaluated by the
    /// controller once the repository exists.
    RepoMissing {
        /// The referenced (absent) `ClusterRepository`.
        repo_name: String,
    },
}

impl TenancyDecision {
    /// `true` iff this is [`TenancyDecision::Allow`].
    ///
    /// ```
    /// use kopiur_webhook::tenancy::{TenancyDecision, TenancyDenial};
    /// assert!(TenancyDecision::Allow.is_allow());
    /// assert!(!TenancyDecision::Deny(TenancyDenial::NoConsumerNamespace).is_allow());
    /// ```
    pub fn is_allow(&self) -> bool {
        matches!(self, TenancyDecision::Allow)
    }
}

/// Pure tenancy decision. **Fails closed.**
///
/// `consumer_namespace` is the namespace of the consumer CR being admitted;
/// `repo_name` is the referenced `ClusterRepository`; `allowed` is its
/// `allowedNamespaces` gate; `labels` are the consumer namespace's labels (the
/// caller resolved them from a `Namespace` get — `None` means "could not resolve").
///
/// A thin typed adapter over the shared, fail-closed
/// [`api::validate::validate_consumer_against_cluster_repo`] — the SAME function
/// the controller evaluates before doing work for a consumer it could not gate at
/// admission (issue #677), so the two enforcement points can never disagree.
/// `Selector` with no resolvable labels denies, every `matchExpressions` term is
/// evaluated, and an unknown operator denies.
pub fn evaluate_tenancy(
    consumer_namespace: &str,
    repo_name: &str,
    allowed: &AllowedNamespaces,
    labels: Option<&BTreeMap<String, String>>,
) -> TenancyDecision {
    use api::error::{RepositoryError, ValidationError};
    match api::validate::validate_consumer_against_cluster_repo(
        consumer_namespace,
        repo_name,
        allowed,
        labels,
    ) {
        Ok(()) => TenancyDecision::Allow,
        Err(ValidationError::Repository(RepositoryError::SelectorLabelsUnavailable { .. })) => {
            TenancyDecision::Deny(TenancyDenial::SelectorLabelsUnresolved {
                consumer_namespace: consumer_namespace.to_string(),
                repo_name: repo_name.to_string(),
            })
        }
        // `ConsumerNamespaceNotAllowed` is the only other error the validator
        // returns; anything else would still be a refusal, so it denies too.
        Err(_) => TenancyDecision::Deny(TenancyDenial::NotAllowed {
            consumer_namespace: consumer_namespace.to_string(),
            repo_name: repo_name.to_string(),
        }),
    }
}

/// Thin IO caller: fetch the referenced `ClusterRepository` and the consumer
/// `Namespace`'s labels, then delegate to [`evaluate_tenancy`]. **Fails closed** on
/// any error (no client, namespace missing, API error); a repository that does not
/// exist yet is [`TenancyDecision::RepoMissing`] (admit + warn, issue #677).
pub async fn resolve_tenancy_inputs(
    client: Option<&Client>,
    consumer_namespace: &str,
    repo_name: &str,
) -> TenancyDecision {
    let Some(client) = client else {
        return TenancyDecision::Deny(TenancyDenial::NoClient {
            consumer_namespace: consumer_namespace.to_string(),
            repo_name: repo_name.to_string(),
        });
    };

    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let crepo = match referent::fetch(&crepos, repo_name).await {
        Referent::Found(c) => c,
        Referent::Missing => {
            return TenancyDecision::RepoMissing {
                repo_name: repo_name.to_string(),
            };
        }
        Referent::Unreadable(e) => {
            return TenancyDecision::Deny(TenancyDenial::RepoUnresolvable {
                consumer_namespace: consumer_namespace.to_string(),
                repo_name: repo_name.to_string(),
                source: Box::new(e),
            });
        }
    };

    // Only fetch namespace labels when the gate actually needs them. For List/All the
    // labels are irrelevant, so a Namespace-get failure must not block an otherwise
    // valid reference.
    let labels = match &crepo.spec.allowed_namespaces {
        AllowedNamespaces::Selector(_) => {
            let nss: Api<Namespace> = Api::all(client.clone());
            match referent::fetch(&nss, consumer_namespace).await {
                Referent::Found(ns) => Some(ns.metadata.labels.clone().unwrap_or_default()),
                // The consumer's own namespace cannot really be absent while a CR
                // is being admitted into it; if it is, the labels are simply
                // unresolvable and the Selector gate fails closed.
                Referent::Missing => None,
                Referent::Unreadable(e) => {
                    return TenancyDecision::Deny(TenancyDenial::NamespaceLabelsUnresolvable {
                        consumer_namespace: consumer_namespace.to_string(),
                        repo_name: repo_name.to_string(),
                        source: Box::new(e),
                    });
                }
            }
        }
        _ => None,
    };

    evaluate_tenancy(
        consumer_namespace,
        repo_name,
        &crepo.spec.allowed_namespaces,
        labels.as_ref(),
    )
}

#[cfg(test)]
mod tests;
