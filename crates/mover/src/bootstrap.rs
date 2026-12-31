//! Repository-bootstrap result types + the pure "should we create?" decision.
//!
//! The mover's `BootstrapRepository` operation connects to (or creates) an
//! object-store repository the controller cannot reach in-process (ADR §5.4) and
//! reports the outcome back via a [`BootstrapResult`] written into the work-spec
//! `ConfigMap` (key [`RESULT_CONFIGMAP_KEY`]). The controller — the single writer
//! of the `Repository` status — reads it and patches `phase`/`uniqueId`/
//! `storageStats`, then materializes `origin: discovered` Snapshot CRs.
//!
//! This module is **pure data + serde** plus the create-gate decision; the kopia
//! subprocess calls and the kube `ConfigMap` PATCH live in the mover binary's
//! `flow::bootstrap` module.

/// The `ConfigMap` data key the bootstrap result is written under (the mover
/// writes it; the controller reads it — one definition so the contract can't
/// drift, mirroring [`crate::env::WORK_SPEC_PATH`]).
pub const RESULT_CONFIGMAP_KEY: &str = "result.json";

mod catalog;
mod init;
mod result;
mod seed;
mod sentinel;

pub use catalog::{
    DESCRIPTION_WIRE_CAP_BYTES, ForeignPrefilter, MAX_RETURNED_SNAPSHOTS, PreparedCatalog,
    RecordedAs, apply_foreign_prefilter, logical_bytes_under_management, prepare_catalog_entries,
    window_cap,
};
pub use init::{
    BootstrapInitAction, CreateGrant, already_initialized_outcome, bootstrap_init_action,
    should_attempt_create,
};
pub use result::{BootstrapResult, RESULT_SIZE_BUDGET_BYTES, enforce_result_size_budget};
pub use seed::{
    SEED_INCOMPLETE_CLASS, SEED_LEFT_EMPTY_CLASS, SEED_LEFT_EMPTY_MESSAGE, SEED_SOURCE_EMPTY_CLASS,
    SEED_SOURCE_EMPTY_MESSAGE, SEED_SOURCE_NOT_FOUND_CLASS, SEED_SOURCE_NOT_FOUND_MESSAGE,
    SeedOutcome, seed_left_repository_empty,
};
pub use sentinel::{
    BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS, REPOSITORY_NOT_INITIALIZED_CLASS,
    REPOSITORY_NOT_INITIALIZED_MESSAGE, REPOSITORY_REINITIALIZE_BLOCKED_CLASS,
    kubectl_namespace_flag, reinitialize_blocked_message,
};

#[cfg(test)]
mod tests;
