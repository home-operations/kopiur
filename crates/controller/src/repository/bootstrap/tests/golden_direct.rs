//! Everything a bootstrap pass writes for a repository on direct storage: the Job, its
//! `ConfigMap`, and each status patch. The golden file was written by the operator from
//! before repositories could be behind a kopia server.
//!
//! `KOPIUR_BLESS=1` rewrites it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::ResourceExt;
use serde_json::{Value, json};

use crate::context::Context;
use crate::repository::bootstrap::bootstrap_via_mover;
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures::{self, Log};

/// What a finished discovery Job left behind, or nothing.
type Finished = Option<Value>;

/// `(case, spec, status, the result of a finished Job)`.
fn cases() -> Vec<(&'static str, Value, Value, Finished)> {
    let ready = |extra: Value| {
        let mut status = json!({
            "phase": "Ready", "uniqueId": "9f3a", "observedGeneration": 3,
            "resolvedCredentialVersion": "1",
        });
        status
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        status
    };
    let settings = json!({
        "create": { "enabled": true, "splitter": "DYNAMIC-4M-BUZHASH" },
        "parameters": { "epoch": { "minDuration": "6h" } },
        "moverDefaults": { "throttle": { "uploadBytesPerSecond": 1024 } },
    });
    let failed = |class: &str| {
        json!({ "success": false, "failure": {
            "kopiaErrorClass": class, "message": format!("{class} happened"),
            "retryRecommended": false } })
    };
    vec![
        ("first bootstrap", settings.clone(), json!({}), None),
        (
            "maintenance off, read-only, create off",
            json!({ "maintenance": { "enabled": false }, "mode": "ReadOnly",
                    "create": { "enabled": false } }),
            json!({}),
            None,
        ),
        ("health probe", settings.clone(), ready(json!({})), None),
        (
            "steady",
            json!({}),
            ready(json!({ "health": { "lastProbeAt": "2999-01-01T00:00:00Z" },
                          "catalog": { "lastRefreshAt": "2999-01-01T00:00:00Z" } })),
            None,
        ),
        (
            "retry while degraded",
            settings,
            ready(json!({ "phase": "Degraded" })),
            None,
        ),
        (
            "connected",
            json!({}),
            json!({}),
            Some(
                json!({ "success": true, "uniqueId": "9f3a", "created": true,
                         "indexBlobCount": 12 }),
            ),
        ),
        (
            "a probe that found another repository",
            json!({}),
            ready(json!({ "health": { "probeAttemptAt": "2999-01-01T00:00:00Z" } })),
            Some(json!({ "success": true, "uniqueId": "other", "created": false })),
        ),
        (
            "outage",
            json!({}),
            ready(json!({ "phase": "Degraded" })),
            Some(failed("RepositoryUnavailable")),
        ),
        (
            "refused by the storage",
            json!({}),
            ready(json!({ "phase": "Degraded" })),
            Some(failed("AccessDenied")),
        ),
    ]
}

fn backend_spec(extra: Value) -> Value {
    let mut spec = json!({ "backend": { "s3": { "bucket": "b",
        "auth": { "secretRef": { "name": "keys", "namespace": null } } } } });
    spec.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    spec
}

/// One pass, and every write it made.
async fn writes<R: RepoObject>(repo: R, finished: Finished) -> Vec<Value> {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let object = serde_json::to_value(&repo).unwrap();
    let job = crate::naming::discovery_job_name(&repo.name_any());
    let client = fixtures::recording_client(log.clone(), move |method, path| {
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        let found = |extra: Value| {
            let mut found = json!({ "metadata": { "name": name, "resourceVersion": "1" } });
            found
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            (StatusCode::OK, found)
        };
        match (method, &finished) {
            ("GET", Some(_)) if path.ends_with(&format!("/jobs/{job}")) => {
                let annotations = json!({
                    crate::consts::BOOTSTRAP_GENERATION_ANNOTATION: "3",
                    crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION: "1",
                });
                found(
                    json!({ "metadata": { "name": name, "annotations": annotations },
                            "status": { "completionTime": "2026-12-01T00:00:00Z", "conditions": [
                                { "type": "Complete", "status": "True" }] } }),
                )
            }
            ("GET", Some(result)) if path.ends_with(&format!("/configmaps/{job}")) => {
                let key = kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;
                found(json!({ "data": { key: result.to_string() } }))
            }
            ("GET", _) if path.contains("/secrets/") && !path.contains("-creds-") => {
                found(json!({}))
            }
            ("GET", _) if path.contains("/secrets") => fixtures::not_found(),
            ("GET", _) if path.contains("repositories/") => (StatusCode::OK, object.clone()),
            ("GET", _) => fixtures::not_found(),
            ("DELETE", _) => (
                StatusCode::OK,
                json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
            ),
            _ if path.contains("repositories/") => (StatusCode::OK, object.clone()),
            _ => found(json!({})),
        }
    });
    let mut ctx = Context::test_context(client.clone());
    ctx.operator_namespace = Some("kopiur-system".into());
    ctx.maintenance_synced
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let api = repo.api(&client);
    let backend = repo.any().spec_backend().clone();
    let action = bootstrap_via_mover(&ctx, &repo, &repo.name_any(), &api, &backend).await;
    let mut seen: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|s| !s.line.starts_with("GET ") && !s.line.contains("/events"))
        .map(|s| json!({ "request": s.line, "body": s.body }))
        .collect();
    seen.push(json!({ "action": format!("{:?}", action.expect("the pass succeeds")) }));
    seen.into_iter().map(without_times).collect()
}

/// Every time that is not one of the fixture's, replaced.
fn without_times(value: Value) -> Value {
    match value {
        Value::String(s) => {
            let time = chrono::DateTime::parse_from_rfc3339(&s).ok();
            let now = chrono::Utc::now();
            match time {
                Some(t) if (now - t.to_utc()).abs() < chrono::Duration::minutes(10) => {
                    json!("<now>")
                }
                _ => Value::String(s),
            }
        }
        Value::Array(all) => all.into_iter().map(without_times).collect(),
        Value::Object(all) => all
            .into_iter()
            .map(|(k, v)| (k, without_times(v)))
            .collect(),
        other => other,
    }
}

#[tokio::test]
async fn a_bootstrap_on_direct_storage_writes_what_it_always_did() {
    let mut seen: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (case, spec, status, finished) in cases() {
        let mut spec = backend_spec(spec);
        let repo = fixtures::namespaced(spec.clone(), status.clone());
        seen.insert(
            format!("Repository: {case}"),
            writes(repo, finished.clone()).await,
        );
        spec["backend"]["s3"]["auth"]["secretRef"]["namespace"] = json!("kopia-system");
        let repo = fixtures::cluster(spec, status);
        seen.insert(
            format!("ClusterRepository: {case}"),
            writes(repo, finished).await,
        );
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/repository/bootstrap/tests/golden_direct.json");
    if std::env::var_os("KOPIUR_BLESS").is_some() {
        let text = serde_json::to_string_pretty(&seen).unwrap();
        std::fs::write(&file, text + "\n").unwrap();
    }
    let golden: BTreeMap<String, Vec<Value>> =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        seen.keys().collect::<Vec<_>>(),
        golden.keys().collect::<Vec<_>>()
    );
    for (case, writes) in &seen {
        assert_eq!(
            serde_json::to_string_pretty(writes).unwrap(),
            serde_json::to_string_pretty(&golden[case]).unwrap(),
            "{case}"
        );
    }
}
