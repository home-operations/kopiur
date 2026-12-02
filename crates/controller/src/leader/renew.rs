//! Keeping the Lease once elected: [`spawn_renewal`]'s loop of bounded
//! [`renew_round`]s, each a retried series of [`renew_attempt`]s, and the
//! [`LeadershipLost`] verdict it ends with.

use std::time::Duration;

// tokio's Instant, not std's: identical monotonic semantics at runtime, but
// paused-test-aware — the renewal-deadline tests drive it with virtual time.
use tokio::time::Instant;

use k8s_openapi::api::coordination::v1::Lease;
use kube::Client;
use kube::api::Api;

use super::RENEW_ATTEMPT_TIMEOUT;
use super::cas::act_on_observation;
use super::decision::{Observation, lease_view};
use crate::config::{LeaderElection, LeaseTimings};

/// Why leadership ended. The two cases have genuinely different remedies —
/// a peer is already leading (nothing to re-take) versus we simply lost contact
/// (the Lease may well still be ours) — so they are separate variants and the
/// caller matches exhaustively rather than treating "not leading" as one blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeadershipLost {
    /// The Lease verifiably no longer names us: a foreign `holderIdentity` was
    /// OBSERVED, or another replica won the create race on a deleted Lease.
    /// Someone else leads; this replica must stop and stay stopped.
    ToPeer {
        /// The observed foreign `holderIdentity`, or `None` when the Lease was
        /// recreated by a peer we never got to see.
        holder: Option<String>,
    },
    /// A full [`RENEW_DEADLINE`](super::RENEW_DEADLINE) window closed without a successful write. We
    /// do not know who holds the Lease — only that we can no longer PROVE we
    /// do, which is reason enough to stop reconciling.
    RenewFailed {
        /// How many attempts the round made before the window closed.
        attempts: u32,
        /// The last failure seen, for the abdication log.
        last_error: String,
        /// The instant a standby could FIRST claim this Lease: one
        /// `lease_duration` after our last successful renew, because that renew
        /// reset every observer's staleness clock.
        ///
        /// This is the hard edge of the no-split-brain invariant. Everything
        /// this replica does before it — including [`reconfirm`](super::reconfirm) — is provably
        /// exclusive; anything after it is not. Note how little is left: the
        /// renew round already spent `renew_period + renew_deadline` of the
        /// budget, so the remainder is only the const-asserted MARGIN (~3s at
        /// the defaults), not a fresh interval.
        safe_until: Instant,
    },
}

/// Outcome of one [`renew_round`].
pub(super) enum RoundOutcome {
    /// `renewTime` was re-stamped; leadership continues.
    Renewed,
    Lost(LeadershipLost),
}

/// One renew round: keep attempting until the Lease is re-stamped or the
/// [`RENEW_DEADLINE`](super::RENEW_DEADLINE) window closes. Mirrors client-go's
/// `PollImmediateUntil(RetryPeriod, tryAcquireOrRenew, timeoutCtx(RenewDeadline))`.
///
/// **The window is a budget for the round, and each attempt is bounded by what
/// is LEFT of it.** Getting this wrong is how #319 happened: the previous
/// implementation used `RENEW_DEADLINE` as both the per-attempt timeout and the
/// abdication budget, and charged the inter-attempt sleep against that same
/// budget — so a stalled attempt tripped the timeout at `RENEW_PERIOD +
/// RENEW_DEADLINE`, which is unconditionally past the budget. The retry branch
/// was unreachable for every slow failure, and one 10-second hiccup killed the
/// process. Fast failures retried; slow ones never did.
///
/// Note what this alone does NOT fix: dropping a request future (which is all a
/// `tokio::time::timeout` does) leaves a wedged HTTP/2 connection sitting in
/// hyper's pool, so a retry would go straight back onto it. Retrying only helps
/// because the election rides a dedicated client whose short `read_timeout`
/// turns a stalled connection into a transport error, and a transport error is
/// what actually evicts the connection. See `startup/clients.rs`.
pub(super) async fn renew_round(
    api: &Api<Lease>,
    lease_name: &str,
    identity: &str,
    observation: &mut Observation,
    timings: LeaseTimings,
    safe_until: Instant,
    metrics: Option<&crate::metrics::Metrics>,
) -> RoundOutcome {
    let window_closes = Instant::now() + timings.renew_deadline;
    let mut attempts: u32 = 0;
    let mut last_error = String::from("no attempt completed");

    loop {
        let remaining = window_closes.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return RoundOutcome::Lost(LeadershipLost::RenewFailed {
                attempts,
                last_error,
                safe_until,
            });
        }
        attempts += 1;

        match renew_attempt(
            api,
            lease_name,
            identity,
            observation,
            remaining,
            timings,
            metrics,
        )
        .await
        {
            AttemptOutcome::Renewed => return RoundOutcome::Renewed,
            AttemptOutcome::LostToPeer { holder } => {
                return RoundOutcome::Lost(LeadershipLost::ToPeer { holder });
            }
            AttemptOutcome::Retryable(why) => {
                tracing::warn!(lease = %lease_name, reason = %why, "lease renew failed; retrying");
                last_error = why;
            }
        }

        // Retry cadence, clamped so a sleep can never overrun the window.
        let remaining = window_closes.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            tokio::time::sleep(timings.retry_period.min(remaining)).await;
        }
    }
}

