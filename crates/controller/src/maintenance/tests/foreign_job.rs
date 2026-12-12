use super::*;

// --- PR #876 review: a same-named Job this Maintenance does not own ---------
//
// A deleted namesake's Job (e.g. left by `kubectl delete --cascade=orphan`)
// under the due cron slot's or the manual request's name must have NO effect
// on this Maintenance — no lastHandledAt, no MaintenanceFailed/MoverPodWedged,
// no reap, no manualRun answer, no outcome, no stamp — and the block it causes
// is surfaced: LeaseOwned=False/ForeignJobBlocking plus ONE Warning Event.

use crate::consts::FOREIGN_MAINTENANCE_JOB_REASON;
use crate::context::Context;
use crate::snapshot_schedule::SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING;
use kube::runtime::controller::Action;

/// Every request `(method, path, body)` the mock saw.
type ReqLog = std::sync::Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>>;

/// Logs every request; answers a Maintenance GET/PATCH with `maint`, echoes
/// an Event POST (201) and a Job PATCH, 404s everything else.
fn logging_client(log: ReqLog, maint: serde_json::Value) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (log, maint) = (log.clone(), maint.clone());
        async move {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock()
                .expect("log")
                .push((method.clone(), path.clone(), body.clone()));
            let not_found = serde_json::json!({ "kind": "Status", "apiVersion": "v1",
                "status": "Failure", "reason": "NotFound", "code": 404 });
            let (status, out) = match method.as_str() {
                "POST" if path.ends_with("/events") => (StatusCode::CREATED, body),
                "GET" | "PATCH" if path.contains("/maintenances/") => (StatusCode::OK, maint),
                _ => (StatusCode::NOT_FOUND, not_found),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(out.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "apps")
}

fn maint() -> Maintenance {
    let mut m = maint_with("0 * * * *", "0 0 1 1 *", None);
    m.metadata.namespace = Some("apps".into());
    m
}

/// `job` (a [`finished_job`] value) re-owned by a predecessor's uid; `None`
/// status makes it a still-running Job.
fn foreign(mut job: serde_json::Value, running: bool) -> Job {
    job["metadata"]["ownerReferences"] = serde_json::json!([maint_owner_ref("uid-predecessor")]);
    if running {
        job["status"] = serde_json::json!({});
    }
    serde_json::from_value(job).expect("job")
}

/// Assert the pass had no effect beyond surfacing the block, and return how
/// many Events it published.
fn assert_only_the_block_surfaced(log: &ReqLog) -> usize {
    let log = log.lock().expect("log").clone();
    for (method, path, body) in &log {
        assert_ne!(method, "DELETE", "a foreign Job is never reaped: {path}");
        assert!(
            !path.contains("/jobs/"),
            "a foreign Job is never stamped: {path}"
        );
        let st = &body["status"];
        for mode in ["quick", "full"] {
            assert!(st[mode].is_null(), "no run-block write: {body}");
        }
        assert!(st["manualRun"].is_null(), "no manualRun answer: {body}");
        for c in st["conditions"].as_array().into_iter().flatten() {
            assert!(
                c["reason"] != "MaintenanceFailed" && c["reason"] != "MoverPodWedged",
                "{c}"
            );
        }
    }
    let events: Vec<_> = log
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/events"))
        .collect();
    for (_, _, ev) in &events {
        assert_eq!(ev["reason"], FOREIGN_MAINTENANCE_JOB_REASON);
        assert_eq!(ev["type"], "Warning");
        let note = ev["note"].as_str().unwrap_or_default();
        assert!(note.contains("kubectl -n apps delete job"), "{note}");
    }
    events.len()
}

/// The LeaseOwned condition this pass wrote, if any.
fn blocked_condition(log: &ReqLog) -> Option<serde_json::Value> {
    let log = log.lock().expect("log");
    log.iter()
        .filter_map(|(_, _, b)| b["status"]["conditions"].as_array().cloned())
        .flatten()
        .find(|c| c["reason"] == FOREIGN_MAINTENANCE_JOB_REASON)
}

/// `m` as the next pass observes it: carrying the block condition.
fn already_blocked(m: &Maintenance, cond: serde_json::Value) -> Maintenance {
    let mut next = m.clone();
    next.status.get_or_insert_with(Default::default).conditions =
        vec![serde_json::from_value(cond).expect("condition")];
    next
}

async fn observe_cron(m: &Maintenance, job: &Job, log: &ReqLog) -> Action {
    let client = logging_client(log.clone(), serde_json::to_value(m).expect("json"));
    let ctx = Context::test_context(client.clone());
    let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
    let job_api: Api<Job> = Api::namespaced(client, "apps");
    let run = CronRun {
        ctx: &ctx,
        api: &api,
        job_api: &job_api,
        namespace: "apps",
        name: "nas-primary",
        maint: m,
    };
    let name = job.metadata.name.clone().expect("name");
    let slot = Utc::now() - chrono::Duration::hours(1);
    observe_cron_job(
        &run,
        MaintenanceMode::Quick,
        slot,
        job,
        &name,
        Utc::now(),
        None,
    )
    .await
    .expect("observe")
}

#[tokio::test]
async fn a_foreign_job_under_the_cron_slot_name_only_blocks() {
    let m = maint();
    let slot = Utc::now() - chrono::Duration::hours(1);
    let name = maintenance_job_name("nas-primary", MaintenanceMode::Quick, slot);
    let finished = Utc::now().to_rfc3339();
    for (succeeded, running) in [(true, false), (false, false), (false, true)] {
        let job = foreign(finished_job(&name, slot, succeeded, &finished), running);
        let log = ReqLog::default();
        let action = observe_cron(&m, &job, &log).await;
        assert_eq!(action, Action::requeue(REQUEUE_RUNNING));
        assert_eq!(
            assert_only_the_block_surfaced(&log),
            1,
            "one Event on entry"
        );
        let cond = blocked_condition(&log).expect("LeaseOwned=False/ForeignJobBlocking");
        assert_eq!(cond["status"], "False");

        // Transition-gated: the next pass (already blocked) writes and
        // publishes nothing, however long the block lasts.
        let log = ReqLog::default();
        let action = observe_cron(&already_blocked(&m, cond), &job, &log).await;
        assert_eq!(action, Action::requeue(REQUEUE_RUNNING));
        assert_eq!(assert_only_the_block_surfaced(&log), 0, "no Event spam");
        assert!(log.lock().expect("log").is_empty(), "no writes at all");
    }
}

#[tokio::test]
async fn a_foreign_job_under_the_manual_run_name_only_blocks() {
    let m = maint();
    let requested = Utc::now() - chrono::Duration::minutes(10);
    let name = manual_job_name("nas-primary", kopiur_api::ManualRunMode::Quick, requested);
    let finished = Utc::now().to_rfc3339();
    for (succeeded, running) in [(true, false), (false, false), (false, true)] {
        let job = foreign(
            finished_job(&name, requested, succeeded, &finished),
            running,
        );
        let log = ReqLog::default();
        let client = logging_client(log.clone(), serde_json::to_value(&m).expect("json"));
        let ctx = Context::test_context(client.clone());
        let api: Api<Maintenance> = Api::namespaced(client.clone(), "apps");
        let job_api: Api<Job> = Api::namespaced(client, "apps");
        let run = ManualJobRun {
            ctx: &ctx,
            api: &api,
            job_api: &job_api,
            namespace: "apps",
            name: "nas-primary",
            maint: &m,
        };
        let action = observe_manual_job(
            &run,
            &job,
            &name,
            requested.to_rfc3339(),
            kopiur_api::ManualRunMode::Quick,
        )
        .await
        .expect("observe");
        assert_eq!(action, Some(Action::requeue(REQUEUE_RUNNING)));
        assert_eq!(assert_only_the_block_surfaced(&log), 1);
        assert!(blocked_condition(&log).is_some());
    }
}

#[test]
fn the_block_message_names_the_job_and_the_fix() {
    let msg = foreign_job_message("apps", "nas-primary-q-1", "cron slot");
    assert!(msg.contains("apps/nas-primary-q-1"), "{msg}");
    assert!(msg.contains("--cascade=orphan"), "{msg}");
    assert!(
        msg.contains("Fix: kubectl -n apps delete job nas-primary-q-1"),
        "{msg}"
    );
}
