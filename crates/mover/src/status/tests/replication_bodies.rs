//! Snapshot-replication status bodies and the lease-blocked record.

use super::*;

/// A source holding only checkpoints selects no identity. The run must
/// still say it skipped them, not a bare "nothing to replicate".
#[test]
fn snapshot_replicate_no_match_message_surfaces_skipped_checkpoints() {
    let mut stats = SnapshotReplicationRunStats::default();
    assert_eq!(
        snapshot_replicate_no_match_message(&stats),
        "no source identities matched the selection; nothing to replicate"
    );
    stats.incomplete_skipped = 2;
    let msg = snapshot_replicate_no_match_message(&stats);
    assert!(
        msg.contains("skipped 2 incomplete source snapshot(s)"),
        "{msg}"
    );
}

#[test]
fn snapshot_replicate_success_message_surfaces_skipped_checkpoints() {
    let mut stats = SnapshotReplicationRunStats {
        identities_selected: 1,
        snapshots_copied: 2,
        already_present: 3,
        pruned: 4,
        ..Default::default()
    };
    assert_eq!(
        snapshot_replicate_success_message(&stats),
        "replicated 2 snapshot(s) across 1 identity (3 already present, 4 pruned)"
    );
    stats.identities_selected = 2;
    stats.incomplete_skipped = 1;
    let msg = snapshot_replicate_success_message(&stats);
    assert!(
        msg.starts_with("replicated 2 snapshot(s) across 2 identities"),
        "{msg}"
    );
    assert!(
        msg.contains("skipped 1 incomplete source snapshot(s)"),
        "a skipped checkpoint must be visible on Ready, not only in the log: {msg}"
    );
}

#[test]
fn success_message_names_removed_stale_copies_only_when_there_are_some() {
    let mut stats = SnapshotReplicationRunStats::default();
    assert!(!snapshot_replicate_success_message(&stats).contains("removed"));
    stats.stale_copies_removed = 3;
    let msg = snapshot_replicate_success_message(&stats);
    assert!(msg.contains("removed 3 copy Snapshot(s)"), "{msg}");
}

#[test]
fn success_message_names_damaged_copies() {
    let mut stats = SnapshotReplicationRunStats::default();
    assert!(!snapshot_replicate_success_message(&stats).contains("missing files"));
    stats.damaged_copies = 1;
    let msg = snapshot_replicate_success_message(&stats);
    assert!(msg.contains("1 copy is missing files"), "{msg}");
    stats.damaged_copies = 2;
    let msg = snapshot_replicate_success_message(&stats);
    assert!(msg.contains("2 copies are missing files"), "{msg}");
    // Also when nothing matched: the copies of earlier runs are still there.
    let msg = snapshot_replicate_no_match_message(&stats);
    assert!(msg.contains("2 copies are missing files"), "{msg}");
}

#[test]
fn snapshot_replicate_ok_body_carries_last_run_and_ready_true() {
    let stats = SnapshotReplicationRunStats {
        identities_selected: 3,
        snapshots_copied: 5,
        already_present: 2,
        failed: 0,
        pruned: 1,
        stale_copies_removed: 4,
        damaged_copies: 2,
        incomplete_skipped: 1,
    };
    let body = snapshot_replicate_ok_body(
        "S3",
        &ts(),
        &stats,
        "ReplicationSucceeded",
        "replicated 5 snapshot(s)",
    );
    assert_eq!(body["status"]["phase"], "Succeeded");
    assert_eq!(body["status"]["lastReplicated"], ts().to_rfc3339());
    // lastRun's exact camelCase field names — the apiserver prunes drift.
    assert_eq!(body["status"]["lastRun"]["identitiesSelected"], 3);
    assert_eq!(body["status"]["lastRun"]["snapshotsCopied"], 5);
    assert_eq!(body["status"]["lastRun"]["alreadyPresent"], 2);
    assert_eq!(body["status"]["lastRun"]["failed"], 0);
    assert_eq!(body["status"]["lastRun"]["pruned"], 1);
    assert_eq!(body["status"]["lastRun"]["staleCopiesRemoved"], 4);
    assert_eq!(body["status"]["lastRun"]["damagedCopies"], 2);
    assert_eq!(body["status"]["lastRun"]["incompleteSkipped"], 1);
    let cond = &body["status"]["conditions"][0];
    assert_eq!(cond["type"], "Ready");
    assert_eq!(cond["status"], "True");
    assert_eq!(cond["reason"], "ReplicationSucceeded");
    assert!(
        cond["message"]
            .as_str()
            .unwrap()
            .contains("destination: S3"),
        "{cond}"
    );
    // observedGeneration stays 0: the controller heals it next pass.
    assert_eq!(cond["observedGeneration"], 0);
}

#[test]
fn snapshot_replicate_ok_body_supports_the_no_match_reason() {
    let body = snapshot_replicate_ok_body(
        "Filesystem",
        &ts(),
        &SnapshotReplicationRunStats::default(),
        "NoIdentitiesMatched",
        "no source identities matched the selection; nothing to replicate",
    );
    assert_eq!(body["status"]["phase"], "Succeeded");
    assert_eq!(
        body["status"]["conditions"][0]["reason"],
        "NoIdentitiesMatched"
    );
    assert_eq!(body["status"]["lastRun"]["identitiesSelected"], 0);
}

#[test]
fn snapshot_replicate_failed_body_is_ready_false_with_optional_stats() {
    // Without stats (a failure before any counters existed).
    let body = snapshot_replicate_failed_body("source password probe failed", None);
    assert_eq!(body["status"]["phase"], "Failed");
    let cond = &body["status"]["conditions"][0];
    assert_eq!(cond["type"], "Ready");
    assert_eq!(cond["status"], "False");
    assert_eq!(cond["reason"], "ReplicationFailed");
    assert_eq!(cond["message"], "source password probe failed");
    assert!(body["status"].get("lastRun").is_none());
    assert!(body["status"].get("lastReplicated").is_none());

    // With stats (post-verify misses carry the failed count).
    let stats = SnapshotReplicationRunStats {
        identities_selected: 2,
        snapshots_copied: 1,
        already_present: 0,
        failed: 3,
        pruned: 0,
        stale_copies_removed: 0,
        damaged_copies: 0,
        incomplete_skipped: 0,
    };
    let body = snapshot_replicate_failed_body("3 missing", Some(&stats));
    assert_eq!(body["status"]["conditions"][0]["message"], "3 missing");
    let damaged = SnapshotReplicationRunStats {
        damaged_copies: 2,
        ..stats
    };
    let failed = snapshot_replicate_failed_body("3 missing", Some(&damaged));
    let message = failed["status"]["conditions"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.starts_with("3 missing; 2 copies are missing files"),
        "{message}"
    );
    assert_eq!(body["status"]["lastRun"]["failed"], 3);
    assert_eq!(body["status"]["lastRun"]["snapshotsCopied"], 1);
}

#[test]
fn lease_blocked_records_observed_owner_and_false_condition() {
    let body = lease_blocked_body("other/owner", "LeaseHeldByOther", "held");
    assert_eq!(body["status"]["ownership"]["owner"], "other/owner");
    assert_eq!(body["status"]["conditions"][0]["status"], "False");
    assert_eq!(body["status"]["conditions"][0]["type"], "LeaseOwned");
}
