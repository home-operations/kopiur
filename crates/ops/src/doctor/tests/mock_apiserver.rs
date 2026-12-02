use super::*;

// --- against a mock apiserver ----------------------------------------------

/// #798, the reporter's case end to end: an S3 ClusterRepository, both
/// Secret reads refused, the repository Ready on a recorded mover connect.
#[tokio::test]
async fn a_cluster_repository_with_refused_secrets_passes_on_the_mover_connect() {
    let log = crate::testutil::RequestLog::default();
    let ctx = mock_ctx(secrets_refused(log.clone()));
    let repo = s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system"));
    let result = check_credentials(&ctx, &[repo], Some("kopiur-system")).await;
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [
            "GET /api/v1/namespaces/kopiur-system/secrets/kopia-pw",
            "GET /api/v1/namespaces/kopiur-system/secrets/s3-keys",
        ]
    );
    assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
    assert_eq!(
        result.denied,
        vec![Denial::new("get", "secrets", Some("kopiur-system"))]
    );
    assert_eq!(
        result.note.as_deref(),
        Some("2 Secrets are not readable by you; the controller connected with each")
    );
}

/// The same repository with its auth Secret referenced in another
/// namespace: the connect did not load that object, so the check is not
/// permitted and names only that Secret.
#[tokio::test]
async fn an_auth_secret_in_another_namespace_stays_not_permitted_and_is_named() {
    let ctx = mock_ctx(secrets_refused(crate::testutil::RequestLog::default()));
    let repo = s3_cluster_repo(Some("kopiur-system"), Some("vault"));
    let result = check_credentials(&ctx, &[repo], Some("kopiur-system")).await;
    let Outcome::NotPermitted(denied) = &result.outcome else {
        panic!("an unproven auth Secret must be NotPermitted: {result:?}");
    };
    assert_eq!(
        denied,
        &[
            Denial::new("get", "secrets", Some("kopiur-system")),
            Denial::new("get", "secrets", Some("vault")),
        ],
        "both reads were refused, and both are listed"
    );
    assert_eq!(
        result.note.as_deref(),
        Some("Secret vault/s3-keys was not checked"),
        "only the Secret no connect vouches for is named"
    );
}

/// The CLI does not know where the operator runs. When a ClusterRepository
/// password reference needs the default, doctor finds the controller
/// Deployment's namespace — and makes no such request when nothing needs it.
#[tokio::test]
async fn the_operator_namespace_is_looked_up_only_when_a_reference_needs_it() {
    let deployments = |log: crate::testutil::RequestLog| {
        crate::testutil::mock_client(log, |_method, path| {
            assert!(
                path.ends_with("/deployments"),
                "unexpected request to {path}"
            );
            (
                http::StatusCode::OK,
                serde_json::json!({
                    "kind": "DeploymentList", "apiVersion": "apps/v1", "metadata": {},
                    "items": [{ "metadata": { "name": "kopiur-controller", "namespace": "backups" } }]
                }),
            )
        })
    };
    let log = crate::testutil::RequestLog::default();
    let ctx = mock_ctx(deployments(log.clone()));
    let needs_it = [s3_cluster_repo(None, Some("backups"))];
    assert_eq!(
        operator_namespace(&ctx, None, &needs_it).await.as_deref(),
        Some("backups")
    );
    assert_eq!(log.lock().unwrap().len(), 1);

    let log = crate::testutil::RequestLog::default();
    let ctx = mock_ctx(deployments(log.clone()));
    let explicit = [
        s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system")),
        s3_repo(),
    ];
    assert_eq!(operator_namespace(&ctx, None, &explicit).await, None);
    assert_eq!(
        operator_namespace(&ctx, Some("kopiur-system"), &needs_it)
            .await
            .as_deref(),
        Some("kopiur-system"),
        "a caller that knows is believed"
    );
    assert!(
        log.lock().unwrap().is_empty(),
        "no lookup when none is needed"
    );
}

fn mock_ctx(client: kube::Client) -> OpsCtx {
    OpsCtx {
        client,
        namespace: "kopiur-system".to_string(),
        scope: Scope::All,
        field_manager: "kopiur-test".to_string(),
    }
}

/// A client whose every Secret read is refused, as the console's
/// impersonated users are.
fn secrets_refused(log: crate::testutil::RequestLog) -> kube::Client {
    crate::testutil::mock_client(log, |_method, path| {
        if path.contains("/secrets/") {
            crate::testutil::forbidden_status("secrets \"creds\" is forbidden")
        } else {
            (http::StatusCode::OK, serde_json::json!({ "items": [] }))
        }
    })
}

/// #798, the credentials half: the Secret GET is refused, the repository
/// is Ready on a connect the controller made with that Secret. A Pass that
/// still says the read was denied.
#[tokio::test]
async fn a_refused_secret_read_on_a_connected_repository_passes_with_a_note() {
    let log = crate::testutil::RequestLog::default();
    let ctx = mock_ctx(secrets_refused(log.clone()));
    let result = check_credentials(&ctx, &[repo_connected(ready_status(), 3, false)], None).await;
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["GET /api/v1/namespaces/media/secrets/creds"],
        "one presence read per referenced Secret"
    );
    assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
    assert_eq!(result.denied, vec![secrets_denial()]);
    let note = result.note.expect("a covered denial carries a note");
    assert!(
        note.starts_with("Secret media/creds is not readable by you"),
        "{note}"
    );
    assert!(!note.contains("Status {"), "{note}");
}

/// The same refusal on a repository the controller has not connected to
/// proves nothing: NotPermitted, in plain words.
#[tokio::test]
async fn a_refused_secret_read_on_an_unconnected_repository_is_not_permitted() {
    let ctx = mock_ctx(secrets_refused(crate::testutil::RequestLog::default()));
    let mut pending = ready_status();
    pending["phase"] = "Pending".into();
    let result = check_credentials(&ctx, &[repo_connected(pending, 3, false)], None).await;
    let Outcome::NotPermitted(denied) = &result.outcome else {
        panic!("no evidence must be NotPermitted: {result:?}");
    };
    assert_eq!(denied, &[secrets_denial()]);
    assert_eq!(
        result.note.as_deref(),
        Some("Secret media/creds was not checked")
    );
    let json = serde_json::to_string(&result).unwrap();
    assert!(!json.contains("Status {"), "{json}");
}

/// #798, the webhook half: the dry-run create is refused.
#[tokio::test]
async fn a_refused_dry_run_create_is_not_permitted() {
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |method, _path| {
        assert_eq!(method, http::Method::POST, "the probe is one create");
        crate::testutil::forbidden_status(
            "snapshotpolicies.kopiur.home-operations.com is forbidden: User \
                 \"kopiur-ui-anonymous\" cannot create resource \"snapshotpolicies\"",
        )
    });
    let outcome = check_webhook_admission(&mock_ctx(client), true).await;
    let Outcome::NotPermitted(denied) = outcome else {
        panic!("a refused probe must be NotPermitted: {outcome:?}");
    };
    assert_eq!(
        denied,
        vec![Denial::new(
            "create",
            "snapshotpolicies",
            Some("kopiur-system")
        )]
    );
    let sent = log.lock().unwrap().join("\n");
    assert!(
        sent.contains("/namespaces/kopiur-system/snapshotpolicies"),
        "{sent}"
    );
    assert!(
        sent.contains("dryRun=All"),
        "the probe must never persist: {sent}"
    );
}
