//! The concurrency gate's view of in-flight runs: this schedule's own children
//! ([`classify_active_runs`], including the version-skew blocker it must
//! surface) and the runs of the slot's target policies it did not start (#584,
//! [`slot_blockers`]). All pure.

use kube::ResourceExt;

use kopiur_api::common::PolicyRef;
use kopiur_api::{ConcurrencyPolicy, Snapshot};

use super::SlotDisposition;
#[cfg(doc)]
use super::replace_plan;

/// A run of this schedule that holds the concurrency gate open on a phase string
/// THIS build cannot interpret — i.e. version skew, written by a newer kopiur.
///
/// Named separately from the plain "a run is active" bool because the two have
/// opposite futures: an ordinary active run reaches a terminal phase and
/// releases the gate, whereas this one never can under this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableRun {
    /// `metadata.name` of the blocking `Snapshot`.
    pub snapshot: String,
    /// Its `status.phase` verbatim, so the operator sees the actual string.
    pub phase: String,
}

/// The concurrency gate's answer: whether any unfinished run of this schedule
/// exists, plus — when the blocker is a phase this build cannot read — which one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveRuns {
    /// An unfinished `Snapshot` owned by this schedule exists.
    pub active: bool,
    /// The first blocker whose phase is `SnapshotPhase::Unknown`, if any.
    pub unreadable: Option<UnreadableRun>,
}

/// **Pure.** Classify this schedule's `Snapshot` children into [`ActiveRuns`].
/// Split from the `Api::list` so the concurrency gate — including the
/// version-skew blocker it must surface — is unit-tested without a cluster.
pub fn classify_active_runs(items: &[Snapshot]) -> ActiveRuns {
    use kopiur_api::SnapshotPhase;
    let mut out = ActiveRuns::default();
    for b in items {
        if b.metadata.deletion_timestamp.is_some() {
            continue;
        }
        // Exhaustive: "unfinished" is the complement of the terminal set here,
        // so a new phase must state which side of the schedule's concurrency
        // gate it falls on before it compiles.
        let unfinished = match b.status.as_ref().and_then(|s| s.phase.as_ref()) {
            None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
            Some(
                SnapshotPhase::Succeeded
                | SnapshotPhase::Failed
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered
                | SnapshotPhase::Unchanged,
            ) => false,
            // Fail CLOSED: an unreadable phase may well be an in-flight run
            // written by a newer operator, and starting a second run for the
            // same schedule concurrently is the outcome this gate exists to
            // prevent. But failing closed here can never clear on its own — see
            // `unreadable` and the `ScheduleRunnable` gate that surfaces it.
            Some(SnapshotPhase::Unknown(raw)) => {
                if out.unreadable.is_none() {
                    out.unreadable = Some(UnreadableRun {
                        snapshot: b.name_any(),
                        phase: raw.clone(),
                    });
                }
                true
            }
        };
        out.active |= unfinished;
    }
    out
}

/// An unfinished, non-terminating `Snapshot` that bears on a due slot's
/// concurrency gate, by who started it (#584). An enum, not a bool, so every
/// consumer must say what it does with each kind — in particular that `Replace`
/// may only ever cancel an [`ActiveRun::Own`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRun {
    /// One of this schedule's own children (the `schedule_children`
    /// population). Gated by [`classify_active_runs`] and, under `Replace`,
    /// cancellable by [`replace_plan`].
    Own(String),
    /// A run of one of this slot's target policies that this schedule did not
    /// start: a manual `snapshot now`, another schedule's child, a hand-written
    /// CR. Holds the slot under `Forbid` and `Replace`; never cancelled.
    Foreign(String),
}

/// **Pure.** Whether `snapshot`'s typed `spec.policyRef` names one of `targets`.
/// Both sides resolve an absent `namespace` to their own: the Snapshot's
/// namespace for its ref, the schedule's for a target. Deliberately the typed
/// spec reference, never the `CONFIG_LABEL` — labels are user-editable and are
/// not trusted to identify a recipe.
fn runs_target_policy(snapshot: &Snapshot, namespace: &str, targets: &[PolicyRef]) -> bool {
    let Some(pref) = snapshot.spec.policy_ref.as_ref() else {
        return false;
    };
    let snap_ns = snapshot.namespace();
    let pref_ns = pref
        .namespace
        .as_deref()
        .or(snap_ns.as_deref())
        .unwrap_or(namespace);
    targets
        .iter()
        .any(|t| t.name == pref.name && t.namespace.as_deref().unwrap_or(namespace) == pref_ns)
}

