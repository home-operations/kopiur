//! A direct restore's mover Job NAME and its REJECTION (#887): which name the
//! Job goes by (bounded, with the pre-#887 name adopted when in flight), and
//! the terminal `Failed` write when the apiserver refuses the Job or an object
//! launched with it — with a reason and fix specific to WHICH object.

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

/// Which object of a restore mover launch the apiserver refused (#887). Each
/// gets its own reason and fix: only the Job itself is named after the
/// `Restore`, so only it may say "use a shorter name".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RejectedLaunchObject {
    /// The mover `Job`: built from the Restore's name and spec.
    MoverJob,
    /// The mover's `ServiceAccount`/`Role`/`RoleBinding`: an object of that
    /// name already exists with an immutable field (`roleRef`) we cannot set.
    MoverIdentity,
    /// A credentials `Secret` or work-spec `ConfigMap` the mover loads.
    MoverInputs,
    /// The kopia cache `PersistentVolumeClaim` (`spec.mover.cache`).
    CacheClaim,
    /// Any other kind (reported generically, with the apiserver's words).
    Other,
}

impl RejectedLaunchObject {
    /// Classify the rejected object's `kind` (as carried by
    /// [`Error::ChildRejected`]). **Pure.**
    pub(super) fn of_kind(kind: &str) -> Self {
        match kind {
            "Job" => Self::MoverJob,
            "ServiceAccount" | "Role" | "RoleBinding" => Self::MoverIdentity,
            "Secret" | "ConfigMap" => Self::MoverInputs,
            "PersistentVolumeClaim" => Self::CacheClaim,
            _ => Self::Other,
        }
    }

    /// The `Ready` condition reason. Both are final for
    /// [`direct_retry_eligibility`].
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::MoverJob => crate::consts::MOVER_JOB_REJECTED_REASON,
            Self::MoverIdentity | Self::MoverInputs | Self::CacheClaim | Self::Other => {
                crate::consts::MOVER_LAUNCH_REJECTED_REASON
            }
        }
    }

    /// The "how to fix it" half of the message.
    fn fix(self) -> &'static str {
        match self {
            Self::MoverJob => {
                "Fix: correct the field the API server names. The Job is built from this \
                 Restore's spec and its repository's `moverDefaults`; if the field is a name, \
                 recreate the Restore with a shorter one (`kubectl kopiur restore --name`, at \
                 most 57 characters). Then delete this Restore"
            }
            Self::MoverIdentity => {
                "Fix: an object of that name already exists in the namespace with a field \
                 Kubernetes will not let kopiur change (a RoleBinding's `roleRef` is immutable). \
                 Delete that object so kopiur can recreate it, then recreate this Restore"
            }
            Self::MoverInputs => {
                "Fix: the mover's credentials Secret or work spec was refused, usually for size. \
                 Check the repository's credential Secrets and this Restore's `selection`, then \
                 recreate this Restore"
            }
            Self::CacheClaim => {
                "Fix: correct `spec.mover.cache` (or the repository's `moverDefaults.cache`), for \
                 example its capacity or storage class, then recreate this Restore"
            }
            Self::Other => {
                "Fix: correct the field the API server names, then recreate this Restore. If \
                 nothing in the spec explains it, report it as a kopiur bug"
            }
        }
    }
}

/// Record a rejected restore mover launch (#887): `Failed` (so `Stalled=True`)
/// with `rejected`'s reason, the apiserver's answer and `rejected`'s fix in the
/// message, and a Warning Event. Written once: a Restore already `Failed` only
/// requeues. Terminal by design — [`direct_retry_eligibility`] never re-runs
/// either reason — and the slow requeue is just the steady heartbeat.
pub(super) async fn mover_job_rejected(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    phase: Option<&RestorePhase>,
    rejected: RejectedLaunchObject,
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
    let message = mover_job_rejected_message(rejected, err);
    tracing::warn!(restore = %name, error = %err, ?rejected, "the API server rejected the restore mover launch");
    // Live conditions base, like every terminal write here: this pass may
    // already have patched launch-time conditions. Gone: nothing to record.
    let Some(live) = io::live_conditions_source(api, name, restore).await else {
        return Ok(requeue);
    };
    io::patch_status(
        api,
        name,
        restore_ready_status(&live, RestorePhase::Failed, rejected.reason(), &message),
    )
    .await?;
    io::publish_warning_event(
        ctx,
        restore,
        rejected.reason(),
        crate::consts::RECREATE_RESTORE_ACTION,
        &message,
    )
    .await;
    Ok(requeue)
}

/// The `Ready=False`/`Stalled=True` message for a rejected restore mover
/// launch: what (the apiserver refused it, and it will not be retried), why
/// (the apiserver's own words, carried by `err`), and `rejected`'s fix. **Pure.**
pub(super) fn mover_job_rejected_message(rejected: RejectedLaunchObject, err: &Error) -> String {
    format!(
        "the restore mover could not be launched and this restore will not be retried: {err}. {}",
        rejected.fix()
    )
}
