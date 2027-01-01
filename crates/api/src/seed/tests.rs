use super::*;
use crate::common::RepositoryKind;
use crate::testutil::from_yaml;

#[test]
fn blob_source_parses_under_its_wire_key() {
    // Externally tagged: `from.backend` selects blob mode. Parsed the way
    // the cluster does (YAML -> JSON value -> typed).
    let seed: SeedSpec = from_yaml(
        r#"
from:
  backend:
    s3:
      bucket: offsite-mirror
      prefix: kopiur/
sync:
  parallel: 8
  maxDownloadSpeedBytesPerSecond: 20000000
allowEmptySource: false
failurePolicy:
  activeDeadlineSeconds: 43200
"#,
    );
    assert_eq!(seed.from.mode(), SeedMode::Blob);
    assert_eq!(seed.from.describe(), "S3");
    match seed_backend(&seed) {
        Some(DirectBackend::S3(s3)) => assert_eq!(s3.bucket, "offsite-mirror"),
        other => panic!("expected an s3 seed backend, got {other:?}"),
    }
    assert!(seed_repository_ref(&seed).is_none());
    assert_eq!(seed.sync.and_then(|s| s.parallel), Some(8));
    // An explicit failurePolicy wins over the 24h seed default.
    assert_eq!(seed_active_deadline_seconds(&seed), 43_200);
    // Round-trip through the wire shape.
    let json = serde_json::to_value(&seed.from).expect("serialize");
    assert!(
        json.get("backend").is_some(),
        "wire key must be `backend`: {json}"
    );
}

#[test]
fn migrate_source_parses_under_its_wire_key() {
    let seed: SeedSpec = from_yaml(
        r#"
from:
  repository:
    kind: ClusterRepository
    name: offsite
migrate:
  parallel: 4
  latestOnly: true
  policies: copy
credentialProjection:
  enabled: true
"#,
    );
    assert_eq!(seed.from.mode(), SeedMode::Migrate);
    assert_eq!(seed.from.describe(), "ClusterRepository/offsite");
    let r = seed_repository_ref(&seed).expect("migrate mode carries a repository ref");
    assert_eq!(r.kind, RepositoryKind::ClusterRepository);
    assert_eq!(r.name, "offsite");
    assert!(seed_backend(&seed).is_none());
    let m = seed.migrate.expect("migrate options");
    assert_eq!(m.parallel, Some(4));
    assert!(m.latest_only);
    assert_eq!(m.policies, PolicyCopyMode::Copy);
    assert!(seed.credential_projection.expect("projection").enabled);
    let json = serde_json::to_value(&seed.from).expect("serialize");
    assert!(
        json.get("repository").is_some(),
        "wire key must be `repository`: {json}"
    );
}

#[test]
fn migrate_throttle_parses_per_side_and_round_trips() {
    // Two repositories, two kopia connections, two independent caps — so
    // the wire shape has to keep them apart. Parsed the cluster's way
    // (YAML -> JSON value -> typed), which is also what proves the
    // camelCase knob names survive.
    let seed: SeedSpec = from_yaml(
        r#"
from:
  repository:
    name: offsite
migrate:
  parallel: 4
  throttle:
    source:
      downloadBytesPerSecond: 20000000
      readOpsPerSecond: 500
    destination:
      uploadBytesPerSecond: 10000000
"#,
    );
    let throttle = seed
        .migrate
        .as_ref()
        .and_then(|m| m.throttle.as_ref())
        .expect("per-side migrate throttle");
    let source = throttle.source.as_ref().expect("source side");
    assert_eq!(source.download_bytes_per_second, Some(20_000_000));
    assert_eq!(source.read_ops_per_second, Some(500));
    assert_eq!(
        source.upload_bytes_per_second, None,
        "an unset knob stays unset rather than defaulting to a cap"
    );
    let destination = throttle.destination.as_ref().expect("destination side");
    assert_eq!(destination.upload_bytes_per_second, Some(10_000_000));
    assert_eq!(
        destination.download_bytes_per_second, None,
        "the SOURCE side's knobs must not leak into the destination"
    );

    let json = serde_json::to_value(&seed).expect("serialize");
    assert_eq!(
        json.pointer("/migrate/throttle/source/downloadBytesPerSecond"),
        Some(&serde_json::json!(20_000_000)),
        "{json}"
    );
    assert_eq!(
        json.pointer("/migrate/throttle/destination/uploadBytesPerSecond"),
        Some(&serde_json::json!(10_000_000)),
        "{json}"
    );
    let reparsed: SeedSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(seed, reparsed);

    // Absent on a migrate seed that does not cap anything: the common case
    // must not grow a key (and must not show up in a GitOps diff).
    let plain: SeedSpec = from_yaml(
        r#"
from:
  repository:
    name: offsite
migrate:
  parallel: 2
"#,
    );
    assert!(plain.migrate.expect("migrate options").throttle.is_none());
}

#[test]
fn unknown_source_variant_is_rejected() {
    // An externally-tagged enum must refuse a key it does not know rather
    // than silently defaulting to one of the two real modes.
    let v: serde_json::Value = serde_saphyr::from_str("mirror:\n  name: offsite\n").unwrap();
    let err = serde_json::from_value::<SeedSource>(v).expect_err("unknown variant must fail");
    assert!(
        err.to_string().contains("unknown variant"),
        "unexpected error: {err}"
    );
}

