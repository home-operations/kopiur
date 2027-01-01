//! Which other `Snapshot`s own the snapshot a delete is about (#935).
//!
//! When a recorded id is gone, the delete Job re-resolves the snapshot by
//! identity and start time, because a pin rewrites the id. That match is right
//! only while one CR describes the snapshot. A replication that re-copied a lost
//! snapshot leaves two: the old CR, whose id is gone, and a new one with the
//! same identity and start time. Healing the old CR's delete would destroy the
//! copy the new CR owns.
//!
//! The controller does not know which recorded ids still exist, so it only names
//! them. The Job, which lists the repository, decides what they mean for the heal
//! (`kopiur_mover::batch_delete`).

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{Origin, Snapshot};
use kube::ResourceExt;

use crate::snapshot::plan::{pruned_by, resolve_origin};

use super::PendingMember;
use super::pending::repo_matches;

/// `(username, hostname, source path)`.
type Identity<'a> = (&'a str, &'a str, &'a str);

/// Fill [`PendingMember::owned_elsewhere`]: the ids that other `Snapshot`s of the
/// repository `key` record for the member's identity and start time. **Pure.**
///
/// `discovered` rows do not count as owners. They only mirror the repository,
/// and one appears for a pin-rewritten id too, where the heal is right.
/// Neither does a row being removed because its snapshot is gone
/// ([`PrunedBy::MissingCopy`]). Everything else does, including a row whose
/// origin this build cannot read.
pub(super) fn note_other_owners(
    members: &mut [PendingMember],
    snapshots: &[Arc<Snapshot>],
    key: &str,
) {
    if members.is_empty() {
        return;
    }
    let mut by_identity: HashMap<Identity<'_>, Vec<(&Snapshot, &str)>> = HashMap::new();
    for snap in snapshots {
        let owns_nothing = matches!(resolve_origin(snap), Some(Origin::Discovered))
            || pruned_by(snap.annotations()) == Some(PrunedBy::MissingCopy);
        if owns_nothing || !repo_matches(snap, key) {
            continue;
        }
        if let Some((identity, id)) = recorded(snap) {
            by_identity.entry(identity).or_default().push((snap, id));
        }
    }
    for m in members {
        // Without a start time there is no heal to restrain.
        let Some(start) = m.anchor.start_instant() else {
            continue;
        };
        let path = m.anchor.source_path.as_str();
        // Same rule as the heal: without an identity it matches on path alone, so
        // any owner of that path and time counts.
        let rows: Vec<&(&Snapshot, &str)> = match m.anchor.identity_filter() {
            Some((user, host)) => by_identity
                .get(&(user, host, path))
                .into_iter()
                .flatten()
                .collect(),
            None => by_identity
                .iter()
                .filter(|((_, _, p), _)| *p == path)
                .flat_map(|(_, rows)| rows)
                .collect(),
        };
        let mut owned: Vec<String> = rows
            .into_iter()
            .filter(|(snap, id)| {
                *id != m.snapshot_id
                    && snap.metadata.uid.as_deref() != Some(m.uid.as_str())
                    && start_of(snap) == Some(start)
            })
            .map(|(_, id)| id.to_string())
            .collect();
        owned.sort();
        owned.dedup();
        m.owned_elsewhere = owned;
    }
}

fn recorded(snap: &Snapshot) -> Option<(Identity<'_>, &str)> {
    let info = snap.status.as_ref()?.snapshot.as_ref()?;
    let identity = (
        info.identity.username.as_str(),
        info.identity.hostname.as_str(),
        info.identity.source_path.as_deref()?,
    );
    Some((identity, info.kopia_snapshot_id.as_str()))
}

fn start_of(snap: &Snapshot) -> Option<DateTime<Utc>> {
    let start = snap.status.as_ref()?.timing.as_ref()?.start_time.as_ref()?;
    DateTime::parse_from_rfc3339(start)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}
