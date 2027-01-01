//! Snapshot-replication (logical, `kopia snapshot migrate`) support: the
//! **pure** selection / post-verify / naming / prune kernels, the pure copy-CR
//! builder, and the thin kube executors that reconcile dest-side
//! `origin: replicated` `Snapshot` CRs.
//!
//! Everything decision-shaped here is a pure function over plain data so it is
//! unit-testable without a cluster or a kopia binary; the kube IO
//! ([`reconcile_copy_crs`], [`prune_copy_crs`]) only executes what the pure
//! layer decided, with bounded concurrency and 404/409 tolerance so a retried
//! Job converges instead of wedging.

/// The field-manager for every server-side apply the replication mover
/// performs on copy `Snapshot` CRs. Distinct from the controller's manager so
/// SSA ownership shows who stamped what.
pub const FIELD_MANAGER: &str = "kopiur.home-operations.com/snapshot-replication-mover";

/// How many copy-CR reconciliations / prune deletes run concurrently. Bounded
/// so a thousand-manifest first-full-history run cannot stampede the
/// apiserver; resumability (SSA idempotence + full-correspondence re-runs)
/// covers the tail if the Job dies mid-wave.
pub const COPY_SYNC_CONCURRENCY: usize = 8;

mod copy;
mod damage;
mod prune;
mod prune_run;
mod retention_pin;
mod select;
mod stale;
mod sync;

pub use copy::{
    CopyCorrespondence, build_copy_snapshot, copy_cr_name, correspondence_set, dest_repository_ref,
    source_repository_ref,
};
pub use damage::{DamagedCopy, damage_left, damaged_copies, remembered_damage, warn_damaged};
pub use prune::{
    CopyRow, copy_owned_by, copy_row_from_snapshot, mirror_prune_names, owned_copy_rows,
    retention_prune_names,
};
pub use prune_run::{PruneOutcome, PruneRun, prune_copy_crs};
pub use retention_pin::{
    PinPlan, PolicyCopyScope, plan_pins, policies_to_copy, prepare_destination_policies,
    sources_to_migrate,
};
pub use select::{
    IdentityTriple, SnapKey, all_keys, component_glob_matches, dest_keys, entry_triple,
    expected_keys, incomplete_skipped, matcher_matches, missing_after_migrate, missing_sample,
    select_identities, triple_spec,
};
pub use stale::{CopyRows, LostCopies, all_present, split_stale};
pub use sync::{CopySyncOutcome, reconcile_copy_crs};

#[cfg(test)]
mod tests;
