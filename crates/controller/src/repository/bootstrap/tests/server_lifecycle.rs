//! A repository behind a kopia server through whole bootstrap passes, on both kinds:
//! first connect, outage, refused login, changed certificate, changed password.

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::ResourceExt;
use serde_json::{Value, json};

use super::server::server_spec;
use crate::context::Context;
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures::{self, Log};

const PIN: &str = "kopia-server:https://kopia:51515";
const LONG_AHEAD: &str = "2999-01-01T00:00:00Z";

/// What the cluster holds besides the repository.
#[derive(Clone, Default)]
struct Cluster {
    /// The `resourceVersion` of the login's Secret now.
    secret: &'static str,
    /// The one the finished discovery Job logged in with, and its result.
    finished: Option<(&'static str, Value)>,
}

/// One reconcile. Returns every write but Events.
async fn pass<R: RepoObject>(repo: &R, cluster: Cluster) -> Vec<(String, Value)> {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let object = serde_json::to_value(repo).unwrap();
    let job = crate::naming::discovery_job_name(&repo.name_any());
    let client = fixtures::recording_client(log.clone(), move |method, path| {
        let ok = |body: Value| (StatusCode::OK, body);
        let name = path.rsplit('/').next().unwrap_or_default();
        match (method, &cluster.finished) {
            ("GET", Some((version, _))) if path.ends_with(&format!("/jobs/{job}")) => ok(json!({
                "metadata": { "name": name, "annotations": {
                    crate::consts::BOOTSTRAP_GENERATION_ANNOTATION: "3",
                    crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION: version } },
                "status": { "completionTime": "2026-12-01T00:00:00Z",
                            "conditions": [{ "type": "Complete", "status": "True" }] } })),
            ("GET", Some((_, result))) if path.ends_with(&format!("/configmaps/{job}")) => {
                let key = kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;
                ok(json!({ "metadata": { "name": name }, "data": { key: result.to_string() } }))
            }
            ("GET", _) if path.ends_with("/secrets/login") => ok(json!({
                "metadata": { "name": name, "resourceVersion": cluster.secret } })),
            ("GET", _) if path.ends_with("/snapshots") => {
                ok(json!({ "metadata": {}, "items": [] }))
            }
            ("DELETE", _) => {
                ok(json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }))
            }
            _ if path.contains("repositories/") => ok(object.clone()),
            ("GET", _) => fixtures::not_found(),
            _ => ok(json!({ "metadata": { "name": name } })),
        }
    });
    let mut ctx = Context::test_context(client.clone());
    ctx.operator_namespace = Some("kopiur-system".into());
    ctx.maintenance_synced
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let api = repo.api(&client);
    let backend = repo.any().spec_backend().clone();
    let name = repo.name_any();
    super::super::bootstrap_via_mover(&ctx, repo, &name, &api, &backend)
        .await
        .expect("the pass succeeds");
    let log = log.lock().unwrap();
    log.iter()
        .filter(|s| !s.line.starts_with("GET ") && !s.line.contains("/events"))
        .map(|s| (s.line.clone(), s.body.clone()))
        .collect()
}

/// Run the same case on both kinds.
async fn both(status: Value, cluster: Cluster, check: impl Fn(&str, Vec<(String, Value)>)) {
    let repo = fixtures::namespaced(server_spec(), status.clone());
    check("Repository", pass(&repo, cluster.clone()).await);
    let repo = fixtures::cluster(server_spec(), status);
    check("ClusterRepository", pass(&repo, cluster).await);
}

fn ready(extra: Value) -> Value {
    let mut status = json!({
        "phase": "Ready", "uniqueId": PIN, "observedGeneration": 3,
        "resolvedCredentialVersion": "1",
        "health": { "lastProbeAt": LONG_AHEAD }, "catalog": { "lastRefreshAt": LONG_AHEAD },
        "conditions": [{ "type": "BackendReachable", "status": "True", "reason": "Reachable",
                         "message": "", "lastTransitionTime": "2026-01-01T00:00:00Z" }],
    });
    status
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    status
}

/// The Job that was created, if one was.
fn launched(writes: &[(String, Value)]) -> Option<&Value> {
    let mut jobs = writes.iter().filter(|(line, body)| {
        line.contains("/jobs/") && line.starts_with("PATCH") && body["kind"] == "Job"
    });
    jobs.next().map(|(_, body)| body)
}

/// All status patches of the pass, later ones over earlier ones.
fn status(writes: &[(String, Value)]) -> Value {
    let mut merged = json!({});
    for (line, body) in writes {
        if let (true, Some(fields)) = (line.ends_with("/status"), body["status"].as_object()) {
            merged.as_object_mut().unwrap().extend(fields.clone());
        }
    }
    merged
}

