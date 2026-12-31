use super::*;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kube::Api;

use kopiur_api::Maintenance;
use kopiur_kopia::MaintenanceMode;

use crate::snapshot_schedule::SLOT_REQUEUE_CAP as REQUEUE_CAP;

use crate::snapshot_schedule::{jitter_defaults, tz_defaults};

use kopiur_api::common::{CronSpec, RepositoryKind, RepositoryRef};

use kopiur_api::maintenance::RunStatus;

use kopiur_api::{MaintenanceSpec, MaintenanceStatus, Ownership, TakeoverPolicy};

fn maint_with(quick_cron: &str, full_cron: &str, status: Option<MaintenanceStatus>) -> Maintenance {
    let mut m = Maintenance::new(
        "nas-primary",
        MaintenanceSpec {
            repository: RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "nas-primary".into(),
                namespace: None,
            },
            schedule: kopiur_api::MaintenanceSchedule {
                quick: CronSpec {
                    cron: quick_cron.into(),
                    jitter: None,
                    timezone: None,
                },
                full: CronSpec {
                    cron: full_cron.into(),
                    jitter: None,
                    timezone: None,
                },
                timezone: None,
            },
            ownership: Ownership {
                owner: "kopiur/prod/nas-primary".into(),
                owner_aliases: Vec::new(),
                takeover_policy: TakeoverPolicy::Never,
            },
            mover: None,
            failure_policy: None,
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata.uid = Some("uid-maint-1".into());
    m.status = status;
    m
}

fn run_at(ts: &str) -> RunStatus {
    RunStatus {
        last_run_at: Some(ts.into()),
        ..Default::default()
    }
}

fn handled_at(ts: &str) -> RunStatus {
    RunStatus {
        last_handled_at: Some(ts.into()),
        ..Default::default()
    }
}

/// The PATCH log a [`recording_client`] fills: `(path, body)` in send order.
type PatchLog = std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>;

/// A mock apiserver for the #871 outcome tests: records every PATCH
/// `(path, body)`, echoes a Job for a Job path and the Maintenance otherwise,
/// and answers a GET of the Maintenance with `maint` (so live-condition reads
/// see its conditions); any other GET is a 404. With `fail_outcome_patch`, a
/// status patch carrying a `lastOutcome` fails with a 500 (a transient
/// apiserver error) — it is still logged, so ordering can be asserted.
fn recording_client(
    log: PatchLog,
    maint: serde_json::Value,
    fail_outcome_patch: bool,
) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let maint = maint.clone();
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let not_found = serde_json::json!({ "kind": "Status", "apiVersion": "v1",
                "status": "Failure", "reason": "NotFound", "code": 404 });
            let (status, body) = match method.as_str() {
                "PATCH" => {
                    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
                    log.lock().expect("log").push((path.clone(), body.clone()));
                    let st = &body["status"];
                    let is_outcome = ["quick", "full"]
                        .iter()
                        .any(|k| !st[k]["lastOutcome"].is_null());
                    if fail_outcome_patch && is_outcome {
                        let err = serde_json::json!({ "kind": "Status", "apiVersion": "v1",
                            "status": "Failure", "reason": "InternalError", "code": 500 });
                        (StatusCode::INTERNAL_SERVER_ERROR, err)
                    } else if path.contains("/jobs/") {
                        let job = serde_json::json!({ "apiVersion": "batch/v1", "kind": "Job",
                            "metadata": { "name": "j", "namespace": "apps" } });
                        (StatusCode::OK, job)
                    } else {
                        (StatusCode::OK, maint)
                    }
                }
                "GET" if path.contains("/maintenances/") => (StatusCode::OK, maint),
                _ => (StatusCode::NOT_FOUND, not_found),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "apps")
}

/// The controlling `Maintenance` ownerReference [`spawn_maintenance_job`] puts
/// on its Jobs, for the CR whose uid is `uid`.
fn maint_owner_ref(uid: &str) -> serde_json::Value {
    serde_json::json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance", "name": "nas-primary", "uid": uid,
        "controller": true, "blockOwnerDeletion": false })
}

