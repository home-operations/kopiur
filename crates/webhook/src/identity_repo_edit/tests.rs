use super::*;
use api::consts::ALLOW_IDENTITY_CHANGE_ANNOTATION;

#[test]
fn acknowledged_requires_non_empty_value() {
    let mut annotations = BTreeMap::new();
    assert!(!acknowledged(Some(&annotations)));
    assert!(!acknowledged(None));
    annotations.insert(
        ALLOW_IDENTITY_CHANGE_ANNOTATION.to_string(),
        "  ".to_string(),
    );
    assert!(!acknowledged(Some(&annotations)));
    annotations.insert(
        ALLOW_IDENTITY_CHANGE_ANNOTATION.to_string(),
        "intentional".to_string(),
    );
    assert!(acknowledged(Some(&annotations)));
}

#[test]
fn is_affected_requires_same_repo_and_history_and_not_fully_pinned() {
    // Different repository → unaffected regardless of history.
    assert!(!is_affected(
        "ClusterRepository/other",
        "ClusterRepository/shared",
        true,
        None
    ));
    // Same repository, no history yet → unaffected (nothing to orphan).
    assert!(!is_affected(
        "ClusterRepository/shared",
        "ClusterRepository/shared",
        false,
        None
    ));
    // Same repository, history, no identity override → affected.
    assert!(is_affected(
        "ClusterRepository/shared",
        "ClusterRepository/shared",
        true,
        None
    ));
    // Fully pinned (both username AND hostname) → unaffected, the defaults are
    // never consulted.
    let pinned = Identity {
        username: Some("u".into()),
        hostname: Some("h".into()),
    };
    assert!(!is_affected(
        "ClusterRepository/shared",
        "ClusterRepository/shared",
        true,
        Some(&pinned)
    ));
    // Only ONE of username/hostname pinned → still affected (the other still
    // resolves through the defaults).
    let half_pinned = Identity {
        username: Some("u".into()),
        hostname: None,
    };
    assert!(is_affected(
        "ClusterRepository/shared",
        "ClusterRepository/shared",
        true,
        Some(&half_pinned)
    ));
}

#[tokio::test]
async fn multi_repo_consumer_is_flagged_when_any_ref_matches() {
    // A multi-repo policy lists the edited repository SECOND — the any-of
    // predicate over `repository_refs` must still flag it as a consumer
    // (plan B5's repo-edit guard semantics). The fully-pinned exemption in
    // `is_affected` stays repo-independent: a policy pinning both username
    // AND hostname never consults ANY member's identityDefaults.
    let list = serde_json::json!({ "items": [{
            "metadata": { "name": "pg", "namespace": "billing" },
            "spec": {
                "repositories": [
                    { "kind": "Repository", "name": "primary" },
                    { "kind": "Repository", "name": "edited" },
                ],
                "sources": [ { "pvc": { "name": "data" } } ]
            },
            "status": { "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z" }
        }] });
    let client = kopiur_testkit::json_client(list, "test-ns");

    // Editing the SECOND-listed member flags the policy…
    let consumers =
        affected_consumers(&client, "Repository/billing/edited", Reach::DefaultsUsers).await;
    assert_eq!(consumers, vec!["billing/pg".to_string()]);
    // …and an unrelated repository does not.
    let consumers = affected_consumers(
        &client,
        "Repository/billing/unrelated",
        Reach::DefaultsUsers,
    )
    .await;
    assert!(consumers.is_empty(), "{consumers:?}");
}

#[tokio::test]
async fn no_change_short_circuits_without_a_client() {
    // old == new (both None) → must not even ask for a client.
    let outcome =
        check_repository_identity_change(None, "ClusterRepository/shared", None, None, None).await;
    assert_eq!(outcome, IdentityChangeOutcome::default());
}

#[tokio::test]
async fn no_client_degrades_to_allow_on_a_real_change() {
    use api::common::IdentityDefaults;
    let old = IdentityDefaults {
        cluster: Some("east".into()),
        ..Default::default()
    };
    let new = IdentityDefaults {
        cluster: Some("west".into()),
        ..Default::default()
    };
    let outcome = check_repository_identity_change(
        None,
        "ClusterRepository/shared",
        Some(&old),
        Some(&new),
        None,
    )
    .await;
    assert_eq!(outcome, IdentityChangeOutcome::default());
}

