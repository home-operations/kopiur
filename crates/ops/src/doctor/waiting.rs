//! What an in-flight object is waiting on, and so which clock it is measured
//! by when doctor asks whether it is stuck.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kopiur_api::consts::{
    AWAITING_CLAIM_CONDITION, AWAITING_REPOSITORY_RETRY_REASON, READY_CONDITION,
    REPOSITORY_NOT_READY_REASON, REPOSITORY_SUSPENDED_REASON,
};
use kopiur_api::{Restore, RestorePhase, RestoreStatus, Snapshot, SnapshotPhase};
use kube::core::ObjectMeta;

use super::{RepositoryNow, conditions_of};
use crate::conditions::transition_time;

/// What an in-flight object is waiting on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitingOn {
    /// A populator `Restore` that no PVC names yet (#915). It is meant to stay
    /// this way until one does, however long that takes.
    PvcClaim,
    /// A repository that is suspended on purpose, right now. The work resumes
    /// on its own once the repository is unsuspended.
    SuspendedRepository,
    /// Something that should finish: a mover, a finalizer, a source snapshot,
    /// or a repository coming back from an outage.
    Progress {
        /// When this wait began. `None` when the object carries no usable time.
        since: Option<DateTime<Utc>>,
    },
}

/// Whether a `Snapshot` in this phase has not launched its mover yet. A phase
/// this build cannot read may have.
fn snapshot_unlaunched(phase: Option<&SnapshotPhase>) -> bool {
    match phase {
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged
            | SnapshotPhase::Unknown(_),
        ) => false,
    }
}

/// [`snapshot_unlaunched`] for a `Restore`.
fn restore_unlaunched(phase: Option<&RestorePhase>) -> bool {
    match phase {
        None | Some(RestorePhase::Pending) => true,
        Some(
            RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Failed
            | RestorePhase::Unknown(_),
        ) => false,
    }
}

impl WaitingOn {
    /// How long the object has been waiting, or `None` when no length of wait
    /// makes it stuck. Exhaustive: a new kind of wait must pick its clock.
    pub(super) fn age(self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        match self {
            Self::PvcClaim | Self::SuspendedRepository => None,
            Self::Progress { since } => since.map(|t| now - t),
        }
    }

    /// What a `Snapshot` is waiting on, given its repository as it is now
    /// (`None` when that could not be read or resolved). Pure.
    ///
    /// After an unsuspend a Snapshot is measured from creation again: nothing
    /// in its status says when the hold ended.
    pub(super) fn of_snapshot(s: &Snapshot, repository: Option<&RepositoryNow>) -> Self {
        if let Some(deleting) = Self::deletion(&s.metadata) {
            return deleting;
        }
        let phase = s.status.as_ref().and_then(|st| st.phase.as_ref());
        let unlaunched = snapshot_unlaunched(phase);
        match RepositoryHold::of_snapshot(s) {
            Some(RepositoryHold::Suspended) if unlaunched && suspended_now(repository) => {
                Self::SuspendedRepository
            }
            Some(RepositoryHold::Suspended | RepositoryHold::Unavailable) | None => {
                Self::since_creation(&s.metadata)
            }
        }
    }

    /// What a `Restore` is waiting on, given its repository as it is now
    /// (`None` when that could not be read or resolved). Pure.
    ///
    /// A populator `Restore` lives as long as the PVCs that name it, so it is
    /// usually months old by the time a PVC claims it or an outage catches it.
    /// Measured from creation it would be reported as stuck at that moment,
    /// with advice about an unschedulable mover pod. So its clock starts at the
    /// claim, and an outage's at the outage ([`outage_since`]).
    ///
    /// A hold is looked at before the claim. The operator does not look for
    /// claiming PVCs while it holds an unclaimed populator as a whole, so
    /// `AwaitingClaim=True` can then be out of date, and an app may be waiting.
    pub(super) fn of_restore(r: &Restore, repository: Option<&RepositoryNow>) -> Self {
        if let Some(deleting) = Self::deletion(&r.metadata) {
            return deleting;
        }
        let Some(status) = r.status.as_ref() else {
            return Self::since_creation(&r.metadata);
        };
        let claim = Claim::of(&status.conditions);
        let claim_seen_at = match claim {
            Claim::Observed { at } => at,
            Claim::Awaited | Claim::NotApplicable => None,
        };
        let unlaunched = restore_unlaunched(status.phase.as_ref());
        let since = match RepositoryHold::of_restore(status) {
            Some(RepositoryHold::Suspended) if unlaunched && suspended_now(repository) => {
                return Self::SuspendedRepository;
            }
            Some(RepositoryHold::Suspended) => claim_seen_at,
            Some(RepositoryHold::Unavailable) => {
                outage_since(status, repository).max(claim_seen_at)
            }
            None => match claim {
                Claim::Awaited => return Self::PvcClaim,
                Claim::Observed { .. } | Claim::NotApplicable => claim_seen_at,
            },
        };
        match since {
            Some(_) => Self::Progress { since },
            None => Self::since_creation(&r.metadata),
        }
    }

