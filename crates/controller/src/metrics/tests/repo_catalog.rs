use super::*;

#[test]
fn repo_catalog_sets_snapshot_discovered_and_foreign_gauges() {
    let m = Metrics::new();
    let repo = with_uid(repository_cr("apps", "nas", "Ready"), "u");
    m.set_repo_catalog(&repo, Some(42), Some(7), Some(3));
    let text = gather_with(&m, coverage_stores(vec![repo], vec![]));
    let find = |metric: &str| -> String {
        text.lines()
            .find(|l| l.starts_with(&format!("{metric}{{")) && l.contains("name=\"nas\""))
            .unwrap_or_else(|| panic!("missing {metric}: {text}"))
            .to_string()
    };
    assert!(
        find("kopiur_repo_snapshot_count")
            .trim_end()
            .ends_with(" 42")
    );
    assert!(
        find("kopiur_repo_discovered_snapshots")
            .trim_end()
            .ends_with(" 7")
    );
    assert!(
        find("kopiur_repo_foreign_snapshots")
            .trim_end()
            .ends_with(" 3")
    );
}

#[test]
fn repo_catalog_omits_the_foreign_gauge_series_when_unset() {
    // A `None` foreign count (e.g. a repository predating this metric, or one
    // with no cluster identity) must not fabricate a 0-valued series.
    let m = Metrics::new();
    let repo = with_uid(repository_cr("apps", "nas", "Ready"), "u");
    m.set_repo_catalog(&repo, Some(1), Some(0), None);
    let text = gather_with(&m, coverage_stores(vec![repo], vec![]));
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("kopiur_repo_foreign_snapshots{") && l.contains("name=\"nas\"")),
        "{text}"
    );
}

/// Every `kopiur_repo_catalog_coverage` line for `name="nas"`, as
/// `state -> value`.
fn coverage_series(text: &str) -> std::collections::BTreeMap<String, String> {
    text.lines()
        .filter(|l| l.starts_with("kopiur_repo_catalog_coverage{") && l.contains("name=\"nas\""))
        .map(|l| {
            let state = l
                .split("state=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .unwrap_or_else(|| panic!("no state label: {l}"))
                .to_string();
            let value = l.trim_end().rsplit(' ').next().unwrap().to_string();
            (state, value)
        })
        .collect()
}

fn expect_states(text: &str, want: &[(&str, &str)]) {
    let got = coverage_series(text);
    let want: std::collections::BTreeMap<String, String> = want
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert_eq!(got, want, "{text}");
}

fn coverage_stores(repos: Vec<Repository>, crepos: Vec<ClusterRepository>) -> ResourceStores {
    let (snaps, _, _, restores) = empty_stores();
    ResourceStores {
        snapshots: snaps.0,
        repositories: make_store(repos).0,
        cluster_repositories: make_store(crepos).0,
        restores: restores.0,
        ..ResourceStores::empty()
    }
}

#[test]
fn repo_catalog_coverage_emits_only_the_active_state_from_the_store() {
    let m = Metrics::new();
    let text = gather_with(
        &m,
        coverage_stores(
            vec![repository_cr_with_status(
                "apps",
                "nas",
                serde_json::json!({ "phase": "Ready", "catalog": { "coverage": "Partial" } }),
            )],
            vec![],
        ),
    );
    // Lowercase state label, value 1, and no 0-valued series for the other
    // states (the store-backed convention, same as kopiur_resource_phase).
    expect_states(&text, &[("partial", "1")]);
    assert!(text.contains("namespace=\"apps\""), "{text}");
}

#[test]
fn repo_catalog_coverage_series_exists_iff_the_repository_does() {
    // No stale `state="partial"} 1` can outlive a deleted repository: the
    // series is derived from the store on every scrape.
    let m = Metrics::new();
    let text = gather_with(&m, coverage_stores(vec![], vec![]));
    expect_states(&text, &[]);
}

#[test]
fn repo_catalog_coverage_covers_cluster_repositories_with_an_empty_namespace() {
    let m = Metrics::new();
    let text = gather_with(
        &m,
        coverage_stores(
            vec![],
            vec![cluster_repository_cr_with_status(
                "nas",
                serde_json::json!({ "phase": "Ready", "catalog": { "coverage": "Capped" } }),
            )],
        ),
    );
    expect_states(&text, &[("capped", "1")]);
    assert!(text.contains("namespace=\"\""), "{text}");
}

#[test]
fn repo_catalog_coverage_is_absent_when_unscanned_or_unknown() {
    // Never scanned (no coverage) and a newer operator's value both emit
    // nothing — an Unknown string must not mint an unbounded label.
    let m = Metrics::new();
    let text = gather_with(
        &m,
        coverage_stores(
            vec![
                repository_cr_with_status("apps", "nas", serde_json::json!({ "phase": "Ready" })),
                repository_cr_with_status(
                    "apps",
                    "nas2",
                    serde_json::json!({ "phase": "Ready", "catalog": { "coverage": "Sampled" } }),
                ),
            ],
            vec![],
        ),
    );
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("kopiur_repo_catalog_coverage{")),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("sampled"), "{text}");
}
