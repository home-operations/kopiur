//! Which mover image (and pull Secrets) a session pod runs: pinned by the
//! caller, or discovered fail-closed from the controller Deployment.

use k8s_openapi::api::apps::v1::Deployment;
use kube::api::{Api, ListParams};

use kopiur_mover::jobs::{self};

use super::CONTROLLER_DEPLOYMENT_SELECTOR;
use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// The env var on the controller Deployment naming the mover image (mirrors
/// `kopiur_controller::config::MOVER_IMAGE_ENV` without a controller dep).
pub(super) const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";
/// The env var on the controller Deployment listing the mover pods'
/// `imagePullSecrets` names, comma-separated (mirrors
/// `kopiur_controller::config::MOVER_IMAGE_PULL_SECRETS_ENV`, #579).
pub(super) const MOVER_IMAGE_PULL_SECRETS_ENV: &str = "KOPIUR_MOVER_IMAGE_PULL_SECRETS";
/// Which mover image a session pod runs. Exhaustive: a caller that already
/// knows the image (a server told its own image by the chart) pins it; one that
/// does not (the CLI) asks for the fail-closed discovery below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoverImageSource {
    /// A pinned image (and its pull secrets), used verbatim.
    Fixed(MoverImage),
    /// Read both from the single controller Deployment's `KOPIUR_MOVER_IMAGE`
    /// and `KOPIUR_MOVER_IMAGE_PULL_SECRETS`.
    DiscoverFromControllerDeployment,
}

/// The mover image a session pod runs, plus the registry Secret NAMES set as
/// its `imagePullSecrets` (the same list the operator stamps on its own
/// movers). The names resolve in the session pod's namespace — nothing is
/// copied — so each Secret must exist there. Empty → no `imagePullSecrets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoverImage {
    /// The image reference.
    pub image: String,
    /// `imagePullSecrets` names, in order, deduplicated.
    pub pull_secrets: Vec<String>,
}

impl From<&str> for MoverImage {
    /// An image with no pull secrets (a public registry).
    fn from(image: &str) -> Self {
        MoverImage {
            image: image.to_string(),
            pull_secrets: Vec::new(),
        }
    }
}

/// **Pure.** The image when the caller already knows it, or `None` when the
/// cluster must be asked. Split out of the async resolver so the "does this
/// bypass the cluster lookup?" decision is exhaustive over
/// [`MoverImageSource`] and directly testable — a new variant that silently
/// fell through to discovery would be a fail-open change to a fail-closed path.
pub fn pinned_mover_image(source: &MoverImageSource) -> Option<&MoverImage> {
    match source {
        MoverImageSource::Fixed(pinned) => Some(pinned),
        MoverImageSource::DiscoverFromControllerDeployment => None,
    }
}

/// Parse a comma-separated `KOPIUR_MOVER_IMAGE_PULL_SECRETS` value into
/// [`MoverImage::pull_secrets`] names — re-exported so a caller that pins the
/// image (the console) parses exactly like the operator does.
pub use kopiur_mover::jobs::parse_image_pull_secret_names;

/// **Pure.** The session pod's `imagePullSecrets` references for `mover`.
pub fn session_pull_secrets(
    mover: &MoverImage,
) -> Vec<k8s_openapi::api::core::v1::LocalObjectReference> {
    jobs::image_pull_secret_refs(&mover.pull_secrets)
}

/// Pull the mover image out of the controller Deployment's
/// `KOPIUR_MOVER_IMAGE` env (any container), so session pods run the exact
/// image the operator stamps into its own movers — plus that same container's
/// `KOPIUR_MOVER_IMAGE_PULL_SECRETS` (absent → none), so a private-registry
/// image can actually be pulled. Pure.
pub fn mover_image_from_deployments(deployments: &[Deployment]) -> Option<MoverImage> {
    deployments.iter().find_map(|d| {
        d.spec
            .as_ref()?
            .template
            .spec
            .as_ref()?
            .containers
            .iter()
            .find_map(|c| {
                let env = c.env.as_ref()?;
                let value = |name: &str| {
                    env.iter()
                        .find_map(|e| (e.name == name).then(|| e.value.clone()).flatten())
                };
                Some(MoverImage {
                    image: value(MOVER_IMAGE_ENV)?,
                    pull_secrets: jobs::parse_image_pull_secret_names(
                        &value(MOVER_IMAGE_PULL_SECRETS_ENV).unwrap_or_default(),
                    ),
                })
            })
    })
}

/// Resolve the mover image a session pod runs. A [`MoverImageSource::Fixed`]
/// image is used verbatim; [`MoverImageSource::DiscoverFromControllerDeployment`]
/// reads it from the controller Deployment (label
/// `app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller`,
/// env `KOPIUR_MOVER_IMAGE`). The discovery FAILS rather than degrades:
/// - a pinned stale-default fallback would be a mover that cannot parse a
///   BrowseSession work spec — a guaranteed-broken session is worse than an
///   actionable error;
/// - it demands EXACTLY ONE matching Deployment cluster-wide, so a spoofed
///   kopiur-labeled Deployment in another namespace cannot silently redirect
///   session pods (and their repository credentials) to an attacker-chosen
///   image — two matches fail closed and name both.
///
/// Deliberately resolve-only for the CLI: there is no `--image` flag, so a
/// session always runs what the operator runs.
pub(super) async fn resolve_mover_image(
    ctx: &OpsCtx,
    image: &MoverImageSource,
) -> Result<MoverImage, OpsError> {
    if let Some(pinned) = pinned_mover_image(image) {
        return Ok(pinned.clone());
    }
    let selector = CONTROLLER_DEPLOYMENT_SELECTOR;
    let api: Api<Deployment> = Api::all(ctx.client.clone());
    let list = api
        .list(&ListParams::default().labels(selector))
        .await
        .map_err(|e| classify_kube("list", "Deployment", "deployments", None, None, e))?;
    match list.items.as_slice() {
        [] => Err(OpsError::MoverImageUnresolvable {
            why: format!("no Deployment matches {selector} in any namespace"),
            fix: "check that the kopiur operator is installed (browsing uses its mover image)"
                .into(),
        }),
        [only] => mover_image_from_deployments(std::slice::from_ref(only)).ok_or_else(|| {
            OpsError::MoverImageUnresolvable {
                why: format!(
                    "the controller Deployment {}/{} has no {MOVER_IMAGE_ENV} env var",
                    only.metadata.namespace.clone().unwrap_or_default(),
                    only.metadata.name.clone().unwrap_or_default()
                ),
                fix: "check the chart/deployment; the operator must know its mover image".into(),
            }
        }),
        many => Err(OpsError::MoverImageUnresolvable {
            why: format!(
                "{} Deployments match {selector}: {}, so the mover image is ambiguous",
                many.len(),
                many.iter()
                    .map(|d| format!(
                        "{}/{}",
                        d.metadata.namespace.clone().unwrap_or_default(),
                        d.metadata.name.clone().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            fix: "remove the extra or stale controller Deployment (there should be only one)"
                .into(),
        }),
    }
}
