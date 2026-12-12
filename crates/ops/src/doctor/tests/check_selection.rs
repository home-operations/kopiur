use super::*;

/// The stale-CRD-schema detector (#368 upgrade hazard): a live
/// `snapshotpolicies` CRD from before `spec.repositories` must be flagged,
/// because the apiserver would silently prune the field from applied
/// objects; an up-to-date (or NEWER) live schema must pass.
#[test]
fn missing_spec_fields_flags_a_pruned_repositories_schema() {
    let expected = SnapshotPolicy::crd();

    // Up to date: live == expected ⇒ nothing missing.
    assert!(missing_spec_fields(&expected, &expected).is_empty());

    // Stale: strip `spec.repositories` from the live schema, the exact
    // shape a pre-multi-repo cluster serves after a helm-only upgrade.
    let mut live_json = serde_json::to_value(&expected).unwrap();
    let removed = live_json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]
            ["spec"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("repositories");
    assert!(removed.is_some(), "fixture must actually strip the field");
    let live: CustomResourceDefinition = serde_json::from_value(live_json).unwrap();
    assert_eq!(
        missing_spec_fields(&expected, &live),
        vec!["repositories".to_string()]
    );

    // Newer live schema (extra field) is NOT flagged — one direction only.
    let mut newer_json = serde_json::to_value(&expected).unwrap();
    newer_json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["futureField"] = serde_json::json!({ "type": "string" });
    let newer: CustomResourceDefinition = serde_json::from_value(newer_json).unwrap();
    assert!(missing_spec_fields(&expected, &newer).is_empty());
}

/// A context pointed at a closed port. Nothing a selected check does can
/// succeed against it, which is the point: the report still names exactly
/// the checks that ran, and a check that made no request leaves no row.
fn unreachable_ctx() -> OpsCtx {
    OpsCtx {
        client: kube::Client::try_from(kube::Config::new(
            "http://127.0.0.1:1/".parse().expect("a literal URL parses"),
        ))
        .expect("a Config with no auth builds a Client"),
        namespace: "kopiur-system".to_string(),
        scope: Scope::All,
        field_manager: "kopiur-test".to_string(),
    }
}

/// The selector's whole purpose is the work it AVOIDS, so the assertions
/// are about the listings that must not happen.
///
/// The overview's three failure-bearing checks need the repository listing
/// and the work listing — but they must not drag along the three expensive
/// reads the landing page was paying for on every visit: the `dryRun`
/// create against the admission chain (`webhook-admits`), the Secret `get`
/// per credential reference (`credentials-present`), and the cluster-wide
/// Events list (`recent-warnings`).
#[test]
fn a_subset_skips_the_listings_its_unasked_for_checks_would_have_made() {
    let overview: BTreeSet<_> = [
        DoctorCheck::RepositoriesReady,
        DoctorCheck::NoStuckWork,
        DoctorCheck::RecentFailures,
    ]
    .into_iter()
    .collect();
    let params = params_for(Some(overview));

    for skipped in [
        DoctorCheck::CrdsInstalled,
        DoctorCheck::ControllerRunning,
        DoctorCheck::WebhookRunning,
        DoctorCheck::WebhookAdmits,
        DoctorCheck::CredentialsPresent,
        DoctorCheck::SnapshotReplications,
        DoctorCheck::RecentWarnings,
    ] {
        assert!(
            !params.wants(skipped),
            "{skipped:?} was not asked for and must not run"
        );
    }

    // Only checks the run needs may still make their shared listing.
    assert!(
        params.wants_any(&REPO_BACKED_CHECKS),
        "repositories-ready needs the repository listing"
    );
    assert!(
        params.wants_any(&WORK_BACKED_CHECKS),
        "the two work checks need the work listing"
    );

    // A selector of installation checks alone must skip BOTH shared
    // listings — the repository/cluster-repository lists with their Secret
    // fan-out, and the four work lists.
    let installation_only = params_for(Some(
        [DoctorCheck::CrdsInstalled, DoctorCheck::ControllerRunning]
            .into_iter()
            .collect(),
    ));
    assert!(
        !installation_only.wants_any(&REPO_BACKED_CHECKS),
        "no repository-backed check was asked for, so `list_repos` and the Secret \
             `get` per credential reference must never happen"
    );
    assert!(
        !installation_only.wants_any(&WORK_BACKED_CHECKS),
        "no work-backed check was asked for, so `list_work` must never happen"
    );
}

/// An absent selector is exactly today's behaviour: every check runs.
#[test]
fn an_absent_selector_runs_every_check() {
    let params = params_for(None);
    for check in DoctorCheck::ALL {
        assert!(params.wants(check), "{check:?} must run when none is named");
    }
    assert!(params.wants_any(&REPO_BACKED_CHECKS));
    assert!(params.wants_any(&WORK_BACKED_CHECKS));
}

/// End to end through `run_all`: the report names the checks that ran, and
/// an unasked-for check leaves NO row. An absent row is "not run" — a
/// consumer that read it as "passed" would call a cluster healthy on the
/// strength of a check nobody performed.
#[tokio::test]
async fn run_all_reports_only_the_checks_it_was_asked_for() {
    let ctx = unreachable_ctx();
    let now = Utc::now();
    let asked: BTreeSet<_> = [DoctorCheck::NoStuckWork, DoctorCheck::RecentFailures]
        .into_iter()
        .collect();

    let report = run_all(&ctx, &params_for(Some(asked)), now).await;
    let ran: Vec<DoctorCheck> = report.checks.iter().map(|c| c.check).collect();
    assert_eq!(
        ran,
        vec![DoctorCheck::NoStuckWork, DoctorCheck::RecentFailures],
        "only the asked-for checks may produce rows, in report order"
    );
    for skipped in [
        DoctorCheck::WebhookAdmits,
        DoctorCheck::CredentialsPresent,
        DoctorCheck::RecentWarnings,
    ] {
        assert!(
            !ran.contains(&skipped),
            "{skipped:?} was not asked for, so it must not appear — not even as a Pass"
        );
    }
}

