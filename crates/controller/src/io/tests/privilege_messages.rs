use super::*;

// --- missing-credentials message (load-bearing UX, ADR §4.12): names the
// Secret + namespace, says WHY (namespace-local envFrom), says WHERE the repo
// keeps it, and gives concrete fixes. ---

#[test]
fn missing_creds_message_cross_namespace_is_actionable() {
    let names = vec!["kopia-rustfs-creds".to_string()];
    let ctx = CredsContext {
        secret_names: &names,
        repo_kind: "ClusterRepository",
        repo_name: "rustfs-kopiur-test",
        repo_secret_namespace: Some("kopiur-system"),
    };
    let msg = missing_creds_message("kopia-rustfs-creds", "trilium", &ctx);
    // What: the exact Secret and the namespace it is missing from.
    assert!(msg.contains("kopia-rustfs-creds"));
    assert!(msg.contains("`trilium`"));
    // Why: namespace-local envFrom.
    assert!(msg.contains("envFrom"));
    // Where it currently lives: repo kind/name + its secret namespace.
    assert!(msg.contains("ClusterRepository"));
    assert!(msg.contains("rustfs-kopiur-test"));
    assert!(msg.contains("`kopiur-system`"));
    // How to fix: create it here, or use a namespaced Repository.
    assert!(msg.contains("create a Secret"));
    assert!(msg.contains("namespaced Repository"));
}

#[test]
fn missing_creds_message_same_namespace_drops_cross_ns_clause() {
    let names = vec!["nas-creds".to_string()];
    let ctx = CredsContext {
        secret_names: &names,
        repo_kind: "Repository",
        repo_name: "nas-primary",
        // Same-namespace reference (a namespaced Repository): no explicit ns.
        repo_secret_namespace: None,
    };
    let msg = missing_creds_message("nas-creds", "billing", &ctx);
    assert!(msg.contains("nas-creds"));
    assert!(msg.contains("`billing`"));
    assert!(msg.contains("envFrom"));
    assert!(msg.contains("create a Secret"));
    // No cross-namespace "keeps that Secret in namespace" clause when same-ns.
    assert!(!msg.contains("keeps that Secret in namespace"));
    assert!(!msg.contains("namespaced Repository"));
}

#[test]
fn missing_creds_message_treats_matching_secret_ns_as_same_namespace() {
    // An explicit secret namespace equal to the job namespace is NOT a mismatch.
    let names = vec!["creds".to_string()];
    let ctx = CredsContext {
        secret_names: &names,
        repo_kind: "Repository",
        repo_name: "local",
        repo_secret_namespace: Some("billing"),
    };
    let msg = missing_creds_message("creds", "billing", &ctx);
    assert!(!msg.contains("keeps that Secret in namespace"));
}

#[test]
fn repo_kind_str_maps_both_variants() {
    assert_eq!(repo_kind_str(RepositoryKind::Repository), "Repository");
    assert_eq!(
        repo_kind_str(RepositoryKind::ClusterRepository),
        "ClusterRepository"
    );
}

#[test]
fn privileged_mover_message_is_actionable() {
    let msg = privileged_mover_message(
        "SnapshotPolicy",
        "trilium-rain",
        "spec.mover",
        "trilium",
        "kopiur-mover",
    );
    // What: the object that CARRIES the elevation, its field, and the namespace.
    assert!(
        msg.contains("SnapshotPolicy `trilium-rain` `spec.mover`"),
        "{msg}"
    );
    assert!(msg.contains("`trilium`"), "{msg}");
    // Why: tenant could reuse the minted SA at that privilege.
    assert!(msg.contains("kopiur-mover"), "{msg}");
    assert!(msg.contains("reuse"), "{msg}");
    // How: the exact annotate command with the real annotation key…
    assert!(msg.contains("kubectl annotate namespace trilium"), "{msg}");
    assert!(msg.contains(PRIVILEGED_MOVERS_ANNOTATION), "{msg}");
    assert!(msg.contains("=true"), "{msg}");
    // …but the SPEC fix comes first, and the annotation is labelled for what it is:
    // a standing grant for every mover in the namespace, not a per-run unblock.
    assert!(msg.contains("securityContext"), "{msg}");
    assert!(
        msg.find("remove the elevated").expect("spec fix named")
            < msg.find("kubectl annotate").expect("annotate named"),
        "the spec-edit fix must be offered before the namespace-wide grant: {msg}"
    );
    assert!(msg.contains("every mover in namespace"), "{msg}");
}

