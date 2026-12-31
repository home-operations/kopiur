//! Identity and repository connect: the kopia identity a policy resolves to, the
//! stable anchors and list-entry match that re-find a recorded snapshot, and the
//! `Backend` → `RepositoryConnect` mapping.

use kopiur_api::common::ResolvedIdentity as ApiResolvedIdentity;
use kopiur_api::{Snapshot, SnapshotPolicy};
use kopiur_mover::workspec::{
    RepositoryConnect, ResolvedIdentity as MoverIdentity, SnapshotAnchor,
};
use kube::ResourceExt;

use crate::error::{Error, Result};
use crate::io::ResolvedRepository;

/// Stable identity anchors for a Snapshot's kopia manifest, read from its
/// recorded status. kopia rewrites a snapshot's manifest id on pin, so the pin
/// and delete movers re-resolve the live id by these anchors (source path +
/// start time, both stable across the rewrite) — AND, when recorded,
/// username/hostname, so the re-resolve can never cross-match a different
/// identity's snapshot at the same path (the same PVC subpath repeats across
/// namespaces, and, in a shared repository, across clusters). Empty when the
/// Snapshot has no recorded identity/timing yet (the mover then falls back to
/// id-only / path-only behavior).
pub(in crate::snapshot) fn snapshot_anchor(backup: &Snapshot) -> SnapshotAnchor {
    let status = backup.status.as_ref();
    let identity = status
        .and_then(|s| s.snapshot.as_ref())
        .map(|s| &s.identity);
    SnapshotAnchor {
        source_path: identity
            .and_then(|i| i.source_path.clone())
            .unwrap_or_default(),
        start_time: status
            .and_then(|s| s.timing.as_ref())
            .and_then(|t| t.start_time.clone()),
        username: identity.map(|i| i.username.clone()),
        hostname: identity.map(|i| i.hostname.clone()),
    }
}

/// Whether a `kopia snapshot list` `entry` IS the snapshot for `identity`:
/// source path AND username/hostname must all match. Path alone is NOT
/// authoritative once two sources share it — the same PVC subpath repeats
/// across namespaces, and, in a shared repository, across clusters — so
/// identity disambiguates. Pulled out of `resolve_succeeded_snapshot` (the
/// filesystem-repo in-process resolution) so the predicate is unit-testable
/// without a live kopia connection.
pub(in crate::snapshot) fn matches_snapshot_identity(
    entry: &kopiur_kopia::SnapshotListEntry,
    identity: &MoverIdentity,
) -> bool {
    entry.source.path == identity.source_path
        && entry.source.user_name == identity.username
        && entry.source.host == identity.hostname
}

/// Resolve identity from a `SnapshotPolicy` (overrides + the repository's CEL
/// `identityDefaults`) into the mover wire identity. Reuses
/// `api::identity::resolve_policy_identity` (the tested kernel). `defaults` is the
/// referenced repository's `identityDefaults` (ADR-0004 §5) — `Repository` or
/// `ClusterRepository`, whichever `config.spec.repository` targets; `None` when
/// it has none set.
pub(crate) fn resolve_identity_for(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
    pin: Option<&kopiur_api::SnapshotSourceRef>,
) -> Result<MoverIdentity> {
    // `pin` is the fanned-out child's `spec.source`. Without it this resolved
    // `sources.first()`, which for a `pvcSelector` policy has no `pvc` at all —
    // so every child of an expansion would have resolved the SAME path-less
    // identity and written into one shared kopia source (#346).
    // THE shared derivation (#451): `/pvc/<name>` (honoring `sourcePathStrategy`
    // for selector sources), the NFS export path, `/stream/<fileName>`, or an
    // explicit `sourcePathOverride` — whichever this source's shape calls for.
    // Every other identity site calls the same function, so the path the backup
    // RECORDS and the path a restore/verify/adoption/collision check LOOKS FOR
    // cannot disagree.
    let source_path = crate::expand::identity_source_path(config, pin)
        .map_err(|e| Error::Validation(e.to_string()))?;
    let resolved: ApiResolvedIdentity = kopiur_api::identity::resolve_policy_identity(
        &config.name_any(),
        namespace,
        &config.spec,
        config.metadata.labels.as_ref(),
        config.metadata.annotations.as_ref(),
        defaults,
        source_path.as_deref(),
    )
    .map_err(|e| Error::Validation(e.to_string()))?;
    Ok(MoverIdentity {
        username: resolved.username,
        hostname: resolved.hostname,
        // Path rule (X-5): the backup records a pathless resolution under `/data`.
        source_path: resolved.source_path.unwrap_or_else(|| "/data".to_string()),
    })
}

/// Public wrapper so the restore reconciler can reuse the backend mapping.
pub(crate) fn repository_connect_pub(repo: &ResolvedRepository) -> Result<RepositoryConnect> {
    repository_connect(repo)
}

/// Map a `Repository`'s backend to the mover's `RepositoryConnect`.
///
/// Exhaustive over every CRD `Backend` variant — a new backend cannot compile
/// until it is wired through to the mover. Credentials never appear here; they
/// flow to the mover Job as env vars from the referenced Secret (ADR §4.10).
pub(in crate::snapshot) fn repository_connect(
    repo: &ResolvedRepository,
) -> Result<RepositoryConnect> {
    // `ca_bundle_pem` was resolved once by `io::resolve_repository_ref` — the
    // single source — so every Snapshot/Restore/pin/snapdel work spec built
    // through here carries the private-CA trust bundle without a per-site
    // ConfigMap read.
    Ok(backend_to_repository_connect(
        &repo.backend,
        repo.ca_bundle_pem.clone(),
    )?)
}

// The pure `Backend -> RepositoryConnect` translation (and its exhaustive
// every-variant test) moved to `kopiur_mover::repo_meta` so the kubectl-plugin
// browse spawner can use it without a controller dependency. Re-exported so
// the sibling reconcilers keep importing it from `crate::snapshot`.
pub(crate) use kopiur_mover::repo_meta::backend_to_repository_connect;
