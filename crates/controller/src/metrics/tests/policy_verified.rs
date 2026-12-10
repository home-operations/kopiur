use super::*;

const VERIFIED: &str = "kopiur_snapshot_verified_timestamp_seconds";

/// 2023-11-14T22:13:20Z.
const T1: i64 = 1_700_000_000;

/// Register the observers over a SnapshotPolicy store, every other store empty.
fn register_with_policies(m: &Metrics, policies: Store<SnapshotPolicy>) {
    let (snaps, repos, crepos, restores, _) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: snaps.0,
        repositories: repos.0,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies,
    });
}

/// What the SnapshotPolicy reconcile records for `policy_cr(ns, name, …)`.
fn record(m: &Metrics, ns: &str, name: &str, ts: i64) {
    m.set_snapshot_verified(ns, name, &format!("uid-{name}"), ts);
}

fn value(m: &Metrics, name: &str) -> Option<String> {
    let text = String::from_utf8(m.gather()).unwrap();
    series_value(&text, VERIFIED, &[&format!("name=\"{name}\"")])
}

/// The label keys of a series line, minus the exporter's own `otel_scope_*`.
fn label_keys(line: &str) -> Vec<String> {
    let inner = &line[line.find('{').unwrap() + 1..line.rfind('}').unwrap()];
    let mut keys: Vec<String> = inner
        .split("\",")
        .filter_map(|kv| kv.split_once('=').map(|(k, _)| k.trim().to_string()))
        .filter(|k| !k.starts_with("otel_scope_"))
        .collect();
    keys.sort();
    keys
}

/// The #172/#175 property for the verified timestamp: a recorded value is
/// exported while its policy is in the SnapshotPolicy store and is GONE on the
/// next collection after the policy is deleted — no lingering last value to
/// keep firing a staleness alert. A sibling policy is untouched.
#[test]
fn verified_series_exists_while_its_policy_does() {
    let m = Metrics::new();
    let db = policy_cr("apps", "db-daily", serde_json::Value::Null);
    let web = policy_cr("apps", "web-daily", serde_json::Value::Null);
    let (reader, mut writer) = reflector::store::<SnapshotPolicy>();
    for p in [&db, &web] {
        writer.apply_watcher_event(&watcher::Event::Apply(p.clone()));
    }
    register_with_policies(&m, reader);
    record(&m, "apps", "db-daily", T1);
    record(&m, "apps", "web-daily", T1 + 86_400);

    let text = String::from_utf8(m.gather()).unwrap();
    assert_eq!(
        series_value(
            &text,
            VERIFIED,
            &["namespace=\"apps\"", "name=\"db-daily\""]
        )
        .as_deref(),
        Some(T1.to_string().as_str()),
        "{text}"
    );
    assert_eq!(
        value(&m, "web-daily").as_deref(),
        Some((T1 + 86_400).to_string().as_str())
    );

    writer.apply_watcher_event(&watcher::Event::Delete(db));
    assert_eq!(
        value(&m, "db-daily"),
        None,
        "deleted policy's series must vanish"
    );
    assert!(
        value(&m, "web-daily").is_some(),
        "a sibling keeps its series"
    );
}

/// The reconcile is the series' only writer, exactly as with the old sync
/// gauge: `status.lastVerified` in the store does not mint a series by itself
/// (a raw status value may be a mover stamp the reconcile's grid fold would
/// not endorse), and a status that is later cleared does not drop one — the
/// recorded value stays and keeps AGEING until the reconcile records a new one
/// (review S1).
#[test]
fn only_reconcile_records_move_the_series() {
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<SnapshotPolicy>();
    let verified = |ts: &str| {
        policy_cr(
            "apps",
            "db-daily",
            serde_json::json!({ "lastVerified": ts }),
        )
    };
    writer.apply_watcher_event(&watcher::Event::Apply(verified("2023-11-14T22:13:20Z")));
    register_with_policies(&m, reader);
    assert_eq!(value(&m, "db-daily"), None, "no record yet, no series");

    record(&m, "apps", "db-daily", T1);
    assert_eq!(value(&m, "db-daily"), Some(T1.to_string()));

    // The grid fold regresses and the reconcile writes `lastVerified: null`
    // while recording nothing: the series keeps the last recorded value.
    writer.apply_watcher_event(&watcher::Event::Apply(policy_cr(
        "apps",
        "db-daily",
        serde_json::json!({}),
    )));
    assert_eq!(value(&m, "db-daily"), Some(T1.to_string()));

    // A later recorded verification advances it.
    record(&m, "apps", "db-daily", T1 + 86_400);
    assert_eq!(value(&m, "db-daily"), Some((T1 + 86_400).to_string()));
}

