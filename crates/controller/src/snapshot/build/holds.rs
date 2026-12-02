//! The actionable messages and the repository-availability hold the reconcile
//! core surfaces before (or instead of) a launch.

use crate::io::{self};

/// Actionable message for a backup refused because its repository is `ReadOnly`
/// (§11): what / why / how-to-fix. Pure so the text is unit-asserted.
pub(in crate::snapshot) fn readonly_backup_message(repo_name: &str) -> String {
    format!(
        "refusing to back up: repository `{repo_name}` is `mode: ReadOnly`. Fix: set the \
         repository's `spec.mode: ReadWrite`, or use a different repository."
    )
}

/// Message for a backup held in `Pending` because its repository is not `Ready`
/// (backend unreachable). Pure so the text is unit-asserted.
pub(in crate::snapshot) fn repository_not_ready_message(repo_name: &str) -> String {
    format!(
        "waiting for repository `{repo_name}` to be `Ready` (backend unreachable); the backup \
         starts once it reconnects."
    )
}

/// **Pure.** What holds a backup's FIRST launch behind its repository's
/// availability (#689): `None` = dispatch; `Some((reason, message))` = park
/// the Snapshot `Pending` with that reason. Exhaustive over
/// [`io::RepositoryAvailability`] so a suspended repository can never fall
/// through to a launch, and never borrows the not-Ready wording.
pub(in crate::snapshot) fn repository_launch_hold(
    availability: io::RepositoryAvailability,
    repo_ref: &kopiur_api::common::RepositoryRef,
    namespace: &str,
) -> Option<(&'static str, String)> {
    match availability {
        io::RepositoryAvailability::Available => None,
        io::RepositoryAvailability::NotReady => Some((
            crate::consts::REPOSITORY_NOT_READY_REASON,
            repository_not_ready_message(&repo_ref.name),
        )),
        io::RepositoryAvailability::Suspended => Some((
            crate::consts::REPOSITORY_SUSPENDED_REASON,
            io::repository_suspended_message(repo_ref, namespace),
        )),
    }
}

/// Actionable failure message for a mover pod wedged in a non-starting state past the
/// grace window — what failed, why, and how to fix it (the what/why/fix rule).
pub(crate) fn wedged_pod_message(reason: &str, detail: &str, grace_seconds: i64) -> String {
    format!(
        "mover pod stuck ({reason}) for over {grace_seconds}s: {detail}. Common causes: a \
         securityContext the namespace's Pod Security policy rejects, a missing image, or an \
         unschedulable volume. Fix: correct the mover securityContext or image (or the \
         namespace policy) and re-run; the wait is spec.failurePolicy.podStartupDeadlineSeconds."
    )
}

// The mover imagePullPolicy decision moved to
// `crate::config::effective_mover_pull_policy` (pure, unit-tested there);
// reconcilers reach it via `ctx.mover_pull_policy()`.
