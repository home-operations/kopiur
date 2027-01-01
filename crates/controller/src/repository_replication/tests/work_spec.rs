use super::*;

fn sample_repo() -> ResolvedRepository {
    ResolvedRepository {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        }),
        kind: kopiur_api::common::RepositoryKind::Repository,
        repo_namespace: Some("ns".into()),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        credential_projection_allowed: false,
        owner_ref: Default::default(),
        mode: RepositoryMode::ReadWrite,
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: None,
        unique_id: None,
        refused: None,
    }
}

#[test]
fn job_name_deterministic_and_bounded() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T05:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let n = replication_job_name("offsite", slot);
    assert!(n.len() <= 52);
    assert!(n.starts_with("offsite-repl-"));
    assert_eq!(n, replication_job_name("offsite", slot));
    let long = "a-very-long-repository-replication-name-blowing-the-dns-budget";
    assert!(replication_job_name(long, slot).len() <= 52);
}

/// Greptile on #707: `mover.cache` was accepted on a RepositoryReplication but
/// the work spec always carried `cache: Default::default()` — kopia ran at its
/// own defaults whatever the user set. The resolved budgets now reach the mover.
#[test]
fn work_spec_carries_the_resolved_cache_budgets() {
    let mut r = repl_with("0 5 * * *", None);
    r.spec.mover = Some(
        serde_json::from_value(serde_json::json!({
            "cache": { "capacity": "2Gi", "contentCacheSize": { "percent": 50 } }
        }))
        .unwrap(),
    );
    let ws = build_replication_work_spec(&r, &sample_repo(), "ns", "offsite", None).unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(1024));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(307));
    // Unset → kopia defaults, exactly as before.
    let bare = repl_with("0 5 * * *", None);
    let ws = build_replication_work_spec(&bare, &sample_repo(), "ns", "offsite", None).unwrap();
    assert!(ws.cache.is_unset());
}

#[test]
fn work_spec_maps_source_and_destination() {
    let r = repl_with("0 5 * * *", None);
    let repo = sample_repo();
    let ws = build_replication_work_spec(&r, &repo, "ns", "offsite", None).unwrap();
    // Operation is Replicate with the S3 destination; source is the filesystem repo.
    match &ws.operation {
        Operation::Replicate(op) => {
            assert_eq!(op.destination.kind_str(), "S3");
            assert!(!op.delete_extra);
            // No `spec.sync` set → every knob defaults, reproducing today's argv.
            assert_eq!(op.parallel, None);
            assert_eq!(op.must_exist, None);
            assert_eq!(op.times, None);
            assert_eq!(op.update, None);
            assert_eq!(op.max_download_speed_bytes_per_second, None);
            assert_eq!(op.max_upload_speed_bytes_per_second, None);
        }
        other => panic!("expected replicate op, got {}", other.kind_str()),
    }
    assert_eq!(ws.repository.kind_str(), "Filesystem");
    assert_eq!(ws.target_ref.kind, "RepositoryReplication");
}

#[test]
fn work_spec_maps_every_sync_field_to_the_replicate_op() {
    // #216 controller-glue guard: this is the regression test for the exact
    // bug class the whole change exists to kill — `spec.sync` plumbed through
    // to CRD/validator/workspec but the controller still hardcoding `None`.
    // Every field set on `spec.sync` must land on the corresponding `op` field.
    use kopiur_api::repository_replication::SyncOptions;
    let mut r = repl_with("0 5 * * *", None);
    r.spec.sync = Some(SyncOptions {
        parallel: Some(6),
        delete_extra: true,
        must_exist: Some(true),
        times: Some(false),
        update: Some(true),
        max_download_speed_bytes_per_second: Some(2_000_000),
        max_upload_speed_bytes_per_second: Some(3_000_000),
    });
    let repo = sample_repo();
    let ws = build_replication_work_spec(&r, &repo, "ns", "offsite", None).unwrap();
    match &ws.operation {
        Operation::Replicate(op) => {
            assert_eq!(op.parallel, Some(6));
            assert!(op.delete_extra);
            assert_eq!(op.must_exist, Some(true));
            assert_eq!(op.times, Some(false));
            assert_eq!(op.update, Some(true));
            assert_eq!(op.max_download_speed_bytes_per_second, Some(2_000_000));
            assert_eq!(op.max_upload_speed_bytes_per_second, Some(3_000_000));
        }
        other => panic!("expected replicate op, got {}", other.kind_str()),
    }
}

#[test]
fn creds_put_source_plain_and_destination_prefixed() {
    use kopiur_api::common::SecretRef;
    // A source with a password + backend Secret; the destination brings its own.
    let out = replication_creds_env_from(
        vec!["src-pw".into(), "src-s3".into()],
        &src_enc(None),
        Some(&SecretRef {
            name: "dst-s3".into(),
            namespace: None,
        }),
    );
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("src-pw"),
            jobs::CredsEnvFrom::plain("src-s3"),
            jobs::CredsEnvFrom::prefixed("dst-s3", "KOPIUR_DEST_"),
        ]
    );
}

#[test]
fn creds_shared_secret_is_loaded_twice_not_deduped() {
    use kopiur_api::common::SecretRef;
    // Same Secret name on both sides must appear BOTH plain (source) and prefixed
    // (destination) — kopia reads the two copies under different env-var names, so
    // collapsing them to one entry would strip the destination's credentials (#200).
    let out = replication_creds_env_from(
        vec!["shared".into()],
        &src_enc(None),
        Some(&SecretRef {
            name: "shared".into(),
            namespace: None,
        }),
    );
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("shared"),
            jobs::CredsEnvFrom::prefixed("shared", "KOPIUR_DEST_"),
        ]
    );
}

/// A source repository `encryption` block with the given password key.
fn src_enc(key: Option<&str>) -> kopiur_api::common::Encryption {
    serde_json::from_value(serde_json::json!({
        "passwordSecretRef": { "name": "src-pw", "key": key }
    }))
    .unwrap()
}

/// #725: the source repository's custom password key rides the source
/// Secret; the prefixed destination entry is untouched.
#[test]
fn creds_source_custom_password_key_is_carried() {
    let out = replication_creds_env_from(
        vec!["src-pw".into()],
        &src_enc(Some("KOPIUR_PASSWORD")),
        Some(&kopiur_api::common::SecretRef {
            name: "dst-s3".into(),
            namespace: None,
        }),
    );
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("src-pw").with_password_key(Some("KOPIUR_PASSWORD")),
            jobs::CredsEnvFrom::prefixed("dst-s3", "KOPIUR_DEST_"),
        ]
    );
}

#[test]
fn creds_workload_identity_or_filesystem_destination_adds_nothing() {
    // A destination with no auth Secret (workload identity / filesystem) → only
    // the source entries, none prefixed.
    let out = replication_creds_env_from(vec!["src-pw".into()], &src_enc(None), None);
    assert_eq!(out, vec![jobs::CredsEnvFrom::plain("src-pw")]);
}
