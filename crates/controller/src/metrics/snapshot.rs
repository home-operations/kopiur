//! Snapshot business instruments (lifecycle, deletion and cascade outcomes,
//! batch deletes, replication runs, adoption, refusals) and their recording
//! methods on [`Metrics`].

use std::sync::{Arc, Mutex};

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Meter};

use super::observers::policy_status::{VerifiedRecords, lock_records};
use super::{
    BatchJobOutcome, BatchMemberOutcome, Metrics, PolicyCascadeMode, ReplicationKind,
    ReplicationRunOutcome, ReplicationRunTrigger, SnapshotDeletionOutcome, ns_name,
};

/// Snapshot business metrics: lifecycle, deletion/cascade outcomes, batch
/// deletes, replication runs, adoption and refusals.
///
/// Per-resource phase (`kopiur_resource_phase`), the per-Snapshot
/// size/files/duration/last-success gauges, and the per-policy
/// consecutive-failures/live-count/gated gauges are NOT held here: they are
/// store-backed i64 *observable* gauges registered in
/// [`Metrics::register_resource_observers`], whose callbacks enumerate the
/// controllers' reflector stores at collection time. A series exists iff its CR
/// does — the callback is the sole source of truth per collection cycle, so an
/// attribute set it doesn't observe is simply absent from that cycle's point
/// set, and a deleted CR's series genuinely disappears from `/metrics` (the
/// #172/#175 fix; a sync gauge could only zero a series, never remove it).
///
/// `kopiur_snapshot_verified_timestamp_seconds` is split: its VALUE is
/// recorded here by the SnapshotPolicy reconcile ([`Metrics::set_snapshot_verified`]),
/// but it is exported by an observable gauge that emits a record only while
/// its policy is in the SnapshotPolicy store, so it too disappears with its CR.
#[derive(Clone)]
pub(super) struct SnapshotInstruments {
    /// Shared with the verified-timestamp observer (clones share the map).
    verified_records: Arc<Mutex<VerifiedRecords>>,
    snapshots_completed: Counter<u64>,
    snapshot_deletion_failures: Counter<u64>,
    orphaned_snapshots: Counter<u64>,
    snapshot_deletions: Counter<u64>,
    snapshots_cascade_retained: Counter<u64>,
    snapshots_policy_cascade_retained: Counter<u64>,
    policy_cascade_children_deleted: Counter<u64>,
    snapshot_delete_batch_jobs: Counter<u64>,
    replication_runs: Counter<u64>,
    snapshot_delete_batch_members: Counter<u64>,
    snapshots_adopted: Counter<u64>,
    schedule_backups_created: Counter<u64>,
    backups_refused: Counter<u64>,
}

