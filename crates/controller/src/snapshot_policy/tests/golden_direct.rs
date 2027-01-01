//! `SnapshotPolicy.status.resolved` on direct storage, byte for byte as it was
//! before snapshots could be recorded under another name.

use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, in_cluster_east, policy, selector_source, stream_source};

const GOLDEN: [(&str, &str); 7] = [
    (
        "pvc",
        r#"{"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"},"sources":[{"pvc":"billing/data","sourcePath":"/pvc/data"}]}"#,
    ),
    (
        "selector",
        r#"{"identity":{"username":"pg","hostname":"billing"},"sources":[{}]}"#,
    ),
    (
        "nfs root",
        r#"{"identity":{"username":"pg","hostname":"billing","sourcePath":"/"},"sources":[{"sourcePath":"/"}]}"#,
    ),
    (
        "stream",
        r#"{"identity":{"username":"pg","hostname":"billing","sourcePath":"/stream/dump.sql"},"sources":[{"sourcePath":"/stream/dump.sql"}]}"#,
    ),
    (
        "override",
        r#"{"identity":{"username":"pg","hostname":"billing","sourcePath":"/srv/a:b c"},"sources":[{"pvc":"billing/data","sourcePath":"/srv/a:b c"}]}"#,
    ),
    (
        "shared across clusters",
        r#"{"identity":{"username":"pg","hostname":"billing.east","sourcePath":"/pvc/data"},"sources":[{"pvc":"billing/data","sourcePath":"/pvc/data"}]}"#,
    ),
    (
        "no sources",
        r#"{"identity":{"username":"pg","hostname":"billing"}}"#,
    ),
];

const FAN_OUT: &str = r#"{"sources":[{"pvc":"billing/data","sourcePath":"/pvc/data"}],"repositories":[{"repository":{"kind":"Repository","name":"nas"},"identity":{"username":"pg","hostname":"billing","sourcePath":"/pvc/data"}},{"repository":{"kind":"Repository","name":"offsite"},"identity":{"username":"pg","hostname":"billing.east","sourcePath":"/pvc/data"}}]}"#;

#[test]
fn the_status_of_a_policy_on_direct_storage_is_unchanged() {
    let pvc = || json!([{ "pvc": { "name": "data" } }]);
    let target = |name: &str, sources, repo: io::ResolvedRepository| PolicyRepoTarget {
        rref: serde_json::from_value(json!({ "name": name })).unwrap(),
        resolved: resolve_config_identity(
            &policy("pg", sources),
            "billing",
            repo.identity_defaults.as_ref(),
        )
        .unwrap(),
        repo,
    };
    let runs = [
        (pvc(), direct_repo()),
        (selector_source(), direct_repo()),
        (
            json!([{ "nfs": { "server": "nas", "path": "/" } }]),
            direct_repo(),
        ),
        (stream_source(), direct_repo()),
        (
            json!([{ "pvc": { "name": "data" }, "sourcePathOverride": "/srv/a:b c" }]),
            direct_repo(),
        ),
        (pvc(), in_cluster_east(direct_repo())),
        (json!([]), direct_repo()),
    ];
    for ((sources, repo), (name, golden)) in runs.into_iter().zip(GOLDEN) {
        let mirror = resolved_policy_mirror(false, &[target("nas", sources, repo)]);
        assert_eq!(serde_json::to_string(&mirror).unwrap(), golden, "{name}");
    }
    let targets = [
        target("nas", pvc(), direct_repo()),
        target("offsite", pvc(), in_cluster_east(direct_repo())),
    ];
    let mirror = resolved_policy_mirror(true, &targets);
    assert_eq!(serde_json::to_string(&mirror).unwrap(), FAN_OUT);
}
