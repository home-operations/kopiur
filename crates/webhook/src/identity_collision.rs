//! Identity-collision detection at admission (ADR-0005 §6).
//!
//! Kopia records every snapshot under `username@hostname:sourcePath`. Two
//! `SnapshotPolicy`s that resolve to the *same* identity in the *same* repository
//! would interleave snapshots into one kopia identity — corrupting the snapshot
//! history. The webhook pins identity at admission (ADR-0003 §4.2); this extends it
//! to **reject** a `SnapshotPolicy` whose resolved identity collides with an
//! already-admitted one, naming the conflict.
//!
//! Policies are compared by what they call themselves, on every kind of repository.
//! A kopia server login may record them under another name, but never records two of
//! them alike ([`api::identity::RecordedIdentity`]), so the answer is the same.
//!
//! ## Pure core + thin IO (mirrors the tenancy module)
//!
//! - [`repo_key`] and [`policy_identity_string`] are **pure** (no cluster) and
//!   unit-tested. They turn a policy + its repository ref into the comparable
//!   `(identity, repo_key)` pair.
//! - The api-crate [`api::validate::detect_identity_collision`] is the pure
//!   decision over a candidate pair + a list of existing pairs.
//! - [`check_identity_collision`] is the **thin IO caller**: it lists every
//!   `SnapshotPolicy` cluster-wide, fetches each referenced repository's (`Repository`
//!   or `ClusterRepository`) `identityDefaults` (cached), resolves identities, and
//!   calls the pure decision.
//!   It **fails open on IO errors** (a transient list/get failure must not wedge
//!   unrelated applies) — the collision guard is a best-effort admission check, not
//!   a security boundary, and the controller would still pin distinct status.

use std::collections::BTreeMap;

use kopiur_api as api;

use api::common::{IdentityDefaults, RepositoryKind, RepositoryRef};
use api::validate::ExistingIdentity;
use api::{ClusterRepository, Repository, SnapshotPolicy, SnapshotPolicySpec};
use kube::{Api, Client, ResourceExt};

use crate::referent::{self, Referent};

/// The normalized repository key — hoisted into `kopiur_api::common` (the
/// shared validator's duplicate-repo check normalizes with the SAME function),
/// re-exported here so the webhook's existing callers keep their import path.
pub use api::common::repo_key;

/// Resolve a `SnapshotPolicy`'s kopia identity string (`username@hostname[:path]`),
/// reusing the api-crate kernel ([`api::identity::resolve_policy_identity`]).
/// `defaults` is the referenced repository's `identityDefaults` (CEL `*Expr`) —
/// `Repository` or `ClusterRepository`, whichever the policy targets; `None` if it
/// has none set (or the lookup failed). Returns `None` if an expression fails to
/// resolve (the per-field validators already reject those; here we just skip the
/// collision check for an unresolvable identity rather than panic).
pub fn resolve_policy_identity(
    name: &str,
    namespace: &str,
    spec: &SnapshotPolicySpec,
    labels: Option<&BTreeMap<String, String>>,
    annotations: Option<&BTreeMap<String, String>>,
    defaults: Option<&IdentityDefaults>,
) -> Option<api::common::ResolvedIdentity> {
    // THE shared derivation (#451), in its spec-only form — the webhook admits a
    // `SnapshotPolicySpec` it has no full object for. Before this, every `stream`
    // policy in a namespace collapsed onto ONE pathless identity, so the guard
    // both raised collisions that were not real (two stream policies backing up
    // different files) and missed ones that were (a stream policy colliding with
    // a PVC policy at the same `username@hostname`).
    //
    // Path rule (X-5 verdict): a derivation ERROR resolves PATHLESS — it does not
    // skip the check. A pathless identity collides with more, so the guard errs
    // toward checking; skipping would let a real collision through. No `/data`
    // fallback here either (a pathless identity stays pathless).
    let source_path = pathless_on_derivation_error(api::expand::identity_source_path_in(
        &spec.sources,
        namespace,
        name,
        None,
    ));
    api::identity::resolve_policy_identity(
        name,
        namespace,
        spec,
        labels,
        annotations,
        defaults,
        source_path.as_deref(),
    )
    .ok()
}