/// **Pure** (#584). Which `Snapshot`s in the schedule's namespace block a due
/// slot, classified [`ActiveRun::Own`] / [`ActiveRun::Foreign`] and sorted by
/// name so the reported blocker is deterministic. Non-terminating rows only; rows
/// outside `namespace` are ignored (the store is install-wide).
///
/// - **Own** children (`own`) block while unfinished — the concurrency gate's set
///   (`None` / `Pending` / `Running`), plus `Unknown` (fail closed, as in
///   [`classify_active_runs`]: a phase written by a newer operator may be a live
///   run of ours).
/// - **Foreign** runs of one of the slot's `targets` block only while `Running`,
///   i.e. actually moving data. A `None`/`Pending` foreign run may be stuck there
///   indefinitely (no privileged opt-in, missing repository) and must not silence
///   the schedule; an `Unknown` one is someone else's run and must not wedge us.
///   Failing open for a foreign run only risks the pre-#584 overlap, never data
///   loss.
pub fn slot_blockers(
    rows: &[Snapshot],
    own: &[Snapshot],
    namespace: &str,
    targets: &[PolicyRef],
) -> Vec<ActiveRun> {
    use kopiur_api::SnapshotPhase;
    let mut out: Vec<ActiveRun> = Vec::new();
    for row in rows {
        if row.namespace().as_deref() != Some(namespace)
            || row.metadata.deletion_timestamp.is_some()
        {
            continue;
        }
        let phase = row.status.as_ref().and_then(|s| s.phase.as_ref());
        let name = row.name_any();
        if own.iter().any(|o| o.name_any() == name) {
            let unfinished = match phase {
                None
                | Some(
                    SnapshotPhase::Pending | SnapshotPhase::Running | SnapshotPhase::Unknown(_),
                ) => true,
                Some(
                    SnapshotPhase::Succeeded
                    | SnapshotPhase::Failed
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered
                    | SnapshotPhase::Unchanged,
                ) => false,
            };
            if unfinished {
                out.push(ActiveRun::Own(name));
            }
        } else if runs_target_policy(row, namespace, targets) {
            let moving_data = match phase {
                Some(SnapshotPhase::Running) => true,
                None
                | Some(
                    SnapshotPhase::Pending
                    | SnapshotPhase::Unknown(_)
                    | SnapshotPhase::Succeeded
                    | SnapshotPhase::Failed
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered
                    | SnapshotPhase::Unchanged,
                ) => false,
            };
            if moving_data {
                out.push(ActiveRun::Foreign(name));
            }
        }
    }
    out.sort_by(|a, b| active_run_name(a).cmp(active_run_name(b)));
    out
}

/// The `Snapshot` name an [`ActiveRun`] carries, whoever started it.
fn active_run_name(run: &ActiveRun) -> &str {
    match run {
        ActiveRun::Own(name) | ActiveRun::Foreign(name) => name,
    }
}

/// **Pure** (#584). The first run in `blockers` this schedule did not start —
/// the one a held slot names. Own runs are skipped: they are gated by
/// [`classify_active_runs`] / [`replace_plan`], which already account for them.
pub fn first_foreign_run(blockers: &[ActiveRun]) -> Option<String> {
    blockers.iter().find_map(|run| match run {
        ActiveRun::Own(_) => None,
        ActiveRun::Foreign(name) => Some(name.clone()),
    })
}

/// **Pure** (#584). Whether this pass must look for runs this schedule did not
/// start. Only a slot that would otherwise FIRE needs the check, and only under
/// a policy that refuses to overlap runs. Exhaustive over the policy: `Allow`
/// runs beside anything, as before.
pub fn needs_other_run_check(policy: ConcurrencyPolicy, disposition: SlotDisposition) -> bool {
    match policy {
        ConcurrencyPolicy::Allow => false,
        ConcurrencyPolicy::Forbid | ConcurrencyPolicy::Replace => {
            disposition == SlotDisposition::Fire
        }
    }
}
