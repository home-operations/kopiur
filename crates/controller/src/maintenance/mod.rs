//! The `Maintenance` reconciler (ADR §3.7, §4.5).
//!
//! Maintenance runs in a dedicated **mover pod** for every backend (filesystem
//! and object-store alike), consistent with backup/restore/bootstrap. The
//! controller is the *scheduler*: each reconcile it decides whether a quick or
//! full pass is due (croner + deterministic jitter via
//! [`crate::snapshot_schedule::next_fire`], full subsumes quick), then spawns at
//! most one per-slot mover Job and tracks it to terminal state. The lease
//! decision ([`kopiur_api::lease_action`]) lives in the mover, because reading
//! the current holder (`kopia maintenance info`) needs repo access the
//! controller does not have for object stores.
//!
//! Hardening (see the design doc): per-slot deterministic Job names for
//! idempotency (G1), `ttlSecondsAfterFinished` so finished Jobs self-reap (G2),
//! single-flight via a label selector (G3), a repository gate keyed on
//! bootstrapped-before + degradation cause (G7, issue #413 — a
//! Degraded-because-slow repository still gets maintenance, its cure), a
//! requeue cap so the lease/health is re-checked (G8), and transition-guarded
//! status writes so the reconcile does not hot-loop on its own status (G6).

mod conditions;
mod foreign;
mod hold;
mod job;
mod manual;
mod outcome;
mod reconcile;
mod schedule;
mod settle;
mod tenancy;

use conditions::*;
use foreign::*;
use hold::*;
pub(crate) use job::*;
pub use manual::*;
use outcome::*;
pub use reconcile::*;
use schedule::*;
use settle::*;
use tenancy::*;

#[cfg(test)]
mod tests;
