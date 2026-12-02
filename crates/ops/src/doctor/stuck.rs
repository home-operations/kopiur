//! Blocked/stuck work: per-kind phase views, the stuck classifier (gate hits
//! are age-independent, issue #359), and the stuck verdict.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::PhaseLabel;
use kopiur_api::gates::{GateScope, GateSeverity, StructuralGate};
use kopiur_api::{
    Restore, RestorePhase, Snapshot, SnapshotPhase, SnapshotPolicy, SnapshotSchedule,
};

use super::{
    FindingKind, FindingTarget, GateHit, ObjectFinding, Outcome, UPGRADE_PLUGIN_FIX, Work,
    describe_gate, describe_unregistered_gate, first_gate, object_label,
};
use crate::conditions::transition_time;

/// The phase facts the classifier needs, extracted per kind so one classifier
/// serves `Snapshot`, `Restore` and the phase-less `SnapshotSchedule`.
pub(super) struct PhaseView<'a> {
    /// The phase string, for messages. `None` when the kind has no phase, or
    /// no status has been written yet.
    label: Option<&'a str>,
    /// Whether the operator considers the object finished
    /// (`SnapshotPhase::is_terminal` / `RestorePhase::is_terminal` — the single
    /// shared definition, so the CLI and the controller cannot disagree).
    terminal: bool,
    /// Whether the phase string is one this build cannot interpret.
    unknown: bool,
}

impl PhaseView<'_> {
    /// The view for a kind with no phase at all (`SnapshotSchedule`): never
    /// finished, never unreadable — only its gates matter.
    fn phaseless() -> Self {
        Self {
            label: None,
            terminal: false,
            unknown: false,
        }
    }
}

/// Why an object is worth surfacing. Ordered by how it is reported: gates
/// first (they never self-heal), then age, then version skew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StuckKind {
    /// Parked on a registered structural gate. **Age-independent**: a gate is a
    /// permanent state, so waiting for `--stuck-threshold` before reporting it
    /// only delays the diagnosis (issue #359).
    Blocked {
        /// The registry row that identified it (its severity is the verdict).
        gate: &'static StructuralGate,
        /// The rendered [`describe_gate`] line — one renderer, so the CLI
        /// cannot describe the same gate two ways in two checks.
        detail: String,
        /// When the gate's condition tripped.
        since: Option<DateTime<Utc>>,
    },
    /// Non-terminal for longer than `--stuck-threshold`.
    Overdue,
    /// A phase string this plugin cannot interpret — the operator is newer.
    UnknownPhase {
        /// The raw phase string, verbatim.
        phase: String,
    },
    /// A gated condition tripped with a `reason` no registry row covers.
    UnregisteredGate {
        /// The tripping row's severity.
        severity: GateSeverity,
        /// The full description (condition, raw reason, message).
        detail: String,
        /// When the gate's condition tripped.
        since: Option<DateTime<Utc>>,
    },
}

impl StuckKind {
    /// How loudly to report it. A registered gate defers to its row's severity,
    /// and so does an unknown reason — the row it trips (X-15: a blocking
    /// polarity fails closed); an overdue object or an unreadable phase is a
    /// Fail.
    pub(super) fn severity(&self) -> GateSeverity {
        match self {
            Self::Blocked { gate, .. } => gate.severity,
            Self::UnregisteredGate { severity, .. } => *severity,
            Self::Overdue | Self::UnknownPhase { .. } => GateSeverity::Fail,
        }
    }

    /// Report order: blocked, then overdue, then version-skew.
    pub(super) fn rank(&self) -> u8 {
        match self {
            Self::Blocked { .. } => 0,
            Self::Overdue => 1,
            Self::UnknownPhase { .. } => 2,
            Self::UnregisteredGate { .. } => 3,
        }
    }

    /// The clause appended after the object's name.
    pub(super) fn detail(&self, threshold_label: &str) -> String {
        match self {
            Self::Blocked { detail, .. } => detail.clone(),
            Self::Overdue => format!("non-terminal for longer than {threshold_label}"),
            Self::UnknownPhase { phase } => {
                format!("phase `{phase}` is not one this plugin understands")
            }
            Self::UnregisteredGate { detail, .. } => detail.clone(),
        }
    }

