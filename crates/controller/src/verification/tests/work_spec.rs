use super::*;

// --- work-spec mapping (tier → VerifyOp) ---

fn sample_policy(verification: Verification) -> SnapshotPolicy {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    SnapshotPolicy::new(
        "pg",
        kopiur_api::SnapshotPolicySpec {
            repository: Some(kopiur_api::common::RepositoryRef {
                kind: Default::default(),
                name: "r".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![Source {
                pvc: Some(PvcSource {
                    name: "data".into(),
                }),
                pvc_selector: None,
                nfs: None,
                source_path_override: None,
                source_path_strategy: None,
                ..Default::default()
            }],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: Some(verification),
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
            readiness: None,
            trigger: None,
        },
    )
}

#[test]
fn quick_work_spec_carries_quick_tier_and_success_expr() {
    let mut v = verification(Some("0 4 * * *"), None);
    v.success_expr = Some("stats.errors == 0".into());
    v.verify_files_percent = Some(10);
    let policy = sample_policy(v.clone());
    let repo = sample_repo();
    let ws = build_verify_work_spec(
        &policy,
        &repo,
        "ns",
        "pg",
        &v,
        VerifyTierKind::Quick,
        None,
        None,
        None,
    )
    .expect("identity resolves");
    match &ws.operation {
        Operation::Verify(op) => {
            assert_eq!(op.success_expr.as_deref(), Some("stats.errors == 0"));
            match &op.tier {
                VerifyTier::Quick(q) => assert_eq!(q.verify_files_percent, Some(10)),
                other => panic!("expected quick tier, got {}", other.kind_str()),
            }
        }
        other => panic!("expected verify op, got {}", other.kind_str()),
    }
    // The identity carries the recipe's resolved source path (/pvc/data).
    assert_eq!(ws.identity.source_path, "/pvc/data");
    assert_eq!(ws.target_ref.kind, "SnapshotPolicy");
}

#[test]
fn quick_work_spec_maps_tuning_knobs_not_hardcoded_none() {
    // M3 (issue #216 category sweep) regression: `verification.quick.{parallel,
    // fileParallelism,fileQueueLength,maxErrors}` are dormant plumbing without
    // this mapping — the workspec and kopia client already support them, but
    // `build_verify_work_spec` used to hardcode `max_errors: None, parallel:
    // None` (and never had the other two at all), silently dropping every value
    // a user set. This must fail on the pre-fix hardcoded-`None` mapping.
    let mut v = verification(Some("0 4 * * *"), None);
    v.quick = Some(QuickVerification {
        schedule: Some(CronSpec {
            cron: "0 4 * * *".into(),
            jitter: None,
            timezone: None,
        }),
        parallel: Some(2),
        file_parallelism: Some(4),
        file_queue_length: Some(100),
        max_errors: Some(1),
    });
    let policy = sample_policy(v.clone());
    let repo = sample_repo();
    let ws = build_verify_work_spec(
        &policy,
        &repo,
        "ns",
        "pg",
        &v,
        VerifyTierKind::Quick,
        None,
        None,
        None,
    )
    .expect("identity resolves");
    match &ws.operation {
        Operation::Verify(op) => match &op.tier {
            VerifyTier::Quick(q) => {
                assert_eq!(q.parallel, Some(2), "parallel must reach the workspec");
                assert_eq!(
                    q.file_parallelism,
                    Some(4),
                    "fileParallelism must reach the workspec"
                );
                assert_eq!(
                    q.file_queue_length,
                    Some(100),
                    "fileQueueLength must reach the workspec"
                );
                assert_eq!(q.max_errors, Some(1), "maxErrors must reach the workspec");
            }
            other => panic!("expected quick tier, got {}", other.kind_str()),
        },
        other => panic!("expected verify op, got {}", other.kind_str()),
    }
}

#[test]
fn deep_work_spec_carries_deep_tier_with_scratch_path() {
    let v = verification(None, Some("0 5 * * 0"));
    let policy = sample_policy(v.clone());
    let repo = sample_repo();
    let ws = build_verify_work_spec(
        &policy,
        &repo,
        "ns",
        "pg",
        &v,
        VerifyTierKind::Deep,
        None,
        None,
        None,
    )
    .expect("identity resolves");
    match &ws.operation {
        Operation::Verify(op) => match &op.tier {
            VerifyTier::Deep(d) => {
                assert_eq!(d.scratch_path, DEEP_SCRATCH_PATH);
                assert!(d.snapshot_id.is_none());
            }
            other => panic!("expected deep tier, got {}", other.kind_str()),
        },
        other => panic!("expected verify op, got {}", other.kind_str()),
    }
}

#[test]
fn deep_work_spec_maps_parallel_not_hardcoded_none() {
    // M3 regression, deep side: `verification.deep.parallel` must reach
    // `DeepVerify.parallel` (the mover maps it into `restore --parallel`).
    let mut v = verification(None, Some("0 5 * * 0"));
    v.deep = Some(DeepVerification {
        schedule: CronSpec {
            cron: "0 5 * * 0".into(),
            jitter: None,
            timezone: None,
        },
        storage_class_name: None,
        capacity: None,
        parallel: Some(2),
    });
    let policy = sample_policy(v.clone());
    let repo = sample_repo();
    let ws = build_verify_work_spec(
        &policy,
        &repo,
        "ns",
        "pg",
        &v,
        VerifyTierKind::Deep,
        None,
        None,
        None,
    )
    .expect("identity resolves");
    match &ws.operation {
        Operation::Verify(op) => match &op.tier {
            VerifyTier::Deep(d) => {
                assert_eq!(d.parallel, Some(2), "parallel must reach the workspec");
            }
            other => panic!("expected deep tier, got {}", other.kind_str()),
        },
        other => panic!("expected verify op, got {}", other.kind_str()),
    }
}

// --- identity: the derived path reaches the wire, errors are not masked ---

#[test]
fn member_path_lands_verbatim_on_the_work_spec_identity() {
    let policy = selector_policy(serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
    }]));
    let v = policy.spec.verification.clone().expect("verification");
    let ws = build_verify_work_spec(
        &policy,
        &sample_repo(),
        "ns",
        "pg",
        &v,
        VerifyTierKind::Quick,
        None,
        Some("/pvc/data-b"),
        stamp_key(None, Some("abc123")),
    )
    .expect("identity resolves");
    assert_eq!(
        ws.identity.source_path, "/pvc/data-b",
        "the member path must be used VERBATIM — a re-derived /pvc/<first source> or an \
             empty path is #456"
    );
    assert_ne!(
        ws.identity.source_spec(),
        format!("{}@{}:", ws.identity.username, ws.identity.hostname),
        "a pathless `user@host:` source spec is what kopia silently matched zero \
             manifests for (quick verify exited 0 on a false pass)"
    );
    match &ws.operation {
        Operation::Verify(op) => assert_eq!(op.stamp_key.as_deref(), Some("#abc123")),
        other => panic!("expected a verify op, got {other:?}"),
    }
}

