use super::*;
// The reconciler's responsibility modules (pre-split, these items all lived in
// the module root this file globs).
use super::fire::*;
use super::history::*;
use super::replace::*;
use super::resolve::*;
use super::status::*;
use super::timing::*;
use crate::consts::ORIGIN_LABEL;
use chrono::TimeZone;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use kopiur_api::SnapshotPhase;
use kopiur_api::common::{
    DeletionPolicy, PolicyRef, ScheduleDefaults, ScheduleDeletePolicy, ScheduleJitterResolution,
    resolve_schedule_jitter,
};
use kopiur_api::snapshot::SnapshotSpec;
use kopiur_api::{ConcurrencyPolicy, ScheduleSpec, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kube::Api;
use std::collections::BTreeMap;
use std::time::Duration as StdDuration;

// --- #382 M3: store-served schedule children ----------------------------

use http::{Request, Response, StatusCode};
use kopiur_testkit::LogFormat;
use kube::client::Body;
mod compound_jitter;
mod concurrency_gate;
mod degraded_pins;
mod failed_history;
mod inherited_defaults;
mod label_values;
mod next_fire_and_gates;
mod other_run_blockers;
mod other_run_holds;
mod outcome;
mod outcome_edges;
mod outcome_readiness;
mod outcome_reconcile;
mod pin_recompute;
mod pin_reconcile;
mod policy_selection;
mod present_children;
mod reconcile_replace;
mod replace_active_runs;
mod replace_plan;
mod slots_and_specs;

/// The effective cron the pure pin tests compute against. Every `PinnedSlot`
/// fixture that records no cron (`None`) treats it as unchanged.
const CRON: &str = "0 3 * * *";

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).single().unwrap()
}

fn schedule_spec(
    cron: &str,
    suspend: bool,
    policy: ConcurrencyPolicy,
    deadline: Option<i64>,
) -> ScheduleSpec {
    ScheduleSpec {
        cron: cron.into(),
        jitter: None,
        timezone: None,
        run_on_create: false,
        suspend,
        concurrency_policy: policy,
        starting_deadline_seconds: deadline,
    }
}

/// A produced-child fixture with an optional stamped cascade value and an
/// optional deletionTimestamp, shaped for `children_needing_cascade_stamp`.
fn child(name: &str, stamped: Option<ScheduleDeletePolicy>, terminating: bool) -> Snapshot {
    let mut s = Snapshot::new(
        name,
        scheduled_backup_spec(
            &PolicyRef {
                name: "pg".into(),
                namespace: None,
            },
            None,
            stamped.unwrap_or(ScheduleDeletePolicy::Retain),
            None,
            None,
        ),
    );
    // scheduled_backup_spec always stamps Some(_); model an ABSENT stamp
    // (pre-upgrade child) by clearing it back to None when asked.
    s.spec.on_schedule_delete = stamped;
    s.metadata.namespace = Some("apps".into());
    if terminating {
        s.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    s
}

/// A pin recording only a timezone — the pre-jitter shape.
fn pinned_tz_only(tz: &str) -> PinnedSlot<'_> {
    PinnedSlot {
        cron: None,
        timezone: Some(tz),
        jitter: None,
    }
}

fn resolved(name: &str) -> ScheduleResolution {
    ScheduleResolution::Resolved {
        tz: name.parse().unwrap(),
        ambiguity: None,
        jitter: None,
    }
}

/// A degraded pass for a schedule that sets NEITHER timing input itself — both
/// halves were inherited, so both are unknown.
fn degraded_inherited() -> ScheduleResolution {
    ScheduleResolution::Degraded {
        own_tz: None,
        own_jitter: None,
    }
}

fn resolved_with_jitter(name: &str, jitter: Option<&str>) -> ScheduleResolution {
    ScheduleResolution::Resolved {
        tz: name.parse().unwrap(),
        ambiguity: None,
        jitter: jitter.map(str::to_string),
    }
}

// --- concurrency gate: the version-skew livelock (#359 class) ------------

