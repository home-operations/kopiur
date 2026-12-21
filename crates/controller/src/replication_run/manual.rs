//! On-demand run requests: the run-requested annotation, the per-kind strings
//! and Job names, `status.manualRun` projection, and settling a manual run's Job.

use crate::consts::{
    COMPONENT_LABEL, REPLICATION_COMPONENT, REPLICATION_INSTANCE_LABEL, RUN_REQUESTED_ANNOTATION,
    RUN_TRIGGER_ANNOTATION, SNAPSHOT_REPLICATION_COMPONENT, SNAPSHOT_REPLICATION_INSTANCE_LABEL,
};
use crate::error::{Error, Result};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::naming::suffixed_job_name;
use crate::run_outcome::ReadyOverride;
use crate::snapshot::job_terminal_state;
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::common::{PhaseLabel, ReplicationManualRunPhase, ReplicationManualRunStatus};
use kube::Api;
use std::collections::BTreeMap;

/// Every kind-specific string the shared plumbing needs, resolved by an
/// exhaustive `match` on [`ReplicationKind`] so a third replication kind cannot
/// compile until it states its own Job labels, name token, and CLI command.
struct KindStrings {
    /// `COMPONENT_LABEL` value on this kind's mover Jobs.
    component: &'static str,
    /// Label tying a mover Job back to its owning CR.
    instance_label: &'static str,
    /// Job-name infix for a MANUAL run — distinct from the cron infix
    /// (`repl`/`srepl`) so a manual run at second X can never collide with a
    /// cron slot at second X, and distinct BETWEEN kinds so two same-named CRs
    /// of different kinds in one namespace never collide either.
    manual_token: &'static str,
    /// The `kubectl kopiur` invocation that stamps a run request for this kind,
    /// quoted verbatim in the malformed-annotation fix hint.
    run_command: &'static str,
}

fn strings(kind: ReplicationKind) -> KindStrings {
    match kind {
        ReplicationKind::Repository => KindStrings {
            component: REPLICATION_COMPONENT,
            instance_label: REPLICATION_INSTANCE_LABEL,
            manual_token: "mrepl",
            run_command: "kubectl kopiur replication run --kind repository",
        },
        ReplicationKind::Snapshot => KindStrings {
            component: SNAPSHOT_REPLICATION_COMPONENT,
            instance_label: SNAPSHOT_REPLICATION_INSTANCE_LABEL,
            manual_token: "msrepl",
            run_command: "kubectl kopiur replication run --kind snapshot",
        },
    }
}

/// The single-flight / counting label selector for one CR's mover Jobs. The
/// instance value is [`kopiur_api::naming::label_value`] of the CR name, what
/// the Job builders stamp (#887).
pub fn job_selector(kind: ReplicationKind, cr_name: &str) -> String {
    let s = strings(kind);
    format!(
        "{COMPONENT_LABEL}={},{}={}",
        s.component,
        s.instance_label,
        kopiur_api::naming::label_value(cr_name)
    )
}

/// An UNHANDLED run request: the annotation value verbatim (what
/// `status.manualRun.requestedAt` pins) plus the instant it parses to (the
/// slot the Job runs for).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// The `run-requested` annotation value exactly as the user wrote it.
    pub raw: String,
    /// The parsed request instant, used as the run's slot.
    pub at: DateTime<Utc>,
}

