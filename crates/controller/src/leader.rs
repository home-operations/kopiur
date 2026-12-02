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
//!   [`Observation`](decision::Observation)), never by comparing the holder's wall-clock `renewTime`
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

mod campaign;
mod cas;
mod decision;
mod handoff;
mod reconfirmation;
mod renew;

pub use campaign::{Acquired, acquire};
pub use decision::{Decision, decide};
pub use handoff::release;
pub use reconfirmation::{Reconfirmed, reconfirm};
pub use renew::{LeadershipLost, spawn_renewal};

#[cfg(test)]
use cas::act_on_observation;
#[cfg(test)]
use decision::Observation;

/// How long a held Lease is honored without an observed change before another
/// replica may claim it. Upstream (client-go / controller-runtime) default.
pub const LEASE_DURATION: Duration = Duration::from_secs(15);
/// The renew WINDOW: how long a leader keeps retrying a failed renew before
/// abdicating. Strictly less than [`LEASE_DURATION`] — the deposed leader must
/// stop reconciling BEFORE any standby may consider the Lease expired.
///
/// This is a budget for a whole round of attempts, NOT a single attempt's
/// timeout. See [`renew_round`](renew::renew_round) for why conflating the two is a bug.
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

#[cfg(test)]
mod tests;
