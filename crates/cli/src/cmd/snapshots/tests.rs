use super::*;
use chrono::TimeZone;

/// Parse a manifest the way the cluster does (YAML → JSON value → typed),
/// matching the api crate's testutil convention.
fn from_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> T {
    let value: serde_json::Value = serde_saphyr::from_str(yaml).expect("yaml -> json value");
    serde_json::from_value(value).expect("json value -> typed")
}

const SUCCEEDED_SNAPSHOT: &str = r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-20260611
  namespace: media
  creationTimestamp: "2026-06-11T03:00:00Z"
  labels:
    kopiur.home-operations.com/origin: scheduled
    kopiur.home-operations.com/config: nightly
spec:
  policyRef:
    name: nightly
  deletionPolicy: Delete
status:
  phase: Succeeded
  origin: scheduled
  snapshot:
    kopiaSnapshotID: a1b2c3d4e5f6
    identity:
      username: nightly
      hostname: media
      sourcePath: /pvc/data
  timing:
    startTime: "2026-06-11T03:00:12Z"
    endTime: "2026-06-11T03:05:12Z"
    durationSeconds: 300
  stats:
    sizeBytes: 5368709120
    filesNew: 10
    filesModified: 5
    filesUnchanged: 985
  resolved:
    repository:
      kind: Repository
      name: nas
"#;

#[test]
fn row_renders_the_succeeded_snapshot() {
    let snap: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, false, false, &Default::default());
    assert_eq!(
        cells,
        vec![
            "nightly-20260611",
            "nightly",
            "scheduled",
            "Succeeded",
            "a1b2c3d4e5f6",
            "5.0 GiB",
            "1000",
            "2026-06-11T03:00:12Z",
            "9h",
        ]
    );
}

#[test]
fn wide_row_appends_identity_deletion_policy_pin_recorded_and_description() {
    let snap: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, true, true, &Default::default());
    // -A inserts NAMESPACE after NAME.
    assert_eq!(cells[1], "media");
    let tail = &cells[cells.len() - 6..];
    // Nothing recorded / no description / not replicated → placeholder cells.
    assert_eq!(
        tail,
        ["nightly@media:/pvc/data", "delete", "-", "-", "-", "-"]
    );
    assert_eq!(headers(true, true).len(), cells.len());
}

#[test]
fn wide_row_renders_recorded_identity_and_description() {
    let mut snap: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let status = snap.status.as_mut().unwrap();
    status.recorded = serde_json::from_value(serde_json::json!({
        "schema": 1, "src": "explicit", "uid": 3001, "fsGroup": 65532
    }))
    .unwrap();
    status.snapshot.as_mut().unwrap().description =
        Some("pre-upgrade snapshot with a description far past the forty character cap".into());
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, false, true, &Default::default());
    let tail = &cells[cells.len() - 3..];
    // uid recorded, gid image-determined → `3001:-`; description truncated
    // with an ellipsis (the full value stays available via -o yaml).
    assert_eq!(tail[0], "3001:-");
    assert!(tail[1].starts_with("pre-upgrade snapshot"), "{}", tail[1]);
    assert!(tail[1].ends_with('…'), "{}", tail[1]);
    assert!(tail[1].chars().count() <= 40);
    // Not a replicated row → COPIED-FROM stays the placeholder.
    assert_eq!(tail[2], "-");
}

#[test]
fn wide_row_renders_copied_from_for_a_replicated_row() {
    // The named consumer of Snapshot.status.copiedFrom: a replicated copy
    // CR shows which source repository (and source manifest) it came from.
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: srepl-copy-1
  namespace: media
  creationTimestamp: "2026-06-11T06:00:00Z"
  labels:
    kopiur.home-operations.com/origin: replicated
spec:
  deletionPolicy: Delete
status:
  phase: Succeeded
  origin: replicated
  snapshot:
    kopiaSnapshotID: dst111
    identity:
      username: pg
      hostname: billing
      sourcePath: /pvc/data
  copiedFrom:
    repository:
      kind: Repository
      name: nas-src
    sourceManifestId: src999
    startTime: "2026-06-10T03:00:00Z"
"#,
    );
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, false, true, &Default::default());
    // Namespace-qualified (OPS-14): an absent ref namespace is the Snapshot's.
    assert_eq!(cells.last().unwrap(), "Repository/media/nas-src:src999");
    // Narrow (non-wide) rows still render the origin column as replicated.
    let narrow = row(&snap, now, false, false, &Default::default());
    assert!(narrow.contains(&"replicated".to_string()), "{narrow:?}");
}

