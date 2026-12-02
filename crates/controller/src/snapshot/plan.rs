//! Pure decision functions for the `Snapshot` reconciler.
//!
//! Everything here is a pure function over CR/spec/status values — no `ctx`, no
//! kube IO, no `async`. These are the exhaustively-unit-tested decisions the
//! reconcile core in [`super`] wires to the cluster.

mod breaker;
mod deletion;
mod placement;
mod resolved;
mod run;
mod status;

pub use crate::naming::capped_name;
pub use breaker::*;
pub use deletion::*;
pub use placement::*;
pub use resolved::*;
pub use run::*;
pub use status::*;
