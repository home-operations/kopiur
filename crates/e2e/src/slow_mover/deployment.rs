//! The operator-Deployment plumbing behind [`SlowMover`](super::SlowMover): swap the
//! mover image, set/clear the delay knobs, wait for the rollout, and restore.

use anyhow::{Context, Result};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Secret;
use kube::api::{Patch, PatchParams};
use kube::{Api, Client};

use super::{DEFAULT_DELAY, DELAY_ENV, DELAY_OPS_ENV};
use crate::consts;

/// Shared restore path: real image first (rollout wait), then clear the knobs.
///
/// Restores [`consts::CHART_MOVER_IMAGE`], the string the chart actually renders
/// — NOT `consts::MOVER_IMAGE`. containerd resolves the two to the same image
/// (`kopiur/mover:e2e` normalizes to `docker.io/kopiur/mover:e2e`), so either
/// would run, but only the chart's exact spelling leaves the Deployment
/// byte-identical to its installed state — so a `helm diff`, a re-`helm upgrade`,
/// or a later assertion on the env value sees no phantom drift from the fixture.
///
/// Every Secret in the list is attempted even if an earlier one fails, so a
/// partial enable cannot strand knobs on the untouched remainder; the FIRST
/// error is returned once the sweep is done.
pub(super) async fn restore(client: &Client, creds_secrets: &[String]) -> Result<()> {
    eprintln!("[slow_mover] restoring {}", consts::CHART_MOVER_IMAGE);
    let image = set_mover_image(client, consts::CHART_MOVER_IMAGE).await;
    let mut first_err = image.err();
    for secret in creds_secrets {
        if let Err(e) = set_delay_knobs(client, secret, None, None).await {
            eprintln!("[slow_mover] could not clear the knobs on Secret {secret}: {e:#}");
            first_err.get_or_insert(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Patch the controller Deployment's [`consts::MOVER_IMAGE_ENV`] and wait for the
/// rollout, so the only running controller pod is the one carrying `image`.
///
/// Strategic-merge on the container by name; `env` merges by the entry's `name`,
/// so this updates the value the chart renders rather than duplicating it. Same
/// shape as `mass_deletion/batch_jobs.rs::set_delete_job_cap`.
///
/// The wait is [`rollout_complete`] rather than [`wait::deployment_ready`](crate::wait::deployment_ready): the
/// latter's `is_deployment_completed` looks only at `Progressing=True/
/// NewReplicaSetAvailable`, which is still true of the PREVIOUS rollout for the
/// moment between this patch landing and the deployment controller acting on it
/// — so it can return while the old (fast-mover) pod is the one running. For a
/// delete-job cap that costs nothing; here it would let a scenario stamp a
/// full-speed mover Job and lose its premise as a timing flake.
pub(super) async fn set_mover_image(client: &Client, image: &str) -> Result<()> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), consts::OPERATOR_NS);
    let patched = api
        .patch(
            consts::CONTROLLER_DEPLOYMENT,
            &PatchParams::default(),
            &Patch::Strategic(serde_json::json!({
                "spec": { "template": { "spec": { "containers": [
                    { "name": consts::CONTROLLER_CONTAINER,
                      "env": [ { "name": consts::MOVER_IMAGE_ENV, "value": image } ] }
                ]}}}
            })),
        )
        .await
        .with_context(|| {
            format!(
                "patching {}/{} {} to {image}",
                consts::OPERATOR_NS,
                consts::CONTROLLER_DEPLOYMENT,
                consts::MOVER_IMAGE_ENV
            )
        })?;
    let generation = patched.metadata.generation.unwrap_or_default();

    crate::wait_until(
        &format!("controller Deployment rolls out {image}"),
        crate::default_timeout(),
        crate::poll_interval(),
        || async {
            let live = api.get(consts::CONTROLLER_DEPLOYMENT).await?;
            Ok(rollout_complete(&live, generation).then_some(()))
        },
    )
    .await
}

/// True once the deployment controller has OBSERVED `generation` and finished
/// its rollout with no old pods left (`replicas == desired`, so a surge pod from
/// the previous template has terminated).
pub(super) fn rollout_complete(deployment: &Deployment, generation: i64) -> bool {
    let desired = deployment
        .spec
        .as_ref()
        .and_then(|s| s.replicas)
        .unwrap_or(1);
    let Some(status) = deployment.status.as_ref() else {
        return false;
    };
    status.observed_generation.unwrap_or(0) >= generation
        && status.updated_replicas.unwrap_or(0) == desired
        && status.available_replicas.unwrap_or(0) == desired
        && status.replicas.unwrap_or(0) == desired
}

/// Set (or, with `None`s, remove) the fixture's env knobs on a credentials
/// Secret in [`consts::OPERATOR_NS`], which mover pods pick up via `envFrom`.
///
/// A JSON-merge patch under a field manager of its own: `World::ensure` re-applies
/// these Secrets with server-side apply as `kopiur-e2e`, and SSA prunes fields
/// that manager owns but no longer sends — so writing the knobs under the SAME
/// manager would let a later `ensure` silently drop them mid-scenario.
/// `stringData` is write-only (the API server folds it into `data`), hence the
/// removal side patches `data` with nulls.
///
/// Clearing (`delay_secs: None`) tolerates a missing Secret — an absent Secret
/// carries no knobs, which is the state the caller asked for — so [`disable`](super::disable)
/// stays idempotent before `World::ensure` has ever run. SETTING still errors on
/// a missing Secret; that case is caught earlier by [`require_creds_secret`].
pub(super) async fn set_delay_knobs(
    client: &Client,
    secret: &str,
    delay_secs: Option<u64>,
    ops: Option<&str>,
) -> Result<()> {
    let api: Api<Secret> = Api::namespaced(client.clone(), consts::OPERATOR_NS);
    let pp = PatchParams {
        field_manager: Some("kopiur-e2e-slow-mover".to_string()),
        ..Default::default()
    };
    let patch = delay_knob_patch(delay_secs, ops);
    match api.patch(secret, &pp, &Patch::Merge(&patch)).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if tolerate_api_error(e.code, delay_secs.is_none()) => Ok(()),
        Err(e) => Err(e).with_context(|| {
            format!(
                "patching the slow-mover env knobs onto Secret {}/{secret}",
                consts::OPERATOR_NS
            )
        }),
    }
}

