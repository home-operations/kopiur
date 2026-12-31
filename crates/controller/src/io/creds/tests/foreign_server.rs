//! A `Repository` behind a kopia server, used from another namespace. Whoever may edit it
//! picks the Secret's name, its key, and the server the password goes to.

use kopiur_api::common::RepositoryKind;
use serde_json::json;

use super::*;
use crate::error::ErrorClass;
use crate::io::ResolvedRepository;
use crate::test_fixtures::{direct_repo, server_repo};

/// The credentials for a mover in `job_ns`, and the Secrets that were looked at.
async fn load(
    repo: &ResolvedRepository,
    job_ns: &str,
    opted_in: bool,
) -> (Result<MoverCreds>, Vec<String>) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let client = kopiur_testkit::routed_client("billing", move |req| {
        log.lock().unwrap().push(req.path.clone());
        let name = req.path.rsplit('/').next().unwrap_or_default();
        let body = match req.path.ends_with("/secrets") {
            true => json!({ "metadata": {}, "items": [] }),
            false => json!({ "apiVersion": "v1", "kind": "Secret", "metadata": { "name": name } }),
        };
        (http::StatusCode::OK, body)
    });
    let owner = repo.owner_ref.clone();
    let prefix = CredsPrefix::snapshot_backup("run");
    let kind = repo.kind.kind_str();
    let result = resolve_mover_creds_for(
        &client, job_ns, &prefix, &owner, repo, opted_in, kind, "nas",
    )
    .await;
    let seen = seen.lock().unwrap().clone();
    (result, seen)
}

/// With or without projection, and also when the Repository names the Secret of the
/// other namespace outright, which would otherwise count as "already in place".
#[tokio::test]
async fn no_secret_of_another_namespace_is_loaded_for_it() {
    let plain = server_repo("PerPolicy");
    let mut pointing = plain.clone();
    pointing.backend = serde_json::from_value(json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "u", "hostname": "h",
                   "passwordSecretRef": { "name": "payroll-db", "namespace": "team-b" } } } }))
    .unwrap();
    for repo in [plain, pointing] {
        for opted_in in [false, true] {
            let (result, seen) = load(&repo, "team-b", opted_in).await;
            let err = result.expect_err("refused");
            assert_eq!(err.class(), ErrorClass::Structural);
            assert_eq!(
                err.repository_unusable().expect("on a condition").0,
                "KopiaServerNotAllowed"
            );
            for part in [
                "Repository billing/nas",
                "team-b",
                "Fix: ",
                "ClusterRepository",
            ] {
                assert!(err.to_string().contains(part), "{part}: {err}");
            }
            assert_eq!(seen, Vec::<String>::new(), "no Secret is even looked at");
        }
    }
}

#[tokio::test]
async fn everybody_else_keeps_their_rules() {
    // In its own namespace.
    let (own, _) = load(&server_repo("PerPolicy"), "billing", false).await;
    assert_eq!(own.expect("its own Secret").names, ["login"]);
    // Cluster admins decide what a ClusterRepository says.
    let mut cluster = server_repo("PerPolicy");
    cluster.kind = RepositoryKind::ClusterRepository;
    cluster.repo_namespace = None;
    let (placed, _) = load(&cluster, "team-b", false).await;
    assert_eq!(placed.expect("placed by hand").names, ["login"]);
    // Direct storage.
    let (placed, _) = load(&direct_repo(), "team-b", false).await;
    assert_eq!(placed.expect("placed by hand").names, ["pw"]);
}
