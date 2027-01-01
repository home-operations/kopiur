//! Pure planning for a `SnapshotDeleteBatch` Job (issue #477).
//!
//! The batch used to run one `kopia snapshot delete <id>` process per member,
//! and every process re-opened the repository and reloaded its full index. On a
//! large remote repository that cost minutes per member. This module plans the
//! whole batch against ONE `snapshot list` so the mover can delete every present
//! manifest in a single `kopia snapshot delete <id>... --delete`.
//!
//! Partitioning first is mandatory, not an optimization. kopia's multi-id
//! delete is **all-or-nothing** (its write session flushes only on success),
//! and ONE absent id aborts the whole call, so an id that is already gone must
//! never reach the bulk argv.
//!
//! Every per-member semantic of the legacy one-at-a-time path is preserved:
//! - A member whose recorded id is absent is already done (the idempotent
//!   "no snapshots matched" path).
//! - The stale-id self-heal (kopia rewrites the manifest id on pin) runs only
//!   behind the same [`anchor_self_heal_allowed`] data-loss gate. It uses the
//!   same [`match_current_manifest`] matcher over complete snapshots, with the
//!   member's OWN recorded id excluded, which is the post-delete view the legacy
//!   path re-listed after deleting it.
//!
//! No kopia, no kube: the IO shell lives in the mover binary.

use std::collections::{BTreeMap, HashMap, HashSet};

use kopiur_api::repository::CatalogVisibility;
use kopiur_kopia::SnapshotListEntry;

pub use outcome::{BatchDeleteResult, DeleteOutcome, MemberResult};

use crate::resolve::match_current_manifest;
use crate::workspec::{SnapshotAnchor, SnapshotDeleteItem};

mod outcome;

/// Whether the stale-id self-heal may re-resolve a live manifest for this
/// anchor — the ONE gate every heal site uses (batch plan, single delete, and
/// all three restore paths). Gated on a PARSEABLE `start_time` alone. Without
/// that disambiguator, [`match_current_manifest`]'s path(+identity)-only
/// fallback can uniquely match a NEWER, unrelated snapshot at the same source
/// path (e.g. the same identity's very next backup): deleting it would destroy
/// data that was never targeted, and restoring it would silently write
/// different data (data-loss fix, adversarial review). An unparseable
/// `start_time` is a CLOSED gate (fail closed): the matcher would ignore it and
/// fall back to path-only matching.
pub fn anchor_self_heal_allowed(anchor: &SnapshotAnchor) -> bool {
    anchor.start_instant().is_some()
}

/// Why the stale-id self-heal did NOT re-resolve a recorded id that kopia no
/// longer has. Its `Display` is the why + fix half of the user-facing message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealRefusal {
    /// The data-safety gate is closed: the anchor has no parseable start time
    /// ([`anchor_self_heal_allowed`]), so a path match could be another snapshot.
    NoStartTime,
    /// The gate was open, but no single live snapshot matched the anchor, so the
    /// snapshot is genuinely gone.
    NoMatch,
    /// [`Self::NoMatch`] through a kopia server, which leaves out of a listing what the
    /// login may not see. So the snapshot may be there.
    NoVisibleMatch,
    /// The gate was open, but the re-resolving `snapshot list` itself failed (the
    /// kopia error text), so nothing is known about the current id.
    ListFailed(String),
}

impl HealRefusal {
    /// The refusal for "nothing in the listing matches", given what a listing shows.
    pub fn no_match(visibility: CatalogVisibility) -> Self {
        match visibility {
            CatalogVisibility::Full => HealRefusal::NoMatch,
            CatalogVisibility::AclScoped => HealRefusal::NoVisibleMatch,
        }
    }
}

impl std::fmt::Display for HealRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HealRefusal::NoStartTime => f.write_str(
                "Its id may have changed (kopia rewrites it on pin, maintenance or migration), \
                 but the restore source carried no start time to re-resolve it safely, so \
                 Kopiur will not risk restoring a different snapshot from the same path",
            )?,
            HealRefusal::NoMatch => f.write_str(
                "It was deleted or expired, or its id changed and no single snapshot with the \
                 recorded source path and start time could be found",
            )?,
            HealRefusal::NoVisibleMatch => f.write_str(
                "It was deleted or expired, its id changed, or the kopia server hides it because \
                 this login lacks an access rule",
            )?,
            HealRefusal::ListFailed(err) => write!(
                f,
                "Its current id could not be re-resolved because listing the repository's \
                 snapshots failed: {err}"
            )?,
        }
        f.write_str(
            ". Fix: create a NEW Restore (it re-resolves the snapshot's current id), restore by \
             the current id (find it with `kubectl kopiur snapshots list`), or restore via \
             fromPolicy/identity with asOf",
        )
    }
}

/// A stale recorded id the plan healed to its live, re-resolved manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealedId {
    /// Index of the member in the batch.
    pub member: usize,
    /// The id the `Snapshot` recorded (rewritten away by a pin).
    pub recorded: String,
    /// The live manifest id re-resolved from the member's anchor.
    pub live: String,
}

