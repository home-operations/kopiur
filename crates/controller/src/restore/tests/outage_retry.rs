use super::*;

#[test]
fn retry_backoff_doubles_from_initial_and_stops_at_max() {
    let secs = |n: u32| {
        retry_backoff(
            n,
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(600),
        )
        .as_secs()
    };
    assert_eq!(
        [1, 2, 3, 4, 5, 6].map(secs),
        [30, 60, 120, 240, 480, 600],
        "30s doubling to the 10m ceiling"
    );
    // Attempt 0 (never produced, but must not underflow) and absurd counts.
    assert_eq!(secs(0), 30);
    assert_eq!(secs(64), 600);
    assert_eq!(secs(u32::MAX), 600);
    // Custom pacing, and a zero that admission would reject never yields a
    // zero delay (a hot loop).
    let custom = retry_backoff(
        3,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(1800),
    );
    assert_eq!(custom.as_secs(), 240);
    assert_eq!(
        retry_backoff(1, std::time::Duration::ZERO, std::time::Duration::ZERO).as_secs(),
        1
    );
}

#[test]
fn a_rerun_overwrites_unless_the_options_say_keep_what_exists() {
    // Decoded from JSON, the cluster's wire format.
    let opts = |v: serde_json::Value| -> kopiur_api::restore::RestoreOptions {
        serde_json::from_value(v).expect("RestoreOptions decodes")
    };
    assert!(rerun_overwrites(None));
    assert!(rerun_overwrites(Some(&opts(serde_json::json!({})))));
    assert!(rerun_overwrites(Some(&opts(
        serde_json::json!({ "overwriteFiles": true })
    ))));
    assert!(!rerun_overwrites(Some(&opts(
        serde_json::json!({ "skipExisting": true })
    ))));
    assert!(!rerun_overwrites(Some(&opts(
        serde_json::json!({ "overwriteFiles": false })
    ))));

    // A populator's prime is ours, so the worst case is "recreate it".
    assert_eq!(populator_dirty_target(None), DirtyTarget::Rerunnable);
    assert_eq!(
        populator_dirty_target(Some(&opts(serde_json::json!({ "skipExisting": true })))),
        DirtyTarget::Recreatable
    );
    // A direct target is the user's: no recreate, and a stream is never re-fed.
    let pvc_ref: RestoreTarget =
        serde_json::from_value(serde_json::json!({ "pvcRef": { "name": "data" } })).unwrap();
    assert_eq!(direct_dirty_target(&pvc_ref, None), DirtyTarget::Rerunnable);
    assert_eq!(
        direct_dirty_target(
            &pvc_ref,
            Some(&opts(serde_json::json!({ "skipExisting": true })))
        ),
        DirtyTarget::Unsafe
    );
    let stream: RestoreTarget = serde_json::from_value(serde_json::json!({
        "streamExec": {
            "fileName": "dump.sql",
            "workloadExec": {
                "podSelector": { "matchLabels": { "app": "db" } },
                "command": ["psql"]
            }
        }
    }))
    .expect("a streamExec target decodes");
    assert_eq!(direct_dirty_target(&stream, None), DirtyTarget::Unsafe);
}

