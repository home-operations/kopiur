use super::*;

mod merge;
mod trigger;

fn source_spec(v: serde_json::Value) -> ReplicationSourceSpec {
    serde_json::from_value(v).unwrap()
}

fn repo_ref() -> serde_json::Value {
    serde_json::json!({ "kind": "Repository", "name": "migrated" })
}

#[test]
fn full_source_translates_with_complete_accounting() {
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "trigger": { "schedule": "0 3 * * *" },
        "restic": {
            "repository": "restic-secret",
            "copyMethod": "Snapshot",
            "volumeSnapshotClassName": "csi-snapclass",
            "retain": { "hourly": 6, "daily": 7, "weekly": 4, "monthly": 6, "yearly": 1, "last": 3, "within": "3d" },
            "cacheCapacity": "2Gi",
            "moverResources": { "limits": { "memory": "1Gi" } },
            "pruneIntervalDays": 7,
            "moverServiceAccount": "custom-sa"
        }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();

    // Two objects: policy + schedule.
    assert_eq!(t.objects.len(), 2);
    let policy = &t.objects[0];
    assert_eq!(policy["kind"], "SnapshotPolicy");
    assert_eq!(policy["spec"]["sources"][0]["pvc"]["name"], "data");
    assert_eq!(policy["spec"]["copyMethod"], "Snapshot");
    assert_eq!(policy["spec"]["volumeSnapshotClassName"], "csi-snapclass");
    assert_eq!(policy["spec"]["retention"]["keepLatest"], 3);
    assert_eq!(policy["spec"]["retention"]["keepHourly"], 6);
    assert_eq!(policy["spec"]["retention"]["keepAnnual"], 1);
    assert_eq!(policy["spec"]["mover"]["cache"]["capacity"], "2Gi");
    assert_eq!(
        policy["spec"]["mover"]["resources"]["limits"]["memory"],
        "1Gi"
    );
    let schedule = &t.objects[1];
    assert_eq!(schedule["kind"], "SnapshotSchedule");
    assert_eq!(schedule["spec"]["schedule"]["cron"], "0 3 * * *");
    assert_eq!(schedule["spec"]["policyRef"]["name"], "app");

    // Accounting: within is unmappable, prune ignored, SA unmappable.
    assert!(t.has_unmappable);
    let note = |field: &str| {
        t.notes
            .iter()
            .find(|n| n.field == field)
            .unwrap_or_else(|| panic!("no note for {field}: {:?}", t.notes))
    };
    assert!(matches!(
        note("spec.restic.retain.within").disposition,
        Disposition::Unmappable { .. }
    ));
    assert!(matches!(
        note("spec.restic.pruneIntervalDays").disposition,
        Disposition::Ignored { .. }
    ));
    assert!(matches!(
        note("spec.restic.moverServiceAccount").disposition,
        Disposition::Unmappable { .. }
    ));
    assert!(matches!(
        note("spec.restic.retain.last").disposition,
        Disposition::Mapped { .. }
    ));
    // The emitted policy parses as the REAL kopiur type (admission shape).
    let spec_typed: kopiur_api::SnapshotPolicySpec =
        serde_json::from_value(policy["spec"].clone()).expect("valid SnapshotPolicySpec");
    assert_eq!(spec_typed.sources.len(), 1);
}

#[test]
fn absent_copy_method_translates_to_explicit_direct() {
    // A VolSync ReplicationSource with no spec.restic.copyMethod at all defaults to a
    // live read in VolSync — the translated SnapshotPolicy must pin that as an
    // EXPLICIT `copyMethod: Direct`, never leave the field absent (which would
    // instead pick up kopiur's own copyMethod default, currently Snapshot).
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "restic": { "repository": "restic-secret" }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["copyMethod"], "Direct");
    assert!(!t.has_unmappable);
    let note = t
        .notes
        .iter()
        .find(|n| n.field.starts_with("spec.restic.copyMethod"))
        .unwrap_or_else(|| panic!("no copyMethod note: {:?}", t.notes));
    assert!(matches!(note.disposition, Disposition::Mapped { .. }));
}

