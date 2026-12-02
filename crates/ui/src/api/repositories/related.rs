//! The objects around one repository: the policies writing into it, the
//! schedules firing them, replications in and out, and its maintenance.

use std::sync::Arc;

use kopiur_api::common::{RepositoryKind, repo_key};
use kopiur_api::{
    Maintenance, RepositoryReplication, SnapshotPolicy, SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::views::{PolicyRef, ReplicationKind, ReplicationRef, ScheduleRow};

use crate::api::covering_maintenances;
use crate::api::policies::writes_into;
use crate::api::schedules::{fires_policy, schedule_row};

/// **Pure.** The policies whose repository set contains `key`.
///
/// The predicate itself is [`writes_into`], next to the policy views: it is the
/// same question that screen asks, and it was inlined here as a second copy.
pub(super) fn policies_writing_into(policies: &[Arc<SnapshotPolicy>], key: &str) -> Vec<PolicyRef> {
    policies
        .iter()
        .filter(|p| writes_into(p, key))
        .map(|p| PolicyRef {
            namespace: p.metadata.namespace.clone().unwrap_or_default(),
            name: p.metadata.name.clone().unwrap_or_default(),
        })
        .collect()
}

/// **Pure.** The schedules that fire any of `writing`, as rows, sorted.
///
/// [`fires_policy`] is the schedule screen's own predicate (a `policyRef` by
/// name in the schedule's namespace, a `policySelector` with the operator's
/// matcher), so this lane can never disagree with what the operator fires.
pub(super) fn schedules_firing(
    schedules: &[Arc<SnapshotSchedule>],
    writing: &[&Arc<SnapshotPolicy>],
) -> Vec<ScheduleRow> {
    let mut rows: Vec<ScheduleRow> = schedules
        .iter()
        .filter(|s| writing.iter().any(|p| fires_policy(s, p)))
        .map(|s| schedule_row(s))
        .collect();
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    rows
}

/// **Pure.** The replications that *read* from `key` — both kinds, since
/// a repository is equally drained by a snapshot copy and by a blob sync.
pub(super) fn replications_from(
    snapshot: &[Arc<SnapshotReplication>],
    repository: &[Arc<RepositoryReplication>],
    key: &str,
) -> Vec<ReplicationRef> {
    let from_snapshot = snapshot.iter().filter_map(|r| {
        let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
        (repo_key(&r.spec.source_ref, &owner_ns) == key).then(|| ReplicationRef {
            kind: ReplicationKind::SnapshotReplication,
            name: r.metadata.name.clone().unwrap_or_default(),
            namespace: owner_ns,
        })
    });
    let from_repository = repository.iter().filter_map(|r| {
        let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
        (repo_key(&r.spec.source_ref, &owner_ns) == key).then(|| ReplicationRef {
            kind: ReplicationKind::RepositoryReplication,
            name: r.metadata.name.clone().unwrap_or_default(),
            namespace: owner_ns,
        })
    });
    from_snapshot.chain(from_repository).collect()
}

/// **Pure.** The replications that *write into* `key`.
///
/// Only `SnapshotReplication` can: a `RepositoryReplication` writes to a bare
/// backend, which is not a repository CR and therefore not something that can
/// name this one as a destination.
pub(super) fn replications_into(
    snapshot: &[Arc<SnapshotReplication>],
    key: &str,
) -> Vec<ReplicationRef> {
    snapshot
        .iter()
        .filter_map(|r| {
            let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
            (repo_key(&r.spec.destination_ref, &owner_ns) == key).then(|| ReplicationRef {
                kind: ReplicationKind::SnapshotReplication,
                name: r.metadata.name.clone().unwrap_or_default(),
                namespace: owner_ns,
            })
        })
        .collect()
}

/// **Pure.** The `Maintenance` governing this repository, managed or foreign.
///
/// Resolved by [`covering_maintenances`], shared with the fleet graph, so the
/// two never disagree about which Maintenance governs a repository.
pub(super) fn covering_maintenance(
    maintenances: &[Arc<Maintenance>],
    kind: RepositoryKind,
    name: &str,
    namespace: Option<&str>,
) -> Option<Arc<Maintenance>> {
    covering_maintenances(maintenances, kind, name, namespace)
        .next()
        .cloned()
}
