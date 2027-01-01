use super::*;

fn resolved_repo(backend: Backend, uid: &str, ns: Option<&str>) -> ResolvedRepository {
    ResolvedRepository {
        backend,
        encryption: Some(Enc {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        }),
        kind: match ns {
            Some(_) => kopiur_api::common::RepositoryKind::Repository,
            None => kopiur_api::common::RepositoryKind::ClusterRepository,
        },
        repo_namespace: ns.map(str::to_string),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        credential_projection_allowed: false,
        owner_ref: OwnerReference {
            uid: uid.into(),
            ..Default::default()
        },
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

fn sample_source() -> ResolvedRepository {
    resolved_repo(
        Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        "src-uid",
        Some("ns"),
    )
}

fn sample_dest() -> ResolvedRepository {
    resolved_repo(
        Backend::S3(S3Backend {
            bucket: "mirror".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        "dest-uid",
        None,
    )
}

// --- work-spec field map ------------------------------------------------

/// Greptile on #707: `mover.cache` was accepted on a SnapshotReplication but the
/// work spec always carried `cache: Default::default()`. The resolved budgets
/// now reach the mover — halved, because its source AND destination kopia caches
/// share the one cache volume.
#[test]
fn work_spec_carries_cache_budgets_split_between_both_repositories() {
    let mut r = srepl_with("0 6 * * *", None);
    r.spec.mover = Some(
        serde_json::from_value(serde_json::json!({ "cache": { "capacity": "2Gi" } })).unwrap(),
    );
    let ws =
        build_snapshot_replication_work_spec(&r, &sample_source(), &sample_dest(), "ns", "offsite")
            .unwrap();
    // 60% / 15% of 2Gi = 1228 / 307, halved per cache.
    assert_eq!(ws.cache.content_cache_size_mb, Some(614));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(153));
}

#[test]
fn work_spec_maps_source_destination_and_identity_sentinel() {
    let r = srepl_with("0 6 * * *", None);
    let ws =
        build_snapshot_replication_work_spec(&r, &sample_source(), &sample_dest(), "ns", "offsite")
            .unwrap();
    match &ws.operation {
        Operation::SnapshotReplicate(op) => {
            assert_eq!(op.destination.kind_str(), "S3");
            assert_eq!(op.destination_repository.kind, "ClusterRepository");
            assert_eq!(op.destination_repository.name, "offsite-shared");
            assert_eq!(op.destination_repository.namespace, None);
            assert_eq!(op.destination_repository.uid, "dest-uid");
            assert_eq!(op.source_repository.kind, "Repository");
            assert_eq!(op.source_repository.name, "nas-primary");
            assert_eq!(op.source_repository.namespace.as_deref(), Some("ns"));
            // No selection/migrate/pruning set → every knob defaults.
            assert!(op.include.is_empty());
            assert!(op.exclude.is_empty());
            assert!(!op.latest_only);
            assert_eq!(op.parallel, None);
            assert_eq!(op.policies, PolicyCopyModeSpec::None);
            assert!(op.pruning.is_none());
        }
        other => panic!("expected snapshot-replicate op, got {}", other.kind_str()),
    }
    // The work spec connects to the SOURCE; the sentinel identity never
    // collides with a real backup identity.
    assert_eq!(ws.repository.kind_str(), "Filesystem");
    assert_eq!(ws.identity.username, "kopiur-snapshot-replication");
    assert_eq!(ws.identity.hostname, "ns");
    assert_eq!(ws.identity.source_path, "");
    assert_eq!(ws.target_ref.kind, "SnapshotReplication");
    assert_eq!(ws.target_ref.name, "offsite");
}

#[test]
fn work_spec_maps_every_selection_migrate_and_pruning_field_to_the_op() {
    // The controller-glue guard (the #216 bug class): every spec field must
    // land on the corresponding op field — plumbing that exists but a
    // hardcoded default never reaching it is exactly what this kills.
    let mut r = srepl_with("0 6 * * *", None);
    r.spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![IdentityMatcher {
                username: Some("pg-*".into()),
                hostname: Some("billing".into()),
                source_path: None,
            }],
            exclude: vec![IdentityMatcher {
                source_path: Some("/scratch/*".into()),
                ..Default::default()
            }],
        }),
        latest_only: true,
    });
    r.spec.migrate = Some(MigrateOptions {
        parallel: Some(4),
        policies: PolicyCopyMode::CopyOverwrite,
        // Per-side caps, each PARTIAL, over repositories that both carry
        // their own `moverDefaults.throttle` below — so this asserts the
        // full two-layer, two-side resolution, not just "the field arrived".
        throttle: Some(kopiur_api::common::MigrateThrottle {
            source: Some(kopiur_api::common::Throttle {
                download_bytes_per_second: Some(11),
                ..Default::default()
            }),
            destination: Some(kopiur_api::common::Throttle {
                upload_bytes_per_second: Some(22),
                ..Default::default()
            }),
        }),
    });
    r.spec.pruning = Some(Pruning::Retention(
        serde_json::from_value(serde_json::json!({ "keepDaily": 7, "keepWeekly": 4 })).unwrap(),
    ));
    // Each repository brings its OWN moverDefaults.throttle; the CR's
    // per-side override must win field-by-field WITHOUT dropping the rest,
    // and the two sides must never cross (a source default landing on the
    // destination block would be invisible in production until the wrong
    // link got saturated).
    let mut source = sample_source();
    source.mover_defaults = Some(kopiur_api::common::MoverDefaults {
        throttle: Some(kopiur_api::common::Throttle {
            download_bytes_per_second: Some(1),
            read_ops_per_second: Some(2),
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut dest = sample_dest();
    dest.mover_defaults = Some(kopiur_api::common::MoverDefaults {
        throttle: Some(kopiur_api::common::Throttle {
            upload_bytes_per_second: Some(3),
            write_ops_per_second: Some(4),
            ..Default::default()
        }),
        ..Default::default()
    });
    let ws = build_snapshot_replication_work_spec(&r, &source, &dest, "ns", "offsite").unwrap();
    match &ws.operation {
        Operation::SnapshotReplicate(op) => {
            assert_eq!(op.include.len(), 1);
            assert_eq!(op.include[0].username.as_deref(), Some("pg-*"));
            assert_eq!(op.include[0].hostname.as_deref(), Some("billing"));
            assert_eq!(op.exclude.len(), 1);
            assert_eq!(op.exclude[0].source_path.as_deref(), Some("/scratch/*"));
            assert!(op.latest_only);
            assert_eq!(op.parallel, Some(4));
            assert_eq!(op.policies, PolicyCopyModeSpec::CopyOverwrite);
            match &op.pruning {
                PruningSpec::Retention(ret) => {
                    assert_eq!(ret.keep_daily, Some(7));
                    assert_eq!(ret.keep_weekly, Some(4));
                }
                other => panic!("expected retention pruning, got {other:?}"),
            }
            // DESTINATION side: the CR's upload override wins, the dest
            // repo's writeOps default survives, and NOTHING from the source
            // repo's defaults leaks in.
            assert_eq!(op.destination_throttle.upload_bytes_per_second, Some(22));
            assert_eq!(op.destination_throttle.write_ops_per_second, Some(4));
            assert_eq!(
                op.destination_throttle.download_bytes_per_second, None,
                "the SOURCE repo's download default must not reach the destination"
            );
            assert_eq!(
                op.destination_throttle.read_ops_per_second, None,
                "the SOURCE repo's readOps default must not reach the destination"
            );
        }
        other => panic!("expected snapshot-replicate op, got {}", other.kind_str()),
    }
    // SOURCE side rides the work spec's own throttle: CR override wins on
    // download, the source repo's readOps default survives, and the DEST
    // repo's upload/writeOps defaults stay out.
    assert_eq!(ws.throttle.download_bytes_per_second, Some(11));
    assert_eq!(ws.throttle.read_ops_per_second, Some(2));
    assert_eq!(
        ws.throttle.upload_bytes_per_second, None,
        "the DESTINATION repo's upload default must not reach the source"
    );
    assert_eq!(ws.throttle.write_ops_per_second, None);
}

#[test]
fn pruning_spec_maps_every_mode() {
    assert!(pruning_spec(None).is_none());
    assert!(pruning_spec(Some(&Pruning::None(NoPruning {}))).is_none());
    assert!(matches!(
        pruning_spec(Some(&Pruning::MirrorSource(MirrorSourcePruning {}))),
        PruningSpec::MirrorSource(_)
    ));
}

// --- creds assembly -------------------------------------------------------

#[test]
fn creds_put_source_plain_and_every_destination_secret_prefixed() {
    let out = snapshot_replication_creds_env_from(
        vec!["src-pw".into(), "src-s3".into()],
        &src_enc(None),
        vec!["dst-pw".into(), "dst-s3".into()],
    );
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("src-pw"),
            jobs::CredsEnvFrom::plain("src-s3"),
            jobs::CredsEnvFrom::prefixed("dst-pw", "KOPIUR_DEST_"),
            jobs::CredsEnvFrom::prefixed("dst-s3", "KOPIUR_DEST_"),
        ]
    );
}

#[test]
fn creds_shared_secret_is_loaded_twice_not_deduped() {
    // Same Secret name on both sides must appear BOTH plain (source) and
    // prefixed (destination) — kopia reads the two copies under different
    // env-var names, so collapsing them to one entry would strip the
    // destination's credentials (the #200 loaded-twice contract).
    let out = snapshot_replication_creds_env_from(
        vec!["shared".into()],
        &src_enc(None),
        vec!["shared".into()],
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

/// #725: the SOURCE password under a custom key maps onto the plain
/// `KOPIA_PASSWORD`; the destination's keeps its own dedicated env var.
#[test]
fn creds_source_custom_password_key_is_carried() {
    let out = snapshot_replication_creds_env_from(
        vec!["src-pw".into()],
        &src_enc(Some("KOPIUR_PASSWORD")),
        vec!["dst-pw".into()],
    );
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("src-pw").with_password_key(Some("KOPIUR_PASSWORD")),
            jobs::CredsEnvFrom::prefixed("dst-pw", "KOPIUR_DEST_"),
        ]
    );
    let env = jobs::creds_password_env(&out);
    assert_eq!(env.len(), 1);
    assert_eq!(env[0].name, "KOPIA_PASSWORD");
}

#[test]
fn dest_password_ref_picks_the_first_resolved_name_and_the_spec_key() {
    let enc = |key: Option<&str>| Enc {
        password_secret_ref: SecretKeyRef {
            name: "dst-pw".into(),
            namespace: None,
            key: key.map(str::to_string),
        },
    };
    // Verbatim name, default key.
    let (name, key) =
        dest_password_ref(&["dst-pw".to_string(), "dst-s3".to_string()], &enc(None)).unwrap();
    assert_eq!(name, "dst-pw");
    assert_eq!(key, io::DEFAULT_PASSWORD_KEY);
    // A PROJECTED (renamed) copy: the resolved name wins over the spec ref;
    // the copy carries the source's keys verbatim, so the key is unchanged.
    let (name, key) = dest_password_ref(
        &["offsite-srepl-dst-creds-0".to_string()],
        &enc(Some("password")),
    )
    .unwrap();
    assert_eq!(name, "offsite-srepl-dst-creds-0");
    assert_eq!(key, "password");
    // No names at all is an invariant violation, not a silent skip.
    assert!(dest_password_ref(&[], &enc(None)).is_err());
}

#[test]
fn dest_password_env_is_a_value_from_secret_key_ref() {
    let env = dest_password_env("offsite-srepl-dst-creds-0", "KOPIA_PASSWORD");
    assert_eq!(env.name, "KOPIUR_DEST_KOPIA_PASSWORD");
    assert!(
        env.value.is_none(),
        "plaintext must never ride the Job spec"
    );
    let sel = env
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .expect("secretKeyRef");
    assert_eq!(sel.name, "offsite-srepl-dst-creds-0");
    assert_eq!(sel.key, "KOPIA_PASSWORD");
    assert_eq!(sel.optional, Some(false));
}
