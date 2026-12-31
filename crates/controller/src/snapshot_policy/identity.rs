//! Identity resolution for a `SnapshotPolicy`: the shared policy-identity
//! kernel wrappers (also used by the restore side), the per-target
//! `ResolvedPolicy`, and the `status.resolved` mirror across targets.

use kube::ResourceExt;

use kopiur_api::SnapshotPolicy;
use kopiur_api::identity::RecordedLookup;

use kopiur_api::common::RepositoryRef;

use super::readiness::{PolicyRepoTarget, UnusableRepository};
use crate::error::{Error, Result};
use crate::io::ResolvedRepository;

/// Resolve a `SnapshotPolicy`'s identity into the api `ResolvedIdentity` (reused by
/// the restore reconciler for `fromPolicy` source resolution).
pub fn config_identity(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
) -> Result<kopiur_api::common::ResolvedIdentity> {
    // THE shared derivation (#451) — the same call the backup side makes, so a
    // `stream` source resolves `/stream/<fileName>` here instead of the pathless
    // identity the old inline `pvc`/`nfs` derivation produced.
    let source_path = kopiur_api::expand::identity_source_path(config, None)
        .map_err(|e| Error::Validation(e.to_string()))?;
    // Path rule (X-5): none — a pathless resolution stays pathless.
    policy_identity(config, namespace, defaults, source_path.as_deref())
}

/// [`kopiur_api::identity::resolve_policy_identity`] over a whole
/// `SnapshotPolicy` (its name, spec and metadata maps), with the error mapped to
/// [`Error::Validation`]. No path fallback — each caller states its own rule.
fn policy_identity(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
    source_path: Option<&str>,
) -> Result<kopiur_api::common::ResolvedIdentity> {
    kopiur_api::identity::resolve_policy_identity(
        &config.name_any(),
        namespace,
        &config.spec,
        config.metadata.labels.as_ref(),
        config.metadata.annotations.as_ref(),
        defaults,
        source_path,
    )
    .map_err(|e| Error::Validation(e.to_string()))
}

/// [`config_identity`] with the kopia source path chosen by the CALLER (#443).
///
/// This is the restore side of a selector policy. `config_identity` derives the
/// path from `sources.first()`, which for a `pvcSelector` policy has no `pvc` at
/// all — so it resolves a PATHLESS identity, whose kopia filter (`user@host:`)
/// matches every member path and takes the newest of them. Restoring one PVC of
/// a multi-PVC policy could therefore fill it with another PVC's data. The
/// restore reconciler derives the right member path with
/// `kopiur_api::expand::restore_source_path` and passes it here.
///
/// The input shape mirrors the BACKUP side (`snapshot::build::resolve_identity_for`)
/// rather than `config_identity`'s: the derived path goes in as
/// `source_path_override` so the identity kernel uses it VERBATIM instead of
/// re-deriving `/pvc/<name>` from a PVC name, which is exactly what the backup
/// did when it wrote the snapshot. `pvc_name`/`default_source_path` still come
/// from the governing source and are inert whenever a path is supplied.
///
/// CEL cannot be affected: the identity context exposes only
/// `namespace`/`policyName`/`labels`/`annotations`/`cluster`, and the path
/// override is applied after both name renders.
///
/// `source_path: None` reproduces [`config_identity`] exactly — including its
/// tolerance of a zero-source legacy policy — except that a policy which HAS
/// sources but derives no path falls back to `/data`, the same fallback the
/// mover identity takes on the backup side, so the two agree on what such a
/// policy was recorded under.
///
/// **Callers MUST pass the derived path for any policy carrying a `pvcSelector`
/// source.** A selector source has no `pvc`, no `nfs` and no override, so
/// `None` there does NOT reproduce `config_identity`'s pathless identity: it
/// takes the `/data` fallback, a path a selector policy was never recorded
/// under (the backup side always passes a per-member fan-out pin), so every
/// lookup misses. Fail closed on
/// [`kopiur_api::expand::restore_source_path`]'s error instead of calling this
/// with `None` — that is the #443 cross-volume guard, and the fan-out driver
/// does exactly that.
pub fn config_identity_for_path(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
    source_path: Option<&str>,
) -> Result<kopiur_api::common::ResolvedIdentity> {
    // The caller's derived path wins; without one, fall back to THE shared
    // derivation (#451) — which is exactly what `config_identity` resolves, and
    // which yields `/stream/<fileName>` for a stream source.
    let resolved_path = match source_path {
        Some(p) => Some(p.to_string()),
        None => kopiur_api::expand::identity_source_path(config, None)
            .map_err(|e| Error::Validation(e.to_string()))?,
    };
    let mut resolved = policy_identity(config, namespace, defaults, resolved_path.as_deref())?;
    if resolved.source_path.is_none() && !config.spec.sources.is_empty() {
        // Mirrors `resolve_identity_for`'s `/data` fallback: a policy that HAS a
        // source but yields no path was backed up under `/data`, so a restore has
        // to look there. A zero-source legacy policy keeps the pathless
        // identity-only form `config_identity` gives it — turning that into
        // `/data` would break a working restore on upgrade.
        resolved.source_path = Some("/data".to_string());
    }
    Ok(resolved)
}