    /// Why this class of finding matters (one sentence per class, deduped).
    fn why(&self) -> &'static str {
        match self {
            Self::Blocked { .. } => {
                "this block never self-heals; the object waits until someone acts"
            }
            Self::Overdue => {
                "a long Pending/Running usually means an unschedulable mover pod, a missing \
                 PVC, or an unreachable backend"
            }
            Self::UnknownPhase { .. } | Self::UnregisteredGate { .. } => {
                "this plugin does not know the phase/reason, so it cannot tell if the work \
                 is progressing"
            }
        }
    }

    /// How to fix this class of finding.
    fn fix(&self) -> &'static str {
        match self {
            Self::Blocked { .. } => {
                "run the command in the condition message above (the operator's own \
                 diagnosis); the object then continues on its own"
            }
            Self::Overdue => {
                "check `kubectl kopiur logs snapshot|restore <name>` and `kubectl describe`; \
                 for a legitimately long run, raise --stuck-threshold"
            }
            Self::UnknownPhase { .. } | Self::UnregisteredGate { .. } => UPGRADE_PLUGIN_FIX,
        }
    }

    /// When it went wrong: the gate's trip, when a gate holds it. Overdue and
    /// unreadable work has no such instant — only an age.
    fn since(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Blocked { since, .. } | Self::UnregisteredGate { since, .. } => *since,
            Self::Overdue | Self::UnknownPhase { .. } => None,
        }
    }
}

/// Classify one object. **Pure** — every IO-bound caller reduces to this.
///
/// Order is deliberate: an unreadable phase first (nothing else can be trusted
/// about the object), then a registered gate (age-independent), then the age
/// threshold, then an unregistered gate. Putting the unregistered gate LAST
/// keeps it from downgrading an object that is also overdue from Fail to Warn.
pub(super) fn classify_stuck(
    phase: &PhaseView<'_>,
    conditions: &[Condition],
    covers: fn(GateScope) -> bool,
    age: Option<chrono::Duration>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    if phase.unknown {
        return Some(StuckKind::UnknownPhase {
            phase: phase.label.unwrap_or("<unset>").to_string(),
        });
    }
    // Terminal work is finished: it is `RecentFailures`' business, not this
    // check's. A stale gate condition left on a completed object must not
    // resurrect it as "blocked".
    if phase.terminal {
        return None;
    }
    let gate = first_gate(conditions, covers);
    if let Some(GateHit::Known(gate, cond)) = gate {
        return Some(StuckKind::Blocked {
            gate,
            detail: describe_gate(gate, cond),
            since: transition_time(cond),
        });
    }
    if age.is_some_and(|a| a > threshold) {
        return Some(StuckKind::Overdue);
    }
    match gate {
        Some(GateHit::Unregistered(row, cond)) => Some(StuckKind::UnregisteredGate {
            severity: row.severity,
            detail: describe_unregistered_gate(cond),
            since: transition_time(cond),
        }),
        Some(GateHit::Known(..)) | None => None,
    }
}

/// How long an in-flight object has been waiting.
///
/// A `deletionTimestamp`, when present, is the anchor — NOT `creationTimestamp`.
/// A `Deleting` Snapshot is a finalizer reclaiming a kopia snapshot, and the
/// snapshots being reclaimed are the OLD ones: measuring a routine retention
/// prune of a 90-day-old Snapshot from its creation reports every prune wave as
/// stuck the instant it starts. Measured from the deletion request, only a
/// genuinely wedged finalizer trips the threshold.
pub(super) fn stuck_age(
    meta: &kube::core::ObjectMeta,
    now: DateTime<Utc>,
) -> Option<chrono::Duration> {
    let t = meta
        .deletion_timestamp
        .as_ref()
        .or(meta.creation_timestamp.as_ref())?;
    let anchor = DateTime::from_timestamp(t.0.as_second(), 0)?;
    Some(now - anchor)
}

