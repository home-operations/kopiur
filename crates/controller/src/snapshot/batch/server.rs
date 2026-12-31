//! What a batch delete through a kopia server left behind, member by member.
//!
//! Direct storage settles a batch as a whole: the Job succeeded or it did not. A server
//! can protect one snapshot and hide another, so its Job reports an outcome per member
//! ([`BatchDeleteResult`]), and a FAILED Job can have deleted most of its members. Those
//! must be let go, and it must be written down before the Job goes: once an identity's
//! last snapshot is deleted, the server's answer to the next attempt is the same as for a
//! hidden one, and nobody could tell the two apart any more.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use kopiur_mover::batch_delete::{BatchDeleteResult, DeleteOutcome};

use super::{BatchJobState, BatchJobView, FAILED_BATCH_REAP_AGE, ReapTarget};
use crate::metrics::BatchJobOutcome;
use crate::server_access::ServerRefusal;

/// How long a snapshot the server refused or did not show is left alone. Asking again
/// changes nothing until somebody edits the server's access rules, which cannot be seen
/// from here.
pub const KEPT_RETRY: Duration = Duration::from_secs(30 * 60);

/// How long until a deletion looks again whether its repository can connect. Short,
/// because it only reads the repository's conditions.
pub const NO_CONNECTION_RETRY: Duration = Duration::from_secs(5 * 60);

/// What a batch Job's result `ConfigMap` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobReport {
    /// The outcome of each member.
    Members(BatchDeleteResult),
    /// There is no result. The Job's own success or failure counts for all members.
    None,
    /// There is one, and it cannot be read. Nothing may be concluded from it.
    Unreadable,
}

/// A batch Job against a kopia server, with what it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerJobView {
    /// The Job.
    pub job: BatchJobView,
    /// Its result.
    pub report: JobReport,
}

/// Why a kopia snapshot is still there, or may be, although its `Snapshot` is being
/// deleted, in a way that waiting does not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    /// It exists, and the server's access rules protect it from the login.
    Refused,
    /// The server shows the login nothing of its identity: gone, or hidden.
    NotVisible,
    /// Nothing shows that it was taken in the repository object of this name.
    OtherRepository,
    /// The repository is `mode: ReadOnly`, and only Kopiur can keep to that on a server.
    ReadOnly,
    /// The kopia server refuses the repository, or the repository its certificate.
    NoConnection(ServerRefusal),
}

impl KeepReason {
    /// Whether a snapshot kept for this reason is left out when the mass-deletion breaker
    /// looks at somebody ELSE's delete.
    ///
    /// Yes where it was a matter of that one snapshot: the server was asked about it, or
    /// it is not this repository's to delete. One mistake in the access rules must not
    /// hold up deletes that have nothing to do with it. No where nothing at all can be
    /// deleted: those deletes only pile up, and all go at once when it is over.
    pub fn concerns_only_itself(self) -> bool {
        match self {
            KeepReason::Refused | KeepReason::NotVisible | KeepReason::OtherRepository => true,
            KeepReason::ReadOnly | KeepReason::NoConnection(_) => false,
        }
    }
}

/// What a finished batch Job says about one member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberVerdict {
    /// Certainly not there any more: let the `Snapshot` go. `true` when a run deleted
    /// it, `false` when it was already gone.
    Settled {
        /// Whether a run of ours deleted it.
        deleted: bool,
    },
    /// Keep the `Snapshot`, and tell the user what to do.
    Kept(KeepReason),
    /// Keep it and try again. `class` is the kopia error class, when there is one.
    Retry {
        /// [`kopiur_kopia::KopiaErrorClass`] label.
        class: Option<String>,
    },
}

/// What a deleting `Snapshot` behind a kopia server should do this reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerDisposition {
    /// A running batch Job covers it: poll.
    Live,
    /// A finished one does. `at` is when that Job finished.
    Finished {
        /// What it says about this member.
        verdict: MemberVerdict,
        /// When the Job went terminal, if its status says so.
        at: Option<DateTime<Utc>>,
    },
    /// No batch Job covers it.
    NotAMember,
}

impl ServerJobView {
    /// What this Job says about `uid`, or `None` while it runs or when it does not
    /// cover it.
    pub fn verdict_on(&self, uid: &str) -> Option<MemberVerdict> {
        if !self.job.members.iter().any(|m| m == uid) {
            return None;
        }
        let succeeded = match self.job.state {
            BatchJobState::Live => return None,
            BatchJobState::Succeeded => true,
            BatchJobState::Failed => false,
        };
        let retry = MemberVerdict::Retry { class: None };
        Some(match &self.report {
            JobReport::None if succeeded => MemberVerdict::Settled { deleted: true },
            JobReport::None | JobReport::Unreadable => retry,
            JobReport::Members(result) => match result.outcome_of(uid) {
                Some(DeleteOutcome::Deleted) => MemberVerdict::Settled { deleted: true },
                Some(DeleteOutcome::Gone) => MemberVerdict::Settled { deleted: false },
                Some(DeleteOutcome::Refused) => MemberVerdict::Kept(KeepReason::Refused),
                Some(DeleteOutcome::Hidden) => MemberVerdict::Kept(KeepReason::NotVisible),
                Some(DeleteOutcome::Failed { class }) => MemberVerdict::Retry {
                    class: Some(class.clone()),
                },
                Some(DeleteOutcome::NotAttempted) | None => retry,
            },
        })
    }
}

