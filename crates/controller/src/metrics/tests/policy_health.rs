use super::*;

use opentelemetry::KeyValue;

/// The per-policy "latest" family reflects the newest Succeeded snapshot; a newer
/// Failed snapshot never displaces the older Succeeded winner.
#[test]
fn policy_last_backup_reflects_newest_succeeded() {
    let m = Metrics::new();
    let older = snapshot_cr(
        "apps",
        "db-1",
        Some("daily"),
        succeeded_status(100, 10, "2026-05-24T00:00:00Z"),
    );
    let newer = snapshot_cr(
        "apps",
        "db-2",
        Some("daily"),
        succeeded_status(200, 20, END_TIME),
    );
    // A Failed snapshot even newer than the Succeeded winner — must be ignored.
    let failed_newer = snapshot_cr(
        "apps",
        "db-3",
        Some("daily"),
        serde_json::json!({
            "phase": "Failed",
            "timing": { "endTime": "2027-01-01T00:00:00Z", "durationSeconds": 99 },
            "stats": { "sizeBytes": 999 },
        }),
    );
    let (_, repos, crepos, restores) = empty_stores();
    let snaps = make_store(vec![older, newer, failed_newer]);
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            ..ResourceStores::empty()
        },
    );

    let val = |metric: &str| -> String {
        text.lines()
            .find(|l| l.starts_with(&format!("{metric}{{")) && l.contains("policy=\"daily\""))
            .unwrap_or_else(|| panic!("missing {metric}: {text}"))
            .rsplit(' ')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(val("kopiur_policy_last_backup_size_bytes"), "200");
    assert_eq!(val("kopiur_policy_last_backup_duration_seconds"), "20");
    assert_eq!(
        val("kopiur_policy_last_backup_success_timestamp_seconds"),
        END_UNIX.to_string()
    );
}

/// Build a terminal Snapshot with an explicit creationTimestamp (issue #196
/// orders "last backup" by creation, since a Failed run may carry no endTime).
fn snap_created(name: &str, policy: &str, phase: &str, created: &str) -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": "apps", "creationTimestamp": created },
        "spec": { "policyRef": { "name": policy } },
        "status": { "phase": phase },
    }))
    .expect("valid Snapshot")
}

#[test]
fn policy_backup_health_reflects_latest_terminal_attempt() {
    // A discovered Snapshot (no policyRef) is excluded even though it's newest.
    let discovered: Snapshot = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "disc", "namespace": "apps", "creationTimestamp": "2026-06-01T00:00:00Z" },
        "spec": {},
        "status": { "phase": "Discovered" },
    }))
    .expect("valid");
    let snaps: Vec<Arc<Snapshot>> = vec![
        // policy "a": older Succeeded, newer Failed → the last attempt failed → 0.
        snap_created("a-1", "a", "Succeeded", "2026-05-01T00:00:00Z"),
        snap_created("a-2", "a", "Failed", "2026-05-02T00:00:00Z"),
        // policy "b": older Failed, newer Succeeded → recovered → 1.
        snap_created("b-1", "b", "Failed", "2026-05-01T00:00:00Z"),
        snap_created("b-2", "b", "Succeeded", "2026-05-02T00:00:00Z"),
        // policy "c": only Succeeded → 1.
        snap_created("c-1", "c", "Succeeded", "2026-05-01T00:00:00Z"),
        // policy "d": only a Running (non-terminal) run → absent (unknown).
        snap_created("d-1", "d", "Running", "2026-05-01T00:00:00Z"),
    ]
    .into_iter()
    .chain(std::iter::once(discovered))
    .map(Arc::new)
    .collect();

    let health = policy_backup_health(&snaps);
    assert_eq!(
        health,
        vec![
            PolicyHealth {
                namespace: "apps".into(),
                policy: "a".into(),
                repository: None,
                healthy: false
            },
            PolicyHealth {
                namespace: "apps".into(),
                policy: "b".into(),
                repository: None,
                healthy: true
            },
            PolicyHealth {
                namespace: "apps".into(),
                policy: "c".into(),
                repository: None,
                healthy: true
            },
        ]
    );
    // The user's question: "how many of my policies are OK?" — a count of states,
    // NOT a run count (which would grow with every scheduled fire).
    assert_eq!(health.iter().filter(|h| h.healthy).count(), 2);
}

/// A pinned (multi-repo fan-out) Snapshot: `snapshot_cr` plus the
/// mint-time `spec.repository` pin and an explicit creationTimestamp (the
/// health reduction orders by creation).
fn pinned_snapshot(
    name: &str,
    policy: &str,
    repo: &str,
    phase: &str,
    created: &str,
    end_time: &str,
) -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": "apps", "creationTimestamp": created },
        "spec": {
            "policyRef": { "name": policy },
            "repository": { "kind": "Repository", "name": repo, "namespace": "apps" },
        },
        "status": {
            "phase": phase,
            "timing": { "endTime": end_time, "durationSeconds": 1 },
            "stats": { "sizeBytes": 10 },
        },
    }))
    .expect("valid Snapshot")
}

