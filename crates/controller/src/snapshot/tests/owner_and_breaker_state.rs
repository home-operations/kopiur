use super::*;

#[test]
fn owner_state_from_same_uid_live_is_alive() {
    let owner = schedule_owner_ref_fixture("uid-1");
    let sched = schedule_fixture("uid-1", false);
    assert_eq!(owner_state_from(Some(&sched), &owner), OwnerState::Alive);
}

#[test]
fn owner_state_from_404_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("uid-1");
    assert_eq!(owner_state_from(None, &owner), OwnerState::GoneOrReplaced);
}

#[test]
fn owner_state_from_terminating_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("uid-1");
    let sched = schedule_fixture("uid-1", true);
    assert_eq!(
        owner_state_from(Some(&sched), &owner),
        OwnerState::GoneOrReplaced
    );
}

#[test]
fn owner_state_from_uid_mismatch_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("old-uid");
    let sched = schedule_fixture("new-uid", false);
    assert_eq!(
        owner_state_from(Some(&sched), &owner),
        OwnerState::GoneOrReplaced
    );
}

#[test]
fn schedule_owner_ref_finds_the_controller_ownerref() {
    let mut backup = dummy_backup();
    backup.metadata.owner_references = Some(vec![schedule_owner_ref_fixture("uid-1")]);
    let found = schedule_owner_ref(&backup).expect("found");
    assert_eq!(found.uid, "uid-1");
    assert_eq!(found.kind, "SnapshotSchedule");
}

#[test]
fn schedule_owner_ref_is_none_without_a_schedule_owner() {
    // No ownerRef at all.
    let backup = dummy_backup();
    assert!(schedule_owner_ref(&backup).is_none());

    // A foreign-kind ownerRef (e.g. a Repository) doesn't count.
    let mut foreign = dummy_backup();
    foreign.metadata.owner_references = Some(vec![OwnerReference {
        api_version: crate::consts::API_VERSION.to_string(),
        kind: "Repository".to_string(),
        name: "nas".to_string(),
        uid: "uid-1".to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }]);
    assert!(schedule_owner_ref(&foreign).is_none());
}

#[test]
fn breaker_state_below_and_at_threshold() {
    let now = t(1_700_000_000);
    assert_eq!(breaker_state(4, 5, now, None), BreakerState::Allowed);
    assert_eq!(breaker_state(5, 5, now, None), BreakerState::Held);
}

#[test]
fn breaker_state_threshold_zero_disables() {
    let now = t(1_700_000_000);
    assert_eq!(
        breaker_state(1_000_000, 0, now, None),
        BreakerState::Allowed
    );
}

#[test]
fn breaker_state_ack_releases_at_or_before_deletion_timestamp_only() {
    let ack = t(1_700_000_000);
    let at_ack = t(1_700_000_000);
    let before_ack = t(1_699_999_000);
    let after_ack = t(1_700_000_001);
    assert_eq!(
        breaker_state(10, 5, at_ack, Some(ack)),
        BreakerState::Allowed
    );
    assert_eq!(
        breaker_state(10, 5, before_ack, Some(ack)),
        BreakerState::Allowed
    );
    // Newer than the ack: stays held despite the ack existing.
    assert_eq!(
        breaker_state(10, 5, after_ack, Some(ack)),
        BreakerState::Held
    );
}

#[test]
fn clamp_ack_pulls_future_acks_back_to_now() {
    let now = t(1_700_000_000);
    let future = t(1_700_001_000);
    let past = t(1_699_000_000);
    assert_eq!(clamp_ack(Some(future), now), Some(now));
    assert_eq!(clamp_ack(Some(past), now), Some(past));
    assert_eq!(clamp_ack(None, now), None);
}

// -- breaker store gate / parse_mass_deletion_ack --------------------------

