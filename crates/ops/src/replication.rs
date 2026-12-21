//! Replication reporting: the join behind `kubectl kopiur replication`.
//!
//! An out-of-band replication run is requested by stamping the `run-requested`
//! annotation; the operator routes it through the SAME mover/gate/single-flight
//! path as the cron slots and answers in `status.manualRun`.
//!
//! Both replication kinds (`RepositoryReplication`, `SnapshotReplication`) are
//! covered by one interface, because "run my replication now" is one intent —
//! the kind is a detail of which object holds the schedule.

use chrono::{DateTime, SecondsFormat, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{ReplicationManualRunPhase, ReplicationManualRunStatus};
use kopiur_api::consts::RUN_REQUESTED_ANNOTATION;
use kopiur_api::{RepositoryReplication, SnapshotReplication};
use kube::api::{Api, Patch};
use serde::de::DeserializeOwned;

use crate::ctx::{OpsCtx, merge_patch_params};
use crate::error::{OpsError, classify_kube, scope_suffix};

/// The two kinds a replication run can target, behind one interface: naming for
/// messages plus the `status.manualRun`/`status.conditions` reads the command
/// needs. Implemented for exactly the two replication CRs, so a third kind
/// cannot be targeted without stating its naming here.
pub trait ReplicationTarget:
    kube::Resource<Scope = kube::core::NamespaceResourceScope, DynamicType = ()>
    + Clone
    + std::fmt::Debug
    + DeserializeOwned
    + Send
    + 'static
{
    /// CamelCase kind, for messages.
    const KIND: &'static str;
    /// Lowercase singular, for `<singular>.<group>/<name>` output.
    const SINGULAR: &'static str;
    /// Lowercase plural, for RBAC hints and `kubectl get` remediation.
    const PLURAL: &'static str;
    /// The label tying THIS kind's mover Jobs to their owning CR, for the
    /// "where are the logs" hint. An associated const rather than a lookup:
    /// a third replication kind cannot compile until it names its own label,
    /// where a string dispatch would have silently handed it another kind's.
    const INSTANCE_LABEL: &'static str;

    /// `status.manualRun`, absent until a run has ever been requested.
    fn manual_run(&self) -> Option<&ReplicationManualRunStatus>;
    /// `status.conditions`, where the failure detail lives.
    fn conditions(&self) -> &[Condition];
}

impl ReplicationTarget for RepositoryReplication {
    const KIND: &'static str = "RepositoryReplication";
    const SINGULAR: &'static str = "repositoryreplication";
    const PLURAL: &'static str = "repositoryreplications";
    const INSTANCE_LABEL: &'static str = kopiur_api::consts::REPLICATION_LABEL;

    fn manual_run(&self) -> Option<&ReplicationManualRunStatus> {
        self.status.as_ref()?.manual_run.as_ref()
    }
    fn conditions(&self) -> &[Condition] {
        self.status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default()
    }
}

impl ReplicationTarget for SnapshotReplication {
    const KIND: &'static str = "SnapshotReplication";
    const SINGULAR: &'static str = "snapshotreplication";
    const PLURAL: &'static str = "snapshotreplications";
    const INSTANCE_LABEL: &'static str = kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL;

    fn manual_run(&self) -> Option<&ReplicationManualRunStatus> {
        self.status.as_ref()?.manual_run.as_ref()
    }
    fn conditions(&self) -> &[Condition] {
        self.status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default()
    }
}

/// Which replication kind a name refers to. Closed enum: every dispatch
/// `match`es it exhaustively, so a future replication kind cannot compile
/// until each front end is extended too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationKind {
    /// RepositoryReplication — blob mirror (`kopia repository sync-to`).
    RepositoryReplication,
    /// SnapshotReplication — logical copy (`kopia snapshot migrate`).
    SnapshotReplication,
}

/// The annotation merge-patch for one run request. Pure.
///
/// Deliberately ONE annotation: unlike a maintenance run there is no companion
/// `run-mode`, because a replication has exactly one kind of run — so this must
/// never write (or clear) that key on a replication object.
pub fn run_patch(requested_at: &str) -> serde_json::Value {
    serde_json::json!({
        "metadata": { "annotations": { RUN_REQUESTED_ANNOTATION: requested_at } }
    })
}

/// Did `status.manualRun` answer THIS request (matching `requestedAt`)?
/// `Ok` = succeeded, `Err` = failed, `None` = keep waiting.
/// Exhaustive over [`ReplicationManualRunPhase`].
pub fn answered<K: ReplicationTarget>(
    obj: &K,
    requested_at: &str,
) -> Option<Result<Box<K>, Box<K>>> {
    let manual = obj.manual_run()?;
    if manual.requested_at.as_deref() != Some(requested_at) {
        return None;
    }
    match manual.phase.as_ref()? {
        // Recorded but blocked (suspended, or queued behind an in-flight run)
        // — the run is still owed, so keep waiting; the caller's timeout
        // bounds it and its hint names both causes.
        ReplicationManualRunPhase::Pending => None,
        ReplicationManualRunPhase::Running => None,
        ReplicationManualRunPhase::Succeeded => Some(Ok(Box::new(obj.clone()))),
        ReplicationManualRunPhase::Failed => Some(Err(Box::new(obj.clone()))),
        // Not an answer this build can read: keep waiting rather than reporting
        // a success or a failure we cannot substantiate.
        ReplicationManualRunPhase::Unknown(_) => None,
    }
}

