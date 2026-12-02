//! Repository → consumers (policies, restores, maintenances, replications,
//! schedules), PVC → populator restores, and SnapshotPolicy → Snapshots /
//! SnapshotSchedules.

use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::ResourceExt;
use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, Restore, Snapshot,
    SnapshotPolicy, SnapshotSchedule,
};

use crate::snapshot_schedule::policy_matches_selector;

use super::predicates::*;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

// --- M3: repository -> consumers --------------------------------------------

/// SnapshotPolicies ANY of whose repository refs (`spec.repository` /
/// `spec.repositories`) target the changed `Repository` — the tolerant any-of
/// predicate a watch mapper needs (it must never error on a malformed CR).
pub fn repository_to_policies(
    store: &Store<SnapshotPolicy>,
    repo: &Repository,
) -> Vec<ObjectRef<SnapshotPolicy>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |c: &SnapshotPolicy| {
        kopiur_api::repository_refs(&c.spec)
            .any(|r| ref_targets_repository(r, c.namespace().as_deref(), &ns, &name))
    })
}

/// SnapshotPolicies ANY of whose repository refs target the changed
/// `ClusterRepository` (any-of for the same reason as
/// [`repository_to_policies`]).
pub fn cluster_repository_to_policies(
    store: &Store<SnapshotPolicy>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<SnapshotPolicy>> {
    let name = repo.name_any();
    select(store, |c: &SnapshotPolicy| {
        kopiur_api::repository_refs(&c.spec).any(|r| ref_targets_cluster(r, &name))
    })
}

/// Restores whose `spec.repository` targets the changed `Repository`.
pub fn repository_to_restores(
    store: &Store<Restore>,
    repo: &Repository,
) -> Vec<ObjectRef<Restore>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |c: &Restore| {
        c.spec
            .repository
            .as_ref()
            .is_some_and(|r| ref_targets_repository(r, c.namespace().as_deref(), &ns, &name))
    })
}

/// Restores whose `spec.repository` targets the changed `ClusterRepository`.
pub fn cluster_repository_to_restores(
    store: &Store<Restore>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<Restore>> {
    let name = repo.name_any();
    select(store, |c: &Restore| {
        c.spec
            .repository
            .as_ref()
            .is_some_and(|r| ref_targets_cluster(r, &name))
    })
}

/// Populator `Restore`s claimed by the changed `PersistentVolumeClaim` via
/// `spec.dataSourceRef`. The claim and the Restore it names share a namespace, so a
/// change to the claim re-enqueues the Restore to advance the handshake (ADR-0005 §9).
pub fn pvc_to_restores(
    store: &Store<Restore>,
    pvc: &PersistentVolumeClaim,
) -> Vec<ObjectRef<Restore>> {
    let (Some(pvc_ns), Some(dsr)) = (
        pvc.namespace(),
        pvc.spec.as_ref().and_then(|s| s.data_source_ref.as_ref()),
    ) else {
        return Vec::new();
    };
    if dsr.kind != "Restore" || dsr.api_group.as_deref() != Some("kopiur.home-operations.com") {
        return Vec::new();
    }
    let target = dsr.name.clone();
    select(store, |r: &Restore| {
        r.namespace().as_deref() == Some(pvc_ns.as_str()) && r.name_any() == target
    })
}

/// Maintenances whose `spec.repository` targets the changed `Repository`.
pub fn repository_to_maintenances(
    store: &Store<Maintenance>,
    repo: &Repository,
) -> Vec<ObjectRef<Maintenance>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |c: &Maintenance| {
        ref_targets_repository(&c.spec.repository, c.namespace().as_deref(), &ns, &name)
    })
}

/// Maintenances whose `spec.repository` targets the changed `ClusterRepository`.
pub fn cluster_repository_to_maintenances(
    store: &Store<Maintenance>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<Maintenance>> {
    let name = repo.name_any();
    select(store, |c: &Maintenance| {
        ref_targets_cluster(&c.spec.repository, &name)
    })
}

/// RepositoryReplications whose `spec.sourceRef` targets the changed `Repository`.
pub fn repository_to_replications(
    store: &Store<RepositoryReplication>,
    repo: &Repository,
) -> Vec<ObjectRef<RepositoryReplication>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |c: &RepositoryReplication| {
        ref_targets_repository(&c.spec.source_ref, c.namespace().as_deref(), &ns, &name)
    })
}

