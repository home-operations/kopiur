use super::*;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

#[test]
fn cache_pvc_is_rwo_sized_classed_and_owned() {
    let owner = OwnerReference {
        api_version: crate::consts::API_VERSION.into(),
        kind: "ClusterRepository".into(),
        name: "garage".into(),
        uid: "uid-garage".into(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    };
    let pvc = cache_pvc(
        "kopiur-system",
        "kopiur-cache-snapdel-garage-1a2b3c4d",
        &CachePvcOwner::Reference(owner.clone()),
        "10Gi",
        Some("local-hostpath"),
    );
    assert_eq!(
        pvc.metadata.name.as_deref(),
        Some("kopiur-cache-snapdel-garage-1a2b3c4d")
    );
    assert_eq!(pvc.metadata.namespace.as_deref(), Some("kopiur-system"));
    assert_eq!(pvc.metadata.owner_references, Some(vec![owner]));
    assert_eq!(
        pvc.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("kopiur.home-operations.com/component"))
            .map(String::as_str),
        Some("mover-cache")
    );
    let spec = pvc.spec.unwrap();
    assert_eq!(spec.access_modes, Some(vec!["ReadWriteOnce".to_string()]));
    assert_eq!(spec.storage_class_name.as_deref(), Some("local-hostpath"));
    assert_eq!(
        spec.resources.unwrap().requests.unwrap()["storage"],
        Quantity("10Gi".into())
    );
    // No storageClassName → the cluster default.
    let pvc = cache_pvc(
        "ns",
        "c",
        &CachePvcOwner::Reference(Default::default()),
        "1Gi",
        None,
    );
    assert_eq!(pvc.spec.unwrap().storage_class_name, None);
}

fn central_policy() -> CachePvcOwner {
    CachePvcOwner::Central {
        kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
            repository: "shared".into(),
            source_pvc: None,
        },
        namespace: "billing".into(),
        name: "postgres".into(),
        uid: "uid-policy".into(),
    }
}

/// A central policy's claim lives in another namespace than the policy, so
/// an owner reference would have the garbage collector delete it at once.
#[test]
fn a_central_policys_cache_pvc_carries_its_uid_label_and_no_owner_reference() {
    let pvc = cache_pvc("kopiur-system", "c", &central_policy(), "5Gi", None);
    assert_eq!(pvc.metadata.owner_references, None);
    let labels = pvc.metadata.labels.as_ref().unwrap();
    assert_eq!(
        labels
            .get(crate::io::CENTRAL_POLICY_UID_LABEL)
            .map(String::as_str),
        Some("uid-policy")
    );
    assert_eq!(
        labels
            .get("kopiur.home-operations.com/component")
            .map(String::as_str),
        Some("mover-cache")
    );
    assert_eq!(
        pvc.metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(crate::io::CENTRAL_POLICY_ANNOTATION))
            .map(String::as_str),
        Some("billing/postgres")
    );
}

#[test]
fn a_claim_is_foreign_unless_it_carries_exactly_this_owners_mark() {
    let in_namespace = CachePvcOwner::Reference(Default::default());
    let mine = cache_pvc("kopiur-system", "c", &central_policy(), "5Gi", None).metadata;
    let theirs = cache_pvc(
        "kopiur-system",
        "c",
        &CachePvcOwner::Central {
            kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
                repository: "shared".into(),
                source_pvc: None,
            },
            namespace: "billing".into(),
            name: "postgres".into(),
            uid: "uid-other".into(),
        },
        "5Gi",
        None,
    )
    .metadata;
    let owner_referenced = cache_pvc("kopiur-system", "c", &in_namespace, "5Gi", None).metadata;

    assert!(!central_policy().is_foreign(&mine));
    assert!(central_policy().is_foreign(&theirs));
    assert!(central_policy().is_foreign(&owner_referenced));
    // An in-namespace owner keeps its historical "any claim of that name"
    // rule, except for a claim that a central policy marked.
    assert!(!in_namespace.is_foreign(&owner_referenced));
    assert!(in_namespace.is_foreign(&mine));
}

#[test]
fn events_about_a_central_claim_go_to_the_policy_and_name_the_claims_namespace() {
    let owner = central_policy();
    let regarding = owner.event_ref("kopiur-system");
    assert_eq!(regarding.kind.as_deref(), Some("SnapshotPolicy"));
    assert_eq!(regarding.namespace.as_deref(), Some("billing"));
    assert_eq!(regarding.name.as_deref(), Some("postgres"));
    assert_eq!(regarding.uid.as_deref(), Some("uid-policy"));
    assert_eq!(
        regarding.api_version.as_deref(),
        Some(crate::consts::API_VERSION)
    );
    assert_eq!(owner.claim_label("kopiur-system", "c"), "kopiur-system/c");

    let reference = |kind: &str| {
        CachePvcOwner::Reference(OwnerReference {
            kind: kind.into(),
            ..Default::default()
        })
    };
    assert_eq!(
        reference("SnapshotPolicy")
            .event_ref("ns")
            .namespace
            .as_deref(),
        Some("ns")
    );
    assert_eq!(
        reference("ClusterRepository").event_ref("ns").namespace,
        None
    );
    assert_eq!(reference("SnapshotPolicy").claim_label("ns", "c"), "c");
}
