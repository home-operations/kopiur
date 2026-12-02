use super::*;

#[test]
fn placeholder_scan_catches_password_and_policy_markers() {
    let clean = vec![serde_json::json!({ "kind": "Secret", "stringData": { "k": "v" } })];
    assert!(!has_placeholder(&clean));
    let with_password = vec![serde_json::json!({
        "stringData": { "KOPIA_PASSWORD": PASSWORD_PLACEHOLDER }
    })];
    assert!(has_placeholder(&with_password));
    let with_policy = vec![serde_json::json!({
        "spec": { "source": { "fromPolicy": { "name": "REPLACE_ME-policy" } } }
    })];
    assert!(has_placeholder(&with_policy));
}

#[test]
fn restic_banner_is_loud_about_config_only() {
    let yaml = render_yaml(
        &[serde_json::json!({ "kind": "SnapshotPolicy" })],
        &compose_banner(true, false),
    )
    .unwrap();
    assert!(yaml.starts_with("# ===="), "{yaml}");
    assert!(yaml.contains("restic sources: config only"), "{yaml}");
    assert!(yaml.contains("No backup data is migrated"), "{yaml}");
    assert!(!yaml.contains("existing repository reused"), "{yaml}");
    assert!(yaml.contains("---\nkind: SnapshotPolicy"), "{yaml}");
}

#[test]
fn kopia_banner_says_adopted_not_empty() {
    let banner = compose_banner(false, true);
    assert!(banner.contains("existing repository reused"), "{banner}");
    assert!(
        banner.contains("Keep the\n# referenced VolSync Secret"),
        "{banner}"
    );
    assert!(banner.contains("KopiaMaintenance"), "{banner}");
    assert!(!banner.contains("starts empty"), "{banner}");
}

#[test]
fn mixed_banner_carries_both_paragraphs() {
    let banner = compose_banner(true, true);
    assert!(banner.contains("restic sources: config only"), "{banner}");
    assert!(banner.contains("existing repository reused"), "{banner}");
}

#[test]
fn emit_repository_objects_builds_repo_and_secrets_with_placeholder_password() {
    let secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "restic-cfg", "namespace": "media" },
        "data": {
            "RESTIC_REPOSITORY": base64("s3:https://minio.local:9000/bucket/app"),
            "RESTIC_PASSWORD": base64("old-restic-pass"),
            "AWS_ACCESS_KEY_ID": base64("AK"),
            "AWS_SECRET_ACCESS_KEY": base64("SK")
        }
    }))
    .unwrap();
    let (repo_ref, objects, notes) =
        emit_repository_objects("media", "restic-cfg", &secret).unwrap();
    assert_eq!(repo_ref["name"], "restic-cfg-kopiur");
    // creds secret carries AWS keys but NEVER the restic password.
    let creds = objects
        .iter()
        .find(|o| o["metadata"]["name"] == "restic-cfg-kopiur-creds")
        .expect("creds secret");
    assert_eq!(creds["stringData"]["AWS_ACCESS_KEY_ID"], "AK");
    assert!(creds["stringData"].get("RESTIC_PASSWORD").is_none());
    // password secret is an explicit placeholder.
    let password = objects
        .iter()
        .find(|o| o["metadata"]["name"] == "restic-cfg-kopiur-password")
        .expect("password secret");
    assert_eq!(
        password["stringData"]["KOPIA_PASSWORD"],
        PASSWORD_PLACEHOLDER
    );
    // repository points at the parsed backend.
    let repo = objects
        .iter()
        .find(|o| o["kind"] == "Repository")
        .expect("repository");
    assert_eq!(repo["spec"]["backend"]["s3"]["bucket"], "bucket");
    assert_eq!(repo["spec"]["backend"]["s3"]["prefix"], "app/");
    // …and the accounting flags the password as unmappable.
    assert!(notes.iter().any(|n| matches!(
        &n.disposition,
        translate::Disposition::Unmappable { reason } if reason.contains("REPLACE_ME")
    )));
    // The emitted Repository spec parses as the REAL kopiur type.
    let _typed: kopiur_api::RepositorySpec =
        serde_json::from_value(repo["spec"].clone()).expect("valid RepositorySpec");
}

