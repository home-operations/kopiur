//! The session routes: start, inspect and end a browse session, and the
//! request parsing they share.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use kopiur_api::common::RepositoryKind;
use kopiur_ops::browse::session::{delete_session, find_session_job};
use kopiur_ui_model::requests::SessionCreateBody;
use kopiur_ui_model::views::SessionInfo;

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::api::{RepositoryKindPath, ops_ctx_in};
use crate::auth::CurrentIdentity;
use crate::config::WireLimits;

use super::session_pool::session_info;

use super::live::{attach, find_live_job, mover_image, resolve_target, session_key, session_ttl};
use super::problems::no_session;
use super::query_from;

/// `DELETE /api/v1/repositories/{kind}/{name}/session?namespace=&sessionNamespace=`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositorySessionQuery {
    /// The repository's own namespace. Omitted for `ClusterRepository`.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Namespace the session Job runs in, when it differs from the repository's
    /// — a session always lives beside the `Snapshot` being browsed, which for a
    /// `ClusterRepository` is any namespace at all.
    #[serde(default)]
    pub session_namespace: Option<String>,
}

// --- handlers ---------------------------------------------------------------

/// `POST /api/v1/snapshots/{namespace}/{name}/session` — start (or join) a
/// browse session for the snapshot's repository.
///
/// The one endpoint here that may create a `Job`. Answers `201` with the session
/// once its pod is Ready, so the SPA's next `GET …/tree` cannot arrive before
/// the pod can serve it.
pub(super) async fn create_session(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let requested = parse_session_body(&body)?;
    let ttl = session_ttl(requested.ttl_seconds, app.cfg.session.ttl);

    let ctx = ops_ctx_in(&app, &identity, &namespace)?;
    let target = resolve_target(&app.cfg, &ctx, &namespace, &name).await?;
    let key = session_key(&target);
    let image = mover_image(&app.cfg);
    let ready_timeout = app.cfg.session.ready_timeout;

    let (attached, _) = app
        .sessions
        .ensure(
            &key,
            || async {
                match find_live_job(&ctx, &target).await? {
                    // A live Job: attach to it and confirm we landed on that
                    // exact object. `ExecSession::ensure` takes its reuse path
                    // and creates nothing — unless the Job expired in between,
                    // which on this route is fine: a POST may create.
                    Some(job) => attach(&ctx, &target, ttl, &image, ready_timeout, Some(&job))
                        .await
                        .map(Some),
                    None => Ok(None),
                }
            },
            || attach(&ctx, &target, ttl, &image, ready_timeout, None),
        )
        .await?;

    // `reused` is the UID comparison, not "the pre-check saw something": a Job
    // that went terminal between the check and the attach was replaced, and
    // reporting that as a reuse would hide a pod start from the metric.
    if !attached.reused {
        app.metrics.inc_session_started();
    }

    let mut info = session_info(
        &attached.job,
        attached.reused,
        WireLimits::from_config(&app.cfg),
    );
    info.pod = Some(attached.session.pod.clone());
    Ok((StatusCode::CREATED, Json(info)).into_response())
}

/// `GET /api/v1/snapshots/{namespace}/{name}/session` — report the snapshot's
/// browse session, if one is running.
///
/// Deliberately cheap: it lists `Job`s and stops there. It does not list pods
/// (so `pod` is `None`) and it never waits for readiness, because its job is to
/// tell the SPA whether the browse view can be opened at all — not to make it
/// possible.
pub(super) async fn get_session(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
) -> Result<Json<SessionInfo>, ApiError> {
    let ctx = ops_ctx_in(&app, &identity, &namespace)?;
    let target = resolve_target(&app.cfg, &ctx, &namespace, &name).await?;
    match find_live_job(&ctx, &target).await? {
        Some(job) => Ok(Json(session_info(
            &job,
            true,
            WireLimits::from_config(&app.cfg),
        ))),
        None => Err(no_session(404, &namespace, &name)),
    }
}

