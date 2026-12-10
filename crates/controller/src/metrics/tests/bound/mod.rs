//! The object-bound series ([`crate::metrics::bound`]): a series recorded
//! against an object is exported while that object — by UID — is in its
//! store, and is gone at the next collection once it is not.

use super::*;

use kopiur_api::{Maintenance, SnapshotPolicy, SnapshotSchedule};

use crate::metrics::SeedOutcomeLabel;

mod lifecycle;
mod pruning;

/// One writer per bindable kind, so a test can delete or recreate objects
/// after the observers are registered.
struct World {
    snapshots: Writer<Snapshot>,
    repositories: Writer<Repository>,
    cluster_repositories: Writer<ClusterRepository>,
    restores: Writer<Restore>,
    policies: Writer<SnapshotPolicy>,
    schedules: Writer<SnapshotSchedule>,
    maintenances: Writer<Maintenance>,
}

impl World {
    /// Empty stores, registered with `m`'s observers.
    fn registered(m: &Metrics) -> Self {
        let (snapshots, snapshots_w) = reflector::store();
        let (repositories, repositories_w) = reflector::store();
        let (cluster_repositories, cluster_repositories_w) = reflector::store();
        let (restores, restores_w) = reflector::store();
        let (policies, policies_w) = reflector::store();
        let (schedules, schedules_w) = reflector::store();
        let (maintenances, maintenances_w) = reflector::store();
        m.register_resource_observers(ResourceStores {
            snapshots,
            repositories,
            cluster_repositories,
            restores,
            policies,
            schedules,
            maintenances,
        });
        World {
            snapshots: snapshots_w,
            repositories: repositories_w,
            cluster_repositories: cluster_repositories_w,
            restores: restores_w,
            policies: policies_w,
            schedules: schedules_w,
            maintenances: maintenances_w,
        }
    }
}

/// Put `obj` in `w`'s store.
fn apply<K>(w: &mut Writer<K>, obj: &K)
where
    K: reflector::Lookup + Clone + 'static,
    K::DynamicType: Eq + Hash + Clone,
{
    w.apply_watcher_event(&watcher::Event::Apply(obj.clone()));
}

/// Take `obj` out of `w`'s store.
fn delete<K>(w: &mut Writer<K>, obj: &K)
where
    K: reflector::Lookup + Clone + 'static,
    K::DynamicType: Eq + Hash + Clone,
{
    w.apply_watcher_event(&watcher::Event::Delete(obj.clone()));
}

fn policy_cr(ns: &str, name: &str, uid: &str) -> SnapshotPolicy {
    let p: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns },
        "spec": { "repository": { "name": "nas" } },
    }))
    .expect("valid SnapshotPolicy");
    with_uid(p, uid)
}

fn schedule_cr(ns: &str, name: &str, uid: &str) -> SnapshotSchedule {
    let s: SnapshotSchedule = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": ns },
        "spec": { "schedule": { "cron": "0 3 * * *" }, "policyRef": { "name": "pg" } },
    }))
    .expect("valid SnapshotSchedule");
    with_uid(s, uid)
}

fn maintenance_cr(ns: &str, name: &str, uid: &str) -> Maintenance {
    let m: Maintenance = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "schedule": { "quick": { "cron": "0 */6 * * *" }, "full": { "cron": "0 3 * * *" } },
            "ownership": { "owner": "test" }
        }
    }))
    .expect("valid Maintenance");
    with_uid(m, uid)
}

fn restore_cr(ns: &str, name: &str, uid: &str) -> Restore {
    let r: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "t" } },
        },
    }))
    .expect("valid Restore");
    with_uid(r, uid)
}

/// The exposition text.
fn text(m: &Metrics) -> String {
    String::from_utf8(m.gather()).unwrap()
}

/// Every exposition line of `metric` (exact name, any labels).
fn lines<'a>(text: &'a str, metric: &str) -> Vec<&'a str> {
    text.lines()
        .filter(|l| l.starts_with(&format!("{metric}{{")))
        .collect()
}

/// The `{key="value"}` labels of a series line, minus the exporter's own
/// `otel_scope_*`, sorted.
fn labels(line: &str) -> Vec<String> {
    let inner = &line[line.find('{').unwrap() + 1..line.rfind('}').unwrap()];
    let mut out: Vec<String> = inner
        .split("\",")
        .map(|kv| kv.trim().trim_end_matches('"').replace('"', ""))
        .filter(|kv| !kv.starts_with("otel_scope_"))
        .collect();
    out.sort();
    out
}

/// The value of a series line.
fn value(line: &str) -> &str {
    line.trim_end().rsplit(' ').next().unwrap()
}