impl SnapshotInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter) -> Self {
        let snapshots_completed = m
            .u64_counter("kopiur_snapshots_completed")
            .with_description(
                "Finished Snapshot runs, by result (succeeded|failed), namespace, and policy. \
                 Unlike kopiur_resource_phase, it survives the Snapshot's deletion.",
            )
            .build();
        let snapshot_deletion_failures = m
            .u64_counter("kopiur_snapshot_deletion_failures")
            .with_description("Total kopia snapshot-deletion failures during finalizer handling.")
            .build();
        let orphaned_snapshots = m
            .u64_counter("kopiur_orphaned_snapshots")
            .with_description(
                "Total snapshots orphaned (Orphan policy or skip-snapshot-cleanup annotation).",
            )
            .build();
        let snapshot_deletions = m
            .u64_counter("kopiur_snapshot_deletions")
            .with_description(
                "Snapshot finalizer outcomes, by outcome (deleted|retained|orphaned| \
                 cascade_retained|policy_cascade_retained) and namespace. Failed kopia \
                 deletes are counted in kopiur_snapshot_deletion_failures_total instead.",
            )
            .build();
        let snapshots_cascade_retained = m
            .u64_counter("kopiur_snapshots_cascade_retained")
            .with_description(
                "Snapshots kept because their SnapshotSchedule was deleted or replaced with \
                 onScheduleDelete: Retain. Same count as \
                 kopiur_snapshot_deletions{outcome=\"cascade_retained\"}.",
            )
            .build();
        let snapshots_policy_cascade_retained = m
            .u64_counter("kopiur_snapshots_policy_cascade_retained")
            .with_description(
                "Snapshots kept because their SnapshotPolicy was deleted with \
                 onPolicyDelete: Retain. Same count as \
                 kopiur_snapshot_deletions{outcome=\"policy_cascade_retained\"}.",
            )
            .build();
        let policy_cascade_children_deleted = m
            .u64_counter("kopiur_policy_cascade_children_deleted")
            .with_description(
                "Snapshot CRs deleted because their SnapshotPolicy was deleted, by mode \
                 (retain = kopia snapshot kept; delete = kopia snapshot deleted, subject to \
                 the mass-deletion breaker).",
            )
            .build();
        let replication_runs = m
            .u64_counter("kopiur_replication_runs")
            .with_description(
                "Finished replication runs, by kind (RepositoryReplication|SnapshotReplication), \
                 trigger (cron|manual) and outcome (succeeded|failed). Counted once per run.",
            )
            .build();
        let snapshot_delete_batch_jobs = m
            .u64_counter("kopiur_snapshot_delete_batch_jobs")
            .with_description("Batch-delete mover Jobs, by outcome (succeeded|failed).")
            .build();
        let snapshot_delete_batch_members = m
            .u64_counter("kopiur_snapshot_delete_batch_members")
            .with_description(
                "Snapshots handled by a batch-delete Job, by outcome (deleted|failed). Each \
                 Snapshot is counted on its own.",
            )
            .build();
        let snapshots_adopted = m
            .u64_counter("kopiur_snapshots_adopted")
            .with_description(
                "Discovered Snapshots adopted by a matching SnapshotPolicy, by namespace and \
                 policy. Adopted Snapshots are pruned by the policy's retention.",
            )
            .build();
        let schedule_backups_created = m
            .u64_counter("kopiur_schedule_snapshots_created")
            .with_description("Total Snapshot CRs created by a SnapshotSchedule.")
            .build();
        let backups_refused = m
            .u64_counter("kopiur_snapshot_refusals")
            .with_description(
                "Backups refused by policy (e.g. a ReadOnly repository), by reason. Not \
                 counted as reconcile errors.",
            )
            .build();
        Self {
            verified_records: Arc::new(Mutex::new(VerifiedRecords::new())),
            snapshots_completed,
            snapshot_deletion_failures,
            orphaned_snapshots,
            snapshot_deletions,
            snapshots_cascade_retained,
            snapshots_policy_cascade_retained,
            policy_cascade_children_deleted,
            snapshot_delete_batch_jobs,
            replication_runs,
            snapshot_delete_batch_members,
            snapshots_adopted,
            schedule_backups_created,
            backups_refused,
        }
    }

    /// The map behind `kopiur_snapshot_verified_timestamp_seconds`, for its
    /// store-filtered observer.
    pub(super) fn verified_records(&self) -> Arc<Mutex<VerifiedRecords>> {
        Arc::clone(&self.verified_records)
    }
}

impl Metrics {
    // ---- backup business metrics -------------------------------------------

    /// Count a Snapshot reaching a terminal phase. `result` is `succeeded` or
    /// `failed`; `policy` is omitted for a Snapshot without a `policyRef`. Call this
    /// exactly once per terminal transition — at the controller's finalize paths, NOT
    /// on every reconcile of an already-terminal Snapshot (reconciles re-run). Unlike
    /// the observable phase gauge, this counter is durable: it answers a
    /// time-windowed "how many backups completed" (issue #175).
    pub fn inc_snapshot_completed(&self, result: &'static str, ns: &str, policy: Option<&str>) {
        let mut attrs = vec![
            KeyValue::new("result", result),
            KeyValue::new("namespace", ns.to_string()),
        ];
        if let Some(policy) = policy {
            attrs.push(KeyValue::new("policy", policy.to_string()));
        }
        self.snapshot.snapshots_completed.add(1, &attrs);
    }

    /// Stamp the Unix timestamp of a SnapshotPolicy's most recent successful
    /// verification (from `status.lastVerified`) for staleness alerting (ADR-0005 §4):
    /// `time() - kopiur_snapshot_verified_timestamp_seconds` is the verify age.
    ///
    /// `uid` is the policy object's UID. The value is exported only while that
    /// object is in the SnapshotPolicy store, so a deleted policy's series
    /// disappears, and a policy recreated under the same name does not inherit it.
    pub fn set_snapshot_verified(&self, ns: &str, name: &str, uid: &str, ts: i64) {
        lock_records(&self.snapshot.verified_records)
            .insert((ns.to_string(), name.to_string(), uid.to_string()), ts);
    }

    /// Count a snapshot-deletion (finalizer) failure in `namespace`.
    pub fn inc_snapshot_deletion_failure(&self, ns: &str) {
        self.snapshot
            .snapshot_deletion_failures
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count a snapshot orphaned (Orphan policy / escape hatch) in `namespace`.
    pub fn inc_orphaned_snapshot(&self, ns: &str) {
        self.snapshot
            .orphaned_snapshots
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count a `Snapshot` finalizer resolution in `namespace` with the given
    /// [`SnapshotDeletionOutcome`]. For [`SnapshotDeletionOutcome::CascadeRetained`],
    /// prefer [`Self::inc_snapshot_cascade_retained`], which calls this AND bumps
    /// the narrower cascade counter in one place.
    pub fn inc_snapshot_deletion(&self, ns: &str, outcome: SnapshotDeletionOutcome) {
        self.snapshot.snapshot_deletions.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("outcome", outcome.as_str()),
            ],
        );
    }

