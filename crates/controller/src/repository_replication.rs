//! The `RepositoryReplication` reconciler (ADR-0005 §13(d)).
//!
//! Mirrors the `Maintenance` scheduler (`crate::maintenance`): the controller is the
//! *scheduler*. Each reconcile it decides whether a replication is due (croner +
//! deterministic jitter via [`crate::snapshot_schedule::next_fire`], seeded by the
//! CR UID), gates on the source repository being Ready, then spawns at most one
//! per-slot owned mover Job (`kopia repository sync-to`) and tracks it to terminal.
//! The mover PATCHes `.status` (phase, `lastReplicated`).
//!
//! Hardening matches maintenance: per-slot deterministic Job names, single-flight via
//! a label selector, a repo-ready gate, a requeue cap, and transition-guarded status.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::ScheduleDefaults;
use kopiur_api::{RepositoryReplication, RepositoryReplicationPhase, validate};
use kopiur_mover::workspec::{
    MoverOptions, MoverWorkSpec, Operation, ReplicateOp, ResolvedIdentity, TargetRef,
};

use crate::consts::{
    API_VERSION, COMPONENT_LABEL, REPLICATION_COMPONENT, REPLICATION_INSTANCE_LABEL,
    REPLICATION_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs, VolumeMountSpec};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::naming::short_hash;
use crate::pool::slot_gate_is_false;
use crate::replication_run::{
    ReplicationPoolGate, RunObservation, RunRequest, RunStall, heal_replication_slot_condition,
    idle_report, manual_replication_job_name, manual_run_request, manual_run_status,
    observe_and_count_runs, recorded_running, replication_pool_gate, replication_repository_hold,
    resumed_phase, run_job_annotations, suspended_manual_run, suspended_report,
};
use crate::snapshot::{backend_to_repository_connect, job_terminal_state};
use crate::snapshot_schedule::{next_fire, parse_go_duration};

/// How long a finished replication Job lingers before TTL-reaping.
const REPLICATION_JOB_TTL_SECS: i64 = 3600;
/// Requeue while a replication Job is in flight.
const REQUEUE_RUNNING: Duration = Duration::from_secs(30);
/// Requeue while waiting for the source repository to become Ready.
const REQUEUE_NOT_READY: Duration = Duration::from_secs(60);
/// Requeue after a failed replication Job (re-check / bounded retry once TTL-reaped).
const REQUEUE_FAILED: Duration = Duration::from_secs(300);
/// Upper bound on any requeue so the schedule/readiness is re-evaluated.
const REQUEUE_CAP: Duration = Duration::from_secs(1800);
/// This reconciler's discriminant for the plumbing shared with
/// `SnapshotReplication` (Job labels, manual Job names, metric labels).
const KIND: ReplicationKind = ReplicationKind::Repository;

/// Reconcile a `RepositoryReplication`.
#[tracing::instrument(skip(repl, ctx), fields(kind = "RepositoryReplication", namespace = %repl.namespace().unwrap_or_default(), name = %repl.name_any()))]
pub async fn reconcile(
    repl: std::sync::Arc<RepositoryReplication>,
    ctx: std::sync::Arc<Context>,
) -> Result<Action> {
    let start = std::time::Instant::now();
    let result = reconcile_inner(&repl, &ctx).await;
    ctx.metrics
        .record_reconcile("RepositoryReplication", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(repl: &RepositoryReplication, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers).
    let errs = validate::validate_repository_replication(&repl.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = repl
        .namespace()
        .ok_or_else(|| Error::Invariant("RepositoryReplication has no namespace".into()))?;
    let name = repl.name_any();
    let api: Api<RepositoryReplication> = Api::namespaced(ctx.client.clone(), &namespace);
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), &namespace);

    // Version skew: a phase written by a NEWER kopiur. Two facts shape what this
    // warning is for, and neither is the prompt-overwrite story the other
    // drivers have (see `io::warn_unreadable_phase`):
    //
    // - Nothing below READS `status.phase` — no branch, no gate, no dedupe — so
    //   an unreadable value changes no behavior: the replication keeps running
    //   its schedule normally.
    // - Nothing below promptly rewrites it either. Only the suspended path and
    //   the failure paths (a failed Job, or an idle pass carrying a stall from
    //   a requested run) pass a phase at all (and both go through
    //   `patch_ready_if_changed`, which short-circuits when the `Ready`
    //   condition is unchanged); the waiting, healthy-idle and in-flight paths
    //   pass `phase: None` or do not patch, and the terminal `Succeeded`/`Failed`
    //   stamp comes from the mover at the END of a run. So the value PERSISTS —
    //   potentially a whole schedule interval, until the next run stamps over it.
    //
    // Which is exactly why the warn is unconditional and repeats on every pass
    // (every 30s while a Job is in flight, otherwise up to the requeue cap): the
    // log is the only place this skew surfaces, so it has to keep surfacing
    // until the operator upgrade finishes.
    if let Some(label) = unreadable_phase(repl) {
        io::warn_unreadable_phase("RepositoryReplication", &namespace, &name, label);
    }

    // Count any terminal run this reconciler has not counted yet, and learn the
    // single-flight answer from the same LIST. FIRST, before every gate: a run
    // that finished just before the CR was suspended (or before its repository
    // went un-Ready) must still be counted, and the early returns below would
    // otherwise skip it until its Job TTL-reaped uncounted.
    let observed = observe_and_count_runs(ctx, &job_api, KIND, &name).await?;

    // §14(e): a suspended replication is skipped (surface phase + Ready=Reconciling).
    if repl.spec.suspend {
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return suspended(&api, repl, &namespace, &name).await;
    }
    heal_resumed_phase(&api, repl, &name, observed.has_active).await?;

    let source_ref = &repl.spec.source_ref;
    // Tenancy (#677) first: admission defers the allowedNamespaces gate when the
    // ClusterRepository did not exist yet. Then the launch-side (mirror Job
    // inputs) store-backed point read (#382 M2). A source that is missing or
    // refused is reported on `Ready` (reason `MissingDependency`/`BlockedOnGrant`)
    // before the error propagates to the error policy's Event + requeue; the
    // ClusterRepository/Repository watch re-enqueues this CR the moment the
    // source appears, so recovery is automatic.
    let repo = resolve_source(ctx, repl, &api, &name, &namespace).await?;

    // Gate on the source repository being strictly Ready. This DELIBERATELY
    // diverges from maintenance's G7 since #413: the #345 circuit breaker
    // pauses replication (fanning `sync-to` Jobs at a degraded backend is
    // doomed work), whereas maintenance is exempt because it is the cure for
    // a Degraded-because-slow repository.
    // #689: a SUSPENDED source repository holds the run under its own
    // `RepositorySuspended` reason.
    let availability = io::repository_availability_cached(ctx, source_ref, &namespace).await?;
    if let Some((reason, message)) = replication_repository_hold(
        availability,
        (
            crate::consts::WAITING_FOR_REPOSITORY_REASON,
            "source repository is not Ready; deferring replication",
        ),
        source_ref,
        &namespace,
    ) {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Reconciling,
            reason,
            &message,
            None,
        )
        .await?;
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    drive_schedule(
        ctx, repl, &api, &job_api, &namespace, &name, &repo, observed,
    )
    .await
}

