//! The stale-id heal anchor carries the resolved snapshot's START TIME for
//! every controller-resolved source (MOV-1 follow-up): since the mover only
//! heals when the anchor has a parseable start time, a `None` there silently
//! disables the heal.

use super::*;

const START: &str = "2026-11-30T02:00:00Z";
/// A DIFFERENT source's start time: if it ever shows up in an anchor, the
/// identity filter let an intruder row through.
const INTRUDER_START: &str = "2026-11-29T09:09:09Z";

fn restore(source: serde_json::Value) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "apps" },
        "spec": { "source": source, "target": { "populator": {} } },
    }))
    .expect("valid Restore")
}

/// A catalog `Snapshot` CR recording kopia snapshot `id` for `nightly@apps:/data`.
fn catalog_row_json(name: &str, id: &str, username: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": "apps" },
        "spec": {},
        "status": {
            "snapshot": {
                "kopiaSnapshotID": id,
                "identity": { "username": username, "hostname": "apps", "sourcePath": "/data" },
            },
            "timing": { "startTime": START, "endTime": "2026-11-30T02:05:00Z" },
        },
    })
}

/// A row of a DIFFERENT source (`someone-else`) at the same kopia id, with
/// its own start time.
fn intruder_row_json(name: &str, id: &str) -> serde_json::Value {
    let mut v = catalog_row_json(name, id, "someone-else");
    v["status"]["timing"]["startTime"] = serde_json::json!(INTRUDER_START);
    v
}

fn pin(snapshot_ref: Option<&str>, id: &str) -> ResolvedRestore {
    serde_json::from_value(serde_json::json!({
        "resolution": "Snapshot",
        "kopiaSnapshotID": id,
        "snapshotRef": snapshot_ref.map(|n| serde_json::json!({ "name": n, "namespace": "apps" })),
        "identity": { "username": "nightly", "hostname": "apps", "sourcePath": "/data" },
    }))
    .expect("valid ResolvedRestore")
}

fn ctx(routes: Vec<(&'static str, serde_json::Value)>) -> Context {
    Context::test_context(kopiur_testkit::path_client(routes, "apps"))
}

#[tokio::test]
async fn from_policy_resolved_restore_anchor_carries_start_time() {
    // fromPolicy pinned (this pass) to the catalog row `nightly-1`: the anchor
    // reads that CR's recorded identity AND its start time.
    let r = restore(serde_json::json!({ "fromPolicy": { "name": "nightly" } }));
    let pinned = pin(Some("nightly-1"), "k1");
    let ctx = ctx(vec![(
        "/namespaces/apps/snapshots/nightly-1",
        catalog_row_json("nightly-1", "k1", "nightly"),
    )]);
    let anchor = restore_source_anchor(&ctx, &r, "apps", Some(&pinned), "k1").await;
    assert_eq!(anchor.start_time.as_deref(), Some(START), "{anchor:?}");
    assert_eq!(anchor.source_path, "/data");
    assert_eq!(anchor.username.as_deref(), Some("nightly"));
    assert_eq!(anchor.hostname.as_deref(), Some("apps"));
}

#[tokio::test]
async fn identity_resolved_restore_anchor_carries_start_time() {
    // An identity source pinned to a catalog row (snapshot inherit active).
    let source = serde_json::json!({
        "identity": { "username": "nightly", "hostname": "apps", "sourcePath": "/data" }
    });
    let pinned = pin(Some("nightly-1"), "k1");
    let ctx1 = ctx(vec![(
        "/namespaces/apps/snapshots/nightly-1",
        catalog_row_json("nightly-1", "k1", "nightly"),
    )]);
    let anchor =
        restore_source_anchor(&ctx1, &restore(source.clone()), "apps", Some(&pinned), "k1").await;
    assert_eq!(anchor.start_time.as_deref(), Some(START), "{anchor:?}");

    // An explicit `identity.snapshotID` (no catalog row named): the start time
    // comes from the catalog row recording that id — and only one whose
    // identity agrees (a different source's row at the same id is ignored).
    let mut explicit = source;
    explicit["identity"]["snapshotID"] = serde_json::json!("k2");
    let pinned = pin(None, "k2");
    let ctx2 = ctx(vec![(
        "/namespaces/apps/snapshots",
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "List",
            "metadata": {},
            "items": [
                intruder_row_json("other-1", "k2"),
                catalog_row_json("nightly-2", "k2", "nightly"),
            ],
        }),
    )]);
    let anchor =
        restore_source_anchor(&ctx2, &restore(explicit), "apps", Some(&pinned), "k2").await;
    assert_eq!(anchor.start_time.as_deref(), Some(START), "{anchor:?}");
    assert_eq!(anchor.username.as_deref(), Some("nightly"));
}

#[tokio::test]
async fn snapshot_ref_with_unreadable_cr_falls_back_to_the_catalog_start_time() {
    // The named CR cannot be read (here: the GET answers a non-object), but the
    // catalog still records the snapshot by id.
    let r = restore(serde_json::json!({ "snapshotRef": { "name": "gone-1" } }));
    let pinned = pin(Some("gone-1"), "k3");
    let ctx = ctx(vec![(
        "/namespaces/apps/snapshots",
        serde_json::json!({
            "apiVersion": "v1", "kind": "List", "metadata": {},
            "items": [catalog_row_json("discovered-1", "k3", "nightly")],
        }),
    )]);
    let anchor = restore_source_anchor(&ctx, &r, "apps", Some(&pinned), "k3").await;
    assert_eq!(anchor.start_time.as_deref(), Some(START), "{anchor:?}");
    assert_eq!(anchor.source_path, "/data");
}

