use super::*;

/// keepLatest-style bucketing keeps N EACH per (source, repo) for a pinned
/// multi-repo population — the N repositories are independent captures.
#[test]
fn multi_repo_retention_keeps_n_per_source_repo_bucket() {
    let backups = vec![
        pin(succeeded_backup("a-old", at(2026, 5, 1)), "repo-a"),
        pin(succeeded_backup("a-new", at(2026, 5, 2)), "repo-a"),
        pin(succeeded_backup("b-old", at(2026, 5, 1)), "repo-b"),
        pin(succeeded_backup("b-new", at(2026, 5, 2)), "repo-b"),
    ];
    // keepLatest: 1, multi-repo buckets: each repo keeps ITS newest.
    let mut del = backups_to_delete(&backups, &policy(Some(1), None), true);
    del.sort();
    assert_eq!(del, vec!["a-old", "b-old"]);
    // The SAME population under a FLAT (single-repo) evaluation keeps one
    // TOTAL (a-new survives the equal-endTime tie-break) — which is
    // exactly why the repo dimension is load-bearing.
    let mut flat = backups_to_delete(&backups, &policy(Some(1), None), false);
    flat.sort();
    assert_eq!(flat, vec!["a-old", "b-new", "b-old"]);
}

/// Single→multi edit: pre-feature unpinned rows share the ""-repo bucket
/// (transition state) until the backfill pass promotes their run-time pin;
/// the pure decision selects exactly the promotable rows.
#[test]
fn repository_pin_backfill_selects_only_promotable_rows() {
    use kopiur_api::PolicyRef;
    // Promotable: policyRef + status pin + no spec pin.
    let mut promotable = succeeded_backup("p", at(2026, 5, 1));
    promotable.spec.policy_ref = Some(PolicyRef {
        name: "pg".into(),
        namespace: None,
    });
    promotable.status.as_mut().unwrap().resolved = Some(kopiur_api::snapshot::ResolvedSnapshot {
        repository: Some(kopiur_api::common::RepositoryRef {
            kind: kopiur_api::common::RepositoryKind::Repository,
            name: "repo-a".into(),
            namespace: Some("apps".into()),
        }),
        ..Default::default()
    });
    // Already pinned: never re-selected (idempotence).
    let mut pinned_row = promotable.clone();
    pinned_row.metadata.name = Some("already".into());
    pinned_row.spec.repository = Some(kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: "repo-a".into(),
        namespace: Some("apps".into()),
    });
    // Neither pin: repository unknowable — stays unpinned, ages out.
    let neither = succeeded_backup("neither", at(2026, 5, 1));
    // Terminating: skipped (its finalizer already runs on captured state).
    let mut terminating = promotable.clone();
    terminating.metadata.name = Some("terminating".into());
    terminating.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    // No policyRef (discovered/copy rows): not a policy child, never touched.
    let mut foreign = promotable.clone();
    foreign.metadata.name = Some("foreign".into());
    foreign.spec.policy_ref = None;

    let patches =
        repository_pin_backfill_patches(&[promotable, pinned_row, neither, terminating, foreign]);
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].0, "p");
    assert_eq!(
        patches[0].1,
        serde_json::json!({ "spec": { "repository": {
                "kind": "Repository", "name": "repo-a", "namespace": "apps"
            } } })
    );
}

/// Multi→single edit: the flag comes from the CURRENT spec, so leftover
/// pinned children merge back into the flat source-only buckets — the
/// documented TRANSIENT GFS mixing that self-resolves as the removed
/// repo's rows age out of every keep window.
#[test]
fn multi_to_single_edit_merges_pinned_rows_into_flat_buckets() {
    let backups = vec![
        // Leftovers pinned to the removed repo, plus the surviving repo's
        // rows — after the edit they all compete in ONE bucket.
        pin(succeeded_backup("removed-1", at(2026, 5, 3)), "removed"),
        pin(succeeded_backup("kept-1", at(2026, 5, 2)), "kept"),
        pin(succeeded_backup("kept-2", at(2026, 5, 1)), "kept"),
    ];
    let mut del = backups_to_delete(&backups, &policy(Some(1), None), false);
    del.sort();
    // Flat keepLatest:1 keeps only the newest overall ("removed-1", the
    // stale repo's row!) — the transient mixing this test documents. The
    // same rows under the multi flag would keep one per repo.
    assert_eq!(del, vec!["kept-1", "kept-2"]);
    assert_eq!(
        backups_to_delete(&backups, &policy(Some(1), None), true).len(),
        1,
        "multi buckets keep one per repo (only kept-2 falls out)"
    );
    // Pins are byte-ignored by the flat key: the delete set equals that of
    // the identical UNPINNED population (single-repo goldens hold even
    // when stray pins exist).
    let unpinned = vec![
        succeeded_backup("removed-1", at(2026, 5, 3)),
        succeeded_backup("kept-1", at(2026, 5, 2)),
        succeeded_backup("kept-2", at(2026, 5, 1)),
    ];
    let mut del_unpinned = backups_to_delete(&unpinned, &policy(Some(1), None), false);
    del_unpinned.sort();
    assert_eq!(del, del_unpinned);
}

