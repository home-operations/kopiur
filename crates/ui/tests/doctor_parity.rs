//! `kubectl kopiur doctor` and the console's Doctor must say the same thing
//! about the same cluster (issue #695).
//!
//! Both surfaces render one [`kopiur_ops::doctor::DoctorReport`], and still
//! disagreed: the CLI scoped its run to the kubeconfig context's namespace
//! while the console ran cluster-wide, so the CLI printed `ok` for failures the
//! console showed. This file is the ratchet that keeps them together:
//!
//! - one fixture report, rendered by the CLI's text renderer and by the
//!   console's wire projection, must yield the same `(check, severity)` rows,
//!   in the same order, as the report itself ([`DoctorReport::verdicts`]);
//! - every check in [`DoctorCheck::ALL`], at every severity, must survive both
//!   renderers — a check one surface drops, or colours differently, fails here;
//! - with no explicit namespace, both surfaces must read the same scope.

use chrono::{DateTime, Utc};
use kopiur_api::{Restore, Snapshot};
use kopiur_ops::doctor::{
    CREATE_SECRET_FIX, CheckResult, ConnectEvidence, CredentialRow, Denial, DoctorCheck,
    DoctorParams, DoctorReport, Outcome, SecretProbe, Severity, Work, WorkKind,
    classify_admission_probe, credentials_outcome, doctor_scope, work_checks,
};
use kopiur_ops::{OpsCtx, Scope};
use kopiur_ui_model::views::DoctorOutcomeView;

const NOW: &str = "2026-11-08T16:00:00Z";

fn now() -> DateTime<Utc> {
    NOW.parse().expect("fixed clock")
}

fn ago(minutes: i64) -> String {
    (now() - chrono::Duration::minutes(minutes)).to_rfc3339()
}

/// A terminally Failed Snapshot, decoded the cluster's way (JSON → typed).
fn failed_snapshot(namespace: &str, name: &str, minutes_ago: i64) -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": namespace, "creationTimestamp": ago(minutes_ago + 1) },
        "spec": {},
        "status": {
            "phase": "Failed",
            "conditions": [
                { "type": "Ready", "status": "False", "reason": "MoverJobFailed",
                  "message": "the backup failed (repository connect, RepositoryUnavailable)",
                  "lastTransitionTime": ago(minutes_ago) },
                { "type": "Stalled", "status": "True", "reason": "MoverJobFailed",
                  "message": "the backup failed (repository connect, RepositoryUnavailable)",
                  "lastTransitionTime": ago(minutes_ago) },
            ],
        },
    }))
    .expect("snapshot fixture")
}

fn params() -> DoctorParams {
    DoctorParams {
        stuck_threshold: std::time::Duration::from_secs(3600),
        failure_lookback: std::time::Duration::from_secs(24 * 3600),
        operator_namespace: None,
        checks: None,
        event_text: str::to_string,
    }
}

/// The CLI's rows: `(title, severity)` per check line of the text report.
fn cli_rows(text: &str) -> Vec<(String, Severity)> {
    text.lines()
        // A check line is two spaces and a word; `why:`/`fix:` continuation
        // lines are indented further, the summary is not indented at all.
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .map(|l| {
            let rest = l.trim_start();
            let (word, title) = rest.split_once(' ').expect("word then title");
            let severity = match word {
                "ok" => Severity::Pass,
                "skip" => Severity::NotPermitted,
                "warn" => Severity::Warn,
                "FAIL" => Severity::Fail,
                other => panic!("the CLI printed an unknown severity word `{other}`: {l}"),
            };
            let title = title.trim_start();
            let title = title.split_once(": ").map_or(title, |(t, _)| t);
            (title.to_string(), severity)
        })
        .collect()
}

/// The console's rows: `(id, severity)` per check of the wire view.
fn ui_rows(report: &DoctorReport) -> Vec<(String, String, Severity)> {
    kopiur_ui::api::doctor::view_report(report, NOW)
        .checks
        .into_iter()
        .map(|c| {
            let severity = match c.outcome {
                DoctorOutcomeView::Pass => Severity::Pass,
                DoctorOutcomeView::NotPermitted => Severity::NotPermitted,
                DoctorOutcomeView::Warn => Severity::Warn,
                DoctorOutcomeView::Fail => Severity::Fail,
            };
            (c.check, c.title, severity)
        })
        .collect()
}

