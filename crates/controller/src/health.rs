//! Repository index-blob health (ADR-0005 §13).
//!
//! kopia's content index is a set of "index blobs" that periodic maintenance
//! compacts. When maintenance stops keeping up — most often because a stale
//! maintenance-lease owner makes every run yield (see
//! `kopiur_mover::workspec::maintenance_restamp_target`) — the index-blob count
//! climbs unbounded and kopia eventually warns "Found too many index blobs (N)",
//! after which backups degrade.
//!
//! The bootstrap mover (and the in-process filesystem path) report the count via
//! `BootstrapResult.index_blob_count`. This module turns that count into a
//! non-blocking `IndexBlobHealth` condition + a one-shot Warning event when the
//! count crosses `spec.health.indexBlobWarnThreshold`. It is **informational**:
//! the repository stays `Ready`, so GitOps health gates are not tripped — too
//! many index blobs is a degradation, not an outage.

// ---------------------------------------------------------------------------
// Backend health probe (`spec.health.probe`) — default-on since #345.
//
// Part A (always-on safety invariant) + Part B (the periodic probe).
// A vanished/unreachable backend is surfaced as the `BackendReachable`
// condition + a Warning event; what happens past `failureThreshold` is the
// spec's `onFailure` policy (default `Degrade` — the circuit breaker moves the
// repository to `Degraded` and pauses backups until a re-connect succeeds;
// `Alert` keeps the pre-#345 alert-only contract). NEVER an auto-recreate,
// under either policy.
// ---------------------------------------------------------------------------

mod breaker;
mod create_gate;
mod index_blob;
mod probe_outcome;
mod probe_schedule;

pub use breaker::*;
pub use create_gate::*;
pub use index_blob::*;
pub use probe_outcome::*;
pub use probe_schedule::*;

#[cfg(test)]
mod tests;