/// RepositoryReplications whose `spec.sourceRef` targets the changed `ClusterRepository`.
pub fn cluster_repository_to_replications(
    store: &Store<RepositoryReplication>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<RepositoryReplication>> {
    let name = repo.name_any();
    select(store, |c: &RepositoryReplication| {
        ref_targets_cluster(&c.spec.source_ref, &name)
    })
}

/// SnapshotSchedules potentially affected by a change to the namespaced
/// `Repository` — for the `scheduleDefaults.timezone` a schedule inherits when it
/// sets no `spec.schedule.timezone` (GitHub #174 item 3).
///
/// **Namespace-broadcast (deliberate simplification).** A schedule inherits from
/// its *target policy's* repository, not from a repository it references directly,
/// so the precise set is `repo → policies referencing it → schedules targeting
/// those policies`. That two-hop join needs a `SnapshotPolicy` reflector cache in
/// the schedule controller, which it does not have (and the brief says not to add a
/// full cache without need). Since a schedule's selector policies and its
/// same-namespace `policyRef` policies (and thus their repositories) live in the
/// schedule's own namespace, we enqueue every schedule in the changed repository's
/// namespace. Schedules are few and slot computation is idempotent, so a spurious
/// reconcile is cheap; the only miss is a schedule whose `policyRef` crosses into
/// another namespace to a policy backed by this repo — that rare case is still
/// covered by the schedule's own periodic requeue and by pin invalidation on the
/// next natural pin.
pub fn repository_to_schedules(
    store: &Store<SnapshotSchedule>,
    repo: &Repository,
) -> Vec<ObjectRef<SnapshotSchedule>> {
    let Some(ns) = repo.namespace() else {
        return Vec::new();
    };
    select(store, |s: &SnapshotSchedule| {
        s.namespace().as_deref() == Some(ns.as_str())
    })
}

/// SnapshotSchedules potentially affected by a change to the cluster-scoped
/// `ClusterRepository`'s `scheduleDefaults.timezone`. A `ClusterRepository` can be
/// referenced from any namespace, so — unlike the namespaced case above — the
/// affected namespaces are unbounded; enqueue every schedule cluster-wide. Same
/// cost/idempotence rationale: schedules are few, slot logic is idempotent, and
/// the effective-timezone resolution short-circuits for any schedule that sets its
/// own `spec.schedule.timezone`.
pub fn cluster_repository_to_schedules(
    store: &Store<SnapshotSchedule>,
    _repo: &ClusterRepository,
) -> Vec<ObjectRef<SnapshotSchedule>> {
    select(store, |_s: &SnapshotSchedule| true)
}

// --- M3: SnapshotPolicy -> Snapshot / SnapshotSchedule ----------------------

/// Snapshots whose `spec.policyRef` targets the changed `SnapshotPolicy`.
pub fn policy_to_snapshots(
    store: &Store<Snapshot>,
    policy: &SnapshotPolicy,
) -> Vec<ObjectRef<Snapshot>> {
    let (Some(ns), name) = (policy.namespace(), policy.name_any()) else {
        return Vec::new();
    };
    select(store, |s: &Snapshot| {
        s.spec
            .policy_ref
            .as_ref()
            .is_some_and(|r| ref_targets_policy(r, s.namespace().as_deref(), &ns, &name))
    })
}

/// SnapshotSchedules that select the changed `SnapshotPolicy` — by `policyRef`
/// (single) or by `policySelector` (fan-out; same-namespace label match, reusing
/// [`policy_matches_selector`]).
pub fn policy_to_schedules(
    store: &Store<SnapshotSchedule>,
    policy: &SnapshotPolicy,
) -> Vec<ObjectRef<SnapshotSchedule>> {
    let (Some(ns), name) = (policy.namespace(), policy.name_any()) else {
        return Vec::new();
    };
    let labels = policy.labels().clone();
    select(store, |sched: &SnapshotSchedule| {
        let sched_ns = sched.namespace();
        if let Some(r) = sched.spec.policy_ref.as_ref()
            && ref_targets_policy(r, sched_ns.as_deref(), &ns, &name)
        {
            return true;
        }
        // A selector only matches policies in the schedule's own namespace.
        sched.spec.policy_selector.as_ref().is_some_and(|sel| {
            sched_ns.as_deref() == Some(ns.as_str()) && policy_matches_selector(&labels, sel)
        })
    })
}
