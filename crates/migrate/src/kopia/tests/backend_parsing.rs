use super::*;

// --- backend parsing per scheme ---

#[test]
fn s3_url_with_endpoint_region_and_in_place_auth() {
    let d = data(&[
        ("AWS_ACCESS_KEY_ID", "AK"),
        ("AWS_SECRET_ACCESS_KEY", "SK"),
        ("AWS_S3_ENDPOINT", "http://minio.ns.svc:9000"),
        ("AWS_REGION", "us-east-1"),
    ]);
    let plan = plan_for("s3://bucket/pre/fix", &d);
    assert_eq!(plan.scheme, KopiaScheme::S3);
    assert_eq!(plan.backend["s3"]["bucket"], "bucket");
    assert_eq!(plan.backend["s3"]["prefix"], "pre/fix/");
    assert_eq!(plan.backend["s3"]["endpoint"], "minio.ns.svc:9000");
    // http:// endpoint ⇒ plain-HTTP repository ⇒ disableTls.
    assert_eq!(plan.backend["s3"]["tls"]["disableTls"], true);
    assert_eq!(plan.backend["s3"]["region"], "us-east-1");
    // AWS env names already match the kopiur mover: reference IN PLACE.
    assert_eq!(plan.backend["s3"]["auth"]["secretRef"]["name"], "vs-secret");
    assert!(plan.derived_creds.is_none(), "S3 needs no rename secret");
    assert_valid_backend(&plan);
}

#[test]
fn s3_kopia_s3_bucket_overrides_url_bucket() {
    let d = data(&[("KOPIA_S3_BUCKET", "real-bucket")]);
    let plan = plan_for("s3://url-bucket", &d);
    assert_eq!(plan.backend["s3"]["bucket"], "real-bucket");
    // The accounting must say which value won.
    let note = plan
        .notes
        .iter()
        .find(|n| n.field.ends_with("KOPIA_S3_BUCKET"))
        .expect("override note");
    assert!(
        matches!(&note.disposition, Disposition::Mapped { to } if to.contains("url-bucket")),
        "{note:?}"
    );
}

#[test]
fn s3_disable_tls_keys_force_disable_tls() {
    let d = data(&[
        ("KOPIA_S3_ENDPOINT", "https://s3.example"),
        ("KOPIA_S3_DISABLE_TLS", "true"),
    ]);
    let plan = plan_for("s3://b", &d);
    assert_eq!(plan.backend["s3"]["endpoint"], "s3.example");
    assert_eq!(plan.backend["s3"]["tls"]["disableTls"], true);
}

#[test]
fn azure_account_name_is_a_backend_field_and_legacy_key_renames() {
    // Legacy AZURE_ACCOUNT_KEY only ⇒ derived rename secret.
    let d = data(&[("AZURE_ACCOUNT_NAME", "acct"), ("AZURE_ACCOUNT_KEY", "key")]);
    let plan = plan_for("azure://cont/path", &d);
    assert_eq!(plan.scheme, KopiaScheme::Azure);
    assert_eq!(plan.backend["azure"]["container"], "cont");
    // PARITY: the fork passes NO --prefix for azure — the URL path was
    // always ignored, so the repository lives at the container ROOT.
    assert!(plan.backend["azure"].get("prefix").is_none());
    assert!(plan.notes.iter().any(|n| matches!(
        &n.disposition,
        Disposition::Ignored { reason } if reason.contains("no --prefix")
    )));
    assert_eq!(plan.backend["azure"]["storageAccount"], "acct");
    let (name, derived) = plan.derived_creds.as_ref().expect("rename secret");
    assert_eq!(name, "vs-secret-kopiur-creds");
    assert_eq!(
        derived.get("AZURE_STORAGE_KEY").map(String::as_str),
        Some("key")
    );
    assert_eq!(
        plan.backend["azure"]["auth"]["secretRef"]["name"],
        "vs-secret-kopiur-creds"
    );
    assert_valid_backend(&plan);

    // AZURE_STORAGE_KEY already present ⇒ reference in place, no rename.
    let d = data(&[
        ("AZURE_STORAGE_ACCOUNT", "acct"),
        ("AZURE_STORAGE_KEY", "key"),
    ]);
    let plan = plan_for("azure://cont", &d);
    assert!(plan.derived_creds.is_none());
    assert_eq!(
        plan.backend["azure"]["auth"]["secretRef"]["name"],
        "vs-secret"
    );
    assert_eq!(plan.backend["azure"]["storageAccount"], "acct");
}

#[test]
fn b2_keys_rename_to_kopias_names() {
    let d = data(&[("B2_ACCOUNT_ID", "id"), ("B2_APPLICATION_KEY", "key")]);
    let plan = plan_for("b2://bkt/p", &d);
    assert_eq!(plan.scheme, KopiaScheme::B2);
    assert_eq!(plan.backend["b2"]["bucket"], "bkt");
    // PARITY: the fork ignores the b2 URL path (no --prefix) — root it is.
    assert!(plan.backend["b2"].get("prefix").is_none());
    let (_, derived) = plan.derived_creds.as_ref().expect("rename secret");
    // kopia reads B2_KEY_ID/B2_KEY — the fork's restic-legacy names are inert.
    assert_eq!(derived.get("B2_KEY_ID").map(String::as_str), Some("id"));
    assert_eq!(derived.get("B2_KEY").map(String::as_str), Some("key"));
    assert_valid_backend(&plan);
}

