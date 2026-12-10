use super::*;

// The parent module's dependencies and the store-derivation helpers, which
// `use super::*` reached before the split into per-family submodules.
use kube::runtime::reflector::Store;

use kopiur_api::common::RepositoryRef;
use kopiur_api::{ClusterRepository, Repository, Restore, Snapshot, SnapshotPhase, SnapshotPolicy};

use super::observers::policy::{
    PolicyHealth, PolicyLatest, PolicySnapshots, latest_per_policy, policy_attrs,
    policy_backup_health, policy_population_attrs, policy_snapshot_counts,
};
use super::observers::policy_status::{PolicyVerified, VerifiedRecords, live_verified};
use super::observers::repository::{
    breaker_open_reason, breaker_open_since, repo_consecutive_backend_failures,
};
use super::observers::snapshot::{
    counts_toward_deletion_gauge, deletion_held, pinned_repo_kind_name, repo_gauge_attrs,
    snapshot_gated, snapshot_success_unix, waiting_for_slot, waiting_for_slot_attrs,
};

use kube::runtime::reflector::store::Writer;

use kube::runtime::{reflector, watcher};

use std::hash::Hash;

// A succeeded backup happened on 2026-05-24T02:18:42Z = 1_779_589_122 unix.
const END_TIME: &str = "2026-05-24T02:18:42Z";

const END_UNIX: i64 = 1_779_589_122;

fn make_store<K>(objs: Vec<K>) -> (Store<K>, Writer<K>)
where
    K: reflector::Lookup + Clone + 'static,
    K::DynamicType: Eq + Hash + Clone + Default,
{
    let (reader, mut writer) = reflector::store::<K>();
    for o in objs {
        writer.apply_watcher_event(&watcher::Event::Apply(o));
    }
    (reader, writer)
}

type StorePair<K> = (Store<K>, Writer<K>);

/// One empty store per [`ResourceStores`] field, in field order.
type EmptyStores = (
    StorePair<Snapshot>,
    StorePair<Repository>,
    StorePair<ClusterRepository>,
    StorePair<Restore>,
    StorePair<SnapshotPolicy>,
);

fn empty_stores() -> EmptyStores {
    (
        make_store(vec![]),
        make_store(vec![]),
        make_store(vec![]),
        make_store(vec![]),
        make_store(vec![]),
    )
}

fn snapshot_cr(ns: &str, name: &str, policy: Option<&str>, status: serde_json::Value) -> Snapshot {
    let mut spec = serde_json::json!({});
    if let Some(p) = policy {
        spec["policyRef"] = serde_json::json!({ "name": p });
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": ns },
        "spec": spec,
        "status": status,
    }))
    .expect("valid Snapshot")
}

/// A SnapshotPolicy carrying `status` verbatim (`Value::Null` = no status), with
/// uid `uid-<name>`.
fn policy_cr(ns: &str, name: &str, status: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns, "uid": format!("uid-{name}") },
        "spec": { "repository": { "name": "nas" } },
        "status": status,
    }))
    .expect("valid SnapshotPolicy")
}

/// A Succeeded status with stats + timing.
fn succeeded_status(size: i64, dur: i64, end_time: &str) -> serde_json::Value {
    serde_json::json!({
        "phase": "Succeeded",
        "timing": { "endTime": end_time, "durationSeconds": dur },
        "stats": { "sizeBytes": size, "filesNew": 3, "filesModified": 1, "filesUnchanged": 6 },
    })
}

fn repository_cr(ns: &str, name: &str, phase: &str) -> Repository {
    repository_cr_with_status(ns, name, serde_json::json!({ "phase": phase }))
}

fn repository_cr_with_status(ns: &str, name: &str, status: serde_json::Value) -> Repository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
        },
        "status": status,
    }))
    .expect("valid Repository")
}

fn cluster_repository_cr_with_status(name: &str, status: serde_json::Value) -> ClusterRepository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
            "allowedNamespaces": { "all": true },
        },
        "status": status,
    }))
    .expect("valid ClusterRepository")
}

/// Register the observers over four stores, defaulting the three we don't care
/// about to empty. Returns the gathered exposition text.
fn gather_with(m: &Metrics, stores: ResourceStores) -> String {
    m.register_resource_observers(stores);
    String::from_utf8(m.gather()).unwrap()
}

// ---- pure-function tests ----------------------------------------------

// --- M6 (#345): migrated per-policy gauges + breaker observability ---

/// Extract the value of the first series of `metric` whose labels contain
/// every `contains` fragment; `None` when no such series exists.
fn series_value(text: &str, metric: &str, contains: &[&str]) -> Option<String> {
    text.lines()
        .find(|l| l.starts_with(&format!("{metric}{{")) && contains.iter().all(|c| l.contains(c)))
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
}

mod admission_queue;
mod backend_health;
mod deletion_protection;
mod migrated_policy_gauges;
mod policy_health;
mod policy_verified;
mod pure_functions;
mod registration;
mod repo_catalog;
mod snapshot_series;
