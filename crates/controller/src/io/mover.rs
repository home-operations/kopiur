//! Mover runs and everything a mover pod needs before it can start: its run
//! objects, the ServiceAccount/RBAC it runs as, its security contexts
//! (recipe, elevated, or inherited from the workload), its persistent kopia
//! cache PVC, and the status holds/heals around a missing inherit source.

mod cache_owner;
mod cache_pvc;
mod conditions;
mod identity;
mod inherit;
mod lifecycle;
mod naming;
mod privilege;
mod rbac;
mod security;
mod stream;
mod wedged;

pub use cache_owner::*;
pub use cache_pvc::*;
pub use conditions::*;
pub use identity::*;
pub use inherit::*;
pub use lifecycle::*;
pub use naming::*;
pub use privilege::*;
pub use rbac::*;
pub use security::*;
pub use stream::*;
pub use wedged::*;

#[cfg(test)]
mod cache_pvc_tests;

#[cfg(test)]
mod wedged_tests;

#[cfg(test)]
mod legacy_reap_tests;
