use super::*;

#[test]
fn a_refused_request_is_not_permitted_with_the_grant_named() {
    let outcome = degraded_for("list", "secrets", Some("media"), &forbidden_error());
    let Outcome::NotPermitted(denied) = &outcome else {
        panic!("a 403 must be NotPermitted, got {outcome:?}");
    };
    assert_eq!(denied, &[Denial::new("list", "secrets", Some("media"))]);
    assert_eq!(outcome.severity(), Severity::NotPermitted);
    assert_eq!(
        denied[0].sentence(),
        "you may not list secrets in namespace media"
    );
    assert_eq!(
        denied[0].fix(),
        "grant `list` on `secrets` in namespace media to run this check"
    );
    // Cluster-wide: no namespace clause.
    let cluster = Denial::new("get", "customresourcedefinitions", None);
    assert_eq!(
        cluster.sentence(),
        "you may not get customresourcedefinitions"
    );
    assert_eq!(
        cluster.fix(),
        "grant `get` on `customresourcedefinitions` to run this check"
    );
}

/// A transport or server error is still a Warn, and its words are short:
/// the `Status` struct never reaches a report (#798).
#[test]
fn an_unreadable_listing_warns_without_the_status_dump() {
    let e = api_error(500, "InternalError", "etcd timeout");
    let Outcome::Warn(msg) = degraded_for("list", "secrets", None, &e) else {
        panic!("a 500 must stay a Warn");
    };
    assert_eq!(msg, "cannot list secrets: 500 InternalError: etcd timeout");
    assert_eq!(
        short_kube_error(&forbidden_error()).split(':').next(),
        Some("403 Forbidden")
    );
    for text in [msg, short_kube_error(&forbidden_error())] {
        assert!(!text.contains("Status {"), "{text}");
    }
    // The shape being replaced really does dump the struct.
    assert!(format!("{}", forbidden_error()).contains("Status {"));
}

// --- the admission probe's classifier ------------------------------------

#[test]
fn the_admission_probe_classifier_reads_each_answer() {
    let ns = "kopiur-system";
    let denied_by_kopiur = api_error(
        403,
        "Forbidden",
        "admission webhook \"validate.kopiur.home-operations.com\" denied the request: bad ref",
    );
    assert!(matches!(
        classify_admission_probe(Err(&denied_by_kopiur), ns),
        Outcome::Pass
    ));

    let denied_by_other = api_error(
        403,
        "Forbidden",
        "admission webhook \"validate.kyverno.svc\" denied the request: policy",
    );
    let Outcome::Warn(msg) = classify_admission_probe(Err(&denied_by_other), ns) else {
        panic!("another webhook's denial must warn");
    };
    assert!(
        msg.contains("a non-kopiur webhook denied the probe"),
        "{msg}"
    );

    assert!(matches!(
        classify_admission_probe(Ok(()), ns),
        Outcome::Fail { .. }
    ));

    let unreachable = api_error(
        500,
        "InternalError",
        "failed calling webhook \"validate.kopiur.home-operations.com\": connection refused",
    );
    let Outcome::Fail { what, .. } = classify_admission_probe(Err(&unreachable), ns) else {
        panic!("an unreachable webhook must fail");
    };
    assert_eq!(what, "the API server cannot call the kopiur webhook");

    let other = api_error(503, "ServiceUnavailable", "try again");
    let Outcome::Warn(msg) = classify_admission_probe(Err(&other), ns) else {
        panic!("anything else is inconclusive");
    };
    assert_eq!(
        msg,
        "admission probe inconclusive: 503 ServiceUnavailable: try again"
    );
}

/// #798: a caller without `create` on snapshotpolicies is not permitted to
/// run the probe. It is not a warning about the webhook.
#[test]
fn a_refused_admission_probe_is_not_permitted() {
    let refused = api_error(
        403,
        "Forbidden",
        "snapshotpolicies.kopiur.home-operations.com is forbidden: User \"alice\" cannot \
             create resource \"snapshotpolicies\"",
    );
    let outcome = classify_admission_probe(Err(&refused), "kopiur-system");
    let Outcome::NotPermitted(denied) = outcome else {
        panic!("a 403 that no webhook wrote must be NotPermitted, got {outcome:?}");
    };
    assert_eq!(
        denied,
        vec![Denial::new(
            "create",
            "snapshotpolicies",
            Some("kopiur-system")
        )]
    );
}

// --- Pass + denial ---------------------------------------------------------

#[test]
fn a_pass_with_any_denial_is_not_permitted_and_other_verdicts_keep_theirs() {
    let denial = Denial::new("list", "repositories", None);
    let check = DoctorCheck::SnapshotReplications;

    let clean = CheckResult::with_denials(check, Outcome::Pass, Vec::new(), Vec::new());
    assert!(matches!(clean.outcome, Outcome::Pass));
    assert!(clean.denied.is_empty());

    let pass = CheckResult::with_denials(
        check,
        Outcome::Pass,
        Vec::new(),
        vec![denial.clone(), denial.clone()],
    );
    assert_eq!(pass.outcome.severity(), Severity::NotPermitted);
    assert_eq!(pass.denied, vec![denial.clone()], "repeats are dropped");

    let warn = CheckResult::with_denials(
        check,
        Outcome::Warn("suspended".into()),
        Vec::new(),
        vec![denial.clone()],
    );
    assert_eq!(warn.outcome.severity(), Severity::Warn);
    assert_eq!(warn.denied, vec![denial.clone()]);

    let fail = CheckResult::with_denials(
        check,
        Outcome::Fail {
            what: "w".into(),
            why: "y".into(),
            fix: "f".into(),
        },
        Vec::new(),
        vec![denial.clone()],
    );
    assert_eq!(fail.outcome.severity(), Severity::Fail);
    assert_eq!(fail.denied, vec![denial.clone()]);

    // A NotPermitted outcome repeats its own list in `denied`.
    let own = CheckResult::new(check, Outcome::NotPermitted(vec![denial.clone()]));
    assert_eq!(own.denied, vec![denial]);
}

/// Only a `Fail` exits 1: a check the caller may not run does not.
#[test]
fn a_not_permitted_check_does_not_fail_the_run() {
    let denied = Outcome::NotPermitted(vec![Denial::new("get", "secrets", Some("media"))]);
    assert_eq!(report(vec![Outcome::Pass, denied]).exit_code(), 0);
}

/// The ratchet for #798: no check marks a denial in its words, so no
/// renderer can be tempted to look for one. Every non-test line of Rust in
/// the workspace is free of the old marker.
#[test]
fn no_rust_source_carries_the_old_permission_marker() {
    fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read a source directory") {
            let path = entry.expect("read a directory entry").path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if path.is_dir() {
                // Build output, the SPA's dependencies, and test-only trees.
                if !matches!(name, "target" | "node_modules" | "tests") {
                    rust_files(&path, out);
                }
            } else if name.ends_with(".rs") && name != "tests.rs" {
                out.push(path);
            }
        }
    }
    // Spelled in two halves so this test is not its own offender.
    let marker = format!("({})", "RBAC");
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/ops has a parent");
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    assert!(
        files.len() > 50,
        "the walk found the workspace: {}",
        files.len()
    );
    let mut offenders = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a source file");
        // Everything from the test module on is test code.
        let shipped = text.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
        if shipped.contains(&marker) {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "a permission denial is `Outcome::NotPermitted` with a typed `Denial`, never a \
             marker in a message. Offenders: {offenders:?}"
    );
}