/// Failure detail from the conditions (the manual-run status itself has no
/// failure block; the reconciler writes the reason into conditions). Pure.
pub fn failure_detail<K: ReplicationTarget>(obj: &K, name: &str, requested_at: &str) -> String {
    let condition_msg = obj
        .conditions()
        .iter()
        .find(|c| c.status == "False")
        .map(|c| format!(" ({}): {}", c.reason, c.message))
        .unwrap_or_default();
    format!(
        "{} {name} requested run ({requested_at}) failed{condition_msg}\n\
         Find its Jobs with `kubectl get jobs -l {}={}`\n",
        K::KIND,
        K::INSTANCE_LABEL,
        kopiur_api::naming::label_value(name),
    )
}

/// Which kind `name` refers to when the caller did not say: exactly one of the
/// two must exist under that name in the context's namespace. Zero is a
/// not-found (the message names both plurals); two is ambiguous and asks the
/// caller to pick, rather than guessing which replication they meant to fire.
pub async fn detect_kind(ctx: &OpsCtx, name: &str) -> Result<ReplicationKind, OpsError> {
    let ns = ctx.namespace.as_str();
    let repo: Api<RepositoryReplication> = Api::namespaced(ctx.client.clone(), ns);
    let snap: Api<SnapshotReplication> = Api::namespaced(ctx.client.clone(), ns);
    let repo_hit = repo.get_opt(name).await.map_err(|e| {
        classify_kube(
            "get",
            RepositoryReplication::KIND,
            RepositoryReplication::PLURAL,
            Some(ns),
            Some(name),
            e,
        )
    })?;
    let snap_hit = snap.get_opt(name).await.map_err(|e| {
        classify_kube(
            "get",
            SnapshotReplication::KIND,
            SnapshotReplication::PLURAL,
            Some(ns),
            Some(name),
            e,
        )
    })?;
    match (repo_hit.is_some(), snap_hit.is_some()) {
        (true, false) => Ok(ReplicationKind::RepositoryReplication),
        (false, true) => Ok(ReplicationKind::SnapshotReplication),
        (true, true) => Err(OpsError::AmbiguousTarget {
            what: format!(
                "a RepositoryReplication and a SnapshotReplication are both named {name} in \
                 namespace {ns} (use --kind repository or --kind snapshot)"
            ),
            candidates: format!(
                "{}/{name}, {}/{name}",
                RepositoryReplication::SINGULAR,
                SnapshotReplication::SINGULAR
            ),
        }),
        (false, false) => Err(OpsError::NotFound {
            kind: "RepositoryReplication/SnapshotReplication",
            plural: "repositoryreplications,snapshotreplications",
            name: name.to_string(),
            scope: scope_suffix(Some(ns)),
            scope_flag: format!(" -n {ns}"),
        }),
    }
}

/// Stamp the run-request annotation on one replication object and return the
/// `requestedAt` timestamp, which is the token `status.manualRun` echoes back —
/// [`answered`] matches on it so a PREVIOUS run's outcome can never be mistaken
/// for this one's. The patch is attributed to `ctx.field_manager`.
pub async fn request_run<K: ReplicationTarget>(
    ctx: &OpsCtx,
    name: &str,
    now: DateTime<Utc>,
) -> Result<String, OpsError> {
    let ns = ctx.namespace.as_str();
    let api: Api<K> = Api::namespaced(ctx.client.clone(), ns);
    let requested_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let params = merge_patch_params(&ctx.field_manager);
    api.patch(name, &params, &Patch::Merge(run_patch(&requested_at)))
        .await
        .map_err(|e| classify_kube("patch", K::KIND, K::PLURAL, Some(ns), Some(name), e))?;
    Ok(requested_at)
}

/// [`request_run`] for a kind decided at runtime — what a front end holding a
/// [`ReplicationKind`] (from `--kind`, or from [`detect_kind`]) actually needs.
///
/// Exhaustive over [`ReplicationKind`]: a third replication kind cannot compile
/// until its route is stated here, so no front end can silently fail to fire
/// one. The generic [`request_run`] stays public for callers that know the kind
/// statically.
pub async fn request_run_by_kind(
    ctx: &OpsCtx,
    kind: ReplicationKind,
    name: &str,
    now: DateTime<Utc>,
) -> Result<String, OpsError> {
    match kind {
        ReplicationKind::RepositoryReplication => {
            request_run::<RepositoryReplication>(ctx, name, now).await
        }
        ReplicationKind::SnapshotReplication => {
            request_run::<SnapshotReplication>(ctx, name, now).await
        }
    }
}

#[cfg(test)]
mod tests;
