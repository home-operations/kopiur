//! Object-bound series: metrics whose labels name one Kubernetes object, and
//! whose series therefore must live exactly as long as that object does.
//!
//! # The defect class this closes
//!
//! A synchronous OpenTelemetry instrument (`Gauge`, `Counter`) can overwrite a
//! series but never drop one. The Prometheus reader is always cumulative, and
//! the SDK's cumulative collection (`collect_readonly`) re-exports every
//! attribute set it has ever seen. So a sync gauge recorded as
//! `{namespace="apps", name="nas"}` is exported **until the controller
//! restarts**, with its last value, long after `apps/nas` was deleted:
//!
//! * a staleness alert (`time() - kopiur_snapshot_verified_timestamp_seconds > …`)
//!   keeps firing for a policy that no longer exists;
//! * a dashboard keeps showing the size of a repository that is gone;
//! * a counter keyed by a *per-run* object (`kopiur_snapshot_refusals{name=<Snapshot>}`)
//!   grows one series per run for the life of the process, until the SDK's
//!   cardinality limit folds the rest into an overflow series.
//!
//! #172/#175 fixed this for the series that can be *derived* from a reflector
//! store (`observers/`). This module is the fix for the rest: series whose
//! **value** only the reconcile knows (a fold result, a Job's reclaimed bytes,
//! an event count), but whose **lifetime** must still be the object's.
//!
//! # How
//!
//! The reconcile records into a [`BoundGauge`]/[`BoundCounter`] against an
//! [`Owner`] taken from the object it is reconciling (`Owner::of`). The value
//! sits in a map until collection, when an *observable* instrument emits each
//! entry only if its owner — same kind, namespace, name **and UID** — is still
//! in that kind's reflector store, and prunes the rest. So:
//!
//! * deleting the object removes its series at the next scrape;
//! * a same-name recreate (a new UID) does not inherit the old object's value;
//! * a late record from a reconcile that raced the deletion is never exported;
//! * the map is bounded by the live object set, not by history.
//!
//! The identity labels (`namespace`, `name`, and `kind` where a metric spans
//! kinds) are derived from the [`Owner`] by the instrument's [`Identity`], never
//! passed by the caller, so a series' labels cannot disagree with the object it
//! is bound to. The metric name, labels, type and HELP text are unchanged from
//! the sync instruments these replace, so dashboards and alerts keep working.
//!
//! # Rules for new metrics
//!
//! A metric whose labels identify one object goes through this module (when the
//! reconcile owns the value) or `observers/` (when the store does). `cargo
//! xtask check-metric-lifetimes` enforces it: a sync gauge, or an
//! object-identity label on a sync instrument, outside those two places fails
//! unless `crates/xtask/metric-lifetime-allowlist.yaml` records why it is safe.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use kube::runtime::reflector::{ObjectRef, Store};
use kube::{Resource, ResourceExt};
use opentelemetry::KeyValue;

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule,
};

use super::ResourceStores;

mod instruments;

pub(crate) use instruments::{BoundCounter, BoundGauge, Registry};

/// The kinds a series can be bound to — exactly the kinds [`ResourceStores`]
/// holds a reflector cache for. Adding a variant fails to compile until
/// `ResourceStores::is_live` says which store answers for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnerKind {
    /// A `Snapshot` (per-run).
    Snapshot,
    /// A `SnapshotPolicy`.
    SnapshotPolicy,
    /// A `SnapshotSchedule`.
    SnapshotSchedule,
    /// A namespaced `Repository`.
    Repository,
    /// A cluster-scoped `ClusterRepository`.
    ClusterRepository,
    /// A `Restore` (per-run).
    Restore,
    /// A `Maintenance`.
    Maintenance,
}

impl OwnerKind {
    /// The `kind` label value, for the metrics that carry one.
    pub fn as_str(self) -> &'static str {
        match self {
            OwnerKind::Snapshot => "Snapshot",
            OwnerKind::SnapshotPolicy => "SnapshotPolicy",
            OwnerKind::SnapshotSchedule => "SnapshotSchedule",
            OwnerKind::Repository => "Repository",
            OwnerKind::ClusterRepository => "ClusterRepository",
            OwnerKind::Restore => "Restore",
            OwnerKind::Maintenance => "Maintenance",
        }
    }
}

/// A CRD a series can be bound to. Implemented only for the kinds
/// [`ResourceStores`] watches, so `Owner::of` cannot name an object whose
/// liveness nothing can answer.
pub trait Owned: Resource<DynamicType = ()> {
    /// Which store answers for this kind.
    const OWNER_KIND: OwnerKind;
}

macro_rules! owned {
    ($($ty:ident),* $(,)?) => {
        $(impl Owned for $ty {
            const OWNER_KIND: OwnerKind = OwnerKind::$ty;
        })*
    };
}
owned!(
    Snapshot,
    SnapshotPolicy,
    SnapshotSchedule,
    Repository,
    ClusterRepository,
    Restore,
    Maintenance,
);

/// One object, by kind, namespace, name and UID. The UID is what keeps a
/// same-name recreate from inheriting the deleted object's series.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Owner {
    kind: OwnerKind,
    /// `None` for a cluster-scoped object.
    namespace: Option<String>,
    name: String,
    /// Empty only for an object that was never persisted (a test fixture);
    /// it then matches a store entry that has no UID either.
    uid: String,
}

impl Owner {
    /// The owner of a series recorded while reconciling `obj`.
    pub(crate) fn of<K: Owned>(obj: &K) -> Self {
        Owner {
            kind: K::OWNER_KIND,
            namespace: obj.namespace(),
            name: obj.name_any(),
            uid: obj.uid().unwrap_or_default(),
        }
    }

