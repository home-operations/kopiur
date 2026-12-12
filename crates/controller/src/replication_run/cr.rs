//! The two replication CRs (`RepositoryReplication`, `SnapshotReplication`)
//! behind one trait, so their slot math, phase heals, manual-run bookkeeping and
//! transition-guarded `Ready` writer exist once instead of as near-twins.
//!
//! Every per-kind decision that must stay exhaustive (which phase is the stale
//! `Suspended` stamp, which one is unreadable) stays in the per-kind impl, where
//! the `match` over that kind's phase enum lives.

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::{Api, ResourceExt};

use kopiur_api::common::{CronSpec, PhaseLabel, ReplicationManualRunStatus, ScheduleDefaults};

use crate::error::Result;
use crate::io;
use crate::metrics::ReplicationKind;
use crate::snapshot_schedule::{
    SLOT_REQUEUE_CAP, SLOT_REQUEUE_RUNNING, cron_spec_slot, sleep_until_slot,
};

/// Requeue while waiting for an endpoint repository to become Ready (or a gate
/// to clear).
pub(crate) const REQUEUE_NOT_READY: Duration = Duration::from_secs(60);
/// Requeue after a failed replication Job (re-check / bounded retry once
/// TTL-reaped).
pub(crate) const REQUEUE_FAILED: Duration = Duration::from_secs(300);

/// What the shared replication plumbing needs from one replication CR kind.
pub trait ReplicationCr:
    kube::Resource<DynamicType = ()>
    + Clone
    + serde::de::DeserializeOwned
    + serde::Serialize
    + std::fmt::Debug
    + Send
    + Sync
{
    /// This kind's `status.phase` enum.
    type Phase: PhaseLabel;
    /// The discriminant for the shared plumbing (Job labels, manual Job names,
    /// metric labels).
    const KIND: ReplicationKind;
    /// This CR's Kubernetes `kind` — the seed component for the pool-wait
    /// requeue jitter, so two differently-kinded CRs of one name never share a
    /// wake-up slot.
    const KIND_STR: &'static str;
    /// The phase the `spec.suspend` arm stamps.
    const SUSPENDED: Self::Phase;
    /// The phase a failed run (or a stalled idle pass) stamps.
    const FAILED: Self::Phase;

    /// `spec.schedule`.
    fn schedule(&self) -> &CronSpec;
    /// `spec.suspend`.
    fn spec_suspended(&self) -> bool;
    /// `status.phase`, when recorded.
    fn phase(&self) -> Option<&Self::Phase>;
    /// **Pure.** Whether `phase` is the `Suspended` stamp. Exhaustive per kind
    /// so a new phase variant must decide whether it, too, can be left stale by
    /// a resume.
    fn phase_is_suspended(phase: Option<&Self::Phase>) -> bool;
    /// The stored `status.phase` label when it is one this build cannot read
    /// (delegated to the phase enum's exhaustive `is_unknown`).
    fn unreadable_phase(&self) -> Option<&str>;
    /// `status.conditions`, or an empty array when there is no status yet. A
    /// plain associated `fn`, so it can be handed to
    /// [`super::heal_replication_slot_condition`] to re-extract the conditions
    /// from a LIVE re-read.
    fn conditions(&self) -> Vec<Condition>;
    /// `status.lastReplicated` (RFC3339), when recorded.
    fn last_replicated(&self) -> Option<&str>;
    /// `status.manualRun`, when recorded.
    fn manual_run(&self) -> Option<&ReplicationManualRunStatus>;
    /// `.status` as JSON (the "current" side of a no-op-suppressing patch).
    fn status_value(&self) -> Option<serde_json::Value>;
    /// Kind-specific fields every `Ready` write also mirrors (the
    /// `RepositoryReplication` destination-backend print column).
    fn extend_ready_status(&self, status: &mut serde_json::Value);
}