/// `unchanged_snapshots_to_prune` inherits the (source, repo) key: each
/// repo's Unchanged history is bounded independently under the multi flag.
#[test]
fn unchanged_prune_buckets_per_repo_under_the_multi_flag() {
    fn unchanged(name: &str, end: DateTime<Utc>) -> Snapshot {
        let mut b = succeeded_backup(name, end);
        if let Some(s) = b.status.as_mut() {
            s.phase = Some(SnapshotPhase::Unchanged);
            s.snapshot = None;
        }
        b
    }
    let rows = vec![
        pin(unchanged("a1", at(2026, 5, 1)), "repo-a"),
        pin(unchanged("a2", at(2026, 5, 2)), "repo-a"),
        pin(unchanged("b1", at(2026, 5, 1)), "repo-b"),
        pin(unchanged("b2", at(2026, 5, 2)), "repo-b"),
    ];
    let mut multi = unchanged_snapshots_to_prune(&rows, 1, true);
    multi.sort();
    assert_eq!(multi, vec!["a1", "b1"], "limit applies per repo");
    let mut flat = unchanged_snapshots_to_prune(&rows, 1, false);
    flat.sort();
    assert_eq!(flat, vec!["a1", "b1", "b2"], "flat keeps one total");
}

// --- M10: ready-subset execution filter -------------------------------

#[test]
fn executable_prunes_all_ready_passes_everything_through() {
    // The single-repo / fully-healthy path: byte-identical, never filtered
    // (including unpinned legacy rows and even names with no live row).
    let rows = vec![succeeded_backup("keep", at(2026, 5, 1))];
    let selected = vec!["keep".to_string(), "already-gone".to_string()];
    let ready = std::collections::BTreeSet::new();
    assert_eq!(
        executable_prunes(selected.clone(), &rows, &ready, true),
        selected
    );
}

#[test]
fn executable_prunes_defers_down_repo_and_unpinned_rows() {
    // With repo-b down, only rows pinned to a READY repo execute: a delete
    // fires the finalizer, which contacts the row's repository. Unpinned
    // rows (repository unknowable from the spec) are deferred too.
    let rows = vec![
        pin(succeeded_backup("a1", at(2026, 5, 1)), "repo-a"),
        pin(succeeded_backup("b1", at(2026, 5, 1)), "repo-b"),
        succeeded_backup("legacy", at(2026, 5, 1)),
    ];
    let ready: std::collections::BTreeSet<String> = ["Repository/apps/repo-a".to_string()].into();
    let selected = vec!["a1".to_string(), "b1".to_string(), "legacy".to_string()];
    assert_eq!(
        executable_prunes(selected, &rows, &ready, false),
        vec!["a1".to_string()],
        "only the ready repo's pinned rows may prune while part of the fleet is down"
    );
}

// --- M10: repositorySummary print column ------------------------------

#[test]
fn repository_summary_renders_single_multi_and_overflow() {
    assert_eq!(repository_summary_string(&["nas"]), "nas");
    assert_eq!(
        repository_summary_string(&["nas", "offsite"]),
        "nas, offsite"
    );
    // Overflow: cap near a kubectl column width with a +N marker.
    let long: Vec<String> = (0..8).map(|i| format!("repository-target-{i}")).collect();
    let refs: Vec<&str> = long.iter().map(String::as_str).collect();
    let summary = repository_summary_string(&refs);
    assert!(summary.len() <= 63, "{} chars: {summary}", summary.len());
    assert!(
        summary.starts_with("repository-target-0"),
        "spec order preserved: {summary}"
    );
    assert!(summary.contains(" +"), "overflow marker present: {summary}");
    // The names shown + the +N count always account for every repo.
    let shown = summary.split(" +").next().unwrap().split(", ").count();
    let more: usize = summary.rsplit(" +").next().unwrap().parse().unwrap();
    assert_eq!(shown + more, 8);
    // Deterministic.
    assert_eq!(summary, repository_summary_string(&refs));
}

// --- M10: per-repo #168 verification-gate input -------------------------

