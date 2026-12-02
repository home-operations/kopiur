//! The mover's run identity: the stream-exec opt-in gate, then the
//! ServiceAccount the mover Job runs as on its site.

use kube::{Resource, ResourceExt};

use kopiur_api::SnapshotPolicy;

use kopiur_mover::workspec::MoverWorkSpec;

use crate::error::{Error, Result};
use crate::io;

use super::{Admitted, Pass, existing_conditions, work_spec_uses_stream};

/// Resolve the identity the mover Job runs as.
pub(super) async fn prepare_mover_identity(
    pass: &Pass<'_>,
    admitted: &Admitted,
    work_spec: &MoverWorkSpec,
) -> Result<io::MoverRunIdentity> {
    // The mover Job runs in THIS (workload) namespace, where the operator SA does
    // not exist. Resolve its run identity here — the user's workload-identity SA
    // (preflighted + bound to the mover role) or the minted mover SA — then verify
    // the credential Secret(s) the mover loads via envFrom are present. Either
    // problem surfaces as a clear `CredentialsAvailable=False` condition + Warning
    // Event and a requeue, instead of launching a Job that hangs (ADR §4.12).
    // Does this run exec into a workload pod? A stream source needs `pods/exec`,
    // which lives on a DEDICATED role + ServiceAccount so the verb never reaches the
    // SA every ordinary mover Job in the namespace runs as.
    let uses_stream = work_spec_uses_stream(work_spec);
    refuse_stream_exec(pass, &admitted.recipe.config, uses_stream).await?;
    ensure_launch_identity(pass, admitted, uses_stream).await
}

/// Stream-exec gate: the namespace must opt in. Anyone able to write a
/// SnapshotPolicy here could otherwise run arbitrary commands in any pod in the
/// namespace without holding `pods/exec` themselves — a verb Kubernetes separates
/// from ordinary write access deliberately.
async fn refuse_stream_exec(
    pass: &Pass<'_>,
    config: &SnapshotPolicy,
    uses_stream: bool,
) -> Result<()> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    // EXHAUSTIVE over the three-state opt-in: "not annotated" and "we are not
    // allowed to look" are different refusals with different fixes, and a `bool`
    // collapsed them into a message that told a namespaced-install admin to
    // annotate a namespace the operator will never be able to read.
    let stream_refusal = match uses_stream {
        false => None,
        true => io::stream_exec_refusal(
            io::namespace_stream_exec_opt_in(&ctx.client, namespace).await?,
            "SnapshotPolicy",
            &config.name_any(),
            namespace,
            &io::stream_mover_name(&ctx.mover_clusterrole),
        ),
    };
    let Some(msg) = stream_refusal else {
        return Ok(());
    };
    // The reconcile-start copy is the CORRECT base here, and deliberately so:
    // this refusal is the FIRST conditions writer of its pass on the launch
    // path. Every earlier conditions write in the pass RETURNS before
    // reaching it (the CA-bundle gate, the read-only-repository `Failed`, the
    // repository-not-Ready park, both preflight arms), the one write that does
    // continue touches only `preflightSince`, and `pool_gate`'s `Admit` arm
    // writes nothing at all — it hands the slot heal back as a `bool` for
    // `fold_slot_heal` to apply in the pass's LAST write. So there is nothing
    // in this array yet for a live re-read to recover, and none is taken.
    //
    // This also sits BEFORE `resolve_mover_security_contexts`, so the #464
    // inherit heal provably has not run and cannot be ordered ahead of it —
    // see `io::tests::WORK_GATE_PARKS`, which records that classification and
    // the narrow residual it leaves (an opt-in annotation revoked between a
    // held pass and the next one).
    let existing = existing_conditions(backup);
    let conditions = io::upsert_gate(
        &existing,
        &kopiur_api::gates::STREAM_EXEC_GATE,
        &msg,
        backup.meta().generation,
    );
    // Guarded like the privileged-mover refusal: the message is stable, so
    // only a real transition should emit the Event/metric.
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    if wrote {
        ctx.metrics.inc_backup_refused(
            namespace,
            name,
            kopiur_api::consts::STREAM_EXEC_NOT_PERMITTED_REASON,
        );
        io::publish_warning_event(
            ctx,
            backup,
            kopiur_api::consts::STREAM_EXEC_NOT_PERMITTED_REASON,
            crate::consts::ALLOW_STREAM_EXEC_ACTION,
            &msg,
        )
        .await;
    }
    // Aligned with the privileged gate (#451): a permission refusal is
    // `BlockedOnGrant`, NOT a green `Action::requeue`. The old return said
    // "reconciled fine, come back in 30s", which hot-looped the refusal on
    // the fast cadence and gave the error policy nothing to classify — while
    // the identically-shaped privileged refusal (`launch_mover.rs`)
    // already returned `BlockedOnGrant` and got the slow structural cadence.
    // The blocker is an annotation an admin adds out-of-band and the
    // Namespace watch re-enqueues the moment it lands, so any requeue is
    // only a watch-desync backstop.
    Err(Error::BlockedOnGrant(msg))
}

/// The mover's run identity for its site, or the `MissingServiceAccount` park.
async fn ensure_launch_identity(
    pass: &Pass<'_>,
    admitted: &Admitted,
    uses_stream: bool,
) -> Result<io::MoverRunIdentity> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (site, repo) = (&admitted.site, &admitted.recipe.repo);
    let identity_result = match (site, uses_stream) {
        // A central mover runs in the operator namespace and patches a Snapshot
        // here, so its identity spans both (a stream source is refused centrally).
        (io::MoverSite::Central(central), _) => {
            io::ensure_central_mover_identity(
                &ctx.client,
                &central.namespace,
                namespace,
                &[&repo.backend],
                &ctx.mover_clusterrole,
            )
            .await
        }
        (io::MoverSite::InNamespace, true) => {
            io::ensure_stream_mover_identity(
                &ctx.client,
                namespace,
                &[&repo.backend],
                &ctx.mover_clusterrole,
                ctx.mover_role_kind.as_str(),
            )
            .await
        }
        (io::MoverSite::InNamespace, false) => {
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
    };
    match identity_result {
        Ok(identity) => Ok(identity),
        Err(Error::MissingDependency(msg)) => {
            let existing = existing_conditions(backup);
            let conditions = io::upsert_gate(
                &existing,
                &kopiur_api::gates::MISSING_SERVICE_ACCOUNT_GATE,
                &msg,
                backup.meta().generation,
            );
            io::patch_status(
                api,
                name,
                serde_json::json!({ "phase": "Pending", "conditions": conditions }),
            )
            .await?;
            io::publish_missing_sa_event(ctx, backup, &msg).await;
            Err(Error::MissingDependency(msg))
        }
        Err(e) => Err(e),
    }
}
