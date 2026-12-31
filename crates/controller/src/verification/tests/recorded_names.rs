//! Verification reads the history the backup wrote, on direct storage and in both
//! modes of a kopia server.

use serde_json::json;

use super::*;
use crate::snapshot_policy::recorded_lookup_for_path;
use crate::test_fixtures::{direct_repo, policy, selector_source, server_repo, stream_source};

fn repos() -> [ResolvedRepository; 3] {
    [
        direct_repo(),
        server_repo("PerPolicy"),
        server_repo("Login"),
    ]
}

/// A quick verify of a name without snapshots covers nothing.
#[test]
fn a_verify_run_reads_what_the_backup_wrote() {
    let pin: kopiur_api::SnapshotSourceRef = serde_json::from_value(json!({
        "sourceIndex": 0, "target": { "pvc": { "namespace": "billing", "name": "data-0" } },
    }))
    .unwrap();
    for (sources, pin, path) in [
        (json!([{ "pvc": { "name": "data" } }]), None, None),
        (selector_source(), Some(&pin), Some("/pvc/data-0")),
        (stream_source(), None, None),
    ] {
        let policy = policy("pg", sources);
        for repo in repos() {
            let wrote =
                crate::snapshot::resolve_identity_for(&policy, "billing", &repo, pin).unwrap();
            assert_eq!(
                verify_identity_for(&policy, "billing", &repo, path).unwrap(),
                crate::snapshot::mover_identity(wrote),
                "{:?}",
                repo.backend
            );
        }
    }
}

/// An empty path verifies nothing and succeeds, so on a server it is an error.
#[test]
fn a_policy_without_sources_is_not_verified_on_a_server() {
    let policy = policy("pg", json!([]));
    for mode in ["PerPolicy", "Login"] {
        let err = verify_identity_for(&policy, "billing", &server_repo(mode), None).unwrap_err();
        assert!(matches!(err, crate::error::Error::Validation(_)), "{err:?}");
    }
}

/// An adopted row unlocks verification of its own policy only, though in `Login`
/// mode the sibling's row has the same user and host.
#[test]
fn an_adopted_row_unlocks_only_its_own_policy() {
    let policy = policy("pg", selector_source());
    for repo in repos() {
        let route = repo.route().unwrap();
        let row = |name: &str| {
            let recorded = kopiur_api::identity::RecordedLookup::for_policy(
                &route,
                &kopiur_api::common::ResolvedIdentity {
                    username: name.into(),
                    hostname: "billing".into(),
                    source_path: Some("/pvc/data-0".into()),
                },
            )
            .unwrap();
            identity_key(&kopiur_api::common::ResolvedIdentity {
                username: recorded.username().into(),
                hostname: recorded.hostname().into(),
                source_path: recorded.path().map(String::from),
            })
        };
        let wanted = lookup_key(
            &recorded_lookup_for_path(&policy, "billing", &repo, Some("/pvc/data-0")).unwrap(),
        );
        assert_eq!(wanted, row("pg"));
        assert_ne!(wanted, row("redis"));
    }
}
