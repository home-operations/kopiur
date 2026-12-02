//! `kopiur_replication_runs_total`: count each terminal replication Job exactly
//! once, marking it with `RUN_COUNTED_ANNOTATION`.

use crate::consts::{RUN_COUNTED_ANNOTATION, RUN_TRIGGER_ANNOTATION};
use crate::context::Context;
use crate::error::Result;
use crate::metrics::{ReplicationKind, ReplicationRunOutcome, ReplicationRunTrigger};
use crate::snapshot::job_terminal_state;
use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::{ListParams, Patch, PatchParams};

use super::job_selector;

/// What one reconcile learned from listing this CR's mover Jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunObservation {
    /// Whether any non-terminal mover Job is owned by this CR (the G3
    /// single-flight gate: never two replication Jobs for one CR).
    pub has_active: bool,
}

/// The metric attribution for one terminal Job, or `None` when it was already
/// counted. Pure, so the whole decision is unit-testable without a cluster.
///
/// The trigger comes from the Job's own [`RUN_TRIGGER_ANNOTATION`]; a Job
/// launched by an OLDER kopiur carries none, and is attributed to `cron` —
/// that build had no manual path at all, so `cron` is not a guess, it is the
/// only run it could have been.
pub fn run_to_count(job: &Job) -> Option<(ReplicationRunTrigger, ReplicationRunOutcome)> {
    let annotations = job.metadata.annotations.as_ref();
    if annotations.is_some_and(|a| a.contains_key(RUN_COUNTED_ANNOTATION)) {
        return None;
    }
    let outcome = match job_terminal_state(job)? {
        true => ReplicationRunOutcome::Succeeded,
        false => ReplicationRunOutcome::Failed,
    };
    let trigger = annotations
        .and_then(|a| a.get(RUN_TRIGGER_ANNOTATION))
        .and_then(|v| ReplicationRunTrigger::parse(v))
        .unwrap_or(ReplicationRunTrigger::Cron);
    Some((trigger, outcome))
}

/// List this CR's mover Jobs once: count every terminal run not yet counted
/// (stamping the durable marker first, so a crash between the two re-counts at
/// most one run rather than losing it), and report the single-flight gate.
///
/// Best-effort on the counting side by contract — a failed marker patch logs
/// and skips the increment, because a metric must never fail a reconcile that
/// would otherwise make progress. The single-flight answer is NOT best-effort:
/// a failed LIST propagates.
pub async fn observe_and_count_runs(
    ctx: &Context,
    job_api: &Api<Job>,
    kind: ReplicationKind,
    cr_name: &str,
) -> Result<RunObservation> {
    let selector = job_selector(kind, cr_name);
    let jobs = job_api
        .list(&ListParams::default().labels(&selector))
        .await?;
    let mut has_active = false;
    for job in &jobs.items {
        if job_terminal_state(job).is_none() {
            has_active = true;
            continue;
        }
        let Some((trigger, outcome)) = run_to_count(job) else {
            continue;
        };
        let Some(job_name) = job.metadata.name.as_deref() else {
            continue;
        };
        // Stamp first, count second. The ordering is a deliberate bias, not a
        // guarantee: a crash in the window between the two LOSES that run's
        // increment forever (the Job is now marked counted and no later
        // reconcile will revisit it). Counting first and stamping second would
        // trade that for a DOUBLE count on the same crash. Undercount wins —
        // this is an in-process counter that resets on every operator restart
        // anyway, so a rate/alert built on it already tolerates a missing
        // increment around a restart, whereas a phantom `outcome="failed"`
        // would page someone for a run that never failed.
        let body = Patch::Merge(serde_json::json!({
            "metadata": { "annotations": { RUN_COUNTED_ANNOTATION: outcome.as_str() } }
        }));
        match job_api
            .patch(job_name, &PatchParams::default(), &body)
            .await
        {
            Ok(_) => ctx.metrics.inc_replication_run(kind, trigger, outcome),
            Err(e) => tracing::debug!(
                replication = %cr_name,
                job = %job_name,
                error = %e,
                "could not mark the run as counted; will retry the run metric next reconcile"
            ),
        }
    }
    Ok(RunObservation { has_active })
}
