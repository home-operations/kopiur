use super::*;
use kopiur_ops::Scope;
use kopiur_ops::doctor::CheckResult;

/// A context pointed at a closed port: nothing here makes a request, and a
/// test that accidentally did would fail loudly rather than pass for the
/// wrong reason.
fn cluster_wide_ctx() -> OpsCtx {
    OpsCtx {
        client: kube::Client::try_from(kube::Config::new(
            "http://127.0.0.1:1/".parse().expect("a literal URL parses"),
        ))
        .expect("a Config with no auth builds a Client"),
        namespace: "kopiur-system".to_string(),
        scope: Scope::All,
        field_manager: crate::config::FIELD_MANAGER.to_string(),
    }
}

/// `?namespace=` moves the SCOPE and nothing else. Moving `ctx.namespace`
/// too would relocate the `webhook-admits` dry run into the caller's
/// namespace, where their own missing `create` would read as a broken
/// webhook.
#[tokio::test]
async fn a_doctor_namespace_narrows_the_scope_and_leaves_the_operator_namespace() {
    let scoped = scoped_for(cluster_wide_ctx(), Some("media"));
    assert_eq!(scoped.scope, Scope::Namespace("media".to_string()));
    assert_eq!(
        scoped.namespace, "kopiur-system",
        "the webhook dry run must stay where the operator runs"
    );
}

#[tokio::test]
async fn no_doctor_namespace_stays_cluster_wide() {
    let unscoped = scoped_for(cluster_wide_ctx(), None);
    assert_eq!(
        unscoped.scope,
        Scope::All,
        "absent means the whole installation, never the operator's namespace"
    );
}

#[test]
fn a_check_id_is_its_variant_name_in_kebab_case() {
    assert_eq!(check_id(DoctorCheck::CrdsInstalled), "crds-installed");
    assert_eq!(
        check_id(DoctorCheck::ControllerRunning),
        "controller-running"
    );
    assert_eq!(check_id(DoctorCheck::NoStuckWork), "no-stuck-work");
    assert_eq!(
        check_id(DoctorCheck::SnapshotReplications),
        "snapshot-replications"
    );
}

/// The defect this field exists to kill: the UI printed "scoped to `<ns>`"
/// over `repositories-ready` and `credentials-present`, both of which read
/// `ClusterRepository` cluster-wide however the run was scoped. A check
/// that reads a cluster-scoped object must never call itself namespaced —
/// that is the statement the operator would act on and it would be false.
#[test]
fn a_check_that_reads_a_cluster_scoped_object_is_never_namespaced() {
    // Every check whose reads include something `?namespace=` cannot
    // narrow: CRDs and the operator's Deployments are installation state,
    // and the three repository-backed checks all go through `list_repos`,
    // whose `ClusterRepository` listing is `Api::all` unconditionally.
    for check in [
        DoctorCheck::CrdsInstalled,
        DoctorCheck::ControllerRunning,
        DoctorCheck::WebhookRunning,
        DoctorCheck::WebhookAdmits,
        DoctorCheck::RepositoriesReady,
        DoctorCheck::CredentialsPresent,
        DoctorCheck::SnapshotReplications,
    ] {
        assert_ne!(
            check_scope(check),
            DoctorScopeView::Namespace,
            "{} reads a cluster-scoped object, so calling it namespaced tells the \
                 operator a namespace-scoped run covered it when it did not",
            check_id(check)
        );
    }

    // And the converse, so the field cannot be made vacuously safe by
    // answering `mixed` everywhere: the two work-backed checks and the
    // events check read namespaced kinds only, and must say so.
    for check in [
        DoctorCheck::NoStuckWork,
        DoctorCheck::RecentFailures,
        DoctorCheck::RecentWarnings,
    ] {
        assert_eq!(
            check_scope(check),
            DoctorScopeView::Namespace,
            "{} reads only namespaced kinds; reporting it wider hides that \
                 `?namespace=` really did narrow it",
            check_id(check)
        );
    }
}

/// The two repository checks are the ones the client's hand-maintained
/// table got wrong, so pin them by name rather than only by the loop above.
#[test]
fn the_repository_checks_report_mixed_because_of_cluster_repositories() {
    assert_eq!(
        check_scope(DoctorCheck::RepositoriesReady),
        DoctorScopeView::Mixed,
        "`list_repos` lists ClusterRepository with `Api::all`, whatever the scope"
    );
    assert_eq!(
        check_scope(DoctorCheck::CredentialsPresent),
        DoctorScopeView::Mixed,
        "it reads the Secrets of those same cluster-scoped repositories"
    );
}

