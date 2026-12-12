//! A Job under this `Maintenance`'s deterministic slot/request name that this
//! `Maintenance` does not own (see [`super::owned_by_maintenance`]): make the
//! block it causes visible instead of silently waiting.

use crate::consts::{DELETE_FOREIGN_JOB_ACTION, FOREIGN_MAINTENANCE_JOB_REASON};
use crate::context::Context;
use crate::error::Result;
use crate::io;
use kopiur_api::Maintenance;
use kube::{Api, ResourceExt};

use super::patch_condition_if_changed;

/// **Pure.** The actionable message for a foreign Job blocking `what` (the
/// cron slot or the manual request).
pub(super) fn foreign_job_message(namespace: &str, job_name: &str, what: &str) -> String {
    format!(
        "Job {namespace}/{job_name} has this Maintenance's {what} name but is not owned by it \
         (no or a different Maintenance ownerReference): most likely left behind by a deleted \
         Maintenance of the same name (e.g. `kubectl delete --cascade=orphan`). The {what} \
         waits until that Job is gone; it is never read for this Maintenance's outcome. Fix: \
         kubectl -n {namespace} delete job {job_name}"
    )
}

/// Surface a foreign Job blocking `what`: an info log every pass, and —
/// transition-gated on `LeaseOwned=False`/[`FOREIGN_MAINTENANCE_JOB_REASON`]
/// ([`patch_condition_if_changed`] reports whether it wrote) — one Warning
/// Event naming the Job and the fix, so a long block never spams Events.
pub(super) async fn report_foreign_job(
    ctx: &Context,
    api: &Api<Maintenance>,
    maint: &Maintenance,
    job_name: &str,
    what: &str,
) -> Result<()> {
    let name = maint.name_any();
    let namespace = maint.namespace().unwrap_or_default();
    let message = foreign_job_message(&namespace, job_name, what);
    tracing::info!(maintenance = %name, namespace = %namespace, job = %job_name, "{message}");
    let reason = FOREIGN_MAINTENANCE_JOB_REASON;
    if patch_condition_if_changed(api, &name, maint, "False", reason, &message).await? {
        io::publish_warning_event(ctx, maint, reason, DELETE_FOREIGN_JOB_ACTION, &message).await;
    }
    Ok(())
}
