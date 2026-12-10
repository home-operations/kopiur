//! The verification FOLD for the live-policy pass: what this reconcile is
//! entitled to say about verification status ([`VerifyFold`]) — the
//! entry-keyed fold of the verify movers' stamps into the (repository x member)
//! grid — and the `kopiur_snapshot_verified` gauge read off it.

use kopiur_api::SnapshotPolicy;
use kopiur_api::common::RepositoryRef;

#[cfg(doc)]
use super::status::final_status_body;
use crate::context::Context;

/// What this reconcile is entitled to SAY about verification status.
///
/// The three arms were ONE `Option` before, and collapsing the middle one into
/// `None` was a data-integrity bug with two faces (review F2 + S1): a
/// `pvcSelector` that matched nothing produced no members, which read as "this
/// policy has no member dimension", so [`final_status_body`] nulled
/// `verificationStamps` WHOLESALE while never naming `lastVerified` — and
/// RFC 7386 treats an omitted key as a no-op. The claim survived; the evidence
/// under it did not. One relabelled app, or one reconcile of watch lag, and
/// every member's stamp was gone: `verify_cell_anchor` then found nothing,
/// `tier_after(None)` anchored a year in the past, `due_tier` preferred DEEP
/// for EVERY member, and a 4-PVC policy at `deep.capacity: 500Gi` ran four
/// sequential full scratch restores for volumes verified yesterday.
pub(super) enum VerifyFold {
    /// No verification grid: one repository, and no member dimension. The
    /// mover stamps the flat `status.lastVerified` directly and the multi-only
    /// surfaces can be retired (a multi→single spec edit).
    Flat,
    /// `spec.verification` IS configured and the policy's `pvcSelector`
    /// matched NO `PersistentVolumeClaim`: the reconcile has no verification
    /// observation to fold and **makes no verification status decision at
    /// all** — no `lastVerified`, no `verification`, no stamp prune.
    ///
    /// The residual error is deliberate and is the safe one: a member that was
    /// genuinely removed keeps an inert stamp until the selector matches
    /// something again, at which point `stamp_key_live` prunes it as usual. An
    /// orphan stamp can never make a missing member look verified — the fold
    /// only ever LOOKS UP the keys of CURRENT members, so an extra key is read
    /// by nobody — whereas deleting a live one costs hours of backend egress
    /// and erases the `kopiur_snapshot_verified` series that staleness
    /// alerting fires on. A frozen `lastVerified` also keeps AGEING, so it
    /// trips that same alert; a cleared one is silent. Nothing is quietly
    /// claimed here either: the caller logs a `WARN` naming the selector.
    Undecided,
    /// The (repository x member) grid: a repository dimension, a member
    /// dimension, or both.
    Grid(MultiVerification),
}

impl VerifyFold {
    /// The grid, when this pass has one. [`VerifyFold::Undecided`] is
    /// deliberately NOT a grid: every consumer that folds or prunes must see
    /// "no decision", not "an empty grid".
    pub(super) fn grid(&self) -> Option<&MultiVerification> {
        match self {
            VerifyFold::Grid(mv) => Some(mv),
            VerifyFold::Flat | VerifyFold::Undecided => None,
        }
    }
}

/// The entry-keyed verification fold inputs + result: the CURRENT stamp grid
/// (repositories x members) and the folded state. Extracted so
/// `reconcile_inner` only gains a call (complexity ratchet).
pub(super) struct MultiVerification {
    /// `(normalized ref, stamp-key repository segment)` per current repo, spec
    /// order. A single-repository policy carries exactly one pair whose segment
    /// is the EMPTY string — the repo-agnostic segment its `#<member_tag>` stamp
    /// keys use.
    pub(super) current_repos: Vec<(RepositoryRef, String)>,
    /// The current member tags (#456), empty when the policy does not fan out.
    pub(super) members: Vec<String>,
    /// Whether to publish the per-repo `status.verification` Vec. `true` only
    /// for a genuinely multi-repository policy: a single-repo fan-out has no
    /// per-repository dimension to surface, and inventing a one-entry Vec for
    /// it would change a status wire nobody asked to change.
    pub(super) publish_entries: bool,
    pub(super) folded: crate::verification::FoldedVerification,
}