/// Every check states a scope, and the wire row carries it. Iterating
/// `DoctorCheck::ALL` means a check added later is covered here too.
#[test]
fn every_check_publishes_its_scope_on_the_wire() {
    for check in DoctorCheck::ALL {
        let row = view_check(&CheckResult::new(check, Outcome::Pass));
        assert_eq!(
            row.scope,
            check_scope(check),
            "the row must carry the same scope the table states for {}",
            check_id(check)
        );
    }
}

#[test]
fn a_pass_says_nothing_and_a_warn_says_one_thing() {
    let pass = view_check(&CheckResult::new(DoctorCheck::CrdsInstalled, Outcome::Pass));
    assert_eq!(pass.outcome, DoctorOutcomeView::Pass);
    assert_eq!(pass.check, "crds-installed");
    assert_eq!(pass.title, "CRDs installed");
    assert_eq!(pass.what, None);
    assert_eq!(pass.why, None);
    assert_eq!(pass.fix, None);
    assert!(pass.denied.is_empty());
    assert_eq!(pass.note, None);

    let warn = view_check(&CheckResult::new(
        DoctorCheck::WebhookRunning,
        Outcome::Warn("cannot list deployments: 500 InternalError".into()),
    ));
    assert_eq!(warn.outcome, DoctorOutcomeView::Warn);
    assert_eq!(
        warn.what.as_deref(),
        Some("cannot list deployments: 500 InternalError"),
        "a warning's one sentence is its whole story"
    );
    assert_eq!(warn.why, None, "splitting a warning would invent words");
    assert_eq!(warn.fix, None);
}

/// The wire strings for the three outcomes that predate the enum are the
/// ones the field carried as a `String`; the fourth is new.
#[test]
fn the_outcome_serializes_under_the_same_words_as_before() {
    for (severity, word) in [
        (Severity::Pass, "Pass"),
        (Severity::Warn, "Warn"),
        (Severity::Fail, "Fail"),
        (Severity::NotPermitted, "NotPermitted"),
    ] {
        assert_eq!(
            serde_json::to_value(view_outcome(severity)).unwrap(),
            serde_json::json!(word)
        );
        assert_eq!(severity.label(), word);
    }
}

/// #798: a check the user may not run carries its denials as data, with the
/// sentence and fix `Denial` writes, and no message to search.
#[test]
fn a_not_permitted_check_carries_typed_denials_and_no_sentence() {
    let row = view_check(&CheckResult::new(
        DoctorCheck::WebhookAdmits,
        Outcome::NotPermitted(vec![Denial::new(
            "create",
            "snapshotpolicies",
            Some("kopiur-system"),
        )]),
    ));
    assert_eq!(row.outcome, DoctorOutcomeView::NotPermitted);
    assert_eq!((&row.what, &row.why, &row.fix), (&None, &None, &None));
    assert_eq!(
        row.denied,
        vec![DoctorDenialView {
            verb: "create".into(),
            resource: "snapshotpolicies".into(),
            namespace: Some("kopiur-system".into()),
            sentence: "you may not create snapshotpolicies in namespace kopiur-system".into(),
            fix: "grant `create` on `snapshotpolicies` in namespace kopiur-system to run \
                      this check"
                .into(),
        }]
    );
    assert_eq!(row.note, None);
}

/// A failure that also could not read something keeps its triple and lists
/// the refusal beside it.
#[test]
fn a_failure_keeps_its_verdict_and_lists_what_it_could_not_read() {
    let row = view_check(&CheckResult::with_denials(
        DoctorCheck::NoStuckWork,
        Outcome::Fail {
            what: "a Snapshot is parked".into(),
            why: "MoverPermitted=False".into(),
            fix: "annotate the namespace".into(),
        },
        Vec::new(),
        vec![Denial::new("list", "snapshotschedules", None)],
    ));
    assert_eq!(row.outcome, DoctorOutcomeView::Fail);
    assert_eq!(row.what.as_deref(), Some("a Snapshot is parked"));
    assert_eq!(row.denied.len(), 1);
    assert_eq!(row.denied[0].sentence, "you may not list snapshotschedules");
    assert_eq!(row.denied[0].namespace, None);
}

#[test]
fn a_failure_carries_the_whole_what_why_fix_triple() {
    let fail = view_check(&CheckResult::new(
        DoctorCheck::RepositoriesReady,
        Outcome::Fail {
            what: "Repository media/nas is Failed".into(),
            why: "its password Secret is missing".into(),
            fix: "create the Secret nas-pw in namespace media".into(),
        },
    ));
    assert_eq!(fail.outcome, DoctorOutcomeView::Fail);
    assert_eq!(fail.what.as_deref(), Some("Repository media/nas is Failed"));
    assert_eq!(fail.why.as_deref(), Some("its password Secret is missing"));
    assert_eq!(
        fail.fix.as_deref(),
        Some("create the Secret nas-pw in namespace media")
    );
}

