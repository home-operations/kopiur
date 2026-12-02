//! Request plumbing and the problem documents for capped reads and browse sessions.

use super::*;

// --- request plumbing ---------------------------------------------------

#[test]
fn a_requested_ttl_is_clamped_into_the_operators_range() {
    let max = Duration::from_secs(900);
    assert_eq!(session_ttl(None, max), max, "no request means the maximum");
    assert_eq!(session_ttl(Some(300), max), Duration::from_secs(300));
    assert_eq!(
        session_ttl(Some(86_400), max),
        max,
        "a request never raises the operator's ceiling"
    );
    assert_eq!(
        session_ttl(Some(0), max),
        MIN_SESSION_TTL,
        "a session that expires before its pod is ready helps nobody"
    );
    // A deployment whose ceiling is below the floor still gets its ceiling.
    let tiny = Duration::from_secs(10);
    assert_eq!(session_ttl(Some(0), tiny), tiny);
    assert_eq!(session_ttl(Some(600), tiny), tiny);
}

#[test]
fn the_session_body_is_optional_but_strict_when_present() {
    assert_eq!(parse_session_body(b"").expect("empty").ttl_seconds, None);
    assert_eq!(
        parse_session_body(b"  \n").expect("whitespace").ttl_seconds,
        None
    );
    assert_eq!(
        parse_session_body(br#"{"ttlSeconds": 300}"#)
            .expect("the documented shape")
            .ttl_seconds,
        Some(300)
    );
    assert_eq!(
        parse_session_body(b"{}")
            .expect("an empty object")
            .ttl_seconds,
        None
    );

    // A typo must not be silently ignored — it would be a session with the
    // wrong lifetime and no way for the user to tell.
    let error = parse_session_body(br#"{"ttl_seconds": 300}"#).expect_err("snake_case typo");
    assert_eq!(error.status(), 400);
    let error = parse_session_body(b"not json").expect_err("garbage");
    assert_eq!(error.status(), 400);
}

/// This route and `GET /api/v1/repositories/{kind}/{name}` take the same
/// segment, so both must accept the same set — including the kebab
/// `cluster-repository` this parser used to reject, which is the spelling
/// the read route's own links carry.
#[test]
fn the_repository_kind_in_a_url_takes_every_spelling_the_read_route_does() {
    for spelling in ["repository", "Repository", "REPOSITORY"] {
        assert_eq!(
            parse_repository_kind(spelling).expect("kind"),
            RepositoryKind::Repository,
            "{spelling}"
        );
    }
    for spelling in [
        "cluster-repository",
        "clusterrepository",
        "ClusterRepository",
        "Cluster-Repository",
    ] {
        assert_eq!(
            parse_repository_kind(spelling).expect("kind"),
            RepositoryKind::ClusterRepository,
            "{spelling}"
        );
    }
    let error = parse_repository_kind("Secret").expect_err("not a repository kind");
    assert_eq!(error.status(), 400);
    assert!(
        error.0.fix.contains("cluster-repository"),
        "the remedy names the canonical segment: {:?}",
        error.0.fix
    );
}

#[test]
fn a_namespaced_repository_needs_its_namespace() {
    assert_eq!(require_namespace(Some("media")).expect("named"), "media");
    assert_eq!(require_namespace(None).expect_err("unnamed").status(), 400);
    assert_eq!(
        require_namespace(Some(""))
            .expect_err("empty is unset")
            .status(),
        400
    );
    assert_eq!(missing_session_namespace().status(), 400);
}

// --- the capped-read problem documents --------------------------------

/// The `StreamIo` a `CappedSink` refusal actually surfaces as.
fn capped_stream_io() -> OpsError {
    OpsError::StreamIo {
        what: "streaming `show kdir-sub` output".to_string(),
        source: std::io::Error::other(
            "the kopia output exceeded KOPIUR_UI_MAX_MANIFEST_BYTES (64 bytes)",
        ),
    }
}

#[test]
fn a_directory_too_large_to_buffer_is_a_422_naming_the_knob() {
    // Without the cap flag this is `OpsErrorKind::Internal` → a 500 that
    // says "this is a kopiur bug, report it". The whole point of the
    // mapping is that a resource limit reads as a resource limit.
    let error = listing_error(capped_stream_io(), true, 64 * 1024 * 1024, "var/log");
    assert_eq!(error.status(), 422);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:directory-too-large");
    assert!(error.0.what.contains("var/log"), "{:?}", error.0.what);
    assert!(
        error.0.what.contains("67108864"),
        "the limit must be a number the operator can compare: {:?}",
        error.0.what
    );
    assert!(
        error.0.fix.contains("KOPIUR_UI_MAX_MANIFEST_BYTES"),
        "{:?}",
        error.0.fix
    );
    assert!(
        error.0.fix.contains("kubectl kopiur ls"),
        "{:?}",
        error.0.fix
    );

    // The root directory is named as `/`, not as an empty string.
    let root = listing_error(capped_stream_io(), true, 64, "");
    assert!(root.0.what.contains("\"/\""), "{:?}", root.0.what);

    // A failure that is NOT the cap keeps its own mapping — a missing path
    // must stay a 404, not become "this directory is too large".
    let missing = listing_error(
        OpsError::PathNotFound {
            path: "sub/nope".into(),
        },
        false,
        64,
        "sub/nope",
    );
    assert_eq!(missing.status(), 404);
}

#[test]
fn a_snapshot_catalog_too_large_to_buffer_is_its_own_problem() {
    // Distinct from `directory-too-large` because the remedy is different:
    // the user is not in a huge directory, the REPOSITORY has too many
    // snapshots — and `kubectl kopiur ls` reads the same catalog, so sending
    // them there would be a loop.
    let error = catalog_error(capped_stream_io(), true, 64 * 1024 * 1024);
    assert_eq!(error.status(), 422);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:catalog-too-large");
    assert_ne!(error.0.r#type, "urn:kopiur:problem:directory-too-large");
    assert!(error.0.what.contains("67108864"), "{:?}", error.0.what);
    assert!(
        error.0.why.contains("whole snapshot list"),
        "the cause must name the catalog, not a directory: {:?}",
        error.0.why
    );
    assert!(
        error.0.fix.contains("retention") && error.0.fix.contains("maintenance"),
        "{:?}",
        error.0.fix
    );
    assert!(
        error.0.fix.contains("KOPIUR_UI_MAX_MANIFEST_BYTES"),
        "{:?}",
        error.0.fix
    );
    assert!(
        error.0.fix.contains("will not work around this"),
        "sending the user to `kopiur ls` here would be a loop: {:?}",
        error.0.fix
    );

    let other = catalog_error(
        OpsError::SnapshotMissingInRepo {
            id: "kgone".to_string(),
        },
        false,
        64,
    );
    assert_eq!(other.status(), 404);
}

#[test]
fn an_attach_is_a_reuse_only_when_the_job_uid_matches() {
    fn job(uid: Option<&str>) -> Job {
        let mut value = serde_json::json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": { "name": "kopiur-browse-nas-0badc0de", "namespace": "media" },
        });
        if let Some(uid) = uid {
            value["metadata"]["uid"] = serde_json::json!(uid);
        }
        serde_json::from_value(value).expect("job fixture")
    }

    let a = job(Some("uid-a"));
    let b = job(Some("uid-b"));
    assert!(is_same_object(Some(&a), &a), "the same object");
    assert!(
        !is_same_object(Some(&a), &b),
        "same NAME, different object: the session was replaced between the two reads, \
             which is exactly the case the comparison exists for"
    );
    assert!(
        !is_same_object(None, &a),
        "nothing was expected, so nothing was reused"
    );
    // A UID-less object is a hand-made one; guessing 'same' there would
    // re-open the window the comparison closes.
    assert!(!is_same_object(Some(&job(None)), &a));
    assert!(!is_same_object(Some(&a), &job(None)));
    assert!(!is_same_object(Some(&job(None)), &job(None)));
}

#[test]
fn the_session_required_problem_says_the_same_thing_at_both_statuses() {
    let read = no_session(409, "media", "nightly-1");
    let probe = no_session(404, "media", "nightly-1");
    assert_eq!(read.status(), 409);
    assert_eq!(probe.status(), 404);
    for error in [&read, &probe] {
        assert_eq!(error.0.r#type, "urn:kopiur:problem:session-required");
        assert!(
            error.0.what.contains("media/nightly-1"),
            "{:?}",
            error.0.what
        );
        assert!(
            error.0.fix.contains("start a browse session"),
            "{:?}",
            error.0.fix
        );
    }
}

#[test]
fn a_failed_session_pods_log_tail_is_redacted_before_it_reaches_a_browser() {
    let error = session_error(OpsError::SessionPodFailed {
        job: "kopiur-browse-nas-0badc0de".into(),
        namespace: "media".into(),
        detail: "connecting: AWS_SECRET_ACCESS_KEY=hunter2hunter2 refused".into(),
    });
    assert!(
        !error.0.detail.contains("hunter2hunter2"),
        "a credential must never reach the browser: {}",
        error.0.detail
    );
    assert!(
        error.0.detail.contains("AWS_SECRET_ACCESS_KEY"),
        "{}",
        error.0.detail
    );

    // kopia's stderr is pod-authored too, and reaches the browser by the
    // same route. Usually mundane; nothing constrains it to stay that way.
    let exec = session_error(OpsError::SessionExec {
        what: "show kdeadbeef".into(),
        stderr: "connect failed: AWS_SECRET_ACCESS_KEY=hunter2hunter2".into(),
    });
    assert!(
        !exec.0.detail.contains("hunter2hunter2"),
        "kopia stderr must be redacted too: {}",
        exec.0.detail
    );
    assert!(
        exec.0.detail.contains("AWS_SECRET_ACCESS_KEY") && exec.0.detail.contains("show"),
        "the message must stay diagnosable: {}",
        exec.0.detail
    );

    // Every other ops failure passes through the shared mapping untouched.
    let plain = session_error(OpsError::PathNotFound {
        path: "sub/nope".into(),
    });
    assert_eq!(plain.status(), 404);
}

#[test]
fn the_ready_timeout_names_the_budget_and_the_knob() {
    let error = session_ready_timeout(Duration::from_secs(300));
    assert_eq!(error.status(), 504);
    assert!(error.0.what.contains("300s"), "{:?}", error.0.what);
    assert!(
        error.0.fix.contains("KOPIUR_UI_SESSION_READY_TIMEOUT"),
        "{:?}",
        error.0.fix
    );
}
