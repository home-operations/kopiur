//! List filtering, sorting and pagination, and the problems a bad filter gets.

use super::*;

#[test]
fn a_sorted_list_is_paged_after_it_is_sorted() {
    let q: SnapshotQuery = serde_json::from_value(serde_json::json!({
        "sort": "-size",
        "offset": 1,
        "limit": 2,
    }))
    .expect("sort is a query parameter");
    let rows: Vec<SnapshotRow> = [("a", 1), ("b", 30), ("c", 20), ("d", 10)]
        .iter()
        .map(|(name, size)| {
            serde_json::from_value(serde_json::json!({
                "namespace": "media", "name": name, "pinned": false, "sizeBytes": size,
            }))
            .unwrap()
        })
        .collect();
    let page = sorted_page(rows, &q).expect("a known sort");
    let names: Vec<&str> = page.items.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        ["c", "d"],
        "page two of largest-first, not of the default order"
    );
    assert!(
        sorted_page(
            Vec::new(),
            &SnapshotQuery {
                sort: Some("nope".into()),
                ..SnapshotQuery::default()
            }
        )
        .is_err()
    );
}

#[test]
fn phase_filters_accept_the_wire_names_and_unknown() {
    assert_eq!(
        parse_phase("succeeded"),
        Some(PhaseFilter::Exactly(SnapshotPhase::Succeeded))
    );
    assert_eq!(
        parse_phase("unchanged"),
        Some(PhaseFilter::Exactly(SnapshotPhase::Unchanged)),
        "#351's phase must be filterable, not invisible"
    );
    assert_eq!(parse_phase("unknown"), Some(PhaseFilter::Unrecognized));
    assert_eq!(parse_phase("Succeeded"), None, "the wire name is camelCase");
    assert_eq!(parse_phase("nonsense"), None);
}

#[test]
fn the_unknown_phase_filter_selects_exactly_the_unrecognized_rows() {
    let odd = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: odd, namespace: media }
spec: {}
status: { phase: Quiescing }
"#,
    );
    let normal = nightly_run("nightly-1", "2026-09-08T02:00:00Z", "Succeeded");
    // Not reconciled yet, with and without a status: the overview counts both as
    // unknown, so the filter its number links to has to find them.
    let bare = |name: &str, status: &str| {
        snapshot(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: {name}, namespace: media }}
spec: {{}}
{status}
"#
        ))
    };
    let all = vec![
        odd.clone(),
        normal.clone(),
        bare("no-status", ""),
        bare("no-phase", "status: {}"),
    ];
    assert_eq!(
        all.iter()
            .filter(|s| crate::api::overview::snapshot_health(s)
                == kopiur_ui_model::graph::Health::Unknown)
            .count(),
        3
    );

    let unrecognized = filter_rows(
        &all,
        &ParsedFilter {
            phases: vec![PhaseFilter::Unrecognized],
            ..Default::default()
        },
    );
    let mut found = names(&unrecognized);
    found.sort_unstable();
    assert_eq!(found, ["no-phase", "no-status", "odd"]);

    let succeeded = filter_rows(
        &all,
        &ParsedFilter {
            phases: vec![PhaseFilter::Exactly(SnapshotPhase::Succeeded)],
            ..Default::default()
        },
    );
    assert_eq!(succeeded.len(), 1);
    assert_eq!(succeeded[0].metadata.name.as_deref(), Some("nightly-1"));
}

fn names(rows: &[Arc<Snapshot>]) -> Vec<&str> {
    rows.iter()
        .filter_map(|s| s.metadata.name.as_deref())
        .collect()
}

