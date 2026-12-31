use super::*;

// --- placement of rows outside the listing window -------------------------

/// Cluster mode on, `foreignSnapshots: Ignore`, a bare host whose namespace
/// is disallowed: its entry would be `ForeignIgnored`, so its row expires
/// under a complete listing. The same row OUTSIDE a capped window — still
/// present in the repository — must expire the same way, classified from
/// the row's own hostname.
#[test]
fn an_out_of_window_bare_foreign_row_expires_under_capped_like_complete() {
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    let placement = Placement::Cluster {
        allowed: &allowed,
        fallback: None,
    };
    let mut ns_allowed = BTreeMap::new();
    ns_allowed.insert("billing".to_string(), true);
    ns_allowed.insert("ghost".to_string(), false);
    let ghost_row = id_row("r-ghost", "ghostid", ("u", "ghost", "/p"), Some(t(9)));
    let own_row = id_row("r-own", "ownid", ("u", "billing.east", "/p"), Some(t(8)));
    let rows = vec![ghost_row, own_row];
    let window = vec![entry("w", ("u", "billing.east", "/q"), t(1))];

    // The row-only namespace needs a tenancy answer too.
    assert_eq!(
        candidate_namespaces(&direct(), &window, &rows, Some("east")),
        ["billing".to_string(), "ghost".to_string()].into()
    );

    let pass = plan_placements(
        &direct(),
        &window,
        &rows,
        Some("east"),
        ForeignSnapshots::Ignore,
        &placement,
        &ns_allowed,
    );
    assert_eq!(pass.row_foreign_ignored_ids, ["ghostid".to_string()].into());
    assert!(pass.foreign_ignored_ids.is_empty());
    assert_eq!(
        pass.foreign_count, 0,
        "rows are not counted as listing snapshots"
    );

    let (_, gone) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &pass.foreign_ignored_ids,
        &pass.row_foreign_ignored_ids,
        &window,
        &capped(["w", "ghostid", "ownid"]),
        None,
        Utc::now(),
    );
    assert_eq!(gone, vec!["r-ghost"]);

    // The complete-listing twin: both entries visible, same verdict.
    let full = vec![
        window[0].clone(),
        entry("ghostid", ("u", "ghost", "/p"), t(9)),
        entry("ownid", ("u", "billing.east", "/p"), t(8)),
    ];
    let pass = plan_placements(
        &direct(),
        &full,
        &rows,
        Some("east"),
        ForeignSnapshots::Ignore,
        &placement,
        &ns_allowed,
    );
    assert!(
        pass.row_foreign_ignored_ids.is_empty(),
        "in-window rows are decided by their entries"
    );
    let (_, gone_complete) = plan_ids(
        &rows,
        &BTreeSet::new(),
        &pass.foreign_ignored_ids,
        &pass.row_foreign_ignored_ids,
        &full,
        &ListingCoverage::Complete,
        None,
        Utc::now(),
    );
    assert_eq!(gone_complete, gone);
}

#[test]
fn namespace_placement_ignores_out_of_window_foreign_suffixed_rows_and_skips_hostless_ones() {
    let rows = vec![
        id_row("r-west", "westid", ("u", "prod.west", "/p"), Some(t(9))),
        id_row("r-east", "eastid", ("u", "prod.east", "/p"), Some(t(9))),
        row("r-nohost", "nohost", Some(t(9))),
    ];
    let pass = plan_placements(
        &direct(),
        &[],
        &rows,
        Some("east"),
        ForeignSnapshots::Ignore,
        &Placement::Namespace("prod"),
        &BTreeMap::new(),
    );
    assert_eq!(pass.row_foreign_ignored_ids, ["westid".to_string()].into());
    assert!(
        pass.decisions.is_empty(),
        "rows never add creation decisions"
    );
}

// --- decide_cluster_placement / decide_namespace_placement: decision table ---
// Row numbers refer to the table in the M4 design doc / catalog module doc.

#[test]
fn row1_bare_ns_allowed_places_into_the_candidate_namespace() {
    let class = HostClass::Bare {
        namespace: "billing",
    };
    for cluster_mode in [false, true] {
        for foreign in [ForeignSnapshots::Ignore, ForeignSnapshots::Fallback] {
            assert_eq!(
                decide_cluster_placement(class, true, cluster_mode, foreign, Some("fallback-ns")),
                PlacementDecision::Place("billing".to_string())
            );
        }
    }
}

#[test]
fn row2_bare_disallowed_fallback_places_regardless_of_cluster_mode() {
    let class = HostClass::Bare { namespace: "evil" };
    assert_eq!(
        decide_cluster_placement(
            class,
            false,
            true,
            ForeignSnapshots::Fallback,
            Some("kopia-system")
        ),
        PlacementDecision::Place("kopia-system".to_string())
    );
}

#[test]
fn row3_bare_disallowed_fallback_no_fallback_ns_is_defensively_unplaced() {
    let class = HostClass::Bare { namespace: "evil" };
    assert_eq!(
        decide_cluster_placement(class, false, true, ForeignSnapshots::Fallback, None),
        PlacementDecision::Unplaced
    );
}

#[test]
fn row4_bare_disallowed_ignore_cluster_mode_on_is_foreign_ignored() {
    let class = HostClass::Bare { namespace: "ghost" };
    // "any" fallback: even a configured fallback doesn't rescue it under Ignore.
    for fallback in [None, Some("kopia-system")] {
        assert_eq!(
            decide_cluster_placement(class, false, true, ForeignSnapshots::Ignore, fallback),
            PlacementDecision::ForeignIgnored,
            "fallback={fallback:?}"
        );
    }
}

