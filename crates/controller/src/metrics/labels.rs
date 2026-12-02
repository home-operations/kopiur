//! Closed label-value sets for the controller metrics. Every recording method
//! takes one of these enums rather than a free string, so a new outcome cannot
//! silently mint an unbounded label value (the type-safety thesis).

/// Which replication kind a run outcome belongs to, as the `kind` label of
/// `kopiur_replication_runs_total`. An exhaustive, closed set (the type-safety
/// thesis): [`Metrics::inc_replication_run`](super::Metrics::inc_replication_run) takes this enum, never a free
/// string, so a third replication kind cannot mint an unbounded label value —
/// and it doubles as the discriminant the shared
/// [`crate::replication_run`] plumbing matches on for Job labels and names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationKind {
    /// `RepositoryReplication` — blob-level `kopia repository sync-to`.
    Repository,
    /// `SnapshotReplication` — logical `kopia snapshot migrate`.
    Snapshot,
}

impl ReplicationKind {
    /// The `kind` label value (the CR kind verbatim, so a PromQL selector reads
    /// the same as `kubectl get`).
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationKind::Repository => "RepositoryReplication",
            ReplicationKind::Snapshot => "SnapshotReplication",
        }
    }
}

/// What asked for a replication run, as the `trigger` label of
/// `kopiur_replication_runs_total`. Closed set, like every other label type
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationRunTrigger {
    /// A scheduled slot (cron + jitter).
    Cron,
    /// An out-of-band `run-requested` annotation.
    Manual,
}

impl ReplicationRunTrigger {
    /// The `trigger` label value; also the value stamped on the mover Job's
    /// `run-trigger` annotation, so the two can never drift.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationRunTrigger::Cron => "cron",
            ReplicationRunTrigger::Manual => "manual",
        }
    }

    /// Parse a stamped `run-trigger` annotation value; `None` for anything this
    /// build does not recognize (the caller decides how to degrade).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cron" => Some(ReplicationRunTrigger::Cron),
            "manual" => Some(ReplicationRunTrigger::Manual),
            _ => None,
        }
    }
}

/// How a replication run ended, as the `outcome` label of
/// `kopiur_replication_runs_total`. Only TERMINAL outcomes exist here: a run
/// still in flight is not counted at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationRunOutcome {
    /// The mover Job completed.
    Succeeded,
    /// The mover Job failed.
    Failed,
}

impl ReplicationRunOutcome {
    /// The `outcome` label value; also the value stamped on the counted Job's
    /// `run-counted` annotation.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationRunOutcome::Succeeded => "succeeded",
            ReplicationRunOutcome::Failed => "failed",
        }
    }
}

/// Outcome of a `Snapshot`'s finalizer resolving its kopia snapshot lifecycle,
/// as recorded by `kopiur_snapshot_deletions`. An exhaustive, closed set (the
/// type-safety thesis): [`Metrics::inc_snapshot_deletion`](super::Metrics::inc_snapshot_deletion) takes this enum,
/// never a free string, so a new outcome can't silently mint an unbounded
/// label value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDeletionOutcome {
    /// The kopia snapshot was deleted (single or batch Job succeeded).
    Deleted,
    /// The kopia snapshot was kept (`deletionPolicy: Retain`, or an operator
    /// prune that resolved to `Retain`).
    Retained,
    /// The `Snapshot` CR was removed without touching the kopia snapshot
    /// (`deletionPolicy: Orphan`, or the skip-snapshot-cleanup annotation).
    Orphaned,
    /// Retained specifically because the schedule-deletion cascade guard fired
    /// (owning `SnapshotSchedule` gone/replaced, `onScheduleDelete: Retain`).
    /// Prefer [`Metrics::inc_snapshot_cascade_retained`](super::Metrics::inc_snapshot_cascade_retained) over passing this
    /// variant to `inc_snapshot_deletion` directly — it also bumps the
    /// narrower `kopiur_snapshots_cascade_retained` counter in one place.
    CascadeRetained,
    /// Retained specifically because the policy-deletion cascade fired
    /// (`pruned-by: policy-cascade` with the Snapshot's own effective
    /// `deletionPolicy: Delete`). Prefer
    /// [`Metrics::inc_snapshot_policy_cascade_retained`](super::Metrics::inc_snapshot_policy_cascade_retained) over passing this
    /// variant to `inc_snapshot_deletion` directly — it also bumps the
    /// narrower `kopiur_snapshots_policy_cascade_retained` counter in one place.
    PolicyCascadeRetained,
}