pub(super) fn conditions_of(conditions: Option<&Vec<Condition>>) -> &[Condition] {
    conditions.map(Vec::as_slice).unwrap_or_default()
}

/// `classify_stuck` for a `Snapshot`. Pure.
pub(super) fn snapshot_stuck(
    s: &Snapshot,
    now: DateTime<Utc>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    let phase = s.status.as_ref().and_then(|st| st.phase.as_ref());
    let view = PhaseView {
        label: phase.map(PhaseLabel::label),
        terminal: phase.is_some_and(SnapshotPhase::is_terminal),
        unknown: phase.is_some_and(SnapshotPhase::is_unknown),
    };
    classify_stuck(
        &view,
        conditions_of(s.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot,
        stuck_age(&s.metadata, now),
        threshold,
    )
}

/// `classify_stuck` for a `Restore`. Pure.
pub(super) fn restore_stuck(
    r: &Restore,
    now: DateTime<Utc>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    let phase = r.status.as_ref().and_then(|st| st.phase.as_ref());
    let view = PhaseView {
        label: phase.map(PhaseLabel::label),
        terminal: phase.is_some_and(RestorePhase::is_terminal),
        unknown: phase.is_some_and(RestorePhase::is_unknown),
    };
    let conditions = conditions_of(r.status.as_ref().map(|st| &st.conditions));
    classify_stuck(
        &view,
        conditions,
        GateScope::covers_restore,
        repository_wait_age(conditions, now).or_else(|| stuck_age(&r.metadata, now)),
        threshold,
    )
}

/// How long a `Restore` has been waiting ON ITS REPOSITORY, when that is what
/// it is doing: held behind a repository that is not `Ready`, or waiting to
/// run again after its mover could not reach one. `None` otherwise. Pure.
///
/// Measured from when its `Ready` condition last changed, not from creation.
/// A populator `Restore` lives as long as the PVCs that name it, so by the time
/// an outage catches one it is usually months old; measured from creation it
/// would be reported as stuck "for longer than the threshold" the moment the
/// outage began, with advice about an unschedulable mover pod. A restore that
/// has been waiting on its repository for longer than the threshold is still
/// reported.
pub(super) fn repository_wait_age(
    conditions: &[Condition],
    now: DateTime<Utc>,
) -> Option<chrono::Duration> {
    let ready = conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::READY_CONDITION)?;
    let waiting = ready.reason == kopiur_api::consts::REPOSITORY_NOT_READY_REASON
        || ready.reason == kopiur_api::consts::AWAITING_REPOSITORY_RETRY_REASON;
    if !waiting {
        return None;
    }
    Some(now - transition_time(ready)?)
}

