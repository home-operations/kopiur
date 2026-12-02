//! Identity FORK guards: refusing an edit that would silently re-identify an
//! already-snapshotted policy or repository unless it is acknowledged.

use crate::common::IdentityDefaults;
use crate::error::{IdentityError, ValidationError};
use crate::snapshot_policy::{SnapshotPolicySpec, Source};
use std::collections::BTreeMap;

/// Pure decision for the fork-on-edit guard on a `username@hostname` change. Returns
/// `Some(IdentityWouldFork)` iff the policy has snapshot history, the change was not
/// acknowledged, and the resolved identity actually differs. The webhook does the IO
/// (read the old object's pinned identity + history, resolve the new identity) and
/// calls this.
///
/// ```
/// use kopiur_api::validate::detect_identity_fork;
///
/// // History + a real change + no ack → fork.
/// assert!(detect_identity_fork("pg@billing", "pg@payments", true, false).is_some());
/// // No history yet (e.g. typo fixed before the first backup) → allowed.
/// assert!(detect_identity_fork("pg@billing", "pg@payments", false, false).is_none());
/// // Acknowledged → allowed.
/// assert!(detect_identity_fork("pg@billing", "pg@payments", true, true).is_none());
/// // No actual change → allowed.
/// assert!(detect_identity_fork("pg@billing", "pg@billing", true, false).is_none());
/// ```
pub fn detect_identity_fork(
    old_identity: &str,
    new_identity: &str,
    has_history: bool,
    acknowledged: bool,
) -> Option<ValidationError> {
    (has_history && !acknowledged && old_identity != new_identity).then(|| {
        ValidationError::Identity(IdentityError::IdentityWouldFork {
            old: old_identity.to_string(),
            new: new_identity.to_string(),
        })
    })
}

/// The per-repository generalization of [`detect_identity_fork`] for
/// multi-repository policies (plan B5). The unit of identity is the
/// `(repo_key, identity-under-that-repo's-identityDefaults)` pair, so:
///
/// - `old_baselines` maps each repo_key the OLD object had a resolved identity
///   for (from `status.resolved.repositories`, with the top-level identity as
///   the single-repo fallback) to its `username@hostname`;
/// - `new_identities` maps each repo_key of the NEW spec's repository set to
///   the freshly-resolved `username@hostname` under that repository's defaults;
/// - the edit **forks** iff any repo_key present in BOTH maps resolves
///   differently (the error names that repository). An ADDED repository (in
///   `new` only) has no history to orphan — no fork. A REMOVED repository (in
///   `old` only) is not a fork either (the caller surfaces it as a warning).
///
/// ```
/// use std::collections::BTreeMap;
/// use kopiur_api::error::{IdentityError, ValidationError};
/// use kopiur_api::validate::detect_identity_fork_multi;
///
/// let old: BTreeMap<String, String> = [
///     ("Repository/billing/a".to_string(), "pg@east".to_string()),
///     ("Repository/billing/b".to_string(), "pg@west".to_string()),
/// ].into();
/// let mut new = old.clone();
///
/// // Unchanged → allowed.
/// assert!(detect_identity_fork_multi(&old, &new, true, false).is_none());
///
/// // Repo b re-resolves differently → fork naming b.
/// new.insert("Repository/billing/b".to_string(), "pg@flipped".to_string());
/// assert!(matches!(
///     detect_identity_fork_multi(&old, &new, true, false),
///     Some(ValidationError::Identity(IdentityError::IdentityWouldForkInRepository { repo, .. }))
///         if repo == "Repository/billing/b"
/// ));
/// // No history / acknowledged → allowed.
/// assert!(detect_identity_fork_multi(&old, &new, false, false).is_none());
/// assert!(detect_identity_fork_multi(&old, &new, true, true).is_none());
///
/// // An ADDED repository (no old baseline) never forks.
/// new = old.clone();
/// new.insert("ClusterRepository/offsite".to_string(), "pg@east".to_string());
/// assert!(detect_identity_fork_multi(&old, &new, true, false).is_none());
/// ```
pub fn detect_identity_fork_multi(
    old_baselines: &BTreeMap<String, String>,
    new_identities: &BTreeMap<String, String>,
    has_history: bool,
    acknowledged: bool,
) -> Option<ValidationError> {
    if !has_history || acknowledged {
        return None;
    }
    new_identities.iter().find_map(|(repo_key, new_uh)| {
        old_baselines
            .get(repo_key)
            .filter(|old_uh| *old_uh != new_uh)
            .map(|old_uh| {
                ValidationError::Identity(IdentityError::IdentityWouldForkInRepository {
                    repo: repo_key.clone(),
                    old: old_uh.clone(),
                    new: new_uh.clone(),
                })
            })
    })
}

