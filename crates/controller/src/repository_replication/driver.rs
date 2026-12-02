//! `RepositoryReplication`'s hooks into the shared replication scheduling pass
//! (`crate::replication_run`): the `ReplicationCr` accessors and the
//! `ReplicationDriver`.

use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::replication_run::{ExtraCondition, Pass, ReplicationCr, ReplicationDriver};
use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{CronSpec, PhaseLabel, ReplicationManualRunStatus};
use kopiur_api::{RepositoryReplication, RepositoryReplicationPhase};

use super::{replication_job_name, spawn_replication_job};

/// This reconciler's discriminant for the plumbing shared with
/// `SnapshotReplication` (Job labels, manual Job names, metric labels).
pub(super) const KIND: ReplicationKind = ReplicationKind::Repository;

impl ReplicationCr for RepositoryReplication {
    type Phase = RepositoryReplicationPhase;
    const KIND: ReplicationKind = KIND;
    const KIND_STR: &'static str = "RepositoryReplication";
    const SUSPENDED: Self::Phase = RepositoryReplicationPhase::Suspended;
    const FAILED: Self::Phase = RepositoryReplicationPhase::Failed;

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
            Some(RepositoryReplicationPhase::Suspended) => true,
            Some(
                RepositoryReplicationPhase::Pending
                | RepositoryReplicationPhase::Replicating
                | RepositoryReplicationPhase::Succeeded
                | RepositoryReplicationPhase::Failed
                | RepositoryReplicationPhase::Unknown(_),
            )
            | None => false,
        }
    }
    /// Delegated to [`RepositoryReplicationPhase::is_unknown`], whose exhaustive
    /// `match` lives in `kopiur_api` (not an `if let … Unknown(_)` probe the
    /// phase ratchet is blind to).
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
    /// Mirror the destination backend kind for the print column (deterministic).
    fn extend_ready_status(&self, status: &mut serde_json::Value) {
        status["destinationBackend"] = serde_json::json!(self.spec.destination.kind_str());
    }
}

/// The `RepositoryReplication` hooks of the shared scheduling pass.
pub(super) struct RrDriver<'a> {
    /// The source repository (the only repository object; the destination is
    /// an inline `Backend`).
    pub(super) repo: &'a ResolvedRepository,
}

impl ReplicationDriver for RrDriver<'_> {
    type Cr = RepositoryReplication;
    const NOUN: &'static str = "replication";

    fn source(&self) -> &ResolvedRepository {
        self.repo
    }
    fn cron_job_name(name: &str, slot: DateTime<Utc>) -> String {
        replication_job_name(name, slot)
    }
    fn extra_condition(&self) -> Option<ExtraCondition> {
        None
    }
    async fn spawn(
        &self,
        pass: &Pass<'_, Self>,
        job_name: &str,
        slot: DateTime<Utc>,
        trigger: ReplicationRunTrigger,
    ) -> Result<()> {
        let (ctx, namespace, name, repl) = (pass.ctx, pass.namespace, pass.name, pass.repl);
        spawn_replication_job(
            ctx, namespace, name, job_name, repl, self.repo, slot, trigger,
        )
        .await
    }
    /// Nudge the SOURCE repository to re-verify its backend, unconditionally: the
    /// replication mover writes no `status.failure` block (condition-message-only),
    /// so there is no op/class to gate on.
    async fn after_job_failed(&self, pass: &Pass<'_, Self>) {
        let source = &pass.repl.spec.source_ref;
        io::nudge_repository_reverify(pass.ctx, source, pass.namespace, pass.name).await;
    }
    async fn on_idle(&self, _pass: &Pass<'_, Self>) -> Result<()> {
        Ok(())
    }
}
