//! The restore mover's repository and run identity: the repository it connects
//! to (behind the CA-bundle gate), the stream-exec opt-in, and the
//! ServiceAccount it runs as.

use super::*;

/// Resolve the repository for the restore Job. A missing `tls.caBundleRef`
/// ConfigMap surfaces as the structural CredentialsAvailable gate
/// (MISSING_CA_BUNDLE_GATE): the retry is transient, but a ConfigMap nobody
/// creates never self-heals, and the park at `Pending` must be visible to
/// doctor (#359).
pub(super) async fn resolve_repository(l: &Launch<'_>) -> Result<ResolvedRepository> {
    match resolve_restore_repository(l.ctx, l.restore, l.namespace).await {
        Ok(repo) => Ok(repo),
        Err(Error::MissingCaBundle(msg)) => {
            park_pending_on_gate(
                l,
                &stored_conditions(l.restore),
                &kopiur_api::gates::MISSING_CA_BUNDLE_GATE,
                &msg,
            )
            .await?;
            io::publish_missing_ca_bundle_event(l.ctx, l.restore, &msg).await;
            Err(Error::MissingCaBundle(msg))
        }
        Err(e) => Err(e),
    }
}

/// The restore mover Job runs in this (workload) namespace: resolve its run
/// identity here — the user's workload-identity SA (preflighted + bound to the
/// mover role) or the minted mover SA. A problem surfaces as a clear condition
/// + Event (ADR §4.12).
///
/// A stream destination execs into a workload pod, so it needs the dedicated
/// exec-capable identity AND the namespace opt-in — same reasoning, same
/// annotation, as the backup side.
pub(super) async fn ensure_run_identity(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
) -> Result<io::MoverRunIdentity> {
    let uses_stream = matches!(l.dispatch.destination, RestoreDestination::Stream(_));
    refuse_unpermitted_stream(l, uses_stream).await?;
    match mint_run_identity(l, repo, uses_stream).await {
        Ok(identity) => Ok(identity),
        Err(Error::MissingDependency(msg)) => {
            park_pending_on_gate(
                l,
                &stored_conditions(l.restore),
                &kopiur_api::gates::MISSING_SERVICE_ACCOUNT_GATE,
                &msg,
            )
            .await?;
            io::publish_missing_sa_event(l.ctx, l.restore, &msg).await;
            Err(Error::MissingDependency(msg))
        }
        Err(e) => Err(e),
    }
}

/// The stream-exec gate: a stream destination is refused unless its namespace
/// opted in. `Ok(())` for a PVC destination, or a permitted stream.
async fn refuse_unpermitted_stream(l: &Launch<'_>, uses_stream: bool) -> Result<()> {
    let (ctx, restore, name, namespace) = (l.ctx, l.restore, l.name, l.namespace);
    // EXHAUSTIVE over the three-state opt-in — see the SnapshotPolicy gate for
    // why "not annotated" and "not allowed to look" must not be one `bool`.
    let stream_refusal = match uses_stream {
        false => None,
        true => io::stream_exec_refusal(
            io::namespace_stream_exec_opt_in(&ctx.client, namespace).await?,
            "Restore",
            name,
            namespace,
            &io::stream_mover_name(&ctx.mover_clusterrole),
        ),
    };
    let Some(msg) = stream_refusal else {
        return Ok(());
    };
    let conditions = io::upsert_gate(
        &stored_conditions(restore),
        &kopiur_api::gates::STREAM_EXEC_GATE,
        &msg,
        restore.metadata.generation,
    );
    // Guarded like the privileged gate: the message is stable across retries,
    // so only a real transition should emit the Event.
    let current = serde_json::to_value(&restore.status).ok();
    let wrote = io::patch_status_if_changed(
        l.api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    if wrote {
        io::publish_warning_event(
            ctx,
            restore,
            kopiur_api::consts::STREAM_EXEC_NOT_PERMITTED_REASON,
            crate::consts::ALLOW_STREAM_EXEC_ACTION,
            &msg,
        )
        .await;
    }
    // `BlockedOnGrant`, NOT `Ok(MoverOutcome::Running { created: false })`
    // (#451). That `Ok` was actively harmful, not merely imprecise: the
    // caller treats a `Running` outcome as "the mover is progressing" and
    // OVERWRITES the `Pending` phase this gate just wrote with `Restoring`,
    // so a permission refusal was reported to the user as a restore in
    // flight — indefinitely, since no Job exists to ever finish. The
    // identically-shaped privileged gate below already returned
    // `BlockedOnGrant`; this is the same error for the same reason.
    Err(Error::BlockedOnGrant(msg))
}

/// Mint (or preflight) the identity the mover runs as, by site and destination.
async fn mint_run_identity(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    uses_stream: bool,
) -> Result<io::MoverRunIdentity> {
    let (ctx, namespace) = (l.ctx, l.namespace);
    match (&l.dispatch.site, uses_stream) {
        // A central mover runs in the operator namespace and reports to the
        // Restore here, so its identity spans both. (Only a populator restore
        // is ever central, and it never streams.)
        (io::RestoreSite::Central { namespace: central }, _) => {
            io::ensure_central_mover_identity(
                &ctx.client,
                central,
                namespace,
                &[&repo.backend],
                &ctx.mover_clusterrole,
            )
            .await
        }
        (io::RestoreSite::InNamespace, true) => {
            io::ensure_stream_mover_identity(
                &ctx.client,
                namespace,
                &[&repo.backend],
                &ctx.mover_clusterrole,
                ctx.mover_role_kind.as_str(),
            )
            .await
        }
        (io::RestoreSite::InNamespace, false) => {
            io::ensure_mover_identity(
                &ctx.client,
                namespace,
                &[&repo.backend],
                ctx.mover_service_account.as_deref(),
                ctx.mover_role_kind.as_str(),
                &ctx.mover_clusterrole,
            )
            .await
        }
    }
}
