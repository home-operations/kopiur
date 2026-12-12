//! Cross-field validation the type system can't express (ADR §2.2 principle 8).
//!
//! These are the rules a single struct's types can't enforce: "field X is
//! forbidden only when sibling Y has a particular variant," "this string must
//! parse as a cron," "a discovered backup may only Retain." They live here as pure
//! functions so the **webhook calls them at admission and the controller calls them
//! defensively** — one validator, two callers (SKILL hard-rule 4). No `kube::Client`,
//! no `tokio`.
//!
//! ## Fail-fast vs. accumulate (see [`crate::error`])
//!
//! Single-rule helpers return [`ValidationResult`](crate::error::ValidationResult) (fail-fast — first problem).
//! The per-CRD aggregate validators (`validate_backup_config`, …) return
//! `Vec<ValidationError>` so a user sees every independent problem in one apply.
//! An empty vec means valid.

mod admission;
mod backend;
mod bounds;
mod identity;
mod mover;
mod readiness;
mod repository;
mod restore;
mod schedule;
mod server;
mod snapshot;
mod snapshot_replication_overlap;
mod source;

pub use admission::*;
pub use backend::*;
pub use bounds::*;
pub use identity::*;
pub use mover::*;
pub use readiness::*;
pub use repository::*;
pub use restore::*;
pub use schedule::*;
pub use server::*;
pub use snapshot::*;
pub use snapshot_replication_overlap::*;
pub use source::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_tests;

#[cfg(test)]
mod cache_followup_tests;

#[cfg(test)]
mod kopia_args_tests;
