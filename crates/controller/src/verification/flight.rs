//! Single-flight: which in-flight verify Jobs block a (tier, member) cell, and the
//! label selector + LIST that finds them.

use crate::consts::{
    COMPONENT_LABEL, VERIFY_COMPONENT, VERIFY_INSTANCE_LABEL, VERIFY_MEMBER_LABEL,
    VERIFY_REPO_LABEL,
};
use crate::error::Result;
use crate::io::{self};
use crate::snapshot::job_terminal_state;
use k8s_openapi::api::batch::v1::Job;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use super::VerifyTierKind;

/// **Pure.** The verification tier an existing verify Job runs, read off its
/// per-slot name.
///
/// Every shape [`verify_job_name`](super::verify_job_name) has ever produced ends in
/// `-vfy-<q|d>[-<r6>][-m<m6>]-<unix>`, and nothing after the marker contains
/// another `-vfy-`, so the LAST occurrence is authoritative even for a policy
/// whose own name contains the marker. Derived from the name rather than a new
/// label precisely so it works on Jobs already in flight across an upgrade.
///
/// `None` = "cannot tell", which callers treat as blocking. There is no tier
/// label to add retroactively, so an unreadable name must never be assumed
/// harmless.
pub(super) fn job_tier(job: &Job) -> Option<VerifyTierKind> {
    let (_, tail) = job.metadata.name.as_deref()?.rsplit_once("-vfy-")?;
    if tail.starts_with("q-") {
        Some(VerifyTierKind::Quick)
    } else if tail.starts_with("d-") {
        Some(VerifyTierKind::Deep)
    } else {
        None
    }
}

/// **Pure.** Whether one existing verify Job holds the single-flight slot of
/// the cell described by (`tier`, `member_tag`).
///
/// This is the client-side half of the #456 upgrade guard. The LIST selector
/// deliberately omits [`VERIFY_MEMBER_LABEL`] (see [`verify_flight_selector`]),
/// so the filtering happens here:
///
/// * a Job with **no** member label, or whose name yields no tier, blocks
///   EVERY cell. That is a Job minted by an operator that predates this
///   design — for the deep tier, letting N fresh members start beside it would
///   mean N+1 concurrent scratch restores;
/// * **quick** is per-member: only the same member's Job holds the slot, so
///   sibling quick members run concurrently. While not fanning out
///   (`member_tag: None`) any labelled Job blocks, which is conservative and
///   transient;
/// * **deep** is sequential across members, but only against other DEEP Jobs.
///   Blocking it on any in-flight QUICK Job (as the first cut did) starves the
///   drill on a wide policy: with N members and a tight quick cron the chance
///   that some quick Job is running at deep-due time scales with N, and a
///   held deep also suppresses that member's own quick (`due_tier` prefers
///   deep). The sequencing property that matters — at most one deep scratch
///   restore per (policy, repository), across reconciles and operator
///   restarts, not merely within one pass — is preserved.
pub(super) fn job_blocks_cell(job: &Job, tier: VerifyTierKind, member_tag: Option<&str>) -> bool {
    match (job.labels().get(VERIFY_MEMBER_LABEL), job_tier(job)) {
        (None, _) | (_, None) => true,
        (Some(theirs), Some(job_tier)) => match tier {
            VerifyTierKind::Quick => member_tag.is_none_or(|mine| mine == theirs),
            VerifyTierKind::Deep => job_tier == VerifyTierKind::Deep,
        },
    }
}

/// **Pure.** The single-flight LIST selector for one (policy, repository)
/// scope.
///
/// It **must never** contain [`VERIFY_MEMBER_LABEL`]: a Job minted by an
/// operator predating that label would stop matching, and the reconciler would
/// spawn one fresh Job per member alongside it — for the deep tier, N+1
/// concurrent scratch restores. The member (and tier) narrowing happens
/// client-side in [`job_blocks_cell`]. Extracted as a pure function so that
/// invariant is actually asserted
/// ([`tests::the_flight_selector_never_narrows_by_member`]) rather than left to
/// a reviewer noticing a one-line change.
pub(super) fn verify_flight_selector(policy_name: &str, repo6: Option<&str>) -> String {
    // `label_value`: what `spawn::verify_job_labels` stamps (#887).
    let mut selector = format!(
        "{COMPONENT_LABEL}={VERIFY_COMPONENT},{}",
        kopiur_api::naming::name_label_selector(VERIFY_INSTANCE_LABEL, policy_name)
    );
    if let Some(r6) = repo6 {
        selector.push_str(&format!(",{VERIFY_REPO_LABEL}={r6}"));
    }
    selector
}

/// Whether any non-terminal verify Job holds this cell's single-flight slot.
///
/// `repo6` (a multi-repo policy's per-repo run) narrows the LIST by
/// [`VERIFY_REPO_LABEL`] so the gate is per (policy, repository) — repo A's
/// in-flight verify must not block repo B's. The single-repo shape (`None`)
/// keeps the policy-wide selector, which also matches in-flight Jobs from
/// older operators that predate the repo label.
///
/// `tier` and `member_tag` narrow further, but **client-side only**
/// ([`job_blocks_cell`]): adding either to the LIST would make a legacy
/// unlabelled Job invisible and spawn N new Jobs alongside it.
pub(super) async fn has_active_verify_job(
    job_api: &Api<Job>,
    owner: (&io::RepoJobSite, &str),
    policy_name: &str,
    repo6: Option<&str>,
    tier: VerifyTierKind,
    member_tag: Option<&str>,
) -> Result<bool> {
    let (site, uid) = owner;
    let jobs = job_api
        .list(&ListParams::default().labels(&verify_flight_selector(policy_name, repo6)))
        .await?;
    // The selector is by policy NAME. In the operator namespace it also matches
    // the central Jobs of same-named policies from other namespaces, which must
    // not hold this policy's slot.
    Ok(jobs.items.iter().any(|j| {
        !site.is_foreign(&j.metadata, io::is_policys(&j.metadata, uid))
            && job_terminal_state(j).is_none()
            && job_blocks_cell(j, tier, member_tag)
    }))
}