#[tokio::test]
async fn affected_consumers_lists_cluster_wide() {
    // The consumer LIST must be cluster-wide for BOTH repository kinds: a
    // namespaced `Repository` can be referenced from a different namespace
    // via an explicit `RepositoryRef.namespace` (a documented, supported
    // pattern — see `api::common::RepositoryRef`), so scoping the LIST to
    // the edited repository's own namespace would silently miss that
    // consumer. This mirrors `check_identity_collision`'s unconditional
    // `Api::all`; the fail-open handling in `affected_consumers` already
    // degrades a 403 (e.g. under a namespaced Role install) to allow.
    let log = kopiur_testkit::RequestLog::default();
    let client = kopiur_testkit::logging_client(
        log.clone(),
        http::StatusCode::OK,
        serde_json::json!({ "items": [] }),
        "test-ns",
        kopiur_testkit::LogFormat::Path,
    );
    let captured_path = || log.lock().unwrap().last().cloned().unwrap_or_default();

    let _ = affected_consumers(&client, "Repository/billing/nas", Reach::DefaultsUsers).await;
    let path = captured_path();
    assert!(
        !path.contains("/namespaces/"),
        "expected a cluster-wide LIST for a Repository, got {path:?}"
    );

    let _ = affected_consumers(&client, "ClusterRepository/shared", Reach::DefaultsUsers).await;
    let path = captured_path();
    assert!(
        !path.contains("/namespaces/"),
        "expected a cluster-wide LIST for a ClusterRepository, got {path:?}"
    );
}

fn defaults_only<'a>(defaults: &'a IdentityDefaults, backend: &'a Backend) -> IdentityInputs<'a> {
    IdentityInputs {
        defaults: Some(defaults),
        backend,
    }
}

/// A LIST body with one consumer `billing/pg` (with history) of `repository`.
fn one_consumer_list(repository: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "items": [{
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": { "repository": repository, "sources": [ { "pvc": { "name": "data" } } ] },
        "status": { "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z" }
    }] })
}

#[tokio::test]
async fn guard_repository_identity_edit_warns_on_ack_and_denies_without() {
    let old = IdentityDefaults {
        cluster: Some("east".into()),
        ..Default::default()
    };
    let new = IdentityDefaults {
        cluster: Some("west".into()),
        ..Default::default()
    };
    let ack: BTreeMap<String, String> = [(
        ALLOW_IDENTITY_CHANGE_ANNOTATION.to_string(),
        "true".to_string(),
    )]
    .into();
    // (kind, name, own namespace, how the consumer names it)
    let cases = [
        (
            RepositoryKind::ClusterRepository,
            "shared",
            "",
            serde_json::json!({ "kind": "ClusterRepository", "name": "shared" }),
        ),
        (
            RepositoryKind::Repository,
            "nas",
            "billing",
            serde_json::json!({ "kind": "Repository", "name": "nas" }),
        ),
    ];
    let backend: Backend =
        serde_json::from_value(serde_json::json!({ "s3": { "bucket": "b" } })).unwrap();
    for (kind, name, namespace, repository) in cases {
        let client = kopiur_testkit::json_client(one_consumer_list(repository), "test-ns");
        let warning = guard_repository_identity_edit(
            Some(&client),
            kind,
            name,
            namespace,
            defaults_only(&old, &backend),
            defaults_only(&new, &backend),
            Some(&ack),
        )
        .await
        .expect("an acknowledged edit is admitted");
        let [warning] = warning.as_slice() else {
            panic!("an acknowledged edit with consumers warns once: {warning:?}");
        };
        assert!(
            warning.starts_with("identityDefaults change acknowledged: this re-identifies "),
            "{warning}"
        );
        assert!(warning.contains("billing/pg"), "{warning}");

        let denied = guard_repository_identity_edit(
            Some(&client),
            kind,
            name,
            namespace,
            defaults_only(&old, &backend),
            defaults_only(&new, &backend),
            None,
        )
        .await;
        match denied {
            Err(AdmissionError::Invalid(errs)) => assert_eq!(errs.len(), 1, "{errs:?}"),
            other => panic!("{kind:?}: expected an Invalid denial, got {other:?}"),
        }

        // An unchanged identityDefaults is silent either way.
        let silent = guard_repository_identity_edit(
            Some(&client),
            kind,
            name,
            namespace,
            defaults_only(&old, &backend),
            defaults_only(&old, &backend),
            None,
        )
        .await
        .expect("no change is admitted");
        assert!(silent.is_empty(), "{silent:?}");
    }
}
