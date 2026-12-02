use super::*;
use kopiur_api::testutil::from_yaml;

mod repository_display;

#[test]
fn build_report_counts_in_flight_and_stalled() {
    let repo: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: default }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: pw, key: password } }
status: { phase: Ready, backend: filesystem }
"#,
    );
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: s1, namespace: default }
spec: { policyRef: { name: nightly } }
status: { phase: Running }
"#,
    );
    let inputs = StatusInputs {
        repositories: vec![repo],
        cluster_repositories: vec![],
        policies: vec![],
        schedules: vec![],
        snapshot_replications: None,
        snapshots: vec![snap],
        restores: vec![],
    };
    let report = build_report(&inputs, None);
    assert_eq!(report.repositories.len(), 1);
    assert_eq!(report.in_flight.snapshots, 1);
    assert!(report.snapshot_replications.is_empty());
}

/// A stalled row is dated by its own `Stalled` condition: when it went
/// wrong, not when the object was made.
#[test]
fn a_stalled_row_carries_when_it_stalled() {
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: s1, namespace: default }
spec: { policyRef: { name: nightly } }
status:
  phase: Failed
  conditions:
    - { type: Stalled, status: "True", reason: Terminal, message: kopia failed, lastTransitionTime: "2026-06-11T12:00:00Z" }
"#,
    );
    let inputs = StatusInputs {
        snapshots: vec![snap],
        ..StatusInputs::default()
    };
    let report = build_report(&inputs, None);
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(
        report.stalled[0].since.as_deref(),
        Some("2026-06-11T12:00:00+00:00")
    );
}

/// The `--repository` filter reaches every section at once: a repository
/// row, its policy, that policy's schedule, and the snapshots pinned to it
/// survive; everything belonging to the other repository is dropped.
#[test]
fn build_report_applies_the_repository_filter_across_sections() {
    let repos: Vec<Repository> = ["nas", "offsite"]
        .iter()
        .map(|name| {
            from_yaml(&format!(
                r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: {{ name: {name}, namespace: media }}
spec:
  backend: {{ filesystem: {{ path: /repo }} }}
  encryption: {{ passwordSecretRef: {{ name: pw, key: password }} }}
status: {{ phase: Ready, backend: filesystem }}
"#
            ))
        })
        .collect();
    let policies: Vec<SnapshotPolicy> = ["nas", "offsite"]
        .iter()
        .map(|repo| {
            from_yaml(&format!(
                r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: p-{repo}, namespace: media }}
spec:
  repository: {{ name: {repo} }}
  sources: [ {{ pvc: {{ name: data }} }} ]
"#
            ))
        })
        .collect();
    let schedules: Vec<SnapshotSchedule> = ["nas", "offsite"]
        .iter()
        .map(|repo| {
            from_yaml(&format!(
                r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: {{ name: s-{repo}, namespace: media }}
spec:
  policyRef: {{ name: p-{repo} }}
  schedule: {{ cron: "0 3 * * *" }}
"#
            ))
        })
        .collect();
    let snapshots: Vec<Snapshot> = ["nas", "offsite"]
        .iter()
        .map(|repo| {
            from_yaml(&format!(
                r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: snap-{repo}, namespace: media }}
spec: {{ policyRef: {{ name: p-{repo} }} }}
status:
  phase: Running
  resolved: {{ repository: {{ kind: Repository, name: {repo} }} }}
"#
            ))
        })
        .collect();
    let inputs = StatusInputs {
        repositories: repos,
        policies,
        schedules,
        snapshots,
        ..StatusInputs::default()
    };
    let filter = RepoFilter {
        uid: "uid-nas".into(),
        name: "nas".into(),
        kind: RepositoryKind::Repository,
        namespace: Some("media".into()),
    };

    let all = build_report(&inputs, None);
    assert_eq!(all.repositories.len(), 2);
    assert_eq!(all.in_flight.snapshots, 2);

    let filtered = build_report(&inputs, Some(&filter));
    assert_eq!(
        filtered
            .repositories
            .iter()
            .map(|r| &r.name)
            .collect::<Vec<_>>(),
        vec!["nas"]
    );
    assert_eq!(
        filtered
            .policies
            .iter()
            .map(|p| &p.name)
            .collect::<Vec<_>>(),
        vec!["p-nas"]
    );
    assert_eq!(
        filtered
            .schedules
            .iter()
            .map(|s| &s.name)
            .collect::<Vec<_>>(),
        vec!["s-nas"]
    );
    // Only the snapshot pinned to `nas` counts as in flight.
    assert_eq!(filtered.in_flight.snapshots, 1);
}