#[test]
fn policy_attrs_unpinned_series_are_byte_identical_legacy_sets() {
    // The #368 continuity contract: an UNPINNED group's attribute set is
    // EXACTLY the legacy pair — same labels, same order, nothing appended —
    // so every existing single-repo series keeps its identity. A pinned
    // group appends `repository` and nothing else.
    let legacy = PolicyLatest {
        namespace: "apps".into(),
        policy: "daily".into(),
        repository: None,
        end_unix: 1,
        duration_seconds: None,
        size_bytes: None,
        files: None,
    };
    let attrs = policy_attrs(&legacy);
    assert_eq!(
        attrs,
        vec![
            KeyValue::new("namespace", "apps"),
            KeyValue::new("policy", "daily"),
        ],
        "unpinned attr set must be byte-identical to the pre-#368 pair"
    );
    let pinned = PolicyLatest {
        repository: Some("Repository/apps/nas".into()),
        ..legacy
    };
    assert_eq!(
        policy_attrs(&pinned),
        vec![
            KeyValue::new("namespace", "apps"),
            KeyValue::new("policy", "daily"),
            KeyValue::new("repository", "Repository/apps/nas"),
        ]
    );
    // Same contract for the population gauges' {namespace, name} sets.
    let pop = PolicySnapshots {
        namespace: "apps".into(),
        policy: "daily".into(),
        repository: None,
        live: 1,
        consecutive_failures: 0,
    };
    assert_eq!(
        policy_population_attrs(&pop),
        vec![
            KeyValue::new("namespace", "apps"),
            KeyValue::new("name", "daily"),
        ]
    );
}

#[test]
fn repo_b_failure_streak_survives_interleaved_repo_a_successes() {
    // Audit M3's interleaved-reset bug: with one flat per-policy group,
    // repo A's successes RESET the consecutive-failure streak repo B's
    // failures were building, so a permanently-failing repo B never crossed
    // the `>= 3` alert threshold. Per-(policy, repo-pin) grouping keeps
    // the streaks independent — this fails on the flat grouping.
    let t = |h: u32| format!("2026-08-05T{h:02}:00:00Z");
    let mut rows: Vec<Arc<Snapshot>> = Vec::new();
    for (i, h) in (1..=6).enumerate() {
        let (repo, phase) = if h % 2 == 1 {
            ("nas", "Succeeded")
        } else {
            ("offsite", "Failed")
        };
        rows.push(Arc::new(pinned_snapshot(
            &format!("r{i}"),
            "daily",
            repo,
            phase,
            &t(h),
            &t(h),
        )));
    }
    let counts = policy_snapshot_counts(&rows);
    let by_repo = |name: &str| {
        counts
            .iter()
            .find(|p| p.repository.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing group for {name}: {counts:?}"))
    };
    assert_eq!(
        by_repo("Repository/apps/offsite").consecutive_failures,
        3,
        "repo B's streak must accumulate despite repo A's interleaved successes"
    );
    assert_eq!(by_repo("Repository/apps/nas").consecutive_failures, 0);
    // ...and per-repo HEALTH is independent too: B unhealthy, A healthy.
    let health = policy_backup_health(&rows);
    let healthy_of = |name: &str| {
        health
            .iter()
            .find(|h| h.repository.as_deref() == Some(name))
            .unwrap()
            .healthy
    };
    assert!(healthy_of("Repository/apps/nas"));
    assert!(!healthy_of("Repository/apps/offsite"));
}

#[test]
fn pinned_rows_gain_repository_label_and_unpinned_series_stay_unlabeled() {
    // End-to-end through the exporter: a pinned row's per-policy series
    // carry `repository="…"`; an unpinned legacy row's series carry NO
    // repository label at all (series-identity continuity).
    let m = Metrics::new();
    let snaps = make_store(vec![
        snapshot_cr(
            "apps",
            "legacy-1",
            Some("legacy"),
            succeeded_status(100, 10, END_TIME),
        ),
        pinned_snapshot(
            "fan-1",
            "fan",
            "nas",
            "Succeeded",
            "2026-05-25T00:00:00Z",
            END_TIME,
        ),
    ]);
    let (_, repos, crepos, restores) = empty_stores();
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            ..ResourceStores::empty()
        },
    );
    let line = |policy: &str| -> &str {
        text.lines()
            .find(|l| {
                l.starts_with("kopiur_policy_last_backup_success_timestamp_seconds{")
                    && l.contains(&format!("policy=\"{policy}\""))
            })
            .unwrap_or_else(|| panic!("missing series for {policy}: {text}"))
    };
    assert!(
        line("fan").contains("repository=\"Repository/apps/nas\""),
        "pinned: {}",
        line("fan")
    );
    assert!(
        !line("legacy").contains("repository="),
        "unpinned series must stay label-free: {}",
        line("legacy")
    );
}

#[test]
fn policy_backup_health_gauge_exports_zero_and_one_per_policy() {
    let m = Metrics::new();
    let snaps = make_store(vec![
        snap_created("ok-1", "ok", "Succeeded", "2026-05-01T00:00:00Z"),
        snap_created("bad-1", "bad", "Failed", "2026-05-01T00:00:00Z"),
    ]);
    let (_, repos, crepos, restores) = empty_stores();
    let text = gather_with(
        &m,
        ResourceStores {
            snapshots: snaps.0,
            repositories: repos.0,
            cluster_repositories: crepos.0,
            restores: restores.0,
            ..ResourceStores::empty()
        },
    );
    let line = |policy: &str| -> String {
        text.lines()
            .find(|l| {
                l.starts_with("kopiur_snapshotpolicy_last_backup_success{")
                    && l.contains(&format!("policy=\"{policy}\""))
            })
            .unwrap_or_else(|| panic!("missing series for {policy}: {text}"))
            .rsplit(' ')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(line("ok"), "1");
    assert_eq!(line("bad"), "0");
}
