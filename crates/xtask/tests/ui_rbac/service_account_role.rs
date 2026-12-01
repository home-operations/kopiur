use super::*;

// --- the ServiceAccount's own ClusterRole -----------------------------------

/// The whole point of the component: impersonate, and nothing that would make
/// impersonation a shortcut to the data itself.
#[test]
fn ui_service_account_may_impersonate_and_never_reads_secrets_or_execs() {
    let rules = ui_rules(&strs(&["scopes", "oid"]), &[], None, true);

    assert!(
        grants(&rules, "", "users", "impersonate"),
        "the UI must be able to impersonate users"
    );
    assert!(
        grants(&rules, "", "groups", "impersonate"),
        "the UI must be able to impersonate groups"
    );
    for key in ["scopes", "oid"] {
        assert!(
            grants(
                &rules,
                "authentication.k8s.io",
                &format!("userextras/{key}"),
                "impersonate"
            ),
            "each configured extra key must get its OWN userextras/<key> rule ({key})"
        );
    }

    // The two absences that matter. A UI ServiceAccount holding either would be
    // able to read every repository credential in the cluster directly — without
    // impersonating anyone, so without a single RBAC decision recording it.
    assert!(
        !mentions(&rules, "", "secrets"),
        "the UI ServiceAccount must NEVER be granted secrets"
    );
    assert!(
        !mentions(&rules, "", "pods/exec"),
        "the UI ServiceAccount must NEVER be granted pods/exec (browse execs as the USER)"
    );
    assert!(
        !mentions(&rules, "", "pods"),
        "the UI ServiceAccount has no business reading pods under its own identity"
    );
}

/// Kubernetes RBAC has no wildcard for a user-extra key: `userextras/*` parses,
/// binds, and authorizes NOTHING, so the failure is a confusing runtime 403
/// rather than an install-time error. The generated form must name each key.
#[test]
fn no_generated_ui_resource_is_a_subresource_wildcard() {
    let mut everything = ui_rules(&strs(&["scopes"]), &[], None, true);
    everything.extend(ui_viewer_rules());
    everything.extend(ui_editor_rules());
    everything.extend(ui_browse_rules());
    everything.extend(ui_doctor_role_rules());

    for resource in all_resources(&everything) {
        assert!(
            !resource.ends_with("/*") && resource != "*",
            "resource {resource:?} is a wildcard: RBAC does not expand it, so the rule \
             grants nothing and fails at runtime instead of at install"
        );
    }
}

/// Anonymous mode has one fixed identity by definition, so the apiserver — not
/// only the UI's header parser — should be the thing that says so. Even if the
/// parser were fooled into asserting a different user, an impersonate rule
/// scoped by `resourceNames` denies it.
#[test]
fn anonymous_only_mode_pins_impersonation_to_that_one_identity() {
    let anon = UiAnonymous {
        user: "kopiur-anonymous".into(),
        groups: strs(&["kopiur-readers"]),
    };
    let rules = ui_rules(&[], &[], Some(&anon), true);

    assert_eq!(
        names_for(&rules, "users").as_deref(),
        Some(["kopiur-anonymous".to_string()].as_slice()),
        "anonymous mode must pin the users impersonate rule to the one anonymous user"
    );
    let groups = names_for(&rules, "groups").expect("groups rule must be name-scoped");
    assert!(
        groups.contains(&"kopiur-readers".to_string()),
        "the anonymous identity's own groups must be impersonatable: {groups:?}"
    );
    assert!(
        groups.contains(&"system:authenticated".to_string()),
        "system:authenticated rides along on every impersonated identity, so it must be \
         named or every anonymous request 403s: {groups:?}"
    );
    assert!(
        !groups.iter().any(|g| g == "system:masters"),
        "system:masters must never be nameable: {groups:?}"
    );
}

/// Header mode cannot be name-scoped (the proxy asserts whoever authenticated),
/// so the rules are deliberately unscoped there — the guard is the proxy secret
/// and the identity deny-list, not `resourceNames`.
#[test]
fn header_mode_leaves_impersonation_unscoped() {
    let rules = ui_rules(&[], &[], None, true);
    assert_eq!(names_for(&rules, "users"), None);
    assert_eq!(names_for(&rules, "groups"), None);
}

/// `KOPIUR_UI_ALLOWED_GROUPS` is enforced twice: once by the UI's parser and
/// once by the apiserver, so a bug in the former is still caught by the latter.
#[test]
fn allowed_groups_render_as_resource_names_on_the_groups_rule() {
    let rules = ui_rules(&[], &strs(&["platform", "sre"]), None, true);
    let groups = names_for(&rules, "groups").expect("allowedGroups must scope the groups rule");
    assert!(groups.contains(&"platform".to_string()));
    assert!(groups.contains(&"sre".to_string()));
    assert!(
        groups.contains(&"system:authenticated".to_string()),
        "system:authenticated must stay nameable or every request 403s: {groups:?}"
    );
    // The USERS rule is untouched: an allow-list of groups says nothing about
    // which humans may log in.
    assert_eq!(names_for(&rules, "users"), None);
}

/// The cache is the only reason the UI ever reads a Kopiur object under its OWN
/// identity. With it off, every read is impersonated, and the grant must vanish
/// rather than linger as an unused-but-present permission.
#[test]
fn cache_rules_appear_only_when_the_cache_is_enabled() {
    let on = ui_rules(&[], &[], None, true);
    for crd in ALL_CRDS {
        for verb in ["get", "list", "watch"] {
            assert!(
                grants(&on, "kopiur.home-operations.com", crd, verb),
                "cache mode must grant {verb} on {crd}"
            );
        }
    }
    assert!(
        grants(
            &on,
            "authorization.k8s.io",
            "subjectaccessreviews",
            "create"
        ),
        "cached reads are SAR-gated per identity, so the UI must be able to create SARs"
    );
    // Reads only — the cache never writes, and the UI's own identity must never
    // be able to.
    for verb in ["create", "update", "patch", "delete"] {
        assert!(
            !grants(&on, "kopiur.home-operations.com", "snapshots", verb),
            "the cache is read-only: {verb} on snapshots must not be granted"
        );
    }

    let off = ui_rules(&[], &[], None, false);
    for crd in ALL_CRDS {
        assert!(
            !mentions(&off, "kopiur.home-operations.com", crd),
            "with the cache off, {crd} must not be readable by the UI ServiceAccount"
        );
    }
    assert!(
        !mentions(&off, "authorization.k8s.io", "subjectaccessreviews"),
        "with the cache off there is nothing to SAR-gate"
    );
    // ...but impersonation, the component's whole reason to exist, stays.
    assert!(grants(&off, "", "users", "impersonate"));
    assert!(grants(&off, "", "groups", "impersonate"));
}