/// How much a verdict says, for a member that several finished Jobs cover. Settled wins:
/// what is gone stays gone.
fn weight(verdict: &MemberVerdict) -> u8 {
    match verdict {
        MemberVerdict::Settled { .. } => 2,
        MemberVerdict::Kept(_) => 1,
        MemberVerdict::Retry { .. } => 0,
    }
}

/// Classify a deleting `Snapshot` against the batch Jobs of its repository. A settled
/// outcome wins over a running retry, which wins over everything unsettled.
pub fn server_disposition(uid: &str, jobs: &[ServerJobView]) -> ServerDisposition {
    let finished = jobs
        .iter()
        .filter_map(|j| Some((j.verdict_on(uid)?, j.job.terminal_at)))
        .max_by_key(|(verdict, at)| (weight(verdict), *at));
    let live = jobs.iter().any(|j| match j.job.state {
        BatchJobState::Live => j.job.members.iter().any(|m| m == uid),
        BatchJobState::Succeeded | BatchJobState::Failed => false,
    });
    match finished {
        Some((verdict @ MemberVerdict::Settled { .. }, at)) => {
            ServerDisposition::Finished { verdict, at }
        }
        _ if live => ServerDisposition::Live,
        Some((verdict @ (MemberVerdict::Kept(_) | MemberVerdict::Retry { .. }), at)) => {
            ServerDisposition::Finished { verdict, at }
        }
        None => ServerDisposition::NotAMember,
    }
}

/// The members no new wave may enroll because of a Job that is still there: those a
/// running one has, those that are settled, and those the server just refused or did not
/// show. The server-side counterpart of [`covered_uids`](super::covered_uids).
pub fn server_covered_uids(jobs: &[ServerJobView]) -> HashSet<String> {
    jobs.iter()
        .flat_map(|j| {
            j.job.members.iter().filter(|uid| match j.verdict_on(uid) {
                // Still running.
                None => true,
                Some(MemberVerdict::Settled { .. } | MemberVerdict::Kept(_)) => true,
                Some(MemberVerdict::Retry { .. }) => false,
            })
        })
        .cloned()
        .collect()
}

/// A finished Job that may go, and what has to be written on its members first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerReap {
    /// The Job. `members` counts only those it did not settle.
    pub target: ReapTarget,
    /// When it finished.
    pub at: Option<DateTime<Utc>>,
    /// The verdicts that would be lost with it, for the members that still hold their
    /// finalizer. A retry needs no record.
    pub record: BTreeMap<String, MemberVerdict>,
}

/// Which finished Jobs may be reaped now: those whose members are all gone, and any
/// that finished [`FAILED_BATCH_REAP_AGE`] ago, so that what is left is tried again.
/// Unlike on direct storage that includes a SUCCEEDED Job: its members' verdicts are
/// recorded before it goes, so no member can miss them.
///
/// `holding` are the uids that still hold the cleanup finalizer.
pub fn server_reap_targets(
    jobs: &[ServerJobView],
    holding: &HashSet<String>,
    now: DateTime<Utc>,
) -> Vec<ServerReap> {
    jobs.iter()
        .filter_map(|j| {
            let outcome = match j.job.state {
                BatchJobState::Live => return None,
                BatchJobState::Succeeded => BatchJobOutcome::Succeeded,
                BatchJobState::Failed => BatchJobOutcome::Failed,
            };
            let verdicts: BTreeMap<String, MemberVerdict> = j
                .job
                .members
                .iter()
                .filter_map(|uid| Some((uid.clone(), j.verdict_on(uid)?)))
                .collect();
            let old_enough = j.job.terminal_at.is_some_and(|t| {
                now.signed_duration_since(t)
                    .to_std()
                    .is_ok_and(|age| age >= FAILED_BATCH_REAP_AGE)
            });
            let drained = !j.job.members.iter().any(|uid| holding.contains(uid));
            (drained || old_enough).then(|| ServerReap {
                target: ReapTarget {
                    name: j.job.name.clone(),
                    outcome,
                    members: verdicts.values().filter(|v| weight(v) < 2).count(),
                },
                at: j.job.terminal_at,
                record: verdicts
                    .into_iter()
                    .filter(|(uid, verdict)| {
                        holding.contains(uid)
                            && match verdict {
                                MemberVerdict::Settled { .. } | MemberVerdict::Kept(_) => true,
                                MemberVerdict::Retry { .. } => false,
                            }
                    })
                    .collect(),
            })
        })
        .collect()
}
