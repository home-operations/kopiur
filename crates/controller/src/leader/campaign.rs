//! Winning the Lease: [`acquire`] campaigns on the standby cadence until this
//! replica holds it (or degrades on a missing-RBAC 403).

use k8s_openapi::api::coordination::v1::Lease;
use kube::Client;
use kube::api::Api;

use super::CAMPAIGN_TIMEOUT;
use super::cas::act_on_observation;
use super::decision::{Observation, lease_view};
use crate::config::LeaderElection;

/// Outcome of [`acquire`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquired {
    /// This replica holds the Lease; the caller must run [`spawn_renewal`](super::spawn_renewal).
    Leading,
    /// The operator lacks leases RBAC (403): running WITHOUT election, loudly.
    /// This is upgrade compatibility, not a feature — every already-released
    /// chart stamps `--leader-elect=true` with no leases RBAC, so a fatal 403
    /// would crash-loop plain image-only upgrades. Degrading reproduces the
    /// previous release's exact (no-election) behavior.
    Degraded,
}

/// What one bounded campaign attempt concluded, classified so [`acquire`]'s
/// loop is a flat, exhaustive match instead of nested arms.
enum CampaignStep {
    /// The CAS write landed: this replica now holds the Lease.
    Elected,
    /// A live peer holds the Lease (or won the write race): stand by.
    Standby,
    /// 403 on the Lease — the ServiceAccount has no leases RBAC.
    Forbidden,
    /// A transient failure (already logged): retry on the standby cadence.
    Retry,
}

/// Block until this replica holds the election Lease (or the RBAC to elect is
/// missing — see [`Acquired::Degraded`]). Other API errors are transient (API
/// server restart, network) and retried on the standby cadence.
pub async fn acquire(
    client: &Client,
    cfg: &LeaderElection,
    identity: &str,
    metrics: Option<&crate::metrics::Metrics>,
) -> Acquired {
    let api: Api<Lease> = Api::namespaced(client.clone(), &cfg.namespace);
    tracing::info!(
        lease = %cfg.lease_name,
        namespace = %cfg.namespace,
        identity,
        "leader election enabled; campaigning"
    );
    // Publish 0 while campaigning so a standby reports "not leader" rather than
    // an absent series — `absent()` cannot tell a standby from a dead pod.
    publish_leader(metrics, false);
    let mut observation = Observation::new();
    let mut standby_logged = false;
    loop {
        match campaign_attempt(&api, cfg, identity, &mut observation).await {
            CampaignStep::Elected => {
                tracing::info!(lease = %cfg.lease_name, identity, "elected leader");
                publish_leader(metrics, true);
                return Acquired::Leading;
            }
            CampaignStep::Standby => {
                if !standby_logged {
                    tracing::info!(
                        lease = %cfg.lease_name,
                        "another replica leads; standing by (probes stay up, reconcilers idle)"
                    );
                    standby_logged = true;
                }
            }
            CampaignStep::Forbidden => {
                log_rbac_degraded(cfg);
                return Acquired::Degraded;
            }
            CampaignStep::Retry => {}
        }
        tokio::time::sleep(cfg.timings.retry_period).await;
    }
}

/// One bounded observe → decide → CAS-write campaign attempt. Timeouts and
/// transient API errors are logged here and reported as [`CampaignStep::Retry`].
async fn campaign_attempt(
    api: &Api<Lease>,
    cfg: &LeaderElection,
    identity: &str,
    observation: &mut Observation,
) -> CampaignStep {
    let attempt = async {
        let observed = api.get_opt(&cfg.lease_name).await?;
        let unchanged_for = observation.track(lease_view(&observed));
        act_on_observation(
            api,
            &cfg.lease_name,
            identity,
            observed,
            unchanged_for,
            cfg.timings,
        )
        .await
    };
    // Bounded like the renew attempts: an unbounded await here inherits the
    // shared client's watch-sized read timeout, so a stalled apiserver would
    // pin a starting replica in not-ready for minutes rather than letting it
    // retry on the standby cadence.
    let outcome = match tokio::time::timeout(CAMPAIGN_TIMEOUT, attempt).await {
        Ok(outcome) => outcome,
        Err(_elapsed) => {
            tracing::warn!(
                lease = %cfg.lease_name,
                timeout_secs = CAMPAIGN_TIMEOUT.as_secs(),
                "lease check produced no response before the attempt deadline; retrying"
            );
            return CampaignStep::Retry;
        }
    };
    match outcome {
        Ok(true) => CampaignStep::Elected,
        Ok(false) => CampaignStep::Standby,
        Err(kube::Error::Api(e)) if e.code == 403 => CampaignStep::Forbidden,
        Err(e) => {
            tracing::warn!(error = %e, lease = %cfg.lease_name, "lease check failed; retrying");
            CampaignStep::Retry
        }
    }
}

/// Record leadership on the leader gauge, when metrics are wired (`None` in tests).
fn publish_leader(metrics: Option<&crate::metrics::Metrics>, leading: bool) {
    if let Some(metrics) = metrics {
        metrics.set_leader(leading);
    }
}

/// The loud, actionable log for the missing-leases-RBAC degrade path.
fn log_rbac_degraded(cfg: &LeaderElection) {
    tracing::error!(
        lease = %cfg.lease_name,
        namespace = %cfg.namespace,
        "cannot access the leader-election Lease (403); running without leader \
         election, which is only safe with one replica. Fix: give the ServiceAccount \
         get/create/update on coordination.k8s.io leases (upgrade the chart), or \
         disable leader election"
    );
}
