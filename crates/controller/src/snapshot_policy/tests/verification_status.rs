use super::*;

// --- F2 / S1: the verification status decision -----------------------------

/// A `SnapshotPolicy` the way the apiserver hands one over — a decoded JSON
/// body into the typed struct, never YAML straight into a typed
/// value.
fn verify_policy(sources: serde_json::Value, status: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "ns", "generation": 4 },
        "spec": {
            "repository": { "name": "r" },
            "sources": sources,
            "verification": { "quick": { "schedule": { "cron": "*/5 * * * *" } } },
        },
        "status": status,
    }))
    .expect("typed SnapshotPolicy")
}

fn selector_sources() -> serde_json::Value {
    serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
    }])
}

/// A policy that verified three PVCs cleanly and holds their stamps.
fn a_verified_three_pvc_policy() -> SnapshotPolicy {
    verify_policy(
        selector_sources(),
        serde_json::json!({
            "lastVerified": "2026-09-16T02:00:00+00:00",
            "verificationStamps": {
                "#aaaaaaaaaaaa": "2026-09-16T02:00:00+00:00",
                "#bbbbbbbbbbbb": "2026-09-16T02:05:00+00:00",
                "#cccccccccccc": "2026-09-16T02:10:00+00:00",
            },
        }),
    )
}

fn body_of(policy: &SnapshotPolicy, folded: &VerifyFold) -> serde_json::Value {
    let r = rref("r");
    final_status_body(
        policy,
        Some(4),
        Vec::new(),
        None,
        &[&r],
        folded,
        &no_runs_fold(),
    )
    .expect("status body")
}

/// The distinction F2 and S1 both turn on. "Verification is configured and
/// the selector matched nothing" is NOT "this policy has no member
/// dimension", and collapsing the two into one `None` is what let a
/// one-reconcile label blip destroy weeks of stamps.
#[test]
fn the_fold_distinguishes_no_member_dimension_from_a_selector_that_matched_nothing() {
    let policy = a_verified_three_pvc_policy();
    let r = rref("r");
    // Configured + matched nothing, single-repo AND multi-repo: both are
    // Undecided. The multi-repo branch used to fold with an empty member
    // set, which made `member_keys` empty and pruned every `#<tag>` stamp.
    for is_multi in [false, true] {
        assert!(
            matches!(
                fold_multi_verification(&policy, is_multi, &[&r], &[], "ns"),
                VerifyFold::Undecided
            ),
            "is_multi={is_multi}"
        );
    }
    // No member dimension and one repository: the classic flat shape.
    let flat_policy = verify_policy(
        serde_json::json!([{ "pvc": { "name": "data" } }]),
        serde_json::json!({}),
    );
    let one_flat_member = [crate::verification::VerifyMember {
        source_path: None,
        member_tag: None,
    }];
    assert!(matches!(
        fold_multi_verification(&flat_policy, false, &[&r], &one_flat_member, "ns"),
        VerifyFold::Flat
    ));
    // And a live grid is still a grid.
    assert!(matches!(
        fold_multi_verification(
            &policy,
            false,
            &[&r],
            &[member("aaaaaaaaaaaa", "/pvc/a")],
            "ns"
        ),
        VerifyFold::Grid(_)
    ));
}

/// S1: the stamps are the EVIDENCE. A pass that observed nothing must not
/// delete them — `tier_after(None)` anchors a year in the past, so the next
/// pass would prefer DEEP for every member and run N full scratch restores
/// at `deep.capacity` each for volumes verified yesterday.
///
/// F2: and it must not leave a `lastVerified` claim standing over deleted
/// evidence either. Naming NOTHING keeps claim and evidence consistent, and
/// the frozen timestamp keeps ageing into the staleness alert.
#[test]
fn a_selector_that_matched_nothing_makes_no_verification_status_decision() {
    let policy = a_verified_three_pvc_policy();
    let nas = rref("nas");
    let offsite = rref("offsite");
    // Both dimensions, driven through the REAL fold — the single-repo
    // branch destroyed the map wholesale, the multi-repo branch destroyed
    // it one `null` key at a time.
    for targets in [vec![&nas], vec![&nas, &offsite]] {
        let is_multi = targets.len() > 1;
        let folded = fold_multi_verification(&policy, is_multi, &targets, &[], "ns");
        let body = final_status_body(
            &policy,
            Some(4),
            Vec::new(),
            None,
            &targets,
            &folded,
            &no_runs_fold(),
        )
        .expect("status body");
        for key in ["verificationStamps", "lastVerified", "verification"] {
            assert!(
                body.get(key).is_none(),
                "an observation-free pass must not name {key} at all (is_multi={is_multi}): \
                     {body}"
            );
        }
        // The rest of the status write is untouched — this is not a bail-out.
        assert_eq!(body["observedGeneration"], 4);
        assert!(body.get("repositorySummary").is_some());
    }
}

