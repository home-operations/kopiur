use super::*;

// --- translate_source ---

/// #613: fork budgets that overflow `cacheCapacity` are not carried over (the
/// webhook would refuse them, and they are exactly what filled the cache volume);
/// they are recorded Unmappable and kopiur's capacity defaults apply instead.
#[test]
fn fork_cache_budgets_that_overflow_capacity_are_dropped_not_emitted() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "trigger": { "schedule": "0 3 * * *" },
        "kopia": {
            "repository": "vs-secret",
            "cacheCapacity": "2Gi",
            "metadataCacheSizeLimitMB": 1000,
            "contentCacheSizeLimitMB": 1500,
        }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let cache = &t.objects[0]["spec"]["mover"]["cache"];
    assert_eq!(cache["capacity"], "2Gi");
    assert!(cache.get("metadataCacheSizeMb").is_none(), "{cache}");
    assert!(cache.get("contentCacheSizeMb").is_none(), "{cache}");
    assert!(t.has_unmappable, "--strict must flag the dropped budgets");
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.kopia.contentCacheSizeLimitMB")
        .expect("the dropped budget is accounted for");
    let Disposition::Unmappable { reason } = &note.disposition else {
        panic!("expected Unmappable, got {:?}", note.disposition);
    };
    assert!(reason.contains("60%"), "{reason}");

    // The emitted policy passes kopiur's own validators, admission included.
    let policy: kopiur_api::snapshot_policy::SnapshotPolicySpec =
        serde_json::from_value(t.objects[0]["spec"].clone()).unwrap();
    assert!(kopiur_api::validate::validate_cache_legacy_budgets_for(&policy, None).is_empty());
}

/// #708: an `additionalArgs` list carrying a flag kopiur's flag table refuses
/// would only be denied by the webhook at `kubectl apply`, so it is dropped
/// and accounted for as Unmappable, with the table's reason.
#[test]
fn additional_args_with_a_refused_kopia_flag_are_unmappable() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "kopia": { "additionalArgs": ["--keep-latest=3", "--one-file-system=true"] }
    }));
    let t = translate_source("app", "ns", &spec, &repo_ref()).unwrap();
    assert!(t.objects[0]["spec"].get("extraArgs").is_none());
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.kopia.additionalArgs")
        .expect("accounted for");
    let Disposition::Unmappable { reason } = &note.disposition else {
        panic!("expected Unmappable, got {:?}", note.disposition);
    };
    assert!(reason.contains("--keep-latest=3"), "{reason}");
    assert!(t.has_unmappable);
}

/// A fork ReplicationSource exercising every knob the translator reads, as
/// `app.v2` in `my_ns` (dots / underscores the identity parity must handle).
fn full_kopia_source() -> Translation {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "trigger": { "schedule": "0 3 * * *" },
        "kopia": {
            "repository": "vs-secret",
            "copyMethod": "Snapshot",
            "volumeSnapshotClassName": "csi-snapclass",
            "retain": { "hourly": 6, "daily": 7, "weekly": 4, "monthly": 6, "yearly": 1, "latest": 3 },
            "compression": "zstd",
            "parallelism": 4,
            "cacheCapacity": "2Gi",
            "cacheStorageClassName": "fast",
            "metadataCacheSizeLimitMB": 700,
            "contentCacheSizeLimitMB": 200,
            "additionalArgs": ["--one-file-system=true"],
            "moverResources": { "limits": { "memory": "1Gi" } },
            "moverSecurityContext": { "fsGroup": 1000 },
            "actions": { "beforeSnapshot": "sync" },
            "policyConfig": { "repositoryConfig": "{}" },
            "moverServiceAccount": "custom-sa",
            "moverPodLabels": { "a": "b" },
            "moverAffinity": { "nodeAffinity": {} },
            "cleanupCachePVC": true
        }
    }));
    let t = translate_source("app.v2", "my_ns", &spec, &repo_ref()).unwrap();
    assert_eq!(t.objects.len(), 2);
    t
}

/// The note recorded for `field` (panics, listing every note, when absent).
fn note_for<'t>(t: &'t Translation, field: &str) -> &'t FieldNote {
    t.notes
        .iter()
        .find(|n| n.field == field)
        .unwrap_or_else(|| panic!("no note for {field}: {:?}", t.notes))
}

#[test]
fn full_kopia_source_translates_with_identity_pinned() {
    let t = full_kopia_source();
    let policy = &t.objects[0];
    assert_eq!(policy["kind"], "SnapshotPolicy");
    // THE load-bearing property: the fork's identity is pinned so the
    // adopted repository's history continues (dots dropped from username,
    // underscore→dash in hostname, path defaulted to /data).
    assert_eq!(policy["spec"]["identity"]["username"], "appv2");
    assert_eq!(policy["spec"]["identity"]["hostname"], "my-ns");
    assert_eq!(policy["spec"]["sources"][0]["sourcePathOverride"], "/data");
    assert_eq!(policy["spec"]["sources"][0]["pvc"]["name"], "data");
    assert!(matches!(
        note_for(&t, "(fork snapshot identity)").disposition,
        Disposition::Mapped { .. }
    ));
}

