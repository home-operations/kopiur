//! The name a run records its snapshot under, on direct storage and in both
//! modes of a kopia server.

use serde_json::{Value, json};

use super::*;
use crate::test_fixtures::{
    direct_repo, in_cluster_east, policy, selector_source, server_repo, stream_source,
};

/// A fan-out child's `spec.source` for PVC `name`.
fn member(name: &str) -> kopiur_api::SnapshotSourceRef {
    serde_json::from_value(json!({
        "sourceIndex": 0, "target": { "pvc": { "namespace": "billing", "name": name } },
    }))
    .unwrap()
}

fn recorded(repo: &io::ResolvedRepository, sources: Value, pin: Option<&str>) -> String {
    let pin = pin.map(member);
    resolve_identity_for(&policy("pg", sources), "billing", repo, pin.as_ref())
        .unwrap()
        .to_string()
}

#[test]
fn every_source_kind_is_mapped_after_its_path_is_known() {
    let with_override = json!([{ "pvc": { "name": "data" }, "sourcePathOverride": "rel/x" }]);
    for (sources, pin, own, login) in [
        (
            json!([{ "pvc": { "name": "data" } }]),
            None,
            "/pvc/data",
            "/billing/pg/pvc/data",
        ),
        (
            selector_source(),
            Some("data-1"),
            "/pvc/data-1",
            "/billing/pg/pvc/data-1",
        ),
        // Mounted elsewhere, but recorded under the export's own path.
        (
            json!([{ "nfs": { "server": "nas", "path": "/" } }]),
            None,
            "/",
            "/billing/pg/",
        ),
        (
            stream_source(),
            None,
            "/stream/dump.sql",
            "/billing/pg/stream/dump.sql",
        ),
        (with_override, None, "rel/x", "/billing/pg%/rel/x"),
        // No path of its own: `/data` is chosen first, then mapped.
        (json!([]), None, "/data", "/billing/pg/data"),
    ] {
        for repo in [direct_repo(), server_repo("PerPolicy")] {
            assert_eq!(
                recorded(&repo, sources.clone(), pin),
                format!("pg@billing:{own}")
            );
        }
        assert_eq!(
            recorded(&server_repo("Login"), sources, pin),
            format!("kopiur@cluster-a:{login}")
        );
    }
}

/// `identityDefaults` still shape the policy's name inside the mapped path.
#[test]
fn identity_defaults_apply_before_the_mapping() {
    let source = json!([{ "pvc": { "name": "data" } }]);
    assert_eq!(
        recorded(&in_cluster_east(server_repo("Login")), source, None),
        "kopiur@cluster-a:/billing.east/pg/pvc/data"
    );
}

/// Two policies of one namespace backing up a PVC of the same name.
#[test]
fn two_policies_in_one_namespace_never_share_a_history() {
    let source = json!([{ "pvc": { "name": "data" } }]);
    for repo in [
        direct_repo(),
        server_repo("PerPolicy"),
        server_repo("Login"),
    ] {
        let [a, b] = ["pg", "redis"].map(|name| {
            resolve_identity_for(&policy(name, source.clone()), "billing", &repo, None).unwrap()
        });
        assert_ne!(a, b, "{:?}", repo.backend);
    }
}

/// A repository whose login cannot be read has no recorded name. The run stops
/// rather than writing under the policy's own.
#[test]
fn a_run_without_a_mapping_does_not_start() {
    let mut repo = server_repo("Login");
    let Backend::KopiaServer(server) = &mut repo.backend else {
        panic!("a server");
    };
    server.login.username = "Not Allowed".into();
    let config = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    let err = resolve_identity_for(&config, "billing", &repo, None).unwrap_err();
    assert!(matches!(err, Error::Route(_)), "{err:?}");
}

/// In `Login` mode every policy's entry carries the same user and host.
#[test]
fn the_finished_run_is_found_among_its_neighbours() {
    let source = json!([{ "pvc": { "name": "data" } }]);
    let repo = server_repo("Login");
    let identity = resolve_identity_for(&policy("pg", source), "billing", &repo, None).unwrap();
    let entry = |path: &str| {
        let mut entry = list_entry("id", path);
        entry.source.user_name = "kopiur".into();
        entry.source.host = "cluster-a".into();
        entry
    };
    assert!(matches_snapshot_identity(
        &entry("/billing/pg/pvc/data"),
        &identity
    ));
    for other in [
        "/billing/redis/pvc/data",
        "/payments/pg/pvc/data",
        "/pvc/data",
    ] {
        assert!(
            !matches_snapshot_identity(&entry(other), &identity),
            "{other}"
        );
    }
}

fn list_entry(id: &str, path: &str) -> kopiur_kopia::SnapshotListEntry {
    let now = chrono::Utc::now();
    kopiur_kopia::SnapshotListEntry {
        id: id.into(),
        source: kopiur_kopia::SnapshotSource {
            host: String::new(),
            user_name: String::new(),
            path: path.into(),
        },
        description: String::new(),
        start_time: now,
        end_time: now,
        stats: Default::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}
