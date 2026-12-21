use super::*;

pub(super) fn prime_snapshot_store(ctx: &Context, objs: Vec<Snapshot>, synced: bool) {
    let (store, mut writer) = kube::runtime::reflector::store::<Snapshot>();
    for o in objs {
        writer.apply_watcher_event(&watcher::Event::Apply(o));
    }
    std::mem::forget(writer);
    ctx.snapshot_store.set(store).ok();
    ctx.snapshot_synced.store(synced, Ordering::Release);
}

pub(super) const CONFIG_LABEL: &str = kopiur_api::consts::CONFIG_LABEL;

pub(super) const SCHEDULE_LABEL: &str = kopiur_api::consts::SCHEDULE_LABEL;

#[test]
fn snapshot_matches_requires_namespace_and_label() {
    // C4 matrix: the store is install-scope-wide, so BOTH checks are
    // load-bearing — a label-only filter would merge another namespace's
    // same-named policy children into this policy's GFS math.
    let row = snapshot_row("team-a", "child", &[(CONFIG_LABEL, "pg")]);
    assert!(snapshot_matches(&row, "team-a", CONFIG_LABEL, "pg"));
    assert!(
        !snapshot_matches(&row, "team-b", CONFIG_LABEL, "pg"),
        "cross-namespace intruder with the matching label must not match"
    );
    assert!(
        !snapshot_matches(&row, "team-a", CONFIG_LABEL, "other"),
        "label value mismatch"
    );
    assert!(
        !snapshot_matches(&row, "team-a", SCHEDULE_LABEL, "pg"),
        "missing label key"
    );
    let unlabeled = snapshot_row("team-a", "bare", &[]);
    assert!(!snapshot_matches(&unlabeled, "team-a", CONFIG_LABEL, "pg"));
}

#[tokio::test]
async fn snapshot_children_store_hit_filters_ns_and_label_without_http() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_snapshot_store(
        &ctx,
        vec![
            snapshot_row("team-a", "mine-1", &[(CONFIG_LABEL, "pg")]),
            snapshot_row("team-a", "mine-2", &[(CONFIG_LABEL, "pg")]),
            // C4 intruder: same label, ANOTHER namespace — must not leak in.
            snapshot_row("team-b", "intruder", &[(CONFIG_LABEL, "pg")]),
            snapshot_row("team-a", "other-policy", &[(CONFIG_LABEL, "redis")]),
            snapshot_row("team-a", "sched-child", &[(SCHEDULE_LABEL, "pg")]),
        ],
        true,
    );

    let mut got: Vec<String> = snapshot_children(&ctx, "team-a", ChildOwner::Policy("pg"))
        .await
        .unwrap()
        .iter()
        .map(|s| s.name_any())
        .collect();
    got.sort();
    assert_eq!(got, vec!["mine-1", "mine-2"]);
    assert!(
        log.lock().unwrap().is_empty(),
        "a synced-store enumeration must not touch the API server"
    );
}

#[tokio::test]
async fn snapshot_children_store_hit_schedule_label_excludes_intruders() {
    // The same C4 guarantee for the SCHEDULE_LABEL call site (the Forbid
    // concurrency gate's population).
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_snapshot_store(
        &ctx,
        vec![
            snapshot_row("team-a", "run-1", &[(SCHEDULE_LABEL, "nightly")]),
            snapshot_row("team-b", "intruder", &[(SCHEDULE_LABEL, "nightly")]),
        ],
        true,
    );
    let got = snapshot_children(&ctx, "team-a", ChildOwner::Schedule("nightly"))
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name_any(), "run-1");
    assert!(log.lock().unwrap().is_empty());
}

fn snapshot_list_body(items: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotList",
        "metadata": {},
        "items": items,
    })
}

#[tokio::test]
async fn snapshot_children_cold_store_falls_back_to_live_list() {
    // R2: an unsynced store must NEVER be read as "no children" (a cold
    // cache would erase the whole population from retention math). The
    // fallback is a live LIST — never a deferral.
    let log = Arc::new(Mutex::new(Vec::new()));
    let live_row = serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": {
            "name": "live-child", "namespace": "team-a",
            "labels": { (CONFIG_LABEL): "pg" },
        },
        "spec": {},
    });
    let client = logging_client(
        log.clone(),
        StatusCode::OK,
        snapshot_list_body(vec![live_row]),
    );
    let ctx = Context::test_context(client);
    // Rows ARE in the store, but the synced flag never flipped.
    prime_snapshot_store(
        &ctx,
        vec![snapshot_row(
            "team-a",
            "cached-child",
            &[(CONFIG_LABEL, "pg")],
        )],
        false,
    );

    let got = snapshot_children(&ctx, "team-a", ChildOwner::Policy("pg"))
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name_any(), "live-child", "served live, not cached");
    assert_eq!(log.lock().unwrap().len(), 1, "exactly one live LIST");
}

#[tokio::test]
async fn snapshot_children_unset_store_falls_back_to_live_list() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::OK, snapshot_list_body(vec![]));
    let ctx = Context::test_context(client);

    let got = snapshot_children(&ctx, "team-a", ChildOwner::Policy("pg"))
        .await
        .unwrap();
    assert!(got.is_empty());
    assert_eq!(log.lock().unwrap().len(), 1, "unset store must LIST live");
}

#[tokio::test]
async fn snapshot_children_of_a_long_owner_select_its_bounded_label_value() {
    // #887: a 100-char policy's children carry `label_value(name)`, never the
    // raw name (which the apiserver rejects). The enumeration takes the CR
    // NAME and must select on that same bounded value — a raw-name compare
    // would read the policy's whole population as empty, and GFS retention
    // would see no children at all.
    let long = "p".repeat(100);
    let value = kopiur_api::naming::label_value(&long);
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    // As every writer does, the child also records its policy by full name.
    let mut child = snapshot_row("team-a", "child", &[(CONFIG_LABEL, &value)]);
    child.spec.policy_ref = Some(kopiur_api::common::PolicyRef {
        name: long.clone(),
        namespace: None,
    });
    prime_snapshot_store(&ctx, vec![child], true);
    let got = snapshot_children(&ctx, "team-a", ChildOwner::Policy(&long))
        .await
        .unwrap();
    assert_eq!(got.len(), 1, "the long policy's child is found");
}