/// `DELETE /api/v1/snapshots/{namespace}/{name}/session` — stop the snapshot's
/// browse session.
///
/// Idempotent: no session is already the requested state, so it answers `204`
/// rather than 404. A user who clicks "end session" twice, or whose session
/// expired between the page render and the click, gets the outcome they asked
/// for.
pub(super) async fn end_session(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let ctx = ops_ctx_in(&app, &identity, &namespace)?;
    let target = resolve_target(&app.cfg, &ctx, &namespace, &name).await?;
    if let Some(job) = find_session_job(
        &ctx,
        &target.session_namespace,
        target.repo.kind,
        target.repo.namespace.as_deref(),
        &target.repo.name,
    )
    .await?
    {
        delete_session(
            &ctx,
            &target.session_namespace,
            &kube::ResourceExt::name_any(&job),
        )
        .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/repositories/{kind}/{name}/session` — stop a session by
/// repository rather than by snapshot.
///
/// The escape hatch for a session whose `Snapshot` has since been deleted: the
/// snapshot-scoped route resolves the repository *through* the Snapshot, so it
/// cannot reach a session the Snapshot's deletion orphaned. Also idempotent.
pub(super) async fn end_repository_session(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((kind, name)): Path<(String, String)>,
    uri: Uri,
) -> Result<StatusCode, ApiError> {
    let query: RepositorySessionQuery = query_from(&uri)?;
    let kind = parse_repository_kind(&kind)?;
    let repo_namespace = match kind {
        RepositoryKind::Repository => Some(require_namespace(query.namespace.as_deref())?),
        // A ClusterRepository has no namespace of its own; the session still
        // lives in some namespace, which the caller must name.
        RepositoryKind::ClusterRepository => None,
    };
    let session_namespace = match (
        query.session_namespace.as_deref(),
        repo_namespace.as_deref(),
    ) {
        (Some(ns), _) => ns.to_string(),
        (None, Some(ns)) => ns.to_string(),
        (None, None) => return Err(missing_session_namespace()),
    };

    let ctx = ops_ctx_in(&app, &identity, &session_namespace)?;
    if let Some(job) = find_session_job(
        &ctx,
        &session_namespace,
        kind,
        repo_namespace.as_deref(),
        &name,
    )
    .await?
    {
        delete_session(&ctx, &session_namespace, &kube::ResourceExt::name_any(&job)).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Parse the optional `POST …/session` body.
///
/// An empty body is the common case (the SPA sends none), so it is the default
/// rather than an error; anything present must be the exact documented shape,
/// since `SessionCreateBody` denies unknown fields and a silently-ignored
/// `ttlSeconds` typo would be a session with the wrong lifetime.
pub(super) fn parse_session_body(body: &[u8]) -> Result<SessionCreateBody, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(SessionCreateBody { ttl_seconds: None });
    }
    serde_json::from_slice(body).map_err(|e| {
        problem(
            400,
            "invalid",
            "The session request body is not the shape this endpoint accepts.",
            format!("Parsing it failed: {e}"),
            "send either no body at all or {\"ttlSeconds\": <number>}",
        )
    })
}

/// `Repository` or `ClusterRepository` from the path segment.
///
/// [`RepositoryKindPath::parse`] and nothing else: this route and
/// `GET /api/v1/repositories/{kind}/{name}` take the same segment out of the
/// same URL shape, and this one used to reject the kebab `cluster-repository`
/// that one requires — so a repository row could link to a detail screen and
/// then fail to end the session it showed there.
pub(super) fn parse_repository_kind(kind: &str) -> Result<RepositoryKind, ApiError> {
    RepositoryKindPath::parse(kind)
        .map(RepositoryKindPath::kind)
        .ok_or_else(|| {
            problem(
                400,
                "invalid",
                format!("{kind:?} is not a repository kind."),
                "Kopiur has two: the namespaced Repository and the cluster-scoped \
                 ClusterRepository.",
                format!(
                    "use one of {} in the URL (any case)",
                    RepositoryKindPath::accepted_spellings()
                ),
            )
        })
}

/// A namespaced `Repository` needs its namespace named.
pub(super) fn require_namespace(namespace: Option<&str>) -> Result<String, ApiError> {
    match namespace.filter(|ns| !ns.is_empty()) {
        Some(ns) => Ok(ns.to_string()),
        None => Err(problem(
            400,
            "invalid",
            "The request names a Repository but no namespace.",
            "Repository is namespaced, so its name alone does not identify one.",
            "add ?namespace=<the repository's namespace> to the URL",
        )),
    }
}

/// A `ClusterRepository` has no namespace of its own, so the session's must be
/// named explicitly.
pub(super) fn missing_session_namespace() -> ApiError {
    problem(
        400,
        "invalid",
        "The request names a ClusterRepository but no session namespace.",
        "The session runs in the Snapshot's namespace, which a ClusterRepository cannot \
         supply.",
        "add ?sessionNamespace=<the snapshot's namespace> to the URL",
    )
}
