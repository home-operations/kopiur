//! The batch delete through a kopia server, where some snapshots may be protected from
//! this login and others hidden from it.
//!
//! One protected member undoes kopia's whole bulk delete, and a member missing from the
//! listing need not be gone. Asking kopia about every such member alone would not finish
//! within the Job's deadline for a large batch, so what is known about one snapshot is
//! used for the others of its source: kopia's access rules can select snapshots only by
//! `username`, `hostname` and `path`, so they treat all snapshots of a source alike.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use kopiur_api::backend::ServerLogin;
use kopiur_kopia::{
    KopiaError, KopiaErrorClass, Route, ServerDenial, SnapshotListEntry, SnapshotSource,
    WriteSession,
};
use kopiur_mover::batch_delete::{BatchDeletePlan, BatchDeleteResult, DeleteOutcome};
use kopiur_mover::error::Result;
use kopiur_mover::workspec::{SnapshotAnchor, SnapshotDeleteItem};
use tracing::{info, warn};

use super::{SNAPSHOT_DELETE_CHUNK, failed, is_missing};
use crate::flow::result_configmap::Write;

/// `(username, hostname, path)`.
type Source = (String, String, String);

/// One kopia snapshot ID to delete.
struct Target {
    id: String,
    /// `None` when the work spec does not say, which no other target is compared with.
    source: Option<Source>,
    /// The members it serves.
    members: Vec<usize>,
    /// An earlier attempt saw it in the listing, so "missing" means deleted.
    was_listed: bool,
    /// What became of it, once known.
    outcome: Option<DeleteOutcome>,
}

/// A batch on its way through.
pub(crate) struct ServerBatch<'a> {
    items: &'a [SnapshotDeleteItem],
    login: &'a ServerLogin,
    /// What is known of each member besides its targets.
    known: Vec<DeleteOutcome>,
    /// In the listing.
    listed: Vec<Target>,
    /// Not in the listing, and maybe only hidden.
    unlisted: Vec<Target>,
}

/// What a failed delete says about the snapshots it was for.
enum Failure {
    /// One of them does not exist.
    Missing,
    /// The access rules protect one of them.
    Denied,
    /// The server is out of reach, refuses the login or is not the one that is trusted.
    /// Every further call would fail
    /// the same way.
    Lost(DeleteOutcome),
    /// Anything else.
    Other(DeleteOutcome),
}

impl Failure {
    fn of(err: &KopiaError) -> Self {
        if is_missing(err) {
            return Failure::Missing;
        }
        match err.server_denial() {
            Some(ServerDenial::AccessRule) => Failure::Denied,
            Some(ServerDenial::Login) => Failure::Lost(failed(err)),
            // The server has another certificate now, for every further call too.
            None if err.class() == KopiaErrorClass::ServerCertificateUntrusted => {
                Failure::Lost(failed(err))
            }
            None if err.class().is_retryable() => Failure::Lost(failed(err)),
            None => Failure::Other(failed(err)),
        }
    }
}

impl<'a> ServerBatch<'a> {
    /// Sort out which members need kopia at all.
    ///
    /// A member that is not listed is gone when the listing shows another snapshot of its
    /// source, for then this login sees all of that source. And what an earlier attempt
    /// deleted (`prior`) stays deleted. So a retry costs nothing for either.
    pub(crate) fn new(
        items: &'a [SnapshotDeleteItem],
        plan: &BatchDeletePlan,
        listing: &[SnapshotListEntry],
        login: &'a ServerLogin,
        prior: Option<&BatchDeleteResult>,
    ) -> Self {
        let sources: HashMap<&str, Source> = listing
            .iter()
            .map(|e| (e.id.as_str(), recorded(&e.source)))
            .collect();
        let visible: HashSet<&Source> = sources.values().collect();

        let listed = plan.ids.iter().zip(&plan.members_of);
        let mut listed: Vec<Target> = listed
            .map(|(id, members)| Target {
                id: id.clone(),
                source: sources.get(id.as_str()).cloned(),
                members: members.clone(),
                was_listed: false,
                outcome: None,
            })
            .collect();

        let mut known = vec![DeleteOutcome::Gone; items.len()];
        let mut unlisted = Vec::new();
        for &member in &plan.already_absent {
            let item = &items[member];
            let source = anchored(&item.anchor);
            let earlier = prior.and_then(|p| p.of_item(item));
            if let Some(m) = earlier.filter(|m| m.outcome.is_settled()) {
                known[member] = m.outcome.clone();
                continue;
            }
            if source.as_ref().is_some_and(|s| visible.contains(s)) {
                continue;
            }
            // The recorded ID, unless the earlier attempt found what it stands for.
            let was_listed = earlier.map_or(&[][..], |m| &m.listed);
            let ids = match was_listed {
                [] => std::slice::from_ref(&item.snapshot_id),
                ids => ids,
            };
            unlisted.extend(ids.iter().map(|id| Target {
                id: id.clone(),
                source: source.clone(),
                members: vec![member],
                was_listed: !was_listed.is_empty(),
                outcome: None,
            }));
        }
        // By source, so that halving a refused call separates sources first.
        listed.sort_by(|a, b| a.source.cmp(&b.source));
        unlisted.sort_by(|a, b| a.source.cmp(&b.source));
        Self {
            items,
            login,
            known,
            listed,
            unlisted,
        }
    }