#[test]
fn discovered_snapshot_with_empty_spec_renders_placeholders() {
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: discovered-1
  namespace: media
  labels:
    kopiur.home-operations.com/origin: discovered
    kopiur.home-operations.com/repository-uid: repo-uid-1
spec: {}
status:
  phase: Discovered
  origin: discovered
"#,
    );
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, false, false, &Default::default());
    assert_eq!(
        cells,
        vec![
            "discovered-1",
            "-",
            "discovered",
            "Discovered",
            "-",
            "-",
            "-",
            "-",
            "-"
        ]
    );
}

#[test]
fn empty_table_says_no_snapshots_with_scope() {
    let now = Utc::now();
    let out = render_list(
        &[],
        &Scope::Namespace("media".into()),
        OutputFormat::Table,
        now,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(out, "No snapshots found in namespace media.\n");
    let out = render_list(
        &[],
        &Scope::All,
        OutputFormat::Table,
        now,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(out, "No snapshots found.\n");
}

#[test]
fn name_output_matches_kubectl_o_name() {
    let snap: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let now = Utc::now();
    let out = render_list(
        &[snap],
        &Scope::Namespace("media".into()),
        OutputFormat::Name,
        now,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        out,
        "snapshot.kopiur.home-operations.com/nightly-20260611\n"
    );
}

#[test]
fn json_output_is_a_v1_list_of_verbatim_objects() {
    let snap: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let now = Utc::now();
    let out = render_list(
        &[snap],
        &Scope::All,
        OutputFormat::Json,
        now,
        &Default::default(),
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["kind"], "List");
    assert_eq!(v["items"][0]["kind"], "Snapshot");
    assert_eq!(
        v["items"][0]["status"]["snapshot"]["kopiaSnapshotID"],
        "a1b2c3d4e5f6"
    );
}

#[test]
fn row_uses_shared_total_files_and_identity_string() {
    // Partial counters sum with absent-as-zero (SnapshotStats::total_files);
    // an identity without a sourcePath renders `user@host` (identity_string).
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: cfg-1
  namespace: media
spec: {}
status:
  phase: Succeeded
  snapshot:
    kopiaSnapshotID: k1
    identity:
      username: cfg
      hostname: media
  stats:
    filesModified: 7
"#,
    );
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let cells = row(&snap, now, false, true, &Default::default());
    assert_eq!(cells[6], "7", "files cell: {cells:?}");
    assert_eq!(cells[9], "cfg@media", "identity cell: {cells:?}");
}

/// Behind a kopia server that records everything under one login, the row names the
/// policy, and keeps the name `restore --identity` takes.
#[test]
fn wide_row_names_the_policy_behind_a_shared_login() {
    let snap: Snapshot = from_yaml(
        &SUCCEEDED_SNAPSHOT
            .replace("username: nightly", "username: kopiur")
            .replace("hostname: media", "hostname: home")
            .replace(
                "sourcePath: /pvc/data",
                "sourcePath: /media/nightly/pvc/data",
            ),
    );
    let repo: kopiur_api::Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend:
    kopiaServer:
      url: https://kopia:51515
      login: { username: kopiur, hostname: home, passwordSecretRef: { name: login } }
      snapshotIdentity: Login
"#,
    );
    let mut logins = LoginRepositories::default();
    logins.add((&repo).into());
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 4, 0, 0).unwrap();
    let identity = headers(false, true)
        .iter()
        .position(|h| *h == "IDENTITY")
        .unwrap();
    assert_eq!(
        row(&snap, now, false, true, &logins)[identity],
        "nightly@media:/pvc/data (recorded as kopiur@home:/media/nightly/pvc/data)"
    );
    // Without the repository, what is recorded is still true.
    assert_eq!(
        row(&snap, now, false, true, &Default::default())[identity],
        "kopiur@home:/media/nightly/pvc/data"
    );
}
