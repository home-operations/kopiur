//! Operator-managed repository maintenance: which `Maintenance` CRs cover a
//! repository, the pure managed-CR decisions ([`plan`]), the index-blob
//! recount ([`index_blobs`]), the bootstrap maintenance owner ([`bootstrap`]),
//! and the reconcile step that projects `spec.maintenance` ([`ensure`]).

use super::*;

use std::sync::atomic::Ordering;

use kube::runtime::reflector::Store;

use kopiur_api::Maintenance;
use kopiur_api::common::RepositoryKind;
pub use kopiur_mover::workspec::RestampPolicy;

use crate::context::Context;

mod bootstrap;
mod ensure;
mod index_blobs;
mod plan;

pub use bootstrap::*;
pub use ensure::*;
pub use index_blobs::*;
pub use plan::*;

/// True if any `Maintenance` in the shared informer store references the given
/// repository. **Synchronous** — reads the reflector cache built by the
/// Maintenance controller, so a Repository reconcile answers "is maintenance
/// configured for me?" without an `Api::list` round-trip. `namespace` is `None`
/// for a cluster-scoped `ClusterRepository`. Matching is the pure, exhaustive
/// [`RepositoryRef::resolves_to`].
pub fn repository_has_maintenance(
    store: &Store<Maintenance>,
    kind: RepositoryKind,
    name: &str,
    namespace: Option<&str>,
) -> bool {
    store.state().iter().any(|m| {
        let owner_ns = m.metadata.namespace.as_deref().unwrap_or_default();
        m.spec
            .repository
            .resolves_to(owner_ns, kind, name, namespace)
    })
}

/// True if `m` is an operator-*managed* `Maintenance` owned by the repository
/// `(owner_kind, repo_name)` — i.e. it carries a controller `ownerReference` back
/// to that repository. Managed CRs are projected from `spec.maintenance`; a CR a
/// user hand-authored has no such owner reference and is treated as *foreign*.
pub(crate) fn is_managed_by(m: &Maintenance, owner_kind: &str, repo_name: &str) -> bool {
    m.metadata
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|o| o.kind == owner_kind && o.name == repo_name && o.controller == Some(true))
}

/// Partition the `Maintenance` CRs referencing repository `(kind, name)` into
/// "is there a *foreign* (user-authored) one?" and "the operator-*managed* one,
/// if present". Pure over an iterator of `Maintenance` so it is unit-tested
/// without a cluster. `match_namespace` is the repository's namespace (`None` for
/// a cluster-scoped `ClusterRepository`); `owner_kind` is the literal CR kind
/// (`"Repository"`/`"ClusterRepository"`) used to recognize our own owner ref.
pub fn classify_maintenance(
    items: impl IntoIterator<Item = Maintenance>,
    kind: RepositoryKind,
    owner_kind: &str,
    name: &str,
    match_namespace: Option<&str>,
) -> (bool, Option<Maintenance>) {
    let mut foreign = false;
    let mut managed = None;
    for m in items {
        let owner_ns = m.metadata.namespace.as_deref().unwrap_or_default();
        if !m
            .spec
            .repository
            .resolves_to(owner_ns, kind, name, match_namespace)
        {
            continue;
        }
        if is_managed_by(&m, owner_kind, name) {
            managed = Some(m);
        } else {
            foreign = true;
        }
    }
    (foreign, managed)
}

/// Whether an externally-authored `Maintenance` already covers repository
/// `(kind, name)` — the [`MaintenanceCoverage::CoveredByForeign`] question,
/// answered from the shared informer store so it is cheaply accessible at
/// bootstrap-work-spec build time (M6), not just from inside
/// [`ensure_maintenance`]'s own pass. A repository whose bootstrap discovers
/// foreign coverage skips stamping/restamping a maintenance owner at all
/// (`BootstrapRepositoryOp::maintenance_owner: None`) — a foreign Maintenance
/// manages its own `ownership.owner`, which has no relation to this
/// repository's lease-derived owner.
///
/// Degrade-not-crash: if the shared informer store has not synced yet, this
/// conservatively answers `false` (unknown ⇒ proceed with the normal
/// stamp/restamp path) rather than blocking bootstrap on cache warmth — the
/// SAME cold-cache tradeoff [`ensure_maintenance`] already makes by skipping
/// entirely until synced.
pub fn maintenance_covered_by_foreign(
    ctx: &Context,
    kind: RepositoryKind,
    owner_kind: &str,
    name: &str,
    match_namespace: Option<&str>,
) -> bool {
    if !ctx.maintenance_synced.load(Ordering::Relaxed) {
        return false;
    }
    classify_maintenance(
        ctx.maintenance_store.state().iter().map(|m| (**m).clone()),
        kind,
        owner_kind,
        name,
        match_namespace,
    )
    .0
}

#[cfg(test)]
mod tests;
