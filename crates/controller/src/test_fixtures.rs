//! Policies and repositories shared by the identity tests of several modules.

use kopiur_api::SnapshotPolicy;
use kopiur_api::common::{IdentityDefaults, RepositoryKind};
use serde_json::{Value, json};

use crate::io::ResolvedRepository;

/// `SnapshotPolicy billing/<name>` with these `spec.sources`.
pub(crate) fn policy(name: &str, sources: Value) -> SnapshotPolicy {
    serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": "billing" },
        "spec": { "repository": { "name": "nas" }, "sources": sources },
    }))
    .expect("policy fixture")
}

/// A `stream` source writing `dump.sql`.
pub(crate) fn stream_source() -> Value {
    json!([{ "stream": { "fileName": "dump.sql", "workloadExec": {
        "podSelector": { "matchLabels": { "app": "pg" } }, "command": ["pg_dumpall"] } } }])
}

/// A `pvcSelector` source.
pub(crate) fn selector_source() -> Value {
    json!([{ "pvcSelector": { "labelSelector": { "matchLabels": { "backup": "yes" } } } }])
}

/// `Repository billing/nas` on direct storage.
pub(crate) fn direct_repo() -> ResolvedRepository {
    let mut repo = repo(json!({ "s3": { "bucket": "b" } }));
    let password = json!({ "passwordSecretRef": { "name": "pw" } });
    repo.encryption = Some(serde_json::from_value(password).expect("encryption fixture"));
    repo
}

/// `Repository billing/nas` behind a kopia server, logging in as
/// `kopiur@cluster-a`. `mode` is its `snapshotIdentity`.
pub(crate) fn server_repo(mode: &str) -> ResolvedRepository {
    server_repo_as("cluster-a", mode)
}

/// [`server_repo`], logging in as `kopiur@<login_host>`.
pub(crate) fn server_repo_as(login_host: &str, mode: &str) -> ResolvedRepository {
    repo(json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": login_host,
                   "passwordSecretRef": { "name": "login" } },
        "snapshotIdentity": mode,
    } }))
}

/// `repo`, whose policies default to the hostname `<namespace>.east`.
pub(crate) fn in_cluster_east(mut repo: ResolvedRepository) -> ResolvedRepository {
    repo.identity_defaults = Some(IdentityDefaults {
        cluster: Some("east".into()),
        ..Default::default()
    });
    repo
}

fn repo(backend: Value) -> ResolvedRepository {
    ResolvedRepository {
        kind: RepositoryKind::Repository,
        backend: serde_json::from_value(backend).expect("backend fixture"),
        encryption: None,
        repo_namespace: Some("billing".into()),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        credential_projection_allowed: false,
        mode: Default::default(),
        owner_ref: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
            name: "nas".into(),
            uid: "uid-nas".into(),
            ..Default::default()
        },
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: None,
        refused: None,
        unique_id: None,
    }
}

/// `repo` under another name.
pub(crate) fn named(name: &str, mut repo: ResolvedRepository) -> ResolvedRepository {
    repo.owner_ref.name = name.into();
    repo.owner_ref.uid = format!("uid-{name}");
    repo
}

/// Every write a [`recording_context`] saw: `(method, path, body)`.
pub(crate) type Writes = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

/// A context whose API server holds `objects` (each found by its `metadata.name` at
/// the end of a path, and in the LIST its plural names), and records the writes.
pub(crate) fn recording_context(
    objects: Vec<(&'static str, Value)>,
) -> (crate::context::Context, Writes) {
    let writes = Writes::default();
    let log = writes.clone();
    let client = kopiur_testkit::routed_client("billing", move |req| {
        let path = req.path.trim_end_matches("/status");
        let found = objects.iter().find(|(plural, object)| {
            let name = object["metadata"]["name"].as_str().unwrap_or_default();
            path.ends_with(&format!("/{plural}/{name}"))
        });
        if req.method != "GET" {
            let write = (req.method.clone(), req.path.clone(), req.body.clone());
            log.lock().unwrap().push(write);
            let body = found.map_or_else(|| req.body.clone(), |(_, o)| o.clone());
            return (http::StatusCode::OK, body);
        }
        if let Some((_, object)) = found {
            return (http::StatusCode::OK, object.clone());
        }
        let listed: Vec<&Value> = objects
            .iter()
            .filter(|(plural, _)| path.ends_with(&format!("/{plural}")))
            .map(|(_, object)| object)
            .collect();
        let is_list = !listed.is_empty()
            || ["jobs", "pods", "snapshots", "persistentvolumeclaims"]
                .iter()
                .any(|plural| path.ends_with(&format!("/{plural}")));
        match is_list {
            true => (
                http::StatusCode::OK,
                json!({ "metadata": {}, "items": listed }),
            ),
            false => (
                http::StatusCode::NOT_FOUND,
                kopiur_testkit::not_found_body(),
            ),
        }
    });
    (crate::context::Context::test_context(client), writes)
}

/// The last written condition of `type_`, as `(status, reason, message)`.
pub(crate) fn written_condition(writes: &Writes, type_: &str) -> Option<(String, String, String)> {
    let writes = writes.lock().unwrap();
    writes.iter().rev().find_map(|(_, path, body)| {
        if !path.ends_with("/status") {
            return None;
        }
        let conditions = body["status"]["conditions"].as_array()?;
        let c = conditions.iter().find(|c| c["type"] == type_)?;
        let field = |name: &str| c[name].as_str().unwrap_or_default().to_string();
        Some((field("status"), field("reason"), field("message")))
    })
}
