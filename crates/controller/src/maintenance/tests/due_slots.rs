use super::*;

// A fixed mid-slot instant (Saturday 12:02:33 UTC) for due_mode tests that
// anchor lastRunAt/lastHandledAt relative to "now". With a live Utc::now(),
// a run landing in the first second after a cron boundary (e.g. 03:15:00 for
// `*/5 * * * *`) puts a genuinely new slot between the `now - 1s` anchor and
// now, and due_mode rightly fires — a ~1/300 CI flake, not an operator bug.
fn pinned_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-06T12:02:33Z")
        .unwrap()
        .with_timezone(&Utc)
}

// Regression guard for the TTL-reap loop: a YIELDED slot advances
// `lastHandledAt` but never `lastRunAt`. Once the slot's Job self-reaps
// (ttlSecondsAfterFinished), the durable marker — not the Job's existence —
// must keep the slot from re-firing, or a lease-blocked Maintenance spawns
// a yield Job every TTL period forever.
#[test]
fn handled_slot_does_not_refire_after_its_job_is_ttl_reaped() {
    let now = pinned_now();
    let just = (now - chrono::Duration::seconds(1)).to_rfc3339();
    let status = MaintenanceStatus {
        quick: Some(handled_at(&just)),
        full: Some(handled_at(&just)),
        ..Default::default()
    };
    let m = maint_with("*/5 * * * *", "0 3 * * *", Some(status));
    assert!(
        due_mode(&m, now, None).is_none(),
        "a handled (yielded) slot must not re-fire after its Job is TTL-reaped"
    );
}

// The handled anchor must be the OBSERVATION instant, not the slot: a
// first-ever slot sits ~a year back (the lookback fallback), and anchoring
// there leaves the next slot still in the past — a yield-only Maintenance
// would march through the whole historic backlog one Job at a time.
#[test]
fn handling_a_year_old_slot_does_not_start_a_backlog_march() {
    let now = pinned_now();
    // What record_handled_slot writes for the first-ever (year-old) slot:
    // the observation instant `now`, never the slot itself.
    let status = MaintenanceStatus {
        quick: Some(handled_at(&now.to_rfc3339())),
        full: Some(handled_at(&now.to_rfc3339())),
        ..Default::default()
    };
    let m = maint_with("0 3 * * *", "30 4 * * 0", Some(status));
    assert!(
        due_mode(&m, now, None).is_none(),
        "after handling the first-ever slot, the next due slot must be in \
         the FUTURE — not the next entry of a year-long backlog"
    );
}

