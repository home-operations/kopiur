//! The credential Secret(s) the restore mover loads via envFrom — verifying the
//! user-managed ones are present, or (with `spec.credentialProjection`)
//! projecting the repository's Secret(s) here owned by this Restore. A problem
//! surfaces as a clear condition + Event (ADR §4.12).

use super::*;

/// Resolve (or project) the mover's credential Secrets, gate on their absence,
/// and clear a stale `CredentialsAvailable=False`. Returns the env sources the
/// Job loads.
pub(super) async fn resolve_restore_creds(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
) -> Result<Vec<jobs::CredsEnvFrom>> {
    let (ctx, restore, api, name) = (l.ctx, l.restore, l.api, l.name);
    let repo_ref = restore.spec.repository.as_ref();
    // A central mover loads the Secret(s) from the operator namespace. Projection
    // is off there: a projected copy must be owned by a CR in the Job's namespace.
    let projects = match l.dispatch.site {
        io::RestoreSite::InNamespace => restore
            .spec
            .credential_projection
            .as_ref()
            .is_some_and(|p| p.enabled),
        io::RestoreSite::Central { .. } => false,
    };
    let creds = match io::resolve_mover_creds_for(
        &ctx.client,
        l.mover_ns,
        &io::CredsPrefix::restore(name),
        owner,
        repo,
        projects,
        repo_ref.map(|r| r.kind.kind_str()).unwrap_or("Repository"),
        repo_ref
            .map(|r| r.name.as_str())
            .unwrap_or("(from source config)"),
    )
    .await
    {
        Ok(c) => c,
        Err(Error::MissingDependency(msg)) => {
            // LIVE base: same reason as the privileged refusal — a stale
            // `SecurityContextResolved=False` resurrected at index 0 is the row
            // `doctor` would report INSTEAD of the missing Secret.
            let existing = io::live_conditions(api, name, restore).await;
            park_pending_on_gate(
                l,
                &existing,
                &kopiur_api::gates::MISSING_CREDENTIALS_GATE,
                &msg,
            )
            .await?;
            io::publish_missing_creds_event(ctx, restore, &msg).await;
            return Err(Error::MissingDependency(msg));
        }
        Err(e) => return Err(e),
    };
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(l.namespace, creds.projected);
    }
    // A copy now exists for the Job about to be created, so the "reaped" stamp
    // no longer holds (#812). Cleared BEFORE the Job is created, and sent even
    // when the cached status shows no stamp: a stale cache must not skip it,
    // and a null on an absent key is a no-op. A failure returns before any Job
    // exists, so a Job is only ever created with the stamp cleared.
    if projects {
        io::patch_status(
            api,
            name,
            serde_json::json!({ "cleanup": { "credsReapedAt": null } }),
        )
        .await?;
    }
    // Creds present (or projected): clear any stale `CredentialsAvailable=False`.
    let (reason, note) = if creds.projected > 0 {
        (
            CREDENTIALS_PROJECTED_REASON,
            "credential Secret(s) projected into the mover namespace",
        )
    } else {
        (
            "Available",
            "credentials Secret(s) present in the mover namespace",
        )
    };
    // Live for the same #194 reason as the MoverPermitted clear.
    io::clear_work_condition_if_stale(
        api,
        restore,
        io::StaleCheck::Live,
        CREDENTIALS_AVAILABLE_CONDITION,
        reason,
        note,
    )
    .await?;
    Ok(io::repo_creds(creds.names, &repo.encryption))
}
