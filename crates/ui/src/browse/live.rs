//! Finding, attaching to and waiting on the live session a read route needs.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;

use kopiur_ops::browse::resolve::{BrowseTarget, OperatorNamespace, resolve_with};
use kopiur_ops::browse::session::{
    ExecSession, MoverImage, MoverImageSource, TracingProgress, delete_session, find_session_job,
    job_is_terminal,
};
use kopiur_ops::ctx::OpsCtx;
use kopiur_ops::error::OpsError;

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::config::UiConfig;

use super::session_pool::SessionKey;

use super::problems::{no_session, session_error, session_ready_timeout};
use super::{MIN_SESSION_TTL, session_pool};

/// A live session: the Ready pod to exec into, and the Job it belongs to (which
/// is what carries the creation time an expiry is computed from).
pub(super) struct LiveSession {
    pub(super) session: ExecSession,
    pub(super) job: Job,
    /// Whether the attach landed on the Job the caller expected — the Job UIDs
    /// matched. `false` means `ExecSession::ensure` created one, which is legal
    /// on `POST` and is undone on a read (see
    /// [`session_pool::reuse_or_undo`]).
    pub(super) reused: bool,
}

/// Resolve the `Snapshot` to its repository, telling ops the operator namespace
/// when the chart told us.
///
/// The alternative — `DiscoverFromControllerDeployment` — is a cluster-wide
/// `Deployment` LIST, which is both slower and something the impersonated human
/// very likely cannot do (the UI's roles deliberately drop `apps/deployments`).
/// So a deployment that sets `KOPIUR_NAMESPACE` never asks.
pub(super) async fn resolve_target(
    cfg: &UiConfig,
    ctx: &OpsCtx,
    namespace: &str,
    name: &str,
) -> Result<BrowseTarget, ApiError> {
    let operator_namespace = match &cfg.operator_namespace {
        Some(ns) => OperatorNamespace::Known(ns.clone()),
        None => OperatorNamespace::DiscoverFromControllerDeployment,
    };
    Ok(resolve_with(
        ctx,
        namespace,
        name,
        &operator_namespace,
        kopiur_ops::browse::resolve::SessionTransport::Pod,
    )
    .await?)
}

/// Which mover image session pods run: the chart's value when it stamped one,
/// otherwise the fail-closed lookup on the controller Deployment.
pub(super) fn mover_image(cfg: &UiConfig) -> MoverImageSource {
    match &cfg.mover_image {
        Some(image) => MoverImageSource::Fixed(MoverImage {
            image: image.clone(),
            pull_secrets: cfg.mover_image_pull_secrets.clone(),
        }),
        None => MoverImageSource::DiscoverFromControllerDeployment,
    }
}

/// The session key for a target: one warm pod per repository per namespace
/// the session runs in.
pub(super) fn session_key(target: &BrowseTarget) -> SessionKey {
    SessionKey {
        namespace: target.session_namespace.clone(),
        kind: target.repo.kind,
        repo_namespace: target.repo.namespace.clone(),
        repo_name: target.repo.name.clone(),
    }
}

/// The target's session `Job`, if one exists and has not finished.
///
/// A terminal Job is not a session: its pod is gone, so exec'ing into it would
/// fail. Reporting it as one would show the SPA a browse view that answers every
/// click with an error.
pub(super) async fn find_live_job(
    ctx: &OpsCtx,
    target: &BrowseTarget,
) -> Result<Option<Job>, OpsError> {
    Ok(find_session_job(
        ctx,
        &target.session_namespace,
        target.repo.kind,
        target.repo.namespace.as_deref(),
        &target.repo.name,
    )
    .await?
    .filter(|job| !job_is_terminal(job)))
}

/// Attach to (or, when `expected` is `None`, start) the session and wait for its
/// pod, reporting whether the session we ended up on is the one `expected`
/// named.
///
/// `ExecSession::ensure` is find-**or-create**, and it also replaces a Job that
/// has gone terminal. So "I checked and there was one" is not the same as "I am
/// now attached to the one I checked", and the difference is only knowable by
/// comparing the Job's UID before and after. That comparison is what
/// [`LiveSession::reused`] carries, and it is load-bearing twice over: on `POST`
/// it keeps `kopiur_ui_sessions_started_total` honest, and on a read it is the
/// signal that a `GET` just started a pod and must undo it.
///
/// The readiness wait is bounded by `KOPIUR_UI_SESSION_READY_TIMEOUT` rather
/// than by ops' own internal budget, because a browser request cannot hang for
/// five minutes: a `504` the SPA can retry is a better answer than a connection
/// held open past every proxy's own timeout.
pub(super) async fn attach(
    ctx: &OpsCtx,
    target: &BrowseTarget,
    ttl: Duration,
    image: &MoverImageSource,
    ready_timeout: Duration,
    expected: Option<&Job>,
) -> Result<LiveSession, ApiError> {
    let session = tokio::time::timeout(
        ready_timeout,
        ExecSession::ensure(ctx, target, ttl, image, &TracingProgress),
    )
    .await
    .map_err(|_| session_ready_timeout(ready_timeout))?
    .map_err(session_error)?;

    // Re-read the Job: `ExecSession` carries names, not the object, and the
    // object is where both the UID and the expiry live.
    let job = find_session_job(
        ctx,
        &target.session_namespace,
        target.repo.kind,
        target.repo.namespace.as_deref(),
        &target.repo.name,
    )
    .await?
    .ok_or_else(|| {
        problem(
            502,
            "upstream",
            "The browse session pod became ready but its Job vanished.",
            "Something deleted the Job right after it started.",
            "retry; if it keeps happening, look for something deleting kopiur-browse-* Jobs",
        )
    })?;

    let reused = is_same_object(expected, &job);
    Ok(LiveSession {
        session,
        job,
        reused,
    })
}

