use super::*;

const CONFLICT_409: &str = "the object has been modified; please apply your changes \
        to the latest version and try again";

fn decide(o: &VsObservation, timeout: Option<std::time::Duration>) -> VsWait {
    vs_wait_outcome(
        o,
        "selfhosted",
        "karakeep-snap",
        "openebs-snapshots",
        timeout,
        t0(),
    )
}

#[test]
fn vs_error_on_first_sight_is_waiting_not_failed() {
    // THE #198 regression: a transient snapshot-controller 409 observed while the
    // VolumeSnapshot is seconds old must wait, never terminally fail the backup.
    let o = obs(
        false,
        Some(CONFLICT_409),
        Some(std::time::Duration::from_secs(1)),
    );
    match decide(&o, TEN_MIN) {
        VsWait::Waiting(msg) => {
            assert!(
                msg.contains(CONFLICT_409),
                "error surfaced for diagnosis: {msg}"
            );
            assert!(
                msg.contains("retried automatically"),
                "framed as transient, not fatal: {msg}"
            );
            assert!(
                msg.contains("staging fails at 2026-07-04T18:39:59Z"),
                "names the (deterministic) deadline: {msg}"
            );
        }
        other => panic!("a fresh VS error must be Waiting, got {other:?}"),
    }
}

#[test]
fn ready_wins_over_error_and_deadline() {
    // readyToUse: true is a usable snapshot even if a stale error rides along or
    // the deadline has passed (e.g. the operator was down while it recovered).
    let o = obs(
        true,
        Some(CONFLICT_409),
        Some(std::time::Duration::from_secs(3600)),
    );
    assert_eq!(
        decide(&o, TEN_MIN),
        VsWait::Ready {
            restore_size: Some("5Gi".into())
        }
    );
}

#[test]
fn persistent_error_fails_only_at_the_deadline() {
    let age = |s| Some(std::time::Duration::from_secs(s));
    // One second before the deadline: still waiting.
    assert!(matches!(
        decide(&obs(false, Some(CONFLICT_409), age(599)), TEN_MIN),
        VsWait::Waiting(_)
    ));
    // At/after the deadline: terminal, with the error + the knob in the message.
    match decide(&obs(false, Some(CONFLICT_409), age(600)), TEN_MIN) {
        VsWait::Failed { reason, message } => {
            assert_eq!(reason, REASON_VS_FAILED);
            assert!(message.contains(CONFLICT_409), "{message}");
            assert!(message.contains("within 10m"), "{message}");
            assert!(message.contains("spec.staging.timeout"), "{message}");
            assert!(
                message.contains("VolumeSnapshotClass `openebs-snapshots`"),
                "{message}"
            );
            assert!(
                message.contains("next scheduled run (or a new Snapshot) retries"),
                "terminal semantics must be honest: {message}"
            );
        }
        other => panic!("expected Failed at the deadline, got {other:?}"),
    }
}

#[test]
fn silent_not_ready_times_out_with_distinct_reason() {
    // No error, never ready → StagingTimedOut (stuck driver), not VolumeSnapshotFailed.
    match decide(
        &obs(false, None, Some(std::time::Duration::from_secs(601))),
        TEN_MIN,
    ) {
        VsWait::Failed { reason, message } => {
            assert_eq!(reason, REASON_STAGING_TIMEOUT);
            assert!(message.contains("reported no error"), "{message}");
            assert!(message.contains("spec.staging.timeout"), "{message}");
        }
        other => panic!("expected StagingTimedOut, got {other:?}"),
    }
}

#[test]
fn zero_timeout_waits_indefinitely() {
    // spec.staging.timeout: "0" resolves to None → never expires, even with a
    // persistent error and an ancient VS.
    let o = obs(
        false,
        Some(CONFLICT_409),
        Some(std::time::Duration::from_secs(864000)),
    );
    match decide(&o, None) {
        VsWait::Waiting(msg) => {
            assert!(msg.contains("waiting indefinitely"), "{msg}")
        }
        other => panic!("indefinite timeout must never fail, got {other:?}"),
    }
}

