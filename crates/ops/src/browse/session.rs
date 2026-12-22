//! The in-cluster browse session pod and its read-only exec transport.
//!
//! A mover `Job` (built with the same pure builders the operator uses) connects
//! to the repository **read-only**, signals readiness, and idles for its TTL;
//! callers exec the closed [`SessionCmd`](kopiur_kopia::SessionCmd) surface into
//! it. One warm session per repository — repeated `ls`/`cat` reuse it instantly.

mod exec;
mod image;
mod spec;
mod wait;

pub use exec::*;
pub use image::*;
pub use spec::*;
use wait::*;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::{Api, DeleteParams};

use kopiur_api::common::RepositoryKind;
use kopiur_api::consts::{SESSION_BROWSE, SESSION_LABEL};

use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// The kopia binary inside the mover image (distroless: fixed path, no PATH).
pub const SESSION_KOPIA_BIN: &str = "/usr/local/bin/kopia";
/// The mover binary inside the image, re-invoked by the readinessProbe.
pub const SESSION_MOVER_BIN: &str = "/usr/local/bin/kopiur-mover";
/// The chart labels identifying THE controller Deployment. Shared by the
/// mover-image lookup ([`resolve_mover_image`]) and the operator-namespace
/// discovery ([`super::resolve::resolve_ca_bundle`]); both demand exactly one
/// match cluster-wide and fail closed otherwise.
pub const CONTROLLER_DEPLOYMENT_SELECTOR: &str =
    "app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller";

/// Progress notifications while a session is being established. A session is
/// interactive: creating one can take a minute (image pull, cold connect), so
/// the caller decides how that is surfaced — the CLI prints to stderr, a server
/// logs or streams it.
///
/// The three named events are the session's lifecycle decisions; the `waiting_*`
/// hooks report the readiness poll and default to silence, so an implementation
/// that only cares about lifecycle need not write them.
pub trait SessionProgress: Send + Sync {
    /// A warm session already existed under the deterministic name; reusing it.
    fn reusing(&self, job: &str);
    /// No usable session existed; this Job is being created.
    fn starting(&self, job: &str);
    /// A concurrent caller won the create race; joining the session it made.
    fn joining(&self, job: &str);
    /// The readiness wait for the session pod has begun. Default: silent.
    fn waiting(&self, job: &str) {
        let _ = job;
    }
    /// One readiness poll elapsed without the pod being Ready. Default: silent.
    fn waiting_tick(&self) {}
    /// The readiness wait ended (ready, failed, or timed out). Default: silent.
    fn waiting_done(&self) {}
}

/// Reports session progress through `tracing` — the default for a server, which
/// has no terminal to draw on.
pub struct TracingProgress;

impl SessionProgress for TracingProgress {
    fn reusing(&self, job: &str) {
        tracing::info!(job, "reusing warm browse session");
    }
    fn starting(&self, job: &str) {
        tracing::info!(job, "starting browse session");
    }
    fn joining(&self, job: &str) {
        tracing::info!(
            job,
            "a concurrent command already started this session; joining it"
        );
    }
    fn waiting(&self, job: &str) {
        tracing::debug!(job, "waiting for the session pod to connect (read-only)");
    }
}

/// Find the session Job for a repository (the `session end` lookup). Returns
/// `None` when no session exists.
pub async fn find_session_job(
    ctx: &OpsCtx,
    namespace: &str,
    kind: RepositoryKind,
    repo_namespace: Option<&str>,
    repo_name: &str,
) -> Result<Option<Job>, OpsError> {
    let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    let expected = session_job_name(kind, repo_namespace, repo_name);
    session_job_named(&jobs_api, namespace, &expected).await
}

/// The browse session Job called `job_name` in `namespace`, or `None`.
///
/// **The one lookup behind `session end`, reuse and join.** A session is
/// identified by its deterministic Job NAME ([`session_job_name`]), fetched
/// with a GET, and never by selecting on the `session-repo` label: that
/// label's VALUE changed (#887) from a bare 63-byte cut of `<Kind>-<name>` to
/// [`kopiur_api::naming::label_value`], so for a repository whose
/// `<Kind>-<name>` is longer than 63 characters a session created by the
/// previous client carries a value today's client never computes. A
/// label-selected LIST misses that Job; `end` then reported nothing to stop
/// while the session kept running, and a reuse tried to create a Job that
/// already existed. The name did not change, and it is unique per
/// (kind, namespace, name).
///
/// The Job must still BE a browse session (`session=browse`, a label whose
/// value never changed): the name is deterministic, so something else could
/// hold it, and `end` deletes what this returns.
pub(crate) async fn session_job_named(
    jobs_api: &Api<Job>,
    namespace: &str,
    job_name: &str,
) -> Result<Option<Job>, OpsError> {
    let job = jobs_api
        .get_opt(job_name)
        .await
        .map_err(|e| classify_kube("get", "Job", "jobs", Some(namespace), Some(job_name), e))?;
    Ok(job.filter(|j| {
        j.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(SESSION_LABEL))
            .is_some_and(|v| v == SESSION_BROWSE)
    }))
}

/// Delete a session Job (background propagation reaps its pod). The session's
/// whole spec rides the Job env, so the Job is the only object. The trailing
/// best-effort ConfigMap delete cleans up a LEGACY session's work-spec
/// ConfigMap (client versions that mounted the spec) — a 404 no-op otherwise.
pub async fn delete_session(ctx: &OpsCtx, namespace: &str, job_name: &str) -> Result<(), OpsError> {
    let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    jobs_api
        .delete(job_name, &DeleteParams::background())
        .await
        .map_err(|e| classify_kube("delete", "Job", "jobs", Some(namespace), Some(job_name), e))?;
    let cms: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let _ = cms.delete(job_name, &DeleteParams::default()).await;
    Ok(())
}

#[cfg(test)]
mod tests;
