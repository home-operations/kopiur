//! Pure work-spec / Job builders for the `Snapshot` reconciler.
//!
//! These translate a resolved recipe + repository into the mover wire types
//! (work spec, identity, labels, limits) and the actionable messages the
//! reconcile core in [`super`] surfaces. No `ctx`, no kube IO, no `async`.

mod holds;
mod identity;
mod meta;
mod run;

pub(crate) use holds::*;
pub(crate) use identity::*;
pub(super) use meta::*;
pub(super) use run::*;
