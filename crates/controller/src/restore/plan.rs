//! Pure decision functions for the `Restore` reconciler.
//!
//! Everything here is a pure function over CR/spec/status values — no `ctx`, no
//! kube IO, no `async` (the in-process kopia-list filters take already-fetched
//! lists). These are the exhaustively-unit-tested decisions the reconcile core
//! in [`super`] wires to the cluster.

mod claim;
mod claim_reason;
mod claim_record;
mod dirty;
mod fanout;
mod legacy;
mod mirror;
mod populator;
mod reap;
mod referents;
mod retry;
mod source;
mod status;
mod wait;

pub use claim::*;
pub use claim_reason::*;
pub use claim_record::*;
pub(super) use dirty::*;
pub use fanout::*;
pub use legacy::*;
pub use mirror::*;
pub use populator::*;
pub use reap::*;
pub(super) use referents::*;
pub(super) use retry::*;
pub use source::*;
pub use status::*;
pub use wait::*;
