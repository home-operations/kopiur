//! Keep the stale-id self-heal away from a snapshot another `Snapshot` owns
//! (#935).
//!
//! When a recorded id is gone, the delete Job re-resolves the snapshot by
//! identity and start time, because a pin rewrites the id. That match is right
//! only while one CR describes the snapshot. A replication that re-copied a lost
//! snapshot leaves two: the old CR, whose id is gone, and a new one with the
//! same identity and start time. Healing the old CR's delete would destroy the
//! copy the new CR owns.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kopiur_api::{Origin, Snapshot};

use crate::snapshot::plan::resolve_origin;

use super::PendingMember;
use super::pending::repo_matches;

/// `(username, hostname, source path)`.
type Identity<'a> = (&'a str, &'a str, &'a str);

/// Turn off the self-heal for every member whose snapshot, matched the way the
/// heal matches it, is recorded under a different id by another `Snapshot` of
/// the repository `key`. **Pure.** Those members delete only their own id.
///
/// `discovered` rows do not count as owners. They only mirror the repository,
/// and one appears for a pin-rewritten id too, where the heal is right.
/// Everything else does, including a row whose origin this build cannot read.
pub(super) fn close_heal_on_owned(
    members: &mut [PendingMember],
    snapshots: &[Arc<Snapshot>],
    key: &str,
) {
    if members.is_empty() {
        return;
    }
    let mut by_identity: HashMap<Identity<'_>, Vec<(&Snapshot, &str)>> = HashMap::new();
    for snap in snapshots {
        if matches!(resolve_origin(snap), Some(Origin::Discovered)) || !repo_matches(snap, key) {
            continue;
        }
        if let Some((identity, id)) = recorded(snap) {
            by_identity.entry(identity).or_default().push((snap, id));
        }
    }
    for m in members {
        let Some(start) = m.anchor.start_instant() else {
            continue;
        };
        let owns = |(snap, id): &&(&Snapshot, &str)| {
            *id != m.snapshot_id
                && snap.metadata.uid.as_deref() != Some(m.uid.as_str())
                && start_of(snap) == Some(start)
        };
        // Same rule as the heal: without an identity it matches on path alone, so
        // any owner of that path and time counts.
        let path = m.anchor.source_path.as_str();
        let owned_elsewhere = match m.anchor.identity_filter() {
            Some((user, host)) => by_identity
                .get(&(user, host, path))
                .is_some_and(|rows| rows.iter().any(|r| owns(&r))),
            None => by_identity
                .iter()
                .filter(|((_, _, p), _)| *p == path)
                .any(|(_, rows)| rows.iter().any(|r| owns(&r))),
        };
        if owned_elsewhere {
            tracing::debug!(
                namespace = %m.namespace,
                name = %m.name,
                "another Snapshot owns the snapshot this id may have changed to; deleting only \
                 the recorded id"
            );
            m.anchor.start_time = None;
        }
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