/// The replication slot due now (cron + jitter strictly after the last run), or
/// `None` if not yet due. Pure given the CR, `now`, and the SOURCE repository's
/// `scheduleDefaults` (`repo_defaults`, GitHub #174 item 3 — timezone and
/// jitter).
pub fn due_slot<R: ReplicationCr>(
    repl: &R,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Option<DateTime<Utc>> {
    let after = last_run_at(repl).unwrap_or_else(|| now - chrono::Duration::days(365));
    match slot_for(repl, after, repo_defaults) {
        Ok(slot) if now >= slot => Some(slot),
        _ => None,
    }
}

/// The next cron slot for this replication strictly after `after` (croner +
/// jitter, seeded by the CR UID). `spec.schedule.{timezone,jitter}` wins; else
/// the source repository's `scheduleDefaults`; else UTC / no jitter.
pub fn slot_for<R: ReplicationCr>(
    repl: &R,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    let seed = repl.uid().unwrap_or_else(|| repl.name_any());
    cron_spec_slot(&seed, repl.schedule(), None, after, repo_defaults)
}

/// Parse `status.lastReplicated` (RFC3339) into a `DateTime<Utc>`.
fn last_run_at<R: ReplicationCr>(repl: &R) -> Option<DateTime<Utc>> {
    repl.last_replicated()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// How long until the next replication slot. When `handled` is set, that slot
/// is the search anchor (so a just-handled slot doesn't immediately re-fire).
/// Floored at the running cadence, capped by the caller.
pub fn next_wakeup<R: ReplicationCr>(
    repl: &R,
    now: DateTime<Utc>,
    handled: Option<DateTime<Utc>>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Duration {
    let after = handled.unwrap_or_else(|| last_run_at(repl).unwrap_or(now));
    let slot = slot_for(repl, after, repo_defaults).ok();
    sleep_until_slot(slot, now, SLOT_REQUEUE_RUNNING, SLOT_REQUEUE_CAP)
}

/// Cap a requeue so the schedule/readiness is re-evaluated within the heartbeat.
pub fn cap(d: Duration) -> Duration {
    d.min(SLOT_REQUEUE_CAP)
}

/// #689: on a resumed (non-suspended) replication, replace the stale
/// `phase: Suspended` the suspended arm left behind — nothing else rewrites it
/// before the next run ENDS, so the CR and the console kept saying
/// "Suspended". See [`super::resumed_phase`]. The rewrite is a compare-and-swap
/// on the stored phase (PR #706 review) — see
/// [`super::heal_stale_suspended_phase`].
pub async fn heal_resumed_phase<R: ReplicationCr>(
    api: &Api<R>,
    repl: &R,
    name: &str,
    has_active_job: bool,
) -> Result<()> {
    let stale = R::phase_is_suspended(repl.phase());
    if let Some(fix) = super::resumed_phase(repl.spec_suspended(), stale, has_active_job) {
        super::heal_stale_suspended_phase(api, name, fix).await?;
    }
    Ok(())
}

/// The held paths (the CR's own `spec.suspend`, a held repository) return
/// before the manual-run driver; record a manual Job that settled meanwhile so
/// a long hold never reads as `ManualRunOutcomeLost` (PR #706 review). See
/// [`super::observe_settled_manual_run`].
pub async fn observe_held_manual_run<R: ReplicationCr>(
    api: &Api<R>,
    job_api: &Api<Job>,
    repl: &R,
    namespace: &str,
    name: &str,
) -> Result<()> {
    super::observe_settled_manual_run(
        api,
        job_api,
        R::KIND,
        namespace,
        name,
        repl.meta().annotations.as_ref(),
        repl.manual_run(),
        repl.status_value().as_ref(),
    )
    .await
}

/// Patch `status.manualRun` from the TYPED struct (never hand-written field
/// names — the structural schema silently prunes typos), and only when it
/// actually changes, so a terminal manual run does not hot-loop on its own
/// status write.
pub async fn patch_manual_run<R: ReplicationCr>(
    api: &Api<R>,
    repl: &R,
    name: &str,
    manual: ReplicationManualRunStatus,
) -> Result<()> {
    io::patch_status_if_changed(
        api,
        name,
        repl.status_value().as_ref(),
        serde_json::json!({ "manualRun": manual }),
    )
    .await?;
    Ok(())
}

/// An extra condition that rides the SAME status patch as `Ready` (the
/// `SnapshotReplication` `IdentityOverlap` condition): a second writer in one
/// reconcile would compute its array from the stale status snapshot and erase
/// the first write (the condition-writers-clobber hazard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraCondition {
    /// The condition `type`.
    pub type_: &'static str,
    /// `"True"` / `"False"`.
    pub status: &'static str,
    /// The condition `reason`.
    pub reason: &'static str,
    /// The condition `message`.
    pub message: String,
}

/// Patch the kstatus Ready conditions (+ optional phase, the kind's mirrored
/// fields, and an optional [`ExtraCondition`]) only when something it guards
/// changed — any of `Ready`/`Reconciling`/`Stalled` `(status, reason,
/// observedGeneration)` via [`io::ready_set_current`], or the extra condition's
/// status/reason/message — so the reconcile does not hot-loop on its own status
/// writes. When `Ready`'s `(status, reason)` already match, the stored `Ready`
/// message is preserved (the mover's kopia error on a failed run). `extra: None` leaves a stored extra condition
/// untouched (arms that run before it is computed).
///
/// `phase` is TYPED, not a `&str`: the wire value comes from
/// [`PhaseLabel::label`], the same definition the status decodes with, so a
/// renamed variant is a compile error instead of a string that silently stops
/// matching what anyone reads back.
#[allow(clippy::too_many_arguments)]
pub async fn patch_ready_if_changed<R: ReplicationCr>(
    api: &Api<R>,
    name: &str,
    repl: &R,
    outcome: io::ReadyOutcome,
    reason: &str,
    message: &str,
    phase: Option<R::Phase>,
    extra: Option<&ExtraCondition>,
) -> Result<()> {
    let existing = repl.conditions();
    let extra_unchanged = extra.is_none_or(|x| {
        existing
            .iter()
            .find(|c| c.type_ == x.type_)
            .is_some_and(|c| c.status == x.status && c.reason == x.reason && c.message == x.message)
    });
    let observed_gen = repl.meta().generation.unwrap_or(0);
    if extra_unchanged && io::ready_set_current(&existing, Some(observed_gen), outcome, reason) {
        return Ok(());
    }
    // `Ready` itself is unchanged and only its companions / generation drifted
    // (the mover replaced the array with `[Ready]`, or the spec moved on while
    // Stalled): restore them but KEEP the stored `Ready` message — on a failed
    // run it is the mover's kopia error, more useful than our fallback text.
    let message = match existing
        .iter()
        .find(|c| c.type_ == crate::consts::READY_CONDITION)
    {
        Some(c) if io::ready_unchanged(&existing, outcome, reason) => c.message.clone(),
        Some(_) | None => message.to_string(),
    };
    let mut conditions = io::set_ready(&existing, Some(observed_gen), outcome, reason, &message);
    if let Some(x) = extra {
        conditions = io::upsert_condition_status(
            &conditions,
            x.type_,
            x.status,
            x.reason,
            &x.message,
            Some(observed_gen),
        );
    }
    let mut status = serde_json::json!({
        "observedGeneration": observed_gen,
        "conditions": conditions,
    });
    repl.extend_ready_status(&mut status);
    if let Some(p) = phase {
        status["phase"] = serde_json::json!(p.label());
    }
    io::patch_status(api, name, status).await?;
    Ok(())
}
