//! Consumers of a repository behind a kopia server, on both kinds.

use serde_json::{Value, json};

use super::super::*;
use crate::error::ErrorClass;
use kopiur_api::StorageOnlyConsumer;
use kopiur_api::snapshot_policy::SnapshotPolicySpec;

const KINDS: [&str; 2] = ["Repository", "ClusterRepository"];

fn server(mode: &str) -> Value {
    json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } },
        "snapshotIdentity": mode,
    } })
}

/// A context whose API server holds one repository of `kind` with `spec`.
fn ctx(kind: &str, spec: Value) -> Context {
    let mut spec = spec;
    spec["allowedNamespaces"] = json!({ "all": true });
    Context::test_context(kopiur_testkit::json_client(
        json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
                "metadata": { "name": "nas", "namespace": "media", "uid": "u" }, "spec": spec }),
        "media",
    ))
}

fn direct(kind: &str) -> Context {
    ctx(
        kind,
        json!({ "backend": { "s3": { "bucket": "b" } },
                "encryption": { "passwordSecretRef": { "name": "pw" } } }),
    )
}

fn reference(kind: &str) -> RepositoryRef {
    serde_json::from_value(json!({ "kind": kind, "name": "nas" })).unwrap()
}

/// A context whose API server holds a server repository pinned to `unique_id`.
fn pinned(kind: &str, unique_id: &str, annotations: Value) -> Context {
    let mut spec = json!({ "backend": server("PerPolicy") });
    spec["allowedNamespaces"] = json!({ "all": true });
    Context::test_context(kopiur_testkit::json_client(
        json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
                "metadata": { "name": "nas", "namespace": "media", "uid": "u",
                              "annotations": annotations },
                "spec": spec, "status": { "phase": "Ready", "uniqueId": unique_id } }),
        "media",
    ))
}

async fn both_resolvers(ctx: &Context, kind: &str) -> [Result<ResolvedRepository>; 2] {
    let rref = reference(kind);
    [
        resolve_repository_ref_cached(ctx, &rref, "media").await,
        crate::io::resolve_repository_ref(&ctx.client, &rref, "media", None).await,
    ]
}

#[tokio::test]
async fn a_server_repository_resolves_with_its_logins_credentials() {
    for kind in KINDS {
        for id in ["", "kopia-server:https://kopia:51515"] {
            for repo in both_resolvers(&pinned(kind, id, json!({})), kind).await {
                let repo = repo.expect("a server repository can be used");
                assert_eq!(repo.encryption, None);
                let route = repo.route().unwrap();
                assert_eq!(route.credentials().password().name, "login");
                // Work that needs the storage never gets one.
                assert!(matches!(repo.direct(), Err(Error::Invariant(_))));
            }
        }
        let unreadable = self::ctx(kind, json!({ "backend": { "s3": { "bucket": "b" } } }));
        for repo in both_resolvers(&unreadable, kind).await {
            assert!(matches!(repo, Err(Error::Route(_))), "{repo:?}");
        }
    }
}

/// The repository's own reconciler parks it, but it stays `Ready`. So whoever resolves it
/// has to refuse as well, or a backup would connect to the new URL.
#[tokio::test]
async fn nobody_gets_a_repository_whose_url_changed_unacknowledged() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    for kind in KINDS {
        for id in ["kopia-server:https://old:51515", "kopia-server:", "9f3a"] {
            for repo in both_resolvers(&pinned(kind, id, json!({})), kind).await {
                let err = repo.expect_err("parked");
                assert!(matches!(err, Error::RepositoryParked(_)), "{err:?}");
                assert_eq!(err.class(), ErrorClass::Structural);
                let (reason, _) = unresolved_repository_report(&err, "source").unwrap();
                assert_eq!(reason, crate::consts::REPOSITORY_ACCESS_INVALID_REASON);
            }
        }
        let acked = json!({ key: "https://kopia:51515" });
        for repo in
            both_resolvers(&pinned(kind, "kopia-server:https://old:51515", acked), kind).await
        {
            // Nobody has seen that server yet: the repository's own connect goes first,
            // and pins the URL when it works.
            let err = repo.expect_err("not connected yet");
            assert!(matches!(err, Error::RepositoryParked(_)), "{err:?}");
            assert!(err.to_string().contains("https://kopia:51515"), "{err}");
        }
        let acked = json!({ key: "https://kopia:51515" });
        let connected = pinned(kind, "kopia-server:https://kopia:51515", acked);
        for repo in both_resolvers(&connected, kind).await {
            repo.expect("connected and pinned");
        }
    }
}

