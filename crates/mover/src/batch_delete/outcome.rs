//! [`BatchDeleteResult`]: what became of each member of a `SnapshotDeleteBatch` run.

use serde::{Deserialize, Serialize};

use crate::error::{MoverError, Result, ServerRunError};
use crate::workspec::SnapshotDeleteItem;

/// The outcome of a batch delete, for the controller: a `Snapshot` whose kopia snapshot
/// is still there, or may be, has to keep its finalizer while the others lose theirs.
///
/// Written to the run's result `ConfigMap` under
/// [`RESULT_CONFIGMAP_KEY`](crate::bootstrap::RESULT_CONFIGMAP_KEY) when the Job names
/// one. Through a kopia server it is written before each delete, so a run that is killed
/// leaves what it got done and what it was doing; the rest reads
/// [`NotAttempted`](DeleteOutcome::NotAttempted). Without a result (a mover from before
/// it existed, a run that never got as far as deleting, a `ConfigMap` that could not be
/// written) only the Job's own success says anything, about all members at once:
/// succeeded means every member is gone, failed means none may be released.
///
/// ```
/// use kopiur_mover::batch_delete::{BatchDeleteResult, DeleteOutcome};
///
/// let json = r#"{"members":[
///     {"uid":"a","snapshotId":"k1","outcome":"gone"},
///     {"uid":"b","snapshotId":"k1","outcome":"refused"},
///     {"uid":"c","snapshotId":"k3","outcome":{"failed":{"class":"RepositoryUnavailable"}}}
/// ]}"#;
/// let result: BatchDeleteResult = serde_json::from_str(json).unwrap();
/// // Two members can record one ID and still end differently, so ask by member.
/// assert!(result.outcome_of("a").unwrap().is_settled());
/// assert_eq!(result.outcome_of("b"), Some(&DeleteOutcome::Refused));
/// assert_eq!(result.outcome_of("z"), None);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDeleteResult {
    /// One entry per member of the batch, in its order.
    pub members: Vec<MemberResult>,
}

/// One member of a [`BatchDeleteResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberResult {
    /// [`SnapshotDeleteItem::uid`], the member's identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The ID the work spec named, not one it was healed to. For people: it does not
    /// identify a member, since several can record one ID and heal to different ones.
    pub snapshot_id: String,
    /// What became of it.
    pub outcome: DeleteOutcome,
    /// Through a kopia server: the IDs of this unsettled member whose delete was started,
    /// without an answer so far. Written before the delete. For the next attempt of the
    /// Job: an ID in here that is missing then was deleted, and only the report of it was
    /// lost. Left out, also by movers from before it existed, when that is not known for
    /// everything the member needs deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempted: Vec<String>,
}

/// What became of one member's snapshot.
///
/// Ordered from settled to unsettled, so the outcome of a member that needed several
/// deletes is their maximum.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeleteOutcome {
    /// It did not exist (any more).
    Gone,
    /// This run, or an earlier attempt of the same Job, deleted it.
    Deleted,
    /// The kopia server shows this login nothing of the snapshot's identity, so there is
    /// no telling whether it is gone, hidden, or there under an ID it got from a pin.
    /// Needs the same access rules as [`Self::Refused`].
    Hidden,
    /// It exists, and the kopia server's access rules do not let this login delete it.
    /// Trying again changes nothing until the rules do.
    Refused,
    /// The delete failed for another reason, so it may still exist. Try again.
    Failed {
        /// The [`KopiaErrorClass`](kopiur_kopia::KopiaErrorClass) label.
        class: String,
    },
    /// The run ended before it got to this one. Try again.
    NotAttempted,
}

impl DeleteOutcome {
    /// Whether the snapshot is certainly not there any more, so that its `Snapshot` can
    /// let go of it.
    pub fn is_settled(&self) -> bool {
        match self {
            DeleteOutcome::Gone | DeleteOutcome::Deleted => true,
            DeleteOutcome::Hidden
            | DeleteOutcome::Refused
            | DeleteOutcome::Failed { .. }
            | DeleteOutcome::NotAttempted => false,
        }
    }
}

impl BatchDeleteResult {
    /// Pair `outcomes` with the members they belong to.
    pub fn new(items: &[SnapshotDeleteItem], outcomes: Vec<DeleteOutcome>) -> Self {
        Self {
            members: items
                .iter()
                .zip(outcomes)
                .map(|(item, outcome)| MemberResult {
                    uid: item.uid.clone(),
                    snapshot_id: item.snapshot_id.clone(),
                    outcome,
                    attempted: Vec::new(),
                })
                .collect(),
        }
    }

    /// What became of the member with this [`uid`](SnapshotDeleteItem::uid); `None` when
    /// there is none.
    pub fn outcome_of(&self, uid: &str) -> Option<&DeleteOutcome> {
        self.members
            .iter()
            .find(|m| m.uid.as_deref() == Some(uid))
            .map(|m| &m.outcome)
    }

    /// What this result, an earlier attempt's, says of `item`.
    pub fn of_item(&self, item: &SnapshotDeleteItem) -> Option<&MemberResult> {
        let uid = item.uid.as_deref()?;
        self.members
            .iter()
            .find(|m| m.uid.as_deref() == Some(uid) && m.snapshot_id == item.snapshot_id)
    }

    /// `Ok` when every member is gone or deleted. A Job that left one behind must fail:
    /// a controller that cannot read the outcomes takes success to mean all of them.
    pub fn verdict(&self) -> Result<()> {
        let (mut refused, mut hidden, mut failed) = (0, 0, 0);
        for member in &self.members {
            match member.outcome {
                DeleteOutcome::Gone | DeleteOutcome::Deleted => {}
                DeleteOutcome::Hidden => hidden += 1,
                DeleteOutcome::Refused => refused += 1,
                DeleteOutcome::Failed { .. } | DeleteOutcome::NotAttempted => failed += 1,
            }
        }
        let total = self.members.len();
        match (refused + hidden, failed) {
            (0, 0) => Ok(()),
            (0, failed) => Err(MoverError::BatchDeleteIncomplete { failed, total }),
            (_, failed) => Err(ServerRunError::DeletesRefused {
                refused,
                hidden,
                failed,
                total,
            }
            .into()),
        }
    }
}