    /// Delete what can be deleted, publishing what is settled after every step: the Job
    /// can end at any time. The first report says what is about to be deleted. Without it
    /// a snapshot whose deletion goes unreported could not be told from a hidden one, so
    /// nothing is deleted when it cannot be written.
    pub(crate) async fn run<R: Route>(
        mut self,
        client: &WriteSession<R>,
        publish: &impl AsyncFn(&BatchDeleteResult, Write) -> Result<()>,
    ) -> Result<BatchDeleteResult> {
        publish(&self.result(), Write::Lasting).await?;
        let mut lost = self.delete_listed(client, publish).await;
        if lost.is_none() {
            lost = self.ask_for_unlisted(client, publish).await;
        }
        if let Some(outcome) = lost {
            warn!("the kopia server is out of reach or refuses the login; not trying the rest");
            for target in self.listed.iter_mut().chain(&mut self.unlisted) {
                target.outcome.get_or_insert_with(|| outcome.clone());
            }
        }
        Ok(self.result())
    }

    /// Bulk deletes, halving a call that one of its snapshots undid. Returns the outcome
    /// for everything left when the server was lost.
    async fn delete_listed<R: Route>(
        &mut self,
        client: &WriteSession<R>,
        publish: &impl AsyncFn(&BatchDeleteResult, Write) -> Result<()>,
    ) -> Option<DeleteOutcome> {
        let count = self.listed.len();
        let mut todo: Vec<Range<usize>> = (0..count)
            .step_by(SNAPSHOT_DELETE_CHUNK)
            .map(|start| start..count.min(start + SNAPSHOT_DELETE_CHUNK))
            .rev()
            .collect();
        while let Some(range) = todo.pop() {
            let part = &mut self.listed[range.clone()];
            let ids: Vec<String> = part.iter().map(|t| t.id.clone()).collect();
            let settled = match client.snapshot_delete_many(&ids).await {
                Ok(()) => Some(DeleteOutcome::Deleted),
                Err(e) => {
                    warn!(ids = ids.len(), error = %e, "snapshot delete failed; nothing was deleted");
                    match Failure::of(&e) {
                        Failure::Lost(outcome) => return Some(outcome),
                        Failure::Denied if one_source(part) => Some(DeleteOutcome::Refused),
                        Failure::Missing if part.len() == 1 => Some(DeleteOutcome::Gone),
                        Failure::Other(outcome) if part.len() == 1 => Some(outcome),
                        Failure::Denied | Failure::Missing | Failure::Other(_) => None,
                    }
                }
            };
            match settled {
                Some(outcome) => {
                    info!(ids = ids.len(), ?outcome, "settled part of the batch");
                    part.iter_mut()
                        .for_each(|t| t.outcome = Some(outcome.clone()));
                    self.report(publish).await;
                }
                None => {
                    let middle = range.start + split_point(part);
                    todo.push(middle..range.end);
                    todo.push(range.start..middle);
                }
            }
        }
        None
    }