fn run_in_phase(name: &str, phase: Option<SnapshotPhase>, deleting: bool) -> Snapshot {
    let mut s = Snapshot::new(
        name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    s.status = Some(kopiur_api::snapshot::SnapshotStatus {
        phase,
        ..Default::default()
    });
    // Every fixture is a PRIOR slot's child by default (2023-11-14, far
    // before `REPLACE_SLOT`), so `replace_plan`'s own-slot filter treats it
    // as a legitimate victim. Tests that need this slot's own child use
    // `created_at`.
    s.metadata.creation_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    ));
    if deleting {
        s.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    s
}

/// The slot every `replace_plan` test fires. Children from `run_in_phase`
/// predate it; `created_at` builds one that does not.
fn replace_slot() -> DateTime<Utc> {
    at(2026, 8, 4, 3, 0)
}

/// `run_in_phase` with an explicit creation instant, for the own-slot filter.
fn created_at(name: &str, phase: Option<SnapshotPhase>, created: DateTime<Utc>) -> Snapshot {
    let mut s = run_in_phase(name, phase, false);
    s.metadata.creation_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::from_second(created.timestamp()).unwrap(),
    ));
    s
}

/// Logs `"<METHOD> <path>"` per request; answers with `status` + `body`.
fn logging_client(
    log: Arc<std::sync::Mutex<Vec<String>>>,
    status: StatusCode,
    body: serde_json::Value,
) -> kube::Client {
    kopiur_testkit::logging_client(log, status, body, "default", LogFormat::MethodPath)
}

fn prime_snapshot_store(ctx: &Context, objs: Vec<Snapshot>, synced: bool) {
    use std::sync::atomic::Ordering;
    let (store, mut writer) = kube::runtime::reflector::store::<Snapshot>();
    for o in objs {
        writer.apply_watcher_event(&kube::runtime::watcher::Event::Apply(o));
    }
    std::mem::forget(writer);
    ctx.snapshot_store.set(store).ok();
    ctx.snapshot_synced.store(synced, Ordering::Release);
}

// --- M4: `concurrencyPolicy: Replace` -----------------------------------

/// [`run_in_phase`] plus a `RepositorySlotAvailable=False` condition — a
/// child parked behind its repository's mover-Job concurrency cap.
fn parked_run(name: &str, phase: Option<SnapshotPhase>) -> Snapshot {
    let mut s = run_in_phase(name, phase, false);
    s.status.as_mut().unwrap().conditions =
        vec![k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition {
            type_: kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION.into(),
            status: "False".into(),
            reason: "WaitingForSlot".into(),
            message: "queued behind the repository's mover-Job concurrency cap".into(),
            last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
                k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
            ),
            observed_generation: None,
        }];
    s
}

/// A mock client that answers per `(method, path)` and logs every request,
/// so the replacement's ORDER (verify → Job delete → stamp → CR delete) is
/// asserted rather than assumed.
fn scripted_client<F>(log: Arc<std::sync::Mutex<Vec<String>>>, respond: F) -> kube::Client
where
    F: Fn(&http::Method, &str) -> (StatusCode, serde_json::Value) + Send + Sync + 'static,
{
    let respond = Arc::new(respond);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let respond = respond.clone();
        async move {
            let (method, path) = (req.method().clone(), req.uri().path().to_string());
            log.lock().unwrap().push(format!("{method} {path}"));
            let (status, body) = respond(&method, &path);
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "default")
}

fn ok_status() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Success", "code": 200,
    })
}

fn live_snapshot_body(ns: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": ns, "uid": format!("uid-{name}") },
        "spec": {},
    })
}

fn schedule_fixture(ns: &str, name: &str, policy: ConcurrencyPolicy) -> SnapshotSchedule {
    let mut s = SnapshotSchedule::new(
        name,
        kopiur_api::SnapshotScheduleSpec {
            schedule: schedule_spec("0 3 * * *", false, policy, None),
            policy_ref: Some(PolicyRef {
                name: "pg".into(),
                namespace: None,
            }),
            policy_selector: None,
            failed_jobs_history_limit: None,
            deletion: None,
            readiness: None,
        },
    );
    s.metadata.namespace = Some(ns.into());
    s.metadata.uid = Some(format!("uid-{name}"));
    s
}

/// A minimal `SnapshotPolicy` body the fire path can read (no pvcSelector ⇒
/// no PVC listing, one unpinned child).
fn policy_body(ns: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns, "uid": "uid-pg" },
        "spec": { "repository": { "name": "repo" } },
    })
}

