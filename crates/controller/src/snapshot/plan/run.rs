//! Per-reconcile action decisions: whether to run / preflight / pool-gate a
//! backup, the terminal steady-state pin, adopted-row provenance, and the
//! kopia-side pin action.

use kopiur_api::Snapshot;
use kopiur_api::snapshot::SnapshotPhase;

/// What the reconcile body may do for a produced `Snapshot` in `phase`, decided
/// BEFORE the mover Job is consulted. Pure + exhaustive: a new phase cannot
/// compile until its job-creation policy is chosen.
///
/// This is the one-shot discipline the `Restore` reconciler already applies: a
/// Snapshot that reached a terminal phase must NEVER mint another mover Job. The
/// owned Job self-reaps via `ttlSecondsAfterFinished`, and that deletion event
/// re-triggers this reconciler — keying "the work is done" on the Job's
/// *existence* (ephemeral) instead of the phase (durable) re-created the Job and
/// re-ran the whole backup after every TTL reap, forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunDecision {
    /// `Pending`/`Running`/no status yet: drive the mover Job (create or track).
    /// `Running` with a *missing* Job is the resume path — a mid-run Job can only
    /// vanish through outside deletion (the TTL applies after it finishes).
    Run,
    /// `Succeeded`: the kopia snapshot exists. Never touch the Job again; the
    /// only live surfaces are the staged-source reap and `spec.pin` drift.
    SucceededSteadyState,
    /// `Failed`: terminal until the spec changes (ADR: `Failed` → kstatus
    /// `Stalled`); a NEW Snapshot is how a retry happens.
    TerminalFailed,
    /// `Deleting`/`Discovered`: owned by earlier gates (the finalizer path and
    /// the Discovered pin). Reaching the run body in these phases is a watch
    /// desync — wait for a real change rather than acting on stale state.
    ///
    /// Also the landing place for a phase this build cannot interpret: never
    /// launch a mover Job off a phase whose meaning is unknown.
    Wait,
}

/// Decide [`RunDecision`] from the observed phase (see the enum for semantics).
pub fn run_decision(phase: Option<&SnapshotPhase>) -> RunDecision {
    match phase {
        None | Some(SnapshotPhase::Pending) | Some(SnapshotPhase::Running) => RunDecision::Run,
        // `Unchanged` is terminal exactly like `Succeeded` — the mover ran, the
        // source was read, and no further Job may launch for this CR. It takes
        // the same steady-state path so staged-source teardown and the
        // re-issue guard behave identically; the two differ only in what they
        // OWN, which is a status question, not a run-decision one.
        Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged) => {
            RunDecision::SucceededSteadyState
        }
        Some(SnapshotPhase::Failed) => RunDecision::TerminalFailed,
        Some(SnapshotPhase::Deleting) | Some(SnapshotPhase::Discovered) => RunDecision::Wait,
        // A phase written by a newer operator: hold. Launching a Job would risk
        // duplicating work that phase already represents, and calling it
        // terminal would strand a run this build simply cannot read.
        Some(SnapshotPhase::Unknown(_)) => RunDecision::Wait,
    }
}

/// Whether the preflight gate should run for a `Snapshot` in `phase`: only at first
/// launch (`None`/`Pending`). A `Running` snapshot whose mover Job vanished resumes
/// via the `run_decision == Run` path; re-evaluating preflight there could demote or
/// fail an in-flight backup on a since-flipped check, so it is excluded.
pub(in crate::snapshot) fn should_run_preflight(phase: Option<&SnapshotPhase>) -> bool {
    match phase {
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
        // Not knowably "at first launch"; never re-open a preflight gate on a
        // phase this build cannot place in the lifecycle.
        Some(SnapshotPhase::Unknown(_)) => false,
    }
}

