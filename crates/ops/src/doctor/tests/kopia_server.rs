//! Where doctor looks for the login Secret of a repository behind a kopia server.

use super::*;

use kopiur_api::common::RepositoryKind;

use crate::testutil::RequestLog;

/// A repository of `kind` whose login Secret is `login`, in `secret_ns` if it says so.
fn server_repo(kind: RepositoryKind, secret_ns: Option<&str>) -> RepoSummary {
    let mut repo = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": kind.kind_str(),
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": {
            "backend": { "kopiaServer": {
                "url": "https://kopia:51515",
                "login": { "username": "u", "hostname": "h",
                           "passwordSecretRef": { "name": "login", "namespace": secret_ns } },
            } },
        },
    });
    match kind {
        RepositoryKind::Repository => {
            let repo: Repository = serde_json::from_value(repo).unwrap();
            summarize_repository(&repo)
        }
        RepositoryKind::ClusterRepository => {
            repo["spec"]["allowedNamespaces"] = serde_json::json!({ "all": true });
            repo["metadata"]["namespace"] = serde_json::Value::Null;
            let repo: ClusterRepository = serde_json::from_value(repo).unwrap();
            summarize_repository(&repo)
        }
    }
}

/// Doctor's answer in a cluster whose only Secret is `existing`, and what it read.
async fn check(repo: RepoSummary, existing: &'static str) -> (CheckResult, Vec<String>) {
    let log = RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), move |_method, path| {
        if path == existing {
            let secret =
                serde_json::json!({ "apiVersion": "v1", "kind": "Secret", "metadata": {} });
            return (http::StatusCode::OK, secret);
        }
        (
            http::StatusCode::NOT_FOUND,
            kopiur_testkit::not_found_body(),
        )
    });
    let ctx = OpsCtx {
        client,
        namespace: "media".to_string(),
        scope: Scope::All,
        field_manager: "kopiur-test".to_string(),
    };
    let result = check_credentials(&ctx, &[repo], Some("kopiur-system")).await;
    let seen = log.lock().unwrap().clone();
    (result, seen)
}

const OWN: &str = "/api/v1/namespaces/media/secrets/login";

/// Its movers read the Secret of that name beside the repository, whatever namespace
/// the reference gives. Looking elsewhere failed a repository that was Ready.
#[tokio::test]
async fn a_repository_is_checked_for_the_login_secret_beside_it() {
    for secret_ns in [None, Some("media"), Some("elsewhere")] {
        let repo = server_repo(RepositoryKind::Repository, secret_ns);
        let (result, seen) = check(repo, OWN).await;
        assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
        assert_eq!(seen, [format!("GET {OWN}")], "{secret_ns:?}");
    }
}

/// Projection copies only a ClusterRepository's Secrets, so it is no way out here.
#[tokio::test]
async fn a_missing_login_secret_is_named_where_it_has_to_be() {
    // It exists where the reference points, and that does not help.
    let repo = server_repo(RepositoryKind::Repository, Some("elsewhere"));
    let (result, _) = check(repo, "/api/v1/namespaces/elsewhere/secrets/login").await;
    let Outcome::Fail { what, fix, .. } = &result.outcome else {
        panic!("expected Fail: {result:?}");
    };
    assert!(what.contains("secret media/login not found"), "{what}");
    assert!(fix.contains("the repository's own namespace"), "{fix}");
    assert!(!fix.contains("credentialProjection"), "{fix}");
    assert_eq!(result.objects[0].fix.as_ref(), Some(fix));
}

#[tokio::test]
async fn a_cluster_repository_is_checked_where_the_reference_points_or_the_operator_runs() {
    for (secret_ns, looked_in) in [(Some("elsewhere"), "elsewhere"), (None, "kopiur-system")] {
        let repo = server_repo(RepositoryKind::ClusterRepository, secret_ns);
        let (_, seen) = check(repo, OWN).await;
        let path = format!("GET /api/v1/namespaces/{looked_in}/secrets/login");
        assert_eq!(seen, [path]);
    }
}

/// Each finding carries its own fix; the check's line has to serve both.
#[tokio::test]
async fn one_line_serves_a_server_and_direct_storage() {
    let direct = repo_connected(ready_status(), 3, false);
    let server = server_repo(RepositoryKind::Repository, None);
    let rows: Vec<CredentialRow> = [&direct, &server]
        .map(|repo| CredentialRow {
            repository: repo.target(),
            namespace: Some("media".into()),
            name: "s".into(),
            probe: SecretProbe::Missing,
            evidence: ConnectEvidence::None,
            fix: missing_secret_fix(repo),
        })
        .into();
    let result = credentials_outcome(&rows);
    let Outcome::Fail { fix, .. } = &result.outcome else {
        panic!("expected Fail: {result:?}");
    };
    assert!(fix.contains(CREATE_SECRET_FIX) && fix.contains(CREATE_LOGIN_SECRET_FIX));
    assert_eq!(result.objects[0].fix.as_deref(), Some(CREATE_SECRET_FIX));
    assert_eq!(
        result.objects[1].fix.as_deref(),
        Some(CREATE_LOGIN_SECRET_FIX)
    );
}
