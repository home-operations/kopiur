use super::*;
use kopiur_ops::doctor::{
    CREATE_SECRET_FIX, ConnectEvidence, CredentialRow, DoctorCheck, FindingKind, FindingTarget,
    SecretProbe, credentials_outcome,
};

fn report(outcomes: Vec<Outcome>) -> DoctorReport {
    DoctorReport {
        checks: outcomes
            .into_iter()
            .map(|outcome| CheckResult::new(DoctorCheck::CrdsInstalled, outcome))
            .collect(),
    }
}

fn secrets_denied() -> Denial {
    Denial::new("get", "secrets", Some("media"))
}

/// A check the caller may not run is `skip`, with the denial's own sentence
/// and fix, and its own count in the summary. It is not a warning.
#[test]
fn a_not_permitted_check_renders_as_skip_with_its_fix() {
    let text = render(
        &report(vec![
            Outcome::Pass,
            Outcome::NotPermitted(vec![
                secrets_denied(),
                Denial::new("list", "repositories", None),
            ]),
        ]),
        &Scope::All,
        Detail::Summary,
    );
    assert!(
        text.contains(
            "  skip  CRDs installed: you may not get secrets in namespace media; you may \
                 not list repositories\n        fix: grant `get` on `secrets` in namespace media \
                 to run this check; grant `list` on `repositories` to run this check\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("2 check(s): 0 failed, 0 warning(s), 1 not permitted"),
        "{text}"
    );
}

/// A credentials check that is not permitted names the Secret nothing
/// vouches for, beneath the denial and its fix.
#[test]
fn a_not_permitted_credentials_check_names_the_secret_it_could_not_check() {
    let result = credentials_outcome(&[CredentialRow {
        repository: FindingTarget {
            kind: FindingKind::ClusterRepository,
            namespace: None,
            name: "ragnar".into(),
        },
        namespace: Some("vault".into()),
        name: "s3-keys".into(),
        probe: SecretProbe::Denied,
        evidence: ConnectEvidence::None,
        fix: CREATE_SECRET_FIX,
    }]);
    assert_eq!(
        render_check(&result, Detail::Summary),
        "  skip  credential secrets present: you may not get secrets in namespace vault\n        \
             fix: grant `get` on `secrets` in namespace vault to run this check\n        \
             note: Secret vault/s3-keys was not checked\n"
    );
}

/// The credentials check's noted pass: `ok`, with the note on the line.
#[test]
fn a_noted_pass_prints_its_note() {
    let result = credentials_outcome(&[CredentialRow {
        repository: FindingTarget {
            kind: FindingKind::Repository,
            namespace: Some("media".into()),
            name: "nas".into(),
        },
        namespace: Some("media".into()),
        name: "nas-pw".into(),
        probe: SecretProbe::Denied,
        evidence: ConnectEvidence::Connected { ready_since: None },
        fix: CREATE_SECRET_FIX,
    }]);
    let text = render(
        &DoctorReport {
            checks: vec![result],
        },
        &Scope::All,
        Detail::Summary,
    );
    assert!(
        text.contains(
            "  ok    credential secrets present: Secret media/nas-pw is not readable by \
                 you; the controller connected with it\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("1 check(s): 0 failed, 0 warning(s), 0 not permitted"),
        "{text}"
    );
}

/// A failure that also could not read something keeps its verdict and adds
/// what was not checked.
#[test]
fn a_failure_with_a_denial_lists_what_was_not_checked() {
    let result = CheckResult::with_denials(
        DoctorCheck::NoStuckWork,
        Outcome::Fail {
            what: "snapshot media/nightly-1: blocked".into(),
            why: "it waits".into(),
            fix: "act".into(),
        },
        Vec::new(),
        vec![Denial::new("list", "snapshotschedules", None)],
    );
    let text = render(
        &DoctorReport {
            checks: vec![result],
        },
        &Scope::All,
        Detail::Summary,
    );
    assert!(
        text.contains(
            "        fix: act\n        not checked: you may not list snapshotschedules\n        \
                 fix: grant `list` on `snapshotschedules` to run this check\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("1 failed, 0 warning(s), 0 not permitted"),
        "{text}"
    );
}

#[test]
fn render_carries_what_why_fix_for_failures() {
    let text = render(
        &report(vec![
            Outcome::Pass,
            Outcome::Warn("cannot list deployments: 500 InternalError".into()),
            Outcome::Fail {
                what: "missing CRD(s): snapshots.kopiur.home-operations.com".into(),
                why: "without the CRDs the API server rejects every kopiur object".into(),
                fix: "install kopiur".into(),
            },
        ]),
        &Scope::All,
        Detail::Summary,
    );
    assert!(text.contains("ok    CRDs installed"), "{text}");
    assert!(
        text.contains("warn  CRDs installed: cannot list deployments"),
        "{text}"
    );
    assert!(
        text.contains("FAIL  CRDs installed: missing CRD(s)"),
        "{text}"
    );
    assert!(text.contains("why: without the CRDs"), "{text}");
    assert!(text.contains("fix: install kopiur"), "{text}");
    assert!(
        text.contains(
            "3 check(s): 1 failed, 1 warning(s), 0 not permitted (scope: every namespace)"
        ),
        "{text}"
    );
}

/// A context pointed at a closed port; only its scope is read here.
fn ctx_in(namespace: &str, scope: Scope) -> KubeCtx {
    KubeCtx {
        client: kube::Client::try_from(kube::Config::new(
            "http://127.0.0.1:1/".parse().expect("a literal URL parses"),
        ))
        .expect("a Config with no auth builds a Client"),
        namespace: namespace.to_string(),
        scope,
        field_manager: "kopiur-test".to_string(),
    }
}

/// #695: `kubectl kopiur doctor` with a kubeconfig context namespace of
/// `kopiur-system` examined only that namespace, so it printed `ok` for the
/// failures and warnings the console (cluster-wide) showed everywhere
/// else. The context namespace must not narrow doctor; only `-n` does.
#[tokio::test]
async fn doctor_reads_every_namespace_unless_one_is_named_explicitly() {
    // `connect` scoped the context to the kubeconfig namespace...
    let defaulted = ctx_in("kopiur-system", Scope::Namespace("kopiur-system".into()));
    // ...and doctor widens it back, keeping the context namespace (the
    // admission probe dry-runs into it).
    let ctx = doctor_ctx(&defaulted, None);
    assert_eq!(ctx.scope, Scope::All);
    assert_eq!(ctx.namespace, "kopiur-system");

    let narrowed = doctor_ctx(&defaulted, Some("media"));
    assert_eq!(narrowed.scope, Scope::Namespace("media".into()));
}

#[test]
fn the_summary_names_the_scope_it_read() {
    let text = render(
        &report(vec![Outcome::Pass]),
        &Scope::Namespace("media".into()),
        Detail::Summary,
    );
    assert!(text.contains("(scope: namespace media)"), "{text}");
}

/// A capped sentence never hides an object: the default report says how many
/// there are and how to list them, and `-o wide` prints each one.
#[test]
fn every_object_behind_a_capped_sentence_is_reachable() {
    let rows: Vec<CredentialRow> = (0..7)
        .map(|i| CredentialRow {
            repository: FindingTarget {
                kind: FindingKind::Repository,
                namespace: Some("media".into()),
                name: format!("nas-{i}"),
            },
            namespace: Some("media".into()),
            name: "pw".into(),
            probe: SecretProbe::Missing,
            evidence: ConnectEvidence::None,
            fix: CREATE_SECRET_FIX,
        })
        .collect();
    let all = credentials_outcome(&rows);
    let summary = render_check(&all, Detail::Summary);
    assert!(!summary.contains("nas-6"), "{summary}");
    assert!(
        summary.ends_with("        objects: 7; list them all with `-o wide`\n"),
        "{summary}"
    );
    let wide = render_check(&all, Detail::EveryObject);
    assert!(
        wide.contains(
            "        - FAIL Repository/media/nas-6: secret media/pw not found\n          \
             fix: create the Secret in the named namespace (or enable credentialProjection)\n"
        ),
        "{wide}"
    );

    let few = render_check(&credentials_outcome(&rows[..2]), Detail::Summary);
    assert!(
        !few.contains("-o wide"),
        "the sentence names them all: {few}"
    );
}

/// A warning on a kind this plugin does not know is past the sentence's cap and
/// cannot be a finding, but `-o wide` still prints it.
#[tokio::test]
async fn wide_lists_warnings_on_kinds_this_plugin_does_not_know() {
    let now: DateTime<Utc> = "2026-06-11T12:00:00Z".parse().unwrap();
    let mut ctx = ctx_in("media", Scope::All);
    ctx.client = kopiur_testkit::routed_client("media", move |_| {
        let events: Vec<serde_json::Value> = (0..7)
            .map(|i| {
                serde_json::json!({
                    "metadata": { "name": format!("e{i}"), "namespace": "media" },
                    "eventTime": format!("2026-06-11T11:5{}:00.000000Z", 8 - i),
                    "type": "Warning", "reason": "Lost", "note": "gone",
                    "regarding": {
                        "apiVersion": "kopiur.home-operations.com/v1alpha1",
                        "kind": "Teleport", "namespace": "media", "name": format!("t{i}"),
                    },
                })
            })
            .collect();
        (
            http::StatusCode::OK,
            serde_json::json!({ "metadata": {}, "items": events }),
        )
    });
    let params = DoctorParams {
        stuck_threshold: std::time::Duration::from_secs(3600),
        failure_lookback: std::time::Duration::from_secs(3600),
        operator_namespace: None,
        checks: Some([DoctorCheck::RecentWarnings].into()),
        event_text: str::to_string,
    };
    let report = run_all(&ctx, &params, now).await;
    let summary = render(&report, &Scope::All, Detail::Summary);
    assert!(!summary.contains("t6"), "{summary}");
    assert!(
        summary.contains("objects: 7; list them all with `-o wide`"),
        "{summary}"
    );
    let wide = render(&report, &Scope::All, Detail::EveryObject);
    assert!(
        wide.contains("        - warn Teleport/media/t6: Lost: gone\n"),
        "{wide}"
    );
}
