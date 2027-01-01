//! A direct restore's mover Job NAME and its REJECTION (#887): which name the
//! Job goes by (bounded, with the pre-#887 name adopted when in flight), and
//! the terminal `Failed` write when the apiserver refuses the Job for a field
//! of its own. Every other rejection is non-terminal and surfaced by
//! [`io::surface_child_rejection`].

use super::*;

/// The name of this direct restore's mover Job (#887): the pre-#887 legacy
/// name (the Restore's own, for a 58-63-char name) when a Job by that name is
/// still in flight, so it is adopted — tracked, retried and deleted under its
/// own name — never duplicated; else the bounded current name
/// ([`crate::naming::restore_job_names`]). Resolved once per pass and threaded
/// into every create/observe/retry/delete, so they cannot disagree.
pub(super) async fn direct_restore_job_name(
    ctx: &Context,
    namespace: &str,
    restore: &str,
) -> Result<String> {
    io::job_name_in_use(
        &ctx.client,
        namespace,
        crate::naming::restore_job_names(restore),
    )
    .await
}

/// Whether a failed restore mover launch is FINAL (#887): the apiserver
/// rejected the mover `Job` itself AND listed field-validation causes, i.e.
/// the Job this Restore's spec builds is invalid and always will be (the
/// reported case: a name or label value over the limit). **Pure.**
///
/// Not final, so left to the structural retry and
/// [`io::surface_child_rejection`]:
/// - a `422` with no causes: an admission policy (ValidatingAdmissionPolicy,
///   webhook) denied the Job, and an admin can change the policy;
/// - a rejected object launched WITH the Job (its RoleBinding, credentials
///   Secret, cache PVC): the usual cause is an existing object with an
///   immutable field, which deleting that object clears;
/// - every error that is not a rejection at all.
pub(super) fn restore_job_rejection_is_final(err: &Error) -> bool {
    match err {
        Error::ChildRejected { kind, source, .. } => {
            io::RejectedChild::of_kind(kind) == io::RejectedChild::MoverJob
                && io::has_field_causes(source)
        }
        Error::Kube(_)
        | Error::Kopia(_)
        | Error::Validation(_)
        | Error::Route(_)
        | Error::RepositoryParked(_)
        | Error::ServerRepositoryRefused(_)
        | Error::SnapshotCleanupBlocked { .. }
        | Error::MissingDependency(_)
        | Error::MissingCaBundle(_)
        | Error::BlockedOnGrant(_)
        | Error::MissingRecordedIdentity(_)
        | Error::MissingSourcePvc(_)
        | Error::InheritSourceMissing(_)
        | Error::Serialization(_)
        | Error::BuildJob(_)
        | Error::CatalogExpiryIncomplete { .. }
        | Error::InvalidSchedule(_)
        | Error::Invariant(_)
        | Error::WebhookSetup(_)
        | Error::WebhookCert(_) => false,
    }
}

/// The "how to fix it" half of a final mover-Job rejection.
const MOVER_JOB_REJECTED_FIX: &str = "Fix: correct the field the API server names. The Job is \
     built from this Restore's spec and its repository's `moverDefaults`; if the field is a \
     name, recreate the Restore with a shorter one (`kubectl kopiur restore --name`, at most 57 \
     characters). Then delete this Restore";

/// Record a FINAL rejection of the restore mover Job (#887, see
/// [`restore_job_rejection_is_final`]): `Failed` (so `Stalled=True`) with
/// reason `MoverJobRejected`, the apiserver's answer and the fix in the
/// message, and a Warning Event. Written once: a Restore already `Failed` only
/// requeues. Terminal by design — [`direct_retry_eligibility`] never re-runs
/// it — and the slow requeue is just the steady heartbeat.
pub(super) async fn mover_job_rejected(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    phase: Option<&RestorePhase>,
    err: &Error,
) -> Result<Action> {
    let requeue = Action::requeue(std::time::Duration::from_secs(600));
    // Exhaustive: a new phase must decide whether a rejection rewrites it.
    match phase {
        Some(RestorePhase::Failed) => return Ok(requeue),
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => {}
    }
    let message = mover_job_rejected_message(err);
    tracing::warn!(restore = %name, error = %err, "the API server rejected the restore mover Job");
    // Live conditions base, like every terminal write here: this pass may
    // already have patched launch-time conditions. Gone: nothing to record.
    // A failed re-read is returned, never papered over with the pass-start
    // copy: the patch replaces the whole conditions array, so building it on
    // a stale one would erase what this pass already wrote.
    let Some(live) = api.get_opt(name).await? else {
        return Ok(requeue);
    };
    let reason = crate::consts::MOVER_JOB_REJECTED_REASON;
    io::patch_status(
        api,
        name,
        restore_ready_status(&live, RestorePhase::Failed, reason, &message),
    )
    .await?;
    io::publish_warning_event(
        ctx,
        restore,
        reason,
        crate::consts::RECREATE_RESTORE_ACTION,
        &message,
    )
    .await;
    Ok(requeue)
}

/// The `Ready=False`/`Stalled=True` message for a finally rejected restore
/// mover Job: what (the apiserver refused it, and it will not be retried), why
/// (the apiserver's own words, carried by `err`), and the fix. **Pure.**
pub(super) fn mover_job_rejected_message(err: &Error) -> String {
    format!(
        "the restore mover Job could not be created and this restore will not be retried: \
         {err}. {MOVER_JOB_REJECTED_FIX}"
    )
}
