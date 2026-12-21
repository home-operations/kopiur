//! Map a label that carries an owner CR's NAME back to that owner (#887).
//!
//! Every such label is written as [`kopiur_api::naming::label_value`]: the
//! name itself when it fits 63 characters, a stable one-way hash past that. A
//! mapper that read the value straight back as a name would enqueue an owner
//! that does not exist for every long-named CR, and the prompt re-reconcile
//! the watch exists for would silently never happen. These resolve the value
//! against the owner kind's reflector store instead.

use kube::ResourceExt;
use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::{ClusterRepository, SnapshotPolicy};

/// The owner in `namespace` whose [`kopiur_api::naming::label_value`] is
/// `value`, or `None` when the value cannot be resolved to one.
///
/// 1. A CR NAMED `value` wins: the value of every name that fits is the name,
///    so this is the common case and costs one map lookup.
/// 2. A value WITHOUT the hashed shape
///    ([`kopiur_api::naming::has_hashed_label_shape`]) is a name verbatim and
///    nothing else. It is returned even when the store does not hold it yet (a
///    cold store): the enqueue is right, and at worst a no-op for an owner
///    that is gone. The store is never scanned for it.
/// 3. A value WITH the hashed shape that is no CR's name is looked up as a
///    hash: the store is scanned for the long name it stands for. If nothing
///    matches (a cold store, or the owner is gone) the answer is `None`: the
///    hash is not a name, so enqueueing it would only start a reconcile of an
///    object that cannot exist. The periodic requeue covers the cold-store
///    case.
fn labeled_owner<K>(store: &Store<K>, namespace: Option<&str>, value: &str) -> Option<ObjectRef<K>>
where
    K: kube::Resource<DynamicType = ()> + Clone + 'static,
{
    let direct = match namespace {
        Some(ns) => ObjectRef::<K>::new(value).within(ns),
        None => ObjectRef::<K>::new(value),
    };
    if store.get(&direct).is_some() || !kopiur_api::naming::has_hashed_label_shape(value) {
        return Some(direct);
    }
    let resolved = store
        .state()
        .iter()
        .find(|o| {
            o.meta().namespace.as_deref() == namespace
                && kopiur_api::naming::label_value(&o.name_any()) == value
        })
        .map(|o| ObjectRef::from_obj(o.as_ref()));
    if resolved.is_none() {
        tracing::debug!(
            kind = %K::kind(&()),
            namespace = namespace.unwrap_or(""),
            %value,
            "a hashed owner label matches no known owner; not enqueueing it as a name"
        );
    }
    resolved
}

/// The `SnapshotPolicy` (in the Snapshot's namespace) a config-label value
/// names, resolved through the policy store — see [`labeled_owner`].
pub(super) fn policy_for_config_label(
    store: &Store<SnapshotPolicy>,
    namespace: &str,
    value: &str,
) -> Option<ObjectRef<SnapshotPolicy>> {
    labeled_owner(store, Some(namespace), value)
}

/// Map a kopia web-UI server child (Deployment/Service) to its owning
/// `ClusterRepository` via the back-reference label
/// ([`crate::consts::CLUSTER_REPOSITORY_LABEL`]). Cluster-scoped owners can't be
/// ownerReferences of a namespaced child, so `.owns()` won't fire — this label
/// mapping replaces it. Resolved through the store (see [`labeled_owner`]), so
/// a `ClusterRepository` named over 63 characters still maps back to itself.
pub fn server_child_to_cluster_repository(
    store: &Store<ClusterRepository>,
    labels: &std::collections::BTreeMap<String, String>,
) -> Option<ObjectRef<ClusterRepository>> {
    labels
        .get(crate::consts::CLUSTER_REPOSITORY_LABEL)
        .and_then(|value| labeled_owner(store, None, value))
}
