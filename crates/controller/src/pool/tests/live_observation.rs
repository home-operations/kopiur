use super::*;

fn with_condition(mut j: Job, type_: &str, status: &str) -> Job {
    let conditions = serde_json::json!([{
        "type": type_,
        "status": status,
        "lastProbeTime": null,
        "lastTransitionTime": null,
    }]);
    let status_obj = serde_json::json!({ "conditions": conditions });
    j.status = Some(serde_json::from_value(status_obj).expect("job status"));
    j
}

#[test]
fn a_running_pooled_job_occupies_a_slot() {
    assert!(job_occupies_slot(&job("live", Some("nas-abc"))));
}

#[test]
fn a_terminal_job_does_not_occupy_a_slot() {
    // A Complete/Failed Job is only waiting out its TTL. Counting it would
    // turn a cap of 1 into "one run per TTL window".
    for (type_, status) in [("Complete", "True"), ("Failed", "True")] {
        let j = with_condition(job("done", Some("nas-abc")), type_, status);
        assert!(!job_occupies_slot(&j), "{type_}={status}");
    }
}

#[test]
fn a_suspended_job_does_not_occupy_a_slot() {
    // Kueue admits Jobs by flipping spec.suspend; counting a suspended Job
    // would let its backlog fill kopiur's pool and deadlock both.
    let mut j = job("held", Some("nas-abc"));
    j.spec.as_mut().expect("spec").suspend = Some(true);
    assert!(!job_occupies_slot(&j));

    // The status-condition form, written once the pods are torn down.
    let j = with_condition(job("held2", Some("nas-abc")), "Suspended", "True");
    assert!(!job_occupies_slot(&j));

    // `Suspended=False` (resumed) is live again.
    let j = with_condition(job("resumed", Some("nas-abc")), "Suspended", "False");
    assert!(job_occupies_slot(&j));
}

#[test]
fn another_repositorys_jobs_count_globally_but_not_per_repository() {
    let jobs = vec![
        job("mine-1", Some("nas-abc")),
        job("mine-2", Some("nas-abc")),
        job("theirs", Some("offsite-def")),
    ];
    assert_eq!(count_pool(&jobs, "nas-abc"), (2, 3));
    assert_eq!(count_pool(&jobs, "offsite-def"), (1, 3));
}

#[test]
fn unlabeled_jobs_are_invisible_to_both_counts() {
    // Upgrade-skew pin: Jobs stamped by a kopiur that predates the pool
    // label contribute to NEITHER count. Brief over-admission during an
    // upgrade is the deliberate trade — the alternative (counting them
    // against every repository) would park the whole fleet.
    let jobs = vec![
        job("legacy", None),
        job("legacy-2", None),
        job("mine", Some("nas-abc")),
    ];
    assert_eq!(count_pool(&jobs, "nas-abc"), (1, 1));
}

#[test]
fn terminal_and_suspended_jobs_are_excluded_from_both_counts() {
    let jobs = vec![
        job("live", Some("nas-abc")),
        with_condition(job("done", Some("nas-abc")), "Complete", "True"),
        with_condition(job("held", Some("offsite-def")), "Suspended", "True"),
    ];
    assert_eq!(count_pool(&jobs, "nas-abc"), (1, 1));
}

#[test]
fn an_empty_pool_counts_zero() {
    assert_eq!(count_pool(&[], "nas-abc"), (0, 0));
}

// --- the observation's `seen` set --------------------------------------

#[test]
fn every_pooled_job_is_seen_whatever_its_state() {
    // `seen` is the LEDGER's input, not the cap's: a terminal or suspended
    // Job proves its reservation is spent even though it occupies no slot.
    // Getting this wrong would leave a spent reservation charged to the
    // repository until its RAII guard dropped.
    let jobs = vec![
        job("live", Some("nas-abc")),
        with_condition(job("done", Some("nas-abc")), "Complete", "True"),
        with_condition(job("held", Some("nas-abc")), "Suspended", "True"),
    ];
    let observed = observe_pool(&jobs, "nas-abc");
    assert_eq!((observed.repo_live, observed.global_live), (1, 1));
    assert_eq!(
        observed.seen,
        ["backups/live", "backups/done", "backups/held"]
            .into_iter()
            .map(String::from)
            .collect::<BTreeSet<_>>(),
    );
}

#[test]
fn an_unlabeled_job_is_neither_counted_nor_seen() {
    // The upgrade-skew contract extends to `seen`: an unlabeled Job is not
    // in the pool at all, so it must not sweep anybody's reservation either.
    let observed = observe_pool(&[job("legacy", None)], "nas-abc");
    assert_eq!(observed, ObservedPool::default());
}

#[test]
fn a_job_of_another_repository_is_seen_globally() {
    // The sweep is global by construction: the ledger holds reservations for
    // every pool key, and one LIST covers them all.
    let observed = observe_pool(&[job("theirs", Some("offsite-def"))], "nas-abc");
    assert_eq!((observed.repo_live, observed.global_live), (0, 1));
    assert!(observed.seen.contains("backups/theirs"));
}
