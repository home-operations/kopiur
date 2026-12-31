use super::*;
use kopiur_api::backend::BackendAuth;
use kopiur_api::backend::{Backend, FilesystemBackend, S3Backend};
use kopiur_api::common::{Encryption, RepositoryKind, RepositoryRef, SecretKeyRef, SecretRef};
use kopiur_api::{ClusterRepository, Repository};

fn enc(name: &str, ns: Option<&str>) -> Encryption {
    Encryption {
        password_secret_ref: SecretKeyRef {
            name: name.to_string(),
            namespace: ns.map(str::to_string),
            key: None,
        },
    }
}

// --- ResolvedRepository::repository_ref (the pool/batch identity) ------

/// Build a `Repository` CR shell with just the fields the projection reads.
fn repo_cr(ns: &str, name: &str) -> Repository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": name, "namespace": ns, "uid": "uid-1" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
        },
    }))
    .expect("valid Repository fixture")
}

fn cluster_repo_cr(name: &str) -> ClusterRepository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "ClusterRepository",
        "metadata": { "name": name, "uid": "uid-2" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": {
                "passwordSecretRef": { "name": "pw", "namespace": "kopiur-system" },
            },
            "allowedNamespaces": { "all": true },
        },
    }))
    .expect("valid ClusterRepository fixture")
}

#[test]
fn a_namespaced_resolution_yields_a_namespace_pinned_ref() {
    // The pool/batch identity must be NORMALIZED: a namespaced Repository
    // always carries the namespace it actually resolved in, so
    // `repo_label` cannot hash `repository:/nas` and split its pool.
    let resolved = resolved_from_namespaced(repo_cr("backups", "nas"), "backups".into(), None)
        .expect("projection succeeds");
    let rref = resolved.repository_ref();
    assert_eq!(rref.kind, RepositoryKind::Repository);
    assert_eq!(rref.name, "nas");
    assert_eq!(rref.namespace.as_deref(), Some("backups"));
    // Identical to running a bare spec ref through the shared normal form.
    let raw = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    assert_eq!(
        rref,
        kopiur_api::common::normalized_repository_ref(&raw, "backups")
    );
}

#[test]
fn a_cluster_resolution_yields_a_namespace_free_ref() {
    let resolved =
        resolved_from_cluster(cluster_repo_cr("shared"), None).expect("projection succeeds");
    let rref = resolved.repository_ref();
    assert_eq!(rref.kind, RepositoryKind::ClusterRepository);
    assert_eq!(rref.name, "shared");
    assert_eq!(rref.namespace, None, "the webhook forbids one");
}

// --- `concurrency` resolver parity (the pool gate's cap input) ---------

/// Both repository kinds must surface `spec.concurrency` through the SAME
/// `ResolvedRepository` field, or a `ClusterRepository`'s cap would be
/// silently ignored by a gate that only ever reads the resolved struct.
/// Parity is asserted here, at the projection, because that is the one
/// place the two kinds are still distinguishable.
#[test]
fn both_repository_kinds_resolve_their_concurrency_block() {
    use kopiur_api::common::ConcurrencySpec;

    let mut ns_repo = repo_cr("backups", "nas");
    ns_repo.spec.concurrency = Some(ConcurrencySpec {
        max_concurrent_jobs: Some(3),
        max_concurrent_delete_jobs: None,
        max_concurrent_verify_jobs: None,
    });
    let resolved =
        resolved_from_namespaced(ns_repo, "backups".into(), None).expect("projection succeeds");
    assert_eq!(
        kopiur_api::consts::effective_max_concurrent_jobs(resolved.concurrency.as_ref())
            .map(|n| n.get()),
        Some(3),
    );

    let mut cluster = cluster_repo_cr("shared");
    cluster.spec.concurrency = Some(ConcurrencySpec {
        max_concurrent_jobs: Some(3),
        max_concurrent_delete_jobs: None,
        max_concurrent_verify_jobs: None,
    });
    let resolved = resolved_from_cluster(cluster, None).expect("projection succeeds");
    assert_eq!(
        kopiur_api::consts::effective_max_concurrent_jobs(resolved.concurrency.as_ref())
            .map(|n| n.get()),
        Some(3),
        "a ClusterRepository's cap must resolve identically to a Repository's",
    );
}

#[test]
fn an_absent_concurrency_block_resolves_to_uncapped_on_both_kinds() {
    // The default install. `None` here is what makes the gate skip its Job
    // LIST entirely, so this is a cost assertion as much as a semantic one.
    let resolved = resolved_from_namespaced(repo_cr("backups", "nas"), "backups".into(), None)
        .expect("projection succeeds");
    assert_eq!(resolved.concurrency, None);
    assert_eq!(
        kopiur_api::consts::effective_max_concurrent_jobs(resolved.concurrency.as_ref()),
        None
    );

    let resolved =
        resolved_from_cluster(cluster_repo_cr("shared"), None).expect("projection succeeds");
    assert_eq!(resolved.concurrency, None);
}

