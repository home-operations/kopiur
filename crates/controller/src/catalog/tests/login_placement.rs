//! Placement behind a kopia server login: the recorded hostname is the login's,
//! and the namespace is in the path.

use std::sync::{Arc, Mutex};

use http::StatusCode;
use serde_json::json;

use super::*;
use crate::test_fixtures::{server_repo, server_repo_as};

fn login() -> RepositoryRoute {
    server_repo("Login").route().unwrap()
}

/// Two of our policies, then three snapshots that are not ours: another user's
/// with a path that decodes, another user's whose hostname is one of our
/// namespaces, and one the login took outside Kopiur.
fn listing() -> Vec<SnapshotListEntry> {
    vec![
        entry("pg", ("kopiur", "cluster-a", "/billing/pg/pvc/data"), t(5)),
        entry("web", ("kopiur", "cluster-a", "/apps/web/pvc/data"), t(5)),
        entry("alice", ("alice", "laptop", "/home/alice/docs"), t(5)),
        entry("namesake", ("alice", "billing", "/srv"), t(5)),
        entry("by-hand", ("kopiur", "cluster-a", "/etc"), t(5)),
    ]
}

const FOREIGN: [&str; 3] = ["alice", "by-hand", "namesake"];

fn foreign_ids() -> BTreeSet<String> {
    FOREIGN.map(String::from).into()
}

#[test]
fn the_namespace_comes_from_the_path() {
    let namespaces = candidate_namespaces(&login(), &listing(), &[], None);
    assert_eq!(
        namespaces,
        ["apps".to_string(), "billing".to_string()].into()
    );

    let allowed = AllowedNamespaces::List(vec!["billing".into(), "apps".into()]);
    let placement = Placement::Cluster {
        allowed: &allowed,
        fallback: Some("kopia-system"),
    };
    let pass = plan_placements(
        &login(),
        &listing(),
        &[],
        None,
        ForeignSnapshots::Ignore,
        &placement,
        &namespaces.into_iter().map(|ns| (ns, true)).collect(),
    );
    for ns in ["billing", "apps"] {
        assert_eq!(
            pass.decisions.get(&policy_host(ns)),
            Some(&PlacementDecision::Place(ns.to_string()))
        );
    }
    // Not even into the fallback namespace, with no cluster identity set.
    assert_eq!(pass.foreign_ignored_ids, foreign_ids());
    assert_eq!(pass.foreign_count, 3);
}

#[test]
fn a_namespaced_repository_ignores_other_users() {
    let pass = plan_placements(
        &login(),
        &listing(),
        &[],
        None,
        ForeignSnapshots::Ignore,
        &Placement::Namespace("media"),
        &BTreeMap::new(),
    );
    assert_eq!(pass.foreign_ignored_ids, foreign_ids());
}

/// With `foreignSnapshots: Fallback` they are collected like another cluster's.
#[test]
fn other_users_follow_the_foreign_snapshots_setting() {
    let allowed = AllowedNamespaces::List(vec![]);
    let placement = Placement::Cluster {
        allowed: &allowed,
        fallback: Some("kopia-system"),
    };
    let pass = plan_placements(
        &login(),
        &[entry(
            "alice",
            ("alice", "laptop", "/home/alice/docs"),
            t(5),
        )],
        &[],
        Some("east"),
        ForeignSnapshots::Fallback,
        &placement,
        &BTreeMap::new(),
    );
    assert_eq!(
        pass.decisions.into_values().collect::<Vec<_>>(),
        [PlacementDecision::Place("kopia-system".into())]
    );
    assert_eq!(pass.foreign_count, 1);
}

/// A login host with a dot would read as another cluster's.
#[test]
fn the_cluster_comes_from_the_path() {
    let route = server_repo_as("nas.local", "Login").route().unwrap();
    let listing = [
        entry("own", ("kopiur", "nas.local", "/billing.east/pg/x"), t(5)),
        entry("west", ("kopiur", "nas.local", "/billing.west/pg/x"), t(5)),
    ];
    let pass = plan_placements(
        &route,
        &listing,
        &[],
        Some("east"),
        ForeignSnapshots::Ignore,
        &Placement::Namespace("media"),
        &BTreeMap::new(),
    );
    assert_eq!(pass.foreign_ignored_ids, ["west".to_string()].into());
    assert_eq!(pass.foreign_suffix_counts.get("west"), Some(&1));
}

/// Rows are read back the same way as entries, also outside the window.
#[test]
fn a_row_is_read_like_the_entry_it_came_from() {
    let owner = OwnerReference::default();
    let snapshots: Vec<Snapshot> = listing()
        .iter()
        .map(|e| discovered_snapshot(&owner, "ns", "shared", "uid", e, None))
        .collect();
    let rows = rows_for(&login(), "uid", &snapshots);
    let hosts: Vec<_> = rows.iter().map(|r| r.host.clone().unwrap()).collect();
    let entries: Vec<_> = listing()
        .iter()
        .map(|e| PlacementHost::of_entry(&login(), e))
        .collect();
    assert_eq!(hosts, entries);

    let pass = plan_placements(
        &login(),
        &[],
        &rows,
        None,
        ForeignSnapshots::Ignore,
        &Placement::Namespace("media"),
        &BTreeMap::new(),
    );
    assert_eq!(pass.row_foreign_ignored_ids, foreign_ids());
}

/// The whole scan: our rows are created in the namespaces the paths name, and
/// nothing is created for anyone else.
#[tokio::test]
async fn a_scan_creates_rows_in_the_policies_namespaces() {
    let written = Arc::new(Mutex::new(BTreeSet::new()));
    let log = Arc::clone(&written);
    let client = kopiur_testkit::routed_client("kopia-system", move |req| {
        if req.path.starts_with("/api/v1/namespaces/") {
            let name = req.path.rsplit('/').next().unwrap();
            return (
                StatusCode::OK,
                json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": name } }),
            );
        }
        if req.method == "GET" {
            return (StatusCode::OK, json!({ "metadata": {}, "items": [] }));
        }
        if !req.path.ends_with("/status") {
            log.lock().unwrap().insert(req.path.clone());
        }
        (
            StatusCode::OK,
            json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
                    "metadata": { "name": "row", "namespace": "ns" }, "spec": {} }),
        )
    });
    let all = AllowedNamespaces::List(vec!["billing".into(), "apps".into(), "laptop".into()]);
    let outcome = scan(
        &crate::context::Context::test_context(client),
        ScanOwner::ClusterRepository { name: "shared" },
        OwnerReference::default(),
        "uid",
        Placement::Cluster {
            allowed: &all,
            fallback: None,
        },
        &login(),
        None,
        None,
        &listing(),
        &ListingCoverage::Complete,
    )
    .await
    .unwrap();
    assert_eq!((outcome.created, outcome.foreign), (2, 3));
    assert!(outcome.unplaced_hosts.is_empty(), "{outcome:?}");
    let written = written.lock().unwrap().clone();
    let base = "/apis/kopiur.home-operations.com/v1alpha1/namespaces";
    assert_eq!(
        written,
        [
            format!("{base}/apps/snapshots/shared-disc-web"),
            format!("{base}/billing/snapshots/shared-disc-pg"),
        ]
        .into()
    );
}
