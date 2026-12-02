use super::*;

#[test]
#[serial]
fn defaults_match_the_documented_contract() {
    let cfg = resolve(&[]);
    assert_eq!(cfg.mover_image, crate::jobs::DEFAULT_MOVER_IMAGE);
    assert!(!cfg.mover_image_overridden);
    assert_eq!(cfg.mover_pull_policy, None);
    assert_eq!(cfg.mover_service_account, None);
    assert_eq!(cfg.mover_clusterrole, DEFAULT_MOVER_NAME);
    assert_eq!(cfg.mover_role_kind, RoleKind::ClusterRole);
    assert_eq!(cfg.operator_namespace, None);
    assert_eq!(cfg.kopia_cache_dir, None);
    assert_eq!(cfg.http_addr, HTTP_ADDR.parse().unwrap());
    assert_eq!(cfg.worker_threads, DEFAULT_WORKER_THREADS);
    assert!(!cfg.streaming_lists);
    assert!(!cfg.webhook_tls_managed);
    assert_eq!(cfg.webhook_secret_name, DEFAULT_WEBHOOK_SECRET_NAME);
    assert_eq!(cfg.webhook_service_name, DEFAULT_WEBHOOK_SECRET_NAME);
    // Off-chart runs keep the pre-flag behavior: cluster-wide, no election.
    assert_eq!(cfg.watch_scope, WatchScope::Cluster);
    assert_eq!(cfg.leader_election, None);
    // Uncapped by default: batching is the primary protection.
    assert_eq!(cfg.max_concurrent_delete_jobs, None);
    // BOUNDED by default: reconcile concurrency has no other bound (the
    // apiserver-outage EMFILE fix).
    assert_eq!(
        cfg.reconcile_concurrency,
        std::num::NonZeroU16::new(DEFAULT_RECONCILE_CONCURRENCY)
    );
    // A missing DIRECT source PVC parks the Snapshot, then fails it
    // terminally after 30 minutes by default (issue #382).
    assert_eq!(
        cfg.source_pvc_deadline,
        Some(crate::consts::DEFAULT_SOURCE_PVC_DEADLINE)
    );
}

#[test]
#[serial]
fn source_pvc_deadline_resolves_seconds_and_zero_means_indefinite() {
    // Explicit seconds → the bounded deadline.
    let cfg = resolve(&["--source-pvc-deadline-seconds", "90"]);
    assert_eq!(
        cfg.source_pvc_deadline,
        Some(std::time::Duration::from_secs(90))
    );
    // `0` disables the terminal flip (park indefinitely) — the repo's
    // `0`-disables idiom (preflight `resolve_timeout`, the sweep interval).
    let cfg = resolve(&["--source-pvc-deadline-seconds", "0"]);
    assert_eq!(cfg.source_pvc_deadline, None);
}

#[test]
#[serial]
fn source_pvc_deadline_rejects_garbage_actionably() {
    let err = ControllerArgs::try_parse_from([
        "kopiur-controller",
        "--source-pvc-deadline-seconds",
        "soon",
    ])
    .expect_err("garbage must fail loudly");
    let msg = err.to_string();
    assert!(msg.contains(SOURCE_PVC_DEADLINE_ENV), "{msg}");
    assert!(msg.contains("seconds"), "{msg}");
}

