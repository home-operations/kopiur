//! Repository → DELETING Snapshots (mass-deletion ack drain), repository →
//! PENDING Snapshots (readiness-gate resume), and Namespace → not-yet-launched
//! Snapshots / Restores (privileged-mover opt-in delivery).

use k8s_openapi::api::core::v1::Namespace;
use kube::ResourceExt;
use kube::core::PartialObjectMeta;
use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::common::RepositoryKind;
use kopiur_api::{ClusterRepository, Repository, Restore, Snapshot};

use super::predicates::*;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

// --- M4: repository -> DELETING Snapshots (mass-deletion ack drain) ----------

/// Whether a `Snapshot` is terminating with our cleanup finalizer still present —
/// the set the mass-deletion ack must re-evaluate when a repository's
/// `allow-mass-deletion` annotation (or `deletionProtection`) changes.
pub(super) fn snapshot_awaiting_deletion(s: &Snapshot) -> bool {
    s.metadata.deletion_timestamp.is_some()
        && s.finalizers()
            .iter()
            .any(|f| f == crate::consts::SNAPSHOT_CLEANUP_FINALIZER)
}

/// Whether a deleting `Snapshot`'s `status.resolved.repository` pin targets the
/// namespaced `Repository` `(repo_ns, repo_name)`. An UNPINNED Snapshot (pre-#255)
/// matches EVERY repository — included conservatively: re-reconciling it is cheap
/// and its finalizer simply re-evaluates (a no-op if it doesn't resolve here).
pub(super) fn deleting_snapshot_targets_repository(
    s: &Snapshot,
    repo_ns: &str,
    repo_name: &str,
) -> bool {
    match s
        .status
        .as_ref()
        .and_then(|st| st.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    {
        Some(pin) => {
            matches!(pin.kind, RepositoryKind::Repository)
                && pin.name == repo_name
                && pin.namespace.as_deref() == Some(repo_ns)
        }
        None => true,
    }
}

/// As [`deleting_snapshot_targets_repository`] but for a `ClusterRepository` pin
/// (matched by name; namespace is meaningless). Unpinned ⇒ included.
fn deleting_snapshot_targets_cluster(s: &Snapshot, name: &str) -> bool {
    match s
        .status
        .as_ref()
        .and_then(|st| st.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    {
        Some(pin) => matches!(pin.kind, RepositoryKind::ClusterRepository) && pin.name == name,
        None => true,
    }
}

/// DELETING Snapshots resolving to the changed namespaced `Repository`, so an
/// `allow-mass-deletion` ack (or `deletionProtection` edit) re-reconciles the
/// held Snapshots at once to drain them, instead of waiting out their long `Held`
/// requeue. Matched by the `status.resolved.repository` pin; unpinned deleting
/// Snapshots are included (conservative — the finalizer no-ops if it doesn't
/// actually target this repo).
pub fn repository_to_deleting_snapshots(
    store: &Store<Snapshot>,
    repo: &Repository,
) -> Vec<ObjectRef<Snapshot>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |s: &Snapshot| {
        snapshot_awaiting_deletion(s) && deleting_snapshot_targets_repository(s, &ns, &name)
    })
}

/// DELETING Snapshots resolving to the changed `ClusterRepository` (same ack-drain
/// contract as [`repository_to_deleting_snapshots`]).
pub fn cluster_repository_to_deleting_snapshots(
    store: &Store<Snapshot>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<Snapshot>> {
    let name = repo.name_any();
    select(store, |s: &Snapshot| {
        snapshot_awaiting_deletion(s) && deleting_snapshot_targets_cluster(s, &name)
    })
}

// --- M5 (#345): repository -> PENDING Snapshots (readiness-gate resume) ------

/// Whether a `Snapshot` is parked BEFORE its mover Job launched — the set the
/// repository-readiness gate (`io::repository_ready`, snapshot reconciler) can be
/// holding, which must re-reconcile promptly when its repository recovers instead
/// of waiting out the gate's 15s requeue. Phase `Pending` (or none at all: freshly
/// created), and not deleting (a terminating Snapshot is the ack-drain mappers'
/// business). Exhaustive over [`kopiur_api::snapshot::SnapshotPhase`], so a new
/// phase must decide its membership here before it compiles.
pub(super) fn snapshot_awaiting_launch(s: &Snapshot) -> bool {
    use kopiur_api::snapshot::SnapshotPhase;
    if s.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
        // Not knowably pre-launch: this mapper only exists to speed up a resume,
        // and a spurious enqueue on a phase we cannot read is churn with no
        // corresponding gate to release.
        Some(SnapshotPhase::Unknown(_)) => false,
    }
}

/// [`snapshot_awaiting_launch`] scoped to one namespace — the per-object predicate
/// behind [`repository_to_pending_snapshots`], split out so the matching is
/// unit-testable without a reflector store.
pub(super) fn pending_snapshot_in_namespace(s: &Snapshot, ns: &str) -> bool {
    snapshot_awaiting_launch(s) && s.namespace().as_deref() == Some(ns)
}