/// The `(pvcName, effectivePath)` kopia would record for a PVC-addressed source: an
/// explicit `sourcePathOverride`, else the `/pvc/<name>` default (mirrors
/// [`crate::resolve_identity`]). `None` for non-PVC sources (selector/NFS), which the
/// path-fork guard does not reason about — their data identity is the selection/export
/// itself, not an editable per-source path.
fn pvc_source_effective_path(source: &Source) -> Option<(String, String)> {
    let name = source.pvc.as_ref()?.name.clone();
    let path = source
        .source_path_override
        .clone()
        .unwrap_or_else(|| format!("/pvc/{name}"));
    Some((name, path))
}

/// The `sourcePathStrategy` a **selector** source resolves to, keyed by a stable
/// identifier for that source.
///
/// Selector sources have no PVC name to key on and their matched set changes
/// over time, so they are keyed by position. That is exactly right for this
/// guard: the question is "did source #N's path SHAPE change", not "which PVCs
/// does it match today".
///
/// This exists because flipping `PvcName` → `PvcNamespacedName` rewrites every
/// member's kopia path (`/pvc/x` → `/pvc/ns/x`), which re-identifies the source
/// and orphans every manifest it has taken — precisely what this guard is for,
/// and precisely what it did not cover while the selector was unimplemented.
fn selector_source_strategies(spec: &SnapshotPolicySpec) -> BTreeMap<usize, &'static str> {
    spec.sources
        .iter()
        .enumerate()
        .filter(|(_, s)| s.pvc_selector.is_some())
        .map(|(i, s)| {
            let label = match s
                .source_path_strategy
                .unwrap_or(crate::snapshot_policy::SourcePathStrategy::PvcName)
            {
                crate::snapshot_policy::SourcePathStrategy::PvcName => "/pvc/<name>",
                crate::snapshot_policy::SourcePathStrategy::PvcNamespacedName => {
                    "/pvc/<namespace>/<name>"
                }
            };
            (i, label)
        })
        .collect()
}

/// The kopia path each `stream` source records, keyed by position.
///
/// Keyed by INDEX, like [`selector_source_strategies`] and for the same reason: a
/// stream source has no PVC name to key on. Unlike a selector, though, its path
/// is not a shape — it IS the identity: a `stream` source records
/// `/stream/<fileName>` (or its `sourcePathOverride`), and renaming `fileName`
/// rewrites that path, re-identifying the source and orphaning every manifest it
/// has ever taken. That is precisely the fork this guard exists to catch, and it
/// was uncovered while `stream` was new: `pvc_source_effective_path` returns
/// `None` for a source with no `pvc`, so a `fileName` rename passed admission
/// silently and the next backup started a fresh history under the new path while
/// the old one aged out under retention.
///
/// Routed through [`crate::expand::source_kopia_path`] — the one derivation every
/// identity site uses — so the guard keys on exactly the string the backup
/// records. The namespace it takes is inert for a stream source (it only shapes a
/// PVC path), hence the empty argument.
fn stream_source_paths(spec: &SnapshotPolicySpec) -> BTreeMap<usize, String> {
    spec.sources
        .iter()
        .enumerate()
        .filter(|(_, s)| s.stream.is_some())
        .filter_map(|(i, s)| crate::expand::source_kopia_path(s, i, "").map(|p| (i, p)))
        .collect()
}

/// The kopia path EVERY source records, keyed by position — regardless of kind.
///
/// The backstop arm. The other two key on things that only exist within a kind
/// (a PVC name, a stream `fileName`), so a source that CHANGES KIND at a fixed
/// index slipped past both: `stream → pvc` at index 0 rewrites the recorded path
/// from `/stream/dump.sql` to `/pvc/data`, but the PVC arm finds no old entry
/// under the new name and `stream_source_paths(new)` is empty, so neither fires.
/// That is the orphan-every-manifest outcome this guard exists for, reached by
/// the most obvious edit a user could make.
///
/// Keyed by INDEX because index is what `Snapshot.spec.source.sourceIndex` pins:
/// the child at index 0 would start backing up something else. That also means
/// REORDERING two plain `pvc:` sources trips this arm, which is correct for the
/// same reason (and for a selector-free policy only `sources[0]` is ever backed
/// up, so the reorder genuinely changes what is captured). The
/// `allow-identity-change` ack releases it like any other fork.
///
/// A source with no derivable path (a selector, whose path is per-member)
/// contributes nothing here; the strategy arm covers those.
fn source_paths_by_index(spec: &SnapshotPolicySpec) -> BTreeMap<usize, String> {
    spec.sources
        .iter()
        .enumerate()
        .filter_map(|(i, s)| crate::expand::source_kopia_path(s, i, "").map(|p| (i, p)))
        .collect()
}