#[test]
fn row5_bare_disallowed_ignore_cluster_mode_off_falls_back_exactly_like_today() {
    // Back-compat: cluster identity off is exactly the pre-M4 `placement_namespace`
    // behavior (migrated from cluster_repository.rs's
    // `disallowed_namespace_falls_back`), regardless of what `foreign` happens to be
    // (the validator prevents `foreignSnapshots` being set with no cluster identity,
    // so it is always the default `Ignore` in practice — but the decision must not
    // depend on that, only on `cluster_mode`).
    let class = HostClass::Bare { namespace: "evil" };
    assert_eq!(
        decide_cluster_placement(
            class,
            false,
            false,
            ForeignSnapshots::Ignore,
            Some("kopia-system")
        ),
        PlacementDecision::Place("kopia-system".to_string())
    );
}

#[test]
fn row6_bare_disallowed_ignore_cluster_mode_off_no_fallback_is_unplaced_exactly_like_today() {
    // Migrated from cluster_repository.rs's `disallowed_and_no_fallback_yields_none`.
    let class = HostClass::Bare { namespace: "evil" };
    assert_eq!(
        decide_cluster_placement(class, false, false, ForeignSnapshots::Ignore, None),
        PlacementDecision::Unplaced
    );
}

#[test]
fn row1_allowed_namespace_is_used_directly_back_compat() {
    // Migrated from cluster_repository.rs's `allowed_namespace_is_used_directly`.
    let class = HostClass::Bare {
        namespace: "billing",
    };
    assert_eq!(
        decide_cluster_placement(
            class,
            true,
            false,
            ForeignSnapshots::Ignore,
            Some("kopia-system")
        ),
        PlacementDecision::Place("billing".to_string())
    );
}

#[test]
fn row7_own_cluster_allowed_places_into_the_candidate_namespace() {
    let class = HostClass::OwnCluster { namespace: "prod" };
    for foreign in [ForeignSnapshots::Ignore, ForeignSnapshots::Fallback] {
        assert_eq!(
            decide_cluster_placement(class, true, true, foreign, Some("fallback-ns")),
            PlacementDecision::Place("prod".to_string())
        );
    }
}

#[test]
fn row8_own_cluster_disallowed_falls_back_regardless_of_foreign_policy() {
    let class = HostClass::OwnCluster { namespace: "prod" };
    for foreign in [ForeignSnapshots::Ignore, ForeignSnapshots::Fallback] {
        assert_eq!(
            decide_cluster_placement(class, false, true, foreign, Some("kopia-system")),
            PlacementDecision::Place("kopia-system".to_string())
        );
    }
}

#[test]
fn row9_own_cluster_disallowed_no_fallback_is_unplaced() {
    let class = HostClass::OwnCluster { namespace: "prod" };
    assert_eq!(
        decide_cluster_placement(class, false, true, ForeignSnapshots::Ignore, None),
        PlacementDecision::Unplaced
    );
}

#[test]
fn row10_foreign_cluster_ignore_is_foreign_ignored_regardless_of_ns_allowed_or_fallback() {
    let class = HostClass::ForeignCluster { suffix: "west" };
    for ns_allowed in [false, true] {
        for fallback in [None, Some("kopia-system")] {
            assert_eq!(
                decide_cluster_placement(
                    class,
                    ns_allowed,
                    true,
                    ForeignSnapshots::Ignore,
                    fallback
                ),
                PlacementDecision::ForeignIgnored,
                "ns_allowed={ns_allowed} fallback={fallback:?}"
            );
        }
    }
}

#[test]
fn row11_foreign_cluster_fallback_places_into_the_fallback_namespace() {
    let class = HostClass::ForeignCluster { suffix: "west" };
    assert_eq!(
        decide_cluster_placement(
            class,
            false,
            true,
            ForeignSnapshots::Fallback,
            Some("kopia-system")
        ),
        PlacementDecision::Place("kopia-system".to_string())
    );
}

#[test]
fn row12_foreign_cluster_fallback_no_fallback_ns_is_defensively_unplaced() {
    let class = HostClass::ForeignCluster { suffix: "west" };
    assert_eq!(
        decide_cluster_placement(class, false, true, ForeignSnapshots::Fallback, None),
        PlacementDecision::Unplaced
    );
}

#[test]
fn namespaced_placement_is_byte_identical_to_today_when_cluster_is_none() {
    // A namespaced Repository with no identityDefaults.cluster set (the
    // overwhelming common case): `cluster` is None, so classify_hostname is
    // total-Bare regardless of hostname shape (even one that LOOKS like
    // <namespace>.<cluster>) — the repository always materializes into its own
    // namespace exactly as before M5 gave Repository an identityDefaults field.
    for host in ["billing", "billing.east", "ns.", ".east", ""] {
        let class = classify_hostname(host, None);
        assert_eq!(
            decide_namespace_placement(class, "prod"),
            PlacementDecision::Place("prod".to_string()),
            "host={host:?}"
        );
    }
}

#[test]
fn namespaced_placement_ignores_foreign_cluster_defensively() {
    // Defensive backstop kept exhaustive for `HostClass::ForeignCluster`: never
    // materialize a foreign entry into the repo's own namespace, even if a
    // Fallback policy value somehow reached here (the validator rejects
    // Fallback on a namespaced Repository — see rule (c) — so this never fires
    // in practice, but the match stays total).
    let class = classify_hostname("billing.west", Some("east"));
    assert_eq!(
        decide_namespace_placement(class, "prod"),
        PlacementDecision::ForeignIgnored
    );
}