#[test]
fn only_a_repository_outage_is_retried() {
    use kopiur_mover::error::KopiaOp;
    let now = at("2026-12-01T00:00:00Z");
    let decide = |failure: Option<&kopiur_api::common::FailureBlock>| {
        mover_failure_disposition(
            ObservedFailure {
                failure,
                job_uid: Some("job-1"),
                pod_attempts: Some(1),
            },
            DirtyTarget::Rerunnable,
            retry_limits(None, None),
            None,
            now,
        )
    };
    // The mover said nothing: NOT evidence of an outage.
    assert_eq!(decide(None), MoverFailureDisposition::Terminal);
    // Wrong password at connect: the backend is involved, waiting won't fix it.
    let mut auth = outage_block(KopiaOp::RepositoryConnect);
    auth.kopia_error_class = kopiur_kopia::KopiaErrorClass::AuthFailure.as_str().into();
    assert_eq!(decide(Some(&auth)), MoverFailureDisposition::Terminal);
    // A source-side failure.
    let mut other = outage_block(KopiaOp::SnapshotRestore);
    other.kopia_error_class = kopiur_kopia::KopiaErrorClass::NotFound.as_str().into();
    assert_eq!(decide(Some(&other)), MoverFailureDisposition::Terminal);

    // The outage itself: counted once, first failure stamped, 30s backoff, the
    // Job pinned so it is never counted again, and the reason kept.
    let block = outage_block(KopiaOp::RepositoryConnect);
    let MoverFailureDisposition::Retry {
        retry,
        recreate_target,
    } = decide(Some(&block))
    else {
        panic!("a repository outage is retried");
    };
    assert!(!recreate_target);
    assert_eq!(retry.attempts, 1);
    assert_eq!(
        retry.first_failed_at.as_deref(),
        Some("2026-12-01T00:00:00+00:00")
    );
    assert_eq!(
        retry.next_attempt_at.as_deref(),
        Some("2026-12-01T00:00:30+00:00")
    );
    assert_eq!(retry.counted_job_uid.as_deref(), Some("job-1"));
    let last = retry
        .last_failure
        .expect("the reason is kept for the reader");
    assert_eq!(last.class, "RepositoryUnavailable");
    assert_eq!(last.op.as_deref(), Some("repository connect"));
    assert!(last.message.contains("unreachable"), "{}", last.message);

    // `onRepositoryUnavailable: Fail` turns it all off.
    assert_eq!(
        mover_failure_disposition(
            ObservedFailure {
                failure: Some(&block),
                job_uid: Some("job-1"),
                pod_attempts: Some(1),
            },
            DirtyTarget::Rerunnable,
            kopiur_api::RepositoryOutagePolicy::Fail,
            None,
            now,
        ),
        MoverFailureDisposition::Terminal
    );
}

#[test]
fn the_same_failed_job_is_never_counted_twice() {
    use kopiur_mover::error::KopiaOp;
    let block = outage_block(KopiaOp::RepositoryConnect);
    let counted = kopiur_api::RestoreRetryStatus {
        attempts: 2,
        first_failed_at: Some("2026-12-01T00:00:00Z".into()),
        next_attempt_at: Some("2026-12-01T00:02:00Z".into()),
        counted_job_uid: Some("job-2".into()),
        last_failure: None,
    };
    let decide = |job_uid: Option<&str>| {
        mover_failure_disposition(
            ObservedFailure {
                failure: Some(&block),
                job_uid,
                pod_attempts: Some(1),
            },
            DirtyTarget::Rerunnable,
            retry_limits(None, None),
            Some(&counted),
            at("2026-12-01T00:03:00Z"),
        )
    };
    // The delete has not landed (or the controller restarted between the
    // status write and the delete): the Job is still there, already counted.
    assert_eq!(
        decide(Some("job-2")),
        MoverFailureDisposition::AlreadyCounted
    );
    // The NEXT Job failing is a new failure: attempts grow, backoff doubles,
    // and the first-failure time is kept.
    let MoverFailureDisposition::Retry { retry, .. } = decide(Some("job-3")) else {
        panic!("a new Job's outage is counted");
    };
    assert_eq!(retry.attempts, 3);
    assert_eq!(
        retry.first_failed_at.as_deref(),
        Some("2026-12-01T00:00:00Z")
    );
    assert_eq!(
        retry.next_attempt_at.as_deref(),
        Some("2026-12-01T00:05:00+00:00")
    );
    assert_eq!(retry.counted_job_uid.as_deref(), Some("job-3"));
}

#[test]
fn a_possibly_written_target_is_retried_only_when_that_is_safe() {
    use kopiur_mover::error::KopiaOp;
    let now = at("2026-12-01T00:00:00Z");
    let decide = |op: KopiaOp, pod_attempts: Option<i32>, dirty: DirtyTarget| {
        let block = outage_block(op);
        mover_failure_disposition(
            ObservedFailure {
                failure: Some(&block),
                job_uid: Some("job-1"),
                pod_attempts,
            },
            dirty,
            retry_limits(None, None),
            None,
            now,
        )
    };
    let retried = |d: &MoverFailureDisposition| match d {
        MoverFailureDisposition::Retry {
            recreate_target, ..
        } => Some(*recreate_target),
        MoverFailureDisposition::Terminal
        | MoverFailureDisposition::Exhausted { .. }
        | MoverFailureDisposition::AlreadyCounted => None,
    };
    // One pod, failed at connect: nothing was written, whatever the target.
    for dirty in [
        DirtyTarget::Rerunnable,
        DirtyTarget::Recreatable,
        DirtyTarget::Unsafe,
    ] {
        assert_eq!(
            retried(&decide(KopiaOp::RepositoryConnect, Some(1), dirty)),
            Some(false),
            "{dirty:?}"
        );
    }
    // Several pods ran (or the Job is gone, so the count is unknown): the
    // connect block on record may be the FIRST pod's, and a later one may have
    // written before dying. The same goes for a failure during the write.
    for (op, pods) in [
        (KopiaOp::RepositoryConnect, Some(3)),
        (KopiaOp::RepositoryConnect, None),
        (KopiaOp::SnapshotRestore, Some(1)),
    ] {
        assert_eq!(
            retried(&decide(op, pods, DirtyTarget::Rerunnable)),
            Some(false),
            "a re-run overwrites: {op:?} {pods:?}"
        );
        assert_eq!(
            retried(&decide(op, pods, DirtyTarget::Recreatable)),
            Some(true),
            "the prime is recreated: {op:?} {pods:?}"
        );
        assert_eq!(
            decide(op, pods, DirtyTarget::Unsafe),
            MoverFailureDisposition::Terminal,
            "a user's PVC under skipExisting, or a stream: {op:?} {pods:?}"
        );
    }
}

