#![warn(missing_docs)]
//! `kopiur-ops` — the shared, kube-aware operations layer behind `kubectl kopiur`
//! and the web UI. Pure "typed CRs → report/decision" cores with thin kube IO.

pub mod actions;
pub mod browse;
pub mod conditions;
pub mod ctx;
pub mod doctor;
pub mod error;
pub mod format;
pub mod maintenance;
pub mod replication;
pub mod run_outcome;
pub mod snapshots;
pub mod status;
pub mod suspend;
#[cfg(test)]
pub(crate) mod testutil;
pub mod wait;

pub use ctx::{OpsCtx, Scope, merge_patch_params};
pub use error::{
    KIND_NOT_FOUND_NEEDLE, MissingSessionSecret, OpsError, OpsErrorKind, ProjectionBlock,
    classify_kube, scope_suffix, short_kube_error,
};
