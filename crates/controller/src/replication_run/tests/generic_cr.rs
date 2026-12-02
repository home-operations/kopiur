//! The [`ReplicationCr`] seam: both replication kinds run the SAME slot math,
//! and the shared transition-guarded `Ready` writer keeps each kind's extras.

use super::*;
use kopiur_api::{RepositoryReplication, SnapshotReplication};

const UID: &str = "uid-repl-1";
const CRON: &str = "0 5 * * *";

/// An RR and an SR with the same name, uid, schedule and (optional)
/// `lastReplicated`, decoded from JSON the way the apiserver hands them over.
fn twins(last: Option<&str>) -> (RepositoryReplication, SnapshotReplication) {
    let meta = serde_json::json!({ "name": "offsite", "namespace": "ns", "uid": UID });
    let status = last.map(|l| serde_json::json!({ "lastReplicated": l }));
    let rr = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "RepositoryReplication",
        "metadata": meta,
        "spec": {
            "sourceRef": { "name": "nas" },
            "destination": { "filesystem": { "path": "/x" } },
            "schedule": { "cron": CRON }
        },
        "status": status,
    });
    let sr = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotReplication",
        "metadata": meta,
        "spec": {
            "sourceRef": { "name": "nas" },
            "destinationRef": { "kind": "ClusterRepository", "name": "offsite" },
            "schedule": { "cron": CRON }
        },
        "status": status,
    });
    (
        serde_json::from_value(rr).expect("RR"),
        serde_json::from_value(sr).expect("SR"),
    )
}

fn at(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .expect("rfc3339")
        .with_timezone(&Utc)
}

#[test]
fn due_slot_generic_matches_both_kinds() {
    let now = at("2026-06-09T12:02:33Z");
    // Ran yesterday at 05:00 ⇒ today's 05:00 slot is due (golden value).
    let (rr, sr) = twins(Some("2026-06-08T05:00:10Z"));
    let golden = Some(at("2026-06-09T05:00:00Z"));
    assert_eq!(due_slot(&rr, now, None), golden);
    assert_eq!(due_slot(&sr, now, None), golden);
    // Just ran ⇒ not due; both sleep until tomorrow's slot, capped at 30m.
    let (rr, sr) = twins(Some("2026-06-09T12:02:00Z"));
    assert_eq!(due_slot(&rr, now, None), None);
    assert_eq!(due_slot(&sr, now, None), None);
    let wake = cap(next_wakeup(&rr, now, None, None));
    assert_eq!(wake, std::time::Duration::from_secs(1800));
    assert_eq!(cap(next_wakeup(&sr, now, None, None)), wake);
    // Never ran ⇒ the year-ago anchor makes the first reconcile due.
    let (rr, sr) = twins(None);
    assert!(due_slot(&rr, now, None).is_some());
    assert_eq!(due_slot(&rr, now, None), due_slot(&sr, now, None));
    // Same seed ⇒ the same jittered slot for both kinds.
    let d = crate::snapshot_schedule::jitter_defaults("1h");
    assert_eq!(
        slot_for(&rr, now, Some(&d)).expect("rr"),
        slot_for(&sr, now, Some(&d)).expect("sr")
    );
    // The kinds' manual Job names stay distinct (golden).
    let req = at("2026-06-11T12:00:00Z");
    assert_eq!(
        manual_replication_job_name(ReplicationKind::Repository, "offsite", req),
        "offsite-mrepl-1781179200"
    );
    assert_eq!(
        manual_replication_job_name(ReplicationKind::Snapshot, "offsite", req),
        "offsite-msrepl-1781179200"
    );
}

/// The shared `Ready` writer: a changed `Ready` writes once (with the RR's
/// mirrored `destinationBackend`), an unchanged one writes nothing, and an
/// extra condition that changed alone still writes (the SR overlap condition).
#[tokio::test]
async fn patch_ready_if_changed_guards_ready_and_the_extra_condition() {
    use super::suspension_heal::heal_client;
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = heal_client(log.clone(), 200);
    let (mut rr, sr) = twins(None);
    let rr_api: Api<RepositoryReplication> = Api::namespaced(client.clone(), "ns");
    let outcome = crate::io::ReadyOutcome::Ready;
    patch_ready_if_changed(&rr_api, "offsite", &rr, outcome, "Idle", "m", None, None)
        .await
        .expect("patch");
    let written = log
        .lock()
        .expect("log")
        .last()
        .cloned()
        .expect("one write")
        .2;
    assert_eq!(written["status"]["destinationBackend"], "Filesystem");

    // Ready already says (True, Idle): no write.
    rr.status.get_or_insert_default().conditions =
        crate::io::set_ready(&[], Some(1), outcome, "Idle", "m");
    let before = log.lock().expect("log").len();
    patch_ready_if_changed(&rr_api, "offsite", &rr, outcome, "Idle", "m", None, None)
        .await
        .expect("noop");
    assert_eq!(log.lock().expect("log").len(), before, "unchanged Ready");

    // Ready unchanged, but the extra condition (the SR `IdentityOverlap` shape)
    // is new ⇒ one write carrying it next to its siblings. The writer is
    // generic; the mock apiserver answers with an RR, so drive it with the RR.
    let extra = ExtraCondition {
        type_: "IdentityOverlap",
        status: "False",
        reason: "NoOverlap",
        message: "none".into(),
    };
    patch_ready_if_changed(
        &rr_api,
        "offsite",
        &rr,
        outcome,
        "Idle",
        "m",
        None,
        Some(&extra),
    )
    .await
    .expect("patch");
    let recorded = log.lock().expect("log").clone();
    assert_eq!(recorded.len(), before + 1, "the extra condition changed");
    let conds = recorded[before].2["status"]["conditions"]
        .as_array()
        .cloned()
        .expect("array");
    assert!(conds.iter().any(|c| c["type"] == "IdentityOverlap"));
    assert!(conds.iter().any(|c| c["type"] == "Ready"), "siblings kept");
    // The SR mirrors no extra fields.
    let mut status = serde_json::json!({});
    sr.extend_ready_status(&mut status);
    assert_eq!(status, serde_json::json!({}));
}
