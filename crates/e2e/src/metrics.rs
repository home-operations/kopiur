//! Scraping the controller's `/metrics`, and refusing to when the answer
//! would be ambiguous.

use k8s_openapi::api::apps::v1::Deployment;
use kube::{Api, Client};

use crate::E2E_NAMESPACE;
use crate::consts::CONTROLLER_DEPLOYMENT;

/// Whether a scrape through the metrics Service reaches ONE well-defined pod,
/// given the controller Deployment's `spec.replicas` and `status.replicas`.
///
/// The operator's counters are per-pod and the Service proxy picks an endpoint
/// at random, so with two pods two consecutive scrapes can come from different
/// processes: a standby reports zeros, the leader its whole history, and a
/// delta between them is noise of either sign. (Found live: a failed
/// `leader_election` run left two replicas, and `steady_state` then reported
/// "4525 Repository reconciles in 45s" on one try and a delta of -4397 on the
/// next — a hot loop that never existed.) Pure.
///
/// # Errors
///
/// When more than one replica is desired or present, naming the fix.
pub fn single_scrape_target(
    spec_replicas: Option<i32>,
    status_replicas: Option<i32>,
) -> Result<(), String> {
    let desired = spec_replicas.unwrap_or(1);
    let present = status_replicas.unwrap_or(0);
    if desired <= 1 && present <= 1 {
        return Ok(());
    }
    Err(format!(
        "deployment/{CONTROLLER_DEPLOYMENT} has spec.replicas={desired}, status.replicas={present}: \
         the operator's metrics are per-pod and the Service proxy answers from a random one, so \
         a scrape now is not comparable with the next. An earlier scenario scaled the operator \
         and did not scale it back (or a rollout is still in flight). Fix: \
         `kubectl -n {E2E_NAMESPACE} scale deployment/{CONTROLLER_DEPLOYMENT} --replicas=1`, wait \
         for the rollout, and re-run"
    ))
}

/// Scrape the controller's `/metrics` through the API server's Service-proxy
/// subresource (no port-forward / `ws` feature needed). The chart names the
/// controller metrics Service `kopiur-controller-metrics` on port 8081.
///
/// # Errors
///
/// When the operator is not at exactly one replica ([`single_scrape_target`]),
/// or the Deployment read or the scrape itself fails.
pub async fn scrape_controller_metrics(client: &Client) -> anyhow::Result<String> {
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let deployment = deployments.get(CONTROLLER_DEPLOYMENT).await?;
    single_scrape_target(
        deployment.spec.as_ref().and_then(|s| s.replicas),
        deployment.status.as_ref().and_then(|s| s.replicas),
    )
    .map_err(anyhow::Error::msg)?;
    let path = format!(
        "/api/v1/namespaces/{E2E_NAMESPACE}/services/kopiur-controller-metrics:8081/proxy/metrics"
    );
    let req = http::Request::get(path).body(Vec::new())?;
    Ok(client.request_text(req).await?)
}

#[cfg(test)]
mod tests;