/// Render `report` through both surfaces and assert they agree with the report
/// and with each other, row for row.
fn assert_parity(report: &DoctorReport) {
    let expected = report.verdicts();
    let cli = cli_rows(&kopiur_cli::cmd::doctor::render(
        report,
        &Scope::All,
        kopiur_cli::cmd::doctor::Detail::Summary,
    ));
    let ui = ui_rows(report);
    assert_eq!(cli.len(), expected.len(), "CLI rows: {cli:?}");
    assert_eq!(ui.len(), expected.len(), "console rows: {ui:?}");
    for (((id, severity), (cli_title, cli_sev)), (ui_id, ui_title, ui_sev)) in
        expected.iter().zip(&cli).zip(&ui)
    {
        assert_eq!(ui_id, id, "the console names the check by its shared id");
        assert_eq!(cli_title, ui_title, "both surfaces title `{id}` the same");
        assert_eq!(cli_sev, severity, "the CLI's severity for `{id}`");
        assert_eq!(ui_sev, severity, "the console's severity for `{id}`");
    }
}

/// The #695 shape: a recent failure in one namespace, three weeks of retained
/// history in another, a healthy rest — evaluated once, rendered twice.
#[test]
fn one_fixture_report_reads_the_same_on_both_surfaces() {
    let work = Work {
        snapshots: vec![
            failed_snapshot("media", "nightly-1", 30),
            failed_snapshot(
                "id",
                "id-20261020083200-pvc-pocket-id-b6690cd9",
                60 * 24 * 21,
            ),
            failed_snapshot(
                "id",
                "id-20261020093200-pvc-pocket-id-e601b834",
                60 * 24 * 21 - 60,
            ),
        ],
        ..Work::default()
    };
    let mut checks: Vec<CheckResult> = [
        DoctorCheck::CrdsInstalled,
        DoctorCheck::ControllerRunning,
        DoctorCheck::WebhookRunning,
        DoctorCheck::WebhookAdmits,
        DoctorCheck::RepositoriesReady,
        DoctorCheck::CredentialsPresent,
        DoctorCheck::SnapshotReplications,
    ]
    .into_iter()
    .map(|c| CheckResult::new(c, Outcome::Pass))
    .collect();
    checks.extend(work_checks(&work, &params(), now()));
    checks.push(CheckResult::new(
        DoctorCheck::RecentWarnings,
        Outcome::Warn("1 warning(s) on kopiur objects in the last hour".into()),
    ));
    let report = DoctorReport { checks };

    // The fixture means what it says: the recent failure fails the check.
    let recent = report
        .verdicts()
        .into_iter()
        .find(|(id, _)| id == "recent-failures")
        .expect("recent-failures ran");
    assert_eq!(recent.1, Severity::Fail);
    assert_parity(&report);

    // History alone warns — on both surfaces.
    let history = Work {
        snapshots: vec![failed_snapshot("id", "old", 60 * 24 * 21)],
        ..work
    };
    let report = DoctorReport {
        checks: work_checks(&history, &params(), now()),
    };
    assert_eq!(
        report.verdicts(),
        vec![
            ("no-stuck-work".to_string(), Severity::Pass),
            ("recent-failures".to_string(), Severity::Warn),
            ("run-outcomes".to_string(), Severity::Pass),
        ]
    );
    assert_parity(&report);
}

/// The ratchet: every check doctor has, at every severity, renders on both
/// surfaces with the same verdict. A check added to the enum is covered with no
/// edit here; a renderer that drops or recolours one fails.
#[test]
fn every_check_at_every_severity_renders_identically_on_both_surfaces() {
    let denied = || vec![Denial::new("list", "snapshotschedules", None)];
    let fail = || Outcome::Fail {
        what: "broken".into(),
        why: "because".into(),
        fix: "fix it".into(),
    };
    // Each verdict alone, then each beside a refused request: a Pass with a
    // denial becomes NotPermitted on both surfaces, a Warn or Fail keeps its
    // verdict on both.
    for (outcome, denied) in [
        (Outcome::Pass, Vec::new()),
        (Outcome::Warn("could not verify".into()), Vec::new()),
        (Outcome::NotPermitted(denied()), Vec::new()),
        (fail(), Vec::new()),
        (Outcome::Pass, denied()),
        (Outcome::Warn("could not verify".into()), denied()),
        (fail(), denied()),
    ] {
        let report = DoctorReport {
            checks: DoctorCheck::ALL
                .iter()
                .map(|c| CheckResult::with_denials(*c, outcome.clone(), Vec::new(), denied.clone()))
                .collect(),
        };
        assert_parity(&report);
    }
}