#[test]
fn mode_after_takes_the_later_of_run_and_handled() {
    let now = Utc::now();
    let old = (now - chrono::Duration::days(3)).to_rfc3339();
    let recent = (now - chrono::Duration::hours(1)).to_rfc3339();
    // Run long ago, handled recently (yield path) → handled wins.
    let status = MaintenanceStatus {
        full: Some(RunStatus {
            last_run_at: Some(old.clone()),
            last_handled_at: Some(recent.clone()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let m = maint_with("*/5 * * * *", "0 3 * * *", Some(status));
    let after = mode_after(&m, MaintenanceMode::Full, now);
    assert_eq!(after.to_rfc3339(), recent);
    // Handled long ago, run recently (real-run path) → run wins.
    let status = MaintenanceStatus {
        full: Some(RunStatus {
            last_run_at: Some(recent.clone()),
            last_handled_at: Some(old),
            ..Default::default()
        }),
        ..Default::default()
    };
    let m = maint_with("*/5 * * * *", "0 3 * * *", Some(status));
    assert_eq!(
        mode_after(&m, MaintenanceMode::Full, now).to_rfc3339(),
        recent
    );
    // Neither recorded → first-ever fires immediately (a slot exists in the
    // year-long lookback window).
    let m = maint_with("*/5 * * * *", "0 3 * * *", None);
    assert!(due_mode(&m, now, None).is_some());
}

#[test]
fn first_ever_reconcile_is_due_and_prefers_full() {
    // No status → both due; full wins (it subsumes quick).
    let m = maint_with("*/5 * * * *", "0 3 * * *", None);
    let (mode, _slot) = due_mode(&m, Utc::now(), None).expect("first run is due");
    assert_eq!(mode, MaintenanceMode::Full);
}

#[test]
fn not_due_right_after_a_run() {
    // Both ran one second ago → next slots are in the future → nothing due.
    let now = pinned_now();
    let just = (now - chrono::Duration::seconds(1)).to_rfc3339();
    let status = MaintenanceStatus {
        quick: Some(run_at(&just)),
        full: Some(run_at(&just)),
        ..Default::default()
    };
    let m = maint_with("*/5 * * * *", "0 3 * * *", Some(status));
    assert!(
        due_mode(&m, now, None).is_none(),
        "a mode that just ran must not be immediately due again"
    );
}

#[test]
fn quick_due_when_full_recent() {
    // Full ran moments ago (not due), quick last ran long ago (due) → quick.
    let now = pinned_now();
    let status = MaintenanceStatus {
        quick: Some(run_at(&(now - chrono::Duration::days(2)).to_rfc3339())),
        full: Some(run_at(&(now - chrono::Duration::seconds(1)).to_rfc3339())),
        ..Default::default()
    };
    let m = maint_with("*/5 * * * *", "0 3 * * *", Some(status));
    let (mode, _) = due_mode(&m, now, None).expect("quick should be due");
    assert_eq!(mode, MaintenanceMode::Quick);
}

#[test]
fn job_name_is_deterministic_and_within_limit() {
    let slot = DateTime::parse_from_rfc3339("2026-06-06T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let short = maintenance_job_name("nas-primary", MaintenanceMode::Full, slot);
    assert!(short.len() <= 52);
    assert!(short.starts_with("nas-primary-f-"));
    // Deterministic.
    assert_eq!(
        short,
        maintenance_job_name("nas-primary", MaintenanceMode::Full, slot)
    );
    // Quick vs full differ.
    assert_ne!(
        short,
        maintenance_job_name("nas-primary", MaintenanceMode::Quick, slot)
    );
}

#[test]
fn job_name_truncates_and_hashes_long_cr_names() {
    let slot = DateTime::parse_from_rfc3339("2026-06-06T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let long = "a-very-long-repository-name-that-blows-the-dns-label-budget-easily";
    let n1 = maintenance_job_name(long, MaintenanceMode::Quick, slot);
    assert!(n1.len() <= 52, "got {} ({} chars)", n1, n1.len());
    // Stable across calls (hash is run-independent).
    assert_eq!(n1, maintenance_job_name(long, MaintenanceMode::Quick, slot));
    // A different long name produces a different truncated+hashed name.
    let other = "b-very-long-repository-name-that-blows-the-dns-label-budget-easily";
    assert_ne!(
        n1,
        maintenance_job_name(other, MaintenanceMode::Quick, slot)
    );
}

#[test]
fn requeue_is_capped() {
    // Full daily, last ran moments ago → next full ~24h out, but the requeue
    // is capped so the controller still wakes within the heartbeat.
    let now = Utc::now();
    let status = MaintenanceStatus {
        quick: Some(run_at(&(now - chrono::Duration::seconds(1)).to_rfc3339())),
        full: Some(run_at(&(now - chrono::Duration::seconds(1)).to_rfc3339())),
        ..Default::default()
    };
    let m = maint_with("0 */6 * * *", "0 3 * * *", Some(status));
    assert!(cap(next_wakeup(&m, now, None, None)) <= REQUEUE_CAP);
}

// --- LeaseOwned writer preserves its sibling conditions -------------------
// Lives beside the scheduling tests because the lease condition is written by
// the same slot-driving reconcile arms.

/// Regression: `patch_condition_if_changed` used to merge-patch a ONE-element
/// `conditions` array. A JSON merge patch replaces arrays wholesale, so every
/// `LeaseOwned` write erased `Ready`/`Reconciling`/`Stalled` (and flapped
/// `kubectl wait --for=condition=Ready`). The array written must be the full,
/// upserted one.
#[test]
fn lease_owned_write_preserves_the_ready_conditions() {
    use kopiur_api::maintenance::LEASE_OWNED_CONDITION;
    let ready = crate::io::set_ready(
        &[],
        Some(1),
        crate::io::ReadyOutcome::Ready,
        "Reconciled",
        "ok",
    );
    let written =
        lease_owned_conditions(&ready, 1, "False", "WaitingForRepository", "repo not Ready")
            .expect("a new LeaseOwned condition is a change");
    for sibling in &ready {
        assert!(
            written.contains(sibling),
            "{} must survive a LeaseOwned write: {written:?}",
            sibling.type_
        );
    }
    let lease = written
        .iter()
        .find(|c| c.type_ == LEASE_OWNED_CONDITION)
        .expect("LeaseOwned upserted");
    assert_eq!(
        (lease.status.as_str(), lease.reason.as_str()),
        ("False", "WaitingForRepository")
    );
    assert_eq!(lease.observed_generation, Some(1));
    assert_eq!(written.len(), ready.len() + 1);

    // Same status + reason again: no write at all (G6).
    assert_eq!(
        lease_owned_conditions(&written, 1, "False", "WaitingForRepository", "x"),
        None
    );
    // A reason change rewrites LeaseOwned in place, still keeping the siblings.
    let again =
        lease_owned_conditions(&written, 1, "False", "MaintenanceFailed", "boom").expect("changed");
    assert_eq!(again.len(), written.len());
    assert!(ready.iter().all(|c| again.contains(c)));
}

/// A mock apiserver: a GET answers with `live` (the object as it is NOW, after
/// this pass's earlier `Ready` write); every PATCH body is recorded and answered
/// with `live` too.
fn lease_client(
    live: serde_json::Value,
    patches: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) -> kube::Client {
    use http::{Request, Response};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (live, patches) = (live.clone(), patches.clone());
        async move {
            let is_patch = req.method() == http::Method::PATCH;
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("body")
                .to_bytes();
            if is_patch {
                let body = serde_json::from_slice(&bytes).expect("json patch body");
                patches.lock().expect("patches").push(body);
            }
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .header("content-type", "application/json")
                    .body(Body::from(live.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "ns")
}

/// Review fix: within ONE reconcile `set_ready_if_changed` writes `Ready` first,
/// then a `LeaseOwned` write follows with the same reconcile-start snapshot
/// (which has no `Ready`). Built from that stale snapshot, the merge patch would
/// restore the old array and erase the `Ready` just written. The second writer
/// must build on the LIVE conditions, keeping the observed generation.
#[tokio::test]
async fn lease_owned_write_keeps_a_ready_written_earlier_this_pass() {
    use kopiur_api::maintenance::LEASE_OWNED_CONDITION;
    // The reconcile-start snapshot: generation 4, no conditions yet.
    let mut stale = maint_with("*/5 * * * *", "0 3 * * *", None);
    stale.metadata.name = Some("maint".into());
    stale.metadata.namespace = Some("ns".into());
    stale.metadata.generation = Some(4);
    // What the apiserver holds now: this pass's `Ready` write landed.
    let ready = crate::io::set_ready(
        &[],
        Some(4),
        crate::io::ReadyOutcome::Ready,
        "Reconciled",
        "ok",
    );
    let mut live = stale.clone();
    live.status = Some(MaintenanceStatus {
        conditions: ready.clone(),
        ..Default::default()
    });
    let patches = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = lease_client(
        serde_json::to_value(&live).expect("live json"),
        patches.clone(),
    );
    let api: Api<Maintenance> = Api::namespaced(client, "ns");
    patch_condition_if_changed(&api, "maint", &stale, "False", "MaintenanceFailed", "boom")
        .await
        .expect("patch");

    let sent = patches.lock().expect("patches").clone();
    assert_eq!(sent.len(), 1, "exactly one status write: {sent:?}");
    let status = &sent[0]["status"];
    assert_eq!(status["observedGeneration"], 4);
    let conds: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(status["conditions"].clone()).expect("conditions");
    assert_eq!(conds.len(), ready.len() + 1, "the full array: {conds:?}");
    // Compared field-wise: `lastTransitionTime` round-trips the wire at second
    // precision.
    let key = |c: &k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition| {
        (
            c.type_.clone(),
            c.status.clone(),
            c.reason.clone(),
            c.observed_generation,
        )
    };
    for c in &ready {
        assert!(
            conds.iter().any(|w| key(w) == key(c)),
            "{} written earlier this pass must survive: {conds:?}",
            c.type_
        );
    }
    let lease = conds
        .iter()
        .find(|c| c.type_ == LEASE_OWNED_CONDITION)
        .expect("LeaseOwned");
    assert_eq!(
        (lease.reason.as_str(), lease.observed_generation),
        ("MaintenanceFailed", Some(4))
    );
}