    /// Record a `Snapshot` retained by the schedule-deletion cascade guard:
    /// bumps BOTH `kopiur_snapshot_deletions{outcome="cascade_retained"}` and
    /// the narrower `kopiur_snapshots_cascade_retained`, in the one place, so
    /// the two series can never drift apart. Call this INSTEAD OF
    /// `inc_snapshot_deletion(ns, SnapshotDeletionOutcome::CascadeRetained)`.
    pub fn inc_snapshot_cascade_retained(&self, ns: &str) {
        self.inc_snapshot_deletion(ns, SnapshotDeletionOutcome::CascadeRetained);
        self.snapshot
            .snapshots_cascade_retained
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Record a `Snapshot` retained by the policy-deletion cascade: bumps BOTH
    /// `kopiur_snapshot_deletions{outcome="policy_cascade_retained"}` and the
    /// narrower `kopiur_snapshots_policy_cascade_retained`, in the one place,
    /// so the two series can never drift apart. Call this INSTEAD OF
    /// `inc_snapshot_deletion(ns, SnapshotDeletionOutcome::PolicyCascadeRetained)`.
    pub fn inc_snapshot_policy_cascade_retained(&self, ns: &str) {
        self.inc_snapshot_deletion(ns, SnapshotDeletionOutcome::PolicyCascadeRetained);
        self.snapshot
            .snapshots_policy_cascade_retained
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count one `Snapshot` child acted on by the `SnapshotPolicy`
    /// deletion-cascade finalizer in `namespace`, under `mode`
    /// (`stamp_and_delete` under Retain, bare `delete_only` under Delete —
    /// NOT the non-blocking `stamp_only` reclassification).
    pub fn inc_policy_cascade_children_deleted(&self, ns: &str, mode: PolicyCascadeMode) {
        self.snapshot.policy_cascade_children_deleted.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("mode", mode.as_str()),
            ],
        );
    }

    /// Count one replication run reaching a terminal mover-Job outcome.
    ///
    /// Called from exactly one place —
    /// [`crate::replication_run::observe_and_count_runs`], immediately after
    /// the durable `run-counted` marker lands on the Job — so cron and manual
    /// runs of both kinds are attributed by one rule and cannot double-count.
    pub fn inc_replication_run(
        &self,
        kind: ReplicationKind,
        trigger: ReplicationRunTrigger,
        outcome: ReplicationRunOutcome,
    ) {
        self.snapshot.replication_runs.add(
            1,
            &[
                KeyValue::new("kind", kind.as_str()),
                KeyValue::new("trigger", trigger.as_str()),
                KeyValue::new("outcome", outcome.as_str()),
            ],
        );
    }

    /// Count one mass-deletion batch-delete Job reaching a terminal outcome.
    pub fn inc_snapshot_delete_batch_job(&self, outcome: BatchJobOutcome) {
        self.snapshot
            .snapshot_delete_batch_jobs
            .add(1, &[KeyValue::new("outcome", outcome.as_str())]);
    }

    /// Count `n` batch-delete Job members resolving to `outcome`.
    pub fn inc_snapshot_delete_batch_members(&self, outcome: BatchMemberOutcome, n: u64) {
        self.snapshot
            .snapshot_delete_batch_members
            .add(n, &[KeyValue::new("outcome", outcome.as_str())]);
    }

    /// Count a Snapshot CR created by a SnapshotSchedule.
    pub fn inc_schedule_backup_created(&self, ns: &str, name: &str) {
        self.snapshot
            .schedule_backups_created
            .add(1, &ns_name(ns, name));
    }

    /// Count `n` discovered Snapshots auto-adopted into a `SnapshotPolicy`
    /// (labels: `namespace`, `policy`). Called once per adoption wave with the
    /// wave's count.
    pub fn inc_snapshots_adopted(&self, ns: &str, policy: &str, n: u64) {
        self.snapshot.snapshots_adopted.add(
            n,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("policy", policy.to_string()),
            ],
        );
    }

    /// Count a backup refused by policy. `reason` is the same machine-readable
    /// label as the Event/condition reason (e.g. `RepositoryReadOnly`,
    /// `PrivilegedMoverNotPermitted`) so dashboards and `kubectl get events`
    /// agree on the cause.
    pub fn inc_backup_refused(&self, ns: &str, name: &str, reason: &'static str) {
        self.snapshot.backups_refused.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
                KeyValue::new("reason", reason),
            ],
        );
    }
}