/// What the `run-requested` annotation asks for, when there is an UNHANDLED
/// request. Pure apart from the version-skew warning (ADR §5.2).
///
/// `None` when no annotation is present, or when `manual` already TERMINALLY
/// answers this exact `requestedAt`. `Pending` and `Running` are deliberately
/// not answers: `Pending` means the request was recorded while the replication
/// was suspended and still owes a run, and `Running` means a Job exists or
/// existed — the reconcile body resolves that separately. Unparseable values
/// are validation errors (the annotation is user input).
///
/// `kind_label`/`namespace`/`name` are only used to NAME an unreadable stored
/// phase before it is overwritten (see [`crate::io::warn_unreadable_phase`]) —
/// re-driving is idempotent here because the Job name is keyed on the request
/// timestamp, so the self-heal is right; it must simply never be silent.
pub fn manual_run_request(
    kind: ReplicationKind,
    annotations: Option<&BTreeMap<String, String>>,
    manual: Option<&ReplicationManualRunStatus>,
    namespace: &str,
    name: &str,
) -> Result<Option<RunRequest>> {
    let Some(raw) = annotations.and_then(|a| a.get(RUN_REQUESTED_ANNOTATION)) else {
        return Ok(None);
    };
    // Dedupe BEFORE parsing: a terminally-answered request stays answered even
    // if the stored value is later re-written to something unparseable.
    if manual.is_some_and(|m| m.answers(raw)) {
        return Ok(None);
    }
    // Not deduped, and the recorded phase is one this build cannot read: the
    // request will be re-driven and `status.manualRun.phase` overwritten. Name
    // it first — the overwrite is the deliberate self-heal for a driving
    // reconciler, never a silent one.
    if let Some(p) = manual
        .filter(|m| m.requested_at.as_deref() == Some(raw.as_str()))
        .and_then(|m| m.phase.as_ref())
        .filter(|p| p.is_unknown())
    {
        crate::io::warn_unreadable_phase(
            &format!("{} (manualRun)", kind.as_str()),
            namespace,
            name,
            p.label(),
        );
    }
    // Shared parse (also enforced at admission by the webhook) — one
    // validator, two callers.
    match kopiur_api::common::parse_run_requested_at(annotations, strings(kind).run_command) {
        Ok(Some(at)) => Ok(Some(RunRequest {
            raw: raw.clone(),
            at,
        })),
        // Unreachable in practice (the key is present, we read it above), but
        // "no request" is the only honest answer if it ever happens.
        Ok(None) => Ok(None),
        Err(msg) => Err(Error::Validation(msg)),
    }
}

/// Deterministic, ≤52-char, DNS-1123-safe Job name for a MANUAL replication
/// run: `<cr>-<token>-<unix_request>` (truncate + hash long CR names, exactly
/// like the per-slot cron names).
///
/// Keying on the REQUEST timestamp is what makes re-driving safe: the same
/// request always resolves to the same Job, so an interrupted reconcile
/// re-observes the Job it already created instead of launching a second one.
pub fn manual_replication_job_name(
    kind: ReplicationKind,
    cr: &str,
    requested: DateTime<Utc>,
) -> String {
    let suffix = format!("-{}-{}", strings(kind).manual_token, requested.timestamp());
    suffixed_job_name(cr, &suffix)
}

/// `status.manualRun` for a request in one phase. Terminal phases stamp
/// `completedAt`; the in-flight ones deliberately do not.
pub fn manual_run_status(
    request: &RunRequest,
    phase: ReplicationManualRunPhase,
    now: DateTime<Utc>,
) -> ReplicationManualRunStatus {
    // Exhaustive: a new phase must state whether it is a completion instant.
    let completed_at = match &phase {
        ReplicationManualRunPhase::Succeeded | ReplicationManualRunPhase::Failed => {
            Some(now.to_rfc3339())
        }
        ReplicationManualRunPhase::Pending
        | ReplicationManualRunPhase::Running
        | ReplicationManualRunPhase::Unknown(_) => None,
    };
    ReplicationManualRunStatus {
        requested_at: Some(request.raw.clone()),
        phase: Some(phase),
        completed_at,
    }
}

/// `status.manualRun` for a request whose Job was TTL-reaped before its
/// outcome was read (`ManualRunOutcomeLost`): `Failed` — it answers the request
/// so it is not silently re-run — but with `completedAt: None` (serialized as
/// an explicit `null`), because the true completion instant is UNKNOWN.
///
/// Stamping `now` would be a lie with teeth: if the run actually succeeded,
/// the mover already stamped `lastReplicated` EARLIER than `now`, and
/// [`idle_ready`] would then report a failure newer than the last success —
/// a sticky false `Stalled`. With no instant, `idle_ready` only holds
/// `Stalled` when nothing has ever replicated.
pub fn lost_outcome_manual_run(request: &RunRequest) -> ReplicationManualRunStatus {
    ReplicationManualRunStatus {
        requested_at: Some(request.raw.clone()),
        phase: Some(ReplicationManualRunPhase::Failed),
        completed_at: None,
    }
}

