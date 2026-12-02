//! On-demand ("run it now") plumbing shared by the two replication kinds
//! (`RepositoryReplication`, `SnapshotReplication`) — issue #380.
//!
//! The shape mirrors `Maintenance`'s manual run minus `run-mode` (a replication
//! has exactly one kind of run): annotate the CR with
//! [`crate::consts::RUN_REQUESTED_ANNOTATION`] (an RFC3339 timestamp) and the
//! reconciler drives ONE run through the **existing** per-slot spawn path,
//! answering in `status.manualRun`. Nothing about the mover changes, and no
//! gate is bypassed: a manual run is a cron run with a different Job name and
//! the request instant as its slot.
//!
//! This module also owns the single place either controller turns an observed
//! terminal mover Job into `kopiur_replication_runs_total`. That is here, and
//! not in the reconcile's Job-outcome arms, because those arms are *not*
//! once-per-run:
//!
//! * the cron **success** arm is barely reachable at all — the mover stamps
//!   `status.lastReplicated` before its Job goes terminal, and `due_slot`
//!   anchors on exactly that field, so by the time the Job is observable as
//!   succeeded the slot is usually no longer due and the reconcile takes the
//!   idle arm instead;
//! * the cron **failure** arm is reached over and over (every `REQUEUE_FAILED`)
//!   for one failed run, because a failure does not advance `lastReplicated`
//!   and the slot stays due until the Job TTL-reaps.
//!
//! Counting there would therefore under-count successes to ~zero and
//! over-count failures without bound. Instead [`observe_and_count_runs`] reads
//! the CR's Jobs once per reconcile and counts each terminal Job exactly once,
//! stamping [`crate::consts::RUN_COUNTED_ANNOTATION`] on the Job as the durable
//! "already counted" marker. The marker rides the Job, so it self-cleans with
//! the Job's TTL and survives an operator restart. The one bounded gap is a Job
//! that TTL-reaps before any reconcile sees it terminal; the replication TTL
//! (1h) is comfortably longer than the requeue cap (30m), so every reconcile
//! loop gets at least one look.

mod count;
mod cr;
mod drive;
mod hold;
mod manual;
mod pool_gate;

pub use count::*;
pub use cr::*;
pub use drive::suspended;
pub(crate) use drive::{Pass, ReplicationDriver, drive_schedule};
pub use hold::*;
pub use manual::*;
pub use pool_gate::*;

#[cfg(test)]
mod tests;