#[test]
fn full_kopia_source_maps_policy_knobs() {
    let t = full_kopia_source();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["copyMethod"], "Snapshot");
    // Fork retention names: latest→keepLatest, yearly→keepAnnual.
    assert_eq!(policy["spec"]["retention"]["keepLatest"], 3);
    assert_eq!(policy["spec"]["retention"]["keepAnnual"], 1);
    assert_eq!(policy["spec"]["retention"]["keepHourly"], 6);
    assert_eq!(policy["spec"]["compression"]["compressor"], "zstd");
    assert_eq!(policy["spec"]["upload"]["maxParallelFileReads"], 4);
    assert_eq!(policy["spec"]["extraArgs"][0], "--one-file-system=true");
}

#[test]
fn full_kopia_source_maps_mover_knobs() {
    let t = full_kopia_source();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["mover"]["cache"]["capacity"], "2Gi");
    assert_eq!(policy["spec"]["mover"]["cache"]["metadataCacheSizeMb"], 700);
    assert_eq!(policy["spec"]["mover"]["cache"]["contentCacheSizeMb"], 200);
    assert_eq!(
        policy["spec"]["mover"]["resources"]["limits"]["memory"],
        "1Gi"
    );
    assert_eq!(
        policy["spec"]["mover"]["podSecurityContext"]["fsGroup"],
        1000
    );
}

#[test]
fn full_kopia_source_emits_schedule() {
    let t = full_kopia_source();
    let schedule = &t.objects[1];
    assert_eq!(schedule["kind"], "SnapshotSchedule");
    assert_eq!(schedule["spec"]["schedule"]["cron"], "0 3 * * *");
}

#[test]
fn full_kopia_source_accounts_for_unmappable_fork_knobs() {
    let t = full_kopia_source();
    // Accounting: mover-pod actions / policyConfig / SA / labels are
    // unmappable with reasons; cleanupCachePVC is merely ignored. (moverAffinity
    // maps onto the policy's own `mover.affinity`, #832.)
    assert!(t.has_unmappable);
    for field in [
        "spec.kopia.actions.beforeSnapshot",
        "spec.kopia.policyConfig",
        "spec.kopia.moverServiceAccount",
        "spec.kopia.moverPodLabels",
    ] {
        assert!(
            matches!(
                note_for(&t, field).disposition,
                Disposition::Unmappable { .. }
            ),
            "{field} should be unmappable"
        );
    }
    assert!(matches!(
        note_for(&t, "spec.kopia.cleanupCachePVC").disposition,
        Disposition::Ignored { .. }
    ));
}

#[test]
fn full_kopia_source_parses_as_real_policy_spec() {
    let t = full_kopia_source();
    let policy = &t.objects[0];
    // The emitted policy parses as the REAL kopiur type (admission shape).
    let spec_typed: kopiur_api::SnapshotPolicySpec =
        serde_json::from_value(policy["spec"].clone()).expect("valid SnapshotPolicySpec");
    assert_eq!(
        spec_typed
            .identity
            .as_ref()
            .and_then(|i| i.username.as_deref()),
        Some("appv2")
    );
    assert_eq!(
        spec_typed.sources[0].source_path_override.as_deref(),
        Some("/data")
    );
}

#[test]
fn source_path_and_identity_overrides_carry_verbatim() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "kopia": {
            "repository": "vs-secret",
            "username": "Custom_User",
            "hostname": "custom.host",
            "sourcePathOverride": "/data/app"
        }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["identity"]["username"], "Custom_User");
    assert_eq!(policy["spec"]["identity"]["hostname"], "custom.host");
    assert_eq!(
        policy["spec"]["sources"][0]["sourcePathOverride"],
        "/data/app"
    );
    // A minimal kopia source has nothing unmappable: --strict must pass.
    assert!(!t.has_unmappable, "{:?}", t.notes);
    // No spec.kopia.copyMethod given — must still emit an explicit Direct rather
    // than leaving the field absent (which would pick up kopiur's own default).
    assert_eq!(policy["spec"]["copyMethod"], "Direct");
}

#[test]
fn unknown_copy_method_translates_to_explicit_direct_and_is_unmappable() {
    // An unrecognized copyMethod string still must not leave the field absent — it
    // falls back to an explicit Direct, and the accounting message must not lie
    // about "defaulting to kopiur's Direct" (kopiur's default is Snapshot now).
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "kopia": { "repository": "vs-secret", "copyMethod": "Wat" }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["copyMethod"], "Direct");
    assert!(t.has_unmappable);
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.kopia.copyMethod")
        .expect("copyMethod note");
    match &note.disposition {
        Disposition::Unmappable { reason } => {
            assert!(reason.contains("explicit"), "{reason}");
            assert!(
                !reason.contains("defaulting to kopiur's Direct"),
                "message must not claim kopiur defaults to Direct: {reason}"
            );
        }
        other => panic!("expected Unmappable, got {other:?}"),
    }
}

#[test]
fn non_kopia_source_is_an_explicit_error() {
    let spec = source_spec(serde_json::json!({ "sourcePVC": "data" }));
    let err = translate_source("app", "media", &spec, &repo_ref()).unwrap_err();
    assert!(err.contains("no spec.kopia"), "{err}");
}
