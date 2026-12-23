use super::*;
use chrono::TimeZone;
use kopiur_api::testutil::from_yaml;

const SUCCEEDED_SNAPSHOT: &str = r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-20260611
  namespace: media
  creationTimestamp: "2026-06-11T03:00:00Z"
  labels:
    kopiur.home-operations.com/origin: scheduled
    kopiur.home-operations.com/config: nightly
spec:
  policyRef:
    name: nightly
  deletionPolicy: Delete
status:
  phase: Succeeded
  origin: scheduled
  snapshot:
    kopiaSnapshotID: a1b2c3d4e5f6
    identity:
      username: nightly
      hostname: media
      sourcePath: /pvc/data
  timing:
    startTime: "2026-06-11T03:00:12Z"
    endTime: "2026-06-11T03:05:12Z"
    durationSeconds: 300
  stats:
    sizeBytes: 5368709120
    filesNew: 10
    filesModified: 5
    filesUnchanged: 985
  resolved:
    repository:
      kind: Repository
      name: nas
"#;

#[test]
fn selector_combines_policy_and_origin_labels() {
    let mut filter = SnapshotListFilter::default();
    assert_eq!(label_selector(&filter), None);
    filter.policy = Some("nightly".into());
    filter.origin = Some(Origin::Discovered);
    assert_eq!(
        label_selector(&filter).unwrap(),
        "kopiur.home-operations.com/config=nightly,kopiur.home-operations.com/origin=discovered"
    );
}

#[test]
fn repository_filter_matches_via_uid_label_or_resolved_ref() {
    let produced: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    let filter = RepoFilter {
        uid: "repo-uid-1".into(),
        name: "nas".into(),
        kind: RepositoryKind::Repository,
        namespace: Some("media".into()),
    };
    // Produced snapshot: matches through status.resolved.repository
    // (ref namespace absent = the snapshot's own namespace).
    assert!(matches_repository(&produced, &filter));

    // Same repo name in a different namespace must NOT match.
    let other_ns = RepoFilter {
        namespace: Some("other".into()),
        ..filter.clone()
    };
    assert!(!matches_repository(&produced, &other_ns));

    // A ClusterRepository filter of the same name must NOT match either.
    let cluster = RepoFilter {
        kind: RepositoryKind::ClusterRepository,
        namespace: None,
        ..filter.clone()
    };
    assert!(!matches_repository(&produced, &cluster));

    // Discovered snapshot: matches through the repository-uid label.
    let discovered: Snapshot = from_yaml(
        r#"
metadata:
  name: discovered-1
  namespace: media
  labels:
    kopiur.home-operations.com/repository-uid: repo-uid-1
spec: {}
"#,
    );
    assert!(matches_repository(&discovered, &filter));
    let wrong_uid = RepoFilter {
        uid: "other-uid".into(),
        ..filter
    };
    assert!(!matches_repository(&discovered, &wrong_uid));
}

#[test]
fn sort_key_prefers_start_time_and_falls_back_to_creation() {
    let with_start: Snapshot = from_yaml(SUCCEEDED_SNAPSHOT);
    assert_eq!(
        sort_key(&with_start),
        Utc.with_ymd_and_hms(2026, 6, 11, 3, 0, 12).unwrap()
    );
    let pending: Snapshot = from_yaml(
        r#"
metadata:
  name: pending-1
  creationTimestamp: "2026-06-10T00:00:00Z"
spec: {}
"#,
    );
    assert_eq!(
        sort_key(&pending),
        Utc.with_ymd_and_hms(2026, 6, 10, 0, 0, 0).unwrap()
    );
}

/// The two halves of one query must select the same rows. `label_selector`
/// goes to the apiserver; `matches_filter` runs over an object a cache
/// already holds. A caller that cannot push the selector server-side (the
/// web UI in cache mode) has to get the same answer, so the agreement is
/// asserted rather than assumed.
#[test]
fn label_selector_and_matches_filter_agree() {
    let labelled: Snapshot = from_yaml(
        r#"
metadata:
  name: nightly-1
  labels:
    kopiur.home-operations.com/config: nightly
    kopiur.home-operations.com/origin: scheduled
spec: {}
"#,
    );
    let other_policy: Snapshot = from_yaml(
        r#"
metadata:
  name: weekly-1
  labels:
    kopiur.home-operations.com/config: weekly
    kopiur.home-operations.com/origin: scheduled
spec: {}
"#,
    );
    let unlabelled: Snapshot = from_yaml(
        r#"
metadata: { name: found-1 }
spec: {}
"#,
    );

    // Every filter shape the CLI's flags can build, against every fixture.
    let filters = [
        SnapshotListFilter::default(),
        SnapshotListFilter {
            policy: Some("nightly".into()),
            origin: None,
        },
        SnapshotListFilter {
            policy: None,
            origin: Some(Origin::Scheduled),
        },
        SnapshotListFilter {
            policy: Some("nightly".into()),
            origin: Some(Origin::Scheduled),
        },
        SnapshotListFilter {
            policy: Some("nightly".into()),
            origin: Some(Origin::Manual),
        },
    ];

    for filter in &filters {
        for snap in [&labelled, &other_policy, &unlabelled] {
            let selector = label_selector(filter);
            // What the apiserver would do with that selector, spelled out:
            // every `k=v` term must be present on the object.
            let server_side = selector.as_deref().is_none_or(|s| {
                s.split(',').all(|term| {
                    let (k, v) = term.split_once('=').expect("terms are k=v");
                    snap.metadata
                        .labels
                        .as_ref()
                        .and_then(|l| l.get(k))
                        .map(String::as_str)
                        == Some(v)
                })
            });
            assert_eq!(
                matches_filter(snap, filter),
                server_side,
                "client-side and server-side disagree for {:?} on {:?}",
                filter,
                snap.metadata.name
            );
        }
    }
}

