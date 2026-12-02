//! The identity-overlap runtime check (issue #368, plan A7): does a destination
//! `SnapshotPolicy` write to the identities this replication copies, and the
//! `IdentityOverlap` condition the verdict writes.

use crate::context::Context;
use crate::error::Result;
use crate::replication_run::ExtraCondition;
use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::snapshot_policy::pinned_identities_for;
use kopiur_api::snapshot_replication::IdentityMatcher;
use kopiur_api::{SnapshotPolicy, SnapshotReplication, validate};
use kube::api::ListParams;
use kube::{Api, ResourceExt};

/// Condition reporting the runtime identity-overlap check: `True` when a
/// destination-side `SnapshotPolicy` writes directly under an identity this
/// replication's selection would also copy into (replicated copies and direct
/// backups would interleave in one kopia identity's history). Warn-only unless
/// `pruning: mirrorSource` — that combination is the data-loss hazard the
/// reconcile STALLS on instead ([`REPLICATION_IDENTITY_OVERLAP_REASON`]).
const IDENTITY_OVERLAP_CONDITION: &str = "IdentityOverlap";

/// `reason` for [`IDENTITY_OVERLAP_CONDITION`] = `True`.
const IDENTITY_OVERLAP_REASON: &str = "DestinationPolicyIdentityOverlap";

/// `reason` for [`IDENTITY_OVERLAP_CONDITION`] = `False` (the consistent state).
const NO_IDENTITY_OVERLAP_REASON: &str = "NoOverlap";

/// `Ready`-stalled reason when `pruning: mirrorSource` meets an overlap — the
/// run is SKIPPED until the selection or the destination policy changes.
pub(super) const REPLICATION_IDENTITY_OVERLAP_REASON: &str = "ReplicationIdentityOverlap";

// --- identity-overlap runtime check (issue #368, plan A7) --------------------

/// The runtime identity-overlap verdict. Pure so the decision is unit-tested;
/// the shared matching kernel is
/// [`kopiur_api::validate::replication_identity_overlap`] — the SAME function
/// the admission webhook evaluates, so what admission warned about and what the
/// reconcile stalls on cannot fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlapVerdict {
    /// No destination-side policy identity is selected by this replication.
    None,
    /// Overlap exists; the run proceeds with a warning condition.
    Warn {
        /// The overlapping identities (`username@hostname:path`), sorted.
        identities: Vec<String>,
    },
    /// Overlap exists AND `pruning: mirrorSource` — the run is skipped
    /// (`Ready` stalled) until the conflict is resolved.
    Stall {
        /// The overlapping identities (`username@hostname:path`), sorted.
        identities: Vec<String>,
    },
}

/// **Pure.** Evaluate the overlap between this replication's selection and the
/// destination-side policies' resolved identities, escalating to
/// [`OverlapVerdict::Stall`] under `pruning: mirrorSource` (the data-loss
/// combination: a bulk source-side vanish would cascade into identities the
/// destination does not merely mirror).
pub fn overlap_verdict(
    include: &[IdentityMatcher],
    exclude: &[IdentityMatcher],
    dest_policy_identities: &[kopiur_api::common::ResolvedIdentity],
    mirror_source: bool,
) -> OverlapVerdict {
    let identities =
        validate::replication_identity_overlap(include, exclude, dest_policy_identities);
    match (identities.is_empty(), mirror_source) {
        (true, _) => OverlapVerdict::None,
        (false, true) => OverlapVerdict::Stall { identities },
        (false, false) => OverlapVerdict::Warn { identities },
    }
}

