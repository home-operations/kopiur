//! Lease-based leader election (`--leader-elect`).
//!
//! kube-rs has no built-in election, so this is the standard Kubernetes
//! `coordination.k8s.io/v1` Lease protocol, hand-rolled thin over a **pure,
//! unit-tested decision** ([`decide`]): a replica claims the Lease when it is
//! unheld or has gone unchanged past the lease duration, renews it on a fixed
//! cadence while it leads, and stands by otherwise. Writes are compare-and-swap
//! (`replace` with the observed `resourceVersion`; create races surface as
//! 409s), so two replicas can never both conclude they won the same
//! observation.
//!
//! Three deliberate properties, each matching client-go's leaderelection:
//!
//! - **Skew-immune expiry.** A foreign Lease is judged expired by how long WE
//!   have observed it unchanged (a local, monotonic clock via
//!   [`Observation`]), never by comparing the holder's wall-clock `renewTime`
//!   against ours — inter-node clock skew must not let a standby steal a live
//!   leader's Lease. The cost: a fresh process waits out one full lease
//!   duration before claiming a stale Lease (client-go does the same).
//! - **Renew window < lease duration.** [`RENEW_DEADLINE`] (10s) is a budget
//!   for a whole ROUND of attempts, not one attempt's timeout: a round retries
//!   on [`RETRY_PERIOD`] until it succeeds or the window closes, and each
//!   attempt is bounded by what is LEFT of the window so it can never outspend
//!   the budget it draws from. Only a full window with no successful write
//!   abdicates — always BEFORE any standby may consider the 15s Lease expired,
//!   so the "both sides reconcile" window cannot exist. The `RENEW_PERIOD`
//!   sleep between successful rounds sits deliberately OUTSIDE the budget;
//!   folding it in is what made one 10s hiccup fatal in #319.
//! - **Loss is verified, not inferred.** A rejected renew (CAS 409) re-observes
//!   the Lease before concluding anything: if the holder is still us it was a
//!   spurious concurrent write (someone `kubectl annotate`d the Lease) and the
//!   renew is simply retried; only an observed foreign holder ends leadership.
//!
//! Lifecycle contract:
//! - [`acquire`] blocks until this replica holds the Lease. The caller starts
//!   reconcilers only after it returns — a standby replica serves probes and
//!   `/metrics` but reconciles nothing. A 403 (missing leases RBAC) **degrades
//!   to running without election** with a loud error instead of crash-looping:
//!   every already-released chart stamps `--leader-elect=true` while granting
//!   no leases RBAC, so a fatal 403 would break plain image-only upgrades —
//!   and degrading is exactly the previous release's (no-election) behavior.
//! - [`spawn_renewal`]'s task completes **only when leadership is lost**, and
//!   reports WHICH way via [`LeadershipLost`]. The caller must stop reconciling
//!   immediately either way; what it does next depends on the variant.
//!   [`LeadershipLost::ToPeer`] means a peer verifiably leads, so the only
//!   correct move is to exit. [`LeadershipLost::RenewFailed`] means we merely
//!   lost contact, so [`reconfirm`] gets one chance — inside the remaining
//!   margin, never past it — to PROVE the Lease never left our hands, and the
//!   process keeps its informer caches warm instead of paying a full cold-start
//!   re-LIST. Failing that it exits. A duplicated mover Job is a real cost; so
//!   is a restart storm that re-LISTs the whole cluster fifteen times a day.
//! - [`release`] clears the holder on graceful shutdown so the successor
//!   claims the Lease immediately instead of waiting out the full duration on
//!   every rolling upgrade.

use std::time::Duration;

// tokio's Instant, not std's: identical monotonic semantics at runtime, but
// paused-test-aware — the renewal-deadline tests drive it with virtual time.
use tokio::time::Instant;

use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;
use kube::Client;
use kube::api::{Api, ObjectMeta, PostParams};

use crate::config::{LeaderElection, LeaseTimings};