/// The collision guard's path rule: a path-derivation error is a PATHLESS
/// identity (`None`), never a reason to skip the check. Pure.
fn pathless_on_derivation_error(
    derived: Result<Option<String>, api::ValidationError>,
) -> Option<String> {
    derived.ok().flatten()
}

/// As [`resolve_policy_identity`], formatted as kopia's `username@hostname[:path]`
/// string for collision comparison.
pub fn policy_identity_string(
    name: &str,
    namespace: &str,
    spec: &SnapshotPolicySpec,
    labels: Option<&BTreeMap<String, String>>,
    annotations: Option<&BTreeMap<String, String>>,
    defaults: Option<&IdentityDefaults>,
) -> Option<String> {
    resolve_policy_identity(name, namespace, spec, labels, annotations, defaults)
        .map(|r| api::identity_string(&r))
}

/// The `identityDefaults` of the repository a policy references, as read at
/// admission. Three-way (issue #677) so the fork guard can tell "the repository
/// has no defaults" from "the repository does not exist yet" — the two need
/// different decisions (see [`crate::identity_fork`]).
#[derive(Debug, Clone)]
pub(crate) enum RepoDefaults {
    /// The repository exists; its `identityDefaults` (`None` = none set).
    Known(Option<IdentityDefaults>),
    /// The repository does not exist (404). It has no defaults to resolve against.
    Missing,
    /// The read failed for another reason (RBAC, apiserver). Unknown.
    Unreadable,
}

impl RepoDefaults {
    /// The defaults to resolve an identity under for the best-effort collision
    /// guard: whatever is known, else none (its historical fail-open posture).
    pub(crate) fn best_effort(&self) -> Option<IdentityDefaults> {
        match self {
            RepoDefaults::Known(d) => d.clone(),
            RepoDefaults::Missing | RepoDefaults::Unreadable => None,
        }
    }
}

/// Read the `identityDefaults` of the `Repository`/`ClusterRepository` `repo`
/// names, through the shared [`crate::referent::fetch`] (no cache — for callers
/// resolving one policy, e.g. the fork guard).
pub(crate) async fn repo_defaults_lookup(
    client: &Client,
    repo: &RepositoryRef,
    owner_namespace: &str,
) -> RepoDefaults {
    let read = match repo.kind {
        RepositoryKind::ClusterRepository => {
            let api: Api<ClusterRepository> = Api::all(client.clone());
            referent::fetch(&api, &repo.name)
                .await
                .map(|c| c.spec.identity_defaults)
        }
        RepositoryKind::Repository => {
            let ns = repo.namespace.as_deref().unwrap_or(owner_namespace);
            let api: Api<Repository> = Api::namespaced(client.clone(), ns);
            referent::fetch(&api, &repo.name)
                .await
                .map(|r| r.spec.identity_defaults)
        }
    };
    match read {
        Referent::Found(defaults) => RepoDefaults::Known(defaults),
        Referent::Missing => RepoDefaults::Missing,
        Referent::Unreadable(_) => RepoDefaults::Unreadable,
    }
}

/// [`repo_defaults_lookup`] collapsed to its best-effort value (`None` when the
/// repository is absent, has no defaults, or is unreadable).
pub(crate) async fn cluster_repo_defaults_for(
    client: &Client,
    repo: &RepositoryRef,
    owner_namespace: &str,
) -> Option<IdentityDefaults> {
    repo_defaults_lookup(client, repo, owner_namespace)
        .await
        .best_effort()
}

/// Look up the `identityDefaults` of the repository a policy references for the
/// collision guard (`None` when absent, unset, or unreadable). Cached by
/// [`repo_key`] (kind + effective namespace + name) so listing N policies that
/// share a repository does one get — a plain repo-name key would collide across
/// namespaces for a namespaced `Repository`.
async fn cluster_repo_defaults(
    client: &Client,
    repo: &RepositoryRef,
    owner_namespace: &str,
    cache: &mut BTreeMap<String, Option<IdentityDefaults>>,
) -> Option<IdentityDefaults> {
    let key = repo_key(repo, owner_namespace);
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    let defaults = repo_defaults_lookup(client, repo, owner_namespace)
        .await
        .best_effort();
    cache.insert(key, defaults.clone());
    defaults
}