#[test]
fn emit_kopia_repository_objects_adopts_in_place_with_no_create_and_no_placeholder() {
    let secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "vs-kopia", "namespace": "media" },
        "data": {
            "KOPIA_REPOSITORY": base64("s3://bucket/app"),
            "KOPIA_PASSWORD": base64("the-real-password"),
            "AWS_ACCESS_KEY_ID": base64("AK"),
            "AWS_SECRET_ACCESS_KEY": base64("SK")
        }
    }))
    .unwrap();
    let (repo_ref, objects, notes) =
        emit_kopia_repository_objects("media", "vs-kopia", &secret, None).unwrap();
    assert_eq!(repo_ref["name"], "vs-kopia-kopiur");

    // S3 references the EXISTING Secret in place: exactly one object (the
    // Repository), no derived Secret, and the password VALUE never leaves
    // the cluster — only a reference to it.
    assert_eq!(objects.len(), 1, "{objects:?}");
    let repo = &objects[0];
    assert_eq!(repo["kind"], "Repository");
    assert_eq!(
        repo["spec"]["encryption"]["passwordSecretRef"]["name"],
        "vs-kopia"
    );
    assert_eq!(
        repo["spec"]["encryption"]["passwordSecretRef"]["key"],
        "KOPIA_PASSWORD"
    );
    assert!(
        !serde_json::to_string(repo)
            .unwrap()
            .contains("the-real-password"),
        "the password value must never be copied into emitted YAML"
    );
    // Adoption semantics: NO create block — the repository must already
    // exist, so a mis-parsed backend can never initialize a fresh repo.
    assert!(repo["spec"].get("create").is_none());
    assert_eq!(
        repo["spec"]["backend"]["s3"]["auth"]["secretRef"]["name"],
        "vs-kopia"
    );
    // Unlike the restic path there is NO password placeholder: a pure-kopia
    // run is --apply-able immediately.
    assert!(!has_placeholder(&objects));
    // The accounting tells the user to KEEP the referenced Secret.
    assert!(notes.iter().any(|n| matches!(
        &n.disposition,
        translate::Disposition::Mapped { to } if to.contains("keep Secret")
    )));
    // The emitted Repository spec parses as the REAL kopiur type.
    let typed: kopiur_api::RepositorySpec =
        serde_json::from_value(repo["spec"].clone()).expect("valid RepositorySpec");
    assert!(typed.create.is_none());
}

#[test]
fn emit_kopia_repository_objects_emits_the_rename_secret_for_b2() {
    let secret: Secret = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "vs-b2", "namespace": "media" },
        "data": {
            "KOPIA_REPOSITORY": base64("b2://bkt"),
            "KOPIA_PASSWORD": base64("pw"),
            "B2_ACCOUNT_ID": base64("id"),
            "B2_APPLICATION_KEY": base64("key")
        }
    }))
    .unwrap();
    let (_, objects, _) = emit_kopia_repository_objects("media", "vs-b2", &secret, None).unwrap();
    // kopia reads B2_KEY_ID/B2_KEY — a derived rename-Secret carries them.
    let creds = objects
        .iter()
        .find(|o| o["metadata"]["name"] == "vs-b2-kopiur-creds")
        .expect("derived rename secret");
    assert_eq!(creds["stringData"]["B2_KEY_ID"], "id");
    assert_eq!(creds["stringData"]["B2_KEY"], "key");
    let repo = objects
        .iter()
        .find(|o| o["kind"] == "Repository")
        .expect("repo");
    assert_eq!(
        repo["spec"]["backend"]["b2"]["auth"]["secretRef"]["name"],
        "vs-b2-kopiur-creds"
    );
    // The password still references the ORIGINAL Secret.
    assert_eq!(
        repo["spec"]["encryption"]["passwordSecretRef"]["name"],
        "vs-b2"
    );
}

#[test]
fn cross_mover_secret_collision_is_refused_for_sources_and_destinations() {
    // One Secret claimed by the OTHER mover ⇒ the derived `<secret>-kopiur`
    // Repository names would collide; both the source loop and the kopia
    // destination loop must refuse via this shared check.
    let mut emitted: BTreeMap<RepoKey, serde_json::Value> = BTreeMap::new();
    emitted.insert(
        (MoverKind::Restic, "media".to_string(), "shared".to_string()),
        serde_json::json!({}),
    );
    let err =
        check_cross_mover_collision(&emitted, MoverKind::Kopia, "media", "shared").unwrap_err();
    assert!(
        err.to_string().contains("both a restic and a kopia"),
        "{err}"
    );
    // Same mover re-using the Secret is fine (that is the dedup hit path).
    assert!(check_cross_mover_collision(&emitted, MoverKind::Restic, "media", "shared").is_ok());
    assert!(check_cross_mover_collision(&emitted, MoverKind::Kopia, "media", "other").is_ok());
    // A same-named Secret in a DIFFERENT namespace is a different repo.
    assert!(check_cross_mover_collision(&emitted, MoverKind::Kopia, "db", "shared").is_ok());
}

#[test]
fn emit_kopia_repository_objects_requires_both_wellknown_keys() {
    let no_url: Secret = serde_json::from_value(serde_json::json!({
        "metadata": { "name": "s", "namespace": "ns" },
        "data": { "KOPIA_PASSWORD": base64("pw") }
    }))
    .unwrap();
    let err = emit_kopia_repository_objects("ns", "s", &no_url, None).unwrap_err();
    assert!(err.to_string().contains("KOPIA_REPOSITORY"), "{err}");

    let no_password: Secret = serde_json::from_value(serde_json::json!({
        "metadata": { "name": "s", "namespace": "ns" },
        "data": { "KOPIA_REPOSITORY": base64("s3://b") }
    }))
    .unwrap();
    let err = emit_kopia_repository_objects("ns", "s", &no_password, None).unwrap_err();
    assert!(err.to_string().contains("KOPIA_PASSWORD"), "{err}");
}