/// The other half of the distinction: a genuine multi→single spec edit still
/// retires the multi-only surfaces exactly once, so an `Undecided` arm that
/// swallowed this case would leave them forever.
#[test]
fn the_flat_arm_still_retires_the_multi_only_surfaces_once() {
    let policy = a_verified_three_pvc_policy();
    let body = body_of(&policy, &VerifyFold::Flat);
    assert!(body["verificationStamps"].is_null(), "{body}");
    // ... and stays silent when there is nothing to retire.
    let fresh = verify_policy(selector_sources(), serde_json::json!({}));
    let body = body_of(&fresh, &VerifyFold::Flat);
    assert!(body.get("verificationStamps").is_none());
    assert!(body.get("verification").is_none());
}

/// The grid arm keeps pruning dead cells — the `Undecided` fix must not make
/// a genuinely removed member's stamp immortal. As soon as the selector
/// matches ANYTHING again, `stamp_key_live` reaps the orphans.
#[test]
fn the_grid_arm_still_prunes_the_stamp_of_a_member_that_is_really_gone() {
    let policy = a_verified_three_pvc_policy();
    let folded = fold_multi_verification(
        &policy,
        false,
        &[&rref("r")],
        // `#bbbbbbbbbbbb` and `#cccccccccccc` are no longer matched.
        &[member("aaaaaaaaaaaa", "/pvc/a")],
        "ns",
    );
    assert!(matches!(folded, VerifyFold::Grid(_)));
    let body = body_of(&policy, &folded);
    let stale = &body["verificationStamps"];
    assert!(
        stale["#bbbbbbbbbbbb"].is_null() && stale["#cccccccccccc"].is_null(),
        "{body}"
    );
    assert!(
        stale.get("#aaaaaaaaaaaa").is_none(),
        "the LIVE member's stamp must survive the prune: {body}"
    );
    // One member with a stamp = the whole (1 x 1) grid is verified, so the
    // flat field is that stamp.
    assert_eq!(body["lastVerified"], "2026-09-16T02:00:00+00:00", "{body}");
}

/// A member with no stamp yet leaves the fold incomplete, and the flat claim
/// is cleared rather than inherited from the members that HAVE verified.
#[test]
fn a_grid_with_an_unverified_member_clears_the_flat_claim_once() {
    let policy = a_verified_three_pvc_policy();
    let folded = fold_multi_verification(
        &policy,
        false,
        &[&rref("r")],
        &[
            member("aaaaaaaaaaaa", "/pvc/a"),
            member("dddddddddddd", "/pvc/d"),
        ],
        "ns",
    );
    let body = body_of(&policy, &folded);
    assert!(
        body["lastVerified"].is_null(),
        "a partially verified policy must not display a reassuring timestamp: {body}"
    );
}

// --- verify_cell_anchor ----------------------------------------------------

#[test]
fn a_fan_out_member_anchors_on_its_own_stamp_never_a_siblings_or_the_flat_field() {
    let policy = a_verified_three_pvc_policy();
    let stamps: BTreeMap<String, String> = [
        ("#aaaaaaaaaaaa", "2026-09-16T02:00:00+00:00"),
        ("#bbbbbbbbbbbb", "2026-09-16T02:05:00+00:00"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let anchor = |key: Option<&str>| {
        verify_cell_anchor(&policy, None, &stamps, key, true, None, "ns").map(|t| t.to_rfc3339())
    };
    assert_eq!(
        anchor(Some("#aaaaaaaaaaaa")).as_deref(),
        Some("2026-09-16T02:00:00+00:00")
    );
    assert_eq!(
        anchor(Some("#bbbbbbbbbbbb")).as_deref(),
        Some("2026-09-16T02:05:00+00:00"),
        "a sibling's recent verify must never defer this member's due slot"
    );
    // A member with no stamp is UNVERIFIED — it must not inherit the flat
    // field, which is what deferred the first real verification by a whole
    // deep period before #456.
    assert_eq!(
        anchor(Some("#dddddddddddd")),
        None,
        "an unstamped member has no anchor, even though status.lastVerified is set"
    );
}

#[test]
fn a_non_fan_out_cell_anchors_on_its_repo_entry_and_the_classic_shape_on_the_flat_field() {
    let policy = a_verified_three_pvc_policy();
    let stamps = BTreeMap::new();
    // Multi-repo, single member: the folded per-repo entry, so a fresh repo
    // B is immediately due without repo A's recent verify deferring it.
    let folded = fold_multi_verification(
        &policy,
        true,
        &[&rref("nas"), &rref("offsite")],
        &[crate::verification::VerifyMember {
            source_path: None,
            member_tag: None,
        }],
        "ns",
    );
    let VerifyFold::Grid(mv) = &folded else {
        panic!("a multi-repo policy folds to a grid, got a non-grid fold");
    };
    let key = kopiur_api::common::repo_key(&rref("nas"), "ns");
    assert_eq!(
        verify_cell_anchor(&policy, Some(mv), &stamps, None, false, Some(&key), "ns"),
        None,
        "no stamp for this repository yet, so no anchor — NOT the flat field"
    );
    // The classic single-repo, single-member cell: the flat field, verbatim.
    assert_eq!(
        verify_cell_anchor(&policy, None, &stamps, None, false, None, "ns")
            .map(|t| t.to_rfc3339())
            .as_deref(),
        Some("2026-09-16T02:00:00+00:00")
    );
}