/// **Pure.** Where `repo` holds the snapshots `config` took of `source_path`: what
/// [`config_identity_for_path`] resolves, as `repo` records it. Restore,
/// verification and the verify gate all look here, which is where
/// `snapshot::build::resolve_identity_for` wrote them.
///
/// Everything handed to kopia or compared with a `Snapshot` row goes through this;
/// [`config_identity_for_path`] alone is only the policy's own name.
pub fn recorded_lookup_for_path(
    config: &SnapshotPolicy,
    namespace: &str,
    repo: &ResolvedRepository,
    source_path: Option<&str>,
) -> Result<RecordedLookup> {
    let defaults = repo.identity_defaults.as_ref();
    let identity = config_identity_for_path(config, namespace, defaults, source_path)?;
    RecordedLookup::for_policy(&repo.route()?, &identity)
        .map_err(|e| Error::Validation(e.to_string()))
}

/// **Pure.** The `status.resolved` mirror body for this pass (#368): the
/// single-repo shape pins its one resolution verbatim (byte-identical wire);
/// the multi shape pins one `repositories` entry per member — the repository
/// as listed plus the identity resolved under ITS `identityDefaults`, which is
/// the admission fork guard's per-repo baseline — and deliberately leaves the
/// top-level `identity` absent (no member is "the" identity).
pub(super) fn resolved_policy_mirror(
    is_multi: bool,
    targets: &[PolicyRepoTarget],
) -> kopiur_api::snapshot_policy::ResolvedPolicy {
    use kopiur_api::snapshot_policy::{ResolvedPolicy, ResolvedPolicyRepository};
    if !is_multi {
        return targets
            .first()
            .map(|t| t.resolved.clone())
            .unwrap_or_default();
    }
    ResolvedPolicy {
        identity: None,
        // Sources resolve purely from the spec (PVC names / path overrides),
        // identically under every repository — mirrored once.
        sources: targets
            .first()
            .map(|t| t.resolved.sources.clone())
            .unwrap_or_default(),
        repositories: targets
            .iter()
            .map(|t| ResolvedPolicyRepository {
                repository: t.rref.clone(),
                identity: t.resolved.identity.clone(),
            })
            .collect(),
    }
}

/// **Pure.** `mirror` with the `stored` entry of every member in `unusable` put back, in
/// spec order. Without it, a fan-out whose one repository is misconfigured for an hour
/// would lose that member's identity baseline, and the admission fork guard with it.
pub(super) fn keep_unresolved_members(
    mut mirror: kopiur_api::snapshot_policy::ResolvedPolicy,
    stored: Option<&kopiur_api::snapshot_policy::ResolvedPolicy>,
    spec_order: &[&RepositoryRef],
    unusable: &[UnusableRepository],
) -> kopiur_api::snapshot_policy::ResolvedPolicy {
    let (Some(stored), false) = (stored, unusable.is_empty()) else {
        return mirror;
    };
    if mirror.repositories.is_empty() {
        mirror.sources = stored.sources.clone();
    }
    let kept = stored
        .repositories
        .iter()
        .filter(|entry| unusable.iter().any(|u| u.rref == entry.repository));
    mirror.repositories.extend(kept.cloned());
    mirror
        .repositories
        .sort_by_key(|entry| spec_order.iter().position(|r| **r == entry.repository));
    mirror
}

/// Resolve the config's identity + per-source paths into a `ResolvedPolicy`
/// status body. Reuses `api::identity::resolve_identity` (tested kernel).
///
/// This is what the policy calls itself, never what a kopia server login records
/// instead: the fork guard compares it with a newly resolved policy, and a
/// selector policy has no single recorded name.
pub(super) fn resolve_config_identity(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
) -> Result<kopiur_api::snapshot_policy::ResolvedPolicy> {
    use kopiur_api::snapshot_policy::{ResolvedPolicy, ResolvedPolicySource};
    // THE shared derivation (#451).
    let source_path = kopiur_api::expand::identity_source_path(config, None)
        .map_err(|e| Error::Validation(e.to_string()))?;
    // Path rule (X-5): none — the `status.resolved.identity` mirror stays pathless.
    let identity = policy_identity(config, namespace, defaults, source_path.as_deref())?;
    // Per-source `status.resolved.sources[]` rows, also through the shared
    // derivation (#451): the mirror a human reads must show the path kopia
    // actually records, `/stream/<fileName>` included — the old inline
    // `override → /pvc/<name> → nfs.path` chain left a stream source's row blank.
    let sources = config
        .spec
        .sources
        .iter()
        .enumerate()
        .map(|(index, s)| ResolvedPolicySource {
            pvc: s.pvc.as_ref().map(|p| format!("{namespace}/{}", p.name)),
            source_path: kopiur_api::expand::source_kopia_path(s, index, namespace),
        })
        .collect();
    Ok(ResolvedPolicy {
        identity: Some(identity),
        sources,
        // Per-target resolution: the multi-repo `repositories` mirror is
        // assembled across targets by `resolved_policy_mirror`, never here.
        repositories: Vec::new(),
    })
}
