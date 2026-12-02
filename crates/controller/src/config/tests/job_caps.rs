use super::*;

// --- KOPIUR_MAX_CONCURRENT_DELETE_JOBS: `0`/unset ⇒ uncapped (the
// default) — batching is the primary protection, this is an opt-in
// backstop, so unlike worker-threads (clamp-to-1) a zero value is valid
// and means "no cap" rather than being rejected. ---

#[test]
#[serial]
fn max_concurrent_delete_jobs_zero_means_uncapped() {
    assert_eq!(
        resolve(&["--max-concurrent-delete-jobs", "0"]).max_concurrent_delete_jobs,
        None
    );
}

#[test]
#[serial]
fn max_concurrent_delete_jobs_garbage_fails_loudly() {
    let err = ControllerArgs::try_parse_from([
        "kopiur-controller",
        "--max-concurrent-delete-jobs",
        "many",
    ])
    .expect_err("garbage job count must not silently default");
    let msg = err.to_string();
    assert!(
        msg.contains("KOPIUR_MAX_CONCURRENT_DELETE_JOBS='many'"),
        "{msg}"
    );
    assert!(msg.contains("0 = uncapped"), "{msg}");
}

#[test]
#[serial]
fn max_concurrent_delete_jobs_flag_overrides_the_default() {
    assert_eq!(
        resolve(&["--max-concurrent-delete-jobs", "10"]).max_concurrent_delete_jobs,
        std::num::NonZeroUsize::new(10)
    );
}

// --- KOPIUR_MAX_CONCURRENT_JOBS: the cluster-wide POOL backstop under each
// repository's own spec.concurrency.maxConcurrentJobs. Same `0`-means-
// uncapped idiom as the delete-job cap and as the CRD field it backstops. ---

#[test]
#[serial]
fn max_concurrent_jobs_defaults_to_uncapped() {
    // The default install must be byte-identical to pre-feature behavior:
    // `None` here is what makes the gate skip its Job LIST entirely.
    assert_eq!(resolve(&[]).max_concurrent_jobs, None);
}

#[test]
#[serial]
fn max_concurrent_jobs_zero_means_uncapped() {
    assert_eq!(
        resolve(&["--max-concurrent-jobs", "0"]).max_concurrent_jobs,
        None
    );
}

#[test]
#[serial]
fn max_concurrent_jobs_garbage_fails_loudly() {
    // A typo'd backstop must not silently become "no backstop": the
    // operator would believe a cap is in place that is not.
    let err =
        ControllerArgs::try_parse_from(["kopiur-controller", "--max-concurrent-jobs", "lots"])
            .expect_err("garbage job count must not silently default");
    let msg = err.to_string();
    assert!(msg.contains("KOPIUR_MAX_CONCURRENT_JOBS='lots'"), "{msg}");
    assert!(msg.contains("0 = uncapped"), "{msg}");
    // The message must point at the primary knob, not just itself.
    assert!(
        msg.contains("spec.concurrency.maxConcurrentJobs"),
        "the error must name the per-repository field it backstops: {msg}"
    );
}

#[test]
#[serial]
fn max_concurrent_jobs_flag_overrides_the_default() {
    assert_eq!(
        resolve(&["--max-concurrent-jobs", "4"]).max_concurrent_jobs,
        std::num::NonZeroUsize::new(4)
    );
}

#[test]
#[serial]
fn max_concurrent_jobs_is_distinct_from_the_delete_job_cap() {
    // Two different pools, two different env vars — a rename that collapsed
    // them would silently throttle backups with a delete cap (or vice versa).
    let cfg = resolve(&[
        "--max-concurrent-jobs",
        "2",
        "--max-concurrent-delete-jobs",
        "7",
    ]);
    assert_eq!(cfg.max_concurrent_jobs, std::num::NonZeroUsize::new(2));
    assert_eq!(
        cfg.max_concurrent_delete_jobs,
        std::num::NonZeroUsize::new(7)
    );
    assert_ne!(MAX_CONCURRENT_JOBS_ENV, MAX_CONCURRENT_DELETE_JOBS_ENV);
}
