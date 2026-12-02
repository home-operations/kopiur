//! Pure resolvers over a `Snapshot`: the repository it belongs to and the
//! mover configuration a backup run uses.

use super::{Snapshot, SnapshotSpec};
use crate::common::{MoverSpec, RepositoryRef};

/// Derive the repository a `Snapshot` belongs to, in fixed precedence order:
///
/// 1. `status.resolved.repository` — the run-time pin every *produced*
///    snapshot records (controller-written, authoritative);
/// 2. `spec.repository` — the mint-time pin a multi-repo policy fan-out child
///    or a `SnapshotReplication` copy CR carries (present before any status
///    has been written, and the only pin such a CR is guaranteed to have);
/// 3. the `Repository`/`ClusterRepository` controller `ownerReference` a
///    *discovered* snapshot carries (it has neither block).
///
/// Pure. Shared by the `Restore` reconciler (`spec.repository` derivation for
/// `snapshotRef`) and the `kubectl kopiur` browse data-plane, so the
/// derivation rule cannot fork.
pub fn repository_ref_for(snap: &Snapshot) -> Option<RepositoryRef> {
    use crate::common::RepositoryKind;
    if let Some(rref) = snap
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.clone())
    {
        return Some(rref);
    }
    if let Some(rref) = snap.spec.repository.clone() {
        return Some(rref);
    }
    let owners = snap
        .metadata
        .owner_references
        .as_deref()
        .unwrap_or_default();
    owners.iter().find_map(|o| {
        if o.api_version != crate::consts::API_VERSION {
            return None;
        }
        let kind = RepositoryKind::from_kind_str(&o.kind)?;
        Some(RepositoryRef {
            kind,
            name: o.name.clone(),
            // Absent = resolved relative to the Snapshot's own namespace.
            namespace: None,
        })
    })
}

/// The mover configuration a backup run actually uses: `Snapshot.spec.mover`
/// merged over the recipe's `SnapshotPolicy.spec.mover` (#464).
///
/// **Pure**, so the controller, the admission webhook and the CLI all read one
/// answer — the layer order can never fork between them. The repository's
/// `moverDefaults` is NOT folded in here: it enters underneath this result in
/// [`resolve_mover`](crate::common::resolve_mover), which every consumer already
/// calls, giving the full ladder
/// `hardened ⊂ moverDefaults ⊂ inherited ⊂ policy.mover ⊂ snapshot.mover`.
/// [`MoverSpec::merge_over`]'s context merge is associative, so pre-folding the
/// top two layers here is identical to a flat merge of all five.
///
/// `None` only when neither layer sets a mover at all, so a Snapshot that carries
/// none resolves byte-identically to the pre-feature behavior.
pub fn effective_backup_mover(
    snapshot: &SnapshotSpec,
    policy: &crate::snapshot_policy::SnapshotPolicySpec,
) -> Option<MoverSpec> {
    match (snapshot.mover.as_ref(), policy.mover.as_ref()) {
        (None, base) => base.cloned(),
        (Some(over), base) => Some(over.merge_over(base)),
    }
}

/// THE repository a policy-child `Snapshot` runs against, resolved from the
/// mint-time pin + the referenced policy's repository set. **Pure.** This is
/// the single decision every launch/deletion/pin/preflight path shares, so
/// multi-repo pin semantics cannot fork between consumers.
///
/// The rule, in order:
///
/// 1. **No `policyRef`** — this is NOT a policy child (a `SnapshotReplication`
///    copy CR, or a discovered row): the `policy` argument is not this row's
///    recipe and is ignored; the row's own derivation
///    ([`repository_ref_for`]: status pin → spec pin → owner ref) answers, or
///    [`SnapshotError::SnapshotRepositoryUnresolvable`](crate::error::SnapshotError::SnapshotRepositoryUnresolvable) when it has none.
/// 2. **Pin present** (`spec.repository`) — the pin wins, but it must still be
///    a member of the policy's CURRENT repository set (compared by normalized
///    [`repo_key`](crate::common::repo_key) against `policy_ns`); a pin the
///    recipe no longer lists is the terminal
///    [`SnapshotError::SnapshotPinNotInPolicy`](crate::error::SnapshotError::SnapshotPinNotInPolicy) ("the recipe was edited out
///    from under this Snapshot's pin"), never a silent re-target.
/// 3. **No pin, single-repo policy** — the policy's one `spec.repository`,
///    verbatim (byte-identical to the pre-multi-repo behavior).
/// 4. **No pin, multi-repo policy** —
///    [`SnapshotError::MultiRepoSnapshotUnpinned`](crate::error::SnapshotError::MultiRepoSnapshotUnpinned): the controller-side
///    backstop of the admission rule; repository #1 is never guessed.
///
/// A malformed policy (neither/both repository shapes) surfaces as its
/// [`PolicyError::PolicyRepositoryExactlyOne`](crate::error::PolicyError::PolicyRepositoryExactlyOne).
pub fn effective_repository_ref(
    snap: &Snapshot,
    policy: &crate::snapshot_policy::SnapshotPolicySpec,
    policy_ns: &str,
) -> Result<RepositoryRef, crate::error::ValidationError> {
    use crate::common::repo_key;
    use crate::snapshot_policy::{PolicyRepositories, policy_repositories};
    use kube::ResourceExt;

    if snap.spec.policy_ref.is_none() {
        return repository_ref_for(snap).ok_or_else(|| {
            crate::error::SnapshotError::SnapshotRepositoryUnresolvable {
                snapshot: snap.name_any(),
            }
            .into()
        });
    }
    let repos = policy_repositories(policy)?;
    if let Some(pin) = snap.spec.repository.as_ref() {
        // The pin was stamped NORMALIZED at mint, so keying it against the
        // policy's namespace is stable; the members normalize against the same
        // namespace the policy resolves them in.
        let pin_key = repo_key(pin, policy_ns);
        let members: Vec<&RepositoryRef> = match repos {
            PolicyRepositories::Single(r) => vec![r],
            PolicyRepositories::Multi(rs) => rs.iter().collect(),
        };
        return match members.iter().find(|m| repo_key(m, policy_ns) == pin_key) {
            Some(_) => Ok(pin.clone()),
            None => Err(crate::error::SnapshotError::SnapshotPinNotInPolicy {
                pin: pin_key,
                policy: snap
                    .spec
                    .policy_ref
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
                valid: members
                    .iter()
                    .map(|m| repo_key(m, policy_ns))
                    .collect::<Vec<_>>()
                    .join(", "),
            }
            .into()),
        };
    }
    match repos {
        PolicyRepositories::Single(r) => Ok(r.clone()),
        PolicyRepositories::Multi(_) => {
            Err(crate::error::SnapshotError::MultiRepoSnapshotUnpinned {
                policy: snap
                    .spec
                    .policy_ref
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
            }
            .into())
        }
    }
}
