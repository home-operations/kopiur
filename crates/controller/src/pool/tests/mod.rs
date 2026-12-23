use super::*;

// Formerly in scope via the flat `pool.rs`.
use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::batch::v1::Job;
use kopiur_api::common::RepositoryRef;
use kopiur_api::consts::{REPO_POOL_LABEL, VERIFY_POOL_LABEL};

use crate::context::Context;
use crate::naming::repo_label;
use kopiur_api::common::RepositoryKind;
mod admission_ledger;
mod composed_gate;
mod concurrent_admission;
mod created_reservation;
mod delete_admission;
mod live_observation;
mod messages_and_requeue;
mod pool_verdict;
mod restore_reservation;
mod serialized_gates;
mod truth_tables_and_labels;
mod verify_admission;
mod verify_place;
mod verify_queue_slots;

/// Every variant, so the truth-table tests below are provably exhaustive.
/// Kept honest by [`assert_all_is_every_variant`], which destructures the
/// enum exhaustively — a variant added to `MoverJobKind` but not to this
/// list fails to COMPILE, rather than slipping through a length check.
const ALL: &[MoverJobKind] = &[
    MoverJobKind::Backup,
    MoverJobKind::Restore,
    MoverJobKind::RepositoryReplication,
    MoverJobKind::SnapshotReplication,
    MoverJobKind::Maintenance,
    MoverJobKind::Verification,
    MoverJobKind::Pin,
    MoverJobKind::SnapshotDeleteBatch,
    MoverJobKind::Discovery,
    MoverJobKind::BrowseSession,
];

const IN_POOL: &[MoverJobKind] = &[
    MoverJobKind::Backup,
    MoverJobKind::Restore,
    MoverJobKind::RepositoryReplication,
    MoverJobKind::SnapshotReplication,
];

const OUT_OF_POOL: &[MoverJobKind] = &[
    MoverJobKind::Maintenance,
    MoverJobKind::Verification,
    MoverJobKind::Pin,
    MoverJobKind::SnapshotDeleteBatch,
    MoverJobKind::Discovery,
    MoverJobKind::BrowseSession,
];

fn nas() -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("backups".into()),
    }
}

// --- the admission gate: pool_verdict truth table ----------------------

/// Every [`PoolClass`], kept honest the same way `ALL` is: the destructure
/// in [`assert_all_classes`] has no `_ =>` arm, so a new class fails to
/// COMPILE until it is placed in the parkable/never-parked partition below.
const ALL_CLASSES: &[PoolClass] = &[
    PoolClass::Backup,
    PoolClass::Replication,
    PoolClass::Restore,
];

/// Classes the gate may hold.
const PARKABLE: &[PoolClass] = &[PoolClass::Backup, PoolClass::Replication];

/// Classes the gate must ALWAYS admit.
const NEVER_PARKED: &[PoolClass] = &[PoolClass::Restore];

fn nz(n: usize) -> Option<std::num::NonZeroUsize> {
    std::num::NonZeroUsize::new(n)
}

fn repo_cap(n: usize) -> PoolCaps {
    PoolCaps {
        repo: nz(n),
        global: None,
    }
}

fn global_cap(n: usize) -> PoolCaps {
    PoolCaps {
        repo: None,
        global: nz(n),
    }
}

// --- observe_live_pool filtering (job_occupies_slot / count_pool / observe_pool) ---

fn job(name: &str, pool: Option<&str>) -> Job {
    let mut j: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": name, "namespace": "backups" },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
    }))
    .expect("job fixture");
    if let Some(value) = pool {
        j.metadata
            .labels
            .get_or_insert_with(Default::default)
            .insert(REPO_POOL_LABEL.to_string(), value.to_string());
    }
    j
}

// --- the admission ledger ------------------------------------------------

const POOL_A: &str = "nas-abc";
const POOL_B: &str = "offsite-def";

/// An observation of an EMPTY pool — the state both racing reconciles saw in
/// the bug this ledger exists to close.
fn empty() -> ObservedPool {
    ObservedPool::default()
}

fn admit_backup(
    ledger: &AdmissionLedger,
    pool: &str,
    job: &str,
    observed: &ObservedPool,
    caps: PoolCaps,
) -> LedgerVerdict {
    ledger.admit(pool, job, observed, PoolClass::Backup, caps)
}

fn is_admit(v: &LedgerVerdict) -> bool {
    matches!(v, LedgerVerdict::Admit { .. })
}

/// The park's `(repo_live, global_live)`, or `None` on an admission.
///
/// A helper rather than `assert_eq!` on the verdict itself because
/// [`LedgerVerdict`] deliberately is not `PartialEq`: it can carry an
/// [`AdmissionGuard`], and a comparable reservation is a copyable one.
fn park_counts(v: &LedgerVerdict) -> Option<(usize, usize)> {
    match v {
        LedgerVerdict::Admit { .. } => None,
        LedgerVerdict::Park {
            repo_live,
            global_live,
        } => Some((*repo_live, *global_live)),
    }
}

fn observed(repo_live: usize, global_live: usize, seen: &[&str]) -> ObservedPool {
    ObservedPool {
        repo_live,
        global_live,
        seen: seen.iter().map(|s| (*s).to_string()).collect(),
    }
}