/// Whether the repository-pool slot gate should run for a `Snapshot` in
/// `phase`: only at first launch (`None`/`Pending`), exactly like
/// [`should_run_preflight`].
///
/// A `Running` Snapshot whose mover Job vanished takes the resume path
/// (`run_decision == Run`) and is re-admitted UNCONDITIONALLY. Two reasons, and
/// both are about not making a bad situation worse:
///
/// - Demoting `Running` → `Pending` would make a backup that was genuinely in
///   flight look like it never started, and would flap `kubectl wait` and every
///   Flux/Argo health check keyed on the phase.
/// - The run it is resuming already HELD a slot. Re-queuing it behind runs that
///   started later inverts the queue, and — when the pool is full of the very
///   backups that started after it — can hold the resume indefinitely.
///
/// The pin/unpin path is out of the pool entirely
/// ([`crate::pool::counts_toward_repo_pool`]), so it never reaches this gate;
/// the terminal phases below never mint a mover Job at all.
pub(in crate::snapshot) fn should_run_pool_gate(phase: Option<&SnapshotPhase>) -> bool {
    match phase {
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
        // Never park a run off a phase this build cannot place in the
        // lifecycle: `run_decision` already holds it (`Wait`), so opening a
        // queue gate here could only add a misleading condition.
        Some(SnapshotPhase::Unknown(_)) => false,
    }
}

/// Whether a terminal steady-state pin arm
/// ([`crate::snapshot::origin::pin_discovered_row`]/
/// [`crate::snapshot::origin::pin_catalog_row`]) needs to patch status this reconcile: the
/// observed phase hasn't already converged to the arm's `target` (`Discovered`
/// for a discovered row, `Succeeded` for an adopted one). Pure + shared, so the
/// "only pin when unset/divergent" idempotence both arms rely on — never
/// re-patching (and so never re-generating kstatus conditions/timestamps) once
/// pinned — is unit-tested without a cluster (M5).
pub(in crate::snapshot) fn needs_terminal_pin(
    observed: Option<&SnapshotPhase>,
    target: &SnapshotPhase,
) -> bool {
    observed != Some(target)
}

/// Whether an `Adopted`-resolving row carries CONTROLLER-WRITTEN provenance —
/// `status.snapshot`, the kopia id `adopt_one`'s create→status-patch flow records.
/// [`crate::snapshot::origin::pin_catalog_row`] pins `phase: Succeeded` ONLY when this holds: a
/// user-applied BARE `origin: adopted` label (which `resolve_origin` still resolves
/// to `Adopted` via its label fallback) has no `status.snapshot`, and pinning it
/// would mint a phantom `Succeeded` row that enters GFS retention and sets
/// `has_history`. Pure + shared with the retention-side provenance guards so the
/// "only a real adopted row is Succeeded/history" rule is unit-tested without a
/// cluster. The genuine adopt flow converges within a pass, so an interim row is
/// only transiently phase-less.
pub(in crate::snapshot) fn adopted_row_has_provenance(backup: &Snapshot) -> bool {
    backup
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .is_some()
}

/// Whether the preflight deadline has passed: `preflight_since + timeout <= now`.
/// `timeout == None` ⇒ indefinite (never expires); `preflight_since == None` (the
/// failure just started this reconcile) ⇒ not expired. Pure / clock-injected.
pub(in crate::snapshot) fn preflight_expired(
    preflight_since: Option<&str>,
    timeout: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let (Some(t), Some(since)) = (
        timeout,
        preflight_since.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
    ) else {
        return false;
    };
    let elapsed = now - since.with_timezone(&chrono::Utc);
    elapsed >= chrono::Duration::from_std(t).unwrap_or(chrono::Duration::MAX)
}

/// The kopia-side pin action a `Snapshot` reconcile must take (ADR-0005 §13(c)),
/// derived purely from `spec.pin` (desired) and `status.pinned` (observed). No IO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinAction {
    /// Apply the pin (`kopia snapshot pin --add`): desired `true`, not yet pinned.
    Pin,
    /// Remove the pin (`kopia snapshot pin --remove`): desired `false`, currently pinned.
    Unpin,
    /// Nothing to do — kopia's pin state already matches `spec.pin`.
    NoOp,
}

/// Decide the kopia-side pin action from the desired (`spec.pin`) and observed
/// (`status.pinned`) state. Pure + exhaustive so the decision is unit-tested and a
/// redundant `kopia snapshot pin` is never issued.
///
/// `observed == None` means we've never reconciled the pin: act iff `desired` is
/// `true` (apply it); a never-pinned snapshot with `desired == false` is already in
/// the right state, so `NoOp` (don't spawn an unpin for a pin that was never set).
pub fn pin_decision(desired: bool, observed: Option<bool>) -> PinAction {
    match (desired, observed) {
        (true, Some(true)) => PinAction::NoOp,
        (true, _) => PinAction::Pin,
        (false, Some(true)) => PinAction::Unpin,
        (false, _) => PinAction::NoOp,
    }
}
