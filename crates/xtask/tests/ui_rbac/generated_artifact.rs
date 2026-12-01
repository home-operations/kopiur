use super::*;

// --- the generated artifact -------------------------------------------------

#[test]
fn ui_artifact_ships_every_role_with_the_right_aggregation() {
    let artifacts = xtask::rbac::artifacts().expect("generate RBAC artifacts");
    let a = artifact(&artifacts, "rbac/ui.yaml");
    assert!(
        a.content.starts_with(RBAC_HEADER),
        "missing generated header"
    );

    // Viewer and editor aggregate into the everyday user role...
    for name in ["kopiur-ui-viewer", "kopiur-ui-editor"] {
        let cr = clusterrole_named(&a.content, name);
        let labels = cr.metadata.labels.unwrap_or_default();
        assert_eq!(
            labels.get(UI_AGGREGATE_LABEL).map(String::as_str),
            Some("true"),
            "{name} must carry the aggregation label {UI_AGGREGATE_LABEL}"
        );
    }
    // ...and browse deliberately does NOT, because aggregating it would hand
    // every `kopiur-ui-user` subject `pods/exec` — and with it the repository
    // credentials of every namespace they can reach.
    let browse = clusterrole_named(&a.content, "kopiur-ui-browse");
    let browse_labels = browse.metadata.labels.unwrap_or_default();
    assert!(
        !browse_labels.contains_key(UI_AGGREGATE_LABEL),
        "kopiur-ui-browse must NEVER aggregate: granting browse grants that namespace's \
         repository credentials, so it has to be bound on purpose"
    );

    // The umbrella role exists, selects the label, and carries no rules of its
    // own (the apiserver fills them in).
    let user = clusterrole_named(&a.content, "kopiur-ui-user");
    let selectors = user
        .aggregation_rule
        .and_then(|r| r.cluster_role_selectors)
        .unwrap_or_default();
    assert!(
        selectors.iter().any(|s| s
            .match_labels
            .as_ref()
            .is_some_and(|m| m.get(UI_AGGREGATE_LABEL).map(String::as_str) == Some("true"))),
        "kopiur-ui-user must aggregate on {UI_AGGREGATE_LABEL}"
    );

    // The doctor Role is namespaced; everything else in the file is not.
    let doctor = role_named(&a.content, "kopiur-ui-doctor");
    assert_eq!(doctor.metadata.namespace.as_deref(), Some("kopiur-system"));
}

/// The shipped artifact is the "everything on" flavour (cache enabled), exactly
/// like the operator's own — the chart is what narrows it per install. It must
/// still never carry Secrets or exec.
#[test]
fn ui_artifact_service_account_role_stays_least_privilege() {
    let artifacts = xtask::rbac::artifacts().expect("generate RBAC artifacts");
    let a = artifact(&artifacts, "rbac/ui.yaml");
    let rules = clusterrole_named(&a.content, "kopiur-ui")
        .rules
        .expect("the UI ClusterRole must have rules");

    assert!(grants(&rules, "", "users", "impersonate"));
    assert!(grants(&rules, "", "groups", "impersonate"));
    assert!(!mentions(&rules, "", "secrets"));
    assert!(!mentions(&rules, "", "pods/exec"));
    for resource in all_resources(&rules) {
        assert!(
            !resource.ends_with("/*") && resource != "*",
            "{resource} is a wildcard"
        );
    }
}
