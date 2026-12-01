use super::*;

/// Like [`defaults`] but also sets `identityDefaults.cluster` (M1 precedence tests).
fn defaults_with_cluster(
    host: Option<&str>,
    user: Option<&str>,
    cluster: Option<&str>,
) -> IdentityDefaults {
    IdentityDefaults {
        cluster: cluster.map(String::from),
        hostname_expr: host.map(String::from),
        username_expr: user.map(String::from),
    }
}

// --- M1: identityDefaults.cluster hostname precedence -------------------
// explicit override > hostnameExpr > `<namespace>.<cluster>` (cluster set) > namespace.

#[test]
fn cluster_default_is_used_when_no_override_or_expr() {
    let d = defaults_with_cluster(None, None, Some("east"));
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "billing.east");
    // username is unaffected — cluster is not part of its default.
    assert_eq!(r.username, "postgres-data");
}

#[test]
fn no_cluster_no_expr_no_override_falls_back_to_bare_namespace() {
    // The `defaults_use_name_namespace_and_pvc_path` test above already covers
    // `defaults: None`; this covers `defaults: Some(..)` with `cluster: None`.
    let d = defaults_with_cluster(None, None, None);
    let r = resolve_identity(&inputs("cfg", "billing", None, Some(&d), Some("data"))).unwrap();
    assert_eq!(r.hostname, "billing");
}

#[test]
fn explicit_hostname_override_beats_cluster_default() {
    let d = defaults_with_cluster(None, None, Some("east"));
    let ovr = Identity {
        username: None,
        hostname: Some("pinned-host".to_string()),
    };
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        Some(&ovr),
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "pinned-host");
}

#[test]
fn hostname_expr_beats_cluster_default() {
    // Both a hostnameExpr AND a cluster default are set; the expr wins (the
    // cluster tier only applies when there is no expression at all).
    let d = defaults_with_cluster(Some("namespace"), None, Some("east"));
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "billing"); // NOT "billing.east"
}

#[test]
fn hostname_expr_can_reference_cluster_variable() {
    // hostnameExpr explicitly renders using `cluster` — the brief's example.
    let d = defaults_with_cluster(Some("namespace + '.' + cluster"), None, Some("east"));
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "billing.east");
}

#[test]
fn cluster_variable_is_empty_string_when_defaults_lack_cluster() {
    // Same expression, but `identityDefaults.cluster` isn't set: `cluster`
    // evaluates to "" (identity_context's documented "unset" value).
    let d = defaults_with_cluster(Some("namespace + '.' + cluster"), None, None);
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "billing.");
}

#[test]
fn validate_identity_expr_admits_cluster_reference_even_without_a_real_cluster_default() {
    // The *admission-time trial* always declares `cluster` (a placeholder),
    // independent of whether the real ClusterRepository sets
    // identityDefaults.cluster — so this must admit even though no `defaults`
    // is threaded through validate_identity_expr's caller in this test.
    assert!(validate_identity_expr("namespace + '.' + cluster").is_ok());
    assert!(validate_identity_expr("cluster").is_ok());
}