/// How long a held Lease is honored without an observed change before another
/// replica may claim it. Upstream (client-go / controller-runtime) default.
pub const LEASE_DURATION: Duration = Duration::from_secs(15);
/// The renew WINDOW: how long a leader keeps retrying a failed renew before
/// abdicating. Strictly less than [`LEASE_DURATION`] — the deposed leader must
/// stop reconciling BEFORE any standby may consider the Lease expired.
///
/// This is a budget for a whole round of attempts, NOT a single attempt's
/// timeout. See [`renew_round`] for why conflating the two is a bug.
pub const RENEW_DEADLINE: Duration = Duration::from_secs(10);
/// Cadence at which a healthy leader re-stamps `renewTime`, slept BETWEEN
/// successful rounds and deliberately outside the [`RENEW_DEADLINE`] budget.
pub const RENEW_PERIOD: Duration = Duration::from_secs(2);
/// Cadence for standby re-checks and for renew retries inside a round.
pub const RETRY_PERIOD: Duration = Duration::from_secs(2);
/// Cap on ONE renew attempt, independent of how much of the window is left.
///
/// Without it a hung attempt swallows the entire [`RENEW_DEADLINE`] budget and
/// the round makes exactly one connection attempt — useless precisely when it
/// matters, because replacing a wedged connection requires trying again.
///
/// Must exceed [`crate::config::KUBE_CLIENT_ELECTION_READ_TIMEOUT`] so a real
/// transport error wins this race: a transport error EVICTS the poisoned
/// connection from hyper's pool, whereas this timeout only drops the request
/// future and leaves the connection sitting there to swallow the retry too.
pub const RENEW_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(6);
/// Bound on one campaign attempt in [`acquire`]. Not a correctness bound the
/// way [`RENEW_DEADLINE`] is — nothing is at risk while we are not leading —
/// but without it a stalled apiserver holds the pod not-ready for the client's
/// full read timeout (minutes) instead of retrying on the standby cadence.
pub const CAMPAIGN_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on the best-effort [`release`]. Deliberately short: release runs in the
/// SIGTERM path, and overrunning `terminationGracePeriodSeconds` gets the
/// process SIGKILLed with the Lease still held — the successor then waits out a
/// full [`LEASE_DURATION`], which is the exact stall release exists to prevent.
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

// The no-split-brain invariant, enforced at compile time rather than left to a
// test: worst-case abdication is one full RENEW_PERIOD sleep plus one full
// RENEW_DEADLINE window, and that must land strictly inside LEASE_DURATION or a
// standby could claim the Lease while the old leader is still reconciling.
const _: () = assert!(
    RENEW_PERIOD.as_millis() + RENEW_DEADLINE.as_millis() < LEASE_DURATION.as_millis(),
    "RENEW_PERIOD + RENEW_DEADLINE must be < LEASE_DURATION (see the module docs)"
);
const _: () = assert!(
    RETRY_PERIOD.as_millis() < RENEW_DEADLINE.as_millis(),
    "RETRY_PERIOD must fit inside the renew window or a round gets one attempt"
);
const _: () = assert!(
    RENEW_ATTEMPT_TIMEOUT.as_millis() < RENEW_DEADLINE.as_millis(),
    "one attempt must not be able to consume the whole renew window"
);
const _: () = assert!(
    RENEW_ATTEMPT_TIMEOUT.as_millis()
        > crate::config::KUBE_CLIENT_ELECTION_READ_TIMEOUT.as_millis(),
    "a transport error must beat this timeout — only the former evicts the connection"
);

/// What this replica should do about the Lease it just observed. Pure output
/// of [`decide`]; the IO layer maps it onto create/replace calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The Lease is unheld or expired: claim it (bumping `leaseTransitions`).
    Claim,
    /// We already hold it: re-stamp `renewTime`.
    Renew,
    /// Someone else holds a live Lease: wait and re-check.
    Standby,
}