/// PENDING (not-yet-launched) Snapshots potentially gated on the changed namespaced
/// `Repository`, so a repository flipping back to `Ready` resumes them at once
/// instead of on their 15s requeue.
///
/// **Namespace-broadcast (deliberate — precise matching is impossible here).** A
/// gated Snapshot carries NO repository reference of any kind: its spec has only
/// `policyRef` (the repository comes from the policy's `spec.repository`, a
/// two-hop join needing a `SnapshotPolicy` reflector this mapper does not have —
/// same constraint [`repository_to_schedules`] documents), and
/// `status.resolved.repository` is pinned only at mover-Job launch — which is
/// exactly what the readiness gate prevented. Discovered Snapshots do carry a
/// repository ownerRef, but they are never pre-launch (`Discovered` phase) and are
/// excluded by the pending filter anyway. So, mirroring the schedule mapper:
/// policies (and thus their namespace-defaulted repositories) live in the
/// Snapshot's own namespace by construction, so enqueue every pre-launch Snapshot
/// in the changed repository's namespace. Pending Snapshots are few and transient,
/// and a spurious reconcile is one repository GET + a byte-stable no-op patch; the
/// only miss is a policy whose repository ref crosses namespaces, still covered by
/// the gate's own 15s requeue.
pub fn repository_to_pending_snapshots(
    store: &Store<Snapshot>,
    repo: &Repository,
) -> Vec<ObjectRef<Snapshot>> {
    let Some(ns) = repo.namespace() else {
        return Vec::new();
    };
    select(store, |s: &Snapshot| pending_snapshot_in_namespace(s, &ns))
}

/// PENDING Snapshots potentially gated on the changed `ClusterRepository`. A
/// `ClusterRepository` can be referenced from any namespace, so — as with
/// [`cluster_repository_to_schedules`] — the affected namespaces are unbounded and
/// every pre-launch Snapshot cluster-wide is enqueued (same cost/idempotence
/// rationale as [`repository_to_pending_snapshots`]).
pub fn cluster_repository_to_pending_snapshots(
    store: &Store<Snapshot>,
    _repo: &ClusterRepository,
) -> Vec<ObjectRef<Snapshot>> {
    select(store, snapshot_awaiting_launch)
}

// --- Namespace -> not-yet-launched Snapshot / Restore ------------------------
//
// A Namespace event (the `kopiur.home-operations.com/privileged-movers` opt-in
// landing) re-enqueues every NOT-YET-LAUNCHED Snapshot/Restore in it. The filter
// is deliberately the object's PHASE, not its `MoverPermitted=False` condition:
// that condition is the controller's OWN echo, and when the Namespace event beats
// the reflector's ingestion of it the blocked object read as unblocked and the
// wake-up was dropped — recovery then waited out the 300s structural backoff
// (#194). Phase-based selection still excludes Running/terminal/Discovered, so the
// hundreds of retained GFS Snapshots in a namespace are never enqueued; a spurious
// reconcile of an unblocked pending object is idempotent.

/// Whether a `Restore` has not launched its mover Job yet — the only Restores a
/// privileged-movers opt-in can unblock. `None`/`Pending`/`Resolving` are
/// pre-launch; `Restoring` has a Job, `Completed`/`Failed` are terminal, and an
/// unrecognized phase is not knowably pre-launch. Not deleting, as for
/// [`snapshot_awaiting_launch`]. Exhaustive over
/// [`kopiur_api::restore::RestorePhase`], so a new phase must decide here.
pub(super) fn restore_awaiting_launch(r: &Restore) -> bool {
    use kopiur_api::restore::RestorePhase;
    if r.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match r.status.as_ref().and_then(|st| st.phase.as_ref()) {
        None | Some(RestorePhase::Pending | RestorePhase::Resolving) => true,
        Some(
            RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Failed
            | RestorePhase::Unknown(_),
        ) => false,
    }
}

/// Not-yet-launched Snapshots in the changed `Namespace` — the set a
/// privileged-movers opt-in can unblock. Re-enqueued so the annotation takes
/// effect the moment an admin adds it; the blocked CR's own requeue is only a slow
/// watch-desync backstop (`Error::BlockedOnGrant`).
pub fn namespace_to_snapshots(
    store: &Store<Snapshot>,
    namespace: &PartialObjectMeta<Namespace>,
) -> Vec<ObjectRef<Snapshot>> {
    let ns = namespace.name_any();
    select(store, |s: &Snapshot| pending_snapshot_in_namespace(s, &ns))
}

/// Not-yet-launched Restores in the changed `Namespace` (same contract as
/// [`namespace_to_snapshots`]).
pub fn namespace_to_restores(
    store: &Store<Restore>,
    namespace: &PartialObjectMeta<Namespace>,
) -> Vec<ObjectRef<Restore>> {
    let ns = namespace.name_any();
    select(store, |r: &Restore| {
        restore_awaiting_launch(r) && r.namespace().as_deref() == Some(ns.as_str())
    })
}