#[test]
fn q_matches_names_case_insensitively_and_literally() {
    let all = vec![
        nightly_run("app-data-manual", "2026-10-07T01:00:00Z", "Succeeded"),
        nightly_run("postgres-nightly-1", "2026-10-07T02:00:00Z", "Succeeded"),
        nightly_run("100%-done", "2026-10-07T03:00:00Z", "Succeeded"),
    ];
    let by = |q: &str| ParsedFilter {
        name: name_filter(Some(q)),
        ..Default::default()
    };
    assert_eq!(names(&filter_rows(&all, &by("APP"))), ["app-data-manual"]);
    assert_eq!(
        names(&filter_rows(&all, &by("%"))),
        ["100%-done"],
        "matched literally, not as a pattern"
    );
    assert_eq!(
        filter_rows(&all, &by("   ")).len(),
        3,
        "a blank q is no filter"
    );
    assert_eq!(name_filter(None), None);
    assert_eq!(name_filter(Some("")), None);
}

/// The list-too-large cap is applied to the *matched* set, so a search can
/// bring a cluster with more snapshots than the cap back under it.
#[test]
fn q_narrows_before_the_cap_is_counted() {
    let all: Vec<_> = (0..20)
        .map(|i| nightly_run(&format!("run-{i:02}"), "2026-10-07T01:00:00Z", "Succeeded"))
        .chain([nightly_run("needle", "2026-10-07T01:00:00Z", "Succeeded")])
        .collect();
    let filter = ParsedFilter {
        name: name_filter(Some("needle")),
        ..Default::default()
    };
    assert_eq!(filter_rows(&all, &filter).len(), 1);
}

#[test]
fn filters_compose_and_the_result_is_newest_first() {
    let older = nightly_run("nightly-1", "2026-09-06T02:00:00Z", "Succeeded");
    let newer = nightly_run("nightly-2", "2026-09-08T02:00:00Z", "Succeeded");
    let failed = nightly_run("nightly-3", "2026-09-07T02:00:00Z", "Failed");
    let other_policy = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: weekly-1
  namespace: media
  labels: { "kopiur.home-operations.com/config": weekly }
spec: { policyRef: { name: weekly } }
status:
  phase: Succeeded
  origin: manual
  timing: { startTime: "2026-09-09T02:00:00Z" }
"#,
    );
    let all = vec![older, newer, failed, other_policy];

    let rows = filter_rows(&all, &ParsedFilter::default());
    let names: Vec<&str> = rows
        .iter()
        .map(|s| s.metadata.name.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        vec!["weekly-1", "nightly-2", "nightly-3", "nightly-1"],
        "newest run first"
    );

    let scoped = filter_rows(
        &all,
        &ParsedFilter {
            policies: vec!["nightly".into()],
            origins: vec![Origin::Scheduled],
            phases: vec![PhaseFilter::Exactly(SnapshotPhase::Succeeded)],
            ..Default::default()
        },
    );
    let names: Vec<&str> = scoped
        .iter()
        .map(|s| s.metadata.name.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(names, vec!["nightly-2", "nightly-1"]);
}

#[test]
fn list_values_split_on_commas_trim_and_keep_each_once() {
    assert_eq!(list_values(None), Vec::<&str>::new());
    assert_eq!(list_values(Some("")), Vec::<&str>::new());
    assert_eq!(
        list_values(Some(" nightly, weekly ,,nightly")),
        ["nightly", "weekly"]
    );
}

#[test]
fn a_repository_entry_is_bare_or_qualified_the_way_rows_show_it() {
    assert_eq!(parse_repo_entry("nas"), Some(RepoEntry::Bare("nas")));
    assert_eq!(
        parse_repo_entry("Repository/media/nas"),
        Some(RepoEntry::Namespaced {
            namespace: "media",
            name: "nas"
        })
    );
    assert_eq!(
        parse_repo_entry("ClusterRepository/shared"),
        Some(RepoEntry::Cluster { name: "shared" })
    );
    for refused in [
        "Repository/nas",
        "ClusterRepository/a/b",
        "Repository//nas",
        "Other/media/nas",
    ] {
        assert_eq!(parse_repo_entry(refused), None, "{refused}");
    }
    // The form a row carries is one this filter reads back.
    let row = view_row(&nightly_run(
        "nightly-1",
        "2026-09-08T02:00:00Z",
        "Succeeded",
    ));
    let shown = row.repository.unwrap_or_default();
    assert!(matches!(
        parse_repo_entry(&shown),
        Some(RepoEntry::Namespaced { .. })
    ));
}

