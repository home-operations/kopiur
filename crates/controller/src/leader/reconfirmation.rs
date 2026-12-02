//! Re-proving an unbroken hold after a failed renew round ([`reconfirm`]).

// tokio's Instant, not std's: identical monotonic semantics at runtime, but
// paused-test-aware — the renewal-deadline tests drive it with virtual time.
use tokio::time::Instant;

use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;
use kube::Client;
use kube::api::{Api, PostParams};

use super::RENEW_ATTEMPT_TIMEOUT;
use crate::config::LeaderElection;

/// Outcome of [`reconfirm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconfirmed {
    /// The Lease still named us and has been re-stamped. Our exclusive hold was
    /// never broken, so the reconcilers that kept running were never concurrent
    /// with a peer.
    StillOurs,
    /// Continuous ownership could NOT be proven. The caller must exit.
    Lost(String),
}

/// After a failed renew round, re-confirm that this replica **never stopped**
/// holding the Lease, and re-stamp it.
///
/// Deliberately NOT [`acquire`](super::acquire). Acquire is for a process that holds nothing and
/// runs nothing, so standing by when a peer leads is correct there. On this path
/// the reconcilers are STILL RUNNING — standing by would mean reconciling
/// underneath whoever now holds the Lease, an unbounded split brain rather than
/// a transient one.
///
/// **The proof.** Any takeover must overwrite `holderIdentity`, and this replica
/// writes nothing between losing contact and this call. So observing our own
/// identity still on the Lease *proves* no peer claimed in the interval — it is
/// not an inference from replica counts or elapsed time. Identity is the pod
/// name, so two live pods cannot collide on it. Anything else — a foreign
/// holder, an unheld Lease, a deleted Lease — is unprovable and therefore fatal.
///
/// Because the proof does not depend on how many replicas exist, this is correct
/// under HA too; it needs no replica-count precondition. An earlier revision
/// gated it on a "sole replica" pod count, which was both weaker (point-in-time:
/// a peer can start the instant after it answers) and actively harmful (its GET
/// + LIST spent the very margin below).
///
/// **`safe_until` is a hard edge, not a budget to restart.** It is the instant a
/// standby could first claim — one `lease_duration` after our last SUCCESSFUL
/// renew. The failed renew round already consumed `renew_period +
/// renew_deadline` of that, so what remains is only the const-asserted margin
/// (~3s at the defaults). Measuring a fresh `lease_duration` from *now* instead
/// would run ~12s past the point the invariant protects — reconciling while a
/// peer legitimately leads, which is precisely what the whole margin exists to
/// make impossible.
pub async fn reconfirm(
    client: &Client,
    cfg: &LeaderElection,
    identity: &str,
    safe_until: Instant,
) -> Reconfirmed {
    let api: Api<Lease> = Api::namespaced(client.clone(), &cfg.namespace);
    let give_up_at = safe_until;
    let mut last_error = String::from("no attempt completed");

    loop {
        let remaining = give_up_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Reconfirmed::Lost(format!(
                "could not reach the Lease before the safety margin ran out ({last_error}); a \
                 standby may now hold it"
            ));
        }

        let attempt = async {
            let observed = api.get_opt(&cfg.lease_name).await?;
            let Some(mut lease) = observed else {
                return Ok::<_, kube::Error>(Some(Reconfirmed::Lost(
                    "the Lease no longer exists; a peer may have recreated and claimed it"
                        .to_string(),
                )));
            };
            let mut spec = lease.spec.clone().unwrap_or_default();
            match spec.holder_identity.as_deref() {
                Some(h) if h == identity => {}
                other => {
                    return Ok(Some(Reconfirmed::Lost(format!(
                        "the Lease is now held by {}",
                        other.unwrap_or("<nobody>")
                    ))));
                }
            }
            // Still ours: re-stamp under the observed resourceVersion. A 409
            // means someone wrote concurrently — re-observe rather than assume.
            spec.renew_time = Some(MicroTime(Timestamp::now()));
            lease.spec = Some(spec);
            match api
                .replace(&cfg.lease_name, &PostParams::default(), &lease)
                .await
            {
                Ok(_) => Ok(Some(Reconfirmed::StillOurs)),
                Err(kube::Error::Api(e)) if e.code == 409 => Ok(None),
                Err(e) => Err(e),
            }
        };

        match tokio::time::timeout(RENEW_ATTEMPT_TIMEOUT.min(remaining), attempt).await {
            Ok(Ok(Some(outcome))) => return outcome,
            // 409: re-observe on the next pass.
            Ok(Ok(None)) => last_error = "concurrent write on the Lease".to_string(),
            Ok(Err(e)) => last_error = e.to_string(),
            Err(_elapsed) => last_error = "no response".to_string(),
        }

        let remaining = give_up_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            continue;
        }
        tokio::time::sleep(cfg.timings.retry_period.min(remaining)).await;
    }
}
