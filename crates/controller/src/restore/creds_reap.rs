//! Terminal-phase reaping of a `Restore`'s projected mover credential Secrets.

use super::*;

/// What one attempt to reclaim a Restore's projected credential copy found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CredsReap {
    /// Nothing is left to reclaim (already stamped, never projected here, or
    /// reclaimed and stamped just now).
    Done,
    /// A mover Job of this Restore can still load the copy. The owned-Job watch
    /// brings the reconcile back when it finishes.
    JobsLive,
    /// A copy may remain that could not be removed (403 or an API error). Not
    /// stamped, so a later pass tries again; the sweep is the backstop.
    Unsettled,
}

/// Reclaim this Restore's projected credential copy (`<restore>-restore-creds-N`)
/// once no mover Job of the Restore can still load it, and stamp
/// `status.cleanup.credsReapedAt` so the check is not repeated.
///
/// The Restore peer of the Snapshot reconciler's `reap_backup_creds_once`
/// (#240). The difference is that a Restore launches again: once per claiming
/// PVC for a populator, and after a repository-outage retry. So the stamp is
/// cleared at the projection site in [`run_restore_mover`], before each Job is
/// created.
///
/// The copy is `envFrom`-loaded with `optional: false`, and a Job retries its
/// pod under `backoffLimit`, so removing it under a Job that is not terminal
/// would strand the replacement pod in `CreateContainerConfigError`. Hence the
/// gate on every Job this Restore owns.
pub(super) async fn reap_restore_creds_once(ctx: &Context, restore: &Restore) -> Result<CredsReap> {
    let status = restore.status.as_ref();
    if restore.metadata.deletion_timestamp.is_some()
        || creds_reaped(status)
        || !creds_reap_worth_trying(restore)
    {
        return Ok(CredsReap::Done);
    }
    // A central restore never projects: its mover loads the Secret from the
    // operator namespace.
    match io::RestoreSite::pinned(status) {
        io::RestoreSite::InNamespace => {}
        io::RestoreSite::Central { .. } => return Ok(CredsReap::Done),
    }
    let (Some(namespace), Some(uid)) = (restore.namespace(), restore.uid()) else {
        return Ok(CredsReap::Done);
    };
    let name = restore.name_any();
    let job_api: Api<k8s_openapi::api::batch::v1::Job> =
        Api::namespaced(ctx.client.clone(), &namespace);
    let jobs = job_api
        .list(&kube::api::ListParams::default().labels(&format!(
            "{}={}",
            crate::consts::MANAGED_BY_LABEL,
            crate::consts::MANAGED_BY_VALUE
        )))
        .await?
        .items;
    if !restore_jobs_all_finished(&jobs, &uid) {
        return Ok(CredsReap::JobsLive);
    }
    let secrets: Api<k8s_openapi::api::core::v1::Secret> =
        Api::namespaced(ctx.client.clone(), &namespace);
    let outcome = io::reap_projection(
        &secrets,
        &io::CredsPrefix::restore(&name),
        &uid,
        &namespace,
        "run finished",
    )
    .await;
    if !outcome.settled {
        return Ok(CredsReap::Unsettled);
    }
    if outcome.deleted > 0 {
        ctx.metrics
            .inc_creds_secrets_reaped("terminal", outcome.deleted as u64);
    }
    // Stamped even when nothing was projected, so a Restore that never used
    // projection is checked once, not on every reconcile.
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), &namespace);
    io::patch_status(
        &api,
        &name,
        serde_json::json!({ "cleanup": { "credsReapedAt": chrono::Utc::now().to_rfc3339() } }),
    )
    .await?;
    Ok(CredsReap::Done)
}