/// **Pure.** Whether `phase` is the `Suspended` stamp. Exhaustive so a new
/// phase variant must decide whether it, too, can be left stale by a resume.
fn phase_is_suspended(phase: Option<&RepositoryReplicationPhase>) -> bool {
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

/// #689: on a resumed (non-suspended) replication, replace the stale
/// `phase: Suspended` the suspended arm left behind — nothing else rewrites it
/// before the next run ENDS, so the CR and the console kept saying
/// "Suspended". See [`resumed_phase`]. The rewrite is a compare-and-swap on
/// the stored phase (PR #706 review) — see
/// [`crate::replication_run::heal_stale_suspended_phase`].
async fn heal_resumed_phase(
    api: &Api<RepositoryReplication>,
    repl: &RepositoryReplication,
    name: &str,
    has_active_job: bool,
) -> Result<()> {
    let phase = repl.status.as_ref().and_then(|s| s.phase.as_ref());
    if let Some(fix) = resumed_phase(repl.spec.suspend, phase_is_suspended(phase), has_active_job) {
        crate::replication_run::heal_stale_suspended_phase(api, name, fix).await?;
    }
    Ok(())
}

/// The held paths (the CR's own `spec.suspend`, a held repository) return
/// before [`handle_manual_run`]; record a manual Job that settled meanwhile so
/// a long hold never reads as `ManualRunOutcomeLost` (PR #706 review). See
/// [`crate::replication_run::observe_settled_manual_run`].
async fn observe_held_manual_run(
    api: &Api<RepositoryReplication>,
    job_api: &Api<Job>,
    repl: &RepositoryReplication,
    namespace: &str,
    name: &str,
) -> Result<()> {
    let current = repl
        .status
        .as_ref()
        .and_then(|s| serde_json::to_value(s).ok());
    crate::replication_run::observe_settled_manual_run(
        api,
        job_api,
        KIND,
        namespace,
        name,
        repl.metadata.annotations.as_ref(),
        repl.status.as_ref().and_then(|s| s.manual_run.as_ref()),
        current.as_ref(),
    )
    .await
}

/// Resolve the replication's source repository for this run: the controller-side
/// tenancy gate ([`io::ensure_consumer_tenancy`], #677) and then the store-backed
/// point read. On a missing or refused source, surface it on `Ready` before
/// returning the error (see the call site).
async fn resolve_source(
    ctx: &Context,
    repl: &RepositoryReplication,
    api: &Api<RepositoryReplication>,
    name: &str,
    namespace: &str,
) -> Result<ResolvedRepository> {
    let source_ref = &repl.spec.source_ref;
    let resolved = match io::ensure_consumer_tenancy(ctx, source_ref, namespace).await {
        Ok(()) => io::resolve_repository_ref_cached(ctx, source_ref, namespace).await,
        Err(e) => Err(e),
    };
    let err = match resolved {
        Ok(repo) => return Ok(repo),
        Err(e) => e,
    };
    if let Some((reason, message)) = io::unresolved_repository_report(&err, "source repository") {
        patch_ready_if_changed(
            api,
            name,
            repl,
            io::ReadyOutcome::Reconciling,
            reason,
            &message,
            None,
        )
        .await?;
    }
    Err(err)
}

/// The `spec.suspend` arm: record any pending run request (so it is VISIBLE
/// rather than silently queued) and surface the suspension.
///
/// A request that lands while suspended is NOT dropped — `Pending` does not
/// answer it, so the run fires on the first reconcile after the unsuspend. The
/// `Ready` reason differs from the plain suspended one precisely so the
/// transition guard fires and the message reaches `kubectl describe`.
async fn suspended(
    api: &Api<RepositoryReplication>,
    repl: &RepositoryReplication,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    let manual = repl.status.as_ref().and_then(|s| s.manual_run.as_ref());
    // A malformed annotation must not change the suspended report: it is
    // surfaced by the reconcile path that can act on it, once unsuspended.
    let pending = manual_run_request(
        KIND,
        repl.metadata.annotations.as_ref(),
        manual,
        namespace,
        name,
    )
    .ok()
    .flatten();
    let (reason, message) = suspended_report(pending.is_some());
    // Record the waiting request — but NEVER over an in-flight one. A suspend
    // that lands mid-run must leave `Running` standing, or the lost-outcome
    // guard goes blind and a TTL-reaped Job silently re-runs after the resume.
    if let Some(status) = pending
        .as_ref()
        .and_then(|request| suspended_manual_run(request, manual, Utc::now()))
    {
        patch_manual_run(api, repl, name, status).await?;
    }
    patch_ready_if_changed(
        api,
        name,
        repl,
        io::ReadyOutcome::Reconciling,
        reason,
        message,
        Some(RepositoryReplicationPhase::Suspended),
    )
    .await?;
    Ok(Action::requeue(REQUEUE_CAP))
}

/// The scheduling half of the reconcile: drive an out-of-band run request if
/// there is one, else the due cron slot. Split from [`reconcile_inner`] so
/// neither half trips the cognitive-complexity ratchet.
#[allow(clippy::too_many_arguments)]
async fn drive_schedule(
    ctx: &Context,
    repl: &RepositoryReplication,
    api: &Api<RepositoryReplication>,
    job_api: &Api<Job>,
    namespace: &str,
    name: &str,
    repo: &ResolvedRepository,
    observed: RunObservation,
) -> Result<Action> {
    let now = Utc::now();
    // GitHub #174 item 3, both scheduling inputs: `spec.schedule.timezone` wins,
    // else the source repository's `scheduleDefaults.timezone`, else UTC; and
    // `spec.schedule.jitter` wins, else `scheduleDefaults.jitter`, else no jitter.
    let repo_defaults = repo.schedule_defaults.as_ref();

    // An annotation-requested run takes precedence over waiting for the next
    // cron slot — but flows through the SAME spawn path (mover, gates,
    // single-flight), so it cannot bypass any guarantee the cron path has.
    // A MALFORMED annotation must not suspend the schedule: surface it as a
    // condition and fall through to the cron flow (degrade-not-crash).
    let stall = match manual_run_request(
        KIND,
        repl.metadata.annotations.as_ref(),
        repl.status.as_ref().and_then(|s| s.manual_run.as_ref()),
        namespace,
        name,
    ) {
        Ok(Some(request)) => {
            match handle_manual_run(
                ctx, repl, api, job_api, namespace, name, repo, &request, observed,
            )
            .await?
            {
                ManualRunVerdict::InFlight(action) => return Ok(action),
                ManualRunVerdict::Continue(stall) => stall,
            }
        }
        Ok(None) => None,
        // Degrade, don't crash: a typo'd annotation must not stop the
        // schedule. It rides out on the idle arm's single `Ready` write below
        // rather than a second one that would flap against it.
        Err(Error::Validation(msg)) => Some(RunStall::new("InvalidRunRequest", msg)),
        Err(e) => return Err(e),
    };

    let Some(slot) = due_slot(repl, now, repo_defaults) else {
        // Nothing due: report Ready/Idle — or, if a requested run left a stall,
        // report THAT instead. One `Ready` writer per reconcile.
        let (ready, reason, message) = idle_report(stall.as_ref());
        patch_ready_if_changed(
            api,
            name,
            repl,
            if ready {
                io::ReadyOutcome::Ready
            } else {
                io::ReadyOutcome::Stalled
            },
            reason,
            message,
            (!ready).then_some(RepositoryReplicationPhase::Failed),
        )
        .await?;
        return Ok(Action::requeue(cap(next_wakeup(
            repl,
            now,
            None,
            repo_defaults,
        ))));
    };

    let job_name = replication_job_name(name, slot);
    match job_api.get_opt(&job_name).await? {
        Some(job) => match job_terminal_state(&job) {
            // Success: the mover stamped status; sleep until the next slot. The
            // terminal Job (its env carries the whole run spec) self-reaps via
            // its TTL — nothing else to clean up.
            Some(true) => Ok(Action::requeue(cap(next_wakeup(
                repl,
                now,
                Some(slot),
                repo_defaults,
            )))),
            // Failure: the failed Job lingers to its TTL as the bounded-retry
            // backoff (and keeps the pod logs).
            Some(false) => {
                patch_ready_if_changed(
                    api,
                    name,
                    repl,
                    io::ReadyOutcome::Stalled,
                    "ReplicationFailed",
                    "replication Job failed; see the Job/pod logs",
                    Some(RepositoryReplicationPhase::Failed),
                )
                .await?;
                nudge_repository_reverify(ctx, repl, name, namespace).await;
                Ok(Action::requeue(REQUEUE_FAILED))
            }
            // In flight. Re-attempt the admission heal here: once the Job
            // exists this reconcile returns at THIS branch and never reaches
            // the gate again, so a heal that failed at spawn time would leave
            // the CR advertising `False` for a whole schedule interval. Free
            // when there is nothing to heal.
            None => {
                heal_replication_slot_condition(
                    api,
                    repl,
                    name,
                    repo,
                    conditions_of,
                    slot_gate_is_false(&conditions_of(repl)),
                )
                .await;
                Ok(Action::requeue(REQUEUE_RUNNING))
            }
        },
        None => {
            if observed.has_active {
                return Ok(Action::requeue(REQUEUE_RUNNING));
            }
            // The SOURCE repository's mover-Job pool, consulted BEFORE the spawn
            // path takes any side effect (credential projection, destination
            // Secret checks) that a queued run would hold for an unbounded time.
            // `_slot` holds this run's pool reservation until the Job exists —
            // see `crate::pool::AdmissionLedger`. Bound with a name so it lives
            // past the spawn rather than dropping at the end of the `match`.
            let (heal, _slot) = match replication_pool_gate(
                ctx,
                api,
                repl,
                KIND_STR,
                name,
                namespace,
                &job_name,
                repo,
                &conditions_of(repl),
            )
            .await?
            {
                ReplicationPoolGate::Parked(action) => return Ok(action),
                ReplicationPoolGate::Admit { heal, reservation } => (heal, reservation),
            };
            spawn_replication_job(
                ctx,
                namespace,
                name,
                &job_name,
                repl,
                repo,
                slot,
                ReplicationRunTrigger::Cron,
            )
            .await?;
            heal_replication_slot_condition(api, repl, name, repo, conditions_of, heal).await;
            tracing::info!(replication = %name, slot = %slot.to_rfc3339(), "spawned replication Job");
            Ok(Action::requeue(REQUEUE_RUNNING))
        }
    }
}

/// What the requested-run pass decided for the rest of this reconcile.
enum ManualRunVerdict {
    /// A requested Job is in flight — stop here with this action.
    InFlight(Action),
    /// Nothing further to drive for the request; continue with the cron flow,
    /// carrying any stall into its single `Ready` write.
    Continue(Option<RunStall>),
}

/// Drive an unhandled run request: observe or spawn its Job and book-keep
/// `status.manualRun`.
///
/// Deliberately writes only `status.manualRun`, never the `Ready` condition:
/// the caller owns the one `Ready` write per reconcile (see [`RunStall`]).
///
/// The run rides the ORDINARY per-slot spawn path with the request instant as
/// its slot, so the mover is untouched — which also means a successful manual
/// run stamps `status.lastReplicated` and therefore RE-ANCHORS the next cron
/// slot, exactly as a scheduled run would. That is intended: the schedule means
/// "this often", not "at these wall-clock instants".
#[allow(clippy::too_many_arguments)]
async fn handle_manual_run(
    ctx: &Context,
    repl: &RepositoryReplication,
    api: &Api<RepositoryReplication>,
    job_api: &Api<Job>,
    namespace: &str,
    name: &str,
    repo: &ResolvedRepository,
    request: &RunRequest,
    observed: RunObservation,
) -> Result<ManualRunVerdict> {
    use kopiur_api::common::ReplicationManualRunPhase as P;
    let job_name = manual_replication_job_name(KIND, name, request.at);
    let manual = repl.status.as_ref().and_then(|s| s.manual_run.as_ref());
    match job_api.get_opt(&job_name).await? {
        Some(job) => match job_terminal_state(&job) {
            Some(true) => {
                patch_manual_run(
                    api,
                    repl,
                    name,
                    manual_run_status(request, P::Succeeded, Utc::now()),
                )
                .await?;
                Ok(ManualRunVerdict::Continue(None))
            }
            Some(false) => {
                patch_manual_run(
                    api,
                    repl,
                    name,
                    manual_run_status(request, P::Failed, Utc::now()),
                )
                .await?;
                nudge_repository_reverify(ctx, repl, name, namespace).await;
                Ok(ManualRunVerdict::Continue(Some(RunStall::new(
                    "ReplicationFailed",
                    "requested replication Job failed; see the Job/pod logs",
                ))))
            }
            // In flight — same reasoning as the cron arm: this is the last
            // branch a reconcile takes while the Job lives, so the heal has to
            // be retried here or not at all.
            None => {
                heal_replication_slot_condition(
                    api,
                    repl,
                    name,
                    repo,
                    conditions_of,
                    slot_gate_is_false(&conditions_of(repl)),
                )
                .await;
                Ok(ManualRunVerdict::InFlight(Action::requeue(REQUEUE_RUNNING)))
            }
        },
        None if recorded_running(manual, request) => {
            // The Job was TTL-reaped before its terminal state was observed:
            // be honest rather than silently re-running side-effectful work.
            patch_manual_run(
                api,
                repl,
                name,
                manual_run_status(request, P::Failed, Utc::now()),
            )
            .await?;
            Ok(ManualRunVerdict::Continue(Some(RunStall::new(
                "ManualRunOutcomeLost",
                "the requested replication Job was gone before its result was read. Fix: \
                 re-annotate to run it again",
            ))))
        }
        None => {
            // Single-flight: never two replication Jobs for one CR. The request is
            // not dropped — it is RECORDED as `Pending` so it is visible while
            // it waits behind the in-flight run, instead of looking like
            // nothing happened until that run finishes.
            if observed.has_active {
                patch_manual_run(
                    api,
                    repl,
                    name,
                    manual_run_status(request, P::Pending, Utc::now()),
                )
                .await?;
                return Ok(ManualRunVerdict::InFlight(Action::requeue(REQUEUE_RUNNING)));
            }
            // Same pool gate as the cron path: a REQUESTED run is a cron run
            // with a different Job name, and must not bypass any guarantee the
            // cron path has — least of all the one that bounds backend load.
            let (heal, _slot) = match replication_pool_gate(
                ctx,
                api,
                repl,
                KIND_STR,
                name,
                namespace,
                &job_name,
                repo,
                &conditions_of(repl),
            )
            .await?
            {
                ReplicationPoolGate::Parked(action) => {
                    // Record the request as `Pending` for the same reason the
                    // single-flight arm above does: a queued request must be
                    // VISIBLE in status, not look like nothing happened.
                    patch_manual_run(
                        api,
                        repl,
                        name,
                        manual_run_status(request, P::Pending, Utc::now()),
                    )
                    .await?;
                    return Ok(ManualRunVerdict::InFlight(action));
                }
                ReplicationPoolGate::Admit { heal, reservation } => (heal, reservation),
            };
            spawn_replication_job(
                ctx,
                namespace,
                name,
                &job_name,
                repl,
                repo,
                request.at,
                ReplicationRunTrigger::Manual,
            )
            .await?;
            heal_replication_slot_condition(api, repl, name, repo, conditions_of, heal).await;
            patch_manual_run(
                api,
                repl,
                name,
                manual_run_status(request, P::Running, Utc::now()),
            )
            .await?;
            tracing::info!(
                replication = %name,
                requested = %request.raw,
                "spawned requested replication Job"
            );
            Ok(ManualRunVerdict::InFlight(Action::requeue(REQUEUE_RUNNING)))
        }
    }
}

/// Patch `status.manualRun` from the TYPED struct (never hand-written field
/// names — the structural schema silently prunes typos), and only when it
/// actually changes, so a terminal manual run does not hot-loop on its own
/// status write.
async fn patch_manual_run(
    api: &Api<RepositoryReplication>,
    repl: &RepositoryReplication,
    name: &str,
    manual: kopiur_api::common::ReplicationManualRunStatus,
) -> Result<()> {
    let current = repl
        .status
        .as_ref()
        .and_then(|s| serde_json::to_value(s).ok());
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "manualRun": manual }),
    )
    .await?;
    Ok(())
}