    /// The wait of an object being deleted, which overrides every other one.
    ///
    /// A `Deleting` Snapshot is a finalizer reclaiming a kopia snapshot, and the
    /// snapshots being reclaimed are the OLD ones: measuring a routine retention
    /// prune of a 90-day-old Snapshot from its creation reports every prune wave
    /// as stuck the instant it starts. Measured from the deletion request, only
    /// a genuinely wedged finalizer trips the threshold.
    fn deletion(meta: &ObjectMeta) -> Option<Self> {
        let requested = meta.deletion_timestamp.as_ref()?;
        Some(Self::Progress {
            since: instant(requested),
        })
    }

    fn since_creation(meta: &ObjectMeta) -> Self {
        Self::Progress {
            since: meta.creation_timestamp.as_ref().and_then(instant),
        }
    }
}

/// Where a `Restore` stands with the PVCs that may claim it.
enum Claim {
    /// `AwaitingClaim=True`: a populator nothing claims.
    Awaited,
    /// `AwaitingClaim=False`: at least one PVC claims it, the first since `at`.
    /// A PVC that joins later does not move `at`.
    Observed { at: Option<DateTime<Utc>> },
    /// No readable `AwaitingClaim`: a direct restore, or one not reconciled yet.
    NotApplicable,
}

impl Claim {
    fn of(conditions: &[Condition]) -> Self {
        let Some(c) = conditions
            .iter()
            .find(|c| c.type_ == AWAITING_CLAIM_CONDITION)
        else {
            return Self::NotApplicable;
        };
        match c.status.as_str() {
            "True" => Self::Awaited,
            "False" => Self::Observed {
                at: transition_time(c),
            },
            _ => Self::NotApplicable,
        }
    }
}

/// Whether the repository is suspended at this moment. One that could not be
/// read is not taken to be: a false alarm is better than silence.
fn suspended_now(repository: Option<&RepositoryNow>) -> bool {
    repository.is_some_and(|r| r.suspended)
}

/// Why an object's status says its repository is holding it back. The record
/// can outlive the hold; see [`suspended_now`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RepositoryHold {
    /// `spec.suspend: true`: a deliberate pause.
    Suspended,
    /// The repository is not `Ready`, or a mover could not reach it.
    Unavailable,
}

impl RepositoryHold {
    fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            REPOSITORY_SUSPENDED_REASON => Some(Self::Suspended),
            REPOSITORY_NOT_READY_REASON | AWAITING_REPOSITORY_RETRY_REASON => {
                Some(Self::Unavailable)
            }
            _ => None,
        }
    }

    /// The hold on a `Snapshot`, from its `Ready` reason.
    pub(super) fn of_snapshot(s: &Snapshot) -> Option<Self> {
        let conditions = conditions_of(s.status.as_ref().map(|st| &st.conditions));
        ready_reason(conditions).and_then(Self::from_reason)
    }

    /// The hold on a `Restore`: from its `Ready` reason, else from its claims.
    ///
    /// A populator with several claims carries only a summary in `Ready` and
    /// records the hold per claim. Those are read only while the restore is
    /// `Pending`: in any other phase a sibling's mover is running, and that one
    /// can be stuck.
    pub(super) fn of_restore(status: &RestoreStatus) -> Option<Self> {
        ready_reason(&status.conditions)
            .and_then(Self::from_reason)
            .or_else(|| {
                // No phase is no reading of the claims either.
                let phase = status.phase.as_ref()?;
                if !restore_unlaunched(Some(phase)) {
                    return None;
                }
                status
                    .claims
                    .values()
                    .find_map(|c| Self::from_reason(c.reason.as_deref()?))
            })
    }
}

/// When the outage holding a `Restore` began: the latest of the times the
/// operator records around one (#813).
///
/// The `Restore`'s own `Ready` transition time alone is not enough. It moves only when the
/// condition's STATUS changes, so on a restore that was never `Ready` it still
/// dates from creation. The repository's, `waitPausedAt` (set when an outage interrupts an open
/// `waitTimeout` window) and `retry.firstFailedAt` (a mover that could not
/// reach the repository) are more precise where they exist.
fn outage_since(
    status: &RestoreStatus,
    repository: Option<&RepositoryNow>,
) -> Option<DateTime<Utc>> {
    let ready = ready(&status.conditions).and_then(transition_time);
    let paused = status.wait_paused_at.as_deref().and_then(rfc3339);
    let failed = status
        .retry
        .as_ref()
        .and_then(|r| r.first_failed_at.as_deref())
        .and_then(rfc3339);
    let repository = repository.and_then(|r| r.not_ready_since);
    ready.max(paused).max(failed).max(repository)
}

fn ready(conditions: &[Condition]) -> Option<&Condition> {
    conditions.iter().find(|c| c.type_ == READY_CONDITION)
}

fn ready_reason(conditions: &[Condition]) -> Option<&str> {
    ready(conditions).map(|c| c.reason.as_str())
}

fn rfc3339(at: &str) -> Option<DateTime<Utc>> {
    at.parse().ok()
}

fn instant(t: &Time) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(t.0.as_second(), 0)
}