/// `classify_stuck` for a `SnapshotSchedule` — gates only. Pure.
///
/// A schedule has no phase and no age to be overdue against; what it can have
/// is `ScheduleRunnable=False`, which under the default
/// `concurrencyPolicy: Forbid` means NO further backups will run while every
/// object involved still looks healthy — or `FanoutCapped=True`, a fired slot
/// SKIPPED because its members × repositories cross-product exceeded the
/// fan-out cap (and every future slot will keep skipping until the selector is
/// narrowed or the repository list shrunk).
pub(super) fn schedule_stuck(s: &SnapshotSchedule) -> Option<StuckKind> {
    classify_stuck(
        &PhaseView::phaseless(),
        conditions_of(s.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot_schedule,
        None,
        chrono::Duration::zero(),
    )
}

/// `classify_stuck` for a `SnapshotPolicy` — gates only. Pure.
///
/// A policy is phase-less like a schedule; what it can carry is
/// `RepositoriesReady=False` (`GateScope::SnapshotPolicy`): part of a
/// multi-repository fan-out's fleet — or a single-repo policy's one repository
/// — is not `Ready`, so backups/retention/adoption/verification against the
/// not-ready subset are deferred while everything else looks healthy. The
/// registry row is Warn-severity (a deliberately-parked repository is a
/// plausible configuration), so it surfaces without failing the run on its own.
pub(super) fn policy_stuck(p: &SnapshotPolicy) -> Option<StuckKind> {
    classify_stuck(
        &PhaseView::phaseless(),
        conditions_of(p.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot_policy,
        None,
        chrono::Duration::zero(),
    )
}

/// One classified object, ready to render.
pub(super) struct StuckEntry {
    /// `snapshot media/nightly-1`.
    object: String,
    target: FindingTarget,
    kind: StuckKind,
}

/// Render the classified objects into a check outcome. Pure.
pub(super) fn stuck_outcome(entries: &mut [StuckEntry], threshold_label: &str) -> Outcome {
    entries.sort_by_key(|e| e.kind.rank());
    let (failing, warning): (Vec<&StuckEntry>, Vec<&StuckEntry>) = entries
        .iter()
        .partition(|e| e.kind.severity() == GateSeverity::Fail);
    let line = |e: &&StuckEntry| format!("{}: {}", e.object, e.kind.detail(threshold_label));
    if !failing.is_empty() {
        // Only the failing findings drive why/fix; a warn-level finding cannot
        // add a clause to a report it did not cause.
        let clauses = |f: fn(&StuckKind) -> &'static str| {
            let mut out: Vec<&'static str> = failing.iter().map(|e| f(&e.kind)).collect();
            out.dedup();
            out.join(" — also: ")
        };
        let mut what: Vec<String> = failing.iter().map(line).collect();
        what.extend(warning.iter().map(line));
        return Outcome::Fail {
            what: what.join("; "),
            why: clauses(StuckKind::why),
            fix: clauses(StuckKind::fix),
        };
    }
    if warning.is_empty() {
        Outcome::Pass
    } else {
        Outcome::Warn(warning.iter().map(line).collect::<Vec<_>>().join("; "))
    }
}

/// Blocked or stuck work across `Snapshot`, `Restore`, `SnapshotSchedule` and
/// `SnapshotPolicy`.
pub fn check_stuck(work: &Work, threshold: std::time::Duration, now: DateTime<Utc>) -> Outcome {
    stuck(work, threshold, now).0
}

/// [`check_stuck`], with one [`ObjectFinding`] per blocked or stuck object.
/// Pure.
pub fn stuck(
    work: &Work,
    threshold: std::time::Duration,
    now: DateTime<Utc>,
) -> (Outcome, Vec<ObjectFinding>) {
    let threshold_label = format!("{}s", threshold.as_secs());
    let threshold = chrono::Duration::from_std(threshold).unwrap_or(chrono::Duration::hours(1));
    let mut entries = Vec::new();
    for s in &work.snapshots {
        if let Some(kind) = snapshot_stuck(s, now, threshold) {
            entries.push(StuckEntry {
                object: object_label("snapshot", &s.metadata),
                target: FindingTarget::of(FindingKind::Snapshot, &s.metadata),
                kind,
            });
        }
    }
    for r in &work.restores {
        if let Some(kind) = restore_stuck(r, now, threshold) {
            entries.push(StuckEntry {
                object: object_label("restore", &r.metadata),
                target: FindingTarget::of(FindingKind::Restore, &r.metadata),
                kind,
            });
        }
    }
    for s in &work.schedules {
        if let Some(kind) = schedule_stuck(s) {
            entries.push(StuckEntry {
                object: object_label("snapshotschedule", &s.metadata),
                target: FindingTarget::of(FindingKind::SnapshotSchedule, &s.metadata),
                kind,
            });
        }
    }
    for p in &work.policies {
        if let Some(kind) = policy_stuck(p) {
            entries.push(StuckEntry {
                object: object_label("snapshotpolicy", &p.metadata),
                target: FindingTarget::of(FindingKind::SnapshotPolicy, &p.metadata),
                kind,
            });
        }
    }
    let outcome = stuck_outcome(&mut entries, &threshold_label);
    let objects = entries
        .iter()
        .map(|e| {
            let mut finding = e
                .target
                .finding(e.kind.severity().into(), e.kind.detail(&threshold_label));
            finding.fix = Some(e.kind.fix().to_string());
            finding.at = e.kind.since();
            finding
        })
        .collect();
    (outcome, objects)
}
