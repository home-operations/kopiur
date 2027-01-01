//! A restore looks exactly where the backup wrote, on direct storage and in both
//! modes of a kopia server.

use serde_json::{Value, json};

use super::*;
use crate::test_fixtures::{
    direct_repo, in_cluster_east, policy, selector_source, server_repo, stream_source,
};

fn pvc(name: &str) -> kopiur_api::snapshot::PvcTargetRef {
    kopiur_api::snapshot::PvcTargetRef {
        namespace: "billing".into(),
        name: name.into(),
    }
}

fn routes() -> Vec<ResolvedRepository> {
    let mut repos = vec![
        direct_repo(),
        server_repo("PerPolicy"),
        server_repo("Login"),
    ];
    repos.extend(repos.clone().into_iter().map(in_cluster_east));
    repos
}

/// The pair that must agree, for one policy and one volume. `direct_repo()` and a
/// server together are what a policy with several repositories sees.
#[test]
fn a_restore_looks_where_the_backup_wrote() {
    let pin: kopiur_api::SnapshotSourceRef = serde_json::from_value(json!({
        "sourceIndex": 0, "target": { "pvc": { "namespace": "billing", "name": "data-0" } },
    }))
    .unwrap();
    let volume = pvc("data-0");
    for (sources, pin, target) in [
        (json!([{ "pvc": { "name": "data" } }]), None, Some(&volume)),
        (selector_source(), Some(&pin), Some(&volume)),
        (
            json!([{ "nfs": { "server": "nas", "path": "/export" } }]),
            None,
            Some(&volume),
        ),
        (stream_source(), None, None),
    ] {
        let policy = policy("pg", sources);
        for repo in routes() {
            let wrote =
                crate::snapshot::resolve_identity_for(&policy, "billing", &repo, pin).unwrap();
            let looks = from_policy_lookup(&policy, "billing", &repo, None, target).unwrap();
            assert_eq!(looks, wrote.into(), "{:?}", repo.backend);
        }
    }
}

/// `fromPolicy.sourcePath` is the path as the policy names it.
#[test]
fn an_explicit_source_path_is_mapped_too() {
    let policy = policy("pg", selector_source());
    let lookup = from_policy_lookup(
        &policy,
        "billing",
        &server_repo("Login"),
        Some("/pvc/old"),
        Some(&pvc("data-0")),
    )
    .unwrap();
    assert_eq!(lookup.path(), Some("/billing/pg/pvc/old"));
    assert_eq!(lookup.username(), "kopiur");
}

/// Direct storage tolerates such a policy (see the golden test). On a server it
/// would read other policies' snapshots.
#[test]
fn a_policy_without_sources_is_refused_on_a_server() {
    for mode in ["PerPolicy", "Login"] {
        let message = from_policy_lookup(
            &policy("pg", json!([])),
            "billing",
            &server_repo(mode),
            None,
            Some(&pvc("data-0")),
        )
        .unwrap_err();
        assert!(
            message.contains("no source path") && message.contains("Fix:"),
            "{mode}: {message}"
        );
    }
}

fn identity(source: Value) -> IdentitySource {
    serde_json::from_value(source).unwrap()
}

/// `source.identity` is what `kopia snapshot list` shows, so it is never mapped.
#[test]
fn an_identity_source_is_taken_as_written() {
    let shown = identity(json!({ "username": "kopiur", "hostname": "cluster-a",
                                 "sourcePath": "/billing/pg/pvc/data" }));
    for repo in routes() {
        let lookup = identity_source_lookup(&repo.route().unwrap(), &shown).unwrap();
        assert_eq!(
            (lookup.username(), lookup.hostname(), lookup.path()),
            ("kopiur", "cluster-a", Some("/billing/pg/pvc/data"))
        );
    }
}

/// Without a path the login's name means every policy's snapshots.
#[test]
fn an_identity_source_needs_a_path_where_policies_share_a_name() {
    let pathless = identity(json!({ "username": "kopiur", "hostname": "cluster-a" }));
    for repo in [direct_repo(), server_repo("PerPolicy")] {
        let lookup = identity_source_lookup(&repo.route().unwrap(), &pathless).unwrap();
        assert_eq!(lookup.path(), None);
    }
    let login = server_repo("Login").route().unwrap();
    for blank in [
        pathless,
        identity(json!({ "username": "kopiur", "hostname": "cluster-a", "sourcePath": "" })),
    ] {
        let message = identity_source_lookup(&login, &blank).unwrap_err();
        assert!(message.contains("sourcePath"), "{message}");
    }
}

