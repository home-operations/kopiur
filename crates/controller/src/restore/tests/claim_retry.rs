use super::*;

/// A re-created PVC starts with no retry bookkeeping: the dead claimant's
/// attempt count must not exhaust the new claim on its first failure.
#[test]
fn a_re_armed_claim_drops_the_previous_claims_retry_record() {
    let prev = kopiur_api::RestoreClaimStatus {
        uid: Some("old".into()),
        retry: Some(kopiur_api::RestoreRetryStatus {
            attempts: 4,
            counted_job_uid: Some("job-uid".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let next = kopiur_api::RestoreClaimStatus {
        uid: Some("new".into()),
        phase: Some(RestoreClaimPhase::Pending),
        ..Default::default()
    };
    let body = plan::claim_merge_body(Some(&prev), &next);
    assert_eq!(body["retry"], serde_json::Value::Null, "{body}");
}

fn failed_claim(
    reason: &str,
    failure: Option<kopiur_api::common::FailureBlock>,
) -> kopiur_api::RestoreClaimStatus {
    kopiur_api::RestoreClaimStatus {
        uid: Some("live".into()),
        phase: Some(RestoreClaimPhase::Failed),
        reason: Some(reason.into()),
        job: Some("app-populate-abc".into()),
        pvc_prime: Some("prime-live".into()),
        failure,
        ..Default::default()
    }
}

/// The upgrade heal, and its guard. A claim that `Failed` on a repository
/// outage before this build is driven again. A claim that failed for any
/// OTHER reason is not, even when its record carries a `RepositoryUnavailable`
/// block: the mover never clears that block, so it can be left over from an
/// earlier pod of the same Job.
#[test]
fn a_claim_failed_by_an_outage_is_driven_again_and_no_other_failed_claim_is() {
    use kopiur_mover::error::KopiaOp;
    let now = at("2026-12-01T00:00:00Z");
    let policy = retry_limits(None, None);
    let outage = || Some(outage_block(KopiaOp::RepositoryConnect));

    let healed = failed_claim("MoverJobFailed", outage());
    assert!(failed_claim_retryable(&healed, policy, now));
    assert_eq!(claim_drive(Some(&healed), "live", true), ClaimDrive::Drive);

    // THE data-safety case: a hijacked populate keeps its prime PVC on purpose
    // (it holds half-written data). A stale outage block must not get it
    // re-driven, which would end in that prime being deleted.
    let hijacked = failed_claim("PopulateHijacked", outage());
    assert!(!failed_claim_retryable(&hijacked, policy, now));
    for reason in [
        "MoverPodWedged",
        "SnapshotNotFound",
        "SourcePathAmbiguous",
        "RepositoryRetriesExhausted",
        "SomethingANewerOperatorWrote",
    ] {
        assert!(
            !failed_claim_retryable(&failed_claim(reason, outage()), policy, now),
            "{reason}"
        );
    }
    // A record with no reason at all is never re-driven.
    let mut reasonless = failed_claim("MoverJobFailed", outage());
    reasonless.reason = None;
    assert!(!failed_claim_retryable(&reasonless, policy, now));

    // MoverJobFailed for another cause, or with nothing on record.
    assert!(!failed_claim_retryable(
        &failed_claim("MoverJobFailed", None),
        policy,
        now
    ));
    let mut auth = outage_block(KopiaOp::RepositoryConnect);
    auth.kopia_error_class = kopiur_kopia::KopiaErrorClass::AuthFailure.as_str().into();
    assert!(!failed_claim_retryable(
        &failed_claim("MoverJobFailed", Some(auth)),
        policy,
        now
    ));

    // Retries turned off, or already used up.
    assert!(!failed_claim_retryable(
        &healed,
        kopiur_api::RepositoryOutagePolicy::Fail,
        now
    ));
    assert!(!failed_claim_retryable(
        &healed,
        retry_limits(Some(1), None),
        now
    ));

    // Only a `Failed` record: a claim in any other phase is driven (or not) on
    // its own terms.
    let mut populated = failed_claim("MoverJobFailed", outage());
    populated.phase = Some(RestoreClaimPhase::Populated);
    assert!(!failed_claim_retryable(&populated, policy, now));

    // And `retryable` never overrides the other two outcomes: a re-created PVC
    // still re-arms, and a settled success stays settled.
    assert_eq!(
        claim_drive(Some(&healed), "a-new-uid", true),
        ClaimDrive::ReArm {
            stale_uid: "live".into()
        }
    );
    assert_eq!(
        claim_drive(Some(&populated), "live", true),
        ClaimDrive::Settled
    );
    assert_eq!(
        claim_drive(Some(&healed), "live", false),
        ClaimDrive::Settled
    );
}

#[test]
fn counting_a_failure_clears_the_movers_last_words_and_keeps_the_pin() {
    use kopiur_mover::error::KopiaOp;
    let mut prev = failed_claim(
        "MoverJobFailed",
        Some(outage_block(KopiaOp::RepositoryConnect)),
    );
    prev.phase = Some(RestoreClaimPhase::Populating);
    prev.log_tail = Some("connection refused".into());
    prev.observed_at = Some("2026-12-01T00:00:00Z".into());
    prev.resolved = Some(Default::default());
    prev.wait_started_at = Some("2026-12-01T00:00:00Z".into());

    let next = kopiur_api::RestoreClaimStatus {
        uid: Some("live".into()),
        phase: Some(RestoreClaimPhase::Pending),
        reason: Some("AwaitingRepositoryRetry".into()),
        pvc_prime: Some("prime-live".into()),
        resolved: prev.resolved.clone(),
        retry: Some(kopiur_api::RestoreRetryStatus {
            attempts: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(claim_failure_counted(&prev, &next));
    let body = claim_merge_body(Some(&prev), &next);
    // The mover's words describe a Job that is about to be deleted.
    for key in ["failure", "logTail", "observedAt"] {
        assert_eq!(body[key], serde_json::Value::Null, "{key}: {body}");
    }
    // The Job and the spent window go; the prime and the pin stay.
    assert_eq!(body["job"], serde_json::Value::Null, "{body}");
    assert_eq!(body["waitStartedAt"], serde_json::Value::Null, "{body}");
    assert_eq!(body["pvcPrime"], "prime-live");
    assert!(body.get("resolved").is_some_and(|r| !r.is_null()), "{body}");
    assert_eq!(body["retry"]["attempts"], 1);

    // A pass that counts nothing leaves the mover's keys alone, as before.
    let waiting = next.clone();
    assert!(!claim_failure_counted(&next, &waiting));
    let body = claim_merge_body(Some(&next), &waiting);
    for key in ["failure", "logTail", "observedAt"] {
        assert!(body.get(key).is_none(), "{key}: {body}");
    }
}

#[test]
fn a_claim_waiting_to_retry_is_in_flight_and_held_like_an_unlaunched_one() {
    let waiting = kopiur_api::RestoreClaimStatus {
        uid: Some("live".into()),
        phase: Some(RestoreClaimPhase::Pending),
        reason: Some("AwaitingRepositoryRetry".into()),
        pvc_prime: Some("prime-live".into()),
        retry: Some(kopiur_api::RestoreRetryStatus {
            attempts: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    // Not Failed: the Restore is not stalled and `kubectl wait` keeps waiting.
    assert_eq!(claim_class(waiting.phase.as_ref()), ClaimClass::InFlight);
    let claims = [("data".to_string(), waiting.clone())].into();
    assert_eq!(
        aggregate_phase(&aggregate_claims(&claims)),
        RestorePhase::Pending
    );
    // No Job: so the repository hold applies to it, exactly as to a new claim.
    assert!(claim_awaiting_launch(Some(&waiting)));
    assert_eq!(
        claim_drive(Some(&waiting), "live", false),
        ClaimDrive::Drive
    );
    // Its artifacts may be reaped if the claimant goes away.
    assert!(claim_artifacts_reapable(waiting.reason.as_deref()));
}

#[test]
fn the_retry_messages_say_what_happened_when_it_runs_again_and_what_to_check() {
    let retry = kopiur_api::RestoreRetryStatus {
        attempts: 2,
        next_attempt_at: Some("2026-12-01T00:01:00+00:00".into()),
        last_failure: Some(kopiur_api::RetryFailure {
            class: "RepositoryUnavailable".into(),
            op: Some("repository connect".into()),
            message: "repository backend is unreachable".into(),
        }),
        ..Default::default()
    };
    let msg = repository_retry_message("populator: claiming PVC `data`", &retry, Some("nas"));
    assert_eq!(
        msg,
        "populator: claiming PVC `data`: attempt 2 failed: repository backend is unreachable; \
         retrying at 2026-12-01T00:01:00+00:00. Fix: check Repository `nas`."
    );
    // Same inputs, same bytes: nothing in it moves between reconciles.
    assert_eq!(
        msg,
        repository_retry_message("populator: claiming PVC `data`", &retry, Some("nas"))
    );
    let gave_up = repository_retries_exhausted_message("restore", &retry);
    assert!(gave_up.contains("gave up after 2"), "{gave_up}");
    assert!(
        gave_up.contains("policy.repositoryRetry") && gave_up.contains("Fix:"),
        "{gave_up}"
    );
}
