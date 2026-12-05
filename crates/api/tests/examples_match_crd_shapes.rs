//! Validates that every `deploy/examples/*.yaml` manifest deserializes into the
//! real kopiur CRD types. This is the offline equivalent of `kubectl apply
//! --dry-run` against the CRD OpenAPI schemas: if an example uses a wrong field
//! shape (e.g. an internally-tagged `backend: { kind: S3 }`, or `PVCName` instead
//! of the enum `PvcName`), deserialization into the typed struct fails and this
//! test catches it — without ever touching a cluster.
//!
//! Each document is routed by `apiVersion`/`kind`; `kopiur.home-operations.com/v1alpha1` docs have
//! their `.spec` deserialized into the corresponding `*Spec` type via the same
//! YAML -> serde_json::Value -> typed path the cluster uses (see
//! `crates/api/src/lib.rs::testutil` for why YAML-direct is wrong here).

use kopiur_api::{
    ClusterRepositorySpec, MaintenanceSpec, RepositoryReplicationSpec, RepositorySpec, RestoreSpec,
    SnapshotPolicySpec, SnapshotReplicationSpec, SnapshotScheduleSpec, SnapshotSpec,
};
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};

fn examples_dir() -> PathBuf {
    // CARGO_MANIFEST_DIR = crates/api ; examples live at ../../deploy/examples.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/examples")
        .canonicalize()
        .expect("deploy/examples must exist")
}

/// `*.yaml` files directly in `dir` (non-recursive), sorted.
fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("read examples dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "yaml").unwrap_or(false))
        .collect();
    files.sort();
    files
}

/// Deserialize the `.spec` of a kopiur.home-operations.com document into a typed spec, asserting it
/// matches the real CRD field surface.
fn check_spec<T: DeserializeOwned>(kind: &str, doc: &serde_json::Value, file: &str) -> T {
    let spec = doc
        .get("spec")
        .unwrap_or_else(|| panic!("{file}: {kind} has no spec"));
    let typed: Result<T, _> = serde_json::from_value(spec.clone());
    typed.unwrap_or_else(|e| panic!("{file}: {kind}.spec does not match CRD type: {e}"))
}

/// Typed AND admissible: every mover cache block in an example passes the webhook's
/// cache rules (#613) — the shape/percent/size checks and the admission-only bound
/// on `*CacheSizeMb`. An example teaching budgets that overflow their volume is the
/// exact misconfiguration #613 is about.
fn check_spec_and_cache<T: DeserializeOwned + kopiur_api::validate::CacheBlocks>(
    kind: &str,
    doc: &serde_json::Value,
    file: &str,
) {
    let typed: T = check_spec(kind, doc, file);
    for (field, cache) in typed.cache_blocks() {
        if let Some(c) = cache {
            kopiur_api::common::validate_cache_shape(c, field)
                .unwrap_or_else(|e| panic!("{file}: {kind} {field} is not admissible: {e}"));
        }
    }
    let errs = kopiur_api::validate::validate_cache_legacy_budgets_for(&typed, None);
    assert!(
        errs.is_empty(),
        "{file}: {kind} cache budgets refused: {errs:?}"
    );
}