impl SnapshotDeletionOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotDeletionOutcome::Deleted => "deleted",
            SnapshotDeletionOutcome::Retained => "retained",
            SnapshotDeletionOutcome::Orphaned => "orphaned",
            SnapshotDeletionOutcome::CascadeRetained => "cascade_retained",
            SnapshotDeletionOutcome::PolicyCascadeRetained => "policy_cascade_retained",
        }
    }
}

/// The `outcome` label value for `kopiur_repository_seed_total` (issue #380):
/// what a `spec.seed` did on one bootstrap. An exhaustive, closed set (the
/// type-safety thesis): [`Metrics::inc_repository_seed`](super::Metrics::inc_repository_seed) takes this enum, never
/// a free string, so a new outcome can't silently mint an unbounded label
/// value. The companion `mode` label is closed on the API side already
/// ([`kopiur_api::seed::SeedMode::as_str`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedOutcomeLabel {
    /// Data was copied into this repository (`Seeded=True` reason `Seeded`).
    Seeded,
    /// The standing no-op: the repository was already initialized, so nothing
    /// was copied (`Seeded=True` reason `AlreadyInitialized`). This is the
    /// steady state of a `spec.seed` left in a GitOps manifest forever, so it
    /// is counted separately — a fleet where every seed reports this is
    /// healthy, and one where a FRESH repository does is not.
    AlreadyInitialized,
    /// The seeding bootstrap failed; the repository is not `Ready`.
    Failed,
}

impl SeedOutcomeLabel {
    /// The `outcome` label value. Exhaustive.
    pub fn as_str(self) -> &'static str {
        match self {
            SeedOutcomeLabel::Seeded => "seeded",
            SeedOutcomeLabel::AlreadyInitialized => "already_initialized",
            SeedOutcomeLabel::Failed => "failed",
        }
    }
}

/// The `mode` label value for `kopiur_policy_cascade_children_deleted`: which
/// `SnapshotPolicy` deletion-cascade mode ([`kopiur_api::common::PolicyDeletePolicy`])
/// produced this action. Kept controller-local (mirroring
/// [`SnapshotDeletionOutcome`]) so the metric label is a closed set independent
/// of the API enum's wire representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCascadeMode {
    /// `PolicyDeletePolicy::Retain`: the child was stamped `pruned-by:
    /// policy-cascade` then deleted (its kopia snapshot is never touched).
    Retain,
    /// `PolicyDeletePolicy::Delete`: the child was bare-deleted, unstamped,
    /// classifying as an ordinary external deletion.
    Delete,
}

impl PolicyCascadeMode {
    /// The `mode` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyCascadeMode::Retain => "retain",
            PolicyCascadeMode::Delete => "delete",
        }
    }
}

/// Whole-Job outcome recorded by `kopiur_snapshot_delete_batch_jobs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchJobOutcome {
    /// Every member the Job targeted was deleted.
    Succeeded,
    /// At least one member failed (the Job's terminal `Failed` phase).
    Failed,
}

impl BatchJobOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            BatchJobOutcome::Succeeded => "succeeded",
            BatchJobOutcome::Failed => "failed",
        }
    }
}

/// Per-member outcome recorded by `kopiur_snapshot_delete_batch_members`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMemberOutcome {
    /// This member's kopia snapshot was deleted.
    Deleted,
    /// This member's delete failed; the Job kept going for the rest.
    Failed,
}

impl BatchMemberOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            BatchMemberOutcome::Deleted => "deleted",
            BatchMemberOutcome::Failed => "failed",
        }
    }
}
