//! Pure decision + filtering helpers for the mass-deletion BATCH delete path
//! (M4/M5 wire real IO — Store scans, batch Job dispatch, throttling; nothing
//! in this module is called yet, `mod batch;` only registers it).
//!
//! One repository-scoped batch Job deletes MANY kopia manifest ids over a
//! single connect, instead of one Job per `Snapshot` CR
//! ([`kopiur_mover::workspec::SnapshotDeleteBatchOp`], M1). This module picks
//! which pending `Snapshot` CRs belong to a batch, when to fire it, and what
//! to name/where to run it — all pure and clock-injected, so the whole
//! decision surface is unit-tested without a cluster.

mod claims;
mod classify;
mod fire;
mod job;
mod pending;
mod server;

pub use classify::*;
pub use fire::*;
pub use job::*;
pub use pending::*;
pub use server::*;

/// The per-repository key + label helpers now live in [`crate::naming`] (the
/// home of `short_hash`/`capped_name`), because the repo-pool concurrency
/// label needs the SAME hash the batch path uses and neither owns the other.
/// Re-exported here so `crate::snapshot::{pinned_repo_key, repo_label}` — the
/// path every existing call site and test uses via `pub use batch::*` — keeps
/// resolving.
pub use crate::naming::{pinned_repo_key, repo_label};

#[cfg(test)]
mod tests;