#[test]
fn all_examples_match_crd_field_shapes() {
    let dir = examples_dir();
    // The numbered tutorial ladder (flat) plus the per-backend reference set
    // under `backends/` — both must deserialize into the real CRD types.
    let ladder = yaml_files(&dir);
    let backends = yaml_files(&dir.join("backends"));
    // The problem-driven scenario bundles. They are apply-ready manifests users
    // copy verbatim in a recovery, so a wrong field shape here is worse than in
    // the ladder, not better.
    let scenarios = yaml_files(&dir.join("scenarios"));
    // Floors, not exact counts — all three sets grow as examples/variants are
    // added, and every file found below is validated regardless. The point is to
    // catch an empty/missing dir, not to pin a number.
    assert!(
        ladder.len() >= 9,
        "expected >=9 numbered example files, found {ladder:?}"
    );
    assert!(
        backends.len() >= 8,
        "expected >=8 per-backend example files (one per backend kind), found {backends:?}"
    );
    assert!(
        scenarios.len() >= 10,
        "expected >=10 scenario bundles (one per docs scenarios page), found {scenarios:?}"
    );
    let files: Vec<PathBuf> = ladder
        .into_iter()
        .chain(backends)
        .chain(scenarios)
        .collect();

    let mut kopia_docs = 0usize;
    for path in &files {
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        let content = std::fs::read_to_string(path).expect("read example");
        // Split the multi-doc stream on `---`, each doc straight into a
        // serde_json::Value (the cluster path).
        let docs: Vec<serde_json::Value> =
            serde_saphyr::from_multiple(&content).expect("yaml docs");
        for json in docs {
            if json.is_null() {
                continue;
            }
            let api = json
                .get("apiVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let kind = json.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if api != "kopiur.home-operations.com/v1alpha1" {
                // Secrets / PVCs are core types; not our concern here.
                continue;
            }
            kopia_docs += 1;
            match kind {
                "Repository" => check_spec_and_cache::<RepositorySpec>(kind, &json, &file),
                "ClusterRepository" => {
                    check_spec_and_cache::<ClusterRepositorySpec>(kind, &json, &file)
                }
                "SnapshotPolicy" => check_spec_and_cache::<SnapshotPolicySpec>(kind, &json, &file),
                "Snapshot" => check_spec_and_cache::<SnapshotSpec>(kind, &json, &file),
                "SnapshotSchedule" => {
                    check_spec::<SnapshotScheduleSpec>(kind, &json, &file);
                }
                "Restore" => check_spec_and_cache::<RestoreSpec>(kind, &json, &file),
                "Maintenance" => check_spec_and_cache::<MaintenanceSpec>(kind, &json, &file),
                "RepositoryReplication" => {
                    check_spec_and_cache::<RepositoryReplicationSpec>(kind, &json, &file)
                }
                "SnapshotReplication" => {
                    check_spec_and_cache::<SnapshotReplicationSpec>(kind, &json, &file)
                }
                other => panic!("{file}: unexpected kopiur.home-operations.com kind {other}"),
            }
        }
    }
    // Sanity: across the ladder + per-backend files we should have validated a
    // healthy number of CRs (8 backend Repositories alone clear this).
    assert!(
        kopia_docs >= 20,
        "expected to validate >=20 kopiur.home-operations.com docs, got {kopia_docs}"
    );
}

/// The new #254/#258 examples do not merely PARSE — their optional keys survive the
/// round trip.
///
/// kopiur's API types deliberately do not set `deny_unknown_fields`, so a misspelled
/// optional key (`advanceOnSizeMB` where the field is `advanceOnSizeMiB`) deserializes
/// perfectly and is silently DROPPED. Every other check in this file would stay green
/// while the example documented a field that does nothing. Re-serializing and looking for
/// the value is the only way to catch that.
#[test]
fn new_optional_example_keys_survive_the_round_trip() {
    let dir = examples_dir();
    let rt = |file: &str, kind: &str| -> serde_json::Value {
        let text = std::fs::read_to_string(dir.join(file)).unwrap();
        for doc in text.split("\n---") {
            let Ok(v) = serde_saphyr::from_str::<serde_json::Value>(doc) else {
                continue;
            };
            if v.get("kind").and_then(|k| k.as_str()) != Some(kind) {
                continue;
            }
            let spec = v.get("spec").expect("doc has a spec").clone();
            return match kind {
                "SnapshotPolicy" => serde_json::to_value(
                    serde_json::from_value::<SnapshotPolicySpec>(spec).unwrap(),
                )
                .unwrap(),
                "Repository" => {
                    serde_json::to_value(serde_json::from_value::<RepositorySpec>(spec).unwrap())
                        .unwrap()
                }
                other => panic!("unhandled kind {other}"),
            };
        }
        panic!("{file}: no {kind} document");
    };

    // #254: readOnly must round-trip as false, not vanish.
    let p = rt("31-source-fsgroup-normalize.yaml", "SnapshotPolicy");
    assert_eq!(
        p["sources"][0]["readOnly"],
        serde_json::json!(false),
        "sources[].readOnly must survive: {p}"
    );
    let p = rt("32-source-writable-direct.yaml", "SnapshotPolicy");
    assert_eq!(p["sources"][0]["readOnly"], serde_json::json!(false));
    assert_eq!(
        p["sources"][0]["acknowledgeLiveMutation"],
        serde_json::json!(true),
        "the acknowledgement must survive, or the example documents a no-op: {p}"
    );

    // #258: the epoch block must survive.
    let r = rt("33-repository-epoch-parameters.yaml", "Repository");
    assert_eq!(
        r["parameters"]["epoch"]["minDuration"],
        serde_json::json!("6h"),
        "spec.parameters.epoch.minDuration must survive: {r}"
    );
}

