//! A session of a repository behind a kopia server: resolved from the cluster's
//! objects and followed to the Job that is created for it.

use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;
use serde_json::{Value, json};

use crate::browse::resolve::{OperatorNamespace, SessionTransport, resolve_repo, resolve_with};

const NS: &str = "media";
const URL: &str = "https://kopia.example.com:51515";
const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";

fn server_backend(trust: Value, password: Value) -> Value {
    json!({ "kopiaServer": {
        "url": URL,
        "trust": trust,
        "login": { "username": "kopiur", "hostname": "home", "passwordSecretRef": password },
    } })
}

fn repository(spec: Value) -> Value {
    json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": NS, "uid": "u1" },
        "spec": spec,
    })
}

fn snapshot() -> Value {
    json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": "db-1", "namespace": NS },
        "spec": {},
        "status": {
            "phase": "Succeeded",
            "snapshot": {
                "kopiaSnapshotID": "kdead",
                "identity": { "username": "db", "hostname": NS, "sourcePath": "/pvc/db" },
            },
            "resolved": { "repository": { "kind": "Repository", "name": "nas" } },
        },
    })
}

type Created = Arc<Mutex<Vec<Value>>>;

/// A cluster holding `repo`, the snapshot and the CA ConfigMap, which records the
/// Jobs it is asked to create.
fn cluster(repo: Value) -> (OpsCtx, Created) {
    let created = Created::default();
    let log = created.clone();
    let client = kopiur_testkit::routed_client(NS, move |req| {
        let found = |body: Value| (StatusCode::OK, body);
        match (req.method.as_str(), req.path.rsplit('/').next()) {
            ("POST", Some("jobs")) => {
                log.lock().unwrap().push(req.body.clone());
                (StatusCode::CREATED, req.body.clone())
            }
            ("GET", Some("db-1")) => found(snapshot()),
            ("GET", Some("nas")) => found(repo.clone()),
            ("GET", Some("kopia-ca")) => found(json!({
                "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": { "name": "kopia-ca", "namespace": NS },
                "data": { "ca.crt": PEM },
            })),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    });
    let ctx = OpsCtx {
        client,
        namespace: NS.into(),
        scope: crate::ctx::Scope::Namespace(NS.into()),
        field_manager: "test".into(),
    };
    (ctx, created)
}

/// The Job a session of the snapshot in `repo` creates.
async fn session_job(repo: Value) -> Job {
    let (ctx, created) = cluster(repo);
    let target = resolve_with(
        &ctx,
        NS,
        "db-1",
        &OperatorNamespace::Known("kopiur".into()),
        SessionTransport::Pod,
    )
    .await
    .expect("the snapshot resolves");
    create_session_job(
        &ctx,
        &target,
        Duration::from_secs(60),
        &session_labels(target.repo.kind, &target.repo.name),
        &MoverImageSource::Fixed("mover".into()),
        &TracingProgress,
    )
    .await
    .expect("the session Job is created");
    let job = created.lock().unwrap().remove(0);
    serde_json::from_value(job).expect("a Job")
}

/// The one container of `job`, as JSON.
fn container(job: &Job) -> Value {
    let pod = job.spec.as_ref().unwrap().template.spec.as_ref().unwrap();
    serde_json::to_value(&pod.containers[0]).unwrap()
}

/// The value of the container's variable `name`.
fn env(container: &Value, name: &str) -> Option<Value> {
    container["env"]
        .as_array()?
        .iter()
        .find(|e| e["name"] == name)
        .cloned()
}

fn work_spec(container: &Value) -> Value {
    let spec = env(container, jobs::WORK_SPEC_ENV).expect("the work spec rides the env");
    // `$$` is the escape for a literal `$` in a container's env.
    let text = spec["value"].as_str().unwrap().replace("$$", "$");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn a_session_logs_in_as_the_configured_user() {
    let job = session_job(repository(json!({
        "backend": server_backend(
            json!({ "fingerprint": { "sha256": "AB".repeat(32) } }),
            json!({ "name": "kopia-login", "key": "password" }),
        ),
    })))
    .await;
    let c = container(&job);
    assert_eq!(
        work_spec(&c)["repository"],
        json!({ "kopiaServer": {
            "url": URL,
            "trust": { "fingerprint": { "sha256": "ab".repeat(32) } },
            "login": { "username": "kopiur", "hostname": "home" },
            "snapshotIdentity": "PerPolicy",
            "mode": "ReadWrite",
        } })
    );
    // The login's password, under the name kopia reads, for exec'd commands too.
    let password = env(&c, "KOPIA_PASSWORD").expect("the password is mapped");
    let source = &password["valueFrom"]["secretKeyRef"];
    assert_eq!(source["name"], "kopia-login");
    assert_eq!(source["key"], "password");
    assert_eq!(c["envFrom"][0]["secretRef"]["name"], "kopia-login");
    assert_eq!(c["envFrom"].as_array().unwrap().len(), 1);
    assert_eq!(
        env(&c, "SSL_CERT_FILE"),
        None,
        "a pinned certificate needs no CA"
    );
}

#[tokio::test]
async fn a_session_passes_on_that_the_repository_is_read_only() {
    let job = session_job(repository(json!({
        "backend": server_backend(json!({ "systemRoots": {} }), json!({ "name": "kopia-login" })),
        "mode": "ReadOnly",
    })))
    .await;
    let spec = work_spec(&container(&job));
    assert_eq!(spec["repository"]["kopiaServer"]["mode"], "ReadOnly");
}

#[tokio::test]
async fn a_session_carries_the_ca_bundle_and_every_command_in_it_can_find_it() {
    let job = session_job(repository(json!({
        "backend": server_backend(
            json!({ "caBundle": { "name": "kopia-ca" } }),
            json!({ "name": "kopia-login" }),
        ),
    })))
    .await;
    let c = container(&job);
    let trust = &work_spec(&c)["repository"]["kopiaServer"]["trust"]["caBundle"];
    assert_eq!(trust["pem"], PEM);
    // kopia does not store it, so exec'd reads depend on the container's environment.
    assert_eq!(env(&c, "SSL_CERT_FILE").unwrap()["value"], trust["file"]);
}

#[tokio::test]
async fn a_missing_ca_bundle_names_the_field_that_asks_for_it() {
    let (ctx, _) = cluster(repository(json!({
        "backend": server_backend(
            json!({ "caBundle": { "name": "gone", "key": "root.pem" } }),
            json!({ "name": "kopia-login" }),
        ),
    })));
    let known = OperatorNamespace::Known("kopiur".into());
    let msg = resolve_with(&ctx, NS, "db-1", &known, SessionTransport::Pod)
        .await
        .err()
        .expect("nothing to verify the server with")
        .to_string();
    assert!(msg.contains("trust.caBundle"), "{msg}");
    assert!(!msg.contains("tls.caBundleRef"), "{msg}");
    assert!(
        msg.contains("media/gone") && msg.contains("root.pem"),
        "{msg}"
    );
}

#[tokio::test]
async fn ending_a_session_needs_no_credentials() {
    // Neither a server nor a spec that cannot be opened may keep a session alive.
    for spec in [
        json!({ "backend": server_backend(json!({ "systemRoots": {} }), json!({ "name": "p" })) }),
        json!({ "backend": { "s3": { "bucket": "b" } } }),
    ] {
        let (ctx, _) = cluster(repository(spec));
        let repo = resolve_repo(&ctx, RepositoryKind::Repository, "nas")
            .await
            .expect("only the repository's name and place are needed");
        assert_eq!(repo.name, "nas");
        assert_eq!(repo.namespace.as_deref(), Some(NS));
    }
}
