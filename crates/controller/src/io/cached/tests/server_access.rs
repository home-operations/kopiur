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

#[tokio::test]
async fn a_server_repository_does_not_resolve_and_is_not_reported_missing() {
    for kind in KINDS {
        let ctx = ctx(kind, json!({ "backend": server("PerPolicy") }));
        let rref = reference(kind);
        for result in [
            resolve_repository_ref_cached(&ctx, &rref, "media").await,
            crate::io::resolve_repository_ref(&ctx.client, &rref, "media", None).await,
        ] {
            let err = result.expect_err("a server cannot be used yet");
            assert!(matches!(err, Error::KopiaServerUnsupported(_)), "{err:?}");
            assert_eq!(err.class(), ErrorClass::Structural);
            let (reason, _) = unresolved_repository_report(&err, "source repository").unwrap();
            assert_eq!(reason, crate::consts::KOPIA_SERVER_UNSUPPORTED_REASON);
        }
        let unreadable = self::ctx(kind, json!({ "backend": { "s3": { "bucket": "b" } } }));
        let err = resolve_repository_ref_cached(&unreadable, &rref, "media")
            .await
            .expect_err("no password");
        assert!(matches!(err, Error::Route(_)), "{err:?}");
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
            matches!(&err, Error::Validation(m) if m.contains("maxParallelSnapshots")),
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