/// Example 47 (#689 partial in-place restore) documents a selection that
/// survives the round trip AND passes the shared admission validator — a
/// misspelled `selection`/`paths` key would deserialize, drop silently, and turn
/// the documented one-file restore into a FULL in-place restore of a live PVC.
#[test]
fn the_partial_restore_example_keeps_its_selection_and_admits() {
    let text = std::fs::read_to_string(examples_dir().join("47-restore-partial-in-place.yaml"))
        .expect("read example 47");
    let docs: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text).expect("yaml docs");
    let restore = docs
        .iter()
        .find(|d| d.get("kind").and_then(|k| k.as_str()) == Some("Restore"))
        .expect("example 47 has a Restore");
    let spec: RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("RestoreSpec shape");
    let selection = spec
        .selection
        .as_ref()
        .expect("spec.selection must survive");
    assert_eq!(selection.paths, vec!["docs/report.odt", "music/album"]);
    assert_eq!(spec.target.kind_str(), "PvcRef", "the example is IN PLACE");
    assert_eq!(kopiur_api::validate::validate_restore(&spec), Ok(()));
}

/// Example 51 (#832) documents per-recipe placement for a restore into an
/// unbound `WaitForFirstConsumer` claim: the placement must survive the round
/// trip (a misspelled `nodeSelector` would drop silently and provision the
/// node-local volume on whatever node the mover happened to get — permanently)
/// AND pass the shared admission validator.
#[test]
fn the_unbound_wffc_restore_example_keeps_its_placement_and_admits() {
    let text =
        std::fs::read_to_string(examples_dir().join("51-restore-unbound-wffc-placement.yaml"))
            .expect("read example 51");
    let docs: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text).expect("yaml docs");
    let restore = docs
        .iter()
        .find(|d| d.get("kind").and_then(|k| k.as_str()) == Some("Restore"))
        .expect("example 51 has a Restore");
    let spec: RestoreSpec =
        serde_json::from_value(restore["spec"].clone()).expect("RestoreSpec shape");
    let mover = spec.mover.as_ref().expect("spec.mover must survive");
    assert_eq!(
        mover
            .node_selector
            .as_ref()
            .and_then(|s| s.get("kubernetes.io/hostname"))
            .map(String::as_str),
        Some("node-a")
    );
    assert_eq!(mover.tolerations.as_ref().map(Vec::len), Some(1));
    assert_eq!(spec.target.kind_str(), "PvcRef");
    assert_eq!(kopiur_api::validate::validate_restore(&spec), Ok(()));
}

/// Example 48 (#708) documents `upload.forceHashPercent: 100` and an unmodeled
/// `kopiaArgs.snapshotCreate` flag: both must survive the round trip (a
/// misspelled key would drop silently and leave the database backed up stale)
/// AND pass the shared validator plus the admission-only extraArgs check.
#[test]
fn the_force_hash_example_keeps_its_knobs_and_admits() {
    let text = std::fs::read_to_string(examples_dir().join("48-force-hash-in-place-writers.yaml"))
        .expect("read example 48");
    let docs: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text).expect("yaml docs");
    let policy = docs
        .iter()
        .find(|d| d.get("kind").and_then(|k| k.as_str()) == Some("SnapshotPolicy"))
        .expect("example 48 has a SnapshotPolicy");
    let spec: kopiur_api::SnapshotPolicySpec =
        serde_json::from_value(policy["spec"].clone()).expect("SnapshotPolicySpec shape");
    assert_eq!(
        spec.upload.as_ref().and_then(|u| u.force_hash_percent),
        Some(100),
        "upload.forceHashPercent must survive"
    );
    assert_eq!(
        spec.kopia_args.as_ref().map(|k| k.snapshot_create.clone()),
        Some(vec!["--log-level=debug".to_string()])
    );
    let errs = kopiur_api::validate::validate_backup_config(&spec);
    assert!(errs.is_empty(), "example 48 must admit: {errs:?}");
    assert!(kopiur_api::validate::validate_legacy_extra_args(&spec, None).is_empty());
}

