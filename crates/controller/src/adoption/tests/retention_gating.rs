use super::*;

// -- retention gate (inv. 8) ---------------------------------------------

fn timed_candidate(
    id: &str,
    ident: ResolvedIdentity,
    end: &str,
    pinned: bool,
) -> AdoptionCandidate {
    let mut c = candidate(id, ident, pinned);
    c.timing = Some(SnapshotTiming {
        start_time: None,
        end_time: Some(end.into()),
        duration_seconds: None,
    });
    c
}

fn own_view(name: &str, end: &str, pinned: bool) -> SnapshotRetentionView {
    SnapshotRetentionView {
        name: name.into(),
        end_time: chrono::DateTime::parse_from_rfc3339(end)
            .unwrap()
            .with_timezone(&chrono::Utc),
        pinned,
    }
}

fn retention_of(v: serde_json::Value) -> Retention {
    serde_json::from_value(v).unwrap()
}

fn retain_gate<'a>(
    retention: Option<&'a Retention>,
    own_views: &'a [SnapshotRetentionView],
) -> AdoptionRetentionGate<'a> {
    AdoptionRetentionGate {
        retention,
        deletion_policy: DeletionPolicy::Retain,
        own_views,
        policy_name: "pol",
    }
}

fn gated_plan(
    policy_identity: &ResolvedIdentity,
    candidates: Vec<AdoptionCandidate>,
    own: &BTreeSet<String>,
    has_history: bool,
    gate: &AdoptionRetentionGate<'_>,
) -> AdoptionPlan {
    plan_adoption(
        SnapshotAdoption::Adopt,
        &on_direct(policy_identity),
        None,
        candidates,
        &AdoptionHistory {
            own_snapshot_ids: own,
            has_history,
            scan_requested_identity: None,
        },
        gate,
    )
}

fn adopt_ids(plan: &AdoptionPlan) -> Vec<&str> {
    plan.adopt.iter().map(|c| c.snapshot_id.as_str()).collect()
}

#[test]
fn retain_gate_skips_candidates_gfs_would_immediately_prune() {
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("ccc", id.clone(), "2026-01-01T00:00:00Z", false),
        timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
    ];
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));
    let gate = retain_gate(Some(&ret), &[]);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(adopt_ids(&plan), vec!["aaa"], "only the GFS-kept newest");
    assert_eq!(plan.skipped_by_retention, 2);
    assert!(
        plan.request_scan,
        "a non-empty wave still drains the catalog"
    );
}

#[test]
fn retain_gate_all_skipped_requests_no_scan_and_terminates_the_loop() {
    // THE loop-termination pin: every candidate is older than the own row
    // keepLatest:1 keeps, so the whole wave is withheld — and the plan must
    // request NO scan even with `has_history: false` and no prior request
    // (withheld candidates count as matched history). On pre-fix code this
    // input re-stamped a scan token every pass, recycling the discovery Job
    // seconds after each completion, forever.
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("old1", id.clone(), "2026-01-01T00:00:00Z", false),
        timed_candidate("old2", id.clone(), "2026-01-02T00:00:00Z", false),
    ];
    let own = [own_view("pol-live", "2026-01-10T00:00:00Z", false)];
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));
    let gate = retain_gate(Some(&ret), &own);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert!(plan.adopt.is_empty());
    assert_eq!(plan.skipped_by_retention, 2);
    assert!(
        !plan.request_scan,
        "a fully-withheld wave must go quiet, or the scan/adopt loop never converges"
    );
}

#[test]
fn delete_mode_adopts_everything_regardless_of_retention() {
    // The #210 drain design: under Delete, adopt-then-prune performs real
    // kopia deletion, so the gate must not withhold anything.
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
        timed_candidate("ccc", id.clone(), "2026-01-01T00:00:00Z", false),
    ];
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));
    let gate = AdoptionRetentionGate {
        retention: Some(&ret),
        deletion_policy: DeletionPolicy::Delete,
        own_views: &[],
        policy_name: "pol",
    };
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(plan.adopt.len(), 3);
    assert_eq!(plan.skipped_by_retention, 0);
}

#[test]
fn orphan_mode_gates_like_retain() {
    // Orphan also deletes only the CR (no repository contact), so adopting
    // a would-be-pruned candidate is the same non-converging no-op.
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
    ];
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));
    let gate = AdoptionRetentionGate {
        retention: Some(&ret),
        deletion_policy: DeletionPolicy::Orphan,
        own_views: &[],
        policy_name: "pol",
    };
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(adopt_ids(&plan), vec!["aaa"]);
    assert_eq!(plan.skipped_by_retention, 1);
}

#[test]
fn no_retention_configured_adopts_everything_under_retain() {
    // retention: None = the policy never prunes = adopting cannot loop.
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
    ];
    let gate = retain_gate(None, &[]);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(plan.adopt.len(), 2);
    assert_eq!(plan.skipped_by_retention, 0);
}

#[test]
fn empty_retention_object_skips_all_unpinned_candidates_under_retain() {
    // `retention: {}` keeps nothing, so every unpinned candidate would be
    // pruned instantly — the correct terminal state is: none adopted, all
    // stay discovered. Pinned candidates are GFS-exempt and still adopt.
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
        timed_candidate("pin", id.clone(), "2026-01-01T00:00:00Z", true),
    ];
    let ret = retention_of(serde_json::json!({}));
    let gate = retain_gate(Some(&ret), &[]);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(adopt_ids(&plan), vec!["pin"]);
    assert_eq!(plan.skipped_by_retention, 2);
}

