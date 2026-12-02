use super::*;
use crate::error::IdentityError;

#[test]
fn nfs_source_uses_default_source_path() {
    // No PVC, but an NFS export supplies the sourcePath (derived by
    // `expand::identity_source_path` from the export path).
    let mut i = inputs("media", "default", None, None, None);
    i.source_path = Some("/mnt/eros/Media");
    let r = resolve_identity(&i).unwrap();
    assert_eq!(r.source_path.as_deref(), Some("/mnt/eros/Media"));
    assert_eq!(identity_string(&r), "media@default:/mnt/eros/Media");
}

#[test]
fn override_beats_default_source_path() {
    // `sourcePathOverride` precedence now lives in
    // `EffectiveSource::kopia_source_path`, which is what supplies this field —
    // so the kernel simply records what it is handed.
    let mut i = inputs("media", "default", None, None, None);
    i.source_path = Some("/data");
    let r = resolve_identity(&i).unwrap();
    assert_eq!(r.source_path.as_deref(), Some("/data"));
}

#[test]
fn defaults_use_name_namespace_and_pvc_path() {
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        None,
        Some("/pvc/postgres-data"),
    ))
    .unwrap();
    assert_eq!(r.username, "postgres-data");
    assert_eq!(r.hostname, "billing");
    assert_eq!(r.source_path.as_deref(), Some("/pvc/postgres-data"));
}

#[test]
fn adr_cluster_repository_cel_example() {
    // ADR-0004 §5 example:
    //   hostnameExpr: "namespace"
    //   usernameExpr: "namespace + '-' + policyName"
    // For namespace `billing`, policy `postgres-data`, must evaluate to
    //   username = billing-postgres-data, hostname = billing.
    let d = defaults(Some("namespace"), Some("namespace + '-' + policyName"));
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        None,
        Some(&d),
        Some("data"),
    ))
    .unwrap();
    assert_eq!(r.username, "billing-postgres-data");
    assert_eq!(r.hostname, "billing");
}

#[test]
fn cel_conditional_on_labels_resolves() {
    // ADR-0004 §5 conditional: 'team' in labels ? labels['team'] : namespace.
    let d = defaults(
        Some("'team' in labels ? labels['team'] : namespace"),
        Some("namespace + '-' + policyName"),
    );
    let labels = BTreeMap::from([("team".to_string(), "payments".to_string())]);
    let mut i = inputs("atuin", "default", None, Some(&d), Some("data"));
    i.labels = Some(&labels);
    let r = resolve_identity(&i).unwrap();
    assert_eq!(r.hostname, "payments"); // label present → label value
    assert_eq!(r.username, "default-atuin");

    // No `team` label → falls back to namespace.
    let mut i2 = inputs("atuin", "default", None, Some(&d), Some("data"));
    i2.labels = None;
    assert_eq!(resolve_identity(&i2).unwrap().hostname, "default");
}

#[test]
fn override_beats_expr() {
    let d = defaults(Some("namespace"), Some("namespace + '-' + policyName"));
    let ovr = Identity {
        username: Some("custom-user".to_string()),
        hostname: Some("custom-host".to_string()),
    };
    let r = resolve_identity(&inputs("cfg", "ns", Some(&ovr), Some(&d), Some("p"))).unwrap();
    assert_eq!(r.username, "custom-user");
    assert_eq!(r.hostname, "custom-host");
}

#[test]
fn partial_override_falls_through_to_expr_for_the_other_field() {
    let d = defaults(Some("namespace"), Some("namespace + '-' + policyName"));
    // Only hostname overridden; username still comes from the expression.
    let ovr = Identity {
        username: None,
        hostname: Some("pinned-host".to_string()),
    };
    let r = resolve_identity(&inputs(
        "postgres-data",
        "billing",
        Some(&ovr),
        Some(&d),
        Some("d"),
    ))
    .unwrap();
    assert_eq!(r.hostname, "pinned-host");
    assert_eq!(r.username, "billing-postgres-data");
}