/// A Snapshot parked on the privileged-mover gate, decoded the cluster's way.
fn blocked_snapshot() -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": "nightly-1", "namespace": "media", "creationTimestamp": ago(5) },
        "spec": {},
        "status": {
            "phase": "Pending",
            "conditions": [{
                "type": kopiur_api::consts::MOVER_PERMITTED_CONDITION,
                "status": "False",
                "reason": kopiur_api::consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
                "message": "the mover needs elevated privileges; run: kubectl annotate \
                            namespace media kopiur.home-operations.com/privileged-movers=true",
                "lastTransitionTime": ago(4),
            }],
        },
    }))
    .expect("snapshot fixture")
}

/// One credential Secret the caller was refused, with what the repository's
/// status proves about it.
fn refused_secret(evidence: ConnectEvidence) -> CredentialRow {
    CredentialRow {
        repository: kopiur_ops::doctor::FindingTarget {
            kind: kopiur_ops::doctor::FindingKind::Repository,
            namespace: Some("media".into()),
            name: "nas".into(),
        },
        namespace: Some("media".into()),
        name: "nas-pw".into(),
        probe: SecretProbe::Denied,
        evidence,
        fix: CREATE_SECRET_FIX,
    }
}

/// The 403 an impersonated console user gets for the admission probe.
fn create_refused() -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure(
            "snapshotpolicies.kopiur.home-operations.com is forbidden: User \"alice\" cannot \
             create resource \"snapshotpolicies\"",
            "Forbidden",
        )
        .with_code(403)
        .boxed(),
    )
}

/// The #798 report: what a console user who may read neither Secrets nor
/// SnapshotSchedules, and may not create SnapshotPolicies, is shown. Every row
/// comes out of the functions a live run goes through.
fn console_user_report() -> DoctorReport {
    let pass = |check| CheckResult::new(check, Outcome::Pass);
    let work = Work {
        snapshots: vec![blocked_snapshot()],
        restores: Vec::<Restore>::new(),
        schedules: Vec::new(),
        policies: Vec::new(),
        maintenances: vec![],
        degraded: vec![(
            WorkKind::Schedules,
            Outcome::NotPermitted(vec![Denial::new("list", "snapshotschedules", None)]),
        )],
        ..Work::default()
    };
    let mut checks = vec![
        pass(DoctorCheck::CrdsInstalled),
        pass(DoctorCheck::ControllerRunning),
        pass(DoctorCheck::WebhookRunning),
        CheckResult::new(
            DoctorCheck::WebhookAdmits,
            classify_admission_probe(Err(&create_refused()), "kopiur-system"),
        ),
        pass(DoctorCheck::RepositoriesReady),
        credentials_outcome(&[refused_secret(ConnectEvidence::Connected {
            ready_since: Some(now() - chrono::Duration::hours(1)),
        })]),
        pass(DoctorCheck::SnapshotReplications),
    ];
    checks.extend(work_checks(&work, &params(), now()));
    checks.push(pass(DoctorCheck::RecentWarnings));
    DoctorReport { checks }
}

/// #798 on both surfaces: the refused probe and the refused listing are not
/// permitted, the covered Secret is a noted pass, and the blocked Snapshot
/// still fails beside the listing it could not make.
#[test]
fn the_console_users_report_reads_the_same_on_both_surfaces() {
    let report = console_user_report();
    assert_eq!(
        report.verdicts(),
        vec![
            ("crds-installed".to_string(), Severity::Pass),
            ("controller-running".to_string(), Severity::Pass),
            ("webhook-running".to_string(), Severity::Pass),
            ("webhook-admits".to_string(), Severity::NotPermitted),
            ("repositories-ready".to_string(), Severity::Pass),
            ("credentials-present".to_string(), Severity::Pass),
            ("snapshot-replications".to_string(), Severity::Pass),
            ("no-stuck-work".to_string(), Severity::Fail),
            ("recent-failures".to_string(), Severity::NotPermitted),
            ("run-outcomes".to_string(), Severity::NotPermitted),
            ("recent-warnings".to_string(), Severity::Pass),
        ]
    );
    assert_eq!(
        report.exit_code(),
        1,
        "only the blocked Snapshot fails the run"
    );
    assert_parity(&report);

    // Both renderers say the denial in `Denial`'s words, and neither prints
    // kube's `Status` struct.
    let cli = kopiur_cli::cmd::doctor::render(
        &report,
        &Scope::All,
        kopiur_cli::cmd::doctor::Detail::Summary,
    );
    let ui = serde_json::to_string(&kopiur_ui::api::doctor::view_report(&report, NOW)).unwrap();
    for denial in report.checks.iter().flat_map(|c| &c.denied) {
        assert!(ui.contains(&denial.sentence()), "{ui}");
        assert!(ui.contains(&denial.fix()), "{ui}");
    }
    assert!(
        cli.contains("you may not create snapshotpolicies in namespace kopiur-system"),
        "{cli}"
    );
    assert!(
        cli.contains("not checked: you may not list snapshotschedules"),
        "{cli}"
    );
    assert!(
        cli.contains("11 check(s): 1 failed, 0 warning(s), 3 not permitted"),
        "{cli}"
    );
    for text in [&cli, &ui] {
        assert!(!text.contains("Status {"), "{text}");
    }
}

