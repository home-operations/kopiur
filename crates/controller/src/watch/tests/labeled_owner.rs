//! #887: a label that carries an owner's NAME is one-way past 63 characters
//! (`label_value` hashes it). Mappers resolve it against the owner store.

use super::*;
use kube::runtime::reflector::store;
use kube::runtime::watcher::Event;

fn cluster_repo(name: &str, uid: &str) -> ClusterRepository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name, "uid": uid },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw", "namespace": "kopiur-system" } },
            "allowedNamespaces": { "all": true },
        },
    }))
    .expect("ClusterRepository fixture")
}

fn server_child(labels: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    labels
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn a_server_child_of_a_long_cluster_repository_maps_back_to_it() {
    let long = "c".repeat(100);
    let (reader, mut writer) = store::<ClusterRepository>();
    writer.apply_watcher_event(&Event::Apply(cluster_repo(&long, "uid-long")));
    writer.apply_watcher_event(&Event::Apply(cluster_repo("nas", "uid-nas")));

    let hashed = kopiur_api::naming::label_value(&long);
    let labels = server_child(&[(crate::consts::CLUSTER_REPOSITORY_LABEL, &hashed)]);
    let mapped = server_child_to_cluster_repository(&reader, &labels).expect("maps");
    assert_eq!(mapped.name, long);

    // A short name is the label value itself, with or without a store hit.
    let labels = server_child(&[(crate::consts::CLUSTER_REPOSITORY_LABEL, "nas")]);
    assert_eq!(
        server_child_to_cluster_repository(&reader, &labels).map(|r| r.name),
        Some("nas".to_string())
    );
    let (empty, _w) = store::<ClusterRepository>();
    assert_eq!(
        server_child_to_cluster_repository(&empty, &labels).map(|r| r.name),
        Some("nas".to_string()),
        "a cold store still maps a name that fits"
    );
    // No back-reference label → nothing.
    assert!(server_child_to_cluster_repository(&reader, &server_child(&[])).is_none());
}

/// A hashed label that matches no owner (a cold store, or the owner is gone)
/// is NOT enqueued: the hash is not the name of any object. Before, it came
/// back as an `ObjectRef` named by the hash and started a reconcile of a CR
/// that cannot exist.
#[test]
fn an_unresolvable_hashed_label_is_not_enqueued_as_a_name() {
    let hashed = kopiur_api::naming::label_value(&"c".repeat(100));
    let labels = server_child(&[(crate::consts::CLUSTER_REPOSITORY_LABEL, &hashed)]);
    let (cold, _w) = store::<ClusterRepository>();
    assert_eq!(server_child_to_cluster_repository(&cold, &labels), None);

    let (reader, mut writer) = store::<ClusterRepository>();
    writer.apply_watcher_event(&Event::Apply(cluster_repo("nas", "uid-nas")));
    assert_eq!(server_child_to_cluster_repository(&reader, &labels), None);
}

/// A CR may itself be named in the hashed shape (63 characters ending in
/// `-<16 hex>`). Its label value is its name verbatim, and it maps to itself.
#[test]
fn a_cr_named_in_the_hashed_shape_maps_to_itself() {
    let name = kopiur_api::naming::label_value(&"c".repeat(100));
    let (reader, mut writer) = store::<ClusterRepository>();
    writer.apply_watcher_event(&Event::Apply(cluster_repo(&name, "uid")));
    let labels = server_child(&[(crate::consts::CLUSTER_REPOSITORY_LABEL, &name)]);
    assert_eq!(
        server_child_to_cluster_repository(&reader, &labels).map(|r| r.name),
        Some(name)
    );
}
