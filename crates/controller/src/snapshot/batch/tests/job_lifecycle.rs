use super::*;

fn view(
    name: &str,
    members: &[&str],
    state: BatchJobState,
    terminal_secs: Option<i64>,
) -> BatchJobView {
    BatchJobView {
        name: name.into(),
        members: members.iter().map(|s| s.to_string()).collect(),
        state,
        terminal_at: terminal_secs.and_then(|s| chrono::DateTime::from_timestamp(s, 0)),
    }
}

#[test]
fn member_of_a_live_job_is_live() {
    let jobs = vec![view("j1", &["a", "b"], BatchJobState::Live, None)];
    assert_eq!(
        member_disposition("a", &jobs),
        MemberDisposition::LiveMember
    );
}

#[test]
fn member_of_a_succeeded_job_is_succeeded() {
    let jobs = vec![view("j1", &["a", "b"], BatchJobState::Succeeded, Some(1))];
    assert_eq!(
        member_disposition("b", &jobs),
        MemberDisposition::SucceededMember
    );
}

#[test]
fn member_of_a_failed_job_is_failed() {
    let jobs = vec![view("j1", &["a"], BatchJobState::Failed, Some(1))];
    assert_eq!(
        member_disposition("a", &jobs),
        MemberDisposition::FailedMember
    );
}

#[test]
fn succeeded_wins_over_live_and_failed_for_the_same_uid() {
    // A UID that appears in an old FAILED job, a retry LIVE job, AND a SUCCEEDED
    // job must classify as SUCCEEDED (delete confirmed — release the finalizer),
    // never re-report failure or wait.
    let jobs = vec![
        view("old-failed", &["a"], BatchJobState::Failed, Some(1)),
        view("retry-live", &["a"], BatchJobState::Live, None),
        view("done", &["a"], BatchJobState::Succeeded, Some(2)),
    ];
    assert_eq!(
        member_disposition("a", &jobs),
        MemberDisposition::SucceededMember
    );
}

#[test]
fn live_wins_over_failed_for_the_same_uid() {
    // In a FAILED (old) + LIVE (retry) overlap, prefer waiting on the retry.
    let jobs = vec![
        view("old-failed", &["a"], BatchJobState::Failed, Some(1)),
        view("retry-live", &["a"], BatchJobState::Live, None),
    ];
    assert_eq!(
        member_disposition("a", &jobs),
        MemberDisposition::LiveMember
    );
}

#[test]
fn non_member_reports_whether_a_live_repo_batch_exists() {
    // A live batch exists for the repo, this CR is not in it.
    let jobs = vec![view("j1", &["x", "y"], BatchJobState::Live, None)];
    assert_eq!(
        member_disposition("me", &jobs),
        MemberDisposition::NotAMember {
            live_batch_exists: true
        }
    );
    // Only terminal jobs for others: no live batch.
    let jobs = vec![view("j1", &["x"], BatchJobState::Succeeded, Some(1))];
    assert_eq!(
        member_disposition("me", &jobs),
        MemberDisposition::NotAMember {
            live_batch_exists: false
        }
    );
    // No jobs at all.
    assert_eq!(
        member_disposition("me", &[]),
        MemberDisposition::NotAMember {
            live_batch_exists: false
        }
    );
}

// --- covered_uids (no-overlap exclusion set: LIVE ∪ SUCCEEDED, not FAILED) ---

#[test]
fn covered_uids_unions_live_and_succeeded_but_not_failed() {
    let jobs = vec![
        view("live1", &["a", "b"], BatchJobState::Live, None),
        view("live2", &["c"], BatchJobState::Live, None),
        view("done", &["d"], BatchJobState::Succeeded, Some(1)),
        view("failed", &["e"], BatchJobState::Failed, Some(1)),
    ];
    let uids = covered_uids(&jobs);
    // LIVE (a,b,c) AND SUCCEEDED (d) are covered: a member whose kopia snapshot a
    // succeeded batch already deleted must NOT be re-enrolled while it still holds
    // its finalizer (the re-inclusion stall this exclusion set exists to prevent).
    assert_eq!(
        uids,
        HashSet::from(["a".into(), "b".into(), "c".into(), "d".into()])
    );
    // A member whose ONLY coverage is a FAILED batch stays fireable — a genuine
    // retry is never blocked (mirrors member_disposition's Succeeded/Live > Failed).
    assert!(!uids.contains("e"));
}

