use super::*;

// --- kube client timeouts (apiserver-outage incident): the defaults were
// read_timeout=None (a stalled established connection holds its fd until
// TCP gives up) and connect_timeout=30s (each blackholed SYN pins an fd
// for 30s — the dominant per-fd hold during the outage). These pin the
// contract; the wiring is compile-checked in startup. ---

#[test]
#[serial]
fn kube_client_timeouts_cover_the_watch_long_poll() {
    // kube-runtime requests 290s server-side watch timeouts and applies its
    // own 290+5s client idle timeout; a read timeout at or below that
    // effective 295s window would kill every healthy-but-quiet watch
    // stream mid-cycle.
    assert!(KUBE_CLIENT_READ_TIMEOUT > std::time::Duration::from_secs(295));
    // In-cluster the apiserver is one ClusterIP hop (connects are
    // ms-scale); anything close to the old 30s default re-opens the
    // blackholed-connect fd hold.
    assert!(KUBE_CLIENT_CONNECT_TIMEOUT <= std::time::Duration::from_secs(10));
}

// --- KOPIUR_RECONCILE_CONCURRENCY: BOUNDED by default (unlike the delete-Job
// cap, where batching is the primary protection and uncapped is safe). kube's
// implicit unbounded reconcile concurrency is what let a post-outage re-list
// dispatch every object at once and exhaust the fd table (EMFILE) while the
// apiserver flapped; `0` is the explicit unbounded escape hatch. ---

#[test]
fn default_lease_timings_are_valid() {
    LeaseTimings::default()
        .validate()
        .expect("the shipped defaults must satisfy the no-split-brain margin");
}

#[test]
fn lease_timings_reject_a_set_that_could_split_brain() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    // The #319 shape exactly: renewPeriod + renewDeadline == leaseDuration,
    // i.e. ZERO margin — a leader can still be reconciling at the instant a
    // standby becomes entitled to claim. (These were the shipped constants.)
    let zero_margin = LeaseTimings {
        lease_duration: secs(15),
        renew_deadline: secs(10),
        renew_period: secs(5),
        retry_period: secs(2),
    };
    let err = zero_margin
        .validate()
        .expect_err("zero margin must be rejected");
    assert!(
        err.to_string().contains("must be less than leaseDuration"),
        "the error must explain the margin: {err}"
    );

    // A window that fits only one attempt is the other half of #319: one
    // slow call ends leadership with no retry.
    assert!(
        LeaseTimings {
            retry_period: secs(10),
            ..LeaseTimings::default()
        }
        .validate()
        .is_err()
    );

    // A zero cadence would busy-loop the API server.
    assert!(
        LeaseTimings {
            renew_period: Duration::ZERO,
            ..LeaseTimings::default()
        }
        .validate()
        .is_err()
    );

    // An absurd lease duration must be rejected on MAGNITUDE, not just on
    // its relationships. `leaseDurationSeconds` is an i32 on the wire, so a
    // value past that wraps silently and the Lease would advertise expiry
    // semantics this process does not enforce — to every other client
    // reading it, not just to us.
    let oversized = LeaseTimings {
        lease_duration: Duration::from_secs(u32::MAX as u64),
        renew_deadline: Duration::from_secs(u32::MAX as u64 - 100),
        renew_period: secs(2),
        retry_period: secs(2),
    };
    // Relationally consistent — the ONLY thing rejecting it is the ceiling.
    assert!(oversized.renew_period + oversized.renew_deadline < oversized.lease_duration);
    let err = oversized
        .validate()
        .expect_err("an i32-overflowing lease duration must be rejected");
    assert!(err.to_string().contains("maximum"), "{err}");

    assert!(
        LeaseTimings {
            lease_duration: MAX_LEASE_DURATION,
            ..LeaseTimings::default()
        }
        .validate()
        .is_ok(),
        "the ceiling itself must be allowed"
    );
}

#[test]
#[serial]
fn lease_timings_are_env_configurable_and_validated_at_startup() {
    use std::time::Duration;
    let timings = resolve(&[
        "--leader-elect",
        "--operator-namespace",
        "kopiur-system",
        "--lease-duration-seconds",
        "30",
        "--renew-deadline-seconds",
        "20",
        "--renew-period-seconds",
        "5",
        "--retry-period-seconds",
        "3",
    ])
    .leader_election
    .expect("leader election is on")
    .timings;
    assert_eq!(timings.lease_duration, Duration::from_secs(30));
    assert_eq!(timings.renew_deadline, Duration::from_secs(20));
    assert_eq!(timings.renew_period, Duration::from_secs(5));
    assert_eq!(timings.retry_period, Duration::from_secs(3));

    // An invalid set must fail at STARTUP, not at the first stalled renew.
    let err = parse(&[
        "--leader-elect",
        "--operator-namespace",
        "kopiur-system",
        "--lease-duration-seconds",
        "10",
        "--renew-deadline-seconds",
        "10",
    ])
    .resolve()
    .expect_err("renewDeadline >= leaseDuration must not start");
    assert!(matches!(err, ConfigError::LeaseTimings(_)), "{err}");
}

#[test]
#[serial]
fn reconcile_concurrency_defaults_bounded() {
    // The bounded default IS the incident fix: unset must never mean
    // unbounded again.
    assert_eq!(
        resolve(&[]).reconcile_concurrency,
        std::num::NonZeroU16::new(DEFAULT_RECONCILE_CONCURRENCY)
    );
}

#[test]
#[serial]
fn reconcile_concurrency_zero_means_unbounded() {
    assert_eq!(
        resolve(&["--reconcile-concurrency", "0"]).reconcile_concurrency,
        None
    );
}

#[test]
#[serial]
fn reconcile_concurrency_empty_means_default_not_unbounded() {
    // The chart can render the env as ""; that has always meant "unset" —
    // which here must fall back to the BOUNDED default, not to 0/unbounded.
    assert_eq!(
        resolve(&["--reconcile-concurrency="]).reconcile_concurrency,
        std::num::NonZeroU16::new(DEFAULT_RECONCILE_CONCURRENCY)
    );
}

#[test]
#[serial]
fn reconcile_concurrency_garbage_fails_loudly() {
    let err =
        ControllerArgs::try_parse_from(["kopiur-controller", "--reconcile-concurrency", "many"])
            .expect_err("garbage reconcile cap must not silently default");
    let msg = err.to_string();
    assert!(msg.contains("KOPIUR_RECONCILE_CONCURRENCY='many'"), "{msg}");
    assert!(msg.contains("0 = unbounded"), "{msg}");
    assert!(msg.contains("unset it to use the default"), "{msg}");
}

#[test]
#[serial]
fn reconcile_concurrency_flag_overrides_the_default() {
    assert_eq!(
        resolve(&["--reconcile-concurrency", "16"]).reconcile_concurrency,
        std::num::NonZeroU16::new(16)
    );
}

#[test]
#[serial]
fn worker_threads_zero_is_clamped_to_one() {
    // tokio's runtime builder panics on 0 worker threads; the documented
    // contract is clamp-to-1, not crash.
    assert_eq!(resolve(&["--worker-threads", "0"]).worker_threads, 1);
}

#[test]
#[serial]
fn worker_threads_garbage_fails_loudly() {
    // Previously a garbage KOPIUR_WORKER_THREADS silently fell back to the
    // default; the clap surface makes it a startup error instead.
    let err = ControllerArgs::try_parse_from(["kopiur-controller", "--worker-threads", "two"])
        .expect_err("garbage worker-thread count must not silently default");
    assert!(err.to_string().contains("--worker-threads"), "{err}");
}