#[test]
fn catalog_fill_requires_matching_id_and_identity() {
    let row = |v: serde_json::Value| -> Snapshot { serde_json::from_value(v).unwrap() };
    let known = anchor_from_identity(
        Some(&pin(None, "k1")),
        &RestoreSource::FromPolicy(
            serde_json::from_value(serde_json::json!({ "name": "nightly" })).unwrap(),
        ),
    );
    let fill = |rows: &[Snapshot], a: &SnapshotAnchor| {
        let mut a = a.clone();
        fill_from_catalog(&mut a, rows, "k1");
        a
    };
    let rows = [
        row(intruder_row_json("other", "k1")),
        row(catalog_row_json("mine", "k1", "nightly")),
    ];
    assert_eq!(fill(&rows, &known).start_time.as_deref(), Some(START));
    assert_eq!(
        fill(&[row(catalog_row_json("x", "k9", "nightly"))], &known).start_time,
        None,
        "a different kopia id never lends its start time"
    );
    assert_eq!(
        fill(&[row(intruder_row_json("other", "k1"))], &known).start_time,
        None,
        "a different source at the same id never lends its start time"
    );
}

/// Review item 7: the mover heals by path + start time, applying the identity
/// only when BOTH username and hostname are present. So when the anchor knew
/// nothing of the identity ("id alone decides"), the identity comes from the
/// SAME catalog row as the start time — never a bare start time.
#[test]
fn id_alone_catalog_fill_carries_the_rows_full_identity() {
    let rows: Vec<Snapshot> =
        vec![serde_json::from_value(catalog_row_json("x", "k1", "nightly")).unwrap()];
    let mut anchor = SnapshotAnchor::default();
    fill_from_catalog(&mut anchor, &rows, "k1");
    let anchor = heal_safe(anchor);
    assert_eq!(anchor.start_time.as_deref(), Some(START));
    assert_eq!(anchor.source_path, "/data");
    assert_eq!(anchor.username.as_deref(), Some("nightly"));
    assert_eq!(anchor.hostname.as_deref(), Some("apps"));
}

#[test]
fn heal_safe_drops_a_start_time_without_the_full_identity() {
    let full = SnapshotAnchor {
        source_path: "/data".into(),
        start_time: Some(START.into()),
        username: Some("nightly".into()),
        hostname: Some("apps".into()),
    };
    assert_eq!(heal_safe(full.clone()), full);
    for partial in [
        SnapshotAnchor {
            source_path: String::new(),
            ..full.clone()
        },
        SnapshotAnchor {
            username: None,
            ..full.clone()
        },
        SnapshotAnchor {
            hostname: None,
            ..full.clone()
        },
    ] {
        let healed = heal_safe(partial.clone());
        assert_eq!(healed.start_time, None, "{partial:?}");
        assert_eq!(
            healed.source_path, partial.source_path,
            "only the start time is dropped"
        );
    }
}

#[test]
fn snapshot_cr_ref_prefers_the_spec_ref_then_the_pinned_catalog_row() {
    let by_ref = restore(serde_json::json!({ "snapshotRef": { "name": "s", "namespace": "src" } }));
    let pinned = pin(Some("row"), "k");
    assert_eq!(
        snapshot_cr_ref(&by_ref.spec.source, Some(&pinned), "apps"),
        Some(("src", "s"))
    );
    let from_policy = restore(serde_json::json!({ "fromPolicy": { "name": "p" } }));
    assert_eq!(
        snapshot_cr_ref(&from_policy.spec.source, Some(&pinned), "apps"),
        Some(("apps", "row"))
    );
    assert_eq!(
        snapshot_cr_ref(&from_policy.spec.source, None, "apps"),
        None
    );
}

#[tokio::test]
async fn catalog_fallback_prefers_the_synced_snapshot_store() {
    // Every API call fails (500): the start time can only come from the
    // primed, synced shared Snapshot store — proving no LIST was needed.
    let ctx = Context::test_context(kopiur_testkit::status_client(500, "InternalError", "apps"));
    let (store, mut writer) = kube::runtime::reflector::store::<Snapshot>();
    let row: Snapshot =
        serde_json::from_value(catalog_row_json("nightly-2", "k2", "nightly")).unwrap();
    writer.apply_watcher_event(&kube::runtime::watcher::Event::Apply(row));
    ctx.snapshot_store.set(store).ok();
    ctx.snapshot_synced
        .store(true, std::sync::atomic::Ordering::Release);
    let r = restore(serde_json::json!({ "fromPolicy": { "name": "nightly" } }));
    let anchor = restore_source_anchor(&ctx, &r, "apps", Some(&pin(None, "k2")), "k2").await;
    assert_eq!(anchor.start_time.as_deref(), Some(START), "{anchor:?}");
}