fn condition(status: &Value, type_: &str) -> (String, String, String) {
    let all = status["conditions"].as_array().expect("conditions");
    let c = all.iter().find(|c| c["type"] == type_).expect(type_);
    let field = |f: &str| c[f].as_str().unwrap_or_default().to_string();
    (field("status"), field("reason"), field("message"))
}

fn failed(class: &str) -> Value {
    let message = kopiur_kopia::KopiaErrorClass::from_label(class).summary();
    json!({ "success": false, "failure": { "kopiaErrorClass": class, "message": message,
                                           "retryRecommended": false } })
}

fn succeeded() -> Value {
    json!({ "success": true, "uniqueId": PIN, "created": false, "snapshotCount": 0 })
}

/// The first Job asks for nothing a server refuses, logs in with the login's password,
/// and is given no way to create.
#[tokio::test]
async fn the_first_connect_only_reads() {
    let cluster = Cluster {
        secret: "1",
        ..Cluster::default()
    };
    both(json!({}), cluster, |kind, writes| {
        let job = launched(&writes).unwrap_or_else(|| panic!("{kind}: no Job in {writes:?}"));
        let container = &job["spec"]["template"]["spec"]["containers"][0];
        let env = container["env"].as_array().unwrap();
        let spec: kopiur_mover::workspec::MoverWorkSpec = env
            .iter()
            .find_map(|e| serde_json::from_str(e["value"].as_str()?).ok())
            .expect("a work spec the mover accepts");
        let kopiur_mover::workspec::Operation::BootstrapRepository(op) = &spec.operation else {
            panic!("{kind}: {spec:?}")
        };
        assert_eq!(op.storage_setting(), None, "{kind}");
        assert_eq!(spec.throttle, Default::default(), "{kind}");
        let connect = serde_json::to_value(&spec.repository).unwrap();
        assert_eq!(connect["kopiaServer"]["mode"], "ReadWrite", "{kind}");
        let password = env.iter().find(|e| e["name"] == "KOPIA_PASSWORD").unwrap();
        let secret = &password["valueFrom"]["secretKeyRef"];
        assert_eq!(
            (&secret["name"], &secret["key"]),
            (&json!("login"), &json!("password")),
            "{kind}"
        );
        assert_eq!(status(&writes)["phase"], "Initializing", "{kind}");
    })
    .await;
}

#[tokio::test]
async fn a_connect_that_works_is_ready_and_leaves_maintenance_to_the_server() {
    let cluster = Cluster {
        secret: "1",
        finished: Some(("1", succeeded())),
    };
    both(json!({}), cluster, |kind, writes| {
        let status = status(&writes);
        assert_eq!(status["phase"], "Ready", "{kind}");
        assert_eq!(status["uniqueId"], PIN, "{kind}");
        assert_eq!(status["resolvedCredentialVersion"], "1", "{kind}");
        assert_eq!(condition(&status, "Ready").0, "True", "{kind}");
        assert_eq!(
            condition(&status, "MaintenanceConfigured").1,
            "ManagedByServer",
            "{kind}"
        );
        assert_eq!(status["catalog"]["coverage"], "Partial", "{kind}");
        let touched = writes
            .iter()
            .any(|(line, _)| line.contains("/maintenances"));
        assert!(!touched, "{kind}: {writes:?}");
    })
    .await;
}

/// Three failed probes later the repository is `Degraded`, and the next connect that
/// works makes it `Ready` again without anybody doing anything.
#[tokio::test]
async fn an_outage_degrades_and_the_next_connect_recovers() {
    let probing = |failures: i64| {
        ready(json!({ "health": { "lastProbeAt": "2026-01-01T00:00:00Z",
            "probeAttemptAt": chrono::Utc::now().to_rfc3339(),
            "consecutiveProbeFailures": failures } }))
    };
    let outage = || Cluster {
        secret: "1",
        finished: Some(("1", failed("RepositoryUnavailable"))),
    };
    both(probing(0), outage(), |kind, writes| {
        assert_eq!(status(&writes)["phase"], "Ready", "{kind}: one blip");
    })
    .await;
    both(probing(2), outage(), |kind, writes| {
        let status = status(&writes);
        assert_eq!(status["phase"], "Degraded", "{kind}");
        assert_eq!(
            condition(&status, "Ready").1,
            "BackendUnreachable",
            "{kind}"
        );
        assert!(status.get("uniqueId").is_none(), "{kind}: the pin stays");
    })
    .await;

    let degraded = ready(json!({ "phase": "Degraded",
        "health": { "lastProbeAt": "2026-01-01T00:00:00Z", "consecutiveProbeFailures": 3 } }));
    let nothing_running = Cluster {
        secret: "1",
        ..Cluster::default()
    };
    both(degraded.clone(), nothing_running, |kind, writes| {
        assert!(launched(&writes).is_some(), "{kind}: retries by itself");
        assert_eq!(status(&writes)["phase"], "Degraded", "{kind}");
    })
    .await;
    let back = Cluster {
        secret: "1",
        finished: Some(("1", succeeded())),
    };
    both(degraded, back, |kind, writes| {
        assert_eq!(status(&writes)["phase"], "Ready", "{kind}");
    })
    .await;
}

