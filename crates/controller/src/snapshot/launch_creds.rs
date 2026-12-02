//! The credentials a launch's mover loads via `envFrom`: projected into the
//! mover namespace or verified present there, with the stale
//! `CredentialsAvailable=False` cleared. Runs AFTER the #464 inherit heal
//! (`launch_mover.rs`), so its conditions writers seed from a live re-read.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::Resource;

use crate::consts::{CREDENTIALS_AVAILABLE_CONDITION, CREDENTIALS_PROJECTED_REASON};
use crate::error::{Error, Result};
use crate::io;
use crate::jobs;

use super::{Admitted, Pass};

/// Resolve the credential Secret names the mover loads via envFrom, or the
/// `CredentialsAvailable=False` park.
pub(super) async fn resolve_launch_creds(
    pass: &Pass<'_>,
    admitted: &Admitted,
    owner: &OwnerReference,
) -> Result<Vec<jobs::CredsEnvFrom>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (config, repo, repo_ref, site) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.recipe.repo_ref,
        &admitted.site,
    );
    // Resolve the credential Secret names the mover loads via envFrom. With
    // `spec.credentialProjection` enabled, the operator copies the repository's
    // Secret(s) into THIS namespace (owned by the Snapshot, GC'd with it) and returns
    // the projected names; otherwise it verifies the user-managed Secret(s) are
    // already present here. Either way a problem surfaces as a clear
    // `CredentialsAvailable=False` condition + Warning Event before we launch a Job
    // that would hang on a missing-Secret envFrom (ADR §4.12).
    //
    // A central mover reads the Secret(s) in the operator namespace, where a
    // ClusterRepository normally keeps them; projection is off there because a
    // projected copy must be owned by a CR in the Job's namespace.
    let creds = match io::resolve_mover_creds_for(
        &ctx.client,
        site.namespace(namespace),
        &io::CredsPrefix::snapshot_backup(name),
        owner,
        repo,
        match site {
            io::MoverSite::InNamespace => config
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.enabled),
            io::MoverSite::Central(_) => false,
        },
        repo_ref.kind.kind_str(),
        &repo_ref.name,
    )
    .await
    {
        Ok(c) => c,
        Err(Error::MissingDependency(msg)) => {
            // LIVE base, for the reason the privileged refusal (`launch_mover.rs`) states: the
            // #464 heal already wrote this array in this pass, and seeding from
            // the reconcile-start copy would put a stale
            // `SecurityContextResolved=False` back at index 0 — where `doctor`
            // reports it INSTEAD of the missing Secret that is the actual
            // blocker. That false diagnosis is the bug this ordering removes.
            let existing = io::live_conditions(api, name, backup).await;
            let conditions = io::upsert_gate(
                &existing,
                &kopiur_api::gates::MISSING_CREDENTIALS_GATE,
                &msg,
                backup.meta().generation,
            );
            io::patch_status(
                api,
                name,
                serde_json::json!({ "phase": "Pending", "conditions": conditions }),
            )
            .await?;
            io::publish_missing_creds_event(ctx, backup, &msg).await;
            return Err(Error::MissingDependency(msg));
        }
        Err(e) => return Err(e),
    };
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(namespace, creds.projected);
    }
    // Creds are present (or were just projected): clear any stale
    // `CredentialsAvailable=False` from a prior reconcile so a fixed problem stops
    // showing on the object.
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
    // Live for the same #194 reason as the MoverPermitted clear (`gate_privileged_mover`).
    io::clear_work_condition_if_stale(
        api,
        backup,
        io::StaleCheck::Live,
        CREDENTIALS_AVAILABLE_CONDITION,
        reason,
        note,
    )
    .await?;
    let creds_secrets = io::repo_creds(creds.names, &repo.encryption);
    Ok(creds_secrets)
}
