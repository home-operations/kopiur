use super::*;

// --- validate_pod_metadata -----------------------------------------------

#[test]
fn pod_metadata_rejects_reserved_keys_and_accepts_ordinary_ones() {
    use crate::common::MoverDefaults;

    let md = |labels: &[(&str, &str)], annotations: &[(&str, &str)]| MoverDefaults {
        pod_labels: Some(
            labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        pod_annotations: Some(
            annotations
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        ..Default::default()
    };

    // The real-world keys this field exists for all pass.
    let ok = md(
        &[
            ("kueue.x-k8s.io/queue-name", "backups"),
            ("team", "platform"),
            ("app.kubernetes.io/part-of", "kopiur"),
        ],
        &[
            ("sidecar.istio.io/inject", "false"),
            ("linkerd.io/inject", "disabled"),
        ],
    );
    assert!(
        validate_pod_metadata(&ok).is_empty(),
        "{:?}",
        validate_pod_metadata(&ok)
    );

    // kopiur's own domain is reserved on BOTH maps — the operator's value wins the
    // merge, so accepting one would silently drop what the manifest asked for.
    let reserved = md(
        &[(crate::consts::REPO_POOL_LABEL, "Repository-nas")],
        &[(crate::consts::RUN_REQUESTED_ANNOTATION, "now")],
    );
    let errs = validate_pod_metadata(&reserved);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field.starts_with("moverDefaults.podLabels[")
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field.starts_with("moverDefaults.podAnnotations[")
        )),
        "{errs:?}"
    );

    // The exact `app.kubernetes.io/managed-by` key is reserved, while its siblings
    // under the same prefix are not — the rule is one key, not the whole prefix.
    let managed_by = md(&[("app.kubernetes.io/managed-by", "me")], &[]);
    assert_eq!(validate_pod_metadata(&managed_by).len(), 1);
    let sibling = md(&[("app.kubernetes.io/managed-by-something", "me")], &[]);
    assert!(validate_pod_metadata(&sibling).is_empty());

    // No maps at all → nothing to check.
    assert!(validate_pod_metadata(&MoverDefaults::default()).is_empty());
}

#[test]
fn repository_aggregates_reject_reserved_pod_metadata_keys() {
    // Wired into BOTH repo aggregates (safe: brand-new fields).
    let repo: RepositorySpec = yaml(
        "backend: { filesystem: { path: /repo } }\n\
         encryption: { passwordSecretRef: { name: s } }\n\
         moverDefaults: { podLabels: { \"kopiur.home-operations.com/config\": x } }\n",
    );
    assert!(
        validate_repository(&repo).iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. } if field.starts_with("moverDefaults.podLabels[")
        )),
        "{:?}",
        validate_repository(&repo)
    );

    let cluster: ClusterRepositorySpec = yaml(
        "backend: { filesystem: { path: /repo } }\n\
         encryption: { passwordSecretRef: { name: s, namespace: kopia-system } }\n\
         allowedNamespaces: { all: true }\n\
         moverDefaults: { podAnnotations: { \"kopiur.home-operations.com/run-mode\": full } }\n",
    );
    assert!(
        validate_cluster_repository(&cluster)
            .iter()
            .any(|e| matches!(
                e,
                ValidationError::InvalidFieldValue { field, .. }
                    if field.starts_with("moverDefaults.podAnnotations[")
            )),
        "{:?}",
        validate_cluster_repository(&cluster)
    );
}

#[test]
fn m1_admission_messages_are_well_formed() {
    // The three messages this milestone adds go through the same shape lint as
    // every other operator-facing string: no doubled space, no generic filler
    // lead, no ramble.
    let over_cap = validate_jitter_bounds("spec.schedule.jitter", "25h")
        .expect_err("over-cap jitter must be rejected");
    let negative_deadline = validate_backup_schedule_admission_extras(&schedule_yaml(
        "  startingDeadlineSeconds: -1\n",
    ))
    .pop()
    .expect("a negative deadline must be rejected");
    let reserved = {
        let md = crate::common::MoverDefaults {
            pod_labels: Some(
                [(crate::consts::REPO_POOL_LABEL.to_string(), "x".to_string())]
                    .into_iter()
                    .collect(),
            ),
            ..Default::default()
        };
        validate_pod_metadata(&md)
            .pop()
            .expect("a reserved key must be rejected")
    };
    for e in [over_cap, negative_deadline, reserved] {
        assert_eq!(
            crate::message_shape_issue(&e.to_string()),
            None,
            "M1 message not well-formed: {e}"
        );
    }
}
