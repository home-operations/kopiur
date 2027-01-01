use super::*;

// --- backend_failure_event: the typed kopia class drives the Event's
// remediation `action` + human note; the `reason` (asserted at the call site)
// is the class label itself, so it matches the `Bootstrapped=False` condition.
// (regression: S3 Access Denied used to land as Unknown, only visible via
// `kubectl describe`.)
#[test]
fn backend_failure_access_denied_points_at_credentials_and_bucket() {
    let (action, note) = backend_failure_event(
        KopiaErrorClass::AccessDenied,
        "error retrieving storage config from bucket \"kopiur\": Access Denied",
        TEST_UID,
    );
    assert_eq!(action, CHECK_CREDENTIALS_ACTION);
    assert!(note.contains("denied access"));
    assert!(note.contains("credentials Secret"));
    assert!(note.contains("bucket/container/path"));
}

#[test]
fn backend_failure_permission_denied_points_at_the_live_uid() {
    // Regression: the hint used to hardcode "commonly 65534"; it must now
    // report the operator's actual UID (here the e2e/distroless 65532) so the
    // `chown` advice is correct under any `podSecurityContext.runAsUser`.
    let (action, note) = backend_failure_event(
        KopiaErrorClass::PermissionDenied,
        "unable to create directory /repo: permission denied",
        TEST_UID,
    );
    assert_eq!(action, CHECK_PERMISSIONS_ACTION);
    assert!(note.contains("not writable"));
    assert!(
        note.contains("65532"),
        "note should name the live UID: {note}"
    );
    assert!(
        note.contains("chown -R 65532"),
        "the chown example should use the live UID: {note}"
    );
    assert!(
        !note.contains("65534"),
        "the old hardcoded UID must be gone: {note}"
    );
}

#[test]
fn backend_failure_unwraps_nested_bootstrap_framing() {
    // A bootstrap failure passes a MoverError string that WRAPS a KopiaError, so
    // the raw message carries two `… failed (…): ` layers. Both must be peeled or
    // the Event note reads as a nested essay (greptile P2).
    let nested = "repository bootstrap failed (class PermissionDenied): kopia `repository \
                  connect` failed (exit code 1, class PermissionDenied): unable to create \
                  directory /repo: permission denied";
    let (_action, note) =
        backend_failure_event(KopiaErrorClass::PermissionDenied, nested, TEST_UID);
    assert!(
        note.contains("unable to create directory /repo: permission denied"),
        "innermost detail lost: {note}"
    );
    assert!(
        !note.contains("bootstrap failed (class"),
        "outer MoverError framing leaked: {note}"
    );
    assert!(
        !note.contains("kopia `repository connect`"),
        "inner KopiaError framing leaked: {note}"
    );
    assert_eq!(kopiur_api::message_shape_issue(&note), None, "{note}");
}

#[test]
fn backend_failure_other_classes_lead_with_the_specific_problem() {
    // The note now leads with the human problem (not the bare class label — that
    // is the Event `reason`, asserted at the call site) and embeds the detail.
    let (action, note) = backend_failure_event(
        KopiaErrorClass::RepositoryUnavailable,
        "connection refused",
        TEST_UID,
    );
    assert_eq!(action, CHECK_BACKEND_ACTION);
    assert!(
        note.starts_with("the repository backend is unreachable"),
        "note should lead with the specific problem: {note}"
    );
    assert!(note.contains("connection refused"), "{note}");
    // The message is well-formed per the shared shape checker.
    assert_eq!(kopiur_api::message_shape_issue(&note), None, "{note}");
}

// --- note truncation: a huge kopia stderr tail must not blow past the
// Kubernetes 1024-byte Event note limit (regression: the apiserver rejected
// the Event with a 422 "can have at most 1024 characters", so the actionable
// PermissionDenied warning never reached `kubectl describe`). ---

/// The server classes name the login, the certificate and the server, never the storage
/// credentials or the encryption password, which a server repository does not have.
#[test]
fn backend_failure_server_classes_say_what_to_change() {
    for (class, problem, fix) in [
        (
            KopiaErrorClass::ServerAccessDenied,
            "the kopia server denied access",
            "access rules",
        ),
        (
            KopiaErrorClass::ServerCertificateUntrusted,
            "the kopia server's certificate is not trusted",
            "fingerprint",
        ),
        (
            KopiaErrorClass::UnsupportedOnServer,
            "a kopia server does not offer this operation",
            "connected directly",
        ),
    ] {
        let (_, note) = backend_failure_event(class, "the kopia detail", TEST_UID);
        assert!(note.starts_with(problem), "{note}");
        assert!(note.contains("the kopia detail"), "{note}");
        assert!(note.contains(fix), "{note}");
        assert_eq!(kopiur_api::message_shape_issue(&note), None, "{note}");
    }
}

#[test]
fn backend_failure_note_is_clamped_to_the_event_limit() {
    // A kopia error several KB long (the /nonexistent cache spam + real error)
    // across every class — none may exceed the Event note limit, and the
    // oversized message must visibly carry the truncation marker.
    let huge = "x".repeat(5000);
    for class in KopiaErrorClass::ALL {
        let (_, note) = backend_failure_event(class, &huge, TEST_UID);
        assert!(
            note.len() <= EVENT_NOTE_MAX_BYTES,
            "{class:?} note is {} bytes, exceeds the {EVENT_NOTE_MAX_BYTES}-byte Event limit",
            note.len()
        );
        assert!(
            note.contains(TRUNCATION_MARKER),
            "{class:?} note should carry the truncation marker for the cut message"
        );
    }
}

#[test]
fn backend_failure_truncation_keeps_the_remediation_hint() {
    // Even with an oversized message, the static remediation text (the part a
    // user acts on) must survive — the message budget protects it, not just
    // the final clamp.
    let huge = "x".repeat(5000);
    let (action, note) = backend_failure_event(KopiaErrorClass::PermissionDenied, &huge, TEST_UID);
    assert_eq!(action, CHECK_PERMISSIONS_ACTION);
    assert!(
        note.contains("not writable"),
        "remediation hint lost to truncation: {note}"
    );
    assert!(
        note.contains("65532"),
        "remediation hint lost to truncation: {note}"
    );
}

// --- BootstrapFailure: the typed bootstrap outcome drives both the
// `Bootstrapped=False` condition reason/message and the Warning Event. The two
// terminal modes must stay distinct (a kopia rejection vs. a result-less Job
// failure) and both must produce a non-empty, bounded, actionable note. ---

#[test]
fn bootstrap_failure_backend_reason_is_the_kopia_class_label() {
    let f = BootstrapFailure::Backend {
        class: KopiaErrorClass::AccessDenied,
        message: "Access Denied".to_string(),
    };
    // The Event/condition reason matches the kopia class (so it lines up with
    // the in-process connect path), never the result-less reason.
    assert_eq!(f.reason(), KopiaErrorClass::AccessDenied.as_str());
    assert_ne!(f.reason(), BOOTSTRAP_JOB_FAILED_REASON);
    assert_eq!(f.condition_message(), "Access Denied");
}