/// Pure decision for the fork-on-edit guard on a per-source path change. A PVC's kopia
/// source path is part of its identity, so changing `sourcePathOverride` on a PVC that
/// already has history orphans that PVC's snapshots exactly as a username/hostname
/// change would. Sources are matched across the edit by PVC name (paths are never
/// CEL-driven, so an old-vs-new spec diff is complete); selector/NFS sources are out of
/// scope. Returns the first offending change.
pub fn detect_source_path_fork(
    old: &SnapshotPolicySpec,
    new: &SnapshotPolicySpec,
    has_history: bool,
    acknowledged: bool,
) -> Option<ValidationError> {
    if !has_history || acknowledged {
        return None;
    }
    let old_paths: BTreeMap<String, String> = old
        .sources
        .iter()
        .filter_map(pvc_source_effective_path)
        .collect();
    for source in &new.sources {
        if let Some((name, new_path)) = pvc_source_effective_path(source)
            && let Some(old_path) = old_paths.get(&name)
            && *old_path != new_path
        {
            return Some(ValidationError::Identity(
                IdentityError::IdentityWouldFork {
                    old: old_path.clone(),
                    new: new_path,
                },
            ));
        }
    }
    // Same guard for selector sources: a `sourcePathStrategy` flip rewrites
    // every matched PVC's kopia path at once, so it forks harder than any
    // single `sourcePathOverride` edit could.
    let old_strategies = selector_source_strategies(old);
    for (index, new_shape) in selector_source_strategies(new) {
        if let Some(old_shape) = old_strategies.get(&index)
            && *old_shape != new_shape
        {
            return Some(
                IdentityError::IdentityWouldFork {
                    old: (*old_shape).to_string(),
                    new: new_shape.to_string(),
                }
                .into(),
            );
        }
    }
    // And for `stream` sources, where the path IS the identity: renaming
    // `fileName` (or setting/changing `sourcePathOverride`) moves the source from
    // `/stream/<old>` to `/stream/<new>`, so the next backup starts a fresh
    // history while the old one silently ages out under retention. Keyed by
    // position because a stream source has no PVC name to match across the edit.
    let old_streams = stream_source_paths(old);
    for (index, new_path) in stream_source_paths(new) {
        if let Some(old_path) = old_streams.get(&index)
            && *old_path != new_path
        {
            return Some(ValidationError::Identity(
                IdentityError::IdentityWouldFork {
                    old: old_path.clone(),
                    new: new_path,
                },
            ));
        }
    }
    // Backstop: ANY source kind, keyed by position. Catches a source that changed
    // KIND at a fixed index (`stream → pvc`, `pvc → nfs`, ...), which the two
    // kind-specific arms above structurally cannot see. Runs LAST so the
    // kind-specific arms keep producing their better-targeted messages — this one
    // only fires for the cases they missed. See [`source_paths_by_index`].
    let old_by_index = source_paths_by_index(old);
    for (index, new_path) in source_paths_by_index(new) {
        if let Some(old_path) = old_by_index.get(&index)
            && *old_path != new_path
        {
            return Some(ValidationError::Identity(
                IdentityError::IdentityWouldFork {
                    old: old_path.clone(),
                    new: new_path,
                },
            ));
        }
    }
    None
}

// --- Repository identityDefaults edit guard (fleet-wide silent re-identification) ---

/// Pure decision for the repository `identityDefaults`-edit guard. An edit to a
/// `Repository`/`ClusterRepository`'s `identityDefaults` (`cluster`,
/// `hostnameExpr`, or `usernameExpr`) changes what every consumer
/// `SnapshotPolicy` relying on those defaults resolves to — silently, with no
/// per-policy edit to acknowledge it (unlike [`detect_identity_fork`], which
/// guards a policy's own edit). Returns
/// `Some(`[`IdentityError::RepositoryIdentityWouldFork`](crate::error::IdentityError::RepositoryIdentityWouldFork)`)` iff
/// `identityDefaults` actually changed, at least one consumer has snapshot
/// history, and the change is not acknowledged. The webhook does the IO (list
/// consumer `SnapshotPolicy`s, read the ack annotation) and calls this.
///
/// ```
/// use kopiur_api::common::IdentityDefaults;
/// use kopiur_api::validate::detect_repository_identity_change;
///
/// let old = IdentityDefaults { cluster: Some("east".into()), ..Default::default() };
/// let new = IdentityDefaults { cluster: Some("west".into()), ..Default::default() };
/// let consumers = ["billing/pg".to_string()];
///
/// // Change + a consumer with history + no ack → rejected, naming the consumer.
/// assert!(detect_repository_identity_change(Some(&old), Some(&new), false, &consumers).is_some());
/// // No consumers with history → nothing to orphan → allowed.
/// assert!(detect_repository_identity_change(Some(&old), Some(&new), false, &[]).is_none());
/// // Acknowledged → allowed.
/// assert!(detect_repository_identity_change(Some(&old), Some(&new), true, &consumers).is_none());
/// // No actual change → allowed.
/// assert!(detect_repository_identity_change(Some(&old), Some(&old), false, &consumers).is_none());
/// ```
pub fn detect_repository_identity_change(
    old: Option<&IdentityDefaults>,
    new: Option<&IdentityDefaults>,
    acknowledged: bool,
    consumers_with_history: &[String],
) -> Option<ValidationError> {
    if acknowledged || consumers_with_history.is_empty() || old == new {
        return None;
    }
    Some(
        IdentityError::RepositoryIdentityWouldFork {
            consumers: consumers_with_history.to_vec(),
        }
        .into(),
    )
}
