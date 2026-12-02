use super::*;

// --- deletion_requeue -------------------------------------------------

// --- unacked_breaker_count / newest_pending_deletion -----------------

/// A pending member with an explicit external flag and deletion time.
fn member_ext(uid: &str, secs: i64, external: bool) -> PendingMember {
    PendingMember {
        external,
        ..member(uid, secs)
    }
}

#[test]
fn unacked_breaker_count_excludes_operator_prunes() {
    // Two external + one operator-pruned (external: false), no ack.
    let pending = vec![
        member_ext("a", 1, true),
        member_ext("b", 2, true),
        member_ext("c", 3, false),
    ];
    assert_eq!(unacked_breaker_count(&pending, None), 2);
}

#[test]
fn unacked_breaker_count_excludes_acknowledged() {
    // deletionTimestamps at 100/200/300; ack at 200 releases 100 and 200
    // (`<= ack`), leaving only the 300 one unacked.
    let pending = vec![
        member_ext("a", 100, true),
        member_ext("b", 200, true),
        member_ext("c", 300, true),
    ];
    let ack = chrono::DateTime::from_timestamp(200, 0);
    assert_eq!(unacked_breaker_count(&pending, ack), 1);
}

#[test]
fn unacked_breaker_count_absent_ack_counts_all_external() {
    let pending = vec![member_ext("a", 100, true), member_ext("b", 200, true)];
    assert_eq!(unacked_breaker_count(&pending, None), 2);
}

#[test]
fn newest_pending_deletion_is_the_max_external_timestamp() {
    // The operator-pruned (later) member must NOT win — only external ones count.
    let pending = vec![
        member_ext("a", 100, true),
        member_ext("b", 300, true),
        member_ext("c", 999, false),
    ];
    assert_eq!(
        newest_pending_deletion(&pending),
        chrono::DateTime::from_timestamp(300, 0)
    );
}

#[test]
fn newest_pending_deletion_none_without_external_members() {
    let pending = vec![member_ext("c", 100, false)];
    assert_eq!(newest_pending_deletion(&pending), None);
    assert_eq!(newest_pending_deletion(&[]), None);
}

#[test]
fn deletion_requeue_mapping() {
    assert_eq!(
        deletion_requeue(DeletionRequeue::LiveJob),
        Duration::from_secs(15)
    );
    assert_eq!(
        deletion_requeue(DeletionRequeue::Throttled),
        Duration::from_secs(30)
    );
    assert_eq!(
        deletion_requeue(DeletionRequeue::JobFailed),
        Duration::from_secs(60)
    );
    assert_eq!(
        deletion_requeue(DeletionRequeue::Held),
        Duration::from_secs(300)
    );
    assert_eq!(
        deletion_requeue(DeletionRequeue::Accumulating(Duration::from_secs(7))),
        Duration::from_secs(7)
    );
}

// --- oldest_first_truncated UID tiebreak (deterministic wave membership) ---

#[test]
fn oldest_first_truncated_breaks_equal_timestamps_by_uid() {
    // Three members deleted in the SAME second; truncate to 2. The tiebreak
    // must select the two lexicographically-smallest UIDs, deterministically,
    // regardless of input order — otherwise the batch NAME flaps between waves.
    let now = 100;
    let a = vec![
        member("uid-c", now),
        member("uid-a", now),
        member("uid-b", now),
    ];
    let b = vec![
        member("uid-b", now),
        member("uid-c", now),
        member("uid-a", now),
    ];
    let ta_v = oldest_first_truncated(&a, 2);
    let tb_v = oldest_first_truncated(&b, 2);
    let ta: Vec<&str> = ta_v.iter().map(|m| m.uid.as_str()).collect();
    let tb: Vec<&str> = tb_v.iter().map(|m| m.uid.as_str()).collect();
    assert_eq!(ta, vec!["uid-a", "uid-b"]);
    assert_eq!(ta, tb, "same set, different order => identical truncation");
}