/// The election decision, pure over the observed Lease state so the whole
/// protocol's correctness is table-testable without a cluster.
///
/// `observed_unchanged_for` is how long this process has watched the Lease's
/// `(holder, renewTime)` stay identical, measured on OUR monotonic clock
/// ([`Observation`]) — deliberately not the holder's wall-clock `renewTime`,
/// which clock skew could make look arbitrarily stale (or fresh).
pub fn decide(
    holder: Option<&str>,
    identity: &str,
    observed_unchanged_for: Duration,
    lease_duration: Duration,
) -> Decision {
    match holder {
        Some(h) if h == identity => Decision::Renew,
        Some(_) => {
            if observed_unchanged_for > lease_duration {
                Decision::Claim
            } else {
                Decision::Standby
            }
        }
        None => Decision::Claim,
    }
}

/// The `(holder, renewTime)` view of a Lease this process last saw, plus WHEN
/// (monotonic) it last saw it change — the skew-immune expiry clock.
#[derive(Debug)]
struct Observation {
    seen: Option<(Option<String>, Option<Timestamp>)>,
    since: Instant,
}

impl Observation {
    fn new() -> Self {
        Observation {
            seen: None,
            since: Instant::now(),
        }
    }

    /// Record the current view; returns how long it has been unchanged.
    fn track(&mut self, current: (Option<String>, Option<Timestamp>)) -> Duration {
        if self.seen.as_ref() != Some(&current) {
            self.seen = Some(current);
            self.since = Instant::now();
        }
        self.since.elapsed()
    }
}