/// And the default still produces the full eleven-row report against the same
/// unreachable context, so the subset did not quietly become the norm.
#[tokio::test]
async fn run_all_without_a_selector_still_reports_every_check() {
    let report = run_all(&unreachable_ctx(), &params_for(None), Utc::now()).await;
    let ran: Vec<DoctorCheck> = report.checks.iter().map(|c| c.check).collect();
    assert_eq!(
        ran,
        DoctorCheck::ALL.to_vec(),
        "an absent selector must run every check, in run order"
    );
}

/// [`DoctorCheck::ALL`] is hand-written, so it is the one place a new check
/// can be forgotten. The `position` match below is exhaustive: variant
/// twelve does not compile until somebody writes its arm, and the arm is
/// right next to the assertion telling them to extend `ALL` and the count.
#[test]
fn all_lists_every_check_once_in_run_order() {
    fn position(check: DoctorCheck) -> usize {
        match check {
            DoctorCheck::CrdsInstalled => 0,
            DoctorCheck::ControllerRunning => 1,
            DoctorCheck::WebhookRunning => 2,
            DoctorCheck::WebhookAdmits => 3,
            DoctorCheck::RepositoriesReady => 4,
            DoctorCheck::CredentialsPresent => 5,
            DoctorCheck::SnapshotReplications => 6,
            DoctorCheck::NoStuckWork => 7,
            DoctorCheck::RecentFailures => 8,
            DoctorCheck::RunOutcomes => 9,
            DoctorCheck::RecentWarnings => 10,
        }
    }
    assert_eq!(
        DoctorCheck::ALL.len(),
        11,
        "a new check must be added to `DoctorCheck::ALL` (and to `position` above, \
             and to this count) or it can never be named in `?checks=`"
    );
    for (i, check) in DoctorCheck::ALL.iter().enumerate() {
        assert_eq!(
            position(*check),
            i,
            "`ALL` must list every check exactly once, in run order; {check:?} is at \
                 index {i}"
        );
    }
}

#[test]
fn exit_code_is_one_iff_any_fail() {
    assert_eq!(report(vec![Outcome::Pass]).exit_code(), 0);
    assert_eq!(
        report(vec![Outcome::Pass, Outcome::Warn("x".into())]).exit_code(),
        0,
        "warnings must not fail the run"
    );
    assert_eq!(
        report(vec![
            Outcome::Pass,
            Outcome::Fail {
                what: "w".into(),
                why: "y".into(),
                fix: "f".into()
            }
        ])
        .exit_code(),
        1
    );
    // Two values, never three. The wire doc on `DoctorReportView.exit_code`
    // claimed a `2` for failures and `1` for warnings, which described a
    // contract neither this function nor `kubectl kopiur doctor` has ever
    // had; a warning and a failure together are still exactly `1`.
    assert_eq!(
        report(vec![
            Outcome::Warn("x".into()),
            Outcome::Fail {
                what: "w".into(),
                why: "y".into(),
                fix: "f".into()
            }
        ])
        .exit_code(),
        1,
        "a warning alongside a failure must not escalate the exit code past 1"
    );
}

#[test]
fn check_ids_are_kebab_case_variant_names_and_severity_is_exhaustive() {
    assert_eq!(DoctorCheck::CrdsInstalled.id(), "crds-installed");
    assert_eq!(DoctorCheck::RecentFailures.id(), "recent-failures");
    let ids: BTreeSet<String> = DoctorCheck::ALL.iter().map(|c| c.id()).collect();
    assert_eq!(ids.len(), DoctorCheck::ALL.len(), "ids are unique");
    assert_eq!(Outcome::Pass.severity(), Severity::Pass);
    assert_eq!(Outcome::Warn(String::new()).severity(), Severity::Warn);
    assert_eq!(doctor_scope(None), Scope::All);
    assert_eq!(
        doctor_scope(Some("media")),
        Scope::Namespace("media".into())
    );
}

#[test]
fn every_doctor_check_has_a_distinct_title() {
    let checks = [
        DoctorCheck::CrdsInstalled,
        DoctorCheck::ControllerRunning,
        DoctorCheck::WebhookRunning,
        DoctorCheck::WebhookAdmits,
        DoctorCheck::RepositoriesReady,
        DoctorCheck::CredentialsPresent,
        DoctorCheck::NoStuckWork,
        DoctorCheck::RecentFailures,
        DoctorCheck::RunOutcomes,
        DoctorCheck::RecentWarnings,
    ];
    let titles: std::collections::BTreeSet<&str> = checks.iter().map(|c| c.title()).collect();
    assert_eq!(
        titles.len(),
        checks.len(),
        "every listed check has its own title"
    );
}

#[test]
fn a_namespace_scoped_deployment_lookup_says_where_it_looked() {
    let selector = "app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller";
    // Scoped: the reader is told the search was namespace-local, so a
    // controller running elsewhere is an obvious next thing to check.
    assert_eq!(
        deployment_not_found("controller", Some("kopiur-system"), selector),
        format!("no controller Deployment found in namespace kopiur-system (label {selector})")
    );
    // Cluster-wide (what the CLI passes): wording unchanged.
    assert_eq!(
        deployment_not_found("webhook", None, selector),
        format!("no webhook Deployment found (label {selector})")
    );
}