/// This CR's Kubernetes `kind`, as the seed component for the pool-wait requeue
/// jitter — so a `RepositoryReplication` and a `Snapshot` of the same name in
/// one namespace do not share a wake-up slot.
const KIND_STR: &str = "RepositoryReplication";

/// This CR's status conditions, or an empty array when it has no status yet.
/// A plain `fn` (not a closure) so it can be handed to the shared
/// `heal_replication_slot_condition`, which needs to re-extract them from a
/// LIVE re-read rather than from the reconcile's stale copy.
fn conditions_of(repl: &RepositoryReplication) -> Vec<Condition> {
    repl.status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default()
}

/// The stored `status.phase` label when it is one this build cannot read.
///
/// The pure seam behind the entry-time version-skew warning: `Some(label)`
/// exactly when a phase is recorded AND it decoded to
/// [`RepositoryReplicationPhase::Unknown`] (a newer operator's value, or legacy
/// stored data), `None` otherwise — including the no-status-yet case, which is
/// ordinary first-reconcile state and not skew.
///
/// The decision is delegated to
/// [`RepositoryReplicationPhase::is_unknown`], whose exhaustive `match` lives in
/// `kopiur_api`, so a phase variant added later cannot silently be treated as
/// unreadable here (and so this reads as a named predicate rather than an
/// `if let … Unknown(_)` probe the phase ratchet is blind to).
fn unreadable_phase(repl: &RepositoryReplication) -> Option<&str> {
    use kopiur_api::common::PhaseLabel;
    let phase = repl.status.as_ref()?.phase.as_ref()?;
    phase.is_unknown().then(|| phase.label())
}