/// One decision → CAS-write attempt against an already-observed Lease.
/// `Ok(true)` iff this replica holds the Lease after the attempt. Conflicts
/// (another writer won the same race) are `Ok(false)`, not errors — the loop
/// re-observes and decides again.
async fn act_on_observation(
    api: &Api<Lease>,
    lease_name: &str,
    identity: &str,
    observed: Option<Lease>,
    observed_unchanged_for: Duration,
    timings: LeaseTimings,
) -> kube::Result<bool> {
    let now = Timestamp::now();
    match observed {
        None => {
            let lease = Lease {
                metadata: ObjectMeta {
                    name: Some(lease_name.to_string()),
                    ..Default::default()
                },
                spec: Some(claimed_spec(identity, now, 1, timings.lease_duration)),
            };
            match api.create(&PostParams::default(), &lease).await {
                Ok(_) => Ok(true),
                // Another replica created it between our get and create.
                Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                Err(e) => Err(e),
            }
        }
        Some(mut lease) => {
            let spec = lease.spec.clone().unwrap_or_default();
            let holder = spec.holder_identity.as_deref();
            match decide(
                holder,
                identity,
                observed_unchanged_for,
                timings.lease_duration,
            ) {
                Decision::Standby => Ok(false),
                Decision::Renew => {
                    let mut renewed = spec;
                    renewed.renew_time = Some(MicroTime(now));
                    lease.spec = Some(renewed);
                    match api
                        .replace(lease_name, &PostParams::default(), &lease)
                        .await
                    {
                        Ok(_) => Ok(true),
                        Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                        Err(e) => Err(e),
                    }
                }
                Decision::Claim => {
                    let transitions = spec.lease_transitions.unwrap_or(0) + 1;
                    lease.spec = Some(claimed_spec(
                        identity,
                        now,
                        transitions,
                        timings.lease_duration,
                    ));
                    match api
                        .replace(lease_name, &PostParams::default(), &lease)
                        .await
                    {
                        Ok(_) => {
                            tracing::info!(
                                lease = lease_name,
                                identity,
                                transitions,
                                "claimed leader lease"
                            );
                            Ok(true)
                        }
                        // Lost the claim race to another replica.
                        Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }
}

/// The observed `(holder, renewTime)` view used by [`Observation::track`].
fn lease_view(lease: &Option<Lease>) -> (Option<String>, Option<Timestamp>) {
    match lease.as_ref().and_then(|l| l.spec.as_ref()) {
        Some(spec) => (
            spec.holder_identity.clone(),
            spec.renew_time.as_ref().map(|t| t.0),
        ),
        None => (None, None),
    }
}

fn claimed_spec(
    identity: &str,
    now: Timestamp,
    transitions: i32,
    lease_duration: Duration,
) -> LeaseSpec {
    LeaseSpec {
        holder_identity: Some(identity.to_string()),
        // Saturating, never `as`: an unchecked cast of an oversized duration
        // wraps to a negative or unrelated value, and the Lease would then
        // advertise expiry semantics this process does not enforce.
        // `LeaseTimings::validate` already caps this well inside i32 — belt and
        // braces, because the failure is silent and the field is a safety input
        // for every OTHER client reading the Lease.
        lease_duration_seconds: Some(i32::try_from(lease_duration.as_secs()).unwrap_or(i32::MAX)),
        acquire_time: Some(MicroTime(now)),
        renew_time: Some(MicroTime(now)),
        lease_transitions: Some(transitions),
        ..Default::default()
    }
}

/// Outcome of [`acquire`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquired {
    /// This replica holds the Lease; the caller must run [`spawn_renewal`].
    Leading,
    /// The operator lacks leases RBAC (403): running WITHOUT election, loudly.
    /// This is upgrade compatibility, not a feature — every already-released
    /// chart stamps `--leader-elect=true` with no leases RBAC, so a fatal 403
    /// would crash-loop plain image-only upgrades. Degrading reproduces the
    /// previous release's exact (no-election) behavior.
    Degraded,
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
    if let Some(metrics) = metrics {
        metrics.set_leader(false);
    }
    let mut observation = Observation::new();
    let mut standby_logged = false;
    loop {
        let attempt = async {
            let observed = api.get_opt(&cfg.lease_name).await?;
            let unchanged_for = observation.track(lease_view(&observed));
            act_on_observation(
                &api,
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
                tokio::time::sleep(cfg.timings.retry_period).await;
                continue;
            }
        };
        match outcome {
            Ok(true) => {
                tracing::info!(lease = %cfg.lease_name, identity, "elected leader");
                if let Some(metrics) = metrics {
                    metrics.set_leader(true);
                }
                return Acquired::Leading;
            }
            Ok(false) => {
                if !standby_logged {
                    tracing::info!(
                        lease = %cfg.lease_name,
                        "another replica leads; standing by (probes stay up, reconcilers idle)"
                    );
                    standby_logged = true;
                }
            }
            Err(kube::Error::Api(e)) if e.code == 403 => {
                tracing::error!(
                    lease = %cfg.lease_name,
                    namespace = %cfg.namespace,
                    "cannot access the leader-election Lease (403); running without leader \
                     election, which is only safe with one replica. Fix: give the ServiceAccount \
                     get/create/update on coordination.k8s.io leases (upgrade the chart), or \
                     disable leader election"
                );
                return Acquired::Degraded;
            }
            Err(e) => {
                tracing::warn!(error = %e, lease = %cfg.lease_name, "lease check failed; retrying");
            }
        }
        tokio::time::sleep(cfg.timings.retry_period).await;
    }
}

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
    /// A full [`RENEW_DEADLINE`] window closed without a successful write. We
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
        /// this replica does before it — including [`reconfirm`] — is provably
        /// exclusive; anything after it is not. Note how little is left: the
        /// renew round already spent `renew_period + renew_deadline` of the
        /// budget, so the remainder is only the const-asserted MARGIN (~3s at
        /// the defaults), not a fresh interval.
        safe_until: Instant,
    },
}

/// Outcome of one [`renew_round`].
enum RoundOutcome {
    /// `renewTime` was re-stamped; leadership continues.
    Renewed,
    Lost(LeadershipLost),
}

/// One renew round: keep attempting until the Lease is re-stamped or the
/// [`RENEW_DEADLINE`] window closes. Mirrors client-go's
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
/// what actually evicts the connection. See `startup.rs`.
async fn renew_round(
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
/// Deliberately NOT [`acquire`]. Acquire is for a process that holds nothing and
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

#[cfg(test)]
mod tests;
