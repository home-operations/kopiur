use super::*;

fn resolved_source(backend: Backend, namespace: Option<&str>) -> ResolvedRepository {
    ResolvedRepository {
        backend,
        encryption: Some(Encryption {
            password_secret_ref: kopiur_api::common::SecretKeyRef {
                name: "src-pw".into(),
                namespace: namespace.map(str::to_string),
                key: None,
            },
        }),
        kind: match namespace {
            Some(_) => kopiur_api::common::RepositoryKind::Repository,
            None => kopiur_api::common::RepositoryKind::ClusterRepository,
        },
        repo_namespace: namespace.map(str::to_string),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        credential_projection_allowed: false,
        mode: Default::default(),
        owner_ref: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
            api_version: "kopiur.home-operations.com/v1alpha1".into(),
            kind: "Repository".into(),
            name: "nas".into(),
            uid: "uid-src".into(),
            ..Default::default()
        },
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: Some("SOURCE-CA".into()),
        unique_id: None,
        refused: None,
    }
}

#[test]
fn seed_op_for_covers_both_source_shapes_and_carries_one_source_rendering() {
    // BLOB: the inline backend + the CA bundle the async caller resolved.
    // Every kopia invocation carries its CA inline, so a seed backend whose
    // bundle was dropped would fail TLS against a private-CA endpoint.
    let blob = seed_spec(serde_json::json!({
        "from": { "backend": { "s3": { "bucket": "offsite" } } },
        "sync": { "parallel": 8 },
    }));
    let op = seed_op_for(&blob, Some("SEED-CA".into()), None, false)
        .unwrap()
        .expect("blob op");
    assert_eq!(op.mode(), SeedModeSpec::Blob);
    assert_eq!(op.source_description, "S3");
    assert_eq!(op.sync.and_then(|s| s.parallel), Some(8));
    assert!(op.migrate.is_none());
    assert!(!op.resume);
    match op.from {
        SeedConnectSource::Backend(b) => match *b {
            DirectConnect::S3 {
                bucket,
                ca_bundle_pem,
                ..
            } => {
                assert_eq!(bucket, "offsite");
                assert_eq!(ca_bundle_pem.as_deref(), Some("SEED-CA"));
            }
            other => panic!("expected an S3 connect, got {other:?}"),
        },
        other => panic!("expected a backend source, got {other:?}"),
    }

    // MIGRATE: the resolved source repository, and its OWN CA bundle (which
    // rides `ResolvedRepository`, not the blob parameter).
    let migrate = seed_spec(serde_json::json!({
        "from": { "repository": { "name": "offsite" } },
        "migrate": { "latestOnly": true },
    }));
    let src = resolved_source(s3("source-bucket"), Some("backups"));
    let source = SeedSourceRepository {
        kind: RepositoryKind::Repository,
        name: "offsite",
        repo: &src,
    };
    let op = seed_op_for(&migrate, None, Some(&source), true)
        .unwrap()
        .expect("migrate op");
    assert_eq!(op.mode(), SeedModeSpec::Migrate);
    assert!(op.resume, "resume must ride the op verbatim");
    // The ONE rendering: `describe()` on the CR's own spec, NOT the
    // resolved namespace. Re-deriving it mover-side would print
    // `Repository/backups/offsite` here and `Repository/offsite` in the
    // CRD-side status — two spellings of one repository.
    assert_eq!(op.source_description, "Repository/offsite");
    assert!(op.sync.is_none());
    let m = op.migrate.expect("migrate tuning");
    assert!(m.latest_only);
    // kopia's own default COPIES policies; an imported retention policy
    // would delete manifests behind the operator's back.
    assert_eq!(m.policies, PolicyCopyModeSpec::None);
    match op.from {
        SeedConnectSource::Repository(r) => {
            assert_eq!(r.kind, "Repository");
            assert_eq!(r.name, "offsite");
            // The RESOLVED namespace, so logs/messages name the real object.
            assert_eq!(r.namespace.as_deref(), Some("backups"));
            match r.connect {
                DirectConnect::S3 { ca_bundle_pem, .. } => {
                    assert_eq!(ca_bundle_pem.as_deref(), Some("SOURCE-CA"));
                }
                other => panic!("expected an S3 connect, got {other:?}"),
            }
        }
        other => panic!("expected a repository source, got {other:?}"),
    }
}