/// Best-effort nudge asking this replication's SOURCE repository to re-verify
/// its backend now (rather than on the next catalog refresh). Called from the
/// Job-failed arm unconditionally: the replication mover writes no
/// `status.failure` block (condition-message-only), so there is no op/class to
/// gate on — and the nudge is cheap, rate-limited (60s per repo), and
/// Ready-gated inside `request_repository_reverify` (#345). Best-effort by
/// contract: an error here is logged and swallowed — a nudge failure must
/// never mask the replication failure that triggered it.
async fn nudge_repository_reverify(
    ctx: &Context,
    repl: &RepositoryReplication,
    name: &str,
    namespace: &str,
) {
    if let Err(e) =
        io::request_repository_reverify(&ctx.client, &repl.spec.source_ref, namespace, Utc::now())
            .await
    {
        tracing::debug!(
            replication = %name,
            error = %e,
            "repository reverify nudge failed (ignored)"
        );
    }
}

/// Build + apply the per-slot replication mover Job.
#[allow(clippy::too_many_arguments)]
async fn spawn_replication_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> Result<()> {
    // The DESTINATION is an inline `Backend` on this CR (no Repository object
    // behind it), so its `tls.caBundleRef` resolves relative to the
    // RepositoryReplication's own namespace — the source's bundle was already
    // resolved by `resolve_repository_ref` and rides `repo.ca_bundle_pem`.
    let dest_ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        &repl.spec.destination,
        Some(namespace),
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    let work_spec =
        build_replication_work_spec(repl, repo, namespace, cr_name, dest_ca_bundle_pem)?;

    let mut labels = BTreeMap::new();
    labels.insert(
        COMPONENT_LABEL.to_string(),
        REPLICATION_COMPONENT.to_string(),
    );
    labels.insert(REPLICATION_INSTANCE_LABEL.to_string(), cr_name.to_string());
    // Pool membership, on the SOURCE repository: a `sync-to` mirror reads the
    // source repository, so it counts toward the SOURCE's
    // `spec.concurrency.maxConcurrentJobs`. (The destination is an inline
    // `Backend` on this CR — there is no repository object to have a pool.)
    // Keyed off the RESOLVED source identity, so a `sourceRef` written without
    // a namespace lands in the same pool as every other run against it.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::RepositoryReplication,
        &repo.repository_ref(),
    ));
    // The slot the run covers, plus WHAT asked for it — the Job outlives the
    // reconcile that made it, and the trigger has to survive with it for the
    // outcome metric to attribute cron vs manual.
    let annotations = run_job_annotations(REPLICATION_SLOT_ANNOTATION, slot, trigger);

    // Source filesystem repos need the repo volume mounted; object stores reach the
    // backend over the network.
    let repo_volume =
        io::filesystem_repo_mount_source(&repo.backend).map(|source| VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(&repo.backend).unwrap_or_default(),
            read_only: false,
        });
    // A filesystem DESTINATION needs its volume mounted too — `kopia repository
    // sync-to` writes the mirror into it. Carried in the `source_volume` slot (the Job
    // builder just turns it into a pod volume/mount at the destination's path, which
    // the webhook guarantees differs from the source repo's path, so the two mounts
    // never collide). Object-store destinations reach the backend over the network.
    let dest_volume =
        io::filesystem_repo_mount_source(&repl.spec.destination).map(|source| VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(&repl.spec.destination).unwrap_or_default(),
            read_only: false,
        });
    let owner = io::owner_ref_for(repl, "RepositoryReplication")?;

    // Defensive re-checks of the admission rules (one validator, two callers):
    // (a) a same-kind static/workload-identity auth mix would leak the static side's
    // env into the workload-identity side's ambient credential chain; (b) the
    // destination's static credential Secret must co-reside with the Job (envFrom is
    // namespace-local and replication does not project credentials).
    // (c) no self-mirror: admission skips this when the source did not exist yet
    // at apply time (#677), so it is re-checked here against the live source.
    if !kopiur_api::validate::replication_destination_differs(&repo.backend, &repl.spec.destination)
    {
        return Err(Error::Validation(
            kopiur_api::ValidationError::ReplicationDestinationSameAsSource {
                backend: repl.spec.destination.kind_str().to_string(),
            }
            .to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_auth(
        &repo.backend,
        &repl.spec.destination,
        kopiur_api::validate::AuthPairKind::Replication,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    if let Some(path) = kopiur_api::validate::replication_filesystem_mount_collision(
        &repo.backend,
        &repl.spec.destination,
    ) {
        return Err(Error::Validation(
            kopiur_api::ValidationError::ReplicationMountPathCollision { path }.to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_destination_secret_namespace(
        &repl.spec.destination,
        namespace,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    // One replicate pod touches BOTH backends: a workload identity on either
    // names the SA the pod runs as (admission guarantees a both-WI pair agrees),
    // and an Azure-WI on either side requires the pod label.
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        namespace,
        &[&repo.backend, &repl.spec.destination],
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);

    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::replication(cr_name),
        &owner,
        repo,
        // RepositoryReplication has no credentialProjection of its own; the source
        // repo's Secret must co-reside (the CR lives in the source's namespace).
        false,
        io::repo_kind_str(repl.spec.source_ref.kind),
        &repl.spec.source_ref.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(namespace, creds.projected);
    }
    // The DESTINATION backend's own credentials (issue #200): one replicate pod
    // touches TWO backends. Verify the destination Secret is present before launching
    // a Job that would otherwise hang on a missing-Secret `envFrom` (a workload-
    // identity or filesystem destination carries no such Secret and is skipped).
    let dest_secret = io::backend_auth_secret_ref(&repl.spec.destination);
    if let Some(secret) = dest_secret {
        let dest_names = [secret.name.clone()];
        let creds_ctx = io::CredsContext {
            secret_names: &dest_names,
            repo_kind: "RepositoryReplication destination",
            repo_name: cr_name,
            repo_secret_namespace: secret.namespace.as_deref(),
        };
        io::ensure_creds_present(&ctx.client, namespace, &creds_ctx).await?;
    }
    // Source Secrets load verbatim (kopia reads the plain names at connect and
    // persists them); the destination Secret rides under `KOPIUR_DEST_`.
    let creds_secrets = replication_creds_env_from(creds.names, &repo.encryption, dest_secret);

    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.mover_defaults.as_ref(),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.security_context.as_ref()),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.pod_security_context.as_ref()),
        repl.spec.mover.as_ref().and_then(|m| m.resources.as_ref()),
        repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.ttl_seconds_after_finished),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(REPLICATION_JOB_TTL_SECS)),
        ..JobLimits::default()
    };

    let inputs = MoverJobInputs {
        name: job_name,
        namespace,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits,
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: dest_volume,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations,
        // #707 review: the resolved per-run cache volume (see `replication_cache`).
        cache_volume: crate::cache::replication_cache(
            resolved_mover.cache.as_ref(),
            std::num::NonZeroU32::MIN,
        )?
        .0,
        scratch_volume: None,
        readiness_exec: None,
    };
    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

/// Build the replication mover work spec. Pure (no IO) so the source→destination
/// mapping is unit-testable: connect to the source repository, sync-to the
/// destination backend.
pub fn build_replication_work_spec(
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    namespace: &str,
    cr_name: &str,
    dest_ca_bundle_pem: Option<String>,
) -> Result<MoverWorkSpec> {
    let sync = repl.spec.sync.unwrap_or_default();
    // #707 review: honor `mover.cache` (over the source repository's
    // `moverDefaults.cache`). One kopia cache: the source is connected, the
    // destination is written through its blob storage by `sync-to`.
    let (_, cache) = crate::cache::replication_cache(
        crate::cache::effective_cache(
            repo,
            repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        )
        .as_ref(),
        std::num::NonZeroU32::MIN,
    )?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::Replicate(ReplicateOp {
            destination: backend_to_repository_connect(&repl.spec.destination, dest_ca_bundle_pem),
            // Additive sync by default (never prune the destination automatically).
            delete_extra: sync.delete_extra,
            parallel: sync.parallel,
            must_exist: sync.must_exist,
            times: sync.times,
            update: sync.update,
            max_download_speed_bytes_per_second: sync.max_download_speed_bytes_per_second,
            max_upload_speed_bytes_per_second: sync.max_upload_speed_bytes_per_second,
        }),
        // Replication does not snapshot; a stable sentinel identity (like maintenance).
        identity: ResolvedIdentity {
            username: "kopiur-replication".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(&repo.backend, repo.ca_bundle_pem.clone()),
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "RepositoryReplication".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}

/// The replication slot due now (cron + jitter strictly after the last run), or
/// `None` if not yet due. Pure given the CR, `now`, and the source repository's
/// `scheduleDefaults` (`repo_defaults`, GitHub #174 item 3 — timezone and jitter).
pub fn due_slot(
    repl: &RepositoryReplication,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Option<DateTime<Utc>> {
    let after = last_run_at(repl).unwrap_or_else(|| now - chrono::Duration::days(365));
    match slot_for(repl, after, repo_defaults) {
        Ok(slot) if now >= slot => Some(slot),
        _ => None,
    }
}

/// Assemble the replication mover's `envFrom` credential set (issue #200): the
/// SOURCE repository's Secrets verbatim, plus the DESTINATION backend's Secret under
/// the [`DEST_ENV_PREFIX`](kopiur_api::creds::DEST_ENV_PREFIX) so its keys can't
/// collide with the source's identically named ones (the mover remaps them for the
/// `sync-to` subprocess only). The destination is appended WITHOUT deduping against
/// the source: a Secret referenced by both sides is loaded twice — once plain for the
/// source, once prefixed for the destination — because kopia reads the two copies
/// under different env-var names. A workload-identity or filesystem destination has
/// no auth Secret (`None`) and contributes nothing.
fn replication_creds_env_from(
    source_names: Vec<String>,
    source_encryption: &kopiur_api::common::Encryption,
    dest_secret: Option<&kopiur_api::common::SecretRef>,
) -> Vec<jobs::CredsEnvFrom> {
    let mut creds = io::repo_creds(source_names, source_encryption);
    if let Some(secret) = dest_secret {
        creds.push(jobs::CredsEnvFrom::prefixed(
            secret.name.clone(),
            kopiur_api::creds::DEST_ENV_PREFIX,
        ));
    }
    creds
}

/// The next cron slot for this replication strictly after `after` (croner + jitter,
/// seeded by the CR UID). `spec.schedule.timezone` wins; else the source
/// repository's `scheduleDefaults.timezone`; else UTC. Likewise
/// `spec.schedule.jitter` wins; else the source repository's
/// `scheduleDefaults.jitter`; else no jitter.
fn slot_for(
    repl: &RepositoryReplication,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    let seed = repl.uid().unwrap_or_else(|| repl.name_any());
    let jitter = kopiur_api::common::effective_jitter(
        repl.spec.schedule.jitter.as_deref(),
        repo_defaults.and_then(|d| d.jitter.as_deref()),
    )
    .as_deref()
    .and_then(parse_go_duration);
    let tz = kopiur_api::common::resolve_tz_with_default(
        repl.spec.schedule.timezone.as_deref(),
        repo_defaults.and_then(|d| d.timezone.as_deref()),
    );
    next_fire(&repl.spec.schedule.cron, jitter, &seed, after, tz)
}

/// Parse `status.lastReplicated` (RFC3339) into a `DateTime<Utc>`.
fn last_run_at(repl: &RepositoryReplication) -> Option<DateTime<Utc>> {
    repl.status
        .as_ref()
        .and_then(|s| s.last_replicated.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// How long until the next replication slot. When `handled` is set, that slot is the
/// search anchor (so a just-handled slot doesn't immediately re-fire). Floored at the
/// running cadence, capped by the caller.
fn next_wakeup(
    repl: &RepositoryReplication,
    now: DateTime<Utc>,
    handled: Option<DateTime<Utc>>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Duration {
    let after = handled.unwrap_or_else(|| last_run_at(repl).unwrap_or(now));
    match slot_for(repl, after, repo_defaults) {
        Ok(slot) if slot > now => (slot - now)
            .to_std()
            .unwrap_or(REQUEUE_CAP)
            .max(REQUEUE_RUNNING),
        _ => REQUEUE_RUNNING,
    }
}

/// Cap a requeue so the schedule/readiness is re-evaluated within the heartbeat.
fn cap(d: Duration) -> Duration {
    d.min(REQUEUE_CAP)
}

/// Deterministic, ≤52-char, DNS-1123-safe per-slot replication Job name:
/// `<cr>-repl-<unix_slot>` (truncate+hash long names, like maintenance).
fn replication_job_name(cr: &str, slot: DateTime<Utc>) -> String {
    const MAX: usize = 52;
    let suffix = format!("-repl-{}", slot.timestamp());
    let budget = MAX.saturating_sub(suffix.len());
    if cr.len() <= budget {
        format!("{cr}{suffix}")
    } else {
        let hash = short_hash(cr);
        let keep = budget.saturating_sub(hash.len() + 1);
        let trunc: String = cr.chars().take(keep).collect();
        format!("{trunc}-{hash}{suffix}")
    }
}

/// Patch the kstatus Ready conditions (+ optional phase + destinationBackend) only
/// when the `Ready` condition changes, so the reconcile does not hot-loop on its own
/// status writes (transition-guarded).
///
/// `phase` is TYPED, not a `&str`: the wire value comes from
/// [`PhaseLabel::label`], the same definition `RepositoryReplicationStatus`
/// decodes with, so a renamed variant is a compile error here instead of a
/// string that silently stops matching what anyone reads back.
async fn patch_ready_if_changed(
    api: &Api<RepositoryReplication>,
    name: &str,
    repl: &RepositoryReplication,
    outcome: io::ReadyOutcome,
    reason: &str,
    message: &str,
    phase: Option<RepositoryReplicationPhase>,
) -> Result<()> {
    use kopiur_api::common::PhaseLabel;
    let existing: Vec<_> = repl
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let current = existing
        .iter()
        .find(|c| c.type_ == "Ready")
        .map(|c| (c.status.clone(), c.reason.clone()));
    let target_status = match outcome {
        io::ReadyOutcome::Ready => "True",
        _ => "False",
    };
    if current.as_ref() == Some(&(target_status.to_string(), reason.to_string())) {
        return Ok(());
    }
    let observed_gen = repl.metadata.generation.unwrap_or(0);
    let conditions = io::set_ready(&existing, Some(observed_gen), outcome, reason, message);
    let mut status = serde_json::json!({
        "observedGeneration": observed_gen,
        "conditions": conditions,
        // Mirror the destination backend kind for the print column (deterministic).
        "destinationBackend": repl.spec.destination.kind_str(),
    });
    if let Some(p) = phase {
        status["phase"] = serde_json::json!(p.label());
    }
    io::patch_status(api, name, status).await?;
    Ok(())
}

/// `error_policy` for the `RepositoryReplication` controller.
pub fn error_policy(
    obj: std::sync::Arc<RepositoryReplication>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("RepositoryReplication", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
