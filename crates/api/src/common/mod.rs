//! Shared sub-objects reused across multiple CRDs.
//!
//! Per ADR-0003 §2.2/§4.11 every credential, policy and identity surface is a sub-object (new
//! fields slot in without API breakage); leaf types (`LabelSelector`, …) reuse `k8s-openapi`.

mod access_mode;
mod cache;
mod cache_budget;
mod concurrency;
mod create;
mod deletion;
mod failure;
mod identity;
mod inherit;
mod manual_run;
mod mover;
mod mover_spec;
mod phase;
mod privileged;
mod readiness;
mod refs;
mod repository_kind;
mod repository_mode;
mod schedule;
mod secctx;
mod throttle;
mod time;

pub use access_mode::*;
pub use cache::*;
pub use cache_budget::*;
pub use concurrency::*;
pub use create::*;
pub use deletion::*;
pub use failure::*;
pub use identity::*;
pub use inherit::*;
pub use manual_run::*;
pub use mover::*;
pub use mover_spec::*;
pub use phase::*;
pub use privileged::*;
pub use readiness::*;
pub use refs::*;
pub use repository_kind::*;
pub use repository_mode::*;
pub use schedule::*;
pub use secctx::*;
pub use throttle::*;
pub use time::*;

/// serde `default` for a `bool` field whose absent value is `true`. Used by
/// "enabled by default, opt out explicitly" surfaces (e.g.
/// `RepositoryMaintenanceSpec.enabled`). `bool::default()` is `false`, so a
/// default-true field cannot lean on `#[serde(default)]` alone.
pub(crate) fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests;