/// The JSON-merge patch body for [`set_delay_knobs`]. Pure, so the set/clear
/// shapes are unit-tested without a cluster.
pub(super) fn delay_knob_patch(delay_secs: Option<u64>, ops: Option<&str>) -> serde_json::Value {
    match delay_secs {
        Some(secs) => serde_json::json!({ "stringData": {
            DELAY_ENV: secs.to_string(),
            // An unset filter must CLEAR a previous one, not inherit it.
            DELAY_OPS_ENV: ops.unwrap_or_default(),
        }}),
        None => serde_json::json!({ "data": { DELAY_ENV: null, DELAY_OPS_ENV: null } }),
    }
}

/// Whether an API error on the knob patch is benign: only a `404` while
/// CLEARING, because an absent Secret already carries no knobs. A 404 while
/// SETTING is a real misconfiguration and must surface.
pub(super) fn tolerate_api_error(code: u16, clearing: bool) -> bool {
    code == 404 && clearing
}

/// Fail before mutating anything if a named credentials Secret does not exist.
///
/// Without this the fixture degrades SILENTLY: the repository's movers still run
/// the slow image, but with no [`DELAY_ENV`] in their env they sleep the
/// image-baked [`DEFAULT_DELAY`] (60s) instead of the requested delay, and a
/// scenario sized around a 20s window just looks flaky. The classic case is an
/// S3 repository left on the filesystem default (see the module docs).
pub(super) async fn require_creds_secret(client: &Client, secret: &str) -> Result<()> {
    let api: Api<Secret> = Api::namespaced(client.clone(), consts::OPERATOR_NS);
    let found = api.get_opt(secret).await.with_context(|| {
        format!(
            "checking that credentials Secret {}/{secret} exists",
            consts::OPERATOR_NS
        )
    })?;
    anyhow::ensure!(
        found.is_some(),
        "the slow-mover fixture was pointed at credentials Secret {}/{secret}, which does not \
         exist. Its movers would silently sleep the image default ({}s) instead of the requested \
         delay. Provision it first (world.ensure(&[Need::Filesystem]) for `{}`, Need::Minio for \
         `{}`), or name the Secret the repository under test actually uses via \
         SlowMover::creds_secrets.",
        consts::OPERATOR_NS,
        DEFAULT_DELAY.as_secs(),
        consts::SECRET_FS_CREDS,
        consts::SECRET_S3_CREDS,
    );
    Ok(())
}