/// Resolve a policy's `(identity, repo_key)` pairs for collision comparison —
/// **one pair per repository the policy names** (plan B5: the unit of identity
/// is the pair, so a multi-repo policy contributes N pairs, each identity
/// resolved under THAT repository's `identityDefaults`; the repo_key-keyed
/// `cache` amortizes the defaults lookups). Single-repo yields exactly the one
/// pair it always did. Uses the tolerant [`api::repository_refs`] iterator so
/// a malformed stored shape still contributes whatever pairs it can. A member
/// whose identity can't be resolved is skipped (the per-field validators
/// handle malformed expressions).
pub(crate) async fn policy_pairs(
    client: &Client,
    name: &str,
    namespace: &str,
    spec: &SnapshotPolicySpec,
    labels: Option<&BTreeMap<String, String>>,
    annotations: Option<&BTreeMap<String, String>>,
    cache: &mut BTreeMap<String, Option<IdentityDefaults>>,
) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for repo in api::repository_refs(spec) {
        let defaults = cluster_repo_defaults(client, repo, namespace, cache).await;
        if let Some(identity) = policy_identity_string(
            name,
            namespace,
            spec,
            labels,
            annotations,
            defaults.as_ref(),
        ) {
            pairs.push((identity, repo_key(repo, namespace)));
        }
    }
    pairs
}

/// A detected identity collision: the conflicting policy's `namespace/name`, the
/// resolved identity string that collided, and the repository it collided in
/// (so the rejection message is exact — with a multi-repo policy only ONE of
/// the N pairs may be the problem).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    /// `namespace/name` of the already-admitted policy with the same identity.
    pub conflict: String,
    /// The resolved `username@hostname[:path]` identity that collided.
    pub identity: String,
    /// Normalized key of the repository the collision happened in.
    pub repo_key: String,
}

/// Check the incoming `SnapshotPolicy` for an identity collision with an
/// already-admitted policy in the same repository (ADR-0005 §6). Returns the
/// [`Collision`] when found, else `None`.
///
/// Thin IO: lists every `SnapshotPolicy` cluster-wide, resolves each one's
/// `(identity, repo_key)` pair (using the exact referenced repository's identity
/// defaults), and calls the pure [`api::validate::detect_identity_collision`]. Self (same
/// `namespace/name`) is skipped. **Fails open** if the client is absent or the list
/// fails — a transient IO error must not wedge applies, and this is a best-effort
/// guard (the controller still pins distinct status).
pub async fn check_identity_collision(
    client: Option<&Client>,
    self_name: &str,
    self_namespace: &str,
    self_spec: &SnapshotPolicySpec,
    self_labels: Option<&BTreeMap<String, String>>,
    self_annotations: Option<&BTreeMap<String, String>>,
) -> Option<Collision> {
    let client = client?;
    let mut cache: BTreeMap<String, Option<IdentityDefaults>> = BTreeMap::new();

    let self_pairs = policy_pairs(
        client,
        self_name,
        self_namespace,
        self_spec,
        self_labels,
        self_annotations,
        &mut cache,
    )
    .await;
    if self_pairs.is_empty() {
        return None; // nothing resolvable to compare (same skip as before)
    }

    let api: Api<SnapshotPolicy> = Api::all(client.clone());
    let policies = api.list(&Default::default()).await.ok()?;

    let self_full = format!("{self_namespace}/{self_name}");
    let mut existing: Vec<ExistingIdentity> = Vec::new();
    for p in policies {
        let Some(ns) = p.namespace() else { continue };
        let name = p.name_any();
        let full = format!("{ns}/{name}");
        if full == self_full {
            continue; // self
        }
        // A stored multi-repo policy contributes one ExistingIdentity entry
        // per member — same expansion as the candidate side.
        for (identity, key) in policy_pairs(
            client,
            &name,
            &ns,
            &p.spec,
            p.metadata.labels.as_ref(),
            p.metadata.annotations.as_ref(),
            &mut cache,
        )
        .await
        {
            existing.push(ExistingIdentity {
                identity,
                repo_key: key,
                name: full.clone(),
            });
        }
    }

    api::validate::detect_identity_collision_multi(&self_pairs, &self_full, &existing).map(|hit| {
        Collision {
            conflict: hit.conflict,
            identity: hit.identity,
            repo_key: hit.repo_key,
        }
    })
}

#[cfg(test)]
mod tests;

/// The X-5 path rule pinned at this site (a separate file: `tests.rs` is owned
/// by another change this wave).
#[cfg(test)]
mod path_rule_tests;
