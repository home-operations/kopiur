use super::*;

fn api_error(code: u16) -> crate::error::Error {
    use kube::core::Status;
    crate::error::Error::Kube(kube::Error::Api(Box::new(Status {
        code,
        message: "boom".into(),
        reason: "Forbidden".into(),
        ..Default::default()
    })))
}

#[test]
fn server_secret_403_maps_to_rbac_toggle_hint() {
    let mapped = map_server_secret_error(api_error(403), "nas-kopia-ui-auth", "backups");
    match mapped {
        crate::error::Error::MissingDependency(m) => {
            assert!(m.contains("HTTP 403"), "message: {m}");
            assert!(m.contains("features.kopiaUi.enabled: true"), "message: {m}");
            assert!(m.contains("`nas-kopia-ui-auth`"), "message: {m}");
            assert!(m.contains("`backups`"), "message: {m}");
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }
}

#[test]
fn server_secret_non_403_passes_through_unchanged() {
    assert!(matches!(
        map_server_secret_error(api_error(500), "nas-kopia-ui-auth", "backups"),
        crate::error::Error::Kube(_)
    ));
}

#[test]
fn object_names_are_derived_from_instance() {
    assert_eq!(server_object_name("nas"), "nas-kopia-ui");
    assert_eq!(generated_secret_name("nas"), "nas-kopia-ui-auth");
}

// --- #887: bounded server object names and label values ---------------------

/// Every name the server owns, for one instance.
fn all_names(instance: &str) -> Vec<String> {
    let mut names = vec![
        server_object_name(instance),
        generated_secret_name(instance),
    ];
    names.extend(
        (0..=kopiur_api::creds::MAX_CREDS_IDX).map(|i| mirrored_creds_secret_name(instance, i)),
    );
    names
}

#[test]
fn a_server_whose_service_name_fits_keeps_every_name_byte_identical() {
    // 54 chars: `<instance>-kopia-ui` is exactly 63, a valid Service name, so
    // this server works today and none of its objects may be renamed (the
    // generated password Secret above all).
    let instance = "i".repeat(54);
    assert_eq!(
        server_object_name(&instance),
        format!("{instance}-kopia-ui")
    );
    assert_eq!(
        generated_secret_name(&instance),
        format!("{instance}-kopia-ui-auth")
    );
    assert_eq!(
        mirrored_creds_secret_name(&instance, 0),
        format!("{instance}-kopia-ui-repo-creds")
    );
    assert_eq!(
        mirrored_creds_secret_name(&instance, 1),
        format!("{instance}-kopia-ui-repo-creds-1")
    );
    assert!(legacy_server_names(&instance).is_none());
    assert_eq!(
        selector_labels(&instance)[crate::consts::SERVER_INSTANCE_LABEL],
        instance
    );
}

#[test]
fn a_long_instance_gets_bounded_distinct_names_with_their_suffixes() {
    for len in [55usize, 63, 64, 100, 253] {
        let instance = "i".repeat(len);
        let names = all_names(&instance);
        for n in &names {
            assert!(n.len() <= 63, "len {len}: {n} is {} chars", n.len());
        }
        assert!(names[0].ends_with("-kopia-ui"), "{names:?}");
        assert!(names[1].ends_with("-kopia-ui-auth"), "{names:?}");
        assert!(names[2].ends_with("-kopia-ui-repo-creds"), "{names:?}");
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert_eq!(names, all_names(&instance), "deterministic");
    }
    // Two long instances sharing a head stay apart.
    let a = format!("{}-a", "i".repeat(70));
    let b = format!("{}-b", "i".repeat(70));
    assert_ne!(server_object_name(&a), server_object_name(&b));
}

#[test]
fn every_server_label_value_fits_for_a_100_char_instance() {
    let instance = "i".repeat(100);
    let extra = BTreeMap::from([(
        crate::consts::CLUSTER_REPOSITORY_LABEL.to_string(),
        kopiur_api::naming::label_value(&instance),
    )]);
    for (k, v) in selector_labels(&instance)
        .iter()
        .chain(object_labels(&instance, &extra).iter())
    {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
}

#[test]
fn only_a_55_to_63_char_instance_has_legacy_objects_to_reap() {
    // 55..=63: `<instance>-kopia-ui` (64-72) was a valid Deployment/ConfigMap
    // name, but never a valid Service name — a Deployment could exist with no
    // Service in front of it. Those are reaped under the old names.
    let instance = "i".repeat(60);
    let legacy = legacy_server_names(&instance).expect("legacy names");
    assert_eq!(legacy.object, format!("{instance}-kopia-ui"));
    assert_eq!(legacy.generated_secret, format!("{instance}-kopia-ui-auth"));
    assert_eq!(
        legacy.mirrored_creds,
        vec![
            format!("{instance}-kopia-ui-repo-creds"),
            format!("{instance}-kopia-ui-repo-creds-1"),
        ]
    );
    // 64+: the instance label alone was invalid, so nothing was ever created.
    assert!(legacy_server_names(&"i".repeat(64)).is_none());
}

#[test]
fn a_legacy_object_is_reaped_only_when_it_is_this_instances() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
    use kube::core::ObjectMeta;
    let by_ref = ObjectMeta {
        owner_references: Some(vec![OwnerReference {
            uid: "uid-repo".into(),
            ..Default::default()
        }]),
        ..Default::default()
    };
    let by_label = ObjectMeta {
        labels: Some(BTreeMap::from([(
            crate::consts::CLUSTER_REPOSITORY_UID_LABEL.to_string(),
            "uid-crepo".to_string(),
        )])),
        ..Default::default()
    };
    assert!(owned_by_instance(&by_ref, "uid-repo"));
    assert!(owned_by_instance(&by_label, "uid-crepo"));
    // Someone else's object under the same name is never touched.
    assert!(!owned_by_instance(&by_ref, "uid-other"));
    assert!(!owned_by_instance(&by_label, "uid-other"));
    assert!(!owned_by_instance(&ObjectMeta::default(), "uid-repo"));
    // An unknown owner owns nothing (never "matches" an unlabeled object).
    assert!(!owned_by_instance(&ObjectMeta::default(), ""));
}
