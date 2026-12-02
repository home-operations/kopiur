use super::*;

// --- plan_server_creds ---

fn cref(name: &str, ns: Option<&str>) -> CredsSecretRef {
    CredsSecretRef {
        name: name.into(),
        namespace: ns.map(str::to_string),
    }
}

#[test]
fn mirror_name_idx0_is_the_exact_legacy_name() {
    // ON-CLUSTER NAME. idx 0 must stay byte-identical to the pre-#416 single
    // mirror name: a rename would orphan the copy on every deployed
    // ClusterRepository server and roll its pod for nothing.
    assert_eq!(
        mirrored_creds_secret_name("nas", 0),
        "nas-kopia-ui-repo-creds"
    );
    assert_eq!(
        mirrored_creds_secret_name("nas", 1),
        "nas-kopia-ui-repo-creds-1"
    );
}

#[test]
fn creds_plan_namespaced_is_always_direct_with_no_reap() {
    // A namespaced Repository's secrets are same-namespace by construction
    // (movers likewise require same-ns without projection); mirrors never
    // existed for namespaced repos, so nothing to reap.
    let plan = plan_server_creds(
        "nas",
        "backups",
        &[cref("nas-password", None), cref("nas-s3-keys", None)],
        false,
        None,
    );
    assert_eq!(
        plan.sources,
        vec![
            ServerCredsSource::Direct {
                name: "nas-password".into()
            },
            ServerCredsSource::Direct {
                name: "nas-s3-keys".into()
            },
        ]
    );
    assert!(plan.reap.is_empty());
}

#[test]
fn creds_plan_cluster_split_cross_ns_mirrors_both() {
    // The #416 shape on a ClusterRepository: password and backend keys in two
    // Secrets, both defaulting to the operator namespace, server elsewhere —
    // BOTH must be mirrored (the second used to be dropped entirely).
    let plan = plan_server_creds(
        "nas",
        "storage",
        &[cref("repo-password", None), cref("backend-creds", None)],
        true,
        Some("kopiur-system"),
    );
    assert_eq!(
        plan.sources,
        vec![
            ServerCredsSource::Mirrored {
                src_namespace: "kopiur-system".into(),
                src_name: "repo-password".into(),
                mirror_name: "nas-kopia-ui-repo-creds".into(),
            },
            ServerCredsSource::Mirrored {
                src_namespace: "kopiur-system".into(),
                src_name: "backend-creds".into(),
                mirror_name: "nas-kopia-ui-repo-creds-1".into(),
            },
        ]
    );
    assert!(plan.reap.is_empty());
}

#[test]
fn creds_plan_cluster_single_cross_ns_keeps_legacy_name_and_reaps_second_slot() {
    // Migration: an existing single-secret cluster server keeps its exact
    // mirror name (SSA no-op, no orphan), and the unused second slot is reaped.
    let plan = plan_server_creds(
        "nas",
        "storage",
        &[cref("repo-creds", Some("infra"))],
        true,
        Some("kopiur-system"),
    );
    assert_eq!(
        plan.sources,
        vec![ServerCredsSource::Mirrored {
            src_namespace: "infra".into(),
            src_name: "repo-creds".into(),
            mirror_name: "nas-kopia-ui-repo-creds".into(),
        }]
    );
    assert_eq!(plan.reap, vec!["nas-kopia-ui-repo-creds-1".to_string()]);
}

#[test]
fn creds_plan_cluster_same_ns_is_direct_and_reaps_both_slots() {
    // Secrets already living in the server namespace need no copy; stale
    // mirrors from a previous cross-ns topology must not outlive the move.
    let plan = plan_server_creds(
        "nas",
        "storage",
        &[
            cref("repo-password", Some("storage")),
            cref("backend-creds", Some("storage")),
        ],
        true,
        Some("kopiur-system"),
    );
    assert_eq!(
        plan.sources,
        vec![
            ServerCredsSource::Direct {
                name: "repo-password".into()
            },
            ServerCredsSource::Direct {
                name: "backend-creds".into()
            },
        ]
    );
    assert_eq!(
        plan.reap,
        vec![
            "nas-kopia-ui-repo-creds".to_string(),
            "nas-kopia-ui-repo-creds-1".to_string(),
        ]
    );
}

#[test]
fn creds_plan_cluster_mixed_direct_and_mirrored() {
    // ref0 already in the server namespace (Direct), ref1 defaulting to the
    // operator namespace (Mirrored under its OWN index name); the unused idx-0
    // slot is reaped.
    let plan = plan_server_creds(
        "nas",
        "storage",
        &[
            cref("repo-password", Some("storage")),
            cref("backend-creds", None),
        ],
        true,
        Some("kopiur-system"),
    );
    assert_eq!(
        plan.sources,
        vec![
            ServerCredsSource::Direct {
                name: "repo-password".into()
            },
            ServerCredsSource::Mirrored {
                src_namespace: "kopiur-system".into(),
                src_name: "backend-creds".into(),
                mirror_name: "nas-kopia-ui-repo-creds-1".into(),
            },
        ]
    );
    assert_eq!(plan.reap, vec!["nas-kopia-ui-repo-creds".to_string()]);
}

#[test]
fn creds_plan_reap_never_names_a_live_source_secret() {
    // Collision guard: a cluster repo whose ACTUAL same-ns credentials Secret
    // happens to be named like a mirror slot must not have it reaped — that
    // would delete the user's live Secret on every reconcile.
    let plan = plan_server_creds(
        "nas",
        "storage",
        &[cref("nas-kopia-ui-repo-creds", Some("storage"))],
        true,
        Some("kopiur-system"),
    );
    assert_eq!(
        plan.sources,
        vec![ServerCredsSource::Direct {
            name: "nas-kopia-ui-repo-creds".into()
        }]
    );
    assert_eq!(
        plan.reap,
        vec!["nas-kopia-ui-repo-creds-1".to_string()],
        "the colliding slot name must be excluded; the other slot still reaps"
    );
}

#[test]
fn creds_plan_cluster_falls_back_to_server_ns_last() {
    // No explicit ref namespace and no operator namespace: the server
    // namespace is the documented last resort — which makes the ref Direct.
    let plan = plan_server_creds("nas", "storage", &[cref("repo-creds", None)], true, None);
    assert_eq!(
        plan.sources,
        vec![ServerCredsSource::Direct {
            name: "repo-creds".into()
        }]
    );
}

/// #725: the server pod loaded the repository password through `envFrom`
/// alone, so a custom `passwordSecretRef.key` never became `KOPIA_PASSWORD`.
#[test]
fn deployment_maps_a_custom_password_key_onto_kopia_password() {
    let mut i = inputs("ns", gen_auth());
    i.creds_secrets =
        vec![CredsEnvFrom::plain("nas-creds").with_password_key(Some("KOPIUR_PASSWORD"))];
    let dep = build_server_deployment(&i);
    let c = &dep.spec.unwrap().template.spec.unwrap().containers[0];
    let password: Vec<_> = c
        .env
        .as_ref()
        .unwrap()
        .iter()
        .filter(|e| e.name == "KOPIA_PASSWORD")
        .collect();
    assert_eq!(password.len(), 1);
    assert!(password[0].value.is_none(), "never a plaintext password");
    let sel = password[0]
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .expect("secretKeyRef");
    assert_eq!(sel.name, "nas-creds");
    assert_eq!(sel.key, "KOPIUR_PASSWORD");
}