#[test]
fn policy_of_prefers_the_spec_reference_over_the_label() {
    // The two disagree only mid-adoption, when the controller has rewritten
    // the label but the user's spec still says what they asked for.
    let both: Snapshot = from_yaml(
        r#"
metadata:
  name: adopted-1
  labels:
    kopiur.home-operations.com/config: relabelled
spec:
  policyRef: { name: as-written }
"#,
    );
    assert_eq!(policy_of(&both), Some(PolicyOf::Named("as-written")));

    let label_only: Snapshot = from_yaml(
        r#"
metadata:
  name: adopted-2
  labels:
    kopiur.home-operations.com/config: nightly
spec: {}
"#,
    );
    assert_eq!(policy_of(&label_only), Some(PolicyOf::Named("nightly")));

    let neither: Snapshot = from_yaml(
        r#"
metadata: { name: found-1 }
spec: {}
"#,
    );
    assert_eq!(
        policy_of(&neither),
        None,
        "a discovered snapshot no policy claims has no policy to show"
    );
}

/// OPS-1 / X-4: `RepoFilter::matches_ref` IS `RepositoryRef::resolves_to` for
/// an absent or explicit ref namespace × both kinds.
#[test]
fn matches_ref_equals_resolves_to() {
    let filters = [
        RepoFilter {
            uid: "u1".into(),
            name: "nas".into(),
            kind: RepositoryKind::Repository,
            namespace: Some("media".into()),
        },
        RepoFilter {
            uid: "u2".into(),
            name: "nas".into(),
            kind: RepositoryKind::ClusterRepository,
            namespace: None,
        },
    ];
    for f in &filters {
        for kind in [
            RepositoryKind::Repository,
            RepositoryKind::ClusterRepository,
        ] {
            for ref_ns in [None, Some("media"), Some("apps")] {
                for name in ["nas", "other"] {
                    let rref = RepositoryRef {
                        kind,
                        name: name.into(),
                        namespace: ref_ns.map(Into::into),
                    };
                    for owner in [None, Some("media"), Some("apps")] {
                        assert_eq!(
                            f.matches_ref(&rref, owner),
                            rref.resolves_to(
                                owner.unwrap_or_default(),
                                f.kind,
                                &f.name,
                                f.namespace.as_deref()
                            ),
                            "{f:?} {rref:?} owner={owner:?}"
                        );
                    }
                }
            }
        }
    }
    // The shapes that matter, spelled out.
    let repo = &filters[0];
    let rref = |ns: Option<&str>| RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: ns.map(Into::into),
    };
    assert!(repo.matches_ref(&rref(None), Some("media")));
    assert!(!repo.matches_ref(&rref(None), Some("apps")));
    assert!(repo.matches_ref(&rref(Some("media")), Some("apps")));
}

#[test]
fn newest_first_breaks_ties_by_name_then_namespace() {
    let snap = |ns: &str, name: &str, start: &str| -> Snapshot {
        from_yaml(&format!(
            r#"
metadata: {{ name: {name}, namespace: {ns} }}
spec: {{}}
status:
  timing: {{ startTime: "{start}" }}
"#
        ))
    };
    let tie = "2026-06-11T03:00:00Z";
    let mut snaps = [
        snap("b", "a", tie),
        snap("a", "b", tie),
        snap("a", "a", tie),
        // Newer: sorts first whatever its name.
        snap("z", "z", "2026-06-11T03:00:01Z"),
    ];
    snaps.sort_by(newest_first);
    let order: Vec<(String, String)> = snaps
        .iter()
        .map(|s| {
            (
                s.metadata.namespace.clone().unwrap_or_default(),
                s.metadata.name.clone().unwrap_or_default(),
            )
        })
        .collect();
    let want = [("z", "z"), ("a", "a"), ("b", "a"), ("a", "b")]
        .map(|(ns, n)| (ns.to_string(), n.to_string()));
    assert_eq!(order, want);
}