// --- scheduleDefaults.jitter inheritance, through `reconcile_inner` --------

/// A mock client that answers per `(method, path)` AND records every request
/// BODY, so the pinned `status.nextSchedule.jitter` a reconcile writes can be
/// asserted rather than inferred from the request path alone.
fn body_recording_client<F>(
    log: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
    respond: F,
) -> kube::Client
where
    F: Fn(&http::Method, &str) -> (StatusCode, serde_json::Value) + Send + Sync + 'static,
{
    let respond = Arc::new(respond);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let respond = respond.clone();
        async move {
            let (method, path) = (req.method().clone(), req.uri().path().to_string());
            let (status, response) = respond(&method, &path);
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock().unwrap().push((format!("{method} {path}"), body));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&response).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "default")
}

/// The `SnapshotSchedule` body the apiserver echoes back from a status PATCH
/// (kube deserializes the response, so a bare `Status` will not do).
fn schedule_body(ns: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": ns, "uid": format!("uid-{name}") },
        "spec": { "schedule": { "cron": "0 3 * * *" }, "policyRef": { "name": "pg" } },
    })
}

/// A `Repository` the schedule's target policy points at, carrying
/// `scheduleDefaults` verbatim.
fn repository_body(
    ns: &str,
    name: &str,
    schedule_defaults: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": name, "namespace": ns, "uid": "uid-repo" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
            "scheduleDefaults": schedule_defaults,
        },
    })
}

/// The `/status` object of the schedule's status patch, if one was written.
fn status_patch(requests: &[(String, serde_json::Value)]) -> Option<serde_json::Value> {
    requests
        .iter()
        .find(|(line, _)| line.contains("/snapshotschedules/nightly/status"))
        .and_then(|(_, body)| body.pointer("/status").cloned())
}

/// A schedule pinned to a FUTURE slot, inheriting BOTH timing inputs (no own
/// `timezone`/`jitter`), with `pinned_jitter` recorded on the pin.
///
/// `observedGeneration` matches `metadata.generation`, so the not-due path has
/// no stale generation to catch up on: a test that asserts "no status patch"
/// is asserting the pin logic alone, not the #545 generation catch-up.
fn inheriting_pinned_schedule(pinned_jitter: Option<&str>) -> SnapshotSchedule {
    let mut s = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Forbid);
    s.metadata.generation = Some(3);
    s.status = Some(kopiur_api::SnapshotScheduleStatus {
        observed_generation: Some(3),
        next_schedule: Some(kopiur_api::snapshot_schedule::ScheduleRef {
            cron: None,
            // Far enough out that the slot is never due while the test runs.
            at: Some((Utc::now() + chrono::Duration::days(30)).to_rfc3339()),
            timezone: Some("UTC".into()),
            jitter: pinned_jitter.map(str::to_string),
            snapshot_ref: None,
        }),
        // A post-#871 steady state already records `LastRunSucceeded`; its
        // absence (an object last written by an older build) forces one
        // catch-up patch on the not-due path, which these tests don't assert.
        conditions: crate::run_outcome::last_run_condition(&[], Some(3), &no_runs()),
        ..Default::default()
    });
    s
}

// --- #584: runs this schedule did not start hold Forbid/Replace ----------

/// An unfinished run in `apps` naming `policy` through its typed
/// `spec.policyRef` — the shape `kubectl kopiur snapshot now` mints (origin
/// label `manual`, no schedule label).
fn manual_run(name: &str, policy: &str, phase: Option<SnapshotPhase>) -> Snapshot {
    let mut s = run_in_phase(name, phase, false);
    s.metadata.namespace = Some("apps".into());
    s.metadata.labels = Some(BTreeMap::from([(
        ORIGIN_LABEL.to_string(),
        "manual".to_string(),
    )]));
    s.spec.policy_ref = Some(PolicyRef {
        name: policy.into(),
        namespace: None,
    });
    s
}

/// The run health of a schedule with no completed run (#871) — what every
/// pre-#871 `schedule_ready_status` test asserted against.
fn no_runs() -> crate::run_outcome::RunHealth {
    crate::run_outcome::RunHealth {
        verdict: None,
        streak: 0,
        detail: String::new(),
    }
}