/// **Pure.** The kopia identities the destination-side `policies` write
/// directly to `dest_ref` (resolved relative to `srepl_ns`): every policy that
/// targets the destination ([`policy_targets_destination`]) contributes its
/// pinned identities for it via the shared
/// [`kopiur_api::snapshot_policy::pinned_identities_for`] — the per-repo entry
/// of a multi-repo policy, else the single-repo top-level identity — crossed
/// with its resolved source paths. Unlike admission there is NO live fallback:
/// a policy with nothing pinned for the destination has never resolved it, so
/// there is nothing on the destination to collide with yet.
pub fn destination_policy_identities(
    policies: &[SnapshotPolicy],
    dest_ref: &RepositoryRef,
    srepl_ns: &str,
) -> Vec<kopiur_api::common::ResolvedIdentity> {
    policies
        .iter()
        .filter(|p| policy_targets_destination(p, dest_ref, srepl_ns))
        .flat_map(|p| {
            let policy_ns = p.namespace().unwrap_or_default();
            pinned_identities_for(p, dest_ref, &policy_ns, srepl_ns).unwrap_or_default()
        })
        .collect()
}

/// **Pure.** Whether a `SnapshotPolicy`'s `spec.repository` targets this
/// replication's destination repository (borrowing the same ref matchers the
/// watch mappers use, so "targets" cannot mean two different things).
pub(crate) fn policy_targets_destination(
    policy: &SnapshotPolicy,
    dest_ref: &RepositoryRef,
    srepl_ns: &str,
) -> bool {
    // Any-of over every ref the policy names (tolerant iterator): a
    // multi-repo policy targets the destination when ANY ref matches.
    match dest_ref.kind {
        RepositoryKind::Repository => {
            let repo_ns = dest_ref.namespace.as_deref().unwrap_or(srepl_ns);
            kopiur_api::repository_refs(&policy.spec).any(|r| {
                crate::watch::ref_targets_repository(
                    r,
                    policy.namespace().as_deref(),
                    repo_ns,
                    &dest_ref.name,
                )
            })
        }
        RepositoryKind::ClusterRepository => kopiur_api::repository_refs(&policy.spec)
            .any(|r| crate::watch::ref_targets_cluster(r, &dest_ref.name)),
    }
}

/// List the destination-side policies and evaluate the overlap verdict. One
/// scope-appropriate LIST per pass — policies referencing the destination may
/// live in any namespace (cross-namespace refs are legal), so this cannot be a
/// single-namespace list in cluster scope.
pub(super) async fn destination_identity_overlap(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<OverlapVerdict> {
    let api: Api<SnapshotPolicy> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let policies = api.list(&ListParams::default()).await?;
    let identities =
        destination_policy_identities(&policies.items, &repl.spec.destination_ref, namespace);
    let (include, exclude) = repl.spec.selection_matchers();
    Ok(overlap_verdict(
        include,
        exclude,
        &identities,
        repl.spec.mirrors_source(),
    ))
}

/// A capped, deterministic identity list for condition messages.
pub(super) fn identity_sample(identities: &[String]) -> String {
    const CAP: usize = 5;
    let mut out = identities
        .iter()
        .take(CAP)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if identities.len() > CAP {
        out.push_str(&format!(" (+{} more)", identities.len() - CAP));
    }
    out
}

// --- status writer ------------------------------------------------------------

/// The `IdentityOverlap` condition a verdict writes, riding the same patch as
/// `Ready`. Exhaustive over [`OverlapVerdict`].
pub(super) fn overlap_condition(v: &OverlapVerdict) -> ExtraCondition {
    let (status, reason, message) = match v {
        OverlapVerdict::None => (
            "False",
            NO_IDENTITY_OVERLAP_REASON,
            "no destination SnapshotPolicy writes to the selected identities".to_string(),
        ),
        OverlapVerdict::Warn { identities } | OverlapVerdict::Stall { identities } => (
            "True",
            IDENTITY_OVERLAP_REASON,
            format!(
                "a destination SnapshotPolicy also writes to identities this replication \
                 copies ({}), so the two will mix in one history. Fix: narrow \
                 spec.selection or change the destination policy's identity",
                identity_sample(identities)
            ),
        ),
    };
    let type_ = IDENTITY_OVERLAP_CONDITION;
    ExtraCondition {
        type_,
        status,
        reason,
        message,
    }
}