#[test]
fn an_explicit_zero_concurrency_resolves_to_uncapped_on_both_kinds() {
    // `0` is the disable sentinel the CRD documents; it must never reach a
    // gate as `Some(0)`, which would read as "admit nothing".
    use kopiur_api::common::ConcurrencySpec;
    let zero = Some(ConcurrencySpec {
        max_concurrent_jobs: Some(0),
        max_concurrent_delete_jobs: None,
        max_concurrent_verify_jobs: None,
    });

    let mut ns_repo = repo_cr("backups", "nas");
    ns_repo.spec.concurrency = zero;
    let resolved =
        resolved_from_namespaced(ns_repo, "backups".into(), None).expect("projection succeeds");
    assert_eq!(
        kopiur_api::consts::effective_max_concurrent_jobs(resolved.concurrency.as_ref()),
        None
    );

    let mut cluster = cluster_repo_cr("shared");
    cluster.spec.concurrency = zero;
    let resolved = resolved_from_cluster(cluster, None).expect("projection succeeds");
    assert_eq!(
        kopiur_api::consts::effective_max_concurrent_jobs(resolved.concurrency.as_ref()),
        None
    );
}

#[test]
fn refs_resolve_source_ns_from_repo_namespace_fallback() {
    // Namespaced Repository: password ref omits namespace → falls back to the
    // repository's own namespace.
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let refs = mover_creds_secret_refs(&backend, &enc("repo-pw", None), Some("team-a"));
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].name, "repo-pw");
    assert_eq!(refs[0].namespace.as_deref(), Some("team-a"));
}

#[test]
fn refs_keep_explicit_ref_namespace_over_fallback() {
    // ClusterRepository: ref pins its own namespace; no repo namespace fallback.
    let refs = mover_creds_secret_refs(
        &Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        &enc("repo-pw", Some("kopiur-system")),
        None,
    );
    assert_eq!(refs[0].namespace.as_deref(), Some("kopiur-system"));
}

#[test]
fn refs_include_distinct_backend_secret_password_first() {
    let backend = Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth: Some(BackendAuth {
            secret_ref: Some(SecretRef {
                name: "s3-keys".into(),
                namespace: Some("kopiur-system".into()),
            }),
            workload_identity: None,
        }),
        tls: None,
    });
    let refs = mover_creds_secret_refs(&backend, &enc("repo-pw", Some("kopiur-system")), None);
    let names: Vec<_> = refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["repo-pw", "s3-keys"]); // password first, order-stable
}

// --- merged_throttle (per-side override over that repo's moverDefaults) ---

fn throttle(up: Option<i64>, down: Option<i64>, r: Option<i64>, w: Option<i64>) -> Throttle {
    Throttle {
        upload_bytes_per_second: up,
        download_bytes_per_second: down,
        read_ops_per_second: r,
        write_ops_per_second: w,
    }
}

fn defaults_with(t: Throttle) -> MoverDefaults {
    MoverDefaults {
        throttle: Some(t),
        ..Default::default()
    }
}

#[test]
fn merged_throttle_is_empty_when_neither_layer_sets_anything() {
    assert!(merged_throttle(None, None).is_empty());
    assert!(merged_throttle(Some(&MoverDefaults::default()), None).is_empty());
    // An override present but all-None is still nothing to apply.
    assert!(merged_throttle(None, Some(&Throttle::default())).is_empty());
}

#[test]
fn merged_throttle_falls_back_to_the_repository_defaults() {
    let d = defaults_with(throttle(Some(1), Some(2), Some(3), Some(4)));
    let out = merged_throttle(Some(&d), None);
    assert_eq!(out.upload_bytes_per_second, Some(1));
    assert_eq!(out.download_bytes_per_second, Some(2));
    assert_eq!(out.read_ops_per_second, Some(3));
    assert_eq!(out.write_ops_per_second, Some(4));
}

#[test]
fn merged_throttle_override_wins_field_by_field() {
    // The footgun this exists to prevent: pinning ONE knob on the CR must not
    // drop the repository's other three.
    let d = defaults_with(throttle(Some(1), Some(2), Some(3), Some(4)));
    let o = throttle(Some(99), None, None, Some(88));
    let out = merged_throttle(Some(&d), Some(&o));
    assert_eq!(out.upload_bytes_per_second, Some(99), "override wins");
    assert_eq!(out.download_bytes_per_second, Some(2), "default survives");
    assert_eq!(out.read_ops_per_second, Some(3), "default survives");
    assert_eq!(out.write_ops_per_second, Some(88), "override wins");
}

