use super::*;

// -- plan_adoption: matching + refusals ----------------------------------

#[test]
fn exact_identity_match_is_adopted() {
    let id = identity("app", "billing", Some("/data"));
    let plan = adopt_plan(
        &id,
        None,
        vec![candidate("aaa", id.clone(), false)],
        &BTreeSet::new(),
        false,
        None,
    );
    assert_eq!(plan.adopt.len(), 1);
    assert_eq!(plan.adopt[0].snapshot_id, "aaa");
    assert!(
        plan.request_scan,
        "a non-empty adopt always requests a rescan"
    );
    assert_eq!((plan.identity_matched, plan.unmatched), (1, 0));
}

#[test]
fn near_miss_on_username_hostname_or_path_is_not_adopted() {
    let policy = identity("app", "billing", Some("/data"));
    let cands = vec![
        candidate("u", identity("app-2", "billing", Some("/data")), false),
        candidate("h", identity("app", "billing-2", Some("/data")), false),
        candidate("p", identity("app", "billing", Some("/other")), false),
        // path present vs absent must NOT match (the identity_string trap).
        candidate("none", identity("app", "billing", None), false),
    ];
    let plan = adopt_plan(&policy, None, cands, &BTreeSet::new(), false, None);
    assert!(plan.adopt.is_empty(), "no near-miss is adopted");
    assert_eq!(
        (plan.identity_matched, plan.unmatched),
        (0, 4),
        "every near-miss is an unmatched catalog row, not a silent zero"
    );
}

#[test]
fn foreign_cluster_hostname_is_refused_even_on_exact_match() {
    // The candidate's identity is byte-identical to the policy's, but the
    // hostname classifies ForeignCluster under the repo's cluster — refused.
    let policy = identity("app", "prod.west", Some("/data"));
    let cand = candidate("aaa", identity("app", "prod.west", Some("/data")), false);
    let plan = adopt_plan(
        &policy,
        Some("east"),
        vec![cand],
        &BTreeSet::new(),
        false,
        None,
    );
    assert!(
        plan.adopt.is_empty(),
        "an exact match that is another cluster's is still refused"
    );
    // With no cluster identity the same host is Bare → adopted.
    let plan = adopt_plan(
        &policy,
        None,
        vec![candidate(
            "aaa",
            identity("app", "prod.west", Some("/data")),
            false,
        )],
        &BTreeSet::new(),
        false,
        None,
    );
    assert_eq!(
        plan.adopt.len(),
        1,
        "no cluster mode: host is bare, adopted"
    );
}

#[test]
fn already_carried_id_is_skipped() {
    let id = identity("app", "billing", Some("/data"));
    let own: BTreeSet<String> = ["aaa".to_string()].into_iter().collect();
    let plan = adopt_plan(
        &id,
        None,
        vec![candidate("aaa", id.clone(), false)],
        &own,
        true,
        None,
    );
    assert!(
        plan.adopt.is_empty(),
        "an already-owned kopia id is not re-adopted"
    );
    assert!(
        !plan.request_scan,
        "a matched-but-owned candidate is not 'nothing matched', and history exists"
    );
    assert_eq!(
        (plan.identity_matched, plan.unmatched),
        (1, 0),
        "the counts are pre-own-filter: the row IS this policy's history"
    );
}

#[test]
fn pinned_candidate_is_carried_into_the_adopt_set() {
    let id = identity("app", "billing", Some("/data"));
    let plan = adopt_plan(
        &id,
        None,
        vec![candidate("aaa", id.clone(), true)],
        &BTreeSet::new(),
        false,
        None,
    );
    assert!(plan.adopt[0].pinned);
}

#[test]
fn ignore_mode_is_inert() {
    let id = identity("app", "billing", Some("/data"));
    let plan = plan_adoption(
        SnapshotAdoption::Ignore,
        &on_direct(&id),
        None,
        vec![candidate("aaa", id.clone(), false)],
        &AdoptionHistory {
            own_snapshot_ids: &BTreeSet::new(),
            has_history: false,
            scan_requested_identity: None,
        },
        &delete_gate(),
    );
    assert!(plan.adopt.is_empty());
    assert!(!plan.request_scan);
    assert_eq!(
        (plan.identity_matched, plan.unmatched),
        (0, 0),
        "Ignore runs no pass, so it observes nothing — not 'saw an unmatched row'"
    );
}

#[test]
fn empty_candidates_with_history_adopts_nothing_and_stays_quiet() {
    let id = identity("app", "billing", Some("/data"));
    let plan = adopt_plan(&id, None, vec![], &BTreeSet::new(), true, None);
    assert!(plan.adopt.is_empty());
    assert!(!plan.request_scan);
}

// -- request_scan truth table --------------------------------------------

#[test]
fn request_scan_truth_table() {
    let id = identity("app", "billing", Some("/data"));
    let none: Vec<AdoptionCandidate> = vec![];

    // no history + never requested → true (ask exactly once). An empty
    // catalog reports 0/0 — "nothing seen yet", never "nothing is mine".
    let plan = adopt_plan(&id, None, none.clone(), &BTreeSet::new(), false, None);
    assert!(plan.request_scan);
    assert_eq!((plan.identity_matched, plan.unmatched), (0, 0));
    // no history + already requested for THIS identity → false.
    assert!(
        !adopt_plan(
            &id,
            None,
            none.clone(),
            &BTreeSet::new(),
            false,
            Some(&identity_string(&id))
        )
        .request_scan
    );
    // has history + no matches → false.
    assert!(!adopt_plan(&id, None, none.clone(), &BTreeSet::new(), true, None).request_scan);
    // non-empty adopt → true (regardless of history/requested).
    assert!(
        adopt_plan(
            &id,
            None,
            vec![candidate("aaa", id.clone(), false)],
            &BTreeSet::new(),
            true,
            Some(&identity_string(&id))
        )
        .request_scan
    );
    // A DIFFERENT identity's prior request does not suppress this one.
    assert!(
        adopt_plan(
            &id,
            None,
            none,
            &BTreeSet::new(),
            false,
            Some("other@host:/x")
        )
        .request_scan
    );
}

// -- batching + deterministic order --------------------------------------

#[test]
fn batch_cap_and_deterministic_order() {
    let id = identity("app", "billing", Some("/data"));
    // 60 matching candidates, ids "id00".."id59" inserted in reverse.
    let mut cands: Vec<AdoptionCandidate> = (0..60)
        .rev()
        .map(|i| candidate(&format!("id{i:02}"), id.clone(), false))
        .collect();
    // Shuffle-ish: also push a duplicate-order perturbation.
    cands.rotate_left(7);
    let plan = adopt_plan(&id, None, cands, &BTreeSet::new(), false, None);
    assert_eq!(plan.adopt.len(), POLICY_ADOPTION_BATCH, "capped at 50");
    // Sorted ascending by snapshot id, so the first 50 are id00..id49.
    let ids: Vec<&str> = plan.adopt.iter().map(|c| c.snapshot_id.as_str()).collect();
    let want: Vec<String> = (0..POLICY_ADOPTION_BATCH)
        .map(|i| format!("id{i:02}"))
        .collect();
    assert_eq!(ids, want.iter().map(String::as_str).collect::<Vec<_>>());
}
