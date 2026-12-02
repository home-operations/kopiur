use super::*;
use crate::error::RepositoryError;

#[test]
fn catalog_bounds_valid_passes_both_scopes() {
    let c = catalog(serde_json::json!({
        "retain": { "perIdentity": 100, "maxAgeDays": 90 },
        "refreshInterval": "5m",
    }));
    assert!(validate_catalog_bounds(&c, false).is_empty());
    assert!(validate_catalog_bounds(&c, true).is_empty());
    // perIdentity: 0 = "materialize nothing" is a legal opt-out.
    let off = catalog(serde_json::json!({ "retain": { "perIdentity": 0 } }));
    assert!(validate_catalog_bounds(&off, false).is_empty());
}

#[test]
fn catalog_refresh_interval_must_parse_and_message_says_how_to_fix() {
    let c = catalog(serde_json::json!({ "refreshInterval": "every-hour" }));
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    // What failed, why, how to fix — a human acts on this text.
    assert!(msg.contains("catalog.refreshInterval"), "{msg}");
    assert!(msg.contains("every-hour"), "{msg}");
    assert!(msg.contains("30s, 5m, or 1h"), "{msg}");
    assert!(msg.contains("default (1h)"), "{msg}");
}

#[test]
fn catalog_refresh_interval_floor_is_enforced() {
    let c = catalog(serde_json::json!({ "refreshInterval": "5s" }));
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("30s minimum"), "{msg}");
    // Exactly the floor is fine.
    let ok = catalog(serde_json::json!({ "refreshInterval": "30s" }));
    assert!(validate_catalog_bounds(&ok, false).is_empty());
}

#[test]
fn catalog_retain_bounds_must_be_enforceable() {
    let c = catalog(serde_json::json!({
        "retain": { "perIdentity": -3, "maxAgeDays": 0 },
    }));
    let errs = validate_catalog_bounds(&c, true);
    assert_eq!(errs.len(), 2);
    let all = errs.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    assert!(
        all.iter().any(|m| m.contains("catalog.retain.perIdentity")),
        "{all:?}"
    );
    assert!(
        all.iter().any(|m| m.contains("catalog.retain.maxAgeDays")),
        "{all:?}"
    );
}

#[test]
fn catalog_fallback_namespace_is_cluster_repository_only() {
    let c = catalog(serde_json::json!({ "fallbackNamespace": "backups" }));
    // Allowed on the cluster-scoped kind…
    assert!(validate_catalog_bounds(&c, true).is_empty());
    // …rejected on a namespaced Repository, with the fix in the message.
    let errs = validate_catalog_bounds(&c, false);
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("catalog.fallbackNamespace"), "{msg}");
    assert!(msg.contains("ClusterRepository"), "{msg}");
    assert!(msg.contains("remove the field"), "{msg}");
}

#[test]
fn repository_validators_route_catalog_bounds() {
    // The aggregate validators must actually call validate_catalog_bounds with
    // the right scope, or the webhook silently admits what the docs forbid.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.fallbackNamespace")),
        "{errs:?}"
    );

    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
catalog:
  fallbackNamespace: backups
  refreshInterval: bogus
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    // fallbackNamespace is legal here; the bad interval is not.
    assert!(
        !errs
            .iter()
            .any(|e| e.to_string().contains("catalog.fallbackNamespace")),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.refreshInterval")),
        "{errs:?}"
    );
}

// --- catalog.foreignSnapshots × identityDefaults.cluster ---

#[test]
fn foreign_snapshots_fallback_requires_fallback_namespace() {
    // (b) Fallback with no fallbackNamespace ⇒ rejected.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Fallback" }));
    let errs = validate_catalog_bounds(&c, true);
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("catalog.foreignSnapshots")
                && e.to_string().contains("fallbackNamespace")),
        "{errs:?}"
    );

    // Fallback + fallbackNamespace set ⇒ accepted by validate_catalog_bounds
    // (the cluster-identity coupling is a separate rule, tested below).
    let c = catalog(serde_json::json!({
        "foreignSnapshots": "Fallback",
        "fallbackNamespace": "backups",
    }));
    assert!(validate_catalog_bounds(&c, true).is_empty());

    // Ignore never needs a fallbackNamespace.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Ignore" }));
    assert!(validate_catalog_bounds(&c, true).is_empty());
}

#[test]
fn foreign_snapshots_fallback_is_cluster_repository_only() {
    // (c) Fallback on a namespaced Repository (cluster_scoped: false) is
    // rejected, mirroring the fallbackNamespace-is-ClusterRepository-only
    // message (its-own-namespace wording).
    let c = catalog(serde_json::json!({
        "foreignSnapshots": "Fallback",
        "fallbackNamespace": "backups",
    }));
    assert!(validate_catalog_bounds(&c, true).is_empty());

    let errs = validate_catalog_bounds(&c, false);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .find(|m| m.contains("catalog.foreignSnapshots"))
        .unwrap_or_else(|| panic!("expected a foreignSnapshots error: {errs:?}"));
    assert!(msg.contains("its own namespace"), "{msg}");
    assert!(msg.contains("Ignore or omit"), "{msg}");

    // Ignore is fine on a namespaced Repository.
    let c = catalog(serde_json::json!({ "foreignSnapshots": "Ignore" }));
    assert!(validate_catalog_bounds(&c, false).is_empty());
}