#[test]
fn breaker_store_gate_requires_present_and_synced() {
    // The breaker reads its pending count through `Context::synced_snapshot_store`,
    // whose decision is `io::read_from_store`. The store-unset path must behave
    // IDENTICALLY to the not-yet-synced path: both are "can't count yet", never
    // "nothing pending".
    use crate::io::read_from_store;
    assert!(!read_from_store(false, false));
    assert!(!read_from_store(false, true)); // unset, even if a flag says synced
    assert!(!read_from_store(true, false)); // present but cold
    assert!(read_from_store(true, true)); // the only trustworthy case
}

#[test]
fn parse_mass_deletion_ack_absent_is_none_not_invalid() {
    let now = chrono::Utc::now();
    assert_eq!(parse_mass_deletion_ack(None, now), (None, false));
}

#[test]
fn parse_mass_deletion_ack_parses_and_clamps_to_now() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    // A past value passes through; a future value is clamped back to now.
    let (past, invalid) = parse_mass_deletion_ack(Some("2025-06-01T00:00:00Z"), now);
    assert!(!invalid);
    assert_eq!(
        past,
        Some(
            chrono::DateTime::parse_from_rfc3339("2025-06-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
        )
    );
    let (future, invalid) = parse_mass_deletion_ack(Some("2027-06-01T00:00:00Z"), now);
    assert!(!invalid);
    assert_eq!(future, Some(now));
}

#[test]
fn parse_mass_deletion_ack_unparseable_is_ignored_and_flagged() {
    // Fail-safe: a garbage value never disarms the breaker (None) and signals the
    // caller to warn (invalid = true).
    let now = chrono::Utc::now();
    assert_eq!(
        parse_mass_deletion_ack(Some("not-a-date"), now),
        (None, true)
    );
}

// -- should_emit_held_event (transition-only) ------------------------------

#[test]
fn should_emit_held_event_only_on_transition_into_held() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
    let cond = |status: &str| Condition {
        type_: crate::consts::DELETION_HELD_CONDITION.into(),
        status: status.into(),
        reason: crate::consts::MASS_DELETION_BREAKER_REASON.into(),
        message: String::new(),
        last_transition_time: Time(k8s_openapi::jiff::Timestamp::now()),
        observed_generation: None,
    };
    // No prior condition, or a prior `False`, → emit (this is the transition).
    assert!(should_emit_held_event(&[]));
    assert!(should_emit_held_event(&[cond("False")]));
    // Already `True` → suppress (no re-emit while it stays held).
    assert!(!should_emit_held_event(&[cond("True")]));
}

// -- reverify nudge: resolves the PINNED repo, then the shared io helper ---

#[tokio::test]
async fn reverify_nudge_targets_the_pinned_repository_and_swallows_errors() {
    use std::sync::{Arc, Mutex};
    let snap = |resolved: serde_json::Value| -> Snapshot {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Snapshot",
            "metadata": { "name": "s1", "namespace": "apps" },
            "spec": {},
            "status": { "resolved": resolved },
        }))
        .expect("valid Snapshot fixture")
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    // A 404 from the repository read must be swallowed (best-effort contract).
    let ctx = Context::test_context(kopiur_testkit::logging_client(
        log.clone(),
        http::StatusCode::NOT_FOUND,
        kopiur_testkit::not_found_body(),
        "apps",
        kopiur_testkit::LogFormat::MethodPath,
    ));
    // Unpinned: nothing to nudge, no API call at all.
    nudge_repository_reverify(&ctx, &snap(serde_json::json!({})), "s1", "apps").await;
    assert!(log.lock().unwrap().is_empty(), "{:?}", log.lock().unwrap());
    // Pinned: the shared io helper reads THAT repository (then would stamp it).
    let pinned = snap(serde_json::json!({ "repository": { "kind": "Repository", "name": "nas" } }));
    nudge_repository_reverify(&ctx, &pinned, "s1", "apps").await;
    let calls = log.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("GET ") && c.ends_with("/namespaces/apps/repositories/nas")),
        "{calls:?}"
    );
}