#[test]
#[serial]
fn every_flag_round_trips() {
    let cfg = resolve(&[
        "--mover-image",
        "example.com/mover:v1",
        "--mover-service-account",
        "mover-sa",
        "--mover-clusterrole",
        "my-role",
        "--mover-role-kind",
        "Role",
        "--operator-namespace",
        "kopiur-system",
        "--kopia-cache-dir",
        "/scratch/kopia",
        "--http-addr",
        "[::]:9090",
        "--worker-threads",
        "4",
        "--streaming-lists",
        "true",
        "--webhook-tls-managed",
        "true",
        "--webhook-secret-name",
        "tls-secret",
        "--webhook-service-name",
        "webhook-svc",
        "--webhook-validating-config",
        "vwc",
        "--webhook-mutating-config",
        "mwc",
        "--max-concurrent-delete-jobs",
        "4",
        "--reconcile-concurrency",
        "12",
    ]);
    assert_eq!(cfg.mover_image, "example.com/mover:v1");
    assert!(cfg.mover_image_overridden);
    assert_eq!(cfg.mover_service_account.as_deref(), Some("mover-sa"));
    assert_eq!(cfg.mover_clusterrole, "my-role");
    assert_eq!(cfg.mover_role_kind, RoleKind::Role);
    assert_eq!(cfg.operator_namespace.as_deref(), Some("kopiur-system"));
    assert_eq!(cfg.kopia_cache_dir.as_deref(), Some("/scratch/kopia"));
    assert_eq!(cfg.http_addr, "[::]:9090".parse().unwrap());
    assert_eq!(cfg.worker_threads, 4);
    assert!(cfg.streaming_lists);
    assert!(cfg.webhook_tls_managed);
    assert_eq!(cfg.webhook_secret_name, "tls-secret");
    assert_eq!(cfg.webhook_service_name, "webhook-svc");
    assert_eq!(cfg.webhook_validating_config.as_deref(), Some("vwc"));
    assert_eq!(cfg.webhook_mutating_config.as_deref(), Some("mwc"));
    assert_eq!(
        cfg.max_concurrent_delete_jobs,
        std::num::NonZeroUsize::new(4)
    );
    assert_eq!(cfg.reconcile_concurrency, std::num::NonZeroU16::new(12));
}

#[test]
#[serial]
fn http_addr_invalid_value_fails_loudly_with_an_actionable_message() {
    let err = ControllerArgs::try_parse_from(["kopiur-controller", "--http-addr", "not-an-addr"])
        .expect_err("garbage KOPIUR_HTTP_ADDR must not silently fall back");
    let msg = err.to_string();
    // What: which var, what value. Why: not a valid socket address. Fix:
    // both accepted forms plus how to get back to the default.
    assert!(msg.contains("KOPIUR_HTTP_ADDR='not-an-addr'"), "{msg}");
    assert!(msg.contains("is not a valid socket address"), "{msg}");
    assert!(msg.contains("0.0.0.0:8081"), "{msg}");
    assert!(msg.contains("[::]:8081"), "{msg}");
    assert!(msg.contains("unset it to use the default"), "{msg}");
}

#[test]
#[serial]
fn bools_reject_garbage_instead_of_meaning_false() {
    // Previously any non-truthy KOPIUR_STREAMING_LISTS silently meant
    // "off"; a typo'd value now fails at startup instead of masking the
    // operator's intent.
    ControllerArgs::try_parse_from(["kopiur-controller", "--streaming-lists", "yolo"])
        .expect_err("garbage bool must not silently mean false");
    // The chart renders "true"/"false"; both (and bare-flag form) parse.
    assert!(resolve(&["--streaming-lists"]).streaming_lists);
    assert!(resolve(&["--streaming-lists", "true"]).streaming_lists);
    assert!(!resolve(&["--streaming-lists", "false"]).streaming_lists);
    assert!(resolve(&["--streaming-lists", "1"]).streaming_lists);
}

#[test]
fn parse_or_default_maps_empty_to_default_and_garbage_to_a_full_message() {
    assert_eq!(
        parse_or_default::<u16>("", 7, "KOPIUR_X", "count", "use 0-9"),
        Ok(7)
    );
    assert_eq!(
        parse_or_default::<u16>("3", 7, "KOPIUR_X", "count", "use 0-9"),
        Ok(3)
    );
    assert_eq!(
        parse_or_default::<u16>("x", 7, "KOPIUR_X", "count", "use 0-9"),
        Err("KOPIUR_X='x' is not a valid count; use 0-9; unset it to use the default 7".into())
    );
    // The wrappers keep their exact pre-refactor wording.
    assert_eq!(
        parse_max_concurrent_jobs("lots"),
        Err(format!(
            "KOPIUR_MAX_CONCURRENT_JOBS='lots' is not a valid job count; use a non-negative \
             integer (0 = uncapped); it is a cluster-wide cap on top of each repository's \
             spec.concurrency.maxConcurrentJobs; unset it to use the default \
             {DEFAULT_MAX_CONCURRENT_JOBS}"
        ))
    );
    assert_eq!(flag_bool::<false>(""), Ok(false));
}