/// Whether `manual` already records THIS request as `Running` — the signal that
/// a Job existed and was TTL-reaped before its outcome could be observed.
pub fn recorded_running(manual: Option<&ReplicationManualRunStatus>, request: &RunRequest) -> bool {
    manual.is_some_and(|m| {
        m.requested_at.as_deref() == Some(request.raw.as_str())
            && m.phase
                .as_ref()
                .is_some_and(ReplicationManualRunPhase::implies_job_launched)
    })
}

/// What `status.manualRun` a SUSPENDED replication should write for an
/// unanswered request — `None` meaning "write nothing, leave what is recorded
/// standing".
///
/// `Pending` is only correct for a request whose Job has NOT been launched.
/// When `suspend` is flipped while the requested Job is already in flight the
/// recorded phase is `Running`, and overwriting it with `Pending` would be
/// wrong twice over:
///
/// * it LIES — `Pending` is documented (and reported by `kubectl kopiur
///   replication run --wait`) as "recorded but not started"; and
/// * it defeats the lost-outcome guard. [`recorded_running`] is the only
///   evidence that a Job ever existed, so once it is overwritten a Job that
///   TTL-reaps during the suspension (1h) leaves no trace, and the first
///   reconcile after the resume silently RE-RUNS side-effectful work instead of
///   reporting `ManualRunOutcomeLost`.
///
/// The suspension is still surfaced either way — [`suspended_report`](super::suspended_report) fires its
/// distinct `Ready` reason on the presence of the request, not on this write.
pub fn suspended_manual_run(
    request: &RunRequest,
    manual: Option<&ReplicationManualRunStatus>,
    now: DateTime<Utc>,
) -> Option<ReplicationManualRunStatus> {
    if recorded_running(manual, request) {
        return None;
    }
    Some(manual_run_status(
        request,
        ReplicationManualRunPhase::Pending,
        now,
    ))
}