/// Every `Repository` document in `file`, round-tripped through `RepositorySpec`.
///
/// The scenario bundles deliberately carry several same-named `Repository`
/// documents (one per cluster / per variant), so a "first document of this kind"
/// lookup cannot reach them all.
fn round_tripped_repositories(file: &str) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(examples_dir().join(file)).expect("read example");
    let mut out = Vec::new();
    let docs: Vec<serde_json::Value> = serde_saphyr::from_multiple(&text).expect("yaml docs");
    for v in docs {
        if v.get("kind").and_then(|k| k.as_str()) != Some("Repository") {
            continue;
        }
        let spec = v.get("spec").expect("Repository has a spec").clone();
        let typed: RepositorySpec = serde_json::from_value(spec)
            .unwrap_or_else(|e| panic!("{file}: Repository.spec does not match CRD type: {e}"));
        out.push(serde_json::to_value(typed).expect("spec -> json"));
    }
    assert!(!out.is_empty(), "{file}: no Repository document");
    out
}

/// #380: the `spec.seed` examples must document fields that actually EXIST.
///
/// `spec.seed` is the one block whose misspelling is invisible until a disaster:
/// kopiur's API types do not set `deny_unknown_fields`, so `seed: {frm: ...}`
/// parses fine and is silently dropped — the repository then bootstraps EMPTY
/// and reports itself `Ready`, which is the exact failure #380 exists to
/// prevent. Re-serializing and looking for each documented key is the only check
/// that catches that.
#[test]
fn the_seed_examples_document_keys_that_survive_the_round_trip() {
    // 41 — blob mode: a bare mirror backend plus its blob-only tuning.
    let blob = round_tripped_repositories("41-repository-seed-from-backend.yaml");
    assert_eq!(blob.len(), 1, "example 41 should hold one Repository");
    let seed = &blob[0]["seed"];
    assert_eq!(
        seed["from"]["backend"]["s3"]["bucket"],
        serde_json::json!("offsite-mirror"),
        "seed.from.backend must survive under its externally-tagged wire key: {seed}"
    );
    assert_eq!(
        seed["sync"]["parallel"],
        serde_json::json!(8),
        "seed.sync.parallel must survive (blob-mode tuning): {seed}"
    );
    assert_eq!(
        seed["failurePolicy"]["activeDeadlineSeconds"],
        serde_json::json!(86_400),
        "seed.failurePolicy must survive: {seed}"
    );
    assert!(
        seed["migrate"].is_null(),
        "a blob seed must not carry migrate tuning (admission refuses it): {seed}"
    );

    // 42 — migrate mode: a repository reference plus its migrate-only tuning.
    let migrate = round_tripped_repositories("42-repository-seed-from-repository.yaml");
    assert_eq!(migrate.len(), 1, "example 42 should hold one Repository");
    let seed = &migrate[0]["seed"];
    assert_eq!(
        seed["from"]["repository"]["kind"],
        serde_json::json!("ClusterRepository"),
        "seed.from.repository must survive under its externally-tagged wire key: {seed}"
    );
    assert_eq!(
        seed["migrate"]["parallel"],
        serde_json::json!(4),
        "seed.migrate.parallel must survive: {seed}"
    );
    assert_eq!(
        seed["migrate"]["policies"],
        serde_json::json!("none"),
        "seed.migrate.policies must survive as the documented `none` default: {seed}"
    );
    assert_eq!(
        seed["credentialProjection"]["enabled"],
        serde_json::json!(true),
        "seed.credentialProjection must survive, or the example documents a no-op: {seed}"
    );
    assert!(
        seed["sync"].is_null(),
        "a migrate seed must not carry blob tuning (admission refuses it): {seed}"
    );

    // The DR scenario bundle carries BOTH variants, same name, one per cluster
    // shape — plus the pre-disaster primary, which must carry no seed at all.
    let dr = round_tripped_repositories("scenarios/10-dr-seed-from-replica.yaml");
    let seeds: Vec<&serde_json::Value> = dr
        .iter()
        .map(|r| &r["seed"])
        .filter(|s| !s.is_null())
        .collect();
    assert_eq!(
        seeds.len(),
        2,
        "the DR bundle documents exactly two seed variants (blob + migrate): {dr:?}"
    );
    assert_eq!(
        seeds
            .iter()
            .filter(|s| !s["from"]["backend"].is_null())
            .count(),
        1,
        "exactly one variant seeds from a mirror BACKEND: {seeds:?}"
    );
    assert_eq!(
        seeds
            .iter()
            .filter(|s| !s["from"]["repository"].is_null())
            .count(),
        1,
        "exactly one variant seeds from a repository CR: {seeds:?}"
    );
}
