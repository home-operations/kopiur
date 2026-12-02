//! The `RepositoryReplication` reconciler (ADR-0005 §13(d)).
//!
//! Mirrors the `Maintenance` scheduler (`crate::maintenance`): the controller is the
//! *scheduler*. Each reconcile it decides whether a replication is due (croner +
//! deterministic jitter via [`crate::snapshot_schedule::cron_spec_slot`], seeded by the
//! CR UID), gates on the source repository being Ready, then spawns at most one
//! per-slot owned mover Job (`kopia repository sync-to`) and tracks it to terminal.
//! The mover PATCHes `.status` (phase, `lastReplicated`).
//!
//! Hardening matches maintenance: per-slot deterministic Job names, single-flight via
//! a label selector, a repo-ready gate, a requeue cap, and transition-guarded status.

mod driver;
mod job;
mod reconcile;
mod work_spec;

use driver::*;
use job::*;
pub use reconcile::*;
pub use work_spec::*;

#[cfg(test)]
mod tests;