#[test]
fn a_zero_source_legacy_policy_keeps_its_pathless_identity_byte_for_byte() {
    let policy = selector_policy(serde_json::json!([]));
    let v = policy.spec.verification.clone().expect("verification");
    let ws = build_verify_work_spec(
        &policy,
        &sample_repo(),
        "ns",
        "pg",
        &v,
        VerifyTierKind::Quick,
        None,
        None,
        None,
    )
    .expect("identity resolves");
    assert_eq!(
        ws.identity.source_path, "",
        "a zero-source legacy policy has no path at all; inventing /data would break \
             a working verify on upgrade"
    );
}

#[test]
fn an_unresolvable_cel_identity_parks_instead_of_verifying_a_sentinel() {
    // Documented behaviour change: this used to be masked as
    // `kopiur-verify@<ns>:` with an empty path — a run that verified
    // nothing and reported success.
    let policy = selector_policy(serde_json::json!([{ "pvc": { "name": "data" } }]));
    let v = policy.spec.verification.clone().expect("verification");
    // The CEL `*Expr` pair lives on the REPOSITORY's identityDefaults.
    let mut repo = sample_repo();
    repo.identity_defaults = Some(
        serde_json::from_value(serde_json::json!({ "usernameExpr": "namespace +" }))
            .expect("typed IdentityDefaults"),
    );
    let err = build_verify_work_spec(
        &policy,
        &repo,
        "ns",
        "pg",
        &v,
        VerifyTierKind::Quick,
        None,
        None,
        None,
    )
    .expect_err("an unresolvable identity must propagate, not fall back to a sentinel");
    assert!(
        matches!(err, crate::error::Error::Validation(_)),
        "expected a Validation error, got {err:?}"
    );
}

/// Site 4 of 5 (#451): the verify identity. Before the shared derivation, a
/// `stream` policy verified the EMPTY source path — and kopia reads
/// `user@host:` as a RELATIVE filesystem path, so it matches no manifests and
/// `snapshot verify` exits **0**. A quick verification that looked at nothing
/// reported a green `Verified=True`, which is the worst possible answer from a
/// verification feature.
#[test]
fn verify_identity_of_a_stream_policy_is_the_stream_root() {
    let mut policy = sample_policy(verification(Some("0 4 * * *"), None));
    policy.metadata.namespace = Some("db".into());
    policy.spec.sources = vec![crate::testutil_stream_source()];
    // `path: None` => the shared derivation supplies it (#451 + #456).
    let id = verify_identity_for(&policy, "db", &sample_repo(), None)
        .expect("a stream policy's identity resolves");
    assert_eq!(id.source_path, "/stream/postgres.sql");
    // Not the empty path — the false-pass that made this a data-integrity bug
    // rather than a cosmetic one.
    assert!(!id.source_path.is_empty());
    assert_eq!(id.username, "pg");
    assert_eq!(id.hostname, "db");
}