#[test]
fn gcs_path_credentials_are_unmappable_content() {
    let d = data(&[("GOOGLE_APPLICATION_CREDENTIALS", "/credentials/key.json")]);
    let plan = plan_for("gcs://bkt", &d);
    assert_eq!(plan.scheme, KopiaScheme::Gcs);
    // Auth points at the derived Secret the user must complete...
    assert_eq!(
        plan.backend["gcs"]["auth"]["secretRef"]["name"],
        "vs-secret-kopiur-creds"
    );
    // ...which is emitted (possibly empty) so the reference resolves.
    assert!(plan.derived_creds.is_some());
    // ...and the accounting says WHY (file PATH vs JSON CONTENT).
    assert!(
        plan.notes.iter().any(|n| matches!(
            &n.disposition,
            Disposition::Unmappable { reason }
                if reason.contains("KOPIA_GCS_CREDENTIALS") && reason.contains("content")
        )),
        "{:?}",
        plan.notes
    );
    assert_valid_backend(&plan);
}

#[test]
fn filesystem_infers_the_repo_pvc_from_mover_volumes() {
    let vols: Vec<MoverVolume> = serde_json::from_value(serde_json::json!([
        { "mountPath": "kopia-repo",
          "volumeSource": { "persistentVolumeClaim": { "claimName": "repo-pvc" } } },
        { "mountPath": "scratch", "volumeSource": { "secret": { "secretName": "x" } } }
    ]))
    .unwrap();
    let d = data(&[]);
    let plan = backend_from_kopia_repository(&KopiaBackendInput {
        url: "filesystem:///mnt/kopia-repo",
        secret_name: "vs-secret",
        repo_name: "vs-secret-kopiur",
        data: &d,
        mover_volumes: Some(&vols),
    })
    .unwrap();
    assert_eq!(plan.scheme, KopiaScheme::Filesystem);
    assert_eq!(plan.backend["filesystem"]["path"], "/mnt/kopia-repo");
    assert_eq!(
        plan.backend["filesystem"]["volume"]["pvc"]["name"],
        "repo-pvc"
    );
    assert_valid_backend(&plan);
}

#[test]
fn filesystem_without_an_inferable_pvc_blocks_apply_with_placeholder() {
    let plan = plan_for("filesystem:///repo", &data(&[]));
    assert_eq!(
        plan.backend["filesystem"]["volume"]["pvc"]["name"],
        "REPLACE_ME-repo-pvc"
    );
    assert!(plan.notes.iter().any(|n| matches!(
        &n.disposition,
        Disposition::Unmappable { reason } if reason.contains("moverVolumes")
    )));
}

#[test]
fn sftp_parses_authority_and_renames_content_keys() {
    let d = data(&[
        ("SFTP_KNOWN_HOSTS_DATA", "nas ssh-ed25519 AAAA"),
        ("SFTP_PASSWORD", "hunter2"),
        ("SFTP_KEY_FILE", "/keys/id_ed25519"),
    ]);
    let plan = plan_for("sftp://backup@nas.lan:2222/srv/kopia", &d);
    assert_eq!(plan.scheme, KopiaScheme::Sftp);
    assert_eq!(plan.backend["sftp"]["host"], "nas.lan");
    assert_eq!(plan.backend["sftp"]["port"], 2222);
    assert_eq!(plan.backend["sftp"]["username"], "backup");
    assert_eq!(plan.backend["sftp"]["path"], "/srv/kopia");
    let (_, derived) = plan.derived_creds.as_ref().expect("derived secret");
    assert_eq!(
        derived.get("KOPIA_SFTP_KNOWN_HOSTS").map(String::as_str),
        Some("nas ssh-ed25519 AAAA")
    );
    // Password auth and key file PATHS have no kopiur equivalent.
    for key in ["SFTP_PASSWORD", "SFTP_KEY_FILE"] {
        assert!(
            plan.notes.iter().any(|n| n.field.ends_with(key)
                && matches!(n.disposition, Disposition::Unmappable { .. })),
            "missing unmappable for {key}: {:?}",
            plan.notes
        );
    }
    assert_valid_backend(&plan);
}

#[test]
fn webdav_prefers_the_secret_url_and_renames_creds() {
    let d = data(&[
        ("WEBDAV_URL", "https://dav.example/kopia"),
        ("WEBDAV_USERNAME", "u"),
        ("WEBDAV_PASSWORD", "p"),
    ]);
    let plan = plan_for("webdav://dav.example/kopia", &d);
    assert_eq!(plan.backend["webDav"]["url"], "https://dav.example/kopia");
    let (_, derived) = plan.derived_creds.as_ref().expect("rename secret");
    assert_eq!(
        derived.get("KOPIA_WEBDAV_USERNAME").map(String::as_str),
        Some("u")
    );
    assert_eq!(
        derived.get("KOPIA_WEBDAV_PASSWORD").map(String::as_str),
        Some("p")
    );
    assert_valid_backend(&plan);

    // No WEBDAV_URL: derive from the kopia URL, assuming https.
    let plan = plan_for("webdav://dav.example/kopia", &data(&[]));
    assert_eq!(plan.backend["webDav"]["url"], "https://dav.example/kopia");
}

