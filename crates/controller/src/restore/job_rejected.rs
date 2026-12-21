//! A direct restore's mover Job NAME and its REJECTION (#887): which name the
//! Job goes by (bounded, with the pre-#887 name adopted when in flight), and
//! the terminal `Failed`/`MoverJobRejected` write when the apiserver refuses it.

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

/// Record a rejected restore mover Job (#887): `Failed` with reason
/// [`MOVER_JOB_REJECTED_REASON`] (so `Stalled=True`), the apiserver's answer in
/// the message, and a Warning Event. Written once: a Restore already `Failed`
/// only requeues. Terminal by design — [`direct_retry_eligibility`] never
/// re-runs a `MoverJobRejected` restore — and the slow requeue is just the
/// steady heartbeat.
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
    let Some(live) = io::live_conditions_source(api, name, restore).await else {
        return Ok(requeue);
    };
    io::patch_status(
        api,
        name,
        restore_ready_status(
            &live,
            RestorePhase::Failed,
            crate::consts::MOVER_JOB_REJECTED_REASON,
            &message,
        ),
    )
    .await?;
    io::publish_warning_event(
        ctx,
        restore,
        crate::consts::MOVER_JOB_REJECTED_REASON,
        crate::consts::RECREATE_RESTORE_ACTION,
        &message,
    )
    .await;
    Ok(requeue)
}

/// The `Ready=False`/`Stalled=True` message for a rejected restore mover Job:
/// what (the apiserver refused it), why (its own words, carried by `err`), and
/// the fix (a shorter Restore name, recreated). **Pure.**
pub(super) fn mover_job_rejected_message(err: &Error) -> String {
    format!(
        "the restore mover could not be created and this restore will not be retried: {err}. \
         For a Restore, recreate it with a shorter name (`kubectl kopiur restore --name`, at \
         most 57 characters), then delete this one"
    )
}
