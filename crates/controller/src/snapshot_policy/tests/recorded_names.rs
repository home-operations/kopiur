//! A policy over several repositories that record it under different names.

use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, policy, server_repo};

/// One policy, a direct repository and a server in each mode: every copy keeps its
/// own name, and status keeps what the policy calls itself.
#[test]
fn each_repository_records_its_own_name_and_status_keeps_the_policys() {
    let config = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    let mut targets = Vec::new();
    for (name, repo, recorded) in [
        ("nas", direct_repo(), "pg@billing:/pvc/data"),
        ("shared", server_repo("PerPolicy"), "pg@billing:/pvc/data"),
        (
            "offsite",
            server_repo("Login"),
            "kopiur@cluster-a:/billing/pg/pvc/data",
        ),
    ] {
        let lookup = recorded_lookup_for_path(&config, "billing", &repo, None).unwrap();
        assert_eq!(
            format!(
                "{}@{}:{}",
                lookup.username(),
                lookup.hostname(),
                lookup.path().unwrap()
            ),
            recorded,
            "{name}"
        );
        targets.push(PolicyRepoTarget {
            rref: serde_json::from_value(json!({ "name": name })).unwrap(),
            resolved: resolve_config_identity(&config, "billing", repo.identity_defaults.as_ref())
                .unwrap(),
            repo,
        });
    }
    let own = json!({ "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data" });
    let mirror = serde_json::to_value(resolved_policy_mirror(true, &targets)).unwrap();
    for entry in mirror["repositories"].as_array().unwrap() {
        assert_eq!(entry["identity"], own, "{entry}");
    }
    let single = serde_json::to_string(&resolved_policy_mirror(false, &targets)).unwrap();
    assert_eq!(
        single,
        r#"{"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"},"sources":[{"pvc":"billing/data","sourcePath":"/pvc/data"}]}"#
    );
}

/// The verify gate looks for a member's adopted snapshots by the name each
/// repository recorded them under. Any other name matches no row, or a sibling
/// policy's.
#[test]
fn the_verify_gate_asks_each_repository_for_its_own_name() {
    let config = policy("pg", crate::test_fixtures::selector_source());
    let members = [crate::verification::VerifyMember {
        source_path: Some("/pvc/data-0".into()),
        member_tag: Some("billing/data-0".into()),
    }];
    for (repo, user, host, path) in [
        (direct_repo(), "pg", "billing", "/pvc/data-0"),
        (server_repo("PerPolicy"), "pg", "billing", "/pvc/data-0"),
        (
            server_repo("Login"),
            "kopiur",
            "cluster-a",
            "/billing/pg/pvc/data-0",
        ),
    ] {
        let target = PolicyRepoTarget {
            rref: serde_json::from_value(json!({ "name": "nas" })).unwrap(),
            resolved: resolve_config_identity(&config, "billing", None).unwrap(),
            repo,
        };
        let inputs = VerifyCellInputs {
            backups: &[],
            repo_key: None,
            repo_has_successful: false,
        };
        let cells = verify_verify_cells(&config, "billing", &target, &members, inputs).unwrap();
        assert_eq!(
            cells,
            [(false, (user.into(), host.into(), Some(path.into())))]
        );
    }
}
