//! The shared referent predicates and the generic in-memory store scan every
//! mapper is built from.

use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::backend::Backend;
use kopiur_api::common::{PolicyRef, RepositoryKind, RepositoryRef};

use kopiur_api::repository::AnyRepository;

// --- predicates -------------------------------------------------------------

/// Does `repo` reference the Secret `(sec_ns, sec_name)`? Covers the repository
/// password and the backend `auth`/rclone-config Secret, or a kopia server's login
/// password, with the same namespace-defaulting the mover uses
/// ([`RepositoryCredentials::secret_refs`](kopiur_api::creds::RepositoryCredentials::secret_refs)).
/// A repository whose spec is unreadable references none: no Secret can fix it.
///
/// `operator_ns` is where a `ClusterRepository` looks for a Secret whose reference names
/// no namespace
/// ([`cluster_secret_namespace`](crate::cluster_repository::cluster_secret_namespace)).
pub(super) fn repo_references_secret<'a>(
    repo: impl Into<AnyRepository<'a>>,
    sec_ns: &str,
    sec_name: &str,
    operator_ns: Option<&str>,
) -> bool {
    let repo = repo.into();
    repo.route().is_ok_and(|route| {
        route
            .credentials()
            .secret_refs(repo.namespace().or(operator_ns))
            .iter()
            .any(|r| r.name == sec_name && r.namespace.as_deref() == Some(sec_ns))
    })
}

/// Whether `backend` is verified against a CA bundle in the ConfigMap `cm_name`. The
/// reference has no namespace, so each caller applies its own rule for that.
pub(super) fn references_ca_bundle(backend: &Backend, cm_name: &str) -> bool {
    backend.ca_bundle().and_then(|ca| ca.config_map) == Some(cm_name)
}

/// Whether a consumer's [`RepositoryRef`] targets the namespaced `Repository`
/// `(repo_ns, repo_name)`; `consumer_ns` (the referrer's own) fills an omitted ref
/// namespace. A thin adapter over [`RepositoryRef::resolves_to`], the one rule.
pub(crate) fn ref_targets_repository(
    r: &RepositoryRef,
    consumer_ns: Option<&str>,
    repo_ns: &str,
    repo_name: &str,
) -> bool {
    let owner = consumer_ns.unwrap_or_default();
    r.resolves_to(owner, RepositoryKind::Repository, repo_name, Some(repo_ns))
}

/// Whether a consumer's [`RepositoryRef`] targets the `ClusterRepository` `name`
/// (namespace is ignored) — [`RepositoryRef::resolves_to`] again.
pub(crate) fn ref_targets_cluster(r: &RepositoryRef, name: &str) -> bool {
    r.resolves_to("", RepositoryKind::ClusterRepository, name, None)
}

/// Whether a consumer's [`PolicyRef`] (in `consumer_ns`) targets the namespaced
/// `SnapshotPolicy` `(policy_ns, policy_name)`.
pub(super) fn ref_targets_policy(
    r: &PolicyRef,
    consumer_ns: Option<&str>,
    policy_ns: &str,
    policy_name: &str,
) -> bool {
    r.name == policy_name && r.namespace.as_deref().or(consumer_ns) == Some(policy_ns)
}

// --- generic store scans ----------------------------------------------------

/// Scan a referrer `Store` and return an [`ObjectRef`] for each referrer for which
/// `matches` holds. The single in-memory pass shared by every mapper below.
pub(super) fn select<K, F>(store: &Store<K>, matches: F) -> Vec<ObjectRef<K>>
where
    K: kube::Resource<DynamicType = ()> + Clone + 'static,
    F: Fn(&K) -> bool,
{
    store
        .state()
        .iter()
        .filter(|obj| matches(obj.as_ref()))
        .map(|obj| ObjectRef::from_obj(obj.as_ref()))
        .collect()
}