/// `CatalogStatus` is shared by both repository kinds, so one accessor
/// chain serves `Repository` and `ClusterRepository` alike — this pins the
/// field path `build_report` reads.
#[test]
fn the_discovered_count_comes_off_the_catalog_status_of_either_kind() {
    let repo: Repository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "creds" } }
        },
        "status": { "phase": "Ready", "catalog": { "discoveredBackupCount": 4 } },
    }))
    .expect("repository fixture");
    let cluster_repo: ClusterRepository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "ClusterRepository",
        "metadata": { "name": "offsite" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "creds", "namespace": "kopiur" } },
            "allowedNamespaces": { "all": true }
        },
        // Scanned, but nothing was there to materialize.
        "status": { "phase": "Ready", "catalog": { "discoveredBackupCount": 0 } },
    }))
    .expect("cluster repository fixture");
    // No catalog at all — never scanned.
    let unscanned: Repository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "fresh", "namespace": "media" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "creds" } }
        },
        "status": { "phase": "Ready" },
    }))
    .expect("repository fixture");

    // The accessor chain `build_report` uses, per kind.
    let ns_discovered = repo
        .status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.discovered_backup_count);
    let cluster_discovered = cluster_repo
        .status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.discovered_backup_count);
    let unscanned_discovered = unscanned
        .status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.discovered_backup_count);
    assert_eq!(ns_discovered, Some(4));
    // A scanned-but-empty repository reports `0`, distinct from never-scanned.
    assert_eq!(cluster_discovered, Some(0));
    assert_eq!(unscanned_discovered, None);

    let row = repo_row(
        "Repository",
        "nas".into(),
        Some("media".into()),
        Some("Ready".into()),
        Some("Filesystem".into()),
        "ReadWrite".into(),
        false,
        &[],
        None,
        None,
        ns_discovered,
        None,
    );
    assert_eq!(row.discovered, Some(4));
}

#[test]
fn replication_filter_matches_source_or_destination_ref() {
    let filter = RepoFilter {
        uid: "u1".into(),
        name: "nas".into(),
        kind: RepositoryKind::Repository,
        namespace: Some("media".into()),
    };
    let repl = |source: serde_json::Value, dest: serde_json::Value| -> SnapshotReplication {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "SnapshotReplication",
            "metadata": { "name": "r", "namespace": "media" },
            "spec": {
                "sourceRef": source,
                "destinationRef": dest,
                "schedule": { "cron": "0 6 * * *" },
            }
        }))
        .unwrap()
    };
    let other = serde_json::json!({ "kind": "ClusterRepository", "name": "offsite" });
    let nas = serde_json::json!({ "kind": "Repository", "name": "nas" });
    // Matches as source (ref ns absent = CR ns) and as destination.
    assert!(replication_matches(
        Some(&filter),
        &repl(nas.clone(), other.clone())
    ));
    assert!(replication_matches(
        Some(&filter),
        &repl(other.clone(), nas.clone())
    ));
    // The same repo name in ANOTHER namespace must not match.
    let elsewhere =
        serde_json::json!({ "kind": "Repository", "name": "nas", "namespace": "other" });
    assert!(!replication_matches(
        Some(&filter),
        &repl(elsewhere, other.clone())
    ));
    // No filter keeps everything.
    assert!(replication_matches(None, &repl(other.clone(), other)));
}

#[test]
fn policy_filter_matches_any_of_the_repository_set() {
    let filter = RepoFilter {
        uid: "u1".into(),
        name: "nas".into(),
        kind: RepositoryKind::Repository,
        namespace: Some("media".into()),
    };
    let policy = |repo_surface: serde_json::Value| -> SnapshotPolicy {
        let mut spec = serde_json::json!({
            "sources": [ { "pvc": { "name": "d" } } ],
        });
        spec.as_object_mut()
            .unwrap()
            .extend(repo_surface.as_object().unwrap().clone());
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "SnapshotPolicy",
            "metadata": { "name": "p", "namespace": "media" },
            "spec": spec,
        }))
        .unwrap()
    };
    // Single-repo: matches (ref ns absent = policy ns).
    assert!(policy_matches(
        Some(&filter),
        &policy(serde_json::json!({ "repository": { "name": "nas" } }))
    ));
    // Multi-repo: ANY-of over `spec.repositories` — the filtered repo may
    // be any member, so the policy shows up under every repo it targets.
    assert!(policy_matches(
        Some(&filter),
        &policy(serde_json::json!({ "repositories": [
                { "kind": "ClusterRepository", "name": "offsite" },
                { "name": "nas" },
            ] }))
    ));
    // …but not when no member matches (same name, wrong namespace).
    assert!(!policy_matches(
        Some(&filter),
        &policy(serde_json::json!({ "repositories": [
                { "name": "nas", "namespace": "other" },
                { "kind": "ClusterRepository", "name": "offsite" },
            ] }))
    ));
    // No filter keeps everything.
    assert!(policy_matches(
        None,
        &policy(serde_json::json!({ "repositories": [ { "name": "x" } ] }))
    ));
}

