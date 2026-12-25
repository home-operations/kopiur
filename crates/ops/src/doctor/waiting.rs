//! What an in-flight object is waiting on, and so which clock it is measured
//! by when doctor asks whether it is stuck.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kopiur_api::consts::{
    AWAITING_CLAIM_CONDITION, AWAITING_REPOSITORY_RETRY_REASON, READY_CONDITION,
    REPOSITORY_NOT_READY_REASON, REPOSITORY_SUSPENDED_REASON,
};
use kopiur_api::{Restore, RestorePhase, RestoreStatus, Snapshot};
use kube::core::ObjectMeta;

use super::conditions_of;
use crate::conditions::transition_time;

/// What an in-flight object is waiting on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitingOn {
    /// A populator `Restore` that no PVC names yet (#915). It is meant to stay
    /// this way until one does, however long that takes.
    PvcClaim,
    /// A repository someone suspended on purpose. The work resumes on its own
    /// once the repository is unsuspended.
    SuspendedRepository,
    /// Something that should finish: a mover, a finalizer, a source snapshot,
    /// or a repository coming back from an outage.
    Progress {
        /// When this wait began. `None` when the object carries no usable time.
        since: Option<DateTime<Utc>>,
    },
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

    /// What a `Snapshot` is waiting on. Pure.
    pub(super) fn of_snapshot(s: &Snapshot) -> Self {
        if let Some(deleting) = Self::deletion(&s.metadata) {
            return deleting;
        }
        let conditions = conditions_of(s.status.as_ref().map(|st| &st.conditions));
        match ready_reason(conditions).and_then(RepositoryHold::from_reason) {
            Some(RepositoryHold::Suspended) => Self::SuspendedRepository,
            Some(RepositoryHold::Unavailable) | None => Self::since_creation(&s.metadata),
        }
    }

    /// What a `Restore` is waiting on. Pure.
    ///
    /// A populator `Restore` lives as long as the PVCs that name it, so it is
    /// usually months old by the time a PVC claims it or an outage catches it.
    /// Measured from creation it would be reported as stuck at that moment,
    /// with advice about an unschedulable mover pod. So its clock starts at the
    /// claim, and an outage's at the outage ([`outage_since`]).
    pub(super) fn of_restore(r: &Restore) -> Self {
        if let Some(deleting) = Self::deletion(&r.metadata) {
            return deleting;
        }
        let Some(status) = r.status.as_ref() else {
            return Self::since_creation(&r.metadata);
        };
        let claimed_at = match Claim::of(&status.conditions) {
            Claim::Awaited => return Self::PvcClaim,
            Claim::Observed { at } => at,
            Claim::NotApplicable => None,
        };
        let since = match RepositoryHold::of_restore(status) {
            Some(RepositoryHold::Suspended) => return Self::SuspendedRepository,
            Some(RepositoryHold::Unavailable) => outage_since(status).max(claimed_at),
            None => claimed_at,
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

/// Why a repository is holding work back.
enum RepositoryHold {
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

    /// The hold on a `Restore`: from its `Ready` reason, else from its claims.
    ///
    /// A populator with several claims carries only a summary in `Ready` and
    /// records the hold per claim. Those are read only while the restore is
    /// `Pending`: in any other phase a sibling's mover is running, and that one
    /// can be stuck.
    fn of_restore(status: &RestoreStatus) -> Option<Self> {
        ready_reason(&status.conditions)
            .and_then(Self::from_reason)
            .or_else(|| {
                if status.phase != Some(RestorePhase::Pending) {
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
/// `Ready`'s transition time alone is not enough. It moves only when the
/// condition's STATUS changes, so on a restore that was never `Ready` it still
/// dates from creation. `waitPausedAt` (set when an outage interrupts an open
/// `waitTimeout` window) and `retry.firstFailedAt` (a mover that could not
/// reach the repository) are more precise where they exist.
fn outage_since(status: &RestoreStatus) -> Option<DateTime<Utc>> {
    let ready = ready(&status.conditions).and_then(transition_time);
    let paused = status.wait_paused_at.as_deref().and_then(rfc3339);
    let failed = status
        .retry
        .as_ref()
        .and_then(|r| r.first_failed_at.as_deref())
        .and_then(rfc3339);
    ready.max(paused).max(failed)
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
