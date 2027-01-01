//! Shared cluster-IO helpers for the reconcilers (the "thin IO calling tested
//! pure fns" layer, ADR §5.2/§5.4).
//!
//! These wrap the repetitive `kube::Api` mechanics — server-side apply with a
//! stable field manager, finalizer add/remove, status subresource patches, and
//! resolving the credentials Secret for a repository — so each reconciler stays
//! focused on its decision logic. The decision logic itself lives in the
//! per-reconciler pure functions (which remain unit-tested without a cluster).

mod access_hold;
mod apply;
mod cached;
mod central;
mod child_rejected;
mod colocation;
mod creds;
mod detach;
mod events;
mod finalizer;
pub mod group_staging;
mod guarded_conditions;
mod maintenance;
mod mover;
mod prune;
mod repo;
mod server;
mod staging;

pub use access_hold::*;
pub use apply::*;
pub use cached::*;
pub use central::*;
pub use child_rejected::*;
pub use colocation::*;
pub use creds::*;
pub use detach::*;
pub use events::*;
pub use finalizer::*;
pub use guarded_conditions::*;
pub use maintenance::*;
pub use mover::*;
pub use prune::*;
pub use repo::*;
pub use server::*;
pub use staging::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_pvc_tests;
