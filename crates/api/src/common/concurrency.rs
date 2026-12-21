//! `spec.concurrency` on a repository.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Concurrency limits for mover Jobs against this repository.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConcurrencySpec {
    /// Ceiling on how many of this repository's mover Jobs may be in flight at
    /// once. Backup snapshots, restores, and replication runs that READ FROM this
    /// repository all draw from ONE pool — a repository's backend (and the
    /// bandwidth to it) is the shared resource, so splitting the budget per work
    /// kind would let three "safe" limits still saturate it.
    ///
    /// Restores are **always admitted** and never parked: a restore is a recovery
    /// in progress, and holding one behind a queue of routine backups is exactly
    /// backwards. An in-flight restore still COUNTS toward the pool, so it
    /// displaces backups rather than adding to them.
    ///
    /// Excluded from the pool entirely: maintenance (already single-flight per
    /// repository), verification, pin, and snapshot-delete batch Jobs. These are
    /// operator-driven housekeeping that must not be starved by a saturated
    /// backup pool. Delete batches and verifications have their own caps,
    /// `maxConcurrentDeleteJobs` and `maxConcurrentVerifyJobs`.
    ///
    /// Absent or `0` means unlimited — the default, and today's behavior.
    ///
    /// No schema `default:` is emitted for this field (api-conventions §4a):
    /// absent and `0` are the SAME state (unlimited), so a materialized default
    /// would stamp `{maxConcurrentJobs: 0}` onto every stored repository — GitOps
    /// diff noise for a value that changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_jobs: Option<u32>,

    /// Ceiling on how many snapshot-delete batch Jobs may run against this
    /// repository at once. **Absent means 1**: one batch at a time, and the next
    /// batch starts when the current one finishes.
    ///
    /// A batch Job deletes hundreds of snapshots in a single kopia call. kopia
    /// serializes manifest deletes on the repository's index anyway, so running
    /// several batches in parallel adds no throughput. Each extra Job only loads
    /// the full index again against the same backend (issue #477). Raise it only
    /// for a fast local backend with a very large deletion backlog.
    ///
    /// Must be at least 1. There is no "unlimited" value. Omit the field for the
    /// default. The controller-wide `maxConcurrentDeleteJobs` Helm value still
    /// caps delete Jobs across ALL repositories on top of this.
    ///
    /// No schema `default:` is emitted (api-conventions §4a); the controller
    /// resolves absent to 1, so stored repositories carry no diff noise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_concurrent_delete_jobs: Option<u32>,

    /// Ceiling on how many verification Jobs (quick and deep together) may run
    /// against this repository at once, across every `SnapshotPolicy` that
    /// verifies it. **Absent means 4**; `0` means unlimited.
    ///
    /// Verification is not cheap metadata work. Every `kopia snapshot verify`
    /// first lists every blob in the repository, whichever snapshots it then
    /// checks, so N policies verifying one repository are N full listings of
    /// the same backend. On a slow backend those listings slow each other
    /// down until none of them finishes (issue #892). Due verifies beyond the
    /// cap wait their turn, oldest due slot first, and the policy reports
    /// `VerificationQueued=True` while it waits.
    ///
    /// A separate budget from `maxConcurrentJobs`, so verification never queues
    /// behind backups and backups never queue behind verification. Each policy
    /// still runs at most one verify per cell and its deep verifies one at a
    /// time; this cap bounds them across policies.
    ///
    /// No schema `default:` is emitted (api-conventions §4a); the controller
    /// resolves absent to 4, so stored repositories carry no diff noise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_verify_jobs: Option<u32>,
}