#[test]
fn several_values_of_one_filter_match_any_and_different_filters_all() {
    let nightly = nightly_run("nightly-1", "2026-09-08T02:00:00Z", "Succeeded");
    let failed = nightly_run("nightly-2", "2026-09-07T02:00:00Z", "Failed");
    let running = nightly_run("nightly-3", "2026-09-06T02:00:00Z", "Running");
    let weekly = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: weekly-1
  namespace: media
  labels: { "kopiur.home-operations.com/config": weekly }
spec: { policyRef: { name: weekly } }
status: { phase: Failed, timing: { startTime: "2026-09-05T02:00:00Z" } }
"#,
    );
    let all = vec![nightly, failed, running, weekly];
    let phases = vec![
        PhaseFilter::Exactly(SnapshotPhase::Succeeded),
        PhaseFilter::Exactly(SnapshotPhase::Failed),
    ];
    let any_phase = filter_rows(
        &all,
        &ParsedFilter {
            phases: phases.clone(),
            ..Default::default()
        },
    );
    assert_eq!(names(&any_phase), ["nightly-1", "nightly-2", "weekly-1"]);

    let both = filter_rows(
        &all,
        &ParsedFilter {
            policies: vec!["nightly".into(), "monthly".into()],
            phases,
            ..Default::default()
        },
    );
    assert_eq!(names(&both), ["nightly-1", "nightly-2"]);
}

#[test]
fn a_repository_filter_matches_the_pin_and_the_discovered_label() {
    let pinned = nightly_run("nightly-1", "2026-09-08T02:00:00Z", "Succeeded");
    let labelled = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: found-1
  namespace: media
  labels: { "kopiur.home-operations.com/repository-uid": uid-nas }
spec: {}
status: { phase: Discovered, origin: discovered }
"#,
    );
    let elsewhere = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: other-1, namespace: media }
spec: {}
status:
  phase: Succeeded
  resolved: { repository: { kind: Repository, name: elsewhere, namespace: media } }
"#,
    );
    let filter = ParsedFilter {
        repositories: vec![RepoFilter {
            uid: "uid-nas".into(),
            name: "nas".into(),
            kind: RepositoryKind::Repository,
            namespace: Some("media".into()),
        }],
        ..Default::default()
    };
    let rows = filter_rows(&[pinned, labelled, elsewhere], &filter);
    let mut names: Vec<&str> = rows
        .iter()
        .map(|s| s.metadata.name.as_deref().unwrap_or_default())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["found-1", "nightly-1"]);
}

#[test]
fn pagination_windows_the_filtered_set() {
    let rows: Vec<SnapshotRow> = (0..7)
        .map(|i| {
            view_row(&nightly_run(
                &format!("n-{i}"),
                "2026-09-08T02:00:00Z",
                "Succeeded",
            ))
        })
        .collect();
    let page = paginate(rows, 5, 50);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.total, 7);
}

#[test]
fn the_filter_problems_name_the_values_that_would_work() {
    let origin = bad_origin("nope");
    assert_eq!(origin.0.status, 400);
    assert!(origin.0.fix.contains("scheduled"), "got {}", origin.0.fix);

    let phase = bad_phase("Succeeded");
    assert_eq!(phase.0.status, 400);
    assert!(
        phase.0.fix.contains("succeeded") && phase.0.fix.contains("unknown"),
        "got {}",
        phase.0.fix
    );

    let ns = repository_namespace_required();
    assert_eq!(ns.0.status, 400);
    assert!(ns.0.fix.contains("repositoryNamespace"));
}