/// The catalog search behind `inheritSecurityContextFrom.snapshot`: a newer row of
/// a sibling policy has the same user and host in `Login` mode.
#[test]
fn the_catalog_search_does_not_pick_a_sibling_policys_row() {
    let row = |name: &str, path: &str, end: &str| -> Snapshot {
        serde_json::from_value(json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
            "metadata": { "name": name, "namespace": "billing" }, "spec": {},
            "status": {
                "snapshot": { "kopiaSnapshotID": name, "identity": {
                    "username": "kopiur", "hostname": "cluster-a", "sourcePath": path } },
                "timing": { "endTime": end },
                "recorded": { "schema": 1, "src": "explicit" },
            },
        }))
        .unwrap()
    };
    let rows = [
        row("ours", "/billing/pg/pvc/data", "2026-06-01T00:00:00Z"),
        row("sibling", "/billing/redis/pvc/data", "2026-06-02T00:00:00Z"),
    ];
    let lookup = from_policy_lookup(
        &policy("pg", json!([{ "pvc": { "name": "data" } }])),
        "billing",
        &server_repo("Login"),
        None,
        Some(&pvc("data")),
    )
    .unwrap();
    let found = select_recorded_source(&lookup, None, 0, None, &rows).expect("our row");
    assert_eq!(found.name, "ours");
}

/// `sourcePath: ""` with `inheritSecurityContextFrom.snapshot` selects no row, so
/// the restore waits instead of replaying another source's security context. Goes
/// through `resolve_snapshot`, against a catalog holding a row of that user and host.
#[tokio::test]
async fn an_empty_path_is_not_a_wildcard_in_the_catalog_search() {
    match inherit_from_catalog(json!({ "username": "u", "hostname": "h", "sourcePath": "" })).await
    {
        Err(Error::MissingRecordedIdentity(message)) => {
            assert!(message.contains("`u@h:`"), "{message}");
        }
        Err(other) => panic!("wrong error: {other:?}"),
        Ok(_) => panic!("an empty path picked a snapshot"),
    }
    // An absent path does mean any path.
    let any = inherit_from_catalog(json!({ "username": "u", "hostname": "h" })).await;
    let SourceResolution::Resolved(Some(ResolveOutcome::Pinned(row))) = any.unwrap() else {
        panic!("an absent path matches the row");
    };
    assert_eq!(row.kopia_snapshot_id, "k1");
}

/// Resolve a `source.identity` restore that inherits from its snapshot, on direct
/// storage, with one catalog row: `u@h:/other`.
async fn inherit_from_catalog(identity: Value) -> Result<SourceResolution> {
    let repository = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "billing", "uid": "u" },
        "spec": { "backend": { "s3": { "bucket": "b" } },
                  "encryption": { "passwordSecretRef": { "name": "pw" } } },
    });
    let row = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
        "metadata": { "name": "other", "namespace": "billing" },
        "spec": { "repository": { "name": "nas" } },
        "status": {
            "snapshot": { "kopiaSnapshotID": "k1", "identity": {
                "username": "u", "hostname": "h", "sourcePath": "/other" } },
            "timing": { "endTime": "2026-06-01T00:00:00Z" },
            "recorded": { "schema": 1, "src": "explicit", "uid": 1000 },
        },
    });
    let restore = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing" },
        "spec": { "repository": { "name": "nas" }, "source": { "identity": identity },
                  "target": { "pvcRef": { "name": "data" } },
                  "mover": { "inheritSecurityContextFrom": { "snapshot": {} } } },
    });
    let client = kopiur_testkit::path_client(
        vec![
            ("/repositories/nas", repository),
            ("/snapshots", json!({ "metadata": {}, "items": [row] })),
            // The status write that reports the hold.
            ("/restores/r", restore.clone()),
        ],
        "billing",
    );
    resolve_snapshot(
        &Context::test_context(client),
        &serde_json::from_value(restore).unwrap(),
        "billing",
        0,
        Some(&pvc("data")),
        &mut PassCache::default(),
    )
    .await
}

/// A snapshot ID already names one snapshot, so a `Login` repository asks for no path
/// beside it. The user and host must still agree.
#[test]
fn a_pinned_id_needs_no_path() {
    let source = |username: &str| {
        identity(json!({ "username": username, "hostname": "cluster-a", "snapshotID": "k2" }))
    };
    let rows = [
        login_row("newer", "k3", "/billing/redis/pvc/data"),
        login_row("wanted", "k2", "/billing/pg/pvc/data"),
    ];
    let repo = server_repo("Login");
    let lookup = identity_catalog_lookup(&repo, &source("kopiur"), true).unwrap();
    let found = select_recorded_source(&lookup, None, 0, Some("k2"), &rows).expect("the row");
    assert_eq!(found.name, "wanted");
    let stranger = identity_catalog_lookup(&repo, &source("alice"), true).unwrap();
    assert!(select_recorded_source(&stranger, None, 0, Some("k2"), &rows).is_none());

    // Without an ID the error is the kind the launch turns into a condition.
    let err = identity_catalog_lookup(&repo, &source("kopiur"), false).unwrap_err();
    assert!(matches!(err, Error::MissingRecordedIdentity(_)), "{err:?}");
}

/// A `Snapshot` row of the login `kopiur@cluster-a`.
fn login_row(name: &str, id: &str, path: &str) -> Snapshot {
    serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
        "metadata": { "name": name, "namespace": "billing" }, "spec": {},
        "status": {
            "snapshot": { "kopiaSnapshotID": id, "identity": {
                "username": "kopiur", "hostname": "cluster-a", "sourcePath": path } },
            "timing": { "endTime": "2026-06-01T00:00:00Z" },
            "recorded": { "schema": 1, "src": "explicit" },
        },
    }))
    .unwrap()
}
