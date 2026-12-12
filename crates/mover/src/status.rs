//! Status types the mover PATCHes onto the `Snapshot`/`Restore` `.status`
//! subresource, plus the **pure** mapping from kopia results/errors to those
//! types.
//!
//! The pure mapping (`KopiaError → FailureBlock`, `SnapshotCreateResult →
//! `kopiur_api::SnapshotStats`/`SnapshotTiming`) is unit-testable with no cluster.
//! The stats/timing types are the CRD's own (not mover-local) so their field
//! names cannot drift from the structural schema — a mismatch is silently pruned
//! by the API server. The actual kube PATCH lives in a thin function gated so
//! tests don't need a client.

/// The structured terminal-failure block (ADR §4.10), re-exported from
/// `kopiur-api` so the field names are the CRD's own — the API server prunes a
/// status field the schema doesn't define, which is exactly how the original
/// mover-local `FailureBlock` was silently lost (`SnapshotStatus` had no
/// `failure` property until the API type landed).
pub use kopiur_api::common::FailureBlock;

mod conditions_merge;
mod failure;
mod maintenance;
mod replication;
mod reporter;
mod update;
mod verify;

pub use conditions_merge::{conditions_patch_body, upsert_conditions};
pub use failure::{capped_tail, failure_block_from_kopia};
pub use maintenance::{
    MaintenanceObservations, lease_blocked_body, lease_condition_body, maintenance_failed_body,
    maintenance_ran_body, maintenance_step,
};
pub use replication::{
    SnapshotReplicationRunStats, replicate_failed_body, replicate_ok_body,
    snapshot_replicate_failed_body, snapshot_replicate_no_match_message,
    snapshot_replicate_ok_body, snapshot_replicate_success_message,
};
pub use reporter::{
    KubeStatusReporter, StatusReporter, kube_client, patch_target_status, split_api_version,
};
pub use update::{MoverPhase, StatusUpdate};
pub use verify::{verify_failed_body, verify_ok_body};

#[cfg(test)]
mod tests;