/// The Job annotations a replication mover Job carries for one run: the slot it
/// runs (RFC3339, the caller's own annotation key) and the trigger that asked
/// for it (so the outcome metric can attribute cron vs manual without the CR).
pub fn run_job_annotations(
    slot_annotation: &str,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> BTreeMap<String, String> {
    let mut annotations = BTreeMap::new();
    annotations.insert(slot_annotation.to_string(), slot.to_rfc3339());
    annotations.insert(
        RUN_TRIGGER_ANNOTATION.to_string(),
        trigger.as_str().to_string(),
    );
    annotations
}

/// Observe-only bookkeeping for a HELD replication (its repository suspended
/// or not Ready, or the CR itself `spec.suspend`): when the pending request is
/// recorded `Running` and its manual Job has since settled, answer
/// `status.manualRun` `Succeeded`/`Failed`. Launches nothing, writes no
/// `Ready` condition.
///
/// The held paths return before the kind's `handle_manual_run`, so without
/// this a Job that finished during a hold longer than its TTL left the request
/// `Running`, and the resumed reconcile reported `ManualRunOutcomeLost` for a
/// run that worked (PR #706 review). A Job that is still running, or already
/// gone, is left to the resumed path. `current_status` is the CR's `.status`
/// as JSON, so a repeat observation is a no-op write.
#[allow(clippy::too_many_arguments)]
pub async fn observe_settled_manual_run<K>(
    api: &Api<K>,
    job_api: &Api<Job>,
    kind: ReplicationKind,
    namespace: &str,
    name: &str,
    annotations: Option<&BTreeMap<String, String>>,
    manual: Option<&ReplicationManualRunStatus>,
    current_status: Option<&serde_json::Value>,
) -> Result<()>
where
    K: kube::Resource + serde::de::DeserializeOwned + Clone + std::fmt::Debug,
{
    // A malformed request is surfaced by the unheld path; nothing to observe.
    let Ok(Some(request)) = manual_run_request(kind, annotations, manual, namespace, name) else {
        return Ok(());
    };
    if !recorded_running(manual, &request) {
        return Ok(());
    }
    let job_name = manual_replication_job_name(kind, name, request.at);
    let Some(job) = job_api.get_opt(&job_name).await? else {
        return Ok(());
    };
    let phase = match job_terminal_state(&job) {
        Some(true) => ReplicationManualRunPhase::Succeeded,
        Some(false) => ReplicationManualRunPhase::Failed,
        None => return Ok(()),
    };
    crate::io::patch_status_if_changed(
        api,
        name,
        current_status,
        serde_json::json!({ "manualRun": manual_run_status(&request, phase, Utc::now()) }),
    )
    .await?;
    Ok(())
}

/// `Ready` reason for a failed replication run — scheduled or requested.
pub const REPLICATION_FAILED_REASON: &str = "ReplicationFailed";

/// The CONTROLLER's fallback `Ready` message for a failed REQUESTED run (what /
/// why / fix), used by the pass that observes the failure and by
/// [`idle_ready`] on later passes.
///
/// In the common path it is NOT what users see: the mover itself writes
/// `Ready=False`/`ReplicationFailed` with the real kopia error, and
/// `patch_ready_if_changed` preserves the stored `Ready` message whenever
/// `Ready`'s `(status, reason)` already match (while still restoring the
/// `Reconciling`/`Stalled` companions and `observedGeneration`), so the mover's
/// message is kept — deliberately, it carries the actual cause. This text lands
/// only when the mover could not write status (pod crash / OOM-kill) or after
/// `ManualRunOutcomeLost`.
pub fn failed_manual_run_message(requested_at: Option<&str>) -> String {
    // Without a recorded request time, say nothing rather than print a
    // placeholder (`run-requested <unknown>`).
    let when = requested_at
        .map(|at| format!(" (run-requested {at})"))
        .unwrap_or_default();
    format!(
        "the requested replication run{when} failed, and no replication has succeeded \
         since. Fix: read the failed Job's pod logs, correct the cause, then request a new run \
         with `kubectl kopiur replication run` or wait for the next scheduled run; a later \
         successful run clears this"
    )
}

/// **Pure.** What the idle (nothing-due) arm reports when THIS pass left no
/// stall (#871).
///
/// `Stalled`/[`REPLICATION_FAILED_REASON`] while the recorded requested run is
/// `Failed` and its `completedAt` is newer than `lastReplicated` (or nothing has
/// ever replicated) — so an answered failure no longer reverts to `Ready/Idle`
/// one reconcile later. A later successful run (scheduled or requested) stamps
/// a newer `lastReplicated` and clears it. Otherwise `Ready`/`Idle`.
///
/// A `Failed` record with no (or an unparseable) `completedAt` only sticks
/// when nothing has ever replicated: with a success on record we cannot prove
/// the failure is the newer of the two, and wedging `Stalled` forever is worse.
/// That is exactly the shape [`lost_outcome_manual_run`] records: a Job reaped
/// before its outcome was read may well have SUCCEEDED (stamping
/// `lastReplicated` itself), so it must not read as a failure newer than that.
/// Deterministic in its inputs, so the transition-guarded `Ready` write never
/// flaps between the two answers.
pub fn idle_ready(
    manual: Option<&ReplicationManualRunStatus>,
    last_replicated: Option<&str>,
) -> ReadyOverride {
    match manual.filter(|m| failed_since_last_success(m, last_replicated)) {
        Some(m) => ReadyOverride {
            outcome: crate::io::ReadyOutcome::Stalled,
            reason: REPLICATION_FAILED_REASON,
            message: failed_manual_run_message(m.requested_at.as_deref()),
        },
        None => ReadyOverride {
            outcome: crate::io::ReadyOutcome::Ready,
            reason: "Idle",
            message: "idle; waiting for the next scheduled run".to_string(),
        },
    }
}

/// Whether `manual` records a FAILED run that no later success superseded.
fn failed_since_last_success(
    manual: &ReplicationManualRunStatus,
    last_replicated: Option<&str>,
) -> bool {
    // Exhaustive: a new phase must state whether it is a sticky failure.
    let failed = match manual.phase.as_ref() {
        Some(ReplicationManualRunPhase::Failed) => true,
        Some(
            ReplicationManualRunPhase::Pending
            | ReplicationManualRunPhase::Running
            | ReplicationManualRunPhase::Succeeded
            | ReplicationManualRunPhase::Unknown(_),
        )
        | None => false,
    };
    if !failed {
        return false;
    }
    let parse = |s: &str| DateTime::parse_from_rfc3339(s).ok();
    let Some(success) = last_replicated.and_then(parse) else {
        return true;
    };
    manual
        .completed_at
        .as_deref()
        .and_then(parse)
        .is_some_and(|failed_at| failed_at > success)
}
