//! `RepositoryRef` shape and namespace tenancy against a `ClusterRepository`.

use crate::cluster_repository::AllowedNamespaces;
use crate::common::{RepositoryKind, RepositoryRef};
use crate::error::{RepositoryError, ValidationResult};
use std::collections::BTreeMap;

/// A `RepositoryRef` is well-formed: a `ClusterRepository` reference is by name
/// only, so `namespace` MUST be absent (ADR §3.2/§3.3). A namespaced `Repository`
/// reference may carry a namespace (cross-namespace references are allowed).
///
/// ```
/// use kopiur_api::common::RepositoryRef;
/// use kopiur_api::validate::validate_repository_ref;
/// use kopiur_api::{RepositoryError, ValidationError};
///
/// // OK: a namespaced Repository reference may name a namespace.
/// let ok: RepositoryRef = serde_json::from_value(serde_json::json!({
///     "kind": "Repository", "name": "nas-primary", "namespace": "backups",
/// }))
/// .unwrap();
/// assert!(validate_repository_ref(&ok).is_ok());
///
/// // Err: a ClusterRepository is referenced by name alone — a namespace is forbidden.
/// let bad: RepositoryRef = serde_json::from_value(serde_json::json!({
///     "kind": "ClusterRepository", "name": "shared", "namespace": "oops",
/// }))
/// .unwrap();
/// assert_eq!(
///     validate_repository_ref(&bad).unwrap_err(),
///     ValidationError::Repository(RepositoryError::ClusterRepoNamespaceForbidden {
///         namespace: "oops".to_string(),
///     }),
/// );
/// ```
pub fn validate_repository_ref(r: &RepositoryRef) -> ValidationResult {
    match r.kind {
        RepositoryKind::ClusterRepository => match &r.namespace {
            Some(ns) => Err(RepositoryError::ClusterRepoNamespaceForbidden {
                namespace: ns.clone(),
            }
            .into()),
            None => Ok(()),
        },
        RepositoryKind::Repository => Ok(()),
    }
}

/// A consumer namespace is permitted by a `ClusterRepository`'s tenancy gate
/// (ADR §3.2/§4.3).
///
/// - `List`     → membership test.
/// - `All(true)`→ always allowed; `All(false)` is meaningless and denies.
/// - `Selector` → matched against `labels` (the consumer namespace's labels). The
///   `crates/api` crate cannot fetch a `Namespace` object, so the caller (webhook)
///   must supply the labels. **If `labels` is `None` we fail closed** with
///   [`RepositoryError::SelectorLabelsUnavailable`](crate::error::RepositoryError::SelectorLabelsUnavailable) rather than guess — the webhook
///   never trusts unfiltered input (ADR §3.2). `matchLabels` must all be present
///   with the required values, and every `matchExpressions` term
///   (`In`/`NotIn`/`Exists`/`DoesNotExist`) must hold. **An unknown operator
///   denies** — this is a security gate, so unlike
///   [`crate::expand::labels_match_selector`] it never treats an unrecognized
///   term as "no constraint". The webhook (admission) and the controller (which
///   re-enforces the gate for consumers admitted before their
///   `ClusterRepository` existed, issue #677) both call this one function.
pub fn validate_consumer_against_cluster_repo(
    consumer_namespace: &str,
    repo_name: &str,
    allowed: &AllowedNamespaces,
    labels: Option<&BTreeMap<String, String>>,
) -> ValidationResult {
    match allowed {
        AllowedNamespaces::All(true) => Ok(()),
        AllowedNamespaces::All(false) => Err(RepositoryError::ConsumerNamespaceNotAllowed {
            namespace: consumer_namespace.to_string(),
            repo: repo_name.to_string(),
        }
        .into()),
        AllowedNamespaces::List(names) => {
            if names.iter().any(|n| n == consumer_namespace) {
                Ok(())
            } else {
                Err(RepositoryError::ConsumerNamespaceNotAllowed {
                    namespace: consumer_namespace.to_string(),
                    repo: repo_name.to_string(),
                }
                .into())
            }
        }
        AllowedNamespaces::Selector(sel) => {
            let Some(labels) = labels else {
                return Err(RepositoryError::SelectorLabelsUnavailable {
                    namespace: consumer_namespace.to_string(),
                    repo: repo_name.to_string(),
                }
                .into());
            };
            let match_labels = sel.match_labels.clone().unwrap_or_default();
            // Every required label must be present with the required value.
            let labels_ok = match_labels
                .iter()
                .all(|(k, v)| labels.get(k).map(|got| got == v).unwrap_or(false));
            let expressions_ok = sel
                .match_expressions
                .as_deref()
                .unwrap_or_default()
                .iter()
                .all(|expr| tenancy_expression_satisfied(expr, labels));
            if labels_ok && expressions_ok {
                Ok(())
            } else {
                Err(RepositoryError::ConsumerNamespaceNotAllowed {
                    namespace: consumer_namespace.to_string(),
                    repo: repo_name.to_string(),
                }
                .into())
            }
        }
    }
}

/// One `matchExpressions` term of a tenancy `Selector`, **failing closed** on an
/// unknown operator (see [`validate_consumer_against_cluster_repo`]).
fn tenancy_expression_satisfied(
    expr: &k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement,
    labels: &BTreeMap<String, String>,
) -> bool {
    let values = expr.values.as_deref().unwrap_or_default();
    let present = labels.get(&expr.key);
    match expr.operator.as_str() {
        "In" => present.is_some_and(|got| values.iter().any(|v| v == got)),
        "NotIn" => present.is_none_or(|got| !values.iter().any(|v| v == got)),
        "Exists" => present.is_some(),
        "DoesNotExist" => present.is_none(),
        // Unknown operator on a security gate: deny.
        _ => false,
    }
}