#[test]
fn migrate_policies_default_to_none() {
    // kopia's own migrate default IMPORTS the source policies; kopiur's must
    // not, or a seeded repository inherits kopia-side retention that fights
    // the CR-driven timeline.
    let seed: SeedSpec = from_yaml(
        r#"
from:
  repository:
    name: offsite
migrate:
  parallel: 2
"#,
    );
    assert_eq!(
        seed.migrate.expect("migrate options").policies,
        PolicyCopyMode::None
    );
}

#[test]
fn optional_blocks_are_elided_when_absent() {
    // `#[serde(skip_serializing_if)]` keeps a minimal spec minimal on the
    // wire (and out of GitOps diffs).
    let seed = seed_of(from_yaml::<SeedSource>("repository:\n  name: offsite\n"));
    let json = serde_json::to_value(&seed).expect("serialize");
    let obj = json.as_object().expect("object");
    assert_eq!(obj.keys().collect::<Vec<_>>(), vec!["from"], "{json}");
}

#[test]
fn seed_is_armed_only_before_the_first_unique_id() {
    let seed = seed_of(from_yaml::<SeedSource>("repository:\n  name: offsite\n"));
    assert!(seed_armed(Some(&seed), None));
    assert!(
        seed_armed(Some(&seed), Some("")),
        "an empty pin is not a pin"
    );
    assert!(!seed_armed(Some(&seed), Some("abc123")));
    assert!(!seed_armed(None, None));
}

#[test]
fn seed_mode_labels_are_stable() {
    // Metrics label values and the status enum share one vocabulary.
    assert_eq!(SeedMode::Blob.as_str(), "blob");
    assert_eq!(SeedMode::Migrate.as_str(), "migrate");
    assert_eq!(
        serde_json::to_value(SeedMode::Migrate).unwrap(),
        serde_json::json!("migrate")
    );
}

#[test]
fn seed_status_round_trips() {
    let status: SeedStatus = from_yaml(
        r#"
seededAt: "2026-08-17T04:05:06Z"
mode: migrate
source: ClusterRepository/offsite
snapshotCount: 412
snapshotsCopied: 412
"#,
    );
    assert_eq!(status.mode, Some(SeedMode::Migrate));
    assert_eq!(status.snapshots_copied, Some(412));
    let reparsed: SeedStatus =
        serde_json::from_value(serde_json::to_value(&status).unwrap()).unwrap();
    assert_eq!(status, reparsed);
    // The marker is optional on the wire and elided when unset, so an
    // upgrade over a status written before #380 decodes cleanly.
    assert_eq!(status.started_at, None);
    assert!(
        !serde_json::to_value(&status)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("startedAt")
    );
}

#[test]
fn resume_is_decided_by_the_attempt_marker_and_nothing_else() {
    // The full matrix the controller depends on. `armed` alone never
    // resumes — that is the ADOPTION case (a backend somebody else
    // initialized, with `spec.seed` standing in the manifest), and it must
    // keep the no-clobber AlreadyInitialized path.
    let marker = |started: Option<&str>, seeded: Option<&str>| SeedStatus {
        started_at: started.map(str::to_string),
        seeded_at: seeded.map(str::to_string),
        ..SeedStatus::default()
    };
    // (armed, status) -> resume
    let cases: &[(bool, Option<SeedStatus>, bool, &str)] = &[
        (true, None, false, "fresh seed: no status at all"),
        (
            true,
            Some(marker(None, None)),
            false,
            "fresh seed: status exists but no attempt was recorded",
        ),
        (
            true,
            Some(marker(Some(""), None)),
            false,
            "an empty marker is not a marker",
        ),
        (
            true,
            Some(marker(Some("2026-01-01T00:00:00Z"), None)),
            true,
            "retry after a recorded attempt: RESUME",
        ),
        (
            true,
            Some(marker(
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T01:00:00Z"),
            )),
            false,
            "already seeded: nothing to resume",
        ),
        (
            false,
            Some(marker(Some("2026-01-01T00:00:00Z"), None)),
            false,
            "not armed (uniqueId pinned): never resume",
        ),
        (
            true,
            Some(marker(None, Some("2026-01-01T01:00:00Z"))),
            false,
            "seeded without a marker (impossible, but must not resume)",
        ),
    ];
    for (armed, status, expected, why) in cases {
        assert_eq!(
            seed_resume(*armed, status.as_ref()),
            *expected,
            "seed_resume({armed}, {status:?}): {why}"
        );
    }
}

fn seed_of(from: SeedSource) -> SeedSpec {
    SeedSpec {
        from,
        sync: None,
        migrate: None,
        allow_empty_source: false,
        failure_policy: None,
        credential_projection: None,
    }
}

/// A kopia server owns its storage, so a mirror cannot be read out of one.
#[test]
fn the_seed_backend_schema_has_no_kopia_server() {
    use kube::core::CustomResourceExt;
    for crd in [crate::Repository::crd(), crate::ClusterRepository::crd()] {
        let crd = serde_json::to_value(crd).unwrap();
        let backend = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
            ["properties"]["seed"]["properties"]["from"]["properties"]["backend"]["properties"];
        let mut keys: Vec<_> = backend.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "azure",
                "b2",
                "filesystem",
                "gcs",
                "gdrive",
                "rclone",
                "s3",
                "sftp",
                "webDav"
            ]
        );
    }
}