#[test]
fn pinned_candidate_is_adopted_even_when_outside_every_bucket() {
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![
        timed_candidate("new", id.clone(), "2026-01-03T00:00:00Z", false),
        timed_candidate("mid", id.clone(), "2026-01-02T00:00:00Z", false),
        timed_candidate("pin", id.clone(), "2026-01-01T00:00:00Z", true),
    ];
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));
    let gate = retain_gate(Some(&ret), &[]);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert_eq!(adopt_ids(&plan), vec!["new", "pin"]);
    assert_eq!(plan.skipped_by_retention, 1);
}

#[test]
fn candidate_without_end_time_is_skipped_under_retain_gating() {
    // No parseable end time → kept-ness unprovable → withheld (defensive;
    // the catalog always writes timing on discovered rows).
    let id = identity("app", "billing", Some("/data"));
    let cands = vec![candidate("aaa", id.clone(), false)];
    let ret = retention_of(serde_json::json!({ "keepLatest": 5 }));
    let gate = retain_gate(Some(&ret), &[]);
    let plan = gated_plan(&id, cands, &BTreeSet::new(), false, &gate);
    assert!(plan.adopt.is_empty());
    assert_eq!(plan.skipped_by_retention, 1);
    assert!(!plan.request_scan);
}

#[test]
fn retain_gate_is_stable_across_passes() {
    let id = identity("app", "billing", Some("/data"));
    let ret = retention_of(serde_json::json!({ "keepLatest": 1 }));

    // Pass 1: no history; three candidates → adopt only the GFS-kept newest.
    let cands = || {
        vec![
            timed_candidate("aaa", id.clone(), "2026-01-03T00:00:00Z", false),
            timed_candidate("bbb", id.clone(), "2026-01-02T00:00:00Z", false),
            timed_candidate("ccc", id.clone(), "2026-01-01T00:00:00Z", false),
        ]
    };
    let gate1 = retain_gate(Some(&ret), &[]);
    let plan1 = gated_plan(&id, cands(), &BTreeSet::new(), false, &gate1);
    assert_eq!(adopt_ids(&plan1), vec!["aaa"]);

    // Pass 2: the adopted row is an own child under its adopted name; the
    // remaining candidates are re-offered. Nothing more is adopted, nothing
    // is requested — the plan is a fixed point.
    let own = [own_view(
        &adopted_cr_name("pol", "aaa"),
        "2026-01-03T00:00:00Z",
        false,
    )];
    let own_ids: BTreeSet<String> = ["aaa".to_string()].into_iter().collect();
    let gate2 = retain_gate(Some(&ret), &own);
    let plan2 = gated_plan(&id, cands(), &own_ids, true, &gate2);
    assert!(plan2.adopt.is_empty());
    assert!(!plan2.request_scan);
    assert_eq!(plan2.skipped_by_retention, 2);

    // Displaced-own guard: an own row that already LOST keepLatest:1 to a
    // newer child gets (Retain-)pruned, re-discovers, and is re-offered as
    // a candidate — it must not be re-adopted (no oscillation).
    let displaced = timed_candidate("old-displaced", id.clone(), "2026-01-01T00:00:00Z", false);
    let plan3 = gated_plan(&id, vec![displaced], &own_ids, true, &gate2);
    assert!(plan3.adopt.is_empty());
    assert_eq!(plan3.skipped_by_retention, 1);
    assert!(!plan3.request_scan);

    // Exact end-time tie at the boundary: the candidate competes under its
    // FUTURE adopted name, so the id tie-break resolves identically at gate
    // time and after adoption — the winner, once adopted, keeps winning.
    let tied_end = "2026-01-05T00:00:00Z";
    let own_tied = [own_view("zzz-own", tied_end, false)];
    let cand_tied = timed_candidate("t1", id.clone(), tied_end, false);
    assert!(
        adopted_cr_name("pol", "t1").as_str() < "zzz-own",
        "fixture precondition: the adopted name wins the id tie-break"
    );
    let gate_tied = retain_gate(Some(&ret), &own_tied);
    let plan_tied = gated_plan(&id, vec![cand_tied], &BTreeSet::new(), true, &gate_tied);
    assert_eq!(
        adopt_ids(&plan_tied),
        vec!["t1"],
        "tie goes to the smaller id"
    );
    // After adoption the same population re-planned (winner now own, loser
    // re-offered) reproduces itself: the displaced row is not re-adopted.
    let own_after = [own_view(&adopted_cr_name("pol", "t1"), tied_end, false)];
    let own_ids_after: BTreeSet<String> = ["t1".to_string()].into_iter().collect();
    // The pruned "zzz-own" re-discovers under its kopia id ("zzz"), so it
    // now competes under adopted_cr_name("pol","zzz") — still a loser.
    let re_offered = timed_candidate("zzz", id.clone(), tied_end, false);
    let gate_after = retain_gate(Some(&ret), &own_after);
    let plan_after = gated_plan(&id, vec![re_offered], &own_ids_after, true, &gate_after);
    assert!(
        plan_after.adopt.is_empty(),
        "no oscillation after the tie resolves"
    );
    assert!(!plan_after.request_scan);
}