#[test]
fn covered_uids_re_enrollment_guard_after_a_succeeded_wave() {
    // Regression for the uncapped concurrent-wave re-inclusion (e2e scenario 6):
    // wave-1 (a,b) SUCCEEDED but not yet drained; wave-2 (c,d) pending. The fireable
    // set for wave-2 must be EXACTLY (c,d) — never re-including the drained-pending
    // a,b — so wave-2's batch is disjoint from wave-1's, not (a,b,c,d).
    let jobs = vec![view(
        "wave1",
        &["a", "b"],
        BatchJobState::Succeeded,
        Some(1),
    )];
    let pending = vec![
        member("a", 1),
        member("b", 2),
        member("c", 3),
        member("d", 4),
    ];
    let fireable = fireable_members(pending, &covered_uids(&jobs));
    let uids: Vec<&str> = fireable.iter().map(|m| m.uid.as_str()).collect();
    assert_eq!(uids, vec!["c", "d"]);
}

// --- reap_targets ---

fn holding(uids: &[&str]) -> HashSet<String> {
    uids.iter().map(|s| s.to_string()).collect()
}

#[test]
fn succeeded_job_reaped_only_once_all_members_drained() {
    let now = chrono::DateTime::from_timestamp(1000, 0).unwrap();
    let jobs = vec![view("done", &["a", "b"], BatchJobState::Succeeded, Some(1))];
    // A member still holding the finalizer spares the Job (not yet drained).
    assert!(reap_targets(&jobs, &holding(&["b"]), now, FAILED_BATCH_REAP_AGE).is_empty());
    // All members drained => reap with the Succeeded outcome (single count point).
    let reaped = reap_targets(&jobs, &holding(&[]), now, FAILED_BATCH_REAP_AGE);
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].name, "done");
    assert_eq!(reaped[0].outcome, BatchJobOutcome::Succeeded);
    // Member count is carried for the metric point (unused for Succeeded —
    // its members each emit `deleted` on drain — but still populated).
    assert_eq!(reaped[0].members, 2);
}

#[test]
fn failed_job_reaped_only_after_the_back_off() {
    let terminal = 1000;
    let jobs = vec![view(
        "failed",
        &["a"],
        BatchJobState::Failed,
        Some(terminal),
    )];
    // Members still hold the finalizer (delete failed) — irrelevant to a failed
    // reap; only age gates it.
    let holding = holding(&["a"]);
    // 59s old: too young.
    let young = chrono::DateTime::from_timestamp(terminal + 59, 0).unwrap();
    assert!(reap_targets(&jobs, &holding, young, FAILED_BATCH_REAP_AGE).is_empty());
    // 60s old: reap with the Failed outcome.
    let old = chrono::DateTime::from_timestamp(terminal + 60, 0).unwrap();
    let reaped = reap_targets(&jobs, &holding, old, FAILED_BATCH_REAP_AGE);
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].outcome, BatchJobOutcome::Failed);
    // The FAILED reap carries the member count — the single point where the
    // per-member `failed` metric is emitted (once, for every reaped member).
    assert_eq!(reaped[0].members, 1);
}

#[test]
fn live_job_is_never_reaped_and_skewed_timestamps_are_safe() {
    let now = chrono::DateTime::from_timestamp(1000, 0).unwrap();
    // A live job is never a reap target, whatever the finalizer set.
    let live = vec![view("live", &["a"], BatchJobState::Live, None)];
    assert!(reap_targets(&live, &holding(&[]), now, FAILED_BATCH_REAP_AGE).is_empty());
    // A failed job with a FUTURE terminal_at (clock skew) is not-yet-old-enough.
    let future = vec![view("failed", &["a"], BatchJobState::Failed, Some(5000))];
    assert!(reap_targets(&future, &holding(&[]), now, FAILED_BATCH_REAP_AGE).is_empty());
    // A failed job with no terminal_at is spared (the sweep backstop gets it).
    let no_ts = vec![view("failed", &["a"], BatchJobState::Failed, None)];
    assert!(reap_targets(&no_ts, &holding(&[]), now, FAILED_BATCH_REAP_AGE).is_empty());
}