/// See [`VerifyFold`] and [`MultiVerification`].
pub(super) fn fold_multi_verification(
    config: &SnapshotPolicy,
    is_multi: bool,
    repo_targets: &[&RepositoryRef],
    verify_members: &[crate::verification::VerifyMember],
    namespace: &str,
) -> VerifyFold {
    // Configured, but nothing matched: make NO verification status decision
    // this pass. Checked BEFORE everything else because it is invisible
    // downstream — an empty member list is indistinguishable from "no member
    // dimension" in the single-repo branch, and in the multi-repo branch it
    // makes `member_keys` empty so the prune deletes every `#<tag>` stamp
    // there is. `run_verify_steps` already has this guard; `final_status_body`
    // runs FIRST and did not. See [`VerifyFold::Undecided`].
    if config.spec.verification.is_some() && verify_members.is_empty() {
        return VerifyFold::Undecided;
    }
    let members: Vec<String> = verify_members
        .iter()
        .filter_map(|m| m.member_tag.clone())
        .collect();
    // Stamps-map mode: a repository dimension, a member dimension, or both.
    if !is_multi && members.is_empty() {
        return VerifyFold::Flat;
    }
    let current_repos: Vec<(RepositoryRef, String)> = match is_multi {
        true => repo_targets
            .iter()
            .map(|r| {
                (
                    kopiur_api::common::normalized_repository_ref(r, namespace),
                    kopiur_api::common::repo_key(r, namespace),
                )
            })
            .collect(),
        false => repo_targets
            .iter()
            .take(1)
            .map(|r| {
                (
                    kopiur_api::common::normalized_repository_ref(r, namespace),
                    String::new(),
                )
            })
            .collect(),
    };
    if current_repos.is_empty() {
        return VerifyFold::Flat;
    }
    let existing_entries = config
        .status
        .as_ref()
        .map(|s| s.verification.clone())
        .unwrap_or_default();
    let stamps = config
        .status
        .as_ref()
        .map(|s| s.verification_stamps.clone())
        .unwrap_or_default();
    let folded = crate::verification::fold_verification(
        &current_repos,
        &existing_entries,
        &stamps,
        &members,
        namespace,
    );
    VerifyFold::Grid(MultiVerification {
        current_repos,
        members,
        publish_entries: is_multi,
        folded,
    })
}

/// §4: surface the most recent successful verify as a gauge for staleness
/// alerting (mirrors kopiur_snapshot_last_success_timestamp_seconds). The mover
/// stamps `status.lastVerified` on a successful quick/deep verify (single-repo);
/// for multi the folded MIN across current repos is the honest fleet-wide age.
/// No-op until a first verify lands.
/// `Flat` reads the value the mover stamped directly; `Undecided` made no
/// decision, so the gauge keeps reporting the last real verification and
/// AGES — which is exactly what staleness alerting fires on. Clearing it
/// instead would delete the series and make "nothing is being verified"
/// unalertable (review S1).
///
/// The value is recorded against the policy's UID and exported only while
/// that policy is in the SnapshotPolicy store
/// (`metrics/observers/policy_status.rs`), so deleting the policy removes the
/// series rather than leaving it to fire staleness alerts until a restart.
pub(super) fn record_verified_gauge(
    ctx: &Context,
    config: &SnapshotPolicy,
    folded: &VerifyFold,
    namespace: &str,
    name: &str,
) {
    let flat_verified = match folded {
        VerifyFold::Grid(f) => f.folded.flat.clone(),
        VerifyFold::Flat | VerifyFold::Undecided => {
            config.status.as_ref().and_then(|s| s.last_verified.clone())
        }
    };
    if let Some(ts) = flat_verified.as_deref().and_then(super::rfc3339_unix_secs) {
        let uid = config.metadata.uid.as_deref().unwrap_or_default();
        ctx.metrics.set_snapshot_verified(namespace, name, uid, ts);
    }
}