/// What one renew attempt concluded. Separated from [`renew_round`] so the
/// per-attempt classification is a flat, exhaustive match instead of nested
/// arms inside the retry loop.
enum AttemptOutcome {
    /// `renewTime` re-stamped; the round is done.
    Renewed,
    /// The Lease verifiably names someone else — terminal, not retryable.
    LostToPeer { holder: Option<String> },
    /// Anything the round should try again inside its window, carrying the
    /// description for the abdication log.
    Retryable(String),
}

/// One bounded GET-then-CAS attempt at re-stamping the Lease, timed for
/// `kopiur_leader_renew_duration_seconds`.
async fn renew_attempt(
    api: &Api<Lease>,
    lease_name: &str,
    identity: &str,
    observation: &mut Observation,
    remaining: Duration,
    timings: LeaseTimings,
    metrics: Option<&crate::metrics::Metrics>,
) -> AttemptOutcome {
    let attempt = async {
        let observed = api.get_opt(lease_name).await?;
        let unchanged_for = observation.track(lease_view(&observed));
        let holder = observed
            .as_ref()
            .and_then(|l| l.spec.as_ref())
            .and_then(|s| s.holder_identity.clone());
        let won =
            act_on_observation(api, lease_name, identity, observed, unchanged_for, timings).await?;
        Ok::<_, kube::Error>((won, holder))
    };

    // Two bounds, and both matter. `remaining` stops an attempt outspending the
    // budget it draws from; RENEW_ATTEMPT_TIMEOUT stops a single hung attempt
    // swallowing the whole budget, which would leave the round with one
    // connection attempt and no way to replace a wedged connection.
    let bound = RENEW_ATTEMPT_TIMEOUT.min(remaining);
    let started = Instant::now();
    let outcome = tokio::time::timeout(bound, attempt).await;

    // Every attempt is timed, successful or not: a renew-latency histogram
    // creeping toward the deadline is the leading indicator #319 had no way to
    // surface. `reason` is a closed set — it is a metric label.
    let reason = match &outcome {
        Ok(Ok((true, _))) => None,
        Ok(Ok((false, _))) => Some("conflict"),
        Ok(Err(_)) => Some("transport"),
        Err(_) => Some("stalled"),
    };
    if let Some(metrics) = metrics {
        metrics.record_leader_renew(started.elapsed().as_secs_f64(), reason);
    }

    match outcome {
        Ok(Ok((true, _))) => AttemptOutcome::Renewed,
        // Rejected write. Loss is VERIFIED, not inferred: only an observed
        // foreign holder ends leadership — a CAS 409 while the Lease still names
        // us is a spurious concurrent write (someone `kubectl annotate`d it).
        Ok(Ok((false, holder))) => match holder.as_deref() {
            Some(h) if h == identity => {
                AttemptOutcome::Retryable("concurrent write while we still hold the Lease".into())
            }
            _ => AttemptOutcome::LostToPeer { holder },
        },
        Ok(Err(e)) => AttemptOutcome::Retryable(e.to_string()),
        Err(_elapsed) => AttemptOutcome::Retryable(format!(
            "no response within {}s",
            bound.as_secs_f32().round()
        )),
    }
}

/// Keep renewing the Lease we hold. The returned task completes **only when
/// leadership is lost**, and says which way (see [`LeadershipLost`]).
///
/// The caller must stop reconciling the moment this resolves — continuing
/// without the Lease is a split-brain double-reconcile.
pub fn spawn_renewal(
    client: Client,
    cfg: LeaderElection,
    identity: String,
    metrics: Option<crate::metrics::Metrics>,
) -> tokio::task::JoinHandle<LeadershipLost> {
    tokio::spawn(async move {
        let api: Api<Lease> = Api::namespaced(client, &cfg.namespace);
        let mut observation = Observation::new();
        // We were just elected, so the Lease is fresh as of now. Every observer's
        // staleness clock resets on each successful renew, so this is what the
        // "earliest a peer may claim" edge is measured from.
        let mut last_renewed = Instant::now();
        loop {
            // Between SUCCESSFUL rounds only, and deliberately OUTSIDE the
            // renew window: charging this sleep against the abdication budget
            // is precisely what made the previous implementation abdicate on
            // its first slow attempt.
            tokio::time::sleep(cfg.timings.renew_period).await;

            match renew_round(
                &api,
                &cfg.lease_name,
                &identity,
                &mut observation,
                cfg.timings,
                last_renewed + cfg.timings.lease_duration,
                metrics.as_ref(),
            )
            .await
            {
                RoundOutcome::Renewed => last_renewed = Instant::now(),
                RoundOutcome::Lost(lost) => {
                    if let Some(metrics) = &metrics {
                        metrics.set_leader(false);
                    }
                    match &lost {
                        LeadershipLost::ToPeer { holder } => tracing::error!(
                            lease = %cfg.lease_name,
                            identity = %identity,
                            holder = holder.as_deref().unwrap_or("<none>"),
                            "leader lease lost to another replica"
                        ),
                        LeadershipLost::RenewFailed {
                            attempts,
                            last_error,
                            ..
                        } => tracing::error!(
                            lease = %cfg.lease_name,
                            identity = %identity,
                            attempts,
                            window_secs = cfg.timings.renew_deadline.as_secs(),
                            last_error = %last_error,
                            "could not renew the leader lease within the renew window; abdicating"
                        ),
                    }
                    return lost;
                }
            }
        }
    })
}