#[test]
fn foreign_snapshots_unknown_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("foreignSnapshots: Delete\n").unwrap();
    assert!(
        serde_json::from_value::<crate::common::CatalogBounds>(value).is_err(),
        "an unknown foreignSnapshots variant must be rejected"
    );
}

#[test]
fn foreign_snapshots_requires_a_cluster_identity_on_both_kinds() {
    // (a) foreignSnapshots set + no cluster identity ⇒ rejected on BOTH kinds,
    // with a kind-neutral message (never claims a field doesn't exist).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        None,
    );
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
    ));
    let msg = errs[0].to_string();
    assert!(msg.contains("needs identityDefaults.cluster"), "{msg}");

    // Empty-string cluster behaves like unset (matches classify_hostname's own rule).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        Some(""),
    );
    assert_eq!(errs.len(), 1);

    // A real cluster identity clears rule (a) (and there's no fallbackNamespace, so (d) is inert).
    let errs = validate_foreign_snapshots_cluster_coupling(
        Some(&catalog(
            serde_json::json!({ "foreignSnapshots": "Ignore" }),
        )),
        Some("east"),
    );
    assert!(errs.is_empty(), "{errs:?}");

    // No catalog at all ⇒ nothing to validate.
    assert!(validate_foreign_snapshots_cluster_coupling(None, None).is_empty());
    assert!(validate_foreign_snapshots_cluster_coupling(None, Some("east")).is_empty());
}

#[test]
fn foreign_snapshots_choice_required_when_cluster_and_fallback_namespace_both_set() {
    // (d) cluster + fallbackNamespace set but foreignSnapshots ABSENT ⇒ rejected.
    let c = catalog(serde_json::json!({ "fallbackNamespace": "backups" }));
    let errs = validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east"));
    assert_eq!(errs.len(), 1);
    assert!(matches!(
        errs[0],
        ValidationError::Repository(RepositoryError::ForeignSnapshotsChoiceRequired)
    ));

    // Explicit Ignore accepted.
    let c = catalog(serde_json::json!({
        "fallbackNamespace": "backups",
        "foreignSnapshots": "Ignore",
    }));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());

    // Explicit Fallback accepted.
    let c = catalog(serde_json::json!({
        "fallbackNamespace": "backups",
        "foreignSnapshots": "Fallback",
    }));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());

    // No fallbackNamespace ⇒ rule (d) does not apply even with a cluster identity.
    let c = catalog(serde_json::json!({}));
    assert!(validate_foreign_snapshots_cluster_coupling(Some(&c), Some("east")).is_empty());
}

#[test]
fn repository_validators_route_foreign_snapshots_cluster_coupling() {
    // The aggregate validators must actually call
    // validate_foreign_snapshots_cluster_coupling, or the webhook silently
    // admits what the docs forbid.

    // A namespaced Repository with no identityDefaults set — any
    // foreignSnapshots is rejected via the generic, kind-neutral message.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "{errs:?}"
    );

    // M5: a namespaced Repository WITH identityDefaults.cluster set — Ignore is
    // now legal, exactly like a ClusterRepository with a cluster identity.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        !errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "{errs:?}"
    );

    // A ClusterRepository with no identityDefaults.cluster: same rejection.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "{errs:?}"
    );

    // With identityDefaults.cluster set, foreignSnapshots is legal.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Ignore
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        !errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "{errs:?}"
    );

    // Cluster + fallbackNamespace set but foreignSnapshots absent ⇒ (d) fires
    // through the aggregate validator too.
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
identityDefaults:
  cluster: east
catalog:
  fallbackNamespace: backups
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsChoiceRequired)
        )),
        "{errs:?}"
    );

    // Fallback on a namespaced Repository: rejected both by rule (a) (no
    // cluster identity at all) AND rule (c) (Fallback is ClusterRepository-only).
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
catalog:
  foreignSnapshots: Fallback
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("its own namespace")),
        "{errs:?}"
    );

    // M5: Fallback on a namespaced Repository WITH a cluster identity set — rule
    // (a) no longer fires (there IS a cluster identity now), but rule (c)
    // (Fallback is ClusterRepository-only) still rejects it. Unchanged by M5.
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
identityDefaults:
  cluster: east
catalog:
  foreignSnapshots: Fallback
  fallbackNamespace: backups
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        !errs.iter().any(|e| matches!(
            e,
            ValidationError::Repository(RepositoryError::ForeignSnapshotsRequiresCluster)
        )),
        "rule (a) must not fire once a cluster identity is set: {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("its own namespace")),
        "rule (c) must still reject Fallback on a namespaced Repository: {errs:?}"
    );
}
