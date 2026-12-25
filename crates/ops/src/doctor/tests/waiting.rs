//! What an object waits on, beyond the headline cases in `stuck_work`.

use super::*;

const OLD: i64 = 90 * 24 * 60;

fn hour() -> chrono::Duration {
    chrono::Duration::hours(1)
}

/// `Ready=False` with `reason`, unchanged since the restore was created: the
/// condition keeps its transition time when only its reason changes.
fn never_ready(reason: &str) -> serde_json::Value {
    let mut ready = condition("Ready", "False", reason, "waiting");
    ready["lastTransitionTime"] = ago(OLD).into();
    ready
}

fn claimed(since_minutes: i64) -> serde_json::Value {
    let mut c = condition(
        kopiur_api::consts::AWAITING_CLAIM_CONDITION,
        "False",
        "ClaimsObserved",
        "claimed",
    );
    c["lastTransitionTime"] = ago(since_minutes).into();
    c
}

/// Records for several claims, each `(phase, reason)`.
fn with_claims(mut restore: Restore, claims: &[(&str, &str)]) -> Restore {
    let claims: serde_json::Map<String, serde_json::Value> = claims
        .iter()
        .enumerate()
        .map(|(i, (phase, reason))| {
            let record = serde_json::json!({ "phase": phase, "reason": reason });
            (format!("data-{i}"), record)
        })
        .collect();
    restore.status.as_mut().expect("status").claims =
        serde_json::from_value(claims.into()).expect("claims fixture");
    restore
}

/// #813 for a restore that was never `Ready`: its `Ready` condition dates from
/// creation, so the outage is dated by the operator's own record of it.
#[test]
fn an_outage_is_dated_by_the_operators_record_when_ready_never_changed() {
    let paused = |minutes| {
        let mut r = restore_at("Pending", OLD, vec![never_ready("RepositoryNotReady")]);
        r.status.as_mut().expect("status").wait_paused_at = Some(ago(minutes));
        r
    };
    let retrying = |minutes| {
        let mut r = restore_at("Pending", OLD, vec![never_ready("AwaitingRepositoryRetry")]);
        r.status.as_mut().expect("status").retry = Some(kopiur_api::RestoreRetryStatus {
            first_failed_at: Some(ago(minutes)),
            ..Default::default()
        });
        r
    };
    let newly_claimed = |minutes| {
        let conditions = vec![never_ready("RepositoryNotReady"), claimed(minutes)];
        restore_at("Pending", OLD, conditions)
    };
    for (recent, long) in [
        (paused(5), paused(120)),
        (retrying(5), retrying(120)),
        (newly_claimed(5), newly_claimed(120)),
    ] {
        assert_eq!(restore_stuck(&recent, None, now(), hour()), None);
        assert_eq!(
            restore_stuck(&long, None, now(), hour()),
            Some(StuckKind::Overdue)
        );
    }
}

/// With several claims `Ready` carries only a summary; the hold is recorded on
/// each claim.
#[test]
fn a_suspended_repository_is_found_on_the_claims_of_a_shared_populator() {
    let suspended = RepositoryNow {
        suspended: true,
        not_ready_since: None,
    };
    let shared = |phase: &str, ready: &str, claims: &[(&str, &str)]| {
        let conditions = vec![never_ready(ready), claimed(OLD)];
        let restore = with_claims(restore_at(phase, OLD, conditions), claims);
        restore_stuck(&restore, Some(&suspended), now(), hour())
    };
    let done = ("Populated", "RestoreSucceeded");
    let held = ("Pending", "RepositorySuspended");
    assert_eq!(shared("Pending", "PopulatingPrimePvc", &[done, held]), None);
    // A sibling's mover is running: that one can still be stuck.
    assert_eq!(
        shared(
            "Restoring",
            "PopulatingPrimePvc",
            &[("Populating", "PopulatingPrimePvc"), held]
        ),
        Some(StuckKind::Overdue)
    );
}

/// A deletion is not waiting for a claim or a repository to resume.
#[test]
fn a_wedged_deletion_is_overdue_whatever_the_object_waited_on() {
    let suspended = never_ready("RepositorySuspended");
    let mut unclaimed = claimed(OLD);
    unclaimed["status"] = "True".into();
    for condition in [suspended, unclaimed] {
        let mut r = restore_at("Pending", OLD, vec![condition]);
        let deleted = snapshot(
            serde_json::json!({ "name": "x", "deletionTimestamp": ago(180) }),
            serde_json::json!({}),
        );
        r.metadata.deletion_timestamp = deleted.metadata.deletion_timestamp;
        assert_eq!(
            restore_stuck(&r, None, now(), hour()),
            Some(StuckKind::Overdue)
        );
    }
}