    /// Ask by ID about members the listing does not have. Once it is clear that the login
    /// does not see a source, the rest of that source is not asked about.
    async fn ask_for_unlisted<R: Route>(
        &mut self,
        client: &WriteSession<R>,
        publish: &impl AsyncFn(&BatchDeleteResult, Write) -> Result<()>,
    ) -> Option<DeleteOutcome> {
        let mut unseen: HashSet<Source> = HashSet::new();
        for i in 0..self.unlisted.len() {
            let target = &self.unlisted[i];
            let hidden = target.source.as_ref().is_some_and(|s| unseen.contains(s));
            if hidden && !target.was_listed {
                self.unlisted[i].outcome = Some(DeleteOutcome::Hidden);
                continue;
            }
            let answer = client
                .snapshot_delete_many(std::slice::from_ref(&target.id))
                .await;
            let outcome = match answer.map_err(|e| Failure::of(&e)) {
                Ok(()) => DeleteOutcome::Deleted,
                Err(Failure::Lost(outcome)) => return Some(outcome),
                Err(Failure::Denied) => DeleteOutcome::Refused,
                // A pin gives a snapshot a new ID. If the recorded one is the old one,
                // the server hides the snapshot by not listing it, and "missing" is true
                // of the ID only. An ID that was listed before is not an old one.
                Err(Failure::Missing) if target.was_listed || self.is_own(target) => {
                    DeleteOutcome::Gone
                }
                Err(Failure::Missing) => DeleteOutcome::Hidden,
                Err(Failure::Other(outcome)) => outcome,
            };
            info!(id = %target.id, ?outcome, "asked about a snapshot that is not listed");
            if let (DeleteOutcome::Refused | DeleteOutcome::Hidden, Some(source)) =
                (&outcome, &target.source)
            {
                unseen.insert(source.clone());
            }
            self.unlisted[i].outcome = Some(outcome);
            self.report(publish).await;
        }
        None
    }

    /// Whether the snapshot is recorded under the login itself, which kopia's default
    /// rules let it see.
    fn is_own(&self, target: &Target) -> bool {
        target
            .source
            .as_ref()
            .is_some_and(|(username, hostname, _)| {
                username == self.login.username() && hostname == self.login.hostname()
            })
    }

    /// Publish an intermediate result. The next one makes up for one that is lost.
    async fn report(&self, publish: &impl AsyncFn(&BatchDeleteResult, Write) -> Result<()>) {
        if let Err(e) = publish(&self.result(), Write::Interim).await {
            warn!(error = %e, "could not write an intermediate batch delete result");
        }
    }

    /// Every member's outcome as known now.
    fn result(&self) -> BatchDeleteResult {
        let mut outcomes = self.known.clone();
        let mut listed = vec![Vec::new(); self.items.len()];
        let targets = self.listed.iter().map(|t| (t, true));
        for (target, seen) in targets.chain(self.unlisted.iter().map(|t| (t, t.was_listed))) {
            let outcome = target
                .outcome
                .as_ref()
                .unwrap_or(&DeleteOutcome::NotAttempted);
            for &member in &target.members {
                // A healed member can need two deletes; the less settled one counts.
                outcomes[member] = outcomes[member].clone().max(outcome.clone());
                if seen {
                    listed[member].push(target.id.clone());
                }
            }
        }
        let mut result = BatchDeleteResult::new(self.items, outcomes);
        for (member, listed) in result.members.iter_mut().zip(listed) {
            if !member.outcome.is_settled() {
                member.listed = listed;
            }
        }
        result
    }
}

fn anchored(anchor: &SnapshotAnchor) -> Option<Source> {
    let (username, hostname) = anchor.identity_filter()?;
    let path = &anchor.source_path;
    (!path.is_empty()).then(|| (username.into(), hostname.into(), path.clone()))
}

fn recorded(source: &SnapshotSource) -> Source {
    (
        source.user_name.clone(),
        source.host.clone(),
        source.path.clone(),
    )
}

/// Whether all of `part` is known to be one source, so that one answer is good for all.
fn one_source(part: &[Target]) -> bool {
    match part {
        [_] => true,
        [first, rest @ ..] => {
            first.source.is_some() && rest.iter().all(|t| t.source == first.source)
        }
        [] => false,
    }
}

/// Where to halve `part`, which has at least two targets: between two sources if there
/// is more than one, as near to the middle as possible.
fn split_point(part: &[Target]) -> usize {
    let middle = part.len() / 2;
    (1..part.len())
        .filter(|&i| part[i - 1].source != part[i].source)
        .min_by_key(|&i| i.abs_diff(middle))
        .unwrap_or(middle)
}