/// **Pure.** Whether two Job reads are the same object, by UID.
///
/// A missing expectation is not a reuse (there was nothing to reuse), and a Job
/// with no UID is not a reuse either — an object the apiserver has assigned no
/// UID is a hand-made one, and guessing "same" there would silently re-open the
/// window this comparison exists to close.
pub(super) fn is_same_object(expected: Option<&Job>, actual: &Job) -> bool {
    match (
        expected.and_then(|j| j.metadata.uid.as_deref()),
        actual.metadata.uid.as_deref(),
    ) {
        (Some(before), Some(now)) => before == now,
        _ => false,
    }
}

/// The session a read must use, or the 409 that tells the SPA to start one.
///
/// # Why this is more than a pre-check
///
/// The check and the attach are two apiserver calls, and `ExecSession::ensure`
/// creates a Job when it finds none — or when it finds a terminal one. Between
/// the two calls the session can therefore stop being usable **with no human
/// involved at all**: reaching the end of its TTL is the ordinary way a session
/// dies. A naive pre-check would mean that a `GET …/tree` landing on that
/// boundary quietly starts a mover pod (image pull, repository connect,
/// credential mount) from a request nobody intended as a write.
///
/// Two things close it:
///
/// * The whole find-and-attach runs inside [`session_pool::SessionPool::ensure`],
///   so it takes the per-key single-flight lock (concurrent reads of one
///   snapshot cannot stampede) and — on the only branch that could create
///   anything — a `MAX_SESSION_STARTS` permit. Every Job creation in this module
///   is now bounded, not just the ones `POST` makes.
/// * If the attach did not land on the Job the check saw
///   ([`LiveSession::reused`]), it created one, so
///   [`session_pool::reuse_or_undo`] deletes it and the caller gets the same 409
///   it would have received had the check lost the race by a millisecond.
///
/// The result is unconditional: a `GET` never leaves a mover pod running, under
/// any interleaving.
pub(super) async fn require_live_session(
    app: &AppState,
    ctx: &OpsCtx,
    target: &BrowseTarget,
    namespace: &str,
    name: &str,
) -> Result<LiveSession, ApiError> {
    let key = session_key(target);
    let ttl = app.cfg.session.ttl;
    let image = mover_image(&app.cfg);
    let ready_timeout = app.cfg.session.ready_timeout;

    let (live, _) = app
        .sessions
        .ensure(
            &key,
            || async {
                let Some(job) = find_live_job(ctx, target).await? else {
                    return Ok(None);
                };
                let live = attach(ctx, target, ttl, &image, ready_timeout, Some(&job)).await?;
                let job_name = kube::ResourceExt::name_any(&live.job);
                let reused = live.reused;
                session_pool::reuse_or_undo(
                    live,
                    reused,
                    &job_name,
                    no_session(409, namespace, name),
                    |name| async move {
                        // Best-effort: the 409 stands either way, and a delete
                        // that failed leaves a pod the TTL still reaps.
                        if let Err(error) =
                            delete_session(ctx, &target.session_namespace, &name).await
                        {
                            tracing::warn!(
                                job = %name,
                                %error,
                                "could not delete an unneeded browse session; it will expire \
                                 on its own"
                            );
                        }
                    },
                )
                .await
                .map(Some)
            },
            // Reached only when no live Job existed at all. It answers the 409
            // from inside the pool deliberately: the caller still pays for the
            // single-flight lock and a start permit, so a burst of reads against
            // a snapshot with no session is bounded exactly like a burst that
            // would have created one.
            || async { Err(no_session(409, namespace, name)) },
        )
        .await?;
    Ok(live)
}

/// The TTL a session is started with: what the caller asked for, clamped into
/// `[MIN_SESSION_TTL, configured maximum]`.
///
/// Clamped rather than refused, because the value is a hint about how long the
/// user expects to browse, not an assertion the server has to honour exactly —
/// and because the maximum is the operator's cost decision, which no request
/// gets to raise.
pub(super) fn session_ttl(requested: Option<u64>, max: Duration) -> Duration {
    match requested {
        Some(seconds) => Duration::from_secs(seconds).clamp(MIN_SESSION_TTL.min(max), max),
        None => max,
    }
}
