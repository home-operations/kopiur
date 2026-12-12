use super::*;

#[test]
fn expected_crds_covers_all_nine_kinds() {
    let names: Vec<String> = expected_crds().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.len(), 9);
    assert!(
        names.contains(&"snapshotreplications.kopiur.home-operations.com".to_string()),
        "{names:?}"
    );
    for n in &names {
        assert!(n.ends_with(".kopiur.home-operations.com"), "{n}");
    }
}

#[test]
fn an_undecodable_list_fails_instead_of_degrading_to_warn() {
    // Version skew: the whole kind vanished from every check that follows,
    // so "could not verify" + exit 0 would be a green report about a
    // cluster this plugin cannot read.
    let e = kube::Error::SerdeError(
        serde_json::from_str::<SnapshotPhase>("not-json").expect_err("decode error"),
    );
    let Outcome::Fail { what, fix, .. } = degraded_for("list", "snapshots", None, &e) else {
        panic!("a decode failure must be a Fail");
    };
    assert!(what.contains("cannot decode the snapshots"), "{what}");
    assert!(fix.contains("upgrade the plugin"), "{fix}");
}

/// What `work_checks` does with a verdict: fold the degradations, then
/// apply the Pass + denial rule.
fn merged(base: Outcome, w: &Work) -> CheckResult {
    let (outcome, denied) = merge_degradation(base, &w.degraded_for(DoctorCheck::NoStuckWork));
    CheckResult::with_denials(DoctorCheck::NoStuckWork, outcome, Vec::new(), denied)
}

#[test]
fn one_unlistable_kind_does_not_hide_a_blocked_object_in_another() {
    // A kubeconfig without `list snapshotschedules` is ordinary. Discarding
    // the Snapshots that DID list would exit 0 with a wedged Snapshot right
    // there — the failure mode under repair, one kind over.
    let mut w = work(
        vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
        vec![],
    );
    w.degraded
        .push((WorkKind::Schedules, forbidden("snapshotschedules")));
    let result = merged(
        check_stuck(&w, std::time::Duration::from_secs(3600), now()),
        &w,
    );
    let (what, ..) = fail_parts(&result.outcome);
    assert!(what.contains("snapshot media/nightly-1"), "{what}");
    assert!(what.contains("MoverPermitted=False"), "{what}");
    assert_eq!(
        result.denied,
        vec![Denial::new("list", "snapshotschedules", None)],
        "the refused listing must be named alongside the finding"
    );
    assert!(
        !what.contains("snapshotschedules"),
        "a refusal travels as a denial, not as words in the finding: {what}"
    );
}

/// A kind nobody could read is not a kind anybody verified: a clean result
/// over a refused listing is NotPermitted, never a Pass (and no longer a
/// Warn — it says nothing about the cluster).
#[test]
fn a_refused_listing_with_no_findings_is_not_permitted() {
    let mut w = work(vec![snap_at("Pending", 1, vec![])], vec![]);
    w.degraded
        .push((WorkKind::Schedules, forbidden("snapshotschedules")));
    let result = merged(
        check_stuck(&w, std::time::Duration::from_secs(3600), now()),
        &w,
    );
    let Outcome::NotPermitted(denied) = &result.outcome else {
        panic!("a refused listing with nothing else found must be NotPermitted: {result:?}");
    };
    assert_eq!(denied, &[Denial::new("list", "snapshotschedules", None)]);
    assert_eq!(&result.denied, denied);
}

/// A listing that failed for another reason still warns, and a refusal
/// beside it rides along as a denial.
#[test]
fn an_unreachable_listing_with_no_findings_still_warns() {
    let mut w = work(vec![], vec![]);
    w.degraded.push((
        WorkKind::Restores,
        degraded_for(
            "list",
            "restores",
            None,
            &api_error(500, "InternalError", "etcd timeout"),
        ),
    ));
    w.degraded
        .push((WorkKind::Schedules, forbidden("snapshotschedules")));
    let result = merged(
        check_stuck(&w, std::time::Duration::from_secs(3600), now()),
        &w,
    );
    let Outcome::Warn(msg) = &result.outcome else {
        panic!("an unreachable listing must warn: {result:?}");
    };
    assert_eq!(msg, "cannot list restores: 500 InternalError: etcd timeout");
    assert_eq!(
        result.denied,
        vec![Denial::new("list", "snapshotschedules", None)]
    );
}

/// The same rule end to end through `work_checks`, for all three work checks
/// (each reads SnapshotSchedules).
#[test]
fn work_checks_report_a_refused_listing_as_not_permitted() {
    let mut w = work(vec![], vec![]);
    w.degraded
        .push((WorkKind::Schedules, forbidden("snapshotschedules")));
    let rows = work_checks(&w, &params_for(None), now());
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row.outcome.severity(), Severity::NotPermitted, "{row:?}");
        assert_eq!(
            row.denied,
            vec![Denial::new("list", "snapshotschedules", None)]
        );
    }
}

#[test]
fn credentials_follow_an_unlistable_repository_kind() {
    let refused = forbidden("repositories");
    let Outcome::NotPermitted(denied) = credentials_without_repos(&refused) else {
        panic!("refused repositories make the credentials check not permitted");
    };
    assert_eq!(denied, vec![Denial::new("list", "repositories", None)]);
    let Outcome::Warn(msg) = credentials_without_repos(&Outcome::Warn("x".into())) else {
        panic!("any other reason is a skip");
    };
    assert_eq!(msg, "skipped (repositories not listable)");
}

#[test]
fn an_undecodable_kind_escalates_a_clean_check_to_fail() {
    // A kind nobody could decode is not a kind anybody verified.
    let mut w = work(vec![], vec![]);
    w.degraded.push((
        WorkKind::Snapshots,
        degraded_for(
            "list",
            "snapshots",
            None,
            &kube::Error::SerdeError(
                serde_json::from_str::<SnapshotPhase>("not-json").expect_err("decode error"),
            ),
        ),
    ));
    let result = merged(
        check_stuck(&w, std::time::Duration::from_secs(3600), now()),
        &w,
    );
    let (what, _, fix) = fail_parts(&result.outcome);
    assert!(what.contains("cannot decode the snapshots"), "{what}");
    assert!(fix.contains("upgrade the plugin"), "{fix}");
}
