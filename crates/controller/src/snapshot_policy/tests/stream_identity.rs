use super::*;

// --- every identity site derives a stream policy's path (#451) ---------------
//
// Five sites re-derived the kopia source path inline from `sources.first()`'s
// `pvc`/`nfs`. A `stream` source has NEITHER, so each resolved a pathless (or
// `/data`) identity while the backup side recorded `/stream/<fileName>`. All the
// consequences were silent: `fromPolicy` restores reported SnapshotNotFound,
// quick verification verified a path with no manifests and exited 0, the
// collision webhook collapsed every stream policy onto one identity, and
// `adoption::PolicyIdentity::owns` compares source paths field-by-field so a
// discovered stream snapshot could never be adopted.
//
// These tests pin the three sites that live in this file. The other two are
// pinned in `verification.rs` and `crates/webhook/src/identity_collision.rs`;
// the shared derivation itself in `kopiur_api::expand`.

/// A policy whose single source streams `postgres.sql` out of a command, as the
/// API server delivers it (schema defaults materialized).
fn stream_config() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "db" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [{
                "stream": {
                    "fileName": "postgres.sql",
                    "workloadExec": {
                        "podSelector": { "matchLabels": { "app": "postgres" } },
                        "command": ["sh", "-ec", "pg_dumpall"],
                    },
                },
                "readOnly": true,
                "sourcePathStrategy": "PvcName",
            }],
        },
    }))
    .expect("a valid stream SnapshotPolicy")
}

#[test]
fn config_identity_of_a_stream_policy_is_the_stream_root() {
    let id = config_identity(&stream_config(), "db", None).expect("resolves");
    assert_eq!(id.source_path.as_deref(), Some("/stream/postgres.sql"));
    assert_eq!(
        kopiur_api::identity_string(&id),
        "pg@db:/stream/postgres.sql"
    );
}

#[test]
fn config_identity_for_path_of_a_stream_policy_needs_no_caller_path() {
    // `None` is what a stream restore passes — there is no per-PVC path to derive.
    // It must NOT fall through to the `/data` fallback.
    let id = config_identity_for_path(&stream_config(), "db", None, None).expect("resolves");
    assert_eq!(id.source_path.as_deref(), Some("/stream/postgres.sql"));
    assert_ne!(id.source_path.as_deref(), Some("/data"));
}

#[test]
fn resolved_status_mirrors_a_stream_policys_source_path() {
    let resolved = resolve_config_identity(&stream_config(), "db", None).expect("resolves");
    assert_eq!(
        resolved
            .identity
            .as_ref()
            .and_then(|i| i.source_path.as_deref()),
        Some("/stream/postgres.sql")
    );
    // The per-source row a human reads in `status.resolved.sources[]` — blank
    // before this, because the old chain only knew `override → pvc → nfs`.
    assert_eq!(resolved.sources.len(), 1);
    assert_eq!(
        resolved.sources[0].source_path.as_deref(),
        Some("/stream/postgres.sql")
    );
    assert_eq!(resolved.sources[0].pvc, None);
}

/// A discovered `/stream/...` snapshot is adoptable only because the policy side
/// now resolves the same path: `adoption::PolicyIdentity::owns` compares
/// `source_path` field-by-field, so a pathless policy identity could never match
/// a kopia row (kopia rows always carry a path).
#[test]
fn a_stream_policys_identity_matches_a_discovered_stream_row() {
    let policy_id = config_identity(&stream_config(), "db", None).expect("resolves");
    let discovered = kopiur_api::common::ResolvedIdentity {
        username: "pg".into(),
        hostname: "db".into(),
        source_path: Some("/stream/postgres.sql".into()),
    };
    assert_eq!(policy_id.username, discovered.username);
    assert_eq!(policy_id.hostname, discovered.hostname);
    assert_eq!(
        policy_id.source_path, discovered.source_path,
        "an unadoptable stream snapshot is exactly a source_path mismatch here"
    );
}

// --- X-5: each identity site keeps its own pathless rule ---------------------
//
// All four sites go through `kopiur_api::identity::resolve_policy_identity`,
// which adds NO fallback; the rule each one applies to a pathless resolution is
// written at the call site and pinned here (the webhook's in
// `crates/webhook/src/identity_collision/path_rule_tests.rs`).

/// A policy whose only source is a `pvcSelector`: with no fan-out pin the shared
/// derivation yields NO path, so every site sees a pathless resolution.
fn selector_config() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "fleet", "namespace": "apps" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [{ "pvcSelector": { "matchLabels": { "backup": "yes" } } }],
        },
    }))
    .expect("a valid selector SnapshotPolicy")
}

/// A hand-patched zero-source legacy policy (admission forbids it).
fn zero_source_config() -> SnapshotPolicy {
    let mut config = selector_config();
    config.spec.sources.clear();
    config
}

#[test]
fn backup_identity_records_a_pathless_resolution_under_data() {
    let repo = crate::test_fixtures::direct_repo();
    let id = crate::snapshot::resolve_identity_for(&selector_config(), "apps", &repo, None)
        .expect("resolves");
    assert_eq!(id.path(), "/data");
    assert_eq!((id.username(), id.hostname()), ("fleet", "apps"));
}

#[test]
fn restore_for_path_applies_data_only_when_the_policy_has_sources() {
    let with_sources =
        config_identity_for_path(&selector_config(), "apps", None, None).expect("resolves");
    assert_eq!(with_sources.source_path.as_deref(), Some("/data"));
    let zero =
        config_identity_for_path(&zero_source_config(), "apps", None, None).expect("resolves");
    assert_eq!(
        zero.source_path, None,
        "a zero-source policy stays pathless"
    );
}

#[test]
fn config_identity_and_status_mirror_stay_pathless() {
    let id = config_identity(&selector_config(), "apps", None).expect("resolves");
    assert_eq!(id.source_path, None);
    let mirror = resolve_config_identity(&selector_config(), "apps", None).expect("resolves");
    assert_eq!(mirror.identity.and_then(|i| i.source_path), None);
}
