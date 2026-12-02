//! Graceful hand-off on shutdown ([`release`]).

use k8s_openapi::api::coordination::v1::Lease;
use kube::Client;
use kube::api::{Api, PostParams};

use super::RELEASE_TIMEOUT;
use crate::config::LeaderElection;

/// Best-effort graceful release on shutdown: clear `holderIdentity` (CAS) so
/// the successor's very next poll sees an unheld Lease and claims it
/// immediately, instead of every rolling upgrade stalling reconciliation for
/// the full lease duration. Failures are logged and swallowed — the process is
/// exiting either way, and the Lease then just ages out as usual.
pub async fn release(client: &Client, cfg: &LeaderElection, identity: &str) {
    let api: Api<Lease> = Api::namespaced(client.clone(), &cfg.namespace);
    let released = async {
        let Some(mut lease) = api.get_opt(&cfg.lease_name).await? else {
            return Ok::<_, kube::Error>(false);
        };
        let holder = lease
            .spec
            .as_ref()
            .and_then(|s| s.holder_identity.as_deref());
        if holder != Some(identity) {
            return Ok(false);
        }
        let mut spec = lease.spec.clone().unwrap_or_default();
        spec.holder_identity = None;
        spec.renew_time = None;
        lease.spec = Some(spec);
        api.replace(&cfg.lease_name, &PostParams::default(), &lease)
            .await?;
        Ok(true)
    };
    match tokio::time::timeout(RELEASE_TIMEOUT, released).await {
        Ok(Ok(true)) => {
            tracing::info!(lease = %cfg.lease_name, "released leader lease on shutdown")
        }
        Ok(Ok(false)) => {}
        Ok(Err(e)) => {
            tracing::warn!(error = %e, lease = %cfg.lease_name, "could not release leader lease")
        }
        Err(_elapsed) => tracing::warn!(
            lease = %cfg.lease_name,
            timeout_secs = RELEASE_TIMEOUT.as_secs(),
            "releasing the leader lease timed out; the next leader takes over once it expires"
        ),
    }
}