/// A bare Job named `name` owned (controller ownerRef) by `m`'s uid.
fn owned_job(name: &str, m: &Maintenance) -> Job {
    let uid = m.metadata.uid.as_deref().expect("fixture uid");
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": name, "ownerReferences": [maint_owner_ref(uid)] }
    }))
    .expect("job")
}

/// A finished maintenance mover Job as the apiserver returns it: labelled and
/// slot-annotated like [`spawn_maintenance_job`] makes it, `Complete` (with a
/// `completionTime`) when `succeeded`, else `Failed`, finishing at `finished`.
fn finished_job(
    name: &str,
    slot: DateTime<Utc>,
    succeeded: bool,
    finished: &str,
) -> serde_json::Value {
    let (cond, completion) = if succeeded {
        ("Complete", serde_json::json!(finished))
    } else {
        ("Failed", serde_json::Value::Null)
    };
    serde_json::json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": {
            "name": name, "namespace": "apps",
            "labels": maintenance_job_labels("nas-primary"),
            "ownerReferences": [maint_owner_ref("uid-maint-1")],
            "annotations": {
                crate::consts::MAINTENANCE_SLOT_ANNOTATION: slot.to_rfc3339(),
            },
        },
        "status": {
            "completionTime": completion,
            "conditions": [{ "type": cond, "status": "True", "lastTransitionTime": finished }],
        },
    })
}

/// A stateful mock apiserver holding `jobs`: LISTs and GETs them, merges a Job
/// PATCH's annotations into the stored Job (so a stamp is visible to the next
/// read, as on a real apiserver), answers a Maintenance GET/PATCH with `maint`,
/// and records every PATCH `(path, body)` in `log`.
fn jobs_client(
    jobs: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    log: PatchLog,
    maint: serde_json::Value,
) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (jobs, log, maint) = (jobs.clone(), log.clone(), maint.clone());
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let not_found = serde_json::json!({ "kind": "Status", "apiVersion": "v1",
                "status": "Failure", "reason": "NotFound", "code": 404 });
            let job_name = path.split("/jobs/").nth(1).map(str::to_string);
            let mut jobs = jobs.lock().expect("jobs");
            let find = |jobs: &mut Vec<serde_json::Value>, n: &str| {
                jobs.iter_mut().position(|j| j["metadata"]["name"] == n)
            };
            let (status, body) = match (method.as_str(), job_name) {
                ("GET", None) if path.ends_with("/jobs") => (
                    StatusCode::OK,
                    serde_json::json!({ "apiVersion": "batch/v1", "kind": "JobList",
                        "metadata": {}, "items": *jobs }),
                ),
                ("GET", Some(n)) => match find(&mut jobs, &n) {
                    Some(i) => (StatusCode::OK, jobs[i].clone()),
                    None => (StatusCode::NOT_FOUND, not_found),
                },
                ("PATCH", job) => {
                    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
                    log.lock().expect("log").push((path.clone(), body.clone()));
                    match job.and_then(|n| find(&mut jobs, &n)) {
                        Some(i) => {
                            let ann = body["metadata"]["annotations"].as_object().cloned();
                            for (k, v) in ann.unwrap_or_default() {
                                jobs[i]["metadata"]["annotations"][k] = v;
                            }
                            (StatusCode::OK, jobs[i].clone())
                        }
                        None => (StatusCode::OK, maint),
                    }
                }
                ("GET", None) if path.contains("/maintenances/") => (StatusCode::OK, maint),
                _ => (StatusCode::NOT_FOUND, not_found),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "apps")
}

mod due_slots;
mod foreign_job;
mod full_heals_quick;
mod kopia_server;
mod label_values;
mod manual_runs;
mod rejected_child;
mod run_outcome;
mod schedule_defaults;
mod settle_jobs;
mod suspended_repository;
mod tenancy_gate;
mod yield_outcome;