#[test]
fn multi_repo_has_success_matches_pins_only() {
    let rows = vec![
        pin(succeeded_backup("a1", at(2026, 5, 1)), "repo-a"),
        pin(failed_backup("b1", at(2026, 5, 1)), "repo-b"),
        succeeded_backup("legacy", at(2026, 5, 1)),
    ];
    assert!(multi_repo_has_success(&rows, "Repository/apps/repo-a"));
    assert!(
        !multi_repo_has_success(&rows, "Repository/apps/repo-b"),
        "a failed run is not a verifiable snapshot"
    );
    // Unpinned successes count for NO repo (their repository is not
    // knowable from the spec; the backfill pass pins them promptly).
    assert!(!multi_repo_has_success(&rows, "Repository/apps/repo-c"));
}

#[test]
fn member_has_success_gates_each_member_on_its_own_backup() {
    // #456: a PVC that joins the selector LATER must stay gated until ITS
    // OWN first backup succeeds. Unlocking it because a sibling succeeded
    // reopens the false pass — quick verify on a path with no manifests
    // matches zero and exits 0.
    let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "apps" },
        "spec": {
            "repository": { "name": "r" },
            "sources": [{
                "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
                "sourcePathStrategy": "PvcName",
            }],
        },
    }))
    .expect("typed policy");
    let member = |b: Snapshot, pvc: &str| {
        let mut b = b;
        b.metadata.namespace = Some("apps".into());
        b.spec.source = Some(
            serde_json::from_value(serde_json::json!({
                "sourceIndex": 0,
                "target": { "pvc": { "namespace": "apps", "name": pvc } },
            }))
            .expect("typed source pin"),
        );
        b
    };
    let rows = vec![
        member(succeeded_backup("a1", at(2026, 5, 1)), "data-a"),
        member(failed_backup("b1", at(2026, 5, 1)), "data-b"),
    ];
    assert!(member_has_success(&policy, &rows, None, "/pvc/data-a"));
    assert!(
        !member_has_success(&policy, &rows, None, "/pvc/data-b"),
        "a FAILED run is not a verifiable snapshot"
    );
    assert!(
        !member_has_success(&policy, &rows, None, "/pvc/data-c"),
        "a member with no child of its own must stay gated even though a sibling \
             succeeded — that is the #456 false pass"
    );
    // Multi-repo: a child counts only for the repository it is pinned to.
    let pinned = vec![pin(
        member(succeeded_backup("a1", at(2026, 5, 1)), "data-a"),
        "repo-a",
    )];
    assert!(member_has_success(
        &policy,
        &pinned,
        Some("Repository/apps/repo-a"),
        "/pvc/data-a"
    ));
    assert!(!member_has_success(
        &policy,
        &pinned,
        Some("Repository/apps/repo-b"),
        "/pvc/data-a"
    ));
    // A child from an older recipe shape (no source pin) derives no path
    // under a selector source, so it never false-matches a member.
    let legacy = vec![member_less(succeeded_backup("old", at(2026, 5, 1)))];
    assert!(!member_has_success(&policy, &legacy, None, "/pvc/data-a"));
}

/// A child with no `spec.source` pin, namespaced like the rest.
fn member_less(mut b: Snapshot) -> Snapshot {
    b.metadata.namespace = Some("apps".into());
    b
}

// --- #382 M3: store-served enumeration data-safety boundaries -----------

/// C1: with a store-served population, an externally-deleted-but-still-
/// cached NEWER snapshot must not claim a keep slot and push a LIVE row
/// into the delete set — but the SAME slice must keep feeding the
/// terminating row's kopia id into `own_snapshot_ids_and_history`, or
/// `plan_adoption` could re-adopt an id whose CR is mid-finalizer.
#[test]
fn terminating_row_neither_claims_a_keep_slot_nor_leaves_own_ids() {
    let ghost = terminating(succeeded_backup("ghost", at(2026, 5, 25)), false);
    let backups = vec![ghost, succeeded_backup("live", at(2026, 5, 24))];

    // keepLatest: 1 — without the C1 exclusion the terminating "ghost"
    // (newer) would win the one slot and select "live" for deletion.
    let del = backups_to_delete(&backups, &policy(Some(1), None), false);
    assert!(
        del.is_empty(),
        "a terminating cached row must not displace a live row out of the kept set, got {del:?}"
    );

    // C1 scoping: the shared slice stays INCLUSIVE — the terminating row's
    // kopia id must still be visible to the re-adoption guard.
    let (ids, _) = own_snapshot_ids_and_history(&backups);
    assert!(
        ids.contains("snap-ghost"),
        "own_ids must keep seeing a terminating row's kopia id"
    );
}