/// A record belongs to one policy OBJECT (its UID), not its name: a policy
/// deleted and recreated under the same name starts with no series until its
/// own reconcile records one, and a late record for the deleted object (a
/// reconcile that raced the deletion) is never exported.
#[test]
fn recreated_policy_does_not_inherit_the_old_record() {
    let m = Metrics::new();
    let (reader, mut writer) = reflector::store::<SnapshotPolicy>();
    let old = policy_cr("apps", "db-daily", serde_json::Value::Null);
    writer.apply_watcher_event(&watcher::Event::Apply(old.clone()));
    register_with_policies(&m, reader);
    record(&m, "apps", "db-daily", T1);
    assert!(value(&m, "db-daily").is_some());

    let mut recreated = policy_cr("apps", "db-daily", serde_json::Value::Null);
    recreated.metadata.uid = Some("uid-db-daily-recreated".into());
    writer.apply_watcher_event(&watcher::Event::Delete(old));
    writer.apply_watcher_event(&watcher::Event::Apply(recreated));
    assert_eq!(value(&m, "db-daily"), None);

    record(&m, "apps", "db-daily", T1 + 60);
    assert_eq!(value(&m, "db-daily"), None, "late record for the old UID");

    m.set_snapshot_verified("apps", "db-daily", "uid-db-daily-recreated", T1 + 120);
    assert_eq!(value(&m, "db-daily"), Some((T1 + 120).to_string()));
}

/// Labels stay exactly {namespace, name} — `name` the SnapshotPolicy name —
/// so dashboards and alerts written against the old sync gauge keep matching.
#[test]
fn verified_gauge_keeps_the_legacy_label_set() {
    let m = Metrics::new();
    let policies = make_store(vec![policy_cr("apps", "db-daily", serde_json::Value::Null)]);
    register_with_policies(&m, policies.0);
    record(&m, "apps", "db-daily", T1);
    let text = String::from_utf8(m.gather()).unwrap();
    let line = text
        .lines()
        .find(|l| l.starts_with(&format!("{VERIFIED}{{")))
        .unwrap_or_else(|| panic!("missing {VERIFIED}: {text}"));
    assert_eq!(label_keys(line), ["name", "namespace"], "{line}");
}

#[test]
fn live_verified_keeps_live_records_prunes_the_rest_and_sorts() {
    let key = |ns: &str, name: &str, uid: &str| (ns.to_string(), name.to_string(), uid.to_string());
    let mut records = VerifiedRecords::from([
        (key("b", "z", "uid-z"), T1),
        (key("a", "y", "uid-y"), T1 + 1),
        // Deleted policy: not in the live set.
        (key("a", "gone", "uid-gone"), T1 + 2),
        // Same name as a live policy, older object.
        (key("a", "y", "uid-y-old"), T1 + 3),
    ]);
    let live: Vec<Arc<SnapshotPolicy>> = [
        policy_cr("b", "z", serde_json::Value::Null),
        policy_cr("a", "y", serde_json::Value::Null),
        // Live but never recorded: reports nothing.
        policy_cr("a", "fresh", serde_json::Value::Null),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    assert_eq!(
        live_verified(&live, &mut records),
        vec![
            PolicyVerified {
                namespace: "a".into(),
                name: "y".into(),
                verified_unix: T1 + 1,
            },
            PolicyVerified {
                namespace: "b".into(),
                name: "z".into(),
                verified_unix: T1,
            },
        ]
    );
    let mut kept: Vec<_> = records.into_keys().collect();
    kept.sort();
    assert_eq!(kept, [key("a", "y", "uid-y"), key("b", "z", "uid-z")]);
}
