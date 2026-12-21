//! Pool membership: which [`MoverJobKind`]s count toward a repository's
//! `maxConcurrentJobs`, and the label that makes the pool countable.

use kopiur_api::common::RepositoryRef;
use kopiur_api::consts::REPO_POOL_LABEL;

use crate::naming::repo_label;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Every flavor of mover `Job` kopiur spawns, as the pool-membership decision
/// sees them. One variant per job-build path.
///
/// Deliberately its own enum rather than a reuse of `OP_*` label constants: the
/// question here is "does this run compete for a repository's concurrency
/// budget", which is not the same partition as the op string the mover
/// dispatches on (a restore's direct and populator Jobs are one kind here; a
/// bootstrap and a catalog re-scan are one kind here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoverJobKind {
    /// `Snapshot` backup mover (`crate::snapshot`).
    Backup,
    /// `Restore` mover — both the direct and the populator Job, which share one
    /// build path (`crate::restore::run_restore_mover`).
    Restore,
    /// `RepositoryReplication` `kopia repository sync-to` mirror.
    RepositoryReplication,
    /// `SnapshotReplication` `kopia snapshot migrate` copy.
    SnapshotReplication,
    /// `Maintenance` quick/full run.
    Maintenance,
    /// `SnapshotPolicy` verification (quick or deep).
    Verification,
    /// `Snapshot` pin/unpin.
    Pin,
    /// Batched `snapdel-*` snapshot-delete Job.
    SnapshotDeleteBatch,
    /// Repository bootstrap / catalog re-scan (`<repo>-discovery`), for both
    /// repository kinds.
    Discovery,
    /// The CLI's read-only `kopiur browse` session pod.
    BrowseSession,
}

/// Does this flavor of mover Job count toward its repository's
/// `spec.concurrency.maxConcurrentJobs`?
///
/// **The whole decision table.** `true` for the flavors that do the bulk data
/// work a user throttles a backend against: backups, restores, and the SOURCE
/// side of either replication.
///
/// `false` for everything else, and each `false` is deliberate:
///
/// - **Maintenance** is the *cure* for an overloaded repository (it compacts
///   indexes and drops unreferenced blobs). Queuing it behind a saturated
///   backup pool would make a struggling repository permanently unmaintainable.
/// - **Verification** is NOT cheap — every `kopia snapshot verify` lists the
///   whole repository first — but it must neither queue behind backups nor
///   hold backups up, so it has its own per-repository cap instead
///   (`spec.concurrency.maxConcurrentVerifyJobs`, default 4, enforced by
///   [`VerifyAdmissionLedger`], issue #892).
/// - **Pin** is a cheap metadata operation: a single manifest rewrite,
///   operator/housekeeping-driven rather than user-scheduled load.
/// - **SnapshotDeleteBatch** has its own per-repository cap
///   (`spec.concurrency.maxConcurrentDeleteJobs`, default 1, enforced by
///   [`DeleteAdmissionLedger`]), and it *reduces* repository load; holding a
///   delete behind backups grows the backlog it exists to drain.
/// - **Discovery** (bootstrap / catalog re-scan) is what makes a repository
///   `Ready` in the first place. Gating it on a pool that only fills once the
///   repository IS ready would deadlock a fresh repository.
/// - **BrowseSession** is an interactive `kubectl kopiur browse` pod a human is
///   waiting on; parking it behind a nightly backup queue would read as a hung
///   command.
///
/// Exhaustive: a new [`MoverJobKind`] cannot compile until it is classified.
pub fn counts_toward_repo_pool(kind: MoverJobKind) -> bool {
    match kind {
        MoverJobKind::Backup
        | MoverJobKind::Restore
        | MoverJobKind::RepositoryReplication
        | MoverJobKind::SnapshotReplication => true,
        MoverJobKind::Maintenance
        | MoverJobKind::Verification
        | MoverJobKind::Pin
        | MoverJobKind::SnapshotDeleteBatch
        | MoverJobKind::Discovery
        | MoverJobKind::BrowseSession => false,
    }
}

/// The `(key, value)` [`REPO_POOL_LABEL`] entry for a run of `kind` against
/// `repo_ref` — or `None` when the flavor is excluded from the pool, so
/// `labels.extend(repo_pool_label(..))` leaves an excluded Job's metadata
/// byte-identical to what it carried before pooling existed.
///
/// **`repo_ref` must be NORMALIZED** — the ref a
/// `crate::io::ResolvedRepository::repository_ref` (equivalently
/// `kopiur_api::common::normalized_repository_ref`) produced, never a raw spec
/// ref. [`repo_label`] hashes `repository:{ns}/{name}`, so a `Repository` ref
/// carrying `namespace: None` hashes `repository:/{name}` and lands the run in
/// a pool of its own — splitting one repository's cap in two, silently. Every
/// caller therefore passes the ref it actually RESOLVED against.
pub fn repo_pool_label(kind: MoverJobKind, repo_ref: &RepositoryRef) -> Option<(String, String)> {
    counts_toward_repo_pool(kind).then(|| (REPO_POOL_LABEL.to_string(), repo_label(repo_ref)))
}
