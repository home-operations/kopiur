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

pub(super) const PIN: &str = "kopia-server:https://kopia:51515";
const LONG_AHEAD: &str = "2999-01-01T00:00:00Z";

/// What the cluster holds besides the repository.
#[derive(Clone, Default)]
pub(super) struct Cluster {
    /// The `resourceVersion` of the login's Secret now, in every namespace.
    pub(super) secret: &'static str,
    /// Another one for the Secret of that name in the namespace `vault`.
    pub(super) vault: Option<&'static str>,
    /// The one the finished discovery Job logged in with, and its result.
    pub(super) finished: Option<(&'static str, Value)>,
    /// More annotations of that Job.
    pub(super) stamped: Value,
    /// The PEM text in the `ConfigMap` `ca`.
    pub(super) ca: Option<&'static str>,
}

/// One reconcile. Returns every write but Events.
pub(super) async fn pass<R: RepoObject>(repo: &R, cluster: Cluster) -> Vec<(String, Value)> {
    let mut writes = pass_with_events(repo, cluster).await;
    writes.retain(|(line, _)| !line.contains("/events"));
    writes
}

/// One reconcile. Returns every write.
pub(super) async fn pass_with_events<R: RepoObject>(
    repo: &R,
    cluster: Cluster,
) -> Vec<(String, Value)> {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let object = serde_json::to_value(repo).unwrap();
    let job = crate::naming::discovery_job_name(&repo.name_any());
    let client = fixtures::recording_client(log.clone(), move |method, path| {
        let ok = |body: Value| (StatusCode::OK, body);
        let name = path.rsplit('/').next().unwrap_or_default();
        match (method, &cluster.finished) {
            ("GET", Some((version, _))) if path.ends_with(&format!("/jobs/{job}")) => {
                let mut annotations = json!({
                    crate::consts::BOOTSTRAP_GENERATION_ANNOTATION: "3",
                    crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION: version });
                if let Some(more) = cluster.stamped.as_object() {
                    annotations.as_object_mut().unwrap().extend(more.clone());
                }
                ok(json!({
                    "metadata": { "name": name, "annotations": annotations },
                    "status": { "completionTime": "2026-12-01T00:00:00Z",
                                "conditions": [{ "type": "Complete", "status": "True" }] } }))
            }
            ("GET", Some((_, result))) if path.ends_with(&format!("/configmaps/{job}")) => {
                let key = kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;
                let data = match result {
                    Value::Null => json!({}),
                    result => json!({ key: result.to_string() }),
                };
                ok(json!({ "metadata": { "name": name }, "data": data }))
            }
            ("GET", _) if path.ends_with("/secrets/login") => {
                let vault = cluster
                    .vault
                    .filter(|_| path.contains("/namespaces/vault/"));
                ok(json!({ "metadata": { "name": name,
                    "resourceVersion": vault.unwrap_or(cluster.secret) } }))
            }
            ("GET", _) if path.ends_with("/configmaps/ca") => match cluster.ca {
                Some(pem) => ok(json!({ "metadata": { "name": name }, "data": { "ca.crt": pem } })),
                None => fixtures::not_found(),
            },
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
        .filter(|s| !s.line.starts_with("GET "))
        .map(|s| (s.line.clone(), s.body.clone()))
        .collect()
}

/// Run the same case on both kinds.
pub(super) async fn both(
    status: Value,
    cluster: Cluster,
    check: impl Fn(&str, Vec<(String, Value)>),
) {
    let repo = fixtures::namespaced(server_spec(), status.clone());
    check("Repository", pass(&repo, cluster.clone()).await);
    let repo = fixtures::cluster(server_spec(), status);
    check("ClusterRepository", pass(&repo, cluster).await);
}

pub(super) fn ready(extra: Value) -> Value {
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
pub(super) fn launched(writes: &[(String, Value)]) -> Option<&Value> {
    let mut jobs = writes.iter().filter(|(line, body)| {
        line.contains("/jobs/") && line.starts_with("PATCH") && body["kind"] == "Job"
    });
    jobs.next().map(|(_, body)| body)
}

/// All status patches of the pass, later ones over earlier ones.
pub(super) fn status(writes: &[(String, Value)]) -> Value {
    let mut merged = json!({});
    for (line, body) in writes {
        if let (true, Some(fields)) = (line.ends_with("/status"), body["status"].as_object()) {
            merged.as_object_mut().unwrap().extend(fields.clone());
        }
    }
    merged
}

pub(super) fn condition(status: &Value, type_: &str) -> (String, String, String) {
    let all = status["conditions"].as_array().expect("conditions");
    let c = all.iter().find(|c| c["type"] == type_).expect(type_);
    let field = |f: &str| c[f].as_str().unwrap_or_default().to_string();
    (field("status"), field("reason"), field("message"))
}

pub(super) fn failed(class: &str) -> Value {
    // The mover passes kopia's words on, which never say what to do.
    let message = format!("kopia failed (exit code 1, class {class}): error establishing session");
    json!({ "success": false, "failure": { "kopiaErrorClass": class, "message": message,
                                           "retryRecommended": false } })
}

pub(super) fn succeeded() -> Value {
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
        ..Cluster::default()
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
        ..Cluster::default()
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
        ..Cluster::default()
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
            ..Cluster::default()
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
    let refused = ready(json!({ "phase": "Failed" }));
    let failed_job = |secret| Cluster {
        secret,
        finished: Some(("1", failed("ServerAccessDenied"))),
        ..Cluster::default()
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
    both(refused, no_job("2"), |kind, writes| {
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
        // Backups go on meanwhile: most changes of a Secret do not change the password.
        assert_eq!(status(&writes).get("phase"), None, "{kind}");
    })
    .await;
}

/// `spec.server` beside a kopia server is refused by validation, so there is no web UI to
/// host. An object stored without the webhook gets none either, and not one request is
/// made to look for the leftovers of one.
#[tokio::test]
async fn no_web_ui_is_hosted_for_a_server() {
    let mut spec = server_spec();
    spec["server"] = json!({ "enabled": true, "namespace": "ui" });
    let observed = json!({ "server": { "namespace": "ui" } });
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let client = fixtures::recording_client(log.clone(), |_, _| fixtures::not_found());
    let ctx = Context::test_context(client.clone());

    let repo = fixtures::cluster(spec.clone(), observed.clone());
    let api = repo.api(&client);
    crate::cluster_repository::reconcile_cluster_server(&ctx, &repo, "shared", &api)
        .await
        .expect("nothing to do");
    spec["server"].as_object_mut().unwrap().remove("namespace");
    let repo = fixtures::namespaced(spec, observed);
    crate::repository::reconcile_repository_server(&ctx, &repo, "billing", "nas")
        .await
        .expect("nothing to do");
    assert_eq!(fixtures::lines(&log), Vec::<String>::new());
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
        ..Cluster::default()
    };
    let writes = pass(&repo, connected).await;
    assert_eq!(status(&writes)["uniqueId"], PIN);
}