#[test]
fn privileged_mover_message_names_restore_kind() {
    // The same gate guards restores; the message must name the Restore to fix.
    let msg = privileged_mover_message(
        "Restore",
        "pg-restore",
        "spec.mover",
        "billing",
        "kopiur-mover",
    );
    assert!(msg.contains("Restore `pg-restore` `spec.mover`"), "{msg}");
    assert!(msg.contains("kubectl annotate namespace billing"), "{msg}");
}

#[test]
fn privileged_mover_message_can_name_the_repository_defaults() {
    // An elevation authored in `Repository.spec.moverDefaults` must not read as
    // "edit your SnapshotPolicy" — the policy contains nothing to remove.
    let msg = privileged_mover_message(
        "Repository",
        "nas-primary",
        "spec.moverDefaults",
        "billing",
        "kopiur-mover",
    );
    assert!(
        msg.contains("Repository `nas-primary` `spec.moverDefaults`"),
        "{msg}"
    );
    assert!(!msg.contains("SnapshotPolicy"), "{msg}");
}

/// #464: the elevation can be authored in three places, and the refusal has to
/// name the one that actually carries it. Attribution is most-specific-first, so a
/// one-shot `Snapshot.spec.mover` wins over the shared recipe it overrides.
#[test]
fn elevation_is_attributed_to_the_most_specific_authored_layer() {
    use ElevationLayer::*;
    // (invocation, recipe, repositoryDefaults) -> layer
    for (inputs, want) in [
        ((true, false, false), Invocation),
        ((true, true, true), Invocation),
        ((false, true, false), Recipe),
        ((false, true, true), Recipe),
        ((false, false, true), RepositoryDefaults),
        // Nothing elevated alone: inherited from a workload pod, or assembled from
        // layers that are each benign. Never silently attributed to the recipe.
        ((false, false, false), Composed),
    ] {
        let (invocation, recipe, defaults) = inputs;
        assert_eq!(
            attribute_elevation(invocation, recipe, defaults),
            want,
            "inputs {inputs:?}"
        );
    }
}

/// `moverDefaults` has no `privilegedMode` field, so only its two security
/// contexts can raise it — and an absent `moverDefaults` is never elevated.
#[test]
fn mover_defaults_privilege_reads_both_contexts() {
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
    use kopiur_api::common::MoverDefaults;

    assert!(!mover_defaults_require_privilege(None));
    let benign = MoverDefaults::default();
    assert!(!mover_defaults_require_privilege(Some(&benign)));

    let root_container = MoverDefaults {
        security_context: Some(SecurityContext {
            run_as_user: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(mover_defaults_require_privilege(Some(&root_container)));

    let root_pod = MoverDefaults {
        pod_security_context: Some(PodSecurityContext {
            run_as_user: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(mover_defaults_require_privilege(Some(&root_pod)));
}

#[test]
fn label_selector_string_covers_labels_and_expressions() {
    // The controller renders every pod/PVC selector query through the one api
    // fn (the `io::label_selector_to_string` copy is gone, WI-14).
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement};
    use kopiur_api::expand::label_selector_string;

    // matchLabels render as comma-joined key=value (BTreeMap → deterministic order).
    let mut match_labels = BTreeMap::new();
    match_labels.insert("app".to_string(), "postgres".to_string());
    match_labels.insert("tier".to_string(), "db".to_string());
    let sel = LabelSelector {
        match_labels: Some(match_labels),
        match_expressions: Some(vec![
            LabelSelectorRequirement {
                key: "role".into(),
                operator: "In".into(),
                values: Some(vec!["primary".into(), "replica".into()]),
            },
            LabelSelectorRequirement {
                key: "canary".into(),
                operator: "DoesNotExist".into(),
                values: None,
            },
            LabelSelectorRequirement {
                key: "env".into(),
                operator: "NotIn".into(),
                values: Some(vec!["dev".into()]),
            },
            LabelSelectorRequirement {
                key: "managed".into(),
                operator: "Exists".into(),
                values: None,
            },
        ]),
    };
    assert_eq!(
        label_selector_string(&sel),
        "app=postgres,tier=db,role in (primary,replica),!canary,env notin (dev),managed"
    );

    // An empty selector renders to "" (the resolver treats this as a config error).
    assert_eq!(label_selector_string(&LabelSelector::default()), "");
}