/// What one batch Job must delete, decided from a single listing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchDeletePlan {
    /// Distinct manifest ids to delete, in first-seen member order. Every id is
    /// present in the listing the plan was built from.
    pub ids: Vec<String>,
    /// For each id in [`Self::ids`] (same position), the members it serves.
    /// Deduplicated: several `Snapshot` CRs can pin one kopia manifest.
    pub members_of: Vec<Vec<usize>>,
    /// Members the listing does not have. Already done, which is success, when the
    /// listing shows everything. Through a kopia server it may only be hidden.
    pub already_absent: Vec<usize>,
    /// Stale recorded ids healed to a live manifest, for the operator log.
    pub healed: Vec<HealedId>,
    /// Stale recorded ids whose live manifest was left alone because another
    /// `Snapshot` owns it or may own it, for the operator log.
    pub owned_elsewhere: Vec<HealedId>,
}

impl BatchDeletePlan {
    fn target(&mut self, index: &mut HashMap<String, usize>, id: &str, member: usize) {
        let pos = *index.entry(id.to_string()).or_insert_with(|| {
            self.ids.push(id.to_string());
            self.members_of.push(Vec::new());
            self.ids.len() - 1
        });
        let members = &mut self.members_of[pos];
        if members.last() != Some(&member) {
            members.push(member);
        }
    }
}

/// Plan a batch against `listing`, a raw `snapshot list --all --json` that
/// includes incomplete manifests (see
/// [`kopiur_kopia::DirectReadClient::snapshot_list_all_with_incomplete`]). A
/// checkpoint a `Snapshot` points at is still a manifest id to delete. Only the
/// self-heal matcher is restricted to complete snapshots.
pub fn plan_batch_delete(
    items: &[SnapshotDeleteItem],
    listing: &[SnapshotListEntry],
) -> BatchDeletePlan {
    let present: HashSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    let mut by_path: BTreeMap<&str, Vec<SnapshotListEntry>> = BTreeMap::new();
    for e in listing.iter().filter(|e| e.incomplete_reason().is_none()) {
        by_path
            .entry(e.source.path.as_str())
            .or_default()
            .push(e.clone());
    }

    let in_batch: HashSet<&str> = items.iter().map(|i| i.snapshot_id.as_str()).collect();
    let mut plan = BatchDeletePlan::default();
    let mut index = HashMap::new();
    for (member, item) in items.iter().enumerate() {
        let mut targeted = false;
        if present.contains(item.snapshot_id.as_str()) {
            plan.target(&mut index, &item.snapshot_id, member);
            targeted = true;
        }
        if let Some(live) = self_heal_target(item, &by_path) {
            let healed = HealedId {
                member,
                recorded: item.snapshot_id.clone(),
                live,
            };
            if may_be_owned(&healed.live, item, &present, &in_batch) {
                plan.owned_elsewhere.push(healed);
            } else {
                plan.target(&mut index, &healed.live, member);
                plan.healed.push(healed);
                targeted = true;
            }
        }
        if !targeted {
            plan.already_absent.push(member);
        }
    }
    plan
}

/// Whether another `Snapshot` owns `live`, the manifest an outdated id resolved
/// to, or may own it.
///
/// It does if it records that id. It may if ITS id is outdated as well: a pin
/// rewrites the id, and the CR follows only once the pin Job has reported back.
/// Nothing tells whose snapshot it is then, so it stays, unless that other CR is
/// being deleted in this very batch, in which case nobody is left to want it.
fn may_be_owned(
    live: &str,
    item: &SnapshotDeleteItem,
    present: &HashSet<&str>,
    in_batch: &HashSet<&str>,
) -> bool {
    item.owned_elsewhere
        .iter()
        .any(|id| id == live || !(present.contains(id.as_str()) || in_batch.contains(id.as_str())))
}

/// The live manifest a stale recorded id was rewritten to, if the self-heal
/// gate is open and the anchor re-resolves UNIQUELY to a different id. The caller
/// still has to check who owns it ([`SnapshotDeleteItem::owned_elsewhere`]).
fn self_heal_target(
    item: &SnapshotDeleteItem,
    by_path: &BTreeMap<&str, Vec<SnapshotListEntry>>,
) -> Option<String> {
    let anchor = &item.anchor;
    if !anchor_self_heal_allowed(anchor) {
        return None;
    }
    let candidates: Vec<SnapshotListEntry> = by_path
        .get(anchor.source_path.as_str())?
        .iter()
        .filter(|e| e.id != item.snapshot_id)
        .cloned()
        .collect();
    match_current_manifest(
        &candidates,
        &anchor.source_path,
        anchor.start_instant(),
        anchor.identity_filter(),
    )
    .map(|e| e.id.clone())
}

#[cfg(test)]
mod tests;