#[test]
fn rclone_sniffs_config_content_vs_path() {
    // Content (has an ini section) ⇒ derived KOPIA_RCLONE_CONFIG.
    let d = data(&[("RCLONE_CONFIG", "[remote]\ntype = s3\n")]);
    let plan = plan_for("rclone://remote:/backups", &d);
    assert_eq!(plan.backend["rclone"]["remotePath"], "remote:/backups");
    assert_eq!(
        plan.backend["rclone"]["configSecretRef"]["name"],
        "vs-secret-kopiur-creds"
    );
    let (_, derived) = plan.derived_creds.as_ref().expect("config secret");
    assert!(derived.contains_key("KOPIA_RCLONE_CONFIG"));
    assert_valid_backend(&plan);

    // A path ⇒ unmappable with guidance.
    let d = data(&[("RCLONE_CONFIG", "/etc/rclone/rclone.conf")]);
    let plan = plan_for("rclone://remote:/backups", &d);
    assert!(plan.notes.iter().any(|n| matches!(
        &n.disposition,
        Disposition::Unmappable { reason } if reason.contains("content")
    )));
}

#[test]
fn s3_prefix_carries_the_fork_trailing_slash_and_gcs_path_is_ignored() {
    // S3 is the ONLY scheme whose URL path becomes a prefix, and the fork's
    // entry.sh appends a trailing slash — parity on both counts.
    let plan = plan_for("s3://bkt/pre/fix", &data(&[]));
    assert_eq!(plan.backend["s3"]["prefix"], "pre/fix/");
    let plan = plan_for("gcs://bkt/some/path", &data(&[]));
    assert!(plan.backend["gcs"].get("prefix").is_none());
    assert!(plan.notes.iter().any(|n| matches!(
        &n.disposition,
        Disposition::Ignored { reason } if reason.contains("no --prefix")
    )));
}

#[test]
fn empty_bucket_and_bad_sftp_port_are_explicit_errors() {
    let err = backend_from_kopia_repository(&KopiaBackendInput {
        url: "s3://",
        secret_name: "s",
        repo_name: "s-kopiur",
        data: &data(&[]),
        mover_volumes: None,
    })
    .unwrap_err();
    assert!(err.contains("no bucket"), "{err}");

    let err = backend_from_kopia_repository(&KopiaBackendInput {
        url: "sftp://host:99999/path",
        secret_name: "s",
        repo_name: "s-kopiur",
        data: &data(&[]),
        mover_volumes: None,
    })
    .unwrap_err();
    assert!(err.contains("not a valid TCP port"), "{err}");
}

#[test]
fn gdrive_is_an_explicit_error() {
    let err = backend_from_kopia_repository(&KopiaBackendInput {
        url: "gdrive://folder-id",
        secret_name: "s",
        repo_name: "s-kopiur",
        data: &data(&[]),
        mover_volumes: None,
    })
    .unwrap_err();
    assert!(err.contains("Google Drive"), "{err}");
    assert!(err.contains("by hand"), "{err}");
}

#[test]
fn kopia_manual_config_is_surfaced_as_unmappable() {
    let d = data(&[("KOPIA_MANUAL_CONFIG", "{\"compression\":{}}")]);
    let plan = plan_for("s3://b", &d);
    assert!(
        plan.notes
            .iter()
            .any(|n| n.field.ends_with("KOPIA_MANUAL_CONFIG")
                && matches!(n.disposition, Disposition::Unmappable { .. }))
    );
}

#[test]
fn a_kopia_server_points_at_the_backend_that_speaks_to_one() {
    let refuse = |url: &str| {
        backend_from_kopia_repository(&KopiaBackendInput {
            url,
            secret_name: "s",
            repo_name: "s-kopiur",
            data: &data(&[]),
            mover_volumes: None,
        })
        .unwrap_err()
    };
    let err = refuse("https://kopia.example.com:51515");
    assert!(err.contains("https://kopia.example.com:51515"), "{err}");
    assert!(err.contains("spec.backend.kopiaServer"), "{err}");
    assert!(err.contains("login"), "{err}");
    assert!(err.contains("by hand"), "{err}");

    // A URL can hold a password, and the message ends up in terminals and tickets.
    let err = refuse("https://kopiur:hunter2@kopia.example.com:51515");
    assert!(err.contains("spec.backend.kopiaServer"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");

    // kopia speaks only TLS to a server.
    let err = refuse("http://kopia.example.com:51515");
    assert!(err.contains("spec.backend.kopiaServer"), "{err}");
    assert!(err.contains("https"), "{err}");
}
