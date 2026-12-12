use super::*;

#[test]
fn failed_snapshots_to_prune_keeps_newest_and_skips_non_failed() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    use kopiur_api::snapshot::{SnapshotPhase, SnapshotStatus, SnapshotTiming};

    fn snap(name: &str, phase: SnapshotPhase, end: &str) -> Snapshot {
        let mut s = Snapshot::new(
            name,
            SnapshotSpec {
                repository: None,
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        s.status = Some(SnapshotStatus {
            phase: Some(phase),
            timing: Some(SnapshotTiming {
                end_time: Some(end.into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        s
    }

    let a = snap("a", SnapshotPhase::Failed, "2026-01-01T01:00:00Z");
    let b = snap("b", SnapshotPhase::Failed, "2026-01-01T02:00:00Z");
    let c = snap("c", SnapshotPhase::Failed, "2026-01-01T03:00:00Z");
    // A Succeeded snapshot must never be pruned by the failure limit.
    let ok = snap("ok", SnapshotPhase::Succeeded, "2026-01-01T09:00:00Z");
    // An already-terminating Failed snapshot is skipped (don't re-delete).
    let mut term = snap("term", SnapshotPhase::Failed, "2026-01-01T00:00:00Z");
    term.metadata.deletion_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
    // DATA-SAFETY: a Failed snapshot that produced a kopia snapshot (e.g. an
    // afterSnapshot hook aborted after creation) must NEVER be pruned — deleting
    // it would destroy a real backup. Even though it's the oldest, it stays.
    let mut with_artifact = snap("kept", SnapshotPhase::Failed, "2025-12-31T00:00:00Z");
    with_artifact.status.as_mut().unwrap().snapshot = Some(kopiur_api::snapshot::SnapshotInfo {
        kopia_snapshot_id: "kabc123".into(),
        identity: kopiur_api::common::ResolvedIdentity {
            username: "u".into(),
            hostname: "h".into(),
            source_path: None,
        },
        description: None,
    });

    let all = vec![a, b, c, ok, term, with_artifact];
    // Keep the newest (c); prune the two older artifact-less failures; the
    // artifact-bearing "kept" is excluded entirely.
    let mut prune = failed_snapshots_to_prune(&all, 1, |_| true);
    prune.sort();
    assert_eq!(prune, vec!["a".to_string(), "b".to_string()]);
    // 0 → prune every artifact-less, non-terminating failure (NOT "kept").
    let mut prune0 = failed_snapshots_to_prune(&all, 0, |_| true);
    prune0.sort();
    assert_eq!(
        prune0,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
    assert!(
        !prune0.contains(&"kept".to_string()),
        "a Failed snapshot owning a kopia snapshot must never be pruned"
    );
    // Limit ≥ count → no-op.
    assert!(failed_snapshots_to_prune(&all, 10, |_| true).is_empty());
}

/// One SCHEDULE_LABEL population per reconcile (#382 M1): the same slice
/// must coherently serve BOTH the concurrency gate and the failed-history
/// prune — an unfinished run keeps `active=true` while the prune set from
/// the very same slice still selects the artifact-less older failures.
/// (Previously each consumer issued its own byte-identical LIST.)
#[test]
fn one_children_slice_serves_gate_and_prune_coherently() {
    use kopiur_api::snapshot::{SnapshotPhase, SnapshotStatus, SnapshotTiming};

    fn snap(name: &str, phase: SnapshotPhase, end: &str) -> Snapshot {
        let mut s = Snapshot::new(
            name,
            SnapshotSpec {
                repository: None,
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        s.status = Some(SnapshotStatus {
            phase: Some(phase),
            timing: Some(SnapshotTiming {
                end_time: Some(end.into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        s
    }

    let slice = vec![
        snap("running", SnapshotPhase::Running, "2026-01-01T04:00:00Z"),
        snap("fail-old", SnapshotPhase::Failed, "2026-01-01T01:00:00Z"),
        snap("fail-new", SnapshotPhase::Failed, "2026-01-01T02:00:00Z"),
    ];

    let runs = classify_active_runs(&slice);
    assert!(
        runs.active,
        "the Running row must hold the Forbid gate shut"
    );
    assert!(runs.unreadable.is_none());

    let prune = failed_snapshots_to_prune(&slice, 1, |_| true);
    assert_eq!(
        prune,
        vec!["fail-old".to_string()],
        "the same slice must still bound failure history (keep the newest Failed)"
    );
}

/// Multi-repo fan-out (#368): the failure-history bound is PER REPOSITORY
/// (spec-pin repo_key; unpinned = one bucket). Two properties: each repo
/// keeps `limit` of its own failures, and a flood of repo-B failures (an
/// outage) can never evict repo-A's rarer, still-diagnostic records.
#[test]
fn failed_snapshots_to_prune_buckets_per_repository_pin() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    use kopiur_api::snapshot::{SnapshotPhase, SnapshotStatus, SnapshotTiming};

    fn snap(name: &str, repo: Option<&str>, end: &str) -> Snapshot {
        let mut s = Snapshot::new(
            name,
            SnapshotSpec {
                repository: repo.map(|r| RepositoryRef {
                    kind: RepositoryKind::Repository,
                    name: r.into(),
                    namespace: Some("apps".into()),
                }),
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        s.metadata.namespace = Some("apps".into());
        s.status = Some(SnapshotStatus {
            phase: Some(SnapshotPhase::Failed),
            timing: Some(SnapshotTiming {
                end_time: Some(end.into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        s
    }

    // Repo A: two old failures. Repo B: a newer four-failure flood.
    let all = vec![
        snap("a1", Some("repo-a"), "2026-01-01T01:00:00Z"),
        snap("a2", Some("repo-a"), "2026-01-01T02:00:00Z"),
        snap("b1", Some("repo-b"), "2026-01-02T01:00:00Z"),
        snap("b2", Some("repo-b"), "2026-01-02T02:00:00Z"),
        snap("b3", Some("repo-b"), "2026-01-02T03:00:00Z"),
        snap("b4", Some("repo-b"), "2026-01-02T04:00:00Z"),
    ];
    let mut prune = failed_snapshots_to_prune(&all, 1, |_| true);
    prune.sort();
    // Each repo keeps ITS newest: a2 and b4 survive. Under the old flat
    // bound, limit 1 would have kept only b4 — repo B's outage flood
    // evicting every repo-A record.
    assert_eq!(prune, vec!["a1", "b1", "b2", "b3"]);

    // Unpinned rows are one flat bucket alongside the pinned ones.
    let mixed = vec![
        snap("u1", None, "2026-01-01T01:00:00Z"),
        snap("u2", None, "2026-01-01T02:00:00Z"),
        snap("b1", Some("repo-b"), "2026-01-02T01:00:00Z"),
    ];
    assert_eq!(failed_snapshots_to_prune(&mixed, 1, |_| true), vec!["u1"]);
}

fn labeled_child(ns: &str, name: &str, schedule: &str) -> Snapshot {
    let mut s: Snapshot = serde_json::from_value(serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": {
            "name": name, "namespace": ns, "uid": format!("uid-{ns}-{name}"),
            "labels": { (crate::consts::SCHEDULE_LABEL): schedule },
        },
        "spec": {},
    }))
    .expect("valid Snapshot fixture");
    s.status = Some(kopiur_api::snapshot::SnapshotStatus {
        phase: Some(SnapshotPhase::Failed),
        ..Default::default()
    });
    s
}

/// C4: the schedule-children population served from the install-scope-wide
/// store must filter namespace AND label — another namespace's same-named
/// schedule must not feed this schedule's Forbid gate, prune set, or
/// cascade propagation.
#[tokio::test]
async fn schedule_children_from_store_exclude_cross_namespace_intruders() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = logging_client(
        log.clone(),
        StatusCode::NOT_FOUND,
        serde_json::json!({ "kind": "Status", "code": 404 }),
    );
    let ctx = Context::test_context(client);
    prime_snapshot_store(
        &ctx,
        vec![
            labeled_child("team-a", "run-1", "nightly"),
            labeled_child("team-a", "run-2", "nightly"),
            // Same schedule NAME, another namespace: must not leak in.
            labeled_child("team-b", "intruder", "nightly"),
            labeled_child("team-a", "other-sched", "weekly"),
        ],
        true,
    );

    let mut got: Vec<String> = schedule_children(&ctx, "team-a", "nightly")
        .await
        .unwrap()
        .iter()
        .map(|s| s.name_any())
        .collect();
    got.sort();
    assert_eq!(got, vec!["run-1", "run-2"]);
    assert!(
        log.lock().unwrap().is_empty(),
        "a synced store serves the children with zero HTTP"
    );
}

/// C2: the failed-history prune executor live-verifies each store-selected
/// row before destruction — a vanished row is skipped: one GET, no
/// stamp-PATCH, no DELETE.
#[tokio::test]
async fn prune_failed_history_live_verifies_before_deleting() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = logging_client(
        log.clone(),
        StatusCode::NOT_FOUND,
        serde_json::json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "NotFound", "code": 404,
        }),
    );
    let ctx = Context::test_context(client);
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), "team-a");
    // Two artifact-less Failed rows over limit 0 → both selected.
    let children = vec![
        labeled_child("team-a", "fail-1", "nightly"),
        labeled_child("team-a", "fail-2", "nightly"),
    ];

    prune_failed_history(&api, "nightly", &children, Some(0), |_| true)
        .await
        .unwrap();
    let requests = log.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "exactly one verify GET per selected row, got {requests:?}"
    );
    assert!(
        requests.iter().all(|r| r.starts_with("GET ")),
        "vanished rows must produce NO stamp/delete traffic: {requests:?}"
    );
}

/// One terminal-time key for schedule pruning, policy pruning and the
/// consecutive-failures streak (CTL-B-7): `endTime`, falling back to the
/// creation timestamp when it is absent or unparseable, `None` when neither.
#[test]
fn terminal_time_prefers_end_time_then_creation() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    use kopiur_api::snapshot::{SnapshotStatus, SnapshotTiming};

    let with_end = |end: Option<&str>| {
        let mut s: Snapshot = serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": {"name": "s", "namespace": "ns"},
            "spec": {},
        }))
        .unwrap();
        s.status = Some(SnapshotStatus {
            timing: Some(SnapshotTiming {
                end_time: end.map(Into::into),
                ..Default::default()
            }),
            ..Default::default()
        });
        s
    };
    let created = "2026-01-01T00:00:00Z"
        .parse::<k8s_openapi::jiff::Timestamp>()
        .unwrap();
    let ts = |v: &str| Some(v.parse::<DateTime<Utc>>().unwrap());

    // endTime set (with an offset) wins over the creation timestamp.
    let mut s = with_end(Some("2026-01-02T03:00:00+01:00"));
    s.metadata.creation_timestamp = Some(Time(created));
    assert_eq!(snapshot_terminal_time(&s), ts("2026-01-02T02:00:00Z"));

    // A malformed endTime falls back to creation.
    let mut s = with_end(Some("not-a-time"));
    s.metadata.creation_timestamp = Some(Time(created));
    assert_eq!(snapshot_terminal_time(&s), ts("2026-01-01T00:00:00Z"));

    // Neither set → None.
    assert_eq!(snapshot_terminal_time(&with_end(None)), None);
}
