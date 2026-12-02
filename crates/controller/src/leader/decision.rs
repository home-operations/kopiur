//! The pure half of the election: [`decide`] over an observed Lease, the
//! skew-immune [`Observation`] clock, and the Lease-spec builders the CAS
//! writes stamp. No IO here — the whole protocol's correctness is
//! table-testable from this module.

use std::time::Duration;

// tokio's Instant, not std's: identical monotonic semantics at runtime, but
// paused-test-aware — the renewal-deadline tests drive it with virtual time.
use tokio::time::Instant;

use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;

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
pub(super) struct Observation {
    seen: Option<(Option<String>, Option<Timestamp>)>,
    since: Instant,
}

impl Observation {
    pub(super) fn new() -> Self {
        Observation {
            seen: None,
            since: Instant::now(),
        }
    }

    /// Record the current view; returns how long it has been unchanged.
    pub(super) fn track(&mut self, current: (Option<String>, Option<Timestamp>)) -> Duration {
        if self.seen.as_ref() != Some(&current) {
            self.seen = Some(current);
            self.since = Instant::now();
        }
        self.since.elapsed()
    }
}

/// The observed `(holder, renewTime)` view used by [`Observation::track`].
pub(super) fn lease_view(lease: &Option<Lease>) -> (Option<String>, Option<Timestamp>) {
    match lease.as_ref().and_then(|l| l.spec.as_ref()) {
        Some(spec) => (
            spec.holder_identity.clone(),
            spec.renew_time.as_ref().map(|t| t.0),
        ),
        None => (None, None),
    }
}

pub(super) fn claimed_spec(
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
