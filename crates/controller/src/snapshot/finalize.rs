//! Finalizing a succeeded run: the terminal `Succeeded` patch and the
//! in-process resolution of the snapshot id/identity the run produced.

use kube::Api;

use kopiur_api::Snapshot;
use kopiur_api::backend::Backend;
use kopiur_api::snapshot::SnapshotPhase;

use crate::context::Context;
use crate::error::Result;
use crate::io;

use super::{
    backup_policy, matches_snapshot_identity, resolve_identity_for, resolve_recipe_cached,
    snapshot_ready_status,
};

/// On a Job's terminal success, pin phase=Succeeded and the resulting kopia
/// snapshot id/identity into status. The controller is the authoritative source
/// of the terminal phase AND (for the filesystem backend) of the snapshot id: it
/// resolves the newest snapshot for the run's identity in-process, so status is
/// complete even when the in-cluster mover cannot PATCH back (best-effort path).
/// The mover still PATCHes stats when it can reach the API server.
pub(super) async fn finalize_succeeded(
    ctx: &Context,
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    namespace: &str,
) -> Result<()> {
    // Best-effort: re-resolve the snapshot id for the filesystem backend. This is
    // only a fallback — the authoritative `status.snapshot.kopiaSnapshotID` is
    // (1) stamped by the mover at create and (2) re-stamped by the pin mover
    // (kopia rewrites the id on pin). This in-process listing needs the repo
    // mounted into the CONTROLLER, which is usually NOT the case; on failure we
    // keep the mover-stamped create id and log the actionable hint.
    let snapshot = resolve_succeeded_snapshot(ctx, backup, namespace).await;
    // Base status carries the kstatus Ready conditions (ADR-0005 §2) so
    // `kubectl wait --for=condition=Ready` works on a Succeeded Snapshot.
    let mut status = snapshot_ready_status(
        backup,
        SnapshotPhase::Succeeded,
        "SnapshotCreated",
        "the kopia snapshot was created",
    );
    match snapshot {
        Ok(Some((id, identity))) => {
            status["snapshot"] = serde_json::json!({
                "kopiaSnapshotID": id,
                "identity": identity,
            });
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                backup = %name,
                error = %e,
                "could not re-read the snapshot id in the controller; keeping the id the mover \
                 recorded (fixes itself on the next pin reconcile)",
            );
        }
    }
    io::patch_status(api, name, status).await?;
    // Terminal transition (guarded by the `phase != Succeeded` check at the call
    // site): count it exactly once. The last-success TIMESTAMP is no longer stamped
    // here — it is the mover-recorded `status.timing.endTime`, surfaced by the
    // store-backed `kopiur_snapshot_last_success_timestamp_seconds` observable gauge.
    ctx.metrics
        .inc_snapshot_completed("succeeded", namespace, backup_policy(backup));
    tracing::info!(backup = %name, "backup Job succeeded; phase=Succeeded");
    Ok(())
}

/// Resolve the newest snapshot matching this backup's identity for the
/// filesystem backend (in-process, ADR §5.4). Returns the snapshot id and a
/// status `identity` JSON body, or `None` when not resolvable in-process.
pub(super) async fn resolve_succeeded_snapshot(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
) -> Result<Option<(String, serde_json::Value)>> {
    let (config, _effective_repo, repo) = resolve_recipe_cached(ctx, backup, namespace).await?;
    let identity = resolve_identity_for(
        &config,
        namespace,
        repo.identity_defaults.as_ref(),
        backup.spec.source.as_ref(),
    )?;
    // Only a bare-path filesystem repo is reachable in-process. Object stores,
    // and a PVC/NFS-backed filesystem whose path exists only inside the mover
    // pod, are skipped BEFORE any Secret read or kopia call (an in-process
    // connect there could resolve an id from the WRONG repository): the
    // mover-stamped id is kept.
    let Some(connect) = in_process_lookup_connect(&repo.backend) else {
        return Ok(None);
    };
    let creds = io::repo_credentials(&repo.encryption);
    let password = io::read_repo_password(&ctx.client, namespace, &creds).await?;
    let client = ctx
        .kopia
        .build([(kopiur_api::creds::KOPIA_PASSWORD_ENV.to_string(), password)]);
    let session = client
        .repository_connect(&connect, kopiur_kopia::CacheTuning::default())
        .await?;
    // Match the snapshot by identity, newest first: source path is
    // necessary but NOT sufficient once two sources share it (the same
    // PVC subpath repeats across namespaces, and, in a shared
    // repository, across clusters) — the recorded username/hostname
    // must match too, or this could resolve to a DIFFERENT source's
    // snapshot.
    let mut list = session.snapshot_list(None).await?;
    list.sort_by_key(|e| std::cmp::Reverse(e.end_time));
    let matched = list
        .into_iter()
        .find(|e| matches_snapshot_identity(e, &identity));
    Ok(matched.map(|e| {
        let id = e.id.clone();
        let body = serde_json::json!({
            "username": e.source.user_name,
            "hostname": e.source.host,
            "sourcePath": e.source.path,
        });
        (id, body)
    }))
}

/// **Pure.** The in-process connect [`resolve_succeeded_snapshot`] may open for
/// `backend`, or `None` when the controller must not connect in-process
/// ([`Backend::in_process_filesystem`]): object stores and volume-backed
/// filesystems resolve nothing, without touching the Secret or kopia.
pub(super) fn in_process_lookup_connect(backend: &Backend) -> Option<kopiur_kopia::ConnectSpec> {
    backend
        .in_process_filesystem()
        .map(|fs| kopiur_kopia::ConnectSpec::Filesystem {
            path: fs.path.clone().into(),
        })
}