#[test]
fn the_reports_exit_code_is_the_one_the_cli_would_have_returned() {
    let all_good = DoctorReport {
        checks: vec![CheckResult::new(DoctorCheck::CrdsInstalled, Outcome::Pass)],
    };
    assert_eq!(view_report(&all_good, "2026-09-08T12:00:00Z").exit_code, 0);

    let warned = DoctorReport {
        checks: vec![CheckResult::new(
            DoctorCheck::CrdsInstalled,
            Outcome::Warn("could not verify".into()),
        )],
    };
    assert_eq!(
        view_report(&warned, "2026-09-08T12:00:00Z").exit_code,
        0,
        "a warning is not a failure"
    );

    let failed = DoctorReport {
        checks: vec![
            CheckResult::new(DoctorCheck::CrdsInstalled, Outcome::Pass),
            CheckResult::new(
                DoctorCheck::NoStuckWork,
                Outcome::Fail {
                    what: "a Snapshot is parked".into(),
                    why: "MoverPermitted=False".into(),
                    fix: "annotate the namespace".into(),
                },
            ),
        ],
    };
    let view = view_report(&failed, "2026-09-08T12:00:00Z");
    assert_eq!(view.exit_code, 1);

    // A check the user may not run is not a failure either.
    let refused = DoctorReport {
        checks: vec![CheckResult::new(
            DoctorCheck::CredentialsPresent,
            Outcome::NotPermitted(vec![Denial::new("get", "secrets", Some("media"))]),
        )],
    };
    assert_eq!(view_report(&refused, "2026-09-08T12:00:00Z").exit_code, 0);
    assert_eq!(view.checks.len(), 2, "every check that ran is reported");
    assert_eq!(view.ran_at, "2026-09-08T12:00:00Z");
}

/// The objects a check names travel one per entry, so the console can
/// point at each instead of re-reading the sentence.
#[test]
fn a_check_carries_each_object_it_names() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-09-08T11:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let row = view_check(&CheckResult::with_denials(
        DoctorCheck::RecentFailures,
        Outcome::Fail {
            what: "1 failed".into(),
            why: "it did not happen".into(),
            fix: "look".into(),
        },
        vec![
            ObjectFinding {
                kind: FindingKind::Snapshot,
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                severity: FindingSeverity::Fail,
                message: "source PVC missing".into(),
                fix: None,
                at: Some(at),
            },
            ObjectFinding {
                kind: FindingKind::ClusterRepository,
                namespace: None,
                name: "shared".into(),
                severity: FindingSeverity::Warn,
                message: "read-only".into(),
                fix: Some("switch it back".into()),
                at: None,
            },
        ],
        Vec::new(),
    ));
    assert_eq!(
        row.objects,
        vec![
            DoctorObjectView {
                kind: ObjectKind::Snapshot,
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                failing: true,
                message: "source PVC missing".into(),
                fix: None,
                at: Some("2026-09-08T11:00:00+00:00".into()),
            },
            DoctorObjectView {
                kind: ObjectKind::ClusterRepository,
                namespace: None,
                name: "shared".into(),
                failing: false,
                message: "read-only".into(),
                fix: Some("switch it back".into()),
                at: None,
            },
        ]
    );
}

/// A finding on a kind this build does not know is not an `ObjectFinding`, and
/// the console draws a check's objects *instead of* its sentence when the
/// sentence only repeats them. Left off the wire, that finding would be in
/// neither place.
#[test]
fn a_finding_on_a_kind_this_build_does_not_know_reaches_the_wire() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-09-08T11:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut result = CheckResult::new(
        DoctorCheck::RecentWarnings,
        Outcome::Warn("1 warning(s): Odd Teleport/media/nightly-1: beamed up".into()),
    );
    result.other_objects = vec![
        OtherObjectFinding {
            kind: "Teleport".into(),
            namespace: Some("media".into()),
            name: "nightly-1".into(),
            severity: FindingSeverity::Warn,
            message: "Odd: beamed up".into(),
            at: Some(at),
        },
        OtherObjectFinding {
            kind: "ClusterTeleport".into(),
            namespace: None,
            name: "hub".into(),
            severity: FindingSeverity::Fail,
            message: "down".into(),
            at: None,
        },
    ];
    let row = view_check(&result);
    assert!(row.objects.is_empty());
    assert_eq!(
        row.other_objects,
        vec![
            DoctorOtherObjectView {
                kind: "Teleport".into(),
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                failing: false,
                message: "Odd: beamed up".into(),
                at: Some("2026-09-08T11:00:00+00:00".into()),
            },
            DoctorOtherObjectView {
                kind: "ClusterTeleport".into(),
                namespace: None,
                name: "hub".into(),
                failing: true,
                message: "down".into(),
                at: None,
            },
        ]
    );
    // On the wire under its camelCase name, and present (empty) on a check
    // with none, so an older bundle and a newer one read the same shape.
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["otherObjects"][0]["kind"], "Teleport");
    let plain = serde_json::to_value(view_check(&CheckResult::new(
        DoctorCheck::CrdsInstalled,
        Outcome::Pass,
    )))
    .unwrap();
    assert_eq!(plain["otherObjects"], serde_json::json!([]));
}

