//! `SnapshotReplication`'s hooks into the shared replication scheduling pass
//! (`crate::replication_run`): the `ReplicationCr` accessors and the
//! `ReplicationDriver`.

use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::replication_run::{ExtraCondition, Pass, ReplicationCr, ReplicationDriver};
use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{CronSpec, PhaseLabel, ReplicationManualRunStatus};
use kopiur_api::{SnapshotReplication, SnapshotReplicationPhase};

use super::{
    OverlapVerdict, idle_heal, overlap_condition, projection_enabled, reap_srepl_projections,
    snapshot_replication_job_name, spawn_snapshot_replication_job,
};

/// This reconciler's discriminant for the plumbing shared with
/// `RepositoryReplication` (Job labels, manual Job names, metric labels).
pub(super) const KIND: ReplicationKind = ReplicationKind::Snapshot;

impl ReplicationCr for SnapshotReplication {
    type Phase = SnapshotReplicationPhase;
    const KIND: ReplicationKind = KIND;
    const KIND_STR: &'static str = "SnapshotReplication";
    const SUSPENDED: Self::Phase = SnapshotReplicationPhase::Suspended;
    const FAILED: Self::Phase = SnapshotReplicationPhase::Failed;

    fn schedule(&self) -> &CronSpec {
        &self.spec.schedule
    }
    fn spec_suspended(&self) -> bool {
        self.spec.suspend
    }
    fn phase(&self) -> Option<&Self::Phase> {
        self.status.as_ref()?.phase.as_ref()
    }
    fn phase_is_suspended(phase: Option<&Self::Phase>) -> bool {
        match phase {
            Some(SnapshotReplicationPhase::Suspended) => true,
            Some(
                SnapshotReplicationPhase::Pending
                | SnapshotReplicationPhase::Replicating
                | SnapshotReplicationPhase::Succeeded
                | SnapshotReplicationPhase::Failed
                | SnapshotReplicationPhase::Unknown(_),
            )
            | None => false,
        }
    }
    /// Delegated to [`SnapshotReplicationPhase::is_unknown`] (exhaustive, in
    /// `kopiur_api`).
    fn unreadable_phase(&self) -> Option<&str> {
        let phase = self.phase()?;
        phase.is_unknown().then(|| phase.label())
    }
    fn conditions(&self) -> Vec<Condition> {
        self.status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default()
    }
    fn last_replicated(&self) -> Option<&str> {
        self.status.as_ref()?.last_replicated.as_deref()
    }
    fn manual_run(&self) -> Option<&ReplicationManualRunStatus> {
        self.status.as_ref()?.manual_run.as_ref()
    }
    fn status_value(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.status.as_ref()?).ok()
    }
    fn extend_ready_status(&self, _status: &mut serde_json::Value) {}
}

/// The `SnapshotReplication` hooks of the shared scheduling pass.
pub(super) struct SrDriver<'a> {
    pub(super) source: &'a ResolvedRepository,
    pub(super) dest: &'a ResolvedRepository,
    /// This pass's destination identity-overlap verdict (never `Stall` here —
    /// that returns before scheduling).
    pub(super) overlap: &'a OverlapVerdict,
}

impl ReplicationDriver for SrDriver<'_> {
    type Cr = SnapshotReplication;
    const NOUN: &'static str = "snapshot-replication";

    fn source(&self) -> &ResolvedRepository {
        self.source
    }
    fn cron_job_name(name: &str, slot: DateTime<Utc>) -> String {
        snapshot_replication_job_name(name, slot)
    }
    fn extra_condition(&self) -> Option<ExtraCondition> {
        Some(overlap_condition(self.overlap))
    }
    async fn spawn(
        &self,
        pass: &Pass<'_, Self>,
        job_name: &str,
        slot: DateTime<Utc>,
        trigger: ReplicationRunTrigger,
    ) -> Result<()> {
        let (ctx, namespace, name, repl) = (pass.ctx, pass.namespace, pass.name, pass.repl);
        let (source, dest) = (self.source, self.dest);
        spawn_snapshot_replication_job(
            ctx, namespace, name, job_name, repl, source, dest, slot, trigger,
        )
        .await
    }
    /// The Job is terminal, so no pod can still read the projected copies —
    /// reclaim them now rather than only at the next idle (gated like the idle
    /// reap: with projection off nothing was projected under these prefixes).
    /// Then nudge BOTH endpoint repositories to re-verify their backends — both
    /// ends are real repository CRs and either backend may be the failing one.
    async fn after_job_failed(&self, pass: &Pass<'_, Self>) {
        let (ctx, repl, namespace, name) = (pass.ctx, pass.repl, pass.namespace, pass.name);
        if projection_enabled(repl) {
            reap_srepl_projections(ctx, repl, namespace, name).await;
        }
        for (side, rref) in [
            ("source", &repl.spec.source_ref),
            ("destination", &repl.spec.destination_ref),
        ] {
            io::nudge_repository_reverify(ctx, rref, namespace, &format!("{name}/{side}")).await;
        }
    }
    /// The idle heal pass: reap cross-namespace discovered duplicates
    /// (ClusterRepository destinations, A6) and any lingering projected
    /// credential copies.
    async fn on_idle(&self, pass: &Pass<'_, Self>) -> Result<()> {
        let (ctx, repl, observed) = (pass.ctx, pass.repl, pass.observed);
        idle_heal(ctx, repl, observed, pass.namespace, pass.name, self.dest).await
    }
}
