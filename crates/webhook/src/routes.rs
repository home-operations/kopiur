//! The axum router and HTTP plumbing for the admission webhook.
//!
//! ## Endpoint design: one mutating endpoint that also validates
//!
//! We expose a single `POST /admission` endpoint (with `POST /validate` and
//! `POST /mutate` as aliases for operators who prefer split registrations). The
//! admission API has no real benefit from splitting validate vs. mutate into two
//! server endpoints — both receive the same `AdmissionReview` and produce one
//! `AdmissionResponse`. Doing both in one handler keeps the *one-validator-two-callers*
//! contract intact (we run the api-crate validators and then apply defaulting patches
//! in the same code path) and avoids the ordering pitfalls of a mutate webhook whose
//! output a separate validate webhook must then re-accept. The Kubernetes
//! `MutatingWebhookConfiguration` can point all kopiur.home-operations.com kinds at `/admission`.
//!
//! Every response echoes the request `uid`. Any failure to even parse the review
//! body is answered with an `AdmissionResponse::invalid(...)` deny (fail closed)
//! rather than a bare HTTP 500, so the API server gets a structured rejection.

use crate::handlers;
use crate::metrics::WebhookMetrics;
use axum::{
    Router,
    extract::State,
    http::StatusCode,
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, AdmissionReview};
use std::sync::Arc;

/// Shared handler state. The `client` is optional: tests pass `None` and tenancy
/// checks that need it fail closed (deny with reason).
#[derive(Clone)]
pub struct AppState {
    /// Kubernetes client for tenancy resolution. `None` in tests (or with no
    /// kubeconfig) — tenancy checks then fail closed; pure validation still runs.
    pub client: Option<Client>,
    /// Admission metrics recorder feeding the webhook's `/metrics` endpoint.
    pub metrics: Arc<WebhookMetrics>,
}

/// Build the webhook router.
///
/// Pass `Some(client)` in production so `ClusterRepository` tenancy can be resolved
/// against live `ClusterRepository`/`Namespace` objects; pass `None` in tests (or
/// when no kubeconfig is available) — tenancy checks then deny with a fail-closed
/// reason, while all pure validation/defaulting still runs.
pub fn app(client: Option<Client>) -> Router {
    let state = Arc::new(AppState {
        client,
        metrics: Arc::new(WebhookMetrics::new()),
    });
    Router::new()
        .route("/admission", post(admission))
        .route("/validate", post(admission))
        .route("/mutate", post(admission))
        .route("/healthz", get(healthz))
        .route("/readyz", get(healthz))
        .route("/metrics", get(metrics))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

/// Prometheus exposition for the webhook's admission metrics.
async fn metrics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4")],
        state.metrics.gather(),
    )
}

/// The single admission handler: parse the review, dispatch on `kind`, respond.
async fn admission(
    State(state): State<Arc<AppState>>,
    Json(review): Json<AdmissionReview<DynamicObject>>,
) -> Response {
    // Extract the request via the canonical TryInto path, which copies the review's
    // TypeMeta onto the request so the response echoes the correct apiVersion/kind.
    // A review with no request is malformed; fail closed.
    let req: AdmissionRequest<DynamicObject> = match review.try_into() {
        Ok(req) => req,
        Err(_) => {
            tracing::warn!("admission review had no request body");
            return Json(
                AdmissionResponse::invalid("admission review contained no request").into_review(),
            )
            .into_response();
        }
    };

    let resp = handlers::dispatch(&req, state.client.as_ref()).await;
    state.metrics.record(&req.kind.kind, resp.allowed);
    Json(resp.into_review()).into_response()
}

#[cfg(test)]
mod tests;