/// A refusal is no blip and no outage: the first one shows, under its own name and with
/// what to do.
#[tokio::test]
async fn a_refusal_shows_at_once_and_says_what_it_is() {
    let probing = ready(json!({ "health": { "lastProbeAt": "2026-01-01T00:00:00Z",
        "probeAttemptAt": chrono::Utc::now().to_rfc3339() } }));
    let retrying = ready(json!({ "phase": "Degraded" }));
    for (class, advice) in [
        ("ServerAccessDenied", "password"),
        ("ServerCertificateUntrusted", "fingerprint"),
    ] {
        let refused = Cluster {
            secret: "1",
            finished: Some(("1", failed(class))),
        };
        both(probing.clone(), refused.clone(), |kind, writes| {
            let status = status(&writes);
            assert_eq!(status["phase"], "Degraded", "{kind} {class}");
            for type_ in ["Ready", "BackendReachable"] {
                let (state, reason, message) = condition(&status, type_);
                assert_eq!(
                    (state.as_str(), reason.as_str()),
                    ("False", class),
                    "{kind}"
                );
                assert!(message.contains(advice), "{kind} {type_}: {message}");
            }
        })
        .await;
        both(retrying.clone(), refused, |kind, writes| {
            let status = status(&writes);
            assert_eq!(status["phase"], "Failed", "{kind} {class}");
            let (_, reason, message) = condition(&status, "Ready");
            assert_eq!(reason, class, "{kind}");
            assert!(message.contains(advice), "{kind}: {message}");
        })
        .await;
    }
}

/// The user corrects the Secret. The Job that failed with the old one goes at once, not
/// after its TTL, and the next pass connects.
#[tokio::test]
async fn a_corrected_password_is_tried_at_once() {
    let mut refused = ready(json!({ "phase": "Failed" }));
    let failed_job = |secret| Cluster {
        secret,
        finished: Some(("1", failed("ServerAccessDenied"))),
    };
    let deletes = |writes: &[(String, Value)]| {
        let mut lines = writes.iter().map(|(line, _)| line);
        lines.any(|l| l.starts_with("DELETE") && l.contains("/jobs/"))
    };
    both(refused.clone(), failed_job("1"), |kind, writes| {
        assert!(!deletes(&writes), "{kind}: nothing changed");
    })
    .await;
    both(refused.clone(), failed_job("2"), |kind, writes| {
        assert!(deletes(&writes), "{kind}: {writes:?}");
    })
    .await;
    let no_job = |secret| Cluster {
        secret,
        ..Cluster::default()
    };
    both(refused.clone(), no_job("2"), |kind, writes| {
        assert!(launched(&writes).is_some(), "{kind}");
    })
    .await;

    // On a repository that is Ready, a rotated password is checked right away as well.
    both(ready(json!({})), no_job("1"), |kind, writes| {
        assert!(launched(&writes).is_none(), "{kind}: steady");
    })
    .await;
    both(ready(json!({})), no_job("2"), |kind, writes| {
        assert!(launched(&writes).is_some(), "{kind}: {writes:?}");
        // Strict, so a wrong one is reported as what it is.
        assert_eq!(status(&writes)["phase"], "Initializing", "{kind}");
    })
    .await;

    // But not over and over while the server is away.
    refused = ready(json!({ "health": { "consecutiveProbeFailures": 1,
        "lastProbeAt": chrono::Utc::now().to_rfc3339() } }));
    both(refused, no_job("2"), |kind, writes| {
        assert!(launched(&writes).is_none(), "{kind}: {writes:?}");
    })
    .await;
}

/// After the acknowledgement the new URL is connected to and pinned, although the parked
/// pass already recorded the generation.
#[tokio::test]
async fn an_acknowledged_url_is_checked_and_then_pinned() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    let mut repo = fixtures::namespaced(
        server_spec(),
        ready(json!({ "uniqueId": "kopia-server:https://old:51515" })),
    );
    repo.metadata.annotations = Some([(key.into(), "https://kopia:51515".into())].into());
    let nothing = Cluster {
        secret: "1",
        ..Cluster::default()
    };
    let writes = pass(&repo, nothing).await;
    assert!(launched(&writes).is_some(), "{writes:?}");

    let mut repo = serde_json::to_value(&repo).unwrap();
    repo["status"]["phase"] = json!("Initializing");
    let repo: kopiur_api::Repository = serde_json::from_value(repo).unwrap();
    let connected = Cluster {
        secret: "1",
        finished: Some(("1", succeeded())),
    };
    let writes = pass(&repo, connected).await;
    assert_eq!(status(&writes)["uniqueId"], PIN);
}
