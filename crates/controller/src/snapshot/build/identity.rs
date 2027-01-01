//! Identity and repository connect: the kopia identity a policy resolves to, the
//! stable anchors and list-entry match that re-find a recorded snapshot, and the
//! `Backend` → `RepositoryConnect` mapping.

use kopiur_api::identity::{RecordedIdentity, RecordedLookup, SourcePath};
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
    identity: &RecordedIdentity,
) -> bool {
    entry.source.path == identity.path()
        && entry.source.user_name == identity.username()
        && entry.source.host == identity.hostname()
}

/// The identity kopia records this run of `config` under in `repo`: what the
/// policy calls itself (`api::identity::resolve_policy_identity`, the tested
/// kernel, with the repository's `identityDefaults`, ADR-0004 §5), mapped to the
/// name `repo` records it by.
///
/// A mapping that fails is an error. Writing under the unmapped name instead
/// would start a history nothing else looks at.
pub(crate) fn resolve_identity_for(
    config: &SnapshotPolicy,
    namespace: &str,
    repo: &ResolvedRepository,
    pin: Option<&kopiur_api::SnapshotSourceRef>,
) -> Result<RecordedIdentity> {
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
    let invalid = |e: kopiur_api::ValidationError| Error::Validation(e.to_string());
    let source_path = crate::expand::identity_source_path(config, pin).map_err(invalid)?;
    let resolved = kopiur_api::identity::resolve_policy_identity(
        &config.name_any(),
        namespace,
        &config.spec,
        config.metadata.labels.as_ref(),
        config.metadata.annotations.as_ref(),
        repo.identity_defaults.as_ref(),
        source_path.as_deref(),
    )
    .map_err(invalid)?;
    // Path rule (X-5): the backup records a pathless resolution under `/data`.
    // Before the mapping, which puts the path inside a longer one.
    let path =
        SourcePath::parse(resolved.source_path.as_deref().unwrap_or("/data")).map_err(invalid)?;
    RecordedIdentity::for_route(&repo.route()?, &resolved, &path).map_err(invalid)
}

/// The work spec's identity: the recorded one, in the mover's wire form. An
/// absent path (direct storage only, see [`RecordedLookup::for_policy`]) is the
/// empty string there.
pub(crate) fn mover_identity(recorded: impl Into<RecordedLookup>) -> MoverIdentity {
    let recorded = recorded.into();
    MoverIdentity {
        username: recorded.username().to_string(),
        hostname: recorded.hostname().to_string(),
        source_path: recorded.path().unwrap_or_default().to_string(),
    }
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
        repo.mode,
        repo.ca_bundle_pem.clone(),
    )?)
}

// The pure `Backend -> RepositoryConnect` translation (and its exhaustive
// every-variant test) moved to `kopiur_mover::repo_meta` so the kubectl-plugin
// browse spawner can use it without a controller dependency. Re-exported so
// the sibling reconcilers keep importing it from `crate::snapshot`.
pub(crate) use kopiur_mover::repo_meta::backend_to_repository_connect;
