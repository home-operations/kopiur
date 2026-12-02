//! Destination-side identity gathering for the `SnapshotReplication`
//! identity-overlap admission check (issue #368).
//!
//! The **decision** — which of these identities the replication's
//! `spec.selection` would also select — is the pure
//! [`kopiur_api::validate::replication_identity_overlap`]. This module is the
//! thin IO in front of it, reusing the identity-collision guard's machinery
//! (`repo_key`, `resolve_policy_identity`, the repository `identityDefaults`
//! lookup) so the two admission features cannot resolve identities
//! differently:
//!
//! 1. list every `SnapshotPolicy` cluster-wide (like
//!    [`crate::identity_collision::check_identity_collision`] — a
//!    `RepositoryRef` is a documented cross-namespace reference, so the
//!    destination's consumers are not confined to any one namespace);
//! 2. keep the policies whose `spec.repository` resolves to the replication's
//!    DESTINATION (`repo_key` equality);
//! 3. resolve each kept policy's kopia identity — its pinned identity for the
//!    destination ([`api::snapshot_policy::pinned_identities_for`], shared with
//!    the controller's runtime backstop) when there is one, else the same live
//!    resolution the collision guard performs — expanded per resolved source
//!    path, so a multi-source (pvcSelector) policy contributes one identity
//!    triple per path.
//!
//! **Best-effort, fail-open**: a failed LIST, an unresolvable identity, or a
//! missing repository degrades to "no identities found" — the overlap check is
//! a footgun guard, not a security boundary, and the runtime condition is the
//! backstop. This mirrors the collision guard's posture exactly.

use kopiur_api as api;

use api::SnapshotPolicy;
use api::common::{IdentityDefaults, RepositoryRef, ResolvedIdentity};
use api::snapshot_policy::{expand_per_source, pinned_identities_for};
use kube::{Api, Client, ResourceExt};

use crate::identity_collision::{cluster_repo_defaults_for, repo_key, resolve_policy_identity};

/// The resolved identities every `SnapshotPolicy` targeting `dest` writes
/// directly (one entry per resolved source path). `cr_namespace` is the
/// admitted `SnapshotReplication`'s own namespace (the ref's effective
/// namespace when it names none). Empty on any IO failure (fail-open — see
/// module doc).
///
/// A policy's pinned identities for the destination come from the shared
/// [`api::snapshot_policy::pinned_identities_for`] (the controller's runtime
/// backstop reads the same pins). Admission alone falls back to a LIVE
/// resolution under the DESTINATION's own `identityDefaults` when nothing is
/// pinned for it yet — e.g. a multi-repo policy that never resolved the
/// destination — which is exactly the per-repo resolution the check needs.
pub async fn dest_policy_identities(
    client: &Client,
    dest: &RepositoryRef,
    cr_namespace: &str,
) -> Vec<ResolvedIdentity> {
    let policies_api: Api<SnapshotPolicy> = Api::all(client.clone());
    let Ok(policies) = policies_api.list(&Default::default()).await else {
        return Vec::new();
    };
    let dest_key = repo_key(dest, cr_namespace);
    // The destination repository's identityDefaults, fetched at most once: every
    // kept policy targets the SAME repository, so one lookup serves them all
    // (and none is needed when every policy carries a pinned resolved identity).
    let mut defaults: Option<Option<IdentityDefaults>> = None;
    let mut out = Vec::new();
    for p in policies {
        let Some(ns) = p.namespace() else { continue };
        // Any-of over every ref the policy names (tolerant iterator): a
        // multi-repo policy writes the destination directly when ANY of its
        // refs resolves to it. Single-repo behavior is unchanged.
        if !api::repository_refs(&p.spec).any(|r| repo_key(r, &ns) == dest_key) {
            continue;
        }
        if let Some(pinned) = pinned_identities_for(&p, dest, &ns, cr_namespace) {
            out.extend(pinned);
            continue;
        }
        let d = match &defaults {
            Some(d) => d.clone(),
            None => {
                let fetched = cluster_repo_defaults_for(client, dest, cr_namespace).await;
                defaults = Some(fetched.clone());
                fetched
            }
        };
        let live = resolve_policy_identity(
            &p.name_any(),
            &ns,
            &p.spec,
            p.metadata.labels.as_ref(),
            p.metadata.annotations.as_ref(),
            d.as_ref(),
        );
        if let Some(base) = live {
            out.extend(expand_per_source(&p, base));
        }
    }
    out
}
