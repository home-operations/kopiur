use super::*;
use kopiur_ops::suspend::{SuspendableKind, kind_meta};

#[test]
fn snapshot_replication_kind_meta_and_name_render_roundtrip() {
    let meta = kind_meta(SuspendableKind::SnapshotReplication);
    assert_eq!(meta.kind, "SnapshotReplication");
    assert_eq!(meta.singular, "snapshotreplication");
    assert_eq!(meta.plural, "snapshotreplications");
    let r = SuspendReport {
        meta,
        kind: meta.kind,
        name: "offsite".into(),
        namespace: Some("media".into()),
        previous: false,
        desired: true,
        object: serde_json::json!({ "kind": "SnapshotReplication" }),
    };
    assert_eq!(
        render(&r, OutputFormat::Name).unwrap(),
        "snapshotreplication.kopiur.home-operations.com/offsite\n"
    );
    assert_eq!(
        render(&r, OutputFormat::Table).unwrap(),
        "snapshotreplication.kopiur.home-operations.com/offsite suspended\n"
    );
}

fn report(previous: bool, desired: bool) -> SuspendReport {
    SuspendReport {
        meta: kind_meta(SuspendableKind::Policy),
        kind: "SnapshotPolicy",
        name: "nightly".into(),
        namespace: Some("media".into()),
        previous,
        desired,
        object: serde_json::json!({"kind": "SnapshotPolicy"}),
    }
}

#[test]
fn table_render_states_the_transition_or_noop() {
    let changed = render(&report(false, true), OutputFormat::Table).unwrap();
    assert_eq!(
        changed,
        "snapshotpolicy.kopiur.home-operations.com/nightly suspended\n"
    );
    let resumed = render(&report(true, false), OutputFormat::Table).unwrap();
    assert_eq!(
        resumed,
        "snapshotpolicy.kopiur.home-operations.com/nightly resumed\n"
    );
    let noop = render(&report(true, true), OutputFormat::Table).unwrap();
    assert_eq!(
        noop,
        "snapshotpolicy.kopiur.home-operations.com/nightly unchanged (already suspended)\n"
    );
}

#[test]
fn name_render_matches_kubectl_o_name() {
    let out = render(&report(false, true), OutputFormat::Name).unwrap();
    assert_eq!(out, "snapshotpolicy.kopiur.home-operations.com/nightly\n");
}

#[test]
fn yaml_and_json_render_the_object_verbatim() {
    let r = report(false, true);
    let yaml = render(&r, OutputFormat::Yaml).unwrap();
    assert!(yaml.contains("kind: SnapshotPolicy"));
    let json = render(&r, OutputFormat::Json).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["kind"], "SnapshotPolicy");
}