#[test]
/// The kernel records `source_path` VERBATIM — it never re-derives, never
/// prepends `/pvc/`, never substitutes a default. That is the property that
/// lets `expand::identity_source_path` be the single derivation (#451): if the
/// kernel massaged the value, a stream path could still come out wrong here.
fn source_path_is_recorded_verbatim() {
    for path in [
        "/data",
        "/pvc/vol",
        "/stream/postgres.sql",
        "/mnt/eros/Media",
    ] {
        let mut i = inputs("cfg", "ns", None, None, None);
        i.source_path = Some(path);
        let r = resolve_identity(&i).unwrap();
        assert_eq!(r.source_path.as_deref(), Some(path));
    }
}

#[test]
fn no_pvc_yields_no_source_path() {
    let r = resolve_identity(&inputs("cfg", "ns", None, None, None)).unwrap();
    assert_eq!(r.source_path, None);
}

#[test]
fn identity_string_with_and_without_path() {
    let with = ResolvedIdentity {
        username: "postgres-data".into(),
        hostname: "billing".into(),
        source_path: Some("/data".into()),
    };
    assert_eq!(identity_string(&with), "postgres-data@billing:/data");
    let without = ResolvedIdentity {
        source_path: None,
        ..with
    };
    assert_eq!(identity_string(&without), "postgres-data@billing");
}

#[test]
fn resolve_rejects_override_with_kopia_delimiter() {
    // An explicit override carrying kopia's '@' delimiter would misparse — rejected
    // at resolution so the controller never pins it.
    let ovr = Identity {
        username: Some("bad@user".to_string()),
        hostname: None,
    };
    let err = resolve_identity(&inputs("c", "n", Some(&ovr), None, Some("p"))).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityComponentInvalid { .. })
    ));
}

#[test]
fn resolve_rejects_cel_result_with_delimiter() {
    // A CEL expression that resolves to a string with ':' is caught at resolution
    // (the static override validator can't see CEL results).
    let d = defaults(None, Some("'a:b'"));
    let err = resolve_identity(&inputs("c", "n", None, Some(&d), Some("p"))).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityComponentInvalid { .. })
    ));
}

#[test]
fn malformed_expr_is_rejected_at_resolve() {
    let d = defaults(Some("namespace +"), None); // syntax error
    let err = resolve_identity(&inputs("c", "n", None, Some(&d), Some("p"))).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityExprCompile { .. })
    ));
}

/// X-5 golden: the SnapshotPolicy front door resolves exactly what the inline
/// `IdentityInputs { .. }` + `resolve_identity` literal (formerly built at five
/// sites) resolves — overrides, CEL defaults over labels/annotations, and the
/// caller's path — and adds NO path fallback of its own.
#[test]
fn resolve_policy_identity_matches_inline_kernel() {
    use crate::snapshot_policy::SnapshotPolicySpec;
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: {kind: Repository, name: nas}\n\
         identity: {hostname: pinned-host}\n\
         sources: [{pvc: {name: data}}]\n",
    );
    let defaults: IdentityDefaults = crate::testutil::from_yaml(
        "usernameExpr: \"labels['team'] + '-' + policyName\"\nhostnameExpr: namespace\n",
    );
    let labels = BTreeMap::from([("team".to_string(), "core".to_string())]);
    let annotations = BTreeMap::from([("a".to_string(), "b".to_string())]);
    for source_path in [Some("/pvc/data"), None] {
        let inline = resolve_identity(&IdentityInputs {
            object_name: "pg",
            namespace: "db",
            overrides: spec.identity.as_ref(),
            defaults: Some(&defaults),
            labels: Some(&labels),
            annotations: Some(&annotations),
            source_path,
        })
        .unwrap();
        let merged = resolve_policy_identity(
            "pg",
            "db",
            &spec,
            Some(&labels),
            Some(&annotations),
            Some(&defaults),
            source_path,
        )
        .unwrap();
        assert_eq!(merged, inline);
        assert_eq!(merged.username, "core-pg");
        assert_eq!(
            merged.hostname, "pinned-host",
            "the override beats hostnameExpr"
        );
        // No fallback: a pathless input stays pathless (no `/data`).
        assert_eq!(merged.source_path.as_deref(), source_path);
    }
}