#[test]
fn restore_filter_matches_resolved_spec_or_kept_policy() {
    let filter = RepoFilter {
        uid: "u1".into(),
        name: "nas".into(),
        kind: RepositoryKind::Repository,
        namespace: Some("media".into()),
    };
    let kept: std::collections::BTreeSet<(String, String)> =
        [("media".to_string(), "nightly".to_string())].into();
    let restore = |v: serde_json::Value| -> Restore { serde_json::from_value(v).unwrap() };

    // Pinned resolved repository matches (ref ns absent = restore ns).
    let pinned = restore(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "media" },
        "spec": { "source": { "snapshotRef": { "name": "s" } }, "target": { "pvcRef": { "name": "d" } } },
        "status": { "resolved": { "repository": { "kind": "Repository", "name": "nas" } } }
    }));
    assert!(restore_matches(Some(&filter), &kept, &pinned));

    // fromPolicy source matches through the kept (namespace, name) key…
    let from_policy = restore(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "media" },
        "spec": { "source": { "fromPolicy": { "name": "nightly" } }, "target": { "pvcRef": { "name": "d" } } }
    }));
    assert!(restore_matches(Some(&filter), &kept, &from_policy));

    // …but the SAME policy name in another namespace must NOT match.
    let other_ns = restore(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "other" },
        "spec": { "source": { "fromPolicy": { "name": "nightly" } }, "target": { "pvcRef": { "name": "d" } } }
    }));
    assert!(!restore_matches(Some(&filter), &kept, &other_ns));

    // No filter keeps everything.
    assert!(restore_matches(None, &kept, &other_ns));
}

#[test]
fn in_flight_classification_is_exhaustive() {
    assert!(snapshot_in_flight(Some(&SnapshotPhase::Pending)));
    assert!(snapshot_in_flight(Some(&SnapshotPhase::Running)));
    assert!(!snapshot_in_flight(Some(&SnapshotPhase::Succeeded)));
    assert!(!snapshot_in_flight(Some(&SnapshotPhase::Discovered)));
    assert!(restore_in_flight(Some(&RestorePhase::Resolving)));
    assert!(!restore_in_flight(Some(&RestorePhase::Completed)));
    // A phase from a NEWER operator is surfaced as in-flight, never
    // silently dropped from the totals (#359 version-skew class).
    assert!(snapshot_in_flight(Some(&SnapshotPhase::Unknown(
        "Quiescing".into()
    ))));
    assert!(restore_in_flight(Some(&RestorePhase::Unknown(
        "Staging".into()
    ))));
}

/// X-6 / OPS-3: in-flight is exactly `!is_terminal` for every phase
/// (including `Deleting` and `Unknown`), and `None` is in flight.
#[test]
fn status_in_flight_matches_api_is_terminal_for_every_phase() {
    use kopiur_api::common::PhaseLabel as _;
    let unknown = SnapshotPhase::Unknown("x".into());
    for p in SnapshotPhase::ALL.iter().chain([&unknown]) {
        assert_eq!(snapshot_in_flight(Some(p)), !p.is_terminal(), "{p:?}");
    }
    let unknown = RestorePhase::Unknown("x".into());
    for p in RestorePhase::ALL.iter().chain([&unknown]) {
        assert_eq!(restore_in_flight(Some(p)), !p.is_terminal(), "{p:?}");
    }
    assert!(snapshot_in_flight(None));
    assert!(restore_in_flight(None));
    assert!(snapshot_in_flight(Some(&SnapshotPhase::Deleting)));
}

/// OPS-3: a Snapshot wedged in `Deleting` is in-flight work in the report.
#[test]
fn snapshot_in_flight_counts_deleting() {
    let snap: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: s1, namespace: default }
spec: { policyRef: { name: nightly } }
status: { phase: Deleting }
"#,
    );
    let inputs = StatusInputs {
        snapshots: vec![snap],
        ..StatusInputs::default()
    };
    assert_eq!(build_report(&inputs, None).in_flight.snapshots, 1);
}

/// OPS-4: one builder for every kind's stalled row — `Stalled=True` only.
#[test]
fn stalled_row_only_for_true_stalled_condition() {
    let snap = |status: &str| -> Snapshot {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: {{ name: s1, namespace: media }}
spec: {{ policyRef: {{ name: nightly }} }}
status:
  conditions:
    - {{ type: Stalled, status: "{status}", reason: R, message: stuck, lastTransitionTime: "2026-06-11T12:00:00Z" }}
"#
        ))
    };
    let conds = |s: &Snapshot| s.status.as_ref().unwrap().conditions.clone();
    let stalled = snap("True");
    let row = stalled_row("Snapshot", &stalled, &conds(&stalled)).expect("Stalled=True");
    assert_eq!(
        (row.kind.as_str(), row.object.as_str(), row.message.as_str()),
        ("Snapshot", "media/s1", "stuck")
    );
    assert_eq!(row.since.as_deref(), Some("2026-06-11T12:00:00+00:00"));
    let calm = snap("False");
    assert!(stalled_row("Snapshot", &calm, &conds(&calm)).is_none());
    assert!(stalled_row("Snapshot", &calm, &[]).is_none());
}
