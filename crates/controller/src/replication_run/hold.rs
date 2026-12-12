//! Suspension and the repository hold: the stall/idle/suspended reports and the
//! heal of a stale `Suspended` phase on resume.

use crate::error::Result;
use crate::io;
use crate::run_outcome::ReadyOverride;
use kopiur_api::common::ReplicationManualRunStatus;
use kube::Api;
use kube::api::{Patch, PatchParams};

/// A stall a replication must report on THIS reconcile's SINGLE `Ready` write.
///
/// Two writers of the `Ready` condition in one reconcile do not merge — the
/// second rebuilds the condition array from the object it was handed, which
/// still predates the first, so it silently erases it. Worse, each write wakes
/// the watch, so a pair that disagrees (a stall, then "Idle") flaps forever
/// instead of settling. So the requested-run paths do not write `Ready`
/// themselves: they hand back what to say, and the scheduling flow folds it
/// into the one write it was going to make anyway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStall {
    /// The `Ready` condition `reason`.
    pub reason: &'static str,
    /// The `Ready` condition `message`.
    pub message: String,
}

impl RunStall {
    /// A stall with a fixed message.
    pub fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

/// What the idle (nothing-due) arm should report: the stall a requested run
/// left behind on THIS pass, else what the recorded outcome says
/// ([`super::idle_ready`]: a still-unrecovered failed requested run, or the
/// ordinary "reconciled, waiting for the next slot").
///
/// The stall wins because it is the actionable half — an idle replication is
/// the *normal* state and says nothing a user needs, whereas a failed requested
/// run or a typo'd annotation is precisely what they are looking for.
pub fn idle_report(
    stall: Option<&RunStall>,
    manual: Option<&ReplicationManualRunStatus>,
    last_replicated: Option<&str>,
) -> ReadyOverride {
    match stall {
        Some(s) => ReadyOverride {
            outcome: io::ReadyOutcome::Stalled,
            reason: s.reason,
            message: s.message.clone(),
        },
        None => super::idle_ready(manual, last_replicated),
    }
}

/// The `Ready` condition `(reason, message)` a SUSPENDED replication reports,
/// given whether an unanswered run request is waiting. Shared so both kinds say
/// the same thing, and pure so what a suspended CR tells the operator is
/// pinned by a test rather than by two hand-copied string literals.
///
/// The reason DIFFERS between the two cases on purpose: `patch_ready_if_changed`
/// is transition-guarded on `(status, reason)`, so a request arriving at an
/// already-suspended replication would otherwise write nothing and the user
/// would see their request vanish.
pub fn suspended_report(pending_request: bool) -> (&'static str, &'static str) {
    if pending_request {
        (
            "SuspendedWithPendingRun",
            "run requested, but replication is suspended (spec.suspend); it runs once \
             resumed",
        )
    } else {
        ("Suspended", "replication is suspended (spec.suspend)")
    }
}

/// The phase a replication that was suspended and is now RESUMED should show
/// in place of its stale `Suspended` (#689 finding 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumedPhase {
    /// A run Job is in flight.
    Replicating,
    /// Waiting for its next slot (or a gate) — no Job yet.
    Pending,
}

impl ResumedPhase {
    /// The wire label — identical for both replication kinds' phase enums.
    pub fn label(self) -> &'static str {
        match self {
            Self::Replicating => "Replicating",
            Self::Pending => "Pending",
        }
    }
}

/// **Pure.** The `status.phase` rewrite a resumed replication owes, if any.
///
/// The suspended arm stamps `phase: Suspended`, but nothing on the resumed
/// path wrote a phase until the mover stamped `Succeeded`/`Failed` at the END
/// of the next run — so after `suspend: false` the CR (and every UI surface
/// reading it) kept saying `Suspended` through a whole schedule interval and
/// the run itself (#689). Only a phase that is `Suspended` while the spec is
/// NOT suspended is rewritten; every other phase is left to its owner.
pub fn resumed_phase(
    spec_suspended: bool,
    phase_is_suspended: bool,
    has_active_job: bool,
) -> Option<ResumedPhase> {
    match (spec_suspended, phase_is_suspended, has_active_job) {
        // Still suspended, or the phase is not the stale one: nothing to fix.
        (true, _, _) | (false, false, _) => None,
        (false, true, true) => Some(ResumedPhase::Replicating),
        (false, true, false) => Some(ResumedPhase::Pending),
    }
}

/// Rewrite a stale `phase: Suspended` to `fix` — but ONLY if the stored phase
/// is still `Suspended` at write time. Returns whether the rewrite landed.
///
/// A compare-and-swap, not a merge patch (PR #706 review): the caller decided
/// on the heal from the reconcile's copy of the object, and a run Job that was
/// in flight across the resume can stamp `Succeeded`/`Failed` between that
/// read and this write. An unconditional write replaced the mover's result
/// with `Pending`/`Replicating`, and neither the successful-Job branch nor the
/// idle branch restores a terminal phase, so the CR misreported until another
/// run ended. The JSON-patch `test` op makes the apiserver refuse the write
/// (422) when the phase moved on; that loss is the correct outcome, not an
/// error — the newer phase belongs to its writer.
pub async fn heal_stale_suspended_phase<K>(
    api: &Api<K>,
    name: &str,
    fix: ResumedPhase,
) -> Result<bool>
where
    K: kube::Resource + serde::de::DeserializeOwned + Clone + std::fmt::Debug,
{
    let ops: json_patch::Patch = serde_json::from_value(serde_json::json!([
        { "op": "test", "path": "/status/phase", "value": "Suspended" },
        { "op": "replace", "path": "/status/phase", "value": fix.label() },
    ]))?;
    let pp = PatchParams {
        field_manager: Some(crate::io::FIELD_MANAGER.to_string()),
        ..PatchParams::default()
    };
    match api.patch_status(name, &pp, &Patch::Json::<()>(ops)).await {
        Ok(_) => Ok(true),
        // The `test` op failed: the phase is no longer `Suspended`.
        Err(kube::Error::Api(ae)) if ae.code == 422 => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// **Pure.** What holds a replication run behind ONE endpoint repository's
/// availability (#689). Shared by both replication kinds: `None` = that
/// endpoint is usable; `Some((reason, message))` = report `Ready=Reconciling`
/// with that reason and wait. `not_ready` is the caller's existing
/// endpoint-specific `(reason, message)` for a not-Ready repository (so
/// `kubectl describe` keeps naming which end holds the run); a SUSPENDED
/// endpoint always reports `RepositorySuspended`. Exhaustive over
/// [`crate::io::RepositoryAvailability`].
pub fn replication_repository_hold(
    availability: crate::io::RepositoryAvailability,
    not_ready: (&'static str, &'static str),
    repo_ref: &kopiur_api::common::RepositoryRef,
    namespace: &str,
) -> Option<(&'static str, String)> {
    match availability {
        crate::io::RepositoryAvailability::Available => None,
        crate::io::RepositoryAvailability::NotReady => Some((not_ready.0, not_ready.1.to_string())),
        crate::io::RepositoryAvailability::Suspended => Some((
            crate::consts::REPOSITORY_SUSPENDED_REASON,
            crate::io::repository_suspended_message(repo_ref, namespace),
        )),
    }
}