#[test]
fn merged_throttle_override_alone_stands_without_defaults() {
    let o = throttle(None, Some(7), None, None);
    let out = merged_throttle(None, Some(&o));
    assert_eq!(out.download_bytes_per_second, Some(7));
    assert_eq!(out.upload_bytes_per_second, None);
    assert!(!out.is_empty());
}

#[test]
fn mover_creds_secrets_is_names_only_projection() {
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/r".into(),
        volume: None,
    });
    assert_eq!(
        mover_creds_secrets(&backend, &enc("repo-pw", Some("x"))),
        vec!["repo-pw"]
    );
}

// --- read_repo_credential → the shared io::server::read_secret_key ----------

/// A client answering every GET with `(status, body)` and recording the paths.
fn secret_client(
    paths: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    status: u16,
    body: serde_json::Value,
) -> kube::Client {
    let svc = tower::service_fn(move |req: http::Request<kube::client::Body>| {
        let (paths, body) = (paths.clone(), body.clone());
        async move {
            paths.lock().unwrap().push(req.uri().path().to_string());
            Ok::<_, std::convert::Infallible>(
                http::Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "default")
}

fn creds(ns: Option<&str>) -> RepoCredentials {
    RepoCredentials {
        secret_name: "repo-pw".into(),
        password_key: "KOPIA_PASSWORD".into(),
        namespace: ns.map(str::to_string),
    }
}

fn secret_body(data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": { "name": "repo-pw", "namespace": "vault", "resourceVersion": "42" },
        "data": data,
    })
}

#[tokio::test]
async fn read_repo_credential_returns_value_and_version_from_the_creds_namespace() {
    let paths = std::sync::Arc::default();
    // "aHVudGVyMg==" is base64("hunter2").
    let client = secret_client(
        std::sync::Arc::clone(&paths),
        200,
        secret_body(serde_json::json!({ "KOPIA_PASSWORD": "aHVudGVyMg==" })),
    );
    let got = read_repo_credential(&client, "app", &creds(Some("vault")))
        .await
        .unwrap();
    assert_eq!(got, ("hunter2".to_string(), "42".to_string()));
    assert_eq!(
        paths.lock().unwrap().as_slice(),
        ["/api/v1/namespaces/vault/secrets/repo-pw"],
        "an explicit creds namespace wins over the consumer's"
    );
}

#[tokio::test]
async fn read_repo_credential_errors_are_typed_and_name_the_secret() {
    let paths = std::sync::Arc::default();
    let client = secret_client(
        paths,
        200,
        secret_body(serde_json::json!({ "other": "eA==" })),
    );
    let err = read_repo_credential(&client, "app", &creds(None))
        .await
        .unwrap_err();
    let Error::MissingDependency(msg) = &err else {
        panic!("a missing key is a MissingDependency, got {err:?}");
    };
    assert!(
        msg.contains("app/repo-pw missing key KOPIA_PASSWORD"),
        "{msg}"
    );

    // "/w==" is base64 of the lone byte 0xFF — not UTF-8.
    let client = secret_client(
        std::sync::Arc::default(),
        200,
        secret_body(serde_json::json!({ "KOPIA_PASSWORD": "/w==" })),
    );
    let err = read_repo_credential(&client, "app", &creds(None))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Invariant(ref m) if m.contains("not valid UTF-8")),
        "{err:?}"
    );

    let not_found = serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404,
    });
    let client = secret_client(std::sync::Arc::default(), 404, not_found);
    let err = read_repo_credential(&client, "app", &creds(None))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MissingDependency(ref m) if m.contains("secret app/repo-pw could not be read")),
        "{err:?}"
    );
}

/// The repository's bundle is read wherever the repository trusts one, and only there.
#[tokio::test]
async fn a_ca_bundle_is_read_for_s3_and_for_a_kopia_server() {
    use serde_json::json;
    let bundle = json!({ "configMapName": "ca" });
    let login = json!({ "username": "u", "hostname": "h", "passwordSecretRef": { "name": "p" } });
    let url = "https://kopia:51515";
    let client = kopiur_testkit::json_client(
        json!({ "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": { "name": "ca", "namespace": "media" },
                "data": { "ca.crt": "-----BEGIN CERTIFICATE-----\n" } }),
        "media",
    );
    for (backend, trusted) in [
        (
            json!({ "s3": { "bucket": "b", "tls": { "caBundleRef": bundle } } }),
            true,
        ),
        (json!({ "s3": { "bucket": "b" } }), false),
        (
            json!({ "kopiaServer": { "url": url, "login": login,
                                     "trust": { "caBundle": { "name": "ca" } } } }),
            true,
        ),
        (
            json!({ "kopiaServer": { "url": url, "login": login } }),
            false,
        ),
    ] {
        let parsed = serde_json::from_value(backend.clone()).unwrap();
        let pem = resolve_backend_ca(&client, &parsed, Some("media"), None).await;
        assert_eq!(pem.unwrap().is_some(), trusted, "{backend}");
    }
}