#[tokio::test]
async fn objects_that_need_the_storage_are_refused_with_the_admission_message() {
    for kind in KINDS {
        let server = ctx(kind, json!({ "backend": server("PerPolicy") }));
        let direct = direct(kind);
        let rref = reference(kind);
        for consumer in StorageOnlyConsumer::ALL {
            let err = resolve_storage_repository_cached(&server, consumer, &rref, "media")
                .await
                .expect_err("refused");
            assert!(matches!(err, Error::ServerRepositoryRefused(_)), "{err:?}");
            assert_eq!(err.class(), ErrorClass::Structural);
            let admission = kopiur_api::validate::storage_consumer_error(consumer, &rref);
            assert_eq!(err.to_string(), admission.to_string());
            let (reason, message) = unresolved_repository_report(&err, "x").unwrap();
            assert_eq!(reason, crate::consts::KOPIA_SERVER_REFUSED_REASON);
            assert_eq!(message, admission.to_string());

            resolve_storage_repository_cached(&direct, consumer, &rref, "media")
                .await
                .expect("direct storage resolves");
        }
    }
}

#[tokio::test]
async fn the_shared_identity_limit_is_checked_again() {
    let policy = |upload: Value| -> SnapshotPolicySpec {
        serde_json::from_value(json!({ "repository": { "name": "nas" }, "upload": upload,
            "sources": [ { "pvc": { "name": "data" } } ] }))
        .unwrap()
    };
    let limited = policy(json!({ "maxParallelSnapshots": 2 }));
    let unlimited = policy(json!({ "maxParallelFileReads": 2 }));
    for kind in KINDS {
        let rref = reference(kind);
        let login = ctx(kind, json!({ "backend": server("Login") }));
        let err = ensure_policy_fits_repository(&login, &limited, &rref, "media")
            .await
            .expect_err("Login shares one identity");
        assert!(
            matches!(&err, Error::ServerRepositoryRefused(m) if m.to_string().contains("maxParallelSnapshots")),
            "{err}"
        );
        let per_policy = ctx(kind, json!({ "backend": server("PerPolicy") }));
        for (ctx, spec) in [
            (&login, &unlimited),
            (&per_policy, &limited),
            (&direct(kind), &limited),
        ] {
            ensure_policy_fits_repository(ctx, spec, &rref, "media")
                .await
                .expect("fits");
        }
    }
}

/// What has to be edited comes before what is merely missing: a missing CA bundle is
/// waited for, and must not hide that nothing may connect here at all.
#[tokio::test]
async fn an_unacknowledged_url_shows_before_a_missing_ca_bundle() {
    for kind in KINDS {
        let mut backend = server("PerPolicy");
        backend["kopiaServer"]["trust"] = json!({ "caBundle": { "name": "ca" } });
        let ctx = Context::test_context(kopiur_testkit::routed_client("media", move |req| {
            if req.path.contains("/configmaps/") {
                return (
                    http::StatusCode::NOT_FOUND,
                    kopiur_testkit::not_found_body(),
                );
            }
            let repo = json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
                "metadata": { "name": "nas", "namespace": "media", "uid": "u" },
                "spec": { "backend": backend, "allowedNamespaces": { "all": true } },
                "status": { "phase": "Ready", "uniqueId": "kopia-server:https://old:51515" } });
            (http::StatusCode::OK, repo)
        }));
        let mut ctx = ctx;
        ctx.operator_namespace = Some("kopiur-system".into());
        for repo in both_resolvers(&ctx, kind).await {
            assert!(
                matches!(repo, Err(Error::RepositoryParked(_))),
                "{kind}: {repo:?}"
            );
        }
    }
}