#[test]
fn unknown_copy_method_translates_to_explicit_direct_and_is_unmappable() {
    // An unrecognized copyMethod string still must not leave the field absent —
    // it falls back to an explicit Direct, and the accounting message must not lie
    // about "defaulting to kopiur's Direct" (kopiur's default is Snapshot now).
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "restic": { "repository": "restic-secret", "copyMethod": "Wat" }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let policy = &t.objects[0];
    assert_eq!(policy["spec"]["copyMethod"], "Direct");
    assert!(t.has_unmappable);
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.restic.copyMethod")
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
fn non_restic_source_is_an_explicit_error() {
    let spec = source_spec(serde_json::json!({ "sourcePVC": "data" }));
    let err = translate_source("app", "media", &spec, &repo_ref()).unwrap_err();
    assert!(err.contains("non-restic mover"), "{err}");
}

#[test]
fn destination_maps_to_deploy_or_restore() {
    let spec: ReplicationDestinationSpec = serde_json::from_value(serde_json::json!({
        "trigger": { "manual": "once" },
        "restic": {
            "repository": "restic-secret",
            "destinationPVC": "data",
            "restoreAsOf": "2026-06-01T00:00:00Z",
            "previous": 1
        }
    }))
    .unwrap();
    let t = translate_destination("app-dst", "media", &spec, "app").unwrap();
    let restore = &t.objects[0];
    assert_eq!(restore["kind"], "Restore");
    assert_eq!(restore["spec"]["source"]["fromPolicy"]["name"], "app");
    assert_eq!(
        restore["spec"]["source"]["fromPolicy"]["asOf"],
        "2026-06-01T00:00:00Z"
    );
    assert_eq!(restore["spec"]["source"]["fromPolicy"]["offset"], 1);
    assert_eq!(restore["spec"]["target"]["pvcRef"]["name"], "data");
    assert_eq!(restore["spec"]["policy"]["onMissingSnapshot"], "Continue");
    // Real type round-trip.
    let _typed: kopiur_api::RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("valid RestoreSpec");
}

#[test]
fn restic_repository_urls_parse_into_backends() {
    let (backend, scheme) =
        backend_from_restic_repository("s3:https://minio.local:9000/bucket/pre/fix", "creds")
            .unwrap();
    assert_eq!(scheme, BackendScheme::S3);
    assert_eq!(backend["s3"]["bucket"], "bucket");
    assert_eq!(backend["s3"]["endpoint"], "minio.local:9000");
    assert_eq!(backend["s3"]["prefix"], "pre/fix/");

    // Trailing slash on the prefix must not double up.
    let (backend, _) = backend_from_restic_repository("s3:https://e/bucket/pre/", "creds").unwrap();
    assert_eq!(backend["s3"]["prefix"], "pre/");

    let (backend, _) =
        backend_from_restic_repository("s3:s3.amazonaws.com/just-bucket", "creds").unwrap();
    assert_eq!(backend["s3"]["bucket"], "just-bucket");
    assert!(backend["s3"].get("prefix").is_none());

    // b2: prefix normalized to the kopiur trailing-slash convention;
    // a trailing colon is an empty prefix, not part of the bucket.
    let (backend, scheme) = backend_from_restic_repository("b2:bkt:pre", "creds").unwrap();
    assert_eq!(scheme, BackendScheme::B2);
    assert_eq!(backend["b2"]["bucket"], "bkt");
    assert_eq!(backend["b2"]["prefix"], "pre/");
    let (backend, _) = backend_from_restic_repository("b2:bkt:", "creds").unwrap();
    assert_eq!(backend["b2"]["bucket"], "bkt");
    assert!(backend["b2"].get("prefix").is_none());

    // azure/gs paths land in prefix instead of being dropped.
    let (backend, _) = backend_from_restic_repository("azure:cont:/some/path", "creds").unwrap();
    assert_eq!(backend["azure"]["container"], "cont");
    assert_eq!(backend["azure"]["prefix"], "some/path/");
    let (backend, _) = backend_from_restic_repository("gs:bkt:/p", "creds").unwrap();
    assert_eq!(backend["gcs"]["bucket"], "bkt");
    assert_eq!(backend["gcs"]["prefix"], "p/");

    let (backend, scheme) = backend_from_restic_repository("/mnt/repo", "creds").unwrap();
    assert_eq!(scheme, BackendScheme::Filesystem);
    assert_eq!(backend["filesystem"]["path"], "/mnt/repo");

    let err = backend_from_restic_repository("sftp:user@host:/x", "creds").unwrap_err();
    assert!(err.contains("not translatable"), "{err}");
    assert!(err.contains("by hand"), "{err}");
}

#[test]
fn cred_plans_use_kopias_env_names_not_restics() {
    // The kopiur mover reads kopia's env surface (B2_KEY_ID/B2_KEY,
    // AZURE_STORAGE_KEY, region/storageAccount as backend FIELDS) — NOT
    // restic's names. Carrying restic names verbatim produces inert vars.
    let b2 = cred_plan(BackendScheme::B2);
    assert!(b2.contains(&CredCarry::Env {
        from: "B2_ACCOUNT_ID",
        to: "B2_KEY_ID"
    }));
    assert!(b2.contains(&CredCarry::Env {
        from: "B2_ACCOUNT_KEY",
        to: "B2_KEY"
    }));
    let azure = cred_plan(BackendScheme::Azure);
    assert!(azure.contains(&CredCarry::Env {
        from: "AZURE_ACCOUNT_KEY",
        to: "AZURE_STORAGE_KEY"
    }));
    assert!(azure.contains(&CredCarry::BackendField {
        from: "AZURE_ACCOUNT_NAME",
        pointer: "/azure/storageAccount"
    }));
    let s3 = cred_plan(BackendScheme::S3);
    assert!(s3.contains(&CredCarry::BackendField {
        from: "AWS_DEFAULT_REGION",
        pointer: "/s3/region"
    }));
    assert!(s3.contains(&CredCarry::Env {
        from: "AWS_SESSION_TOKEN",
        to: "AWS_SESSION_TOKEN"
    }));
    // GCS: no carry (file PATH vs JSON CONTENT mismatch — caller notes it).
    assert!(cred_plan(BackendScheme::Gcs).is_empty());
}

#[test]
fn map_access_modes_refuses_non_canonical_values() {
    // kopiur's CRD schema is a closed enum: passing a bogus VolSync mode
    // through would only fail later, at `kubectl apply` — refuse it up front
    // as Unmappable (drives --strict) and omit accessModes entirely.
    let mut t = Translation::default();
    let mut pvc = serde_json::json!({ "name": "x" });
    map_access_modes(
        &mut t,
        &mut pvc,
        "spec.restic.accessModes",
        &["ReadWriteOnce".into(), "ReadWriteOnze".into()],
    );
    assert!(pvc.get("accessModes").is_none(), "{pvc}");
    assert!(t.has_unmappable);
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.restic.accessModes")
        .expect("a note for the refused field");
    let rendered = serde_json::to_string(note).unwrap();
    assert!(rendered.contains("ReadWriteOnze"), "{rendered}");
    assert!(rendered.contains("ReadWriteOncePod"), "{rendered}");

    // A canonical list passes straight through.
    let mut t = Translation::default();
    map_access_modes(
        &mut t,
        &mut pvc,
        "spec.restic.accessModes",
        &["ReadOnlyMany".into()],
    );
    assert_eq!(pvc["accessModes"], serde_json::json!(["ReadOnlyMany"]));
    assert!(!t.has_unmappable);
}

// --- mover-shared mapping (WI-48): restic and fork-kopia agree -------------

/// The notes as `(field, disposition)` pairs, with the mover prefix
/// normalized to `spec.X.` so the two movers compare directly.
fn normalized_notes(t: &Translation, prefix: &str) -> Vec<(String, Disposition)> {
    t.notes
        .iter()
        .map(|n| (n.field.replace(prefix, "spec.X."), n.disposition.clone()))
        .collect()
}

/// A SnapshotPolicy spec minus the fields only one mover sets (identity and
/// the source list carry the fork's identity pin).
fn shared_policy_spec(t: &Translation) -> serde_json::Value {
    let mut spec = t.objects[0]["spec"].clone();
    let m = spec.as_object_mut().unwrap();
    m.remove("identity");
    m.remove("sources");
    spec
}

#[test]
fn translate_source_shared_mappings_match_across_movers() {
    let triggers = [
        serde_json::json!({ "schedule": "0 3 * * *" }),
        serde_json::json!({ "manual": "once" }),
        serde_json::Value::Null,
    ];
    for copy_method in [None, Some("Clone"), Some("bogus")] {
        for trigger in &triggers {
            let mut knobs = serde_json::json!({
                "repository": "vs-secret",
                "volumeSnapshotClassName": "csi-snap",
                "moverResources": { "limits": { "memory": "1Gi" } },
                "moverSecurityContext": { "runAsUser": 1000 },
                "moverServiceAccount": "custom-sa",
                "customCA": { "secretName": "ca" },
                "storageClassName": "fast",
                "accessModes": ["ReadWriteOnce"],
                "cacheAccessModes": ["ReadWriteOnce"],
            });
            if let Some(m) = copy_method {
                knobs["copyMethod"] = serde_json::json!(m);
            }
            let counts = serde_json::json!({ "hourly": 6, "daily": 7, "yearly": 1 });
            let mut restic = knobs.clone();
            restic["retain"] = counts.clone();
            restic["retain"]["last"] = serde_json::json!(3);
            restic["retain"]["within"] = serde_json::json!("3d");
            let mut kopia = knobs;
            kopia["retain"] = counts;
            kopia["retain"]["latest"] = serde_json::json!(3);
            let mut rs = serde_json::json!({ "sourcePVC": "data", "restic": restic });
            let mut ks = serde_json::json!({ "sourcePVC": "data", "kopia": kopia });
            if !trigger.is_null() {
                rs["trigger"] = trigger.clone();
                ks["trigger"] = trigger.clone();
            }
            let r = translate_source("app", "media", &source_spec(rs), &repo_ref()).unwrap();
            let k = crate::kopia::translate_source("app", "media", &source_spec(ks), &repo_ref())
                .unwrap();

            let ctx = format!("copyMethod={copy_method:?} trigger={trigger}");
            assert_eq!(shared_policy_spec(&r), shared_policy_spec(&k), "{ctx}");
            assert_eq!(r.objects.len(), k.objects.len(), "{ctx}");
            assert_eq!(r.objects.get(1), k.objects.get(1), "schedule; {ctx}");
            assert_eq!(r.has_unmappable, k.has_unmappable, "{ctx}");

            // Notes differ only by prefix, restic's `last` key (the fork's is
            // `latest`; both are keepLatest), restic's `within` and the fork's
            // identity-continuity line.
            let rn: Vec<_> = normalized_notes(&r, "spec.restic.")
                .into_iter()
                .filter(|(f, _)| f != "spec.X.retain.within")
                .map(|(f, d)| (f.replace("retain.last", "retain.latest"), d))
                .collect();
            let kn: Vec<_> = normalized_notes(&k, "spec.kopia.")
                .into_iter()
                .filter(|(f, _)| f != "(fork snapshot identity)")
                .collect();
            assert_eq!(rn, kn, "{ctx}");
        }
    }
    // MISC-2 verdict: the restic customCA note names the ConfigMap too.
    let spec = source_spec(serde_json::json!({
        "sourcePVC": "data",
        "restic": { "repository": "s", "customCA": { "secretName": "ca" } }
    }));
    let t = translate_source("app", "media", &spec, &repo_ref()).unwrap();
    let note = t
        .notes
        .iter()
        .find(|n| n.field == "spec.restic.customCA")
        .expect("customCA note");
    match &note.disposition {
        Disposition::Unmappable { reason } => assert!(reason.contains("(S3; a ConfigMap)")),
        other => panic!("customCA must be Unmappable, got {other:?}"),
    }
}

#[test]
fn restore_target_same_for_both_movers() {
    let cases = [
        // destinationPVC wins; every provisioning knob is Ignored.
        serde_json::json!({
            "destinationPVC": "existing", "capacity": "5Gi",
            "accessModes": ["ReadWriteOnce"], "storageClassName": "fast"
        }),
        // A new PVC from capacity + modes + class.
        serde_json::json!({
            "capacity": "5Gi", "accessModes": ["ReadWriteMany"], "storageClassName": "fast",
            "restoreAsOf": "2026-01-01T00:00:00Z", "previous": 2
        }),
        // A bogus access mode is refused the same way.
        serde_json::json!({ "capacity": "5Gi", "accessModes": ["Nope"] }),
    ];
    for knobs in cases {
        let rd: ReplicationDestinationSpec =
            serde_json::from_value(serde_json::json!({ "restic": knobs.clone() })).unwrap();
        let kd: ReplicationDestinationSpec =
            serde_json::from_value(serde_json::json!({ "kopia": knobs.clone() })).unwrap();
        let r = translate_destination("app", "media", &rd, "app").unwrap();
        let k =
            crate::kopia::translate_destination("app", "media", &kd, &repo_ref(), "app").unwrap();
        let (rs, ks) = (&r.objects[0]["spec"], &k.objects[0]["spec"]);
        assert_eq!(rs["target"], ks["target"], "{knobs}");
        assert_eq!(rs["source"], ks["source"], "{knobs}");
        assert_eq!(
            normalized_notes(&r, "spec.restic."),
            normalized_notes(&k, "spec.kopia."),
            "{knobs}"
        );
    }
    // Neither destinationPVC nor capacity: the same error from both.
    let rd: ReplicationDestinationSpec =
        serde_json::from_value(serde_json::json!({ "restic": {} })).unwrap();
    let kd: ReplicationDestinationSpec =
        serde_json::from_value(serde_json::json!({ "kopia": {} })).unwrap();
    let re = translate_destination("app", "media", &rd, "app").unwrap_err();
    let ke =
        crate::kopia::translate_destination("app", "media", &kd, &repo_ref(), "app").unwrap_err();
    assert_eq!(re, ke);
    assert!(re.contains("neither destinationPVC nor capacity"), "{re}");
}

#[test]
fn prefixify_normalizes_slashes() {
    assert_eq!(prefixify("/a/b/"), Some("a/b/".to_string()));
    assert_eq!(prefixify("a/b"), Some("a/b/".to_string()));
    assert_eq!(prefixify("/"), None);
    assert_eq!(prefixify(""), None);
    assert_eq!(
        split_bucket_path("bkt/p/q/"),
        ("bkt".to_string(), Some("p/q/".to_string()))
    );
    assert_eq!(split_bucket_path("bkt/"), ("bkt".to_string(), None));
    assert_eq!(split_bucket_path("bkt"), ("bkt".to_string(), None));
}

#[test]
fn map_copy_method_pins_an_explicit_value() {
    for (raw, want, unmappable) in [
        (Some("Snapshot"), "Snapshot", false),
        (Some("Clone"), "Clone", false),
        (Some("Direct"), "Direct", false),
        (Some("None"), "Direct", false),
        (None, "Direct", false),
        (Some("bogus"), "Direct", true),
    ] {
        let mut t = Translation::default();
        assert_eq!(map_copy_method(&mut t, "spec.p", raw), want, "{raw:?}");
        assert_eq!(t.has_unmappable, unmappable, "{raw:?}");
        assert_eq!(t.notes.len(), 1, "exactly one note for {raw:?}");
        assert!(t.notes[0].field.starts_with("spec.p.copyMethod"));
    }
}
