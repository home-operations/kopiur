//! The scheduling half of a replication reconcile — the `spec.suspend` arm, the
//! requested-run ("run it now") driver and the per-slot cron driver — written
//! once over a [`ReplicationDriver`], so `RepositoryReplication` and
//! `SnapshotReplication` cannot drift. The per-kind differences are the hooks:
//! what a run spawns, what a failed Job cleans up and nudges, what the idle arm
//! heals, and the extra condition (`IdentityOverlap`) riding the `Ready` write.

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::Resource;
use kube::runtime::controller::Action;

use kopiur_api::common::ReplicationManualRunPhase as P;

use super::cr::{
    ExtraCondition, REQUEUE_FAILED, ReplicationCr, cap, due_slot, next_wakeup, patch_manual_run,
    patch_ready_if_changed,
};
use super::{
    REPLICATION_FAILED_REASON, ReplicationPoolGate, RunObservation, RunRequest, RunStall,
    failed_manual_run_message, heal_replication_slot_condition, idle_report,
    lost_outcome_manual_run, manual_replication_job_name, manual_run_request, manual_run_status,
    recorded_running, replication_pool_gate, suspended_manual_run, suspended_report,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::metrics::ReplicationRunTrigger;
use crate::pool::slot_gate_is_false;
use crate::snapshot::job_terminal_state;
use crate::snapshot_schedule::{SLOT_REQUEUE_CAP, SLOT_REQUEUE_RUNNING};

/// The per-kind hooks of the shared scheduling pass.
pub(crate) trait ReplicationDriver: Sync + Sized {
    /// The replication CR this driver schedules.
    type Cr: ReplicationCr;
    /// What the run is called in `Ready` messages and logs (`"replication"`,
    /// `"snapshot-replication"`).
    const NOUN: &'static str;

    /// The SOURCE repository: its `scheduleDefaults` anchor the schedule and its
    /// mover-Job pool admits the run (both kinds READ the source).
    fn source(&self) -> &ResolvedRepository;
    /// The deterministic per-slot cron Job name.
    fn cron_job_name(name: &str, slot: DateTime<Utc>) -> String;
    /// The extra condition the idle and failed arms' `Ready` write carries.
    fn extra_condition(&self) -> Option<ExtraCondition>;
    /// Build + apply the mover Job for one run.
    async fn spawn(
        &self,
        pass: &Pass<'_, Self>,
        job_name: &str,
        slot: DateTime<Utc>,
        trigger: ReplicationRunTrigger,
    ) -> Result<()>;
    /// Best-effort cleanup + repository reverify nudge after a run Job failed.
    async fn after_job_failed(&self, pass: &Pass<'_, Self>);
    /// The not-due heal pass, before the idle `Ready` write.
    async fn on_idle(&self, pass: &Pass<'_, Self>) -> Result<()>;
}

/// One reconcile's scheduling inputs, shared by every arm.
pub(crate) struct Pass<'a, D: ReplicationDriver> {
    pub ctx: &'a Context,
    pub repl: &'a D::Cr,
    pub api: &'a Api<D::Cr>,
    pub job_api: &'a Api<Job>,
    pub namespace: &'a str,
    pub name: &'a str,
    pub driver: &'a D,
    pub observed: RunObservation,
}

impl<D: ReplicationDriver> Pass<'_, D> {
    /// The transition-guarded `Ready` write for this pass.
    async fn ready(
        &self,
        outcome: io::ReadyOutcome,
        reason: &str,
        message: &str,
        phase: Option<<D::Cr as ReplicationCr>::Phase>,
    ) -> Result<()> {
        let extra = self.driver.extra_condition();
        let (api, name, repl) = (self.api, self.name, self.repl);
        patch_ready_if_changed(
            api,
            name,
            repl,
            outcome,
            reason,
            message,
            phase,
            extra.as_ref(),
        )
        .await
    }

    /// `status.manualRun` for `request` in `phase`.
    async fn manual(&self, request: &RunRequest, phase: P) -> Result<()> {
        let status = manual_run_status(request, phase, Utc::now());
        patch_manual_run(self.api, self.repl, self.name, status).await
    }

    /// Re-attempt the admission heal from the in-flight arm: once the Job exists
    /// the reconcile returns there and never reaches the gate again, so a heal
    /// that failed at spawn time would leave the CR advertising `False` for a
    /// whole schedule interval. Free when there is nothing to heal.
    async fn heal_in_flight(&self) {
        let heal = slot_gate_is_false(&self.repl.conditions());
        self.heal(heal).await;
    }

    async fn heal(&self, heal: bool) {
        let source = self.driver.source();
        let conditions_of = <D::Cr as ReplicationCr>::conditions;
        heal_replication_slot_condition(
            self.api,
            self.repl,
            self.name,
            source,
            conditions_of,
            heal,
        )
        .await;
    }

    /// The SOURCE repository's mover-Job pool, consulted BEFORE the spawn path
    /// takes any side effect (credential projection, destination Secret checks)
    /// that a queued run would hold for an unbounded time.
    async fn pool_gate(&self, job_name: &str) -> Result<ReplicationPoolGate> {
        let (ctx, api, repl, name) = (self.ctx, self.api, self.repl, self.name);
        let kind = <D::Cr as ReplicationCr>::KIND_STR;
        let source = self.driver.source();
        let conditions = repl.conditions();
        replication_pool_gate(
            ctx,
            api,
            repl,
            kind,
            name,
            self.namespace,
            job_name,
            source,
            &conditions,
        )
        .await
    }
}

/// The `spec.suspend` arm: record any pending run request (so it is VISIBLE
/// rather than silently queued) and surface the suspension.
///
/// A request that lands while suspended is NOT dropped — `Pending` does not
/// answer it, so the run fires on the first reconcile after the unsuspend. The
/// `Ready` reason differs from the plain suspended one precisely so the
/// transition guard fires and the message reaches `kubectl describe`.
pub async fn suspended<R: ReplicationCr>(
    api: &Api<R>,
    repl: &R,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    let manual = repl.manual_run();
    // A malformed annotation must not change the suspended report: it is
    // surfaced by the reconcile path that can act on it, once unsuspended.
    let annotations = repl.meta().annotations.as_ref();
    let pending = manual_run_request(R::KIND, annotations, manual, namespace, name)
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
    let outcome = io::ReadyOutcome::Reconciling;
    patch_ready_if_changed(
        api,
        name,
        repl,
        outcome,
        reason,
        message,
        Some(R::SUSPENDED),
        None,
    )
    .await?;
    Ok(Action::requeue(SLOT_REQUEUE_CAP))
}

/// The scheduling half of the reconcile: drive an out-of-band run request if
/// there is one, else the due cron slot.
pub(crate) async fn drive_schedule<D: ReplicationDriver>(pass: &Pass<'_, D>) -> Result<Action> {
    let now = Utc::now();
    // GitHub #174 item 3: `spec.schedule.{timezone,jitter}` wins; else the SOURCE
    // repository's `scheduleDefaults`; else UTC / no jitter.
    let repo_defaults = pass.driver.source().schedule_defaults.as_ref();
    let (repl, name) = (pass.repl, pass.name);

    // An annotation-requested run takes precedence over waiting for the next
    // cron slot — but flows through the SAME spawn path (mover, gates,
    // single-flight), so it cannot bypass any guarantee the cron path has.
    // A MALFORMED annotation must not suspend the schedule: surface it as a
    // condition and fall through to the cron flow (degrade-not-crash).
    let annotations = repl.meta().annotations.as_ref();
    let kind = <D::Cr as ReplicationCr>::KIND;
    let stall = match manual_run_request(kind, annotations, repl.manual_run(), pass.namespace, name)
    {
        Ok(Some(request)) => match handle_manual_run(pass, &request).await? {
            ManualRunVerdict::InFlight(action) => return Ok(action),
            ManualRunVerdict::Continue(stall) => stall,
        },
        Ok(None) => None,
        // Degrade, don't crash: a typo'd annotation must not stop the
        // schedule. It rides out on the idle arm's single `Ready` write below
        // rather than a second one that would flap against it.
        Err(Error::Validation(msg)) => Some(RunStall::new("InvalidRunRequest", msg)),
        Err(e) => return Err(e),
    };

    let Some(slot) = due_slot(repl, now, repo_defaults) else {
        // The kind's idle heal pass (this is also where the two-pass terminal
        // heal lands: the mover stamped phase/lastReplicated, and this arm heals
        // Ready + observedGeneration + the extra condition).
        pass.driver.on_idle(pass).await?;
        // Nothing due: report Ready/Idle — or, if a requested run left a stall,
        // report THAT instead. One `Ready` writer per reconcile.
        // A FAILED requested run that has already been answered stays Stalled
        // here until a later run succeeds (#871) — `idle_report` reads it off
        // `status.manualRun` vs `status.lastReplicated`.
        let report = idle_report(stall.as_ref(), repl.manual_run(), repl.last_replicated());
        let failed = match report.outcome {
            io::ReadyOutcome::Ready => None,
            io::ReadyOutcome::Reconciling | io::ReadyOutcome::Stalled => {
                Some(<D::Cr as ReplicationCr>::FAILED)
            }
        };
        let (outcome, reason) = (report.outcome, report.reason);
        pass.ready(outcome, reason, &report.message, failed).await?;
        return Ok(Action::requeue(cap(next_wakeup(
            repl,
            now,
            None,
            repo_defaults,
        ))));
    };

    let job_name = D::cron_job_name(name, slot);
    match pass.job_api.get_opt(&job_name).await? {
        Some(job) => match job_terminal_state(&job) {
            // Success: the mover stamped status; requeue to the next slot ONLY —
            // Ready/observedGeneration heal on the next pass's not-due "Idle" arm
            // (the two-pass contract: a patch here would race the mover's own
            // terminal write). The terminal Job self-reaps via its TTL.
            Some(true) => Ok(Action::requeue(cap(next_wakeup(
                repl,
                now,
                Some(slot),
                repo_defaults,
            )))),
            // Failure: the failed Job lingers to its TTL as the bounded-retry
            // backoff (and keeps the pod logs).
            Some(false) => {
                let message = format!("{} Job failed; see the Job/pod logs", D::NOUN);
                let failed = Some(<D::Cr as ReplicationCr>::FAILED);
                let outcome = io::ReadyOutcome::Stalled;
                pass.ready(outcome, REPLICATION_FAILED_REASON, &message, failed)
                    .await?;
                pass.driver.after_job_failed(pass).await;
                Ok(Action::requeue(REQUEUE_FAILED))
            }
            // In flight: retry the admission heal (see `heal_in_flight`).
            None => {
                pass.heal_in_flight().await;
                Ok(Action::requeue(SLOT_REQUEUE_RUNNING))
            }
        },
        None => {
            if pass.observed.has_active {
                return Ok(Action::requeue(SLOT_REQUEUE_RUNNING));
            }
            // `reservation` holds this run's pool slot across the spawn — see
            // `crate::pool::AdmissionLedger`. A failed spawn releases it by
            // dropping it; `job_created` keeps it for the Job that now exists.
            let (heal, reservation) = match pass.pool_gate(&job_name).await? {
                ReplicationPoolGate::Parked(action) => return Ok(action),
                ReplicationPoolGate::Admit { heal, reservation } => (heal, reservation),
            };
            let trigger = ReplicationRunTrigger::Cron;
            pass.driver.spawn(pass, &job_name, slot, trigger).await?;
            job_created(reservation.as_ref());
            pass.heal(heal).await;
            tracing::info!(replication = %name, slot = %slot.to_rfc3339(), "spawned {} Job", D::NOUN);
            Ok(Action::requeue(SLOT_REQUEUE_RUNNING))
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
async fn handle_manual_run<D: ReplicationDriver>(
    pass: &Pass<'_, D>,
    request: &RunRequest,
) -> Result<ManualRunVerdict> {
    let kind = <D::Cr as ReplicationCr>::KIND;
    let job_name = manual_replication_job_name(kind, pass.name, request.at);
    match pass.job_api.get_opt(&job_name).await? {
        Some(job) => match job_terminal_state(&job) {
            Some(true) => {
                pass.manual(request, P::Succeeded).await?;
                Ok(ManualRunVerdict::Continue(None))
            }
            Some(false) => {
                pass.manual(request, P::Failed).await?;
                pass.driver.after_job_failed(pass).await;
                // Fallback text only: the mover normally already wrote
                // Ready=False/ReplicationFailed with the real kopia error, and
                // the (status, reason)-guarded write keeps THAT message. This
                // lands when the mover could not write status (crash / OOM).
                // Same text as `idle_ready`, so the two never disagree.
                Ok(ManualRunVerdict::Continue(Some(RunStall::new(
                    REPLICATION_FAILED_REASON,
                    failed_manual_run_message(Some(&request.raw)),
                ))))
            }
            // In flight — same reasoning as the cron arm: this is the last
            // branch a reconcile takes while the Job lives, so the heal has to
            // be retried here or not at all.
            None => {
                pass.heal_in_flight().await;
                Ok(ManualRunVerdict::InFlight(Action::requeue(
                    SLOT_REQUEUE_RUNNING,
                )))
            }
        },
        None if recorded_running(pass.repl.manual_run(), request) => {
            // The Job was TTL-reaped before its terminal state was observed:
            // be honest rather than silently re-running side-effectful work.
            // No `completedAt`: the completion instant is unknown (see
            // `lost_outcome_manual_run`), so it cannot pose as a failure newer
            // than a success the reaped Job may itself have stamped.
            let lost = lost_outcome_manual_run(request);
            patch_manual_run(pass.api, pass.repl, pass.name, lost).await?;
            Ok(ManualRunVerdict::Continue(Some(RunStall::new(
                "ManualRunOutcomeLost",
                format!(
                    "the requested {} Job was gone before its result was read. Fix: \
                     re-annotate to run it again",
                    D::NOUN
                ),
            ))))
        }
        None => spawn_requested(pass, request, &job_name).await,
    }
}

/// The requested run has no Job yet: queue it behind single-flight / the pool
/// gate (recorded `Pending`, so it stays VISIBLE while it waits), or spawn it.
async fn spawn_requested<D: ReplicationDriver>(
    pass: &Pass<'_, D>,
    request: &RunRequest,
    job_name: &str,
) -> Result<ManualRunVerdict> {
    // Single-flight: never two replication Jobs for one CR.
    if pass.observed.has_active {
        pass.manual(request, P::Pending).await?;
        let action = Action::requeue(SLOT_REQUEUE_RUNNING);
        return Ok(ManualRunVerdict::InFlight(action));
    }
    // Same pool gate as the cron path: a REQUESTED run is a cron run with a
    // different Job name, and must not bypass any guarantee the cron path has —
    // least of all the one that bounds backend load.
    let (heal, reservation) = match pass.pool_gate(job_name).await? {
        ReplicationPoolGate::Parked(action) => {
            pass.manual(request, P::Pending).await?;
            return Ok(ManualRunVerdict::InFlight(action));
        }
        ReplicationPoolGate::Admit { heal, reservation } => (heal, reservation),
    };
    let trigger = ReplicationRunTrigger::Manual;
    pass.driver
        .spawn(pass, job_name, request.at, trigger)
        .await?;
    job_created(reservation.as_ref());
    pass.heal(heal).await;
    pass.manual(request, P::Running).await?;
    tracing::info!(
        replication = %pass.name,
        requested = %request.raw,
        "spawned requested {} Job",
        D::NOUN
    );
    Ok(ManualRunVerdict::InFlight(Action::requeue(
        SLOT_REQUEUE_RUNNING,
    )))
}

/// The run's Job was spawned: keep its pool slot reserved until a LIST shows
/// the Job ([`crate::pool::AdmissionGuard::created`]). `None` is the uncapped
/// repository, which holds no reservation.
fn job_created(reservation: Option<&crate::pool::AdmissionGuard>) {
    if let Some(reservation) = reservation {
        reservation.created();
    }
}