    /// The `namespace` label: the object's namespace, or `""` for a
    /// cluster-scoped one (the convention every kopiur metric already uses).
    fn namespace_label(&self) -> &str {
        self.namespace.as_deref().unwrap_or_default()
    }
}

/// Which identity labels an instrument derives from its [`Owner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Identity {
    /// `{namespace, name}`.
    NamespaceName,
    /// `{namespace, policy}` — a `SnapshotPolicy`'s series, named by the label
    /// the per-policy family already uses.
    NamespacePolicy,
    /// `{kind, namespace, name}` — for a metric recorded for more than one
    /// kind (`Repository` and `ClusterRepository`).
    KindNamespaceName,
}

impl Identity {
    fn labels(self, owner: &Owner) -> Vec<KeyValue> {
        let ns = KeyValue::new("namespace", owner.namespace_label().to_string());
        match self {
            Identity::NamespaceName => vec![ns, KeyValue::new("name", owner.name.clone())],
            Identity::NamespacePolicy => vec![ns, KeyValue::new("policy", owner.name.clone())],
            Identity::KindNamespaceName => vec![
                KeyValue::new("kind", owner.kind.as_str()),
                ns,
                KeyValue::new("name", owner.name.clone()),
            ],
        }
    }
}

impl ResourceStores {
    /// Whether `owner` — the same object, by UID — is in its kind's store.
    ///
    /// Exhaustive over [`OwnerKind`]: a new bindable kind cannot compile until
    /// it names the store that answers for it.
    pub(crate) fn is_live(&self, owner: &Owner) -> bool {
        match owner.kind {
            OwnerKind::Snapshot => same_object(&self.snapshots, owner),
            OwnerKind::SnapshotPolicy => same_object(&self.policies, owner),
            OwnerKind::SnapshotSchedule => same_object(&self.schedules, owner),
            OwnerKind::Repository => same_object(&self.repositories, owner),
            OwnerKind::ClusterRepository => same_object(&self.cluster_repositories, owner),
            OwnerKind::Restore => same_object(&self.restores, owner),
            OwnerKind::Maintenance => same_object(&self.maintenances, owner),
        }
    }
}

/// Whether `store` holds `owner`'s object with `owner`'s UID.
fn same_object<K>(store: &Store<K>, owner: &Owner) -> bool
where
    K: Resource<DynamicType = ()> + Clone + 'static,
{
    let mut key = ObjectRef::<K>::new(&owner.name);
    if let Some(ns) = owner.namespace.as_deref() {
        key = key.within(ns);
    }
    store
        .get(&key)
        .is_some_and(|live| live.meta().uid.as_deref().unwrap_or_default() == owner.uid)
}

/// The non-identity labels of one series (`reason`, `outcome`, …): closed sets
/// at every call site, so they cannot grow cardinality.
pub(crate) type Extra = Vec<(&'static str, String)>;

/// The values one bound instrument has recorded, by owner and extra labels.
type Points<T> = HashMap<(Owner, Extra), T>;

/// The shared state of one bound instrument: its recorded points, plus the
/// stores that decide which are live once the observers are registered.
struct Series<T> {
    points: Mutex<Points<T>>,
    /// Set once by registration. Before that nothing is exported (there is no
    /// instrument yet) and nothing is pruned.
    live: OnceLock<Arc<ResourceStores>>,
    /// Map size after the last prune; a record that doubles it prunes again,
    /// so the map stays bounded even when nothing scrapes `/metrics`.
    pruned_len: Mutex<usize>,
}

impl<T: Copy> Series<T> {
    fn new() -> Self {
        Series {
            points: Mutex::new(HashMap::new()),
            live: OnceLock::new(),
            pruned_len: Mutex::new(0),
        }
    }

    /// Lock the points, recovering from poison: the map holds plain numbers
    /// with no invariant to break, and losing a metric family for the rest of
    /// the process would be worse than carrying on.
    fn lock(&self) -> MutexGuard<'_, Points<T>> {
        self.points.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Apply `f` to the point for `(owner, extra)`, starting from `init`.
    fn upsert(&self, owner: Owner, extra: Extra, init: T, f: impl FnOnce(&mut T)) {
        let mut points = self.lock();
        f(points.entry((owner, extra)).or_insert(init));
        let mut pruned_len = self.pruned_len.lock().unwrap_or_else(|p| p.into_inner());
        if points.len() > (*pruned_len).max(64) * 2
            && let Some(live) = self.live.get()
        {
            points.retain(|(owner, _), _| live.is_live(owner));
            *pruned_len = points.len();
        }
    }

    /// Prune points whose owner is gone and return the rest, labelled.
    ///
    /// The lock is taken BEFORE the stores are read. The reflector writes an
    /// object into its store before it can trigger the reconcile that records
    /// for it, so every point already in the map has its object in a store
    /// read taken after the lock, and a point recorded after the lock waits
    /// for this prune. Reading the store first would let a record land between
    /// the two and be pruned against the older view, hiding a live object's
    /// series until its next record.
    fn live_points(&self, live: &ResourceStores, identity: Identity) -> Vec<(Vec<KeyValue>, T)> {
        let mut points = self.lock();
        points.retain(|(owner, _), _| live.is_live(owner));
        *self.pruned_len.lock().unwrap_or_else(|p| p.into_inner()) = points.len();
        points
            .iter()
            .map(|((owner, extra), v)| {
                let mut attrs = identity.labels(owner);
                attrs.extend(extra.iter().map(|(k, v)| KeyValue::new(*k, v.clone())));
                (attrs, *v)
            })
            .collect()
    }
}
