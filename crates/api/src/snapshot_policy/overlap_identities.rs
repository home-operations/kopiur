//! The kopia identities a `SnapshotPolicy` writes DIRECTLY to one repository, as
//! pinned in its `status.resolved` — the destination-side input of the
//! `SnapshotReplication` identity-overlap check (issue #368). One home so the
//! admission webhook and the controller's runtime backstop read a policy's pins
//! the same way (they had drifted: the controller ignored multi-repo policies).
//!
//! The pins say what a policy calls itself, and so do the paths they are crossed
//! with. That is also what kopia records in a replication's destination, because a
//! repository behind a kopia server is refused there. Anything comparing these with
//! snapshots of such a repository has to map them first
//! ([`crate::identity::RecordedLookup::for_policy`]).

use crate::common::{RepositoryRef, ResolvedIdentity, repo_key};

use super::SnapshotPolicy;

/// The identities `policy` (in `policy_ns`) writes to the repository `dest`
/// (resolved relative to `dest_ns`, the consuming CR's namespace), from its
/// pinned `status.resolved`: the `status.resolved.repositories[]` entry whose
/// repository resolves to `dest` (a multi-repo policy pins per-repo identities
/// and leaves the top-level one `None`), else the top-level
/// `status.resolved.identity` (the single-repo shape) — crossed with every
/// resolved source path ([`expand_per_source`]).
///
/// `None` when nothing is pinned for `dest`. The caller decides what that
/// means: the webhook falls back to a live resolution; the controller counts
/// nothing (a policy that never resolved has written nothing yet).
pub fn pinned_identities_for(
    policy: &SnapshotPolicy,
    dest: &RepositoryRef,
    policy_ns: &str,
    dest_ns: &str,
) -> Option<Vec<ResolvedIdentity>> {
    let resolved = policy.status.as_ref()?.resolved.as_ref()?;
    let dest_key = repo_key(dest, dest_ns);
    let base = resolved
        .repositories
        .iter()
        .find(|e| repo_key(&e.repository, policy_ns) == dest_key)
        .and_then(|e| e.identity.clone())
        .or_else(|| resolved.identity.clone())?;
    Some(expand_per_source(policy, base))
}

/// Expand one policy's base identity across its resolved source paths: a
/// multi-source (pvcSelector-expanded) policy snapshots one path per source under
/// the same `username@hostname`, so the overlap check must see every
/// `(username, hostname, path)` triple, not just the first. A source with no
/// resolved path keeps the base identity's own path; with no resolved sources at
/// all the base identity is returned as-is.
pub fn expand_per_source(policy: &SnapshotPolicy, base: ResolvedIdentity) -> Vec<ResolvedIdentity> {
    let resolved_paths: Vec<Option<String>> = policy
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .map(|r| r.sources.iter().map(|s| s.source_path.clone()).collect())
        .unwrap_or_default();
    if resolved_paths.is_empty() {
        return vec![base];
    }
    resolved_paths
        .into_iter()
        .map(|path| ResolvedIdentity {
            username: base.username.clone(),
            hostname: base.hostname.clone(),
            source_path: path.or_else(|| base.source_path.clone()),
        })
        .collect()
}