/// The SPA's doctor fixtures are this file, and this file is what the server
/// emits: the report above through `view_report`, plus the two other shapes
/// the credentials check can take for a refused Secret. A change to a check's
/// words or to the wire shape fails here until the fixture is regenerated:
///
/// ```sh
/// KOPIUR_UPDATE_FIXTURES=1 cargo test -p kopiur-ui --test doctor_parity
/// ```
#[test]
fn the_consoles_test_fixture_is_what_the_server_emits() {
    use kopiur_ui::api::doctor::{view_check, view_report};

    let emitted = serde_json::json!({
        "report": view_report(&console_user_report(), NOW),
        "credentialsNotPermitted":
            view_check(&credentials_outcome(&[refused_secret(ConnectEvidence::None)])),
        "credentialsUnreadable": view_check(&credentials_outcome(&[CredentialRow {
            probe: SecretProbe::Unreadable("500 InternalError: etcd timeout".into()),
            ..refused_secret(ConnectEvidence::None)
        }])),
    });
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/src/testing/doctorReport.json");
    if std::env::var_os("KOPIUR_UPDATE_FIXTURES").is_some() {
        let mut text = serde_json::to_string_pretty(&emitted).expect("serialize the fixture");
        text.push('\n');
        std::fs::write(&path, text).expect("write the fixture");
    }
    let on_disk: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())),
    )
    .expect("the fixture is JSON");
    assert_eq!(
        on_disk,
        emitted,
        "{} is stale; regenerate it with \
         `KOPIUR_UPDATE_FIXTURES=1 cargo test -p kopiur-ui --test doctor_parity`",
        path.display()
    );
}

/// With no namespace named, both surfaces read every namespace; with one named,
/// both read exactly it. The CLI used to inherit the kubeconfig namespace here.
#[tokio::test]
async fn both_surfaces_scope_a_run_the_same_way() {
    let ctx = |scope: Scope| OpsCtx {
        client: kube::Client::try_from(kube::Config::new(
            "http://127.0.0.1:1/".parse().expect("a literal URL parses"),
        ))
        .expect("a Config with no auth builds a Client"),
        namespace: "kopiur-system".to_string(),
        scope,
        field_manager: "kopiur-test".to_string(),
    };
    for explicit in [None, Some("media")] {
        // The CLI's context arrives already narrowed to the kubeconfig namespace.
        let cli = kopiur_cli::cmd::doctor::doctor_ctx(
            &ctx(Scope::Namespace("kopiur-system".into())),
            explicit,
        );
        let ui = kopiur_ui::api::doctor::scoped_for(ctx(Scope::All), explicit);
        assert_eq!(cli.scope, ui.scope, "explicit namespace {explicit:?}");
        assert_eq!(cli.scope, doctor_scope(explicit));
    }
    assert_eq!(doctor_scope(None), Scope::All);
}

/// #871: a failed latest run (a schedule's `LastRunSucceeded=False`) fails the
/// run-outcomes check identically on both surfaces.
#[test]
fn a_run_outcomes_finding_reads_the_same_on_both_surfaces() {
    let schedule: kopiur_api::SnapshotSchedule = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotSchedule",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": { "policyRef": { "name": "nightly" }, "schedule": { "cron": "0 2 * * *" } },
        "status": { "conditions": [{
            "type": kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION, "status": "False",
            "reason": "RunFailed", "message": "1 of 1 Snapshot(s) failed",
            "lastTransitionTime": ago(30),
        }] },
    }))
    .expect("schedule fixture");
    let work = Work {
        schedules: vec![schedule],
        ..Work::default()
    };
    let report = DoctorReport {
        checks: work_checks(&work, &params(), now()),
    };
    let run = report
        .verdicts()
        .into_iter()
        .find(|(id, _)| id == "run-outcomes")
        .expect("run-outcomes ran");
    assert_eq!(run.1, Severity::Fail);
    assert_parity(&report);
}