#[test]
fn missing_creation_timestamp_is_not_expired() {
    // Defensive: a read racing the SSA create (no persisted creationTimestamp yet)
    // must count as "just started", not instantly expired.
    assert!(matches!(
        decide(&obs(false, Some(CONFLICT_409), None), TEN_MIN),
        VsWait::Waiting(_)
    ));
}

#[test]
fn staging_waited_duration_echoes_crd_grammar() {
    // Staging messages render through the shared `kopiur_api::render_go_duration`
    // (formerly a private `fmt_go_duration` copy).
    let d = std::time::Duration::from_secs;
    let fmt = kopiur_api::render_go_duration;
    assert_eq!(fmt(d(600)), "10m");
    assert_eq!(fmt(d(3600)), "1h");
    assert_eq!(fmt(d(90)), "90s");
    assert_eq!(fmt(d(0)), "0s");
}

// --- build_volume_snapshot wire shape ---

#[test]
fn volume_snapshot_has_source_and_class() {
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    let vs = build_volume_snapshot("db-snap", "ns", "db", Some("csi-class"), owner);
    assert_eq!(vs.data["spec"]["source"]["persistentVolumeClaimName"], "db");
    assert_eq!(vs.data["spec"]["volumeSnapshotClassName"], "csi-class");
    // Omitting the class leaves it unset (controller auto-selects the default).
    let owner = k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference::default();
    let vs2 = build_volume_snapshot("db-snap", "ns", "db", None, owner);
    assert!(vs2.data["spec"].get("volumeSnapshotClassName").is_none());
}

// --- shared staging scaffold: deadline + suffix + CSI status reader ---------

#[test]
fn deadline_suffix_formats_rfc3339_and_indefinite() {
    let d = chrono::DateTime::parse_from_rfc3339("2026-08-05T02:10:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert_eq!(
        deadline_suffix(Some(d), "if still not ready"),
        "; staging fails at 2026-08-05T02:10:00Z if still not ready"
    );
    assert_eq!(
        deadline_suffix(None, "if still unbound"),
        "; waiting indefinitely (spec.staging.timeout: 0)"
    );
}

#[test]
fn staging_deadline_missing_created_at_never_expires() {
    let created = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let ten_min = std::time::Duration::from_secs(600);
    assert_eq!(
        staging_deadline(Some(ten_min), Some(created)),
        Some(created + chrono::Duration::seconds(600))
    );
    assert_eq!(staging_deadline(Some(ten_min), None), None);
    assert_eq!(staging_deadline(None, Some(created)), None);
    // A timeout too large for chrono degrades to indefinite, never a panic.
    assert_eq!(
        staging_deadline(Some(std::time::Duration::MAX), Some(created)),
        None
    );
}

#[test]
fn csi_snapshot_status_reads_ready_error_and_creation() {
    let obj: DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "snapshot.storage.k8s.io/v1",
        "kind": "VolumeSnapshot",
        "metadata": { "name": "s", "creationTimestamp": "2026-08-05T02:00:00Z" },
        "status": { "readyToUse": true, "error": { "message": "boom" } },
    }))
    .unwrap();
    let st = csi_snapshot_status(&obj);
    assert!(st.ready);
    assert_eq!(st.error.as_deref(), Some("boom"));
    assert_eq!(
        st.created_at,
        chrono::DateTime::from_timestamp(1_785_895_200, 0)
    );
    let bare: DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "snapshot.storage.k8s.io/v1",
        "kind": "VolumeSnapshot",
        "metadata": { "name": "s" },
    }))
    .unwrap();
    assert_eq!(
        csi_snapshot_status(&bare),
        CsiSnapshotStatus {
            ready: false,
            error: None,
            created_at: None
        }
    );
}