/// The #374 seed glue guard: two repositories, two kopia connections, two
/// independently resolved caps — and neither side's knobs may reach the
/// other. A crossed merge is invisible in production until the wrong link
/// gets saturated, which is exactly what this feature exists to prevent.
#[test]
fn seed_throttles_resolve_per_side_from_each_repositorys_own_defaults() {
    use kopiur_api::common::{MoverDefaults, Throttle};
    let throttle = |up, down, r, w| Throttle {
        upload_bytes_per_second: up,
        download_bytes_per_second: down,
        read_ops_per_second: r,
        write_ops_per_second: w,
    };
    // The REPLICA brings its own defaults; so does the repository being
    // seeded. The CR overrides ONE knob per side, so a correct merge shows
    // the override AND that side's surviving default — and nothing else.
    let mut src = resolved_source(s3("source-bucket"), Some("backups"));
    src.mover_defaults = Some(MoverDefaults {
        throttle: Some(throttle(None, Some(1), Some(2), None)),
        ..Default::default()
    });
    let local_defaults = MoverDefaults {
        throttle: Some(throttle(Some(3), None, None, Some(4))),
        ..Default::default()
    };
    let seed = seed_spec(serde_json::json!({
        "from": { "repository": { "name": "offsite" } },
        "migrate": { "throttle": {
            "source": { "downloadBytesPerSecond": 11 },
            "destination": { "uploadBytesPerSecond": 22 },
        } },
    }));
    let source = SeedSourceRepository {
        kind: RepositoryKind::Repository,
        name: "offsite",
        repo: &src,
    };
    let op = seed_op_for(&seed, None, Some(&source), false)
        .unwrap()
        .expect("migrate op");
    // REPLICA side: the CR's download override wins, the replica repo's
    // readOps default survives, and NOTHING from the local repository's
    // defaults leaks in.
    assert_eq!(op.replica_throttle.download_bytes_per_second, Some(11));
    assert_eq!(op.replica_throttle.read_ops_per_second, Some(2));
    assert_eq!(
        op.replica_throttle.upload_bytes_per_second, None,
        "the SEEDED repository's upload default must not reach the replica"
    );
    assert_eq!(
        op.replica_throttle.write_ops_per_second, None,
        "the SEEDED repository's writeOps default must not reach the replica"
    );

    // LOCAL (destination) side rides the bootstrap work spec's own throttle:
    // the CR's upload override wins, this repository's writeOps default
    // survives, and the REPLICA's knobs stay out.
    let armed = seed_bootstrap_throttle(true, Some(&seed), Some(&local_defaults));
    assert_eq!(armed.upload_bytes_per_second, Some(22));
    assert_eq!(armed.write_ops_per_second, Some(4));
    assert_eq!(
        armed.download_bytes_per_second, None,
        "the REPLICA's download default must not reach the seeded repository"
    );
    assert_eq!(armed.read_ops_per_second, None);

    // NOT armed — every ordinary bootstrap, including every later connect to
    // the now-initialized repository: byte-for-byte this repository's own
    // defaults, with the seed-run override nowhere in sight.
    let unarmed = seed_bootstrap_throttle(false, Some(&seed), Some(&local_defaults));
    assert_eq!(unarmed.upload_bytes_per_second, Some(3));
    assert_eq!(unarmed.write_ops_per_second, Some(4));
    assert!(unarmed.download_bytes_per_second.is_none());

    // A migrate seed that caps nothing leaves both sides on their
    // repositories' defaults (and an all-empty pair skips `throttle set`).
    let plain = seed_spec(serde_json::json!({
        "from": { "repository": { "name": "offsite" } },
    }));
    let op = seed_op_for(&plain, None, Some(&source), false)
        .unwrap()
        .expect("migrate op");
    assert_eq!(op.replica_throttle.download_bytes_per_second, Some(1));
    assert!(seed_bootstrap_throttle(true, Some(&plain), None).is_empty());

    // BLOB mode has no source repository CR at all — its copy is capped by
    // `sync-to`'s own speed flags — so the replica block stays empty rather
    // than inheriting this repository's defaults.
    let blob = seed_spec(serde_json::json!({
        "from": { "backend": { "s3": { "bucket": "offsite" } } },
        "sync": { "maxDownloadSpeedBytesPerSecond": 20000000 },
    }));
    let op = seed_op_for(&blob, None, None, false)
        .unwrap()
        .expect("blob op");
    assert!(op.replica_throttle.is_empty());
    // …and admission refuses `migrate` beside `from.backend`, so a blob seed
    // can never carry a destination override either.
    assert!(seed_bootstrap_throttle(true, Some(&blob), None).is_empty());
}

#[test]
fn a_migrate_seed_without_a_resolved_source_yields_no_payload() {
    // Unreachable from the caller (it resolves or parks first) and
    // deliberately NOT a silent fallback: launching a seed against a
    // half-resolved source is the one mistake this feature exists to avoid.
    let migrate = seed_spec(serde_json::json!({ "from": { "repository": { "name": "offsite" } } }));
    assert!(seed_op_for(&migrate, None, None, false).unwrap().is_none());
}

#[test]
fn only_an_armed_seed_changes_the_bootstrap_job_limits() {
    let base = JobLimits {
        active_deadline_seconds: Some(120),
        backoff_limit: 2,
        ttl_seconds_after_finished: Some(3600),
    };
    let seed = seed_spec(serde_json::json!({ "from": { "repository": { "name": "offsite" } } }));

    // Not armed: byte-for-byte the pre-#380 limits, even with a seed in
    // spec — that is every connect to an already-initialized repository.
    let unarmed = seed_job_limits(false, Some(&seed), base);
    assert_eq!(unarmed.active_deadline_seconds, Some(120));
    assert_eq!(unarmed.backoff_limit, 2);

    // Armed, no failurePolicy: the 24h seed default, base backoff + TTL.
    let armed = seed_job_limits(true, Some(&seed), base);
    assert_eq!(
        armed.active_deadline_seconds,
        Some(kopiur_api::seed::DEFAULT_SEED_BOOTSTRAP_DEADLINE_SECS)
    );
    assert_eq!(armed.backoff_limit, 2);
    assert_eq!(armed.ttl_seconds_after_finished, Some(3600));

    // Armed with an explicit policy: it wins on both knobs.
    let tuned = seed_spec(serde_json::json!({
        "from": { "repository": { "name": "offsite" } },
        "failurePolicy": { "activeDeadlineSeconds": 43200, "backoffLimit": 5 },
    }));
    let armed = seed_job_limits(true, Some(&tuned), base);
    assert_eq!(armed.active_deadline_seconds, Some(43_200));
    assert_eq!(armed.backoff_limit, 5);

    // No seed at all: untouched (JobLimits is not PartialEq, so compare
    // the three fields the helper can touch).
    let untouched = seed_job_limits(true, None, base);
    assert_eq!(
        untouched.active_deadline_seconds,
        base.active_deadline_seconds
    );
    assert_eq!(untouched.backoff_limit, base.backoff_limit);
    assert_eq!(
        untouched.ttl_seconds_after_finished,
        base.ttl_seconds_after_finished
    );
}
