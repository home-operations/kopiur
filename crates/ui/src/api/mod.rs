//! The `/api/v1` surface: one module per resource family, plus the shared error
//! shape.
//!
//! Every handler splits into two halves. `load_*` does the IO — reading from the
//! reflector cache or through an impersonated client, filtered by what the caller
//! may see — and `view_*` is a pure function from Kubernetes objects to
//! `kopiur_ui_model` wire types, so the mapping is fixture-testable without a
//! cluster.
//!
//! The router itself is assembled in [`crate::app`].
//!
//! # What lives here rather than in a resource module
//!
//! The projections every module shares: the `*PhaseView` mappings, the condition
//! and repository-reference renderers, and [`gate_hits`]. They are here because
//! two modules rendering the same phase differently is exactly the drift the
//! `Unknown { raw }` variant exists to prevent — one mapping, one place, one set
//! of exhaustive `match`es.
//!
//! # Reads never touch `Api::list` for the nine CRDs
//!
//! Kopiur objects are read through [`crate::cache::Source`], which is the only
//! thing that knows whether this deployment gates reads with a
//! `SubjectAccessReview` or lets the apiserver do it on an impersonated request.
//! The three non-Kopiur reads the API needs — Kubernetes `Event`s,
//! `SelfSubjectAccessReview`, and the browse-session `Job` — go through the
//! impersonated client directly, because they have no store and no `KopiurKind`.

pub mod doctor;
pub mod events;
pub mod gates;
pub mod graph;
mod kind_path;
mod login_repositories;
pub mod maintenance;
pub mod me;
pub mod namespaces;
pub mod overview;
pub mod policies;
pub mod problem;
pub mod replications;
pub mod repositories;
pub mod restores;
pub mod run_outcome;
pub mod schedules;
pub mod snapshot_sort;
pub mod snapshots;
pub mod status;

use axum::Router;
use serde::Deserialize;

use kopiur_ops::{OpsCtx, Scope};

pub use self::kind_path::{REPOSITORY_KIND_PATHS, RepositoryKindPath};

use crate::AppState;
use crate::api::problem::ApiError;
use crate::auth::identity::Identity;
use crate::config::{FIELD_MANAGER, UiConfig};

mod extract;
mod paging;
pub mod repository_refs;
mod views;

pub use extract::{UiPath, UiQuery};
pub use paging::{list_too_large, paginate};
pub use views::{
    condition_view, conditions_view, covering_maintenances, failing_since, gate_hits,
    gate_severity_view, manual_run_phase_label, origin_view, repo_phase_view, repo_ref_display,
    repository_replication_phase_view, restore_claim_phase_label, restore_phase_view, rfc3339,
    snapshot_phase_view, snapshot_replication_phase_view,
};

/// The namespace fallback for a request that named none and a deployment that
/// configured no operator namespace.
///
/// Only ever reaches an `OpsCtx.namespace`, which is used for *single-object*
/// operations the read API does not perform — every list here is either
/// explicitly namespaced or [`Scope::All`]. It exists so the field is never a
/// lie rather than because anything reads it.
const DEFAULT_NAMESPACE: &str = "default";

/// The whole read API, relative to its mount point.
///
/// Task 8 mounts this under `/api/v1` behind the identity middleware; nothing
/// here is reachable without an [`Identity`] in the request extensions.
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(me::router())
        .merge(namespaces::router())
        .merge(overview::router())
        .merge(graph::router())
        .merge(status::router())
        .merge(repositories::router())
        .merge(snapshots::router())
        .merge(policies::router())
        .merge(schedules::router())
        .merge(restores::router())
        .merge(maintenance::router())
        .merge(replications::router())
        .merge(doctor::router())
        .merge(gates::router())
        .merge(events::router())
}

/// The `?namespace=` every list endpoint accepts.
///
/// Absent means cluster-wide, which is not the same as "the operator's
/// namespace": a fleet view that silently narrowed to one namespace would report
/// a healthy cluster while another namespace burned.
///
/// `deny_unknown_fields`, like every read query in this crate: a filter that is
/// silently ignored is worse than no filter, because the caller reads the
/// unnarrowed answer as the narrowed one. A typo is a 400 `invalid-query`
/// naming the parameter.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamespaceQuery {
    /// Restrict the listing to this namespace; absent lists cluster-wide.
    #[serde(default)]
    pub namespace: Option<String>,
}

/// Build the impersonating client for `id`.
///
/// The two ways this fails are already classified by
/// [`ClientBuildError`](crate::auth::impersonate::ClientBuildError) — an identity
/// that cannot be expressed as impersonation headers, and a `kube::Config` the
/// UI itself cannot turn into a client — and `problem.rs` maps both, so this is
/// a `?`-shaped wrapper rather than a second opinion about what went wrong.
///
/// # Errors
///
/// [`ApiError`] when the client cannot be built.
pub fn client_for(app: &AppState, id: &Identity) -> Result<kube::Client, ApiError> {
    Ok(app.auth.clients.client_for(id)?)
}

/// The per-request [`OpsCtx`] the `kopiur_ops` helpers are threaded through.
///
/// `client` impersonates the caller, so anything `kopiur_ops` does with this
/// context is authorized against the human rather than against the UI. The
/// namespace is the request's when it named one, else the operator's, else
/// [`DEFAULT_NAMESPACE`]; the scope follows the same choice, so a `?namespace=`
/// narrows lists and its absence means the whole fleet.
pub fn ops_ctx(cfg: &UiConfig, client: kube::Client, namespace: Option<&str>) -> OpsCtx {
    let scope = match namespace {
        Some(ns) => Scope::Namespace(ns.to_string()),
        None => Scope::All,
    };
    let namespace = namespace
        .map(str::to_string)
        .or_else(|| cfg.operator_namespace.clone())
        .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string());
    OpsCtx {
        client,
        namespace,
        scope,
        field_manager: FIELD_MANAGER.to_string(),
    }
}

/// [`ops_ctx`] for the one namespace a request names, speaking as the caller.
///
/// The one namespaced builder every surface (actions, browse) shares, so a
/// client that cannot be built reports the same `client-build` problem
/// everywhere: [`client_for`] routes it through `From<ClientBuildError>`.
///
/// Built per request and never held in [`AppState`]: the client it carries
/// impersonates the caller, so a cached or shared one would act as a
/// different person.
///
/// # Errors
///
/// [`ApiError`] when the caller's client cannot be built.
pub(crate) fn ops_ctx_in(
    app: &AppState,
    id: &Identity,
    namespace: &str,
) -> Result<OpsCtx, ApiError> {
    Ok(ops_ctx(&app.cfg, client_for(app, id)?, Some(namespace)))
}

#[cfg(test)]
mod tests;

/// Router-level tests that a rejection *before any handler runs* is still a
/// problem document.
///
/// These build the real stack — the identity middleware in front of
/// [`router`] — because that is the only way the ordering is honest: extractors
/// run in declaration order, so `CurrentIdentity` resolves first and a test
/// without the middleware would 500 on identity and never reach the query.
#[cfg(test)]
mod extractor_rejection_tests;

/// Whole handlers against a stand-in API server.
#[cfg(test)]
mod handler_tests;