#[test]
fn retries_stop_at_the_attempt_cap_or_the_time_limit() {
    use kopiur_mover::error::KopiaOp;
    let block = outage_block(KopiaOp::RepositoryConnect);
    let prev = |attempts: u32| kopiur_api::RestoreRetryStatus {
        attempts,
        first_failed_at: Some("2026-12-01T00:00:00Z".into()),
        ..Default::default()
    };
    let decide = |policy, prev: Option<&kopiur_api::RestoreRetryStatus>, now: &str| {
        mover_failure_disposition(
            ObservedFailure {
                failure: Some(&block),
                job_uid: Some("job-n"),
                pod_attempts: Some(1),
            },
            DirtyTarget::Rerunnable,
            policy,
            prev,
            at(now),
        )
    };
    let exhausted = |d: MoverFailureDisposition| match d {
        MoverFailureDisposition::Exhausted { retry } => Some(retry.attempts),
        MoverFailureDisposition::Terminal
        | MoverFailureDisposition::Retry { .. }
        | MoverFailureDisposition::AlreadyCounted => None,
    };
    // maxAttempts counts failed attempts: 1 means "one try, then give up".
    assert_eq!(
        exhausted(decide(
            retry_limits(Some(1), None),
            None,
            "2026-12-01T00:00:00Z"
        )),
        Some(1)
    );
    // Under the cap: retried. At it: exhausted.
    assert_eq!(
        exhausted(decide(
            retry_limits(Some(3), None),
            Some(&prev(1)),
            "2026-12-01T00:01:00Z"
        )),
        None
    );
    assert_eq!(
        exhausted(decide(
            retry_limits(Some(3), None),
            Some(&prev(2)),
            "2026-12-01T00:02:00Z"
        )),
        Some(3)
    );
    // `within` is measured from the FIRST failure, not the latest.
    assert_eq!(
        exhausted(decide(
            retry_limits(None, Some(3600)),
            Some(&prev(5)),
            "2026-12-01T00:59:00Z"
        )),
        None
    );
    assert_eq!(
        exhausted(decide(
            retry_limits(None, Some(3600)),
            Some(&prev(5)),
            "2026-12-01T01:00:01Z"
        )),
        Some(6)
    );
    // No cap and no limit: attempt 500 still retries (the owner's default).
    assert_eq!(
        exhausted(decide(
            retry_limits(None, None),
            Some(&prev(499)),
            "2026-12-20T00:00:00Z"
        )),
        None
    );
}

#[test]
fn retry_wait_is_the_time_left_until_the_next_attempt() {
    let retry = kopiur_api::RestoreRetryStatus {
        attempts: 1,
        next_attempt_at: Some("2026-12-01T00:01:00Z".into()),
        ..Default::default()
    };
    assert_eq!(
        retry_wait(Some(&retry), at("2026-12-01T00:00:20Z")),
        Some(std::time::Duration::from_secs(40))
    );
    // The time has come, or passed.
    assert_eq!(retry_wait(Some(&retry), at("2026-12-01T00:01:00Z")), None);
    assert_eq!(retry_wait(Some(&retry), at("2026-12-01T09:00:00Z")), None);
    // No retry pending, or a stamp that cannot be read: never block on it.
    assert_eq!(retry_wait(None, at("2026-12-01T00:00:00Z")), None);
    let unreadable = kopiur_api::RestoreRetryStatus {
        next_attempt_at: Some("soon".into()),
        ..Default::default()
    };
    assert_eq!(
        retry_wait(Some(&unreadable), at("2026-12-01T00:00:00Z")),
        None
    );
}
