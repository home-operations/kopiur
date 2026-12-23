use super::*;

#[test]
fn one_controller_replica_is_a_scrapable_target() {
    assert_eq!(single_scrape_target(Some(1), Some(1)), Ok(()));
    // `spec.replicas` unset defaults to one.
    assert_eq!(single_scrape_target(None, Some(1)), Ok(()));
}

/// The state a failed `leader_election` run left behind: two replicas, so the
/// Service proxy answered from either pod and a counter "went backwards" by
/// the leader's whole count between two scrapes.
#[test]
fn two_desired_replicas_are_refused_with_the_fix() {
    let err = single_scrape_target(Some(2), Some(2)).expect_err("two pods serve /metrics");
    assert!(err.contains("spec.replicas=2"), "{err}");
    assert!(err.contains("per-pod"), "{err}");
    assert!(
        err.contains("kubectl -n kopiur-e2e scale deployment/kopiur-controller --replicas=1"),
        "{err}"
    );
}

/// Mid-rollout (or mid scale-down) the spec already says one while two pods
/// still exist; a scrape then is just as ambiguous.
#[test]
fn a_second_pod_still_present_is_refused() {
    let err = single_scrape_target(Some(1), Some(2)).expect_err("two pods exist");
    assert!(err.contains("status.replicas=2"), "{err}");
}

/// Zero pods is not this guard's business: the scrape itself fails, with the
/// apiserver's own "no endpoints" error.
#[test]
fn no_pod_yet_is_left_to_the_scrape_itself() {
    assert_eq!(single_scrape_target(Some(1), Some(0)), Ok(()));
    assert_eq!(single_scrape_target(Some(1), None), Ok(()));
}