#[test]
fn an_absent_checks_selector_runs_everything() {
    assert!(
        parse_checks(None).unwrap().is_none(),
        "absent must mean the full report, not an empty one"
    );
}

#[test]
fn a_checks_selector_is_a_comma_separated_subset() {
    let selected = parse_checks(Some("repositories-ready,no-stuck-work,recent-failures"))
        .unwrap()
        .expect("a named subset is Some");
    assert_eq!(
        selected,
        [
            DoctorCheck::RepositoriesReady,
            DoctorCheck::NoStuckWork,
            DoctorCheck::RecentFailures
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
    );

    // Whitespace around a token is a copy-paste artefact, not an error.
    assert_eq!(
        parse_checks(Some(" crds-installed , recent-warnings "))
            .unwrap()
            .unwrap(),
        [DoctorCheck::CrdsInstalled, DoctorCheck::RecentWarnings]
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
}

/// The query is `deny_unknown_fields` so an unknown *parameter* is a 400;
/// an unknown *value* has to be one too, and it has to say what the valid
/// ones are — a mistyped id would otherwise silently drop a diagnostic, and
/// a missing row reads as a passing one.
#[test]
fn an_unknown_check_is_a_400_naming_every_valid_id() {
    let err = parse_checks(Some("repositories-ready,no-such-check")).unwrap_err();
    assert_eq!(err.0.status, 400);
    assert!(
        err.0.what.contains("no-such-check"),
        "the refusal must name the offending id, got {}",
        err.0.what
    );
    // Every id, not just a hint — a caller cannot see this list anywhere
    // else, and the list comes from `DoctorCheck::ALL` so it cannot go
    // stale against the parser.
    for check in DoctorCheck::ALL {
        assert!(
            err.0.fix.contains(&check_id(check)),
            "the fix must name `{}`, got {}",
            check_id(check),
            err.0.fix
        );
    }
}

/// `?checks=` present but naming nothing would produce a zero-row report,
/// which looks exactly like a clean bill of health.
#[test]
fn an_empty_checks_selector_is_a_400_rather_than_an_empty_report() {
    for raw in ["", " ", ",", " , "] {
        let Err(err) = parse_checks(Some(raw)) else {
            panic!("{raw:?} names no check and must be refused, not run as everything");
        };
        assert_eq!(err.0.status, 400);
        assert!(
            err.0.why.contains("empty report"),
            "the refusal must explain why an empty selector is dangerous, got {}",
            err.0.why
        );
    }
}

#[test]
fn the_windows_default_and_are_bounded() {
    assert_eq!(
        window(None, DEFAULT_STUCK_THRESHOLD, "stuckThreshold").unwrap(),
        DEFAULT_STUCK_THRESHOLD
    );
    assert_eq!(
        window(Some(300), DEFAULT_STUCK_THRESHOLD, "stuckThreshold").unwrap(),
        Duration::from_secs(300)
    );

    let zero = window(Some(0), DEFAULT_STUCK_THRESHOLD, "stuckThreshold").unwrap_err();
    assert_eq!(zero.0.status, 400);
    assert!(zero.0.fix.contains("stuckThreshold"), "got {}", zero.0.fix);

    let huge = window(
        Some(MAX_WINDOW_SECONDS + 1),
        DEFAULT_FAILURE_LOOKBACK,
        "failureLookback",
    )
    .unwrap_err();
    assert_eq!(huge.0.status, 400);
    assert!(huge.0.what.contains("year"), "got {}", huge.0.what);
}

/// Doctor quotes the same event notes `/events` does, so the console masks them
/// the same way.
#[test]
fn the_console_masks_event_text_as_the_events_endpoint_does() {
    let params = doctor_params(None, &DoctorQuery::default()).unwrap();
    assert_eq!(
        (params.event_text)("connect failed: --password hunter2"),
        "connect failed: --password ***"
    );
}
